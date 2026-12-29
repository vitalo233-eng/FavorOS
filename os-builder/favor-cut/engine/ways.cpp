// SPDX-License-Identifier: GPL-3.0-or-later
#include "ways.h"
#include "placed.h"
#include "shaders.h"

namespace favor {

namespace {
struct Programs {
    std::unique_ptr<ncnn::Pipeline> far, way;
    ncnn::Option opt;
};
Programs *programs(const Gpu &gpu)
{
    static std::mutex loading;
    static std::map<std::string, std::unique_ptr<Programs>> known;
    std::lock_guard<std::mutex> g(loading);
    if (const auto it = known.find(gpu.key); it != known.end()) return it->second.get();
    auto m = std::make_unique<Programs>();
    m->opt.use_vulkan_compute = m->opt.use_fp16_packed = m->opt.use_fp16_storage = m->opt.use_fp16_arithmetic = true;
    m->far = pipeline(gpu.device, shader_far, m->opt);
    m->way = pipeline(gpu.device, shader_ways, m->opt);
    if (!m->far || !m->way) return nullptr;
    return (known[gpu.key] = std::move(m)).get();
}
} // namespace

bool way(const uint8_t *from, const uint8_t *to, int w, int h, float t, uint8_t *out, const Way &look, WayMemory &memory, int position, int again, int longSide, double ms)
{
    ncnn::Mat near[2];
    if (look.deep() && (!distances(from, w, h, memory.a, position, again, near[0]) || !distances(to, w, h, memory.b, position, again, near[1]))) return false;
    if (look.kind == Way::FarFirst || look.kind == Way::Through) {
        // Every distance gets its share of the time, also where most of the picture is far away.
        ncnn::Mat even = near[0].clone();
        float *v = even.channel(0);
        const int n = even.w * even.h;
        double share[257] = {0};
        for (int i = 0; i < n; ++i) share[1 + std::clamp(int(v[i] * 255.99f), 0, 255)] += 1. / n;
        for (int i = 1; i <= 256; ++i) share[i] += share[i - 1];
        for (int i = 0; i < n; ++i) {
            const int k = std::clamp(int(v[i] * 255.99f), 0, 255);
            v[i] = float(0.45 * v[i] + 0.55 * (share[k] + (share[k + 1] - share[k]) * std::clamp(double(v[i]) * 255.99 - k, 0., 1.)));
        }
        near[0] = even;
    }
    std::vector<uint8_t> cut;
    if (look.kind == Way::PersonLast && t < 1) {
        cut.resize(size_t(w) * h * 4);
        PersonLook alone;
        alone.mode = 0;
        if (!person(from, w, h, cut.data(), alone, memory.person, position, longSide)) return false;
    }
    // Every kind has its own cost.
    const std::string kind = "way-" + std::to_string(look.kind);
    int ow = w, oh = h;
    if (ms > 0) {
        const double can = Pool::get().within(kind, ms), part = can > 0 ? std::clamp(std::sqrt(can * 1e6 / (double(w) * h)), 0.2, 1.) : 0.4;
        if (part < 0.95) {
            ow = std::max(64, int(w * part));
            oh = std::max(36, int(h * part));
        }
    }
    return Pool::get().run(kind, ow * oh / 1e6, [&](Gpu &gpu) {
        Programs *m = programs(gpu);
        if (!m) return false;
        Memory mem(gpu, m->opt);
        ncnn::VkCompute cmd(gpu.device);
        ncnn::VkMat a, b, far[2], who, dst, small;
        cmd.record_clone(pixels(from, w, h), a, mem.opt);
        cmd.record_clone(pixels(to, w, h), b, mem.opt);
        dst.create(w * h, size_t(4), 1, mem.blob);
        if (a.empty() || b.empty() || dst.empty()) return false;
        for (int i = 0; i < 2; ++i) {
            far[i].create(look.deep() ? w * h : 1, size_t(4), 1, mem.blob);
            if (far[i].empty()) return false;
            if (!look.deep()) continue;
            ncnn::VkMat map;
            cmd.record_upload(near[i], map, mem.opt);
            if (map.empty()) return false;
            map = flat(gpu, map, cmd, mem.opt);
            cmd.record_pipeline(m->far.get(), {i ? b : a, map, far[i]}, {}, {num(map.w), num(map.h), num(int(map.cstep)), num(w), num(h)}, area(w, h));
        }
        if (cut.empty()) who.create(1, size_t(4), 1, mem.blob);
        else cmd.record_clone(pixels(cut.data(), w, h), who, mem.opt);
        if (who.empty()) return false;
        const bool less = ow < w;
        if (less) small.create(ow * oh, size_t(4), 1, mem.blob);
        if (less && small.empty()) return false;
        cmd.record_pipeline(m->way.get(), {a, b, far[0], far[1], who, less ? small : dst}, {},
                            {num(w), num(h), num(look.kind), num(int(look.deep())), num(t), num(look.angle), num(look.amount), num(look.colour[0]), num(look.colour[1]), num(look.colour[2]), num(ow), num(oh)}, area(ow, oh));
        if (less) cmd.record_pipeline(m->way.get(), {small, small, far[0], far[1], who, dst}, {}, {num(ow), num(oh), num(100), num(0), num(0.f), num(0.f), num(0.f), num(0.f), num(0.f), num(0.f), num(w), num(h)}, area(w, h));
        ncnn::Mat done;
        cmd.record_clone(dst, done, mem.opt);
        if (cmd.submit_and_wait() != 0 || done.empty()) return false;
        memcpy(out, done.data, size_t(w) * h * 4);
        return true;
    });
}

} // namespace favor
