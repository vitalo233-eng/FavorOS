// SPDX-License-Identifier: GPL-3.0-or-later
#include "pool.h"
#include "hardware.h"
#include <algorithm>
#include <chrono>
#include <cstdlib>
#include <gpu.h>

namespace favor {

Pool &Pool::get()
{
    // Never destroyed: threads of the engine may still be drawing when the program ends.
    static Pool *pool = new Pool;
    return *pool;
}

Pool::Pool()
{
    // FavorOS starts programs on the economical card and hides the others from Vulkan. This work wants all of them.
    unsetenv("VK_LOADER_DRIVERS_SELECT");
    unsetenv("VK_LOADER_DRIVERS_DISABLE");
    if (ncnn::create_gpu_instance() != 0) return;
    std::map<std::string, int> same;
    for (int i = 0; i < ncnn::get_gpu_count(); ++i) {
        const ncnn::GpuInfo &info = ncnn::get_gpu_info(i);
        auto gpu = std::make_unique<Gpu>();
        gpu->index = i;
        gpu->name = info.device_name();
        gpu->discrete = info.type() == 0;
        gpu->software = info.type() == 3;
        gpu->device = ncnn::get_gpu_device(i);
        if (!gpu->device) continue;
        const VkPhysicalDeviceMemoryProperties &heaps = info.physicalDeviceMemoryProperties();
        for (uint32_t k = 0; k < heaps.memoryHeapCount; ++k)
            if (heaps.memoryHeaps[k].flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT) gpu->memory = std::max(gpu->memory, heaps.memoryHeaps[k].size / 1048576.);
        // One at a time: several queues of one program at once make the NVIDIA driver lose the card now and then (Xid 13).
        gpu->slots = 1;
        char id[32];
        snprintf(id, sizeof id, "%04x:%04x", info.vendor_id(), info.device_id());
        gpu->key = std::string(id) + ":" + std::to_string(same[id]++);
        m_all.push_back(std::move(gpu));
    }
}

std::vector<Gpu *> Pool::cards()
{
    const Hardware chosen = hardware();
    // One part of an export may be bound to one card.
    const char *only = getenv("FAVOR_CUT_GPU");
    std::vector<Gpu *> real, software;
    std::lock_guard<std::mutex> g(m_lock);
    for (auto &gpu : m_all) {
        if (gpu->broken) continue;
        if (gpu->software) software.push_back(gpu.get());
        else if (only && *only ? gpu->key == only : chosen.allows(gpu->key)) real.push_back(gpu.get());
    }
    // Drawing on the processor is for the final film only, where time does not matter.
    if (real.empty() && getenv("FAVOR_CUT_EXPORT")) return software;
    return real;
}

double Pool::speedOf(const Gpu &gpu, const std::string &kind)
{
    std::lock_guard<std::mutex> g(m_lock);
    const auto it = gpu.speed.find(kind);
    return it == gpu.speed.end() ? 0 : it->second;
}

double Pool::within(const std::string &kind, double ms)
{
    double best = 0;
    for (Gpu *gpu : cards()) {
        const double s = speedOf(*gpu, kind);
        if (s > 0) best = std::max(best, ms / s);
    }
    return best;
}

double Pool::wait(const std::string &kind, double megapixels)
{
    double best = 0;
    for (Gpu *gpu : cards()) {
        std::lock_guard<std::mutex> g(m_lock);
        const auto it = gpu->speed.find(kind);
        if (it == gpu->speed.end()) continue;
        const double ms = gpu->planned / gpu->slots + it->second * megapixels;
        if (!best || ms < best) best = ms;
    }
    return best;
}

void Pool::set(const Gpu &gpu, const std::string &kind, double ms)
{
    std::lock_guard<std::mutex> g(m_lock);
    for (auto &one : m_all)
        if (one.get() == &gpu) one->speed[kind] = ms;
}

void Pool::guess(const std::string &kind, const std::string &from, double times)
{
    std::lock_guard<std::mutex> g(m_lock);
    for (auto &gpu : m_all) {
        const auto it = gpu->speed.find(from);
        if (it != gpu->speed.end() && !gpu->speed.count(kind)) gpu->speed[kind] = it->second * times;
    }
}

// How many frames of the film are made ahead of the one being written: an export may let a slow card work on a frame meanwhile.
static int ahead()
{
    static const int frames = getenv("FAVOR_CUT_AHEAD") ? std::max(0, atoi(getenv("FAVOR_CUT_AHEAD"))) : 0;
    return frames;
}

bool Pool::run(const std::string &kind, double megapixels, const std::function<bool(Gpu &)> &work)
{
    std::vector<Gpu *> allowed = cards();
    while (!allowed.empty()) {
        Gpu *best = nullptr;
        double cost = 0;
        {
            std::unique_lock<std::mutex> g(m_lock);
            const auto costOn = [&](const Gpu *gpu) {
                const auto it = gpu->speed.find(kind);
                // Unknown yet: a guess that lets a discrete card be tried first.
                return megapixels * (it != gpu->speed.end() ? it->second : gpu->discrete ? 100 : 2000);
            };
            double finish = 0, fastest = 0;
            for (const Gpu *gpu : allowed) fastest = fastest > 0 ? std::min(fastest, costOn(gpu)) : costOn(gpu);
            for (Gpu *gpu : allowed) {
                const double own = costOn(gpu);
                double when = gpu->planned / gpu->slots + own;
                // An idle card takes the frame if it is done with it before the film gets there: then every card works all the time.
                if (own > fastest && gpu->planned <= 0 && own < 0.7 * ahead() * fastest) when = 0;
                if (!best || when < finish) {
                    best = gpu;
                    finish = when;
                    cost = own;
                }
            }
            best->planned += cost;
            m_free.wait(g, [best] { return best->busy < best->slots; });
            ++best->busy;
        }
        const auto start = std::chrono::steady_clock::now();
        const bool ok = work(*best);
        const double ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - start).count();
        {
            std::lock_guard<std::mutex> g(m_lock);
            --best->busy;
            best->planned = std::max(0., best->planned - cost);
            if (ok) {
                const double now = ms / std::max(0.001, megapixels);
                double &known = best->speed[kind];
                // The first frame also builds the programs of the card: it is not a measure.
                const auto first = best->speed.find(kind + "#");
                if (first == best->speed.end()) {
                    best->speed[kind + "#"] = 1;
                    known = std::min(now, best->discrete ? 100. : 2000.);
                } else {
                    known = first->second++ < 2 ? now : known * 0.8 + now * 0.2;
                }
            } else {
                best->broken = true;
            }
        }
        m_free.notify_all();
        if (ok) return true;
        fprintf(stderr, "favor: %s failed at %s, trying another card\n", best->name.c_str(), kind.c_str());
        allowed.erase(std::find(allowed.begin(), allowed.end(), best));
    }
    return false;
}

} // namespace favor
