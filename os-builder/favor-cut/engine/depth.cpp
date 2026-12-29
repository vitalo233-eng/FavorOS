// Distances are found by Depth Anything V2 Small.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "depth.h"
#include "placed.h"
#include "shaders.h"

namespace favor {

struct DepthMemory::Data {
    std::mutex lock;
    int position = -1000;
    float low = 0, high = 1, focus = 0.5f;
    ncnn::Mat map; // 0…1, 1 the nearest; and the small picture
};
DepthMemory::DepthMemory() : d(new Data) {}
DepthMemory::~DepthMemory() = default;

namespace {

constexpr int LONG = 518, SHORT = 294, POINTS = 1536, PLACES = 778 * 384 * 4;

Placed &network(bool tall)
{
    static Placed wide("depth", "depth");
    // The upright network differs only in the places of its points.
    static Placed upright("depth", "depth-tall", [] {
        std::string all = readFile("depth.bin"), own = readFile("depth-tall.bin");
        if (own.size() == size_t(PLACES) && all.size() > size_t(POINTS + PLACES)) all.replace(POINTS, PLACES, own);
        return all;
    });
    return tall ? upright : wide;
}

struct Programs {
    std::unique_ptr<ncnn::Pipeline> far, gather, deep;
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
    m->gather = pipeline(gpu.device, shader_gather, m->opt);
    m->deep = pipeline(gpu.device, shader_deep, m->opt);
    if (!m->far || !m->gather || !m->deep) return nullptr;
    return (known[gpu.key] = std::move(m)).get();
}

bool look_for(const uint8_t *in, int w, int h, DepthMemory::Data &m, int position, int again)
{
    const bool tall = h > w;
    const int nw = tall ? SHORT : LONG, nh = tall ? LONG : SHORT, away = std::abs(position - m.position);
    if (m.map.w == nw && m.map.h == nh && (away == 0 || away <= again)) return true;
    const ncnn::Mat small = shrunk(in, w, h, nw, nh);
    std::vector<ncnn::Mat> got;
    if (!network(tall).run({{"in0", small}}, {"out0"}, got, 1)) return false;
    ncnn::Mat raw = got[0].reshape(nw, nh);
    const float *v = raw;
    // The nearest and the farthest hundredth do not count.
    std::vector<float> some;
    for (int i = 0; i < nw * nh; i += 7) some.push_back(v[i]);
    std::sort(some.begin(), some.end());
    float low = some[some.size() / 100], high = some[some.size() - 1 - some.size() / 100];
    const bool goes = m.map.w == nw && m.map.h == nh && away <= 8;
    // The network guesses every frame anew; neighbours hold each other, or the picture would breathe.
    if (goes) {
        low = m.low + (low - m.low) * 0.15f;
        high = m.high + (high - m.high) * 0.15f;
    }
    const float span = std::max(high - low, 0.05f * std::max(1.f, high));
    ncnn::Mat map(nw, nh, 4);
    for (int c = 0; c < 3; ++c) memcpy(map.channel(c + 1), small.channel(c), size_t(nw) * nh * 4);
    float *to = map.channel(0);
    const float *was = goes ? static_cast<const float *>(m.map.channel(0)) : nullptr;
    for (int i = 0; i < nw * nh; ++i) {
        const float now = std::clamp((v[i] - low) / span, 0.f, 1.f);
        to[i] = was ? was[i] + (now - was[i]) * std::clamp(0.35f + std::fabs(now - was[i]) * 6, 0.f, 1.f) : now;
    }
    m.map = map;
    m.low = low;
    m.high = high;
    if (!goes) m.focus = -1;
    m.position = position;
    return true;
}

bool paint(Gpu &gpu, const uint8_t *in, int w, int h, uint8_t *out, const DepthLook &look, const ncnn::Mat &map, float focus)
{
    Programs *m = programs(gpu);
    if (!m) return false;
    Memory mem(gpu, m->opt);
    ncnn::VkCompute cmd(gpu.device);
    ncnn::VkMat src, field, far, back, dst;
    cmd.record_clone(pixels(in, w, h), src, mem.opt);
    cmd.record_upload(map, field, mem.opt);
    far.create(w * h, size_t(4), 1, mem.blob);
    dst.create(w * h, size_t(4), 1, mem.blob);
    if (src.empty() || field.empty() || far.empty() || dst.empty()) return false;
    field = flat(gpu, field, cmd, mem.opt);
    cmd.record_pipeline(m->far.get(), {src, field, far}, {}, {num(field.w), num(field.h), num(int(field.cstep)), num(w), num(h)}, area(w, h));
    int bw = 0, bh = 0;
    float radius = look.amount * look.amount * 0.05f * std::max(w, h);
    if (look.mode == 0 && radius > 0.4f) {
        const float k = std::min(1.f, 11.f / radius);
        bw = std::max(16, int(w * k));
        bh = std::max(16, int(h * k));
        radius *= k;
        back.create(bw * bh, size_t(16), 1, mem.blob);
        if (back.empty()) return false;
        cmd.record_pipeline(m->gather.get(), {src, far, back}, {}, {num(w), num(h), num(bw), num(bh), num(focus), num(look.zone), num(3.f)}, area(bw, bh));
    } else {
        back.create(1, size_t(16), 1, mem.blob);
    }
    cmd.record_pipeline(m->deep.get(), {src, far, back, dst}, {},
                        {num(w), num(h), num(bw), num(bh), num(look.mode), num(focus), num(look.zone), num(radius), num(look.amount), num(look.colour[0]), num(look.colour[1]), num(look.colour[2])}, area(w, h));
    ncnn::Mat done;
    cmd.record_clone(dst, done, mem.opt);
    if (cmd.submit_and_wait() != 0 || done.empty()) return false;
    memcpy(out, done.data, size_t(w) * h * 4);
    return true;
}

} // namespace

bool depthReady(bool wait)
{
    const bool ok = network(false).ready([] {
        ncnn::Mat m(LONG, SHORT, 3);
        m.fill(0.5f);
        return Placed::In{{"in0", m}};
    }, 1, "out0", wait);
    if (ok) network(true).like(network(false));
    return ok;
}

bool distances(const uint8_t *rgba, int w, int h, DepthMemory &memory, int position, int again, ncnn::Mat &map)
{
    std::lock_guard<std::mutex> g(memory.d->lock);
    if (!look_for(rgba, w, h, *memory.d, position, again)) return false;
    map = memory.d->map;
    return true;
}

double depthTime()
{
    const double one = network(false).within(1000);
    return one > 0 ? 1000 / one : 0;
}

bool depth(const uint8_t *in, int w, int h, uint8_t *out, const DepthLook &look, DepthMemory &memory, int position, int again)
{
    ncnn::Mat map;
    float focus = look.distance;
    {
        DepthMemory::Data &m = *memory.d;
        std::lock_guard<std::mutex> g(m.lock);
        if (!look_for(in, w, h, m, position, again)) return false;
        map = m.map;
        if (look.follow) {
            // What stands at the point: the middle one of its neighbours, and not at once when something else comes there.
            const int x = std::clamp(int(look.x * map.w), 6, map.w - 7), y = std::clamp(int(look.y * map.h), 6, map.h - 7);
            std::vector<float> near;
            for (int j = -6; j <= 6; j += 2)
                for (int i = -6; i <= 6; i += 2) near.push_back(map.channel(0).row(y + j)[x + i]);
            std::nth_element(near.begin(), near.begin() + near.size() / 2, near.end());
            const float now = near[near.size() / 2];
            m.focus = m.focus < 0 ? now : m.focus + (now - m.focus) * 0.2f;
            focus = m.focus;
        }
    }
    return Pool::get().run("depth-paint", w * h / 1e6, [&](Gpu &gpu) { return paint(gpu, in, w, h, out, look, map, focus); });
}

} // namespace favor
