// Colours are found by DDColor.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "colour.h"
#include "placed.h"
#include "shaders.h"

namespace favor {

struct ColourMemory::Data {
    std::mutex lock;
    int position = -1000;
    ncnn::Mat map; // how light (0…100), a, b
};
ColourMemory::ColourMemory() : d(new Data) {}
ColourMemory::~ColourMemory() = default;

namespace {
constexpr int SIDE = 256;

Placed &network()
{
    static Placed n("colour", "colour");
    return n;
}

struct Programs {
    std::unique_ptr<ncnn::Pipeline> colour, light;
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
    m->colour = pipeline(gpu.device, shader_colour, m->opt);
    m->light = pipeline(gpu.device, shader_light, m->opt);
    if (!m->colour || !m->light) return nullptr;
    return (known[gpu.key] = std::move(m)).get();
}

float linear(float v) { return v > 0.04045f ? std::pow((v + 0.055f) / 1.055f, 2.4f) : v / 12.92f; }

/// Three neighbours each way: single points of a wild colour go.
void soften(const float *from, float *to, int w, int h)
{
    for (int y = 0; y < h; ++y)
        for (int x = 0; x < w; ++x) {
            float v[9];
            int n = 0;
            for (int j = -1; j <= 1; ++j)
                for (int i = -1; i <= 1; ++i) v[n++] = from[std::clamp(y + j, 0, h - 1) * w + std::clamp(x + i, 0, w - 1)];
            std::nth_element(v, v + 4, v + 9);
            to[y * w + x] = v[4];
        }
}

bool look_for(const uint8_t *in, int w, int h, ColourMemory::Data &m, int position, int again, float steady)
{
    const int away = std::abs(position - m.position);
    if (m.map.w == SIDE && (away == 0 || away <= again)) return true;
    ncnn::Mat small = shrunk(in, w, h, SIDE, SIDE), map(SIDE, SIDE, 4);
    map.fill(0.f);
    float *l = map.channel(0), *r = small.channel(0), *g = small.channel(1), *b = small.channel(2);
    for (int i = 0; i < SIDE * SIDE; ++i) {
        const float y = 0.2126f * linear(r[i]) + 0.7152f * linear(g[i]) + 0.0722f * linear(b[i]);
        l[i] = 116 * (y > 0.008856f ? std::cbrt(y) : 7.787f * y + 16.f / 116) - 16;
        r[i] = g[i] = b[i] = y > 0.0031308f ? 1.055f * std::pow(y, 1 / 2.4f) - 0.055f : 12.92f * y;
    }
    std::vector<ncnn::Mat> got;
    if (!network().run({{"in0", small}}, {"out0"}, got, 1) || got[0].w != SIDE || got[0].c != 2) return false;
    const bool goes = m.map.w == SIDE && away <= 12;
    for (int c = 0; c < 2; ++c) {
        float *to = map.channel(c + 1);
        soften(got[0].channel(c), to, SIDE, SIDE);
        const float *was = goes ? static_cast<const float *>(m.map.channel(c + 1)) : nullptr, *lit = goes ? static_cast<const float *>(m.map.channel(0)) : nullptr;
        for (int i = 0; i < SIDE * SIDE; ++i) {
            to[i] = std::clamp(to[i], -110.f, 110.f);
            if (!was) continue;
            // The network guesses every frame anew. Where the picture stands, its colour stands too.
            const float e = (l[i] - lit[i]) / 6;
            to[i] += (was[i] - to[i]) * steady * std::exp(-e * e);
        }
    }
    m.map = map;
    m.position = position;
    return true;
}

template <typename Fill> bool paint(const char *kind, const uint8_t *in, int w, int h, uint8_t *out, const ncnn::Mat &map, std::unique_ptr<ncnn::Pipeline> Programs::*what, Fill numbers)
{
    return Pool::get().run(kind, w * h / 1e6, [&](Gpu &gpu) {
        Programs *m = programs(gpu);
        if (!m) return false;
        Memory mem(gpu, m->opt);
        ncnn::VkCompute cmd(gpu.device);
        ncnn::VkMat src, field, dst;
        cmd.record_clone(pixels(in, w, h), src, mem.opt);
        cmd.record_upload(map, field, mem.opt);
        dst.create(w * h, size_t(4), 1, mem.blob);
        if (src.empty() || field.empty() || dst.empty()) return false;
        field = flat(gpu, field, cmd, mem.opt);
        std::vector<ncnn::vk_constant_type> n = {num(w), num(h), num(field.w), num(field.h), num(int(field.cstep))};
        for (const float v : numbers()) n.push_back(num(v));
        cmd.record_pipeline((m->*what).get(), {src, field, dst}, {}, n, area(w, h));
        ncnn::Mat done;
        cmd.record_clone(dst, done, mem.opt);
        if (cmd.submit_and_wait() != 0 || done.empty()) return false;
        memcpy(out, done.data, size_t(w) * h * 4);
        return true;
    });
}
} // namespace

bool colourReady(bool wait)
{
    return network().ready([] {
        ncnn::Mat m(SIDE, SIDE, 3);
        m.fill(0.5f);
        return Placed::In{{"in0", m}};
    }, 1, "out0", wait);
}

double colourTime()
{
    const double one = network().within(1000);
    return one > 0 ? 1000 / one : 0;
}

bool colour(const uint8_t *in, int w, int h, uint8_t *out, const ColourLook &look, ColourMemory &memory, int position, int again)
{
    ncnn::Mat map;
    {
        std::lock_guard<std::mutex> g(memory.d->lock);
        if (!look_for(in, w, h, *memory.d, position, again, std::clamp(look.steady, 0.f, 0.95f))) return false;
        map = memory.d->map;
    }
    return paint("colour-paint", in, w, h, out, map, &Programs::colour, [&] { return std::vector<float>{look.amount, look.rich, look.warm * 30}; });
}

bool light(const uint8_t *in, int w, int h, uint8_t *out, const LightLook &look, LightMemory &memory, int position)
{
    const double k = std::sqrt(24000.0 / (double(w) * h));
    const int mw = std::max(16, int(w * k)), mh = std::max(16, int(h * k)), R = 5;
    ncnn::Mat small = shrunk(in, w, h, mw, mh), map(mw, mh, 4);
    map.fill(0.f);
    float *l = map.channel(0), *base = map.channel(1);
    const float *r = small.channel(0), *g = small.channel(1), *b = small.channel(2);
    std::vector<float> all(size_t(mw) * mh);
    double mean = 0;
    for (int i = 0; i < mw * mh; ++i) {
        all[i] = l[i] = 0.299f * r[i] + 0.587f * g[i] + 0.114f * b[i];
        mean += std::log(l[i] + 0.01);
    }
    mean = std::exp(mean / all.size()) - 0.01;
    for (int y = 0; y < mh; ++y)
        for (int x = 0; x < mw; ++x) {
            const float c = l[y * mw + x];
            float s = 0, n = 0;
            for (int j = std::max(0, y - R); j <= std::min(mh - 1, y + R); ++j)
                for (int i = std::max(0, x - R); i <= std::min(mw - 1, x + R); ++i) {
                    const float v = l[j * mw + i], e = (v - c) / 0.1f, k = std::exp(-e * e - float((i - x) * (i - x) + (j - y) * (j - y)) / 18);
                    s += v * k;
                    n += k;
                }
            base[y * mw + x] = s / n;
        }
    std::sort(all.begin(), all.end());
    float low = all[all.size() / 200], high = all[all.size() - 1 - all.size() / 100], middle;
    {
        std::lock_guard<std::mutex> lock(memory.lock);
        // The light does not pump: it follows slowly, but at once into another shot.
        const bool goes = std::abs(position - memory.position) <= 3 && std::fabs(mean - memory.mean) < 0.12;
        const float part = goes ? position == memory.position ? 0.f : 0.06f : 1.f;
        memory.mean += (float(mean) - memory.mean) * part;
        memory.low += (low - memory.low) * part;
        memory.high += (high - memory.high) * part;
        memory.position = position;
        middle = std::clamp(memory.mean, 0.01f, 0.9f);
        low = memory.low;
        high = memory.high;
    }
    // The power that would bring the middle of the picture to where a well lit one has it.
    const float full = middle < 0.5f ? std::log(0.5f) / std::log(middle) : 1.f, power = 1 + (std::clamp(full, 0.3f, 1.f) - 1) * look.amount;
    return paint("light-paint", in, w, h, out, map, &Programs::light, [&] { return std::vector<float>{power, std::min(low, 0.2f) * look.black, look.clean, look.rich, std::max(1.02f, high * 1.35f)}; });
}

} // namespace favor
