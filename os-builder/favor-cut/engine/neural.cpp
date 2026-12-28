// SPDX-License-Identifier: GPL-3.0-or-later
#include "neural.h"
#include "npu.h"
#include "pool.h"
#include "shaders.h"
#include <algorithm>
#include <cmath>
#include <cstring>
#include <fstream>
#include <map>
#include <atomic>
#include <thread>
#include <memory>
#include <mutex>
#include <command.h>
#include <datareader.h>
#include <gpu.h>
#include <layer.h>
#include <net.h>
#include <pipeline.h>
#include <sstream>
#include <vector>

namespace favor {

namespace {

std::string folder;

std::string readFile(const std::string &name)
{
    std::ifstream f(folder + "/" + name, std::ios::binary);
    return std::string(std::istreambuf_iterator<char>(f), {});
}

ncnn::Mat area(int w, int h, int c = 1)
{
    ncnn::Mat m;
    m.w = w;
    m.h = h;
    m.c = c;
    return m;
}

ncnn::vk_constant_type num(int v)
{
    ncnn::vk_constant_type c;
    c.i = v;
    return c;
}
ncnn::vk_constant_type num(float v)
{
    ncnn::vk_constant_type c;
    c.f = v;
    return c;
}

std::unique_ptr<ncnn::Pipeline> pipeline(const ncnn::VulkanDevice *dev, const char *code, const ncnn::Option &opt)
{
    std::vector<uint32_t> spirv;
    if (ncnn::compile_spirv_module(code, int(strlen(code)), opt, spirv) != 0) return {};
    auto p = std::make_unique<ncnn::Pipeline>(dev);
    p->set_optimal_local_size_xyz(8, 8, 1);
    if (p->create(spirv.data(), spirv.size() * 4, {}) != 0) return {};
    return p;
}

/// Moves an image along the flow (a layer of the RIFE network).
class Warp : public ncnn::Layer
{
public:
    Warp() { support_vulkan = true; }
    int create_pipeline(const ncnn::Option &opt) override
    {
        if (!vkdev) return 0;
        m_one = pipeline(vkdev, shader_warp1, opt);
        m_four = pipeline(vkdev, shader_warp4, opt);
        return m_one && m_four ? 0 : -1;
    }
    int destroy_pipeline(const ncnn::Option &) override
    {
        m_one.reset();
        m_four.reset();
        return 0;
    }
    int forward(const std::vector<ncnn::VkMat> &in, std::vector<ncnn::VkMat> &out, ncnn::VkCompute &cmd, const ncnn::Option &opt) const override
    {
        const ncnn::VkMat &image = in[0], &flow = in[1];
        ncnn::VkMat &top = out[0];
        top.create(image.w, image.h, image.c, image.elemsize, image.elempack, opt.blob_vkallocator);
        if (top.empty()) return -100;
        cmd.record_pipeline(image.elempack == 4 ? m_four.get() : m_one.get(), {image, flow, top},
                            {num(image.w), num(image.h), num(image.c), num(int(image.cstep)), num(int(flow.cstep))}, top);
        return 0;
    }

private:
    std::unique_ptr<ncnn::Pipeline> m_one, m_four;
};
DEFINE_LAYER_CREATOR(Warp)

/// A network on one card, with the programs that bring pictures in and out.
struct Loaded {
    ncnn::Net net;
    std::unique_ptr<ncnn::Pipeline> load, store, fill;
    int scale = 1;
    std::vector<unsigned char> weights; // the network may point into it
};

void setup(Loaded &m, const Gpu &gpu)
{
    m.net.opt.use_vulkan_compute = true;
    m.net.opt.num_threads = 1;
    m.net.opt.use_fp16_packed = m.net.opt.use_fp16_storage = m.net.opt.use_fp16_arithmetic = true;
    m.net.set_vulkan_device(gpu.index);
}

bool helpers(Loaded &m, const Gpu &gpu)
{
    m.load = pipeline(gpu.device, shader_load, m.net.opt);
    m.store = pipeline(gpu.device, shader_store, m.net.opt);
    m.fill = pipeline(gpu.device, shader_fill, m.net.opt);
    return m.load && m.store && m.fill;
}

float fromHalf(uint16_t v)
{
    return ncnn::float16_to_float32(v);
}

/// Two networks of the same shape, one that keeps noise and one that removes it: everything between them works too.
std::vector<unsigned char> blend(const std::string &param, const std::string &a, const std::string &b, float k)
{
    std::vector<unsigned char> out(a.begin(), a.end());
    if (k <= 0 || a.size() != b.size()) return out;
    size_t at = 0;
    const auto halves = [&](size_t n) {
        for (size_t i = 0; i < n; ++i) {
            uint16_t x, y;
            memcpy(&x, a.data() + at + i * 2, 2);
            memcpy(&y, b.data() + at + i * 2, 2);
            x = ncnn::float32_to_float16(fromHalf(x) * (1 - k) + fromHalf(y) * k);
            memcpy(out.data() + at + i * 2, &x, 2);
        }
        at += (n * 2 + 3) / 4 * 4;
    };
    const auto floats = [&](size_t n) {
        for (size_t i = 0; i < n; ++i) {
            float x, y;
            memcpy(&x, a.data() + at + i * 4, 4);
            memcpy(&y, b.data() + at + i * 4, 4);
            x = x * (1 - k) + y * k;
            memcpy(out.data() + at + i * 4, &x, 4);
        }
        at += n * 4;
    };
    std::istringstream lines(param);
    std::string line;
    while (std::getline(lines, line)) {
        const auto value = [&line](const char *key) { const auto p = line.find(key); return p == std::string::npos ? 0 : atoi(line.c_str() + p + strlen(key)); };
        if (line.rfind("Convolution", 0) == 0) {
            at += 4; // the mark of half precision
            halves(size_t(value(" 6=")));
            floats(size_t(value(" 0=")));
        } else if (line.rfind("PReLU", 0) == 0) {
            floats(size_t(value(" 0=")));
        }
    }
    return out;
}

const char *upscaleName(Detail d) { return d == Detail::Live ? "upscale-live" : d == Detail::Fast ? "upscale-fast" : "upscale-fine"; }

std::mutex loading;

Loaded *upscaler(const Gpu &gpu, Detail detail, float denoise)
{
    // Steps, or every tick of a slider would build a network anew.
    const int level = detail == Detail::Fine ? std::clamp(int(std::lround(denoise * 8)), 0, 8) : 0;
    static std::map<std::string, std::unique_ptr<Loaded>> known;
    static std::vector<std::string> order;
    const std::string key = gpu.key + upscaleName(detail) + std::to_string(level);
    std::lock_guard<std::mutex> g(loading);
    const auto it = known.find(key);
    if (it != known.end()) return it->second.get();
    auto m = std::make_unique<Loaded>();
    setup(*m, gpu);
    const std::string base = upscaleName(detail), param = readFile(base + ".param");
    m->weights = blend(param, readFile(base + ".bin"), level ? readFile(base + "-clean.bin") : std::string(), level / 8.f);
    const unsigned char *mem = m->weights.data();
    ncnn::DataReaderFromMemory reader(mem, m->weights.size());
    if (param.empty() || m->net.load_param_mem(param.c_str()) != 0 || m->net.load_model(reader) != 0 || !helpers(*m, gpu)) return nullptr;
    // How much larger the answer is: the network adds its detail to a plain enlargement.
    const auto plain = param.find("Interp");
    const auto factor = param.find(" 1=", plain);
    m->scale = plain == std::string::npos || factor == std::string::npos ? 1 : atoi(param.c_str() + factor + 3);
    return (known[key] = std::move(m)).get();
}

Loaded *interpolator(const Gpu &gpu)
{
    static std::map<std::string, std::unique_ptr<Loaded>> known;
    std::lock_guard<std::mutex> g(loading);
    const auto it = known.find(gpu.key);
    if (it != known.end()) return it->second.get();
    auto m = std::make_unique<Loaded>();
    setup(*m, gpu);
    m->net.register_custom_layer("rife.Warp", Warp_layer_creator);
    if (m->net.load_param((folder + "/motion.param").c_str()) != 0 || m->net.load_model((folder + "/motion.bin").c_str()) != 0 || !helpers(*m, gpu)) return nullptr;
    return (known[gpu.key] = std::move(m)).get();
}

/// Memory of a card for the time of one frame.
struct Memory {
    explicit Memory(const Gpu &gpu, const ncnn::Option &base)
        : dev(gpu.device), blob(dev->acquire_blob_allocator()), staging(dev->acquire_staging_allocator()), opt(base)
    {
        opt.blob_vkallocator = opt.workspace_vkallocator = blob;
        opt.staging_vkallocator = staging;
    }
    ~Memory()
    {
        dev->reclaim_blob_allocator(blob);
        dev->reclaim_staging_allocator(staging);
    }
    const ncnn::VulkanDevice *dev;
    ncnn::VkAllocator *blob, *staging;
    ncnn::Option opt;
};

ncnn::Mat pixels(const uint8_t *data, int w, int h)
{
    return ncnn::Mat(w * h, const_cast<uint8_t *>(data), size_t(4), 1);
}

ncnn::VkMat planes(int w, int h, int c, const ncnn::Option &opt)
{
    ncnn::VkMat m;
    m.create(w, h, c, opt.use_fp16_storage || opt.use_fp16_packed ? 2u : 4u, 1, opt.blob_vkallocator);
    return m;
}

bool upscaleOn(Gpu &gpu, const uint8_t *in, int w, int h, uint8_t *out, int outW, int outH, Detail detail, float denoise, float strength)
{
    Loaded *m = upscaler(gpu, detail, denoise);
    if (!m) return false;
    Memory mem(gpu, m->net.opt);
    const int s = m->scale;
    // The network sees this far around a pixel; without it the borders of the tiles would show.
    const int margin = detail == Detail::Fast ? 12 : 18; // even, as the small network looks at pixels in pairs
    // The largest layer keeps 64 half-precision planes, a few at a time.
    const double room = std::max(256., gpu.memory * (gpu.discrete ? 0.08 : 0.08)) * 1024 * 1024;
    const int side = std::clamp(int(std::sqrt(room / (64 * 2 * 6))), 128, 2048);
    const int cols = std::max(1, (w + side - 1) / side), rows = std::max(1, (h + side - 1) / side);

    ncnn::VkMat src, dst;
    {
        ncnn::VkCompute cmd(gpu.device);
        cmd.record_clone(pixels(in, w, h), src, mem.opt);
        if (src.empty() || cmd.submit_and_wait() != 0) return false;
    }
    dst.create(outW * outH, size_t(4), 1, mem.blob);
    if (dst.empty()) return false;
    for (int r = 0; r < rows; ++r) {
        for (int c = 0; c < cols; ++c) {
            const int x0 = w * c / cols / 2 * 2, x1 = c + 1 == cols ? w : w * (c + 1) / cols / 2 * 2;
            const int y0 = h * r / rows / 2 * 2, y1 = r + 1 == rows ? h : h * (r + 1) / rows / 2 * 2;
            const int tx = std::max(0, x0 - margin), ty = std::max(0, y0 - margin);
            const int tw = std::min(w, x1 + margin) - tx, th = std::min(h, y1 + margin) - ty;
            // Pixels of the picture whose centres lie in this tile: every pixel belongs to one tile.
            const auto edge = [](int v, int from, int to) { return int(std::lround(double(v) * to / from)); };
            const int dx0 = edge(x0, w, outW), dx1 = edge(x1, w, outW), dy0 = edge(y0, h, outH), dy1 = edge(y1, h, outH);
            ncnn::VkCompute cmd(gpu.device);
            ncnn::VkMat tile = planes(tw, th, 3, mem.opt), net;
            if (tile.empty()) return false;
            cmd.record_pipeline(m->load.get(), {src, tile}, {},
                                {num(w), num(h), num(tw), num(th), num(int(tile.cstep)), num(float(tx)), num(float(ty)), num(1.f), num(1.f), num(tw), num(th)}, area(tw, th));
            ncnn::Extractor ex = m->net.create_extractor();
            ex.set_blob_vkallocator(mem.blob);
            ex.set_workspace_vkallocator(mem.blob);
            ex.set_staging_vkallocator(mem.staging);
            ex.input("in", tile);
            if (ex.extract("out", net, cmd) != 0 || net.empty()) return false;
            if (net.elempack != 1) {
                ncnn::VkMat flat;
                gpu.device->convert_packing(net, flat, 1, cmd, mem.opt);
                net = flat;
            }
            cmd.record_pipeline(m->store.get(), {net, src, dst}, {},
                                {num(net.w), num(net.h), num(int(net.cstep)), num(w), num(h), num(outW), num(outH), num(dx0), num(dy0), num(dx1 - dx0), num(dy1 - dy0),
                                 num(float(tx * s)), num(float(ty * s)), num(strength), num(float(s))},
                                area(dx1 - dx0, dy1 - dy0));
            if (cmd.submit_and_wait() != 0) return false;
        }
    }
    ncnn::VkCompute cmd(gpu.device);
    ncnn::Mat back;
    cmd.record_clone(dst, back, mem.opt);
    if (cmd.submit_and_wait() != 0 || back.empty()) return false;
    memcpy(out, back.data, size_t(outW) * outH * 4);
    return true;
}

bool betweenOn(Gpu &gpu, const uint8_t *a, const uint8_t *b, int w, int h, float t, uint8_t *out, int outW, int outH, int workW, int workH)
{
    Loaded *m = interpolator(gpu);
    if (!m) return false;
    Memory mem(gpu, m->net.opt);
    const int pw = (workW + 63) / 64 * 64, ph = (workH + 63) / 64 * 64;
    ncnn::VkCompute cmd(gpu.device);
    ncnn::VkMat srcA, srcB, one = planes(pw, ph, 3, mem.opt), two = planes(pw, ph, 3, mem.opt), when = planes(pw, ph, 1, mem.opt), net, dst;
    cmd.record_clone(pixels(a, w, h), srcA, mem.opt);
    cmd.record_clone(pixels(b, w, h), srcB, mem.opt);
    dst.create(outW * outH, size_t(4), 1, mem.blob);
    if (srcA.empty() || srcB.empty() || one.empty() || two.empty() || when.empty() || dst.empty()) return false;
    const float kx = float(w) / workW, ky = float(h) / workH;
    for (int i = 0; i < 2; ++i) {
        const ncnn::VkMat &to = i ? two : one;
        cmd.record_pipeline(m->load.get(), {i ? srcB : srcA, to}, {},
                            {num(w), num(h), num(pw), num(ph), num(int(to.cstep)), num(0.f), num(0.f), num(kx), num(ky), num(workW), num(workH)}, area(pw, ph));
    }
    cmd.record_pipeline(m->fill.get(), {when}, {}, {num(pw), num(ph), num(t)}, area(pw, ph));
    ncnn::Extractor ex = m->net.create_extractor();
    ex.set_blob_vkallocator(mem.blob);
    ex.set_workspace_vkallocator(mem.blob);
    ex.set_staging_vkallocator(mem.staging);
    ex.input("in0", one);
    ex.input("in1", two);
    ex.input("in2", when);
    if (ex.extract("out0", net, cmd) != 0 || net.empty()) return false;
    if (net.elempack != 1) {
        ncnn::VkMat flat;
        gpu.device->convert_packing(net, flat, 1, cmd, mem.opt);
        net = flat;
    }
    // The padded part to the right and below is cut off by the scale: the source here is workW×workH.
    cmd.record_pipeline(m->store.get(), {net, srcA, dst}, {},
                        {num(net.w), num(net.h), num(int(net.cstep)), num(w), num(h), num(outW), num(outH), num(0), num(0), num(outW), num(outH), num(0.f), num(0.f), num(1.f),
                         num(1.f / kx)},
                        area(outW, outH));
    ncnn::Mat back;
    cmd.record_clone(dst, back, mem.opt);
    if (cmd.submit_and_wait() != 0 || back.empty()) return false;
    memcpy(out, back.data, size_t(outW) * outH * 4);
    return true;
}

} // namespace

void setModels(const std::string &path) { folder = path; }
const std::string &modelFolder() { return folder; }
bool haveUpscale() { return Npu::get().ready() || !Pool::get().cards().empty(); }
bool haveMotion() { return !Pool::get().cards().empty(); }

/// A test of one card leaves the module alone.
static bool useNpu() { return !getenv("FAVOR_CUT_GPU") && Npu::get().ready(); }

bool upscale(const uint8_t *in, int w, int h, uint8_t *out, int outW, int outH, Detail detail, float denoise, float strength)
{
    // The small network belongs to the neural module; a card helps out when it would be ready sooner.
    if (detail == Detail::Live && useNpu()) {
        upscaleStarted(); // measures the cards, too
        const double size = w * h / 1e6, onNpu = Npu::get().wait(size), onCards = Pool::get().wait(upscaleName(detail), size);
        if ((onNpu == 0 || onCards == 0 || onNpu <= onCards) && Npu::get().upscale(in, w, h, out, outW, outH, strength)) return true;
    }
    return Pool::get().run(upscaleName(detail), w * h / 1e6, [&](Gpu &gpu) { return upscaleOn(gpu, in, w, h, out, outW, outH, detail, denoise, strength); });
}

bool between(const uint8_t *a, const uint8_t *b, int w, int h, float t, uint8_t *out, int outW, int outH, int workW, int workH)
{
    return Pool::get().run("motion", workW * workH / 1e6, [&](Gpu &gpu) { return betweenOn(gpu, a, b, w, h, t, out, outW, outH, workW, workH); });
}

double upscaleWithin(Detail detail, double ms)
{
    const double cards = Pool::get().within(upscaleName(detail), ms);
    return detail == Detail::Live && useNpu() ? std::max(cards, Npu::get().within(ms)) : cards;
}
double motionWithin(double ms) { return Pool::get().within("motion", ms); }

/// Runs the work once in the background; true when it is over.
static bool started(std::atomic<int> &state, void (*work)())
{
    int idle = 0;
    if (state.compare_exchange_strong(idle, 1))
        std::thread([&state, work] {
            work();
            state = 2;
        }).detach();
    return state == 2;
}

bool upscaleStarted()
{
    static std::atomic<int> state{0};
    return started(state, [] {
        // The first run builds the programs of the card, the next ones tell its speed.
        const int w = 320, h = 180;
        std::vector<uint8_t> a(size_t(w) * h * 4, 128), b(a.size() * 4);
        const auto run = [&](Detail d) {
            for (int i = 0; i < 3; ++i)
                Pool::get().run(upscaleName(d), w * h / 1e6, [&](Gpu &gpu) { return upscaleOn(gpu, a.data(), w, h, b.data(), w * 2, h * 2, d, 0.3f, 1); });
        };
        if (useNpu())
            for (int i = 0; i < 3; ++i) Npu::get().upscale(a.data(), w, h, b.data(), w * 2, h * 2, 1);
        run(Detail::Live);
        // On a slow card the large networks would keep it busy for seconds, and the film with it: they are for a still picture there.
        if (Pool::get().within(upscaleName(Detail::Live), 1000) > 12) {
            run(Detail::Fast);
            run(Detail::Fine);
        }
        Pool::get().guess(upscaleName(Detail::Fast), upscaleName(Detail::Live), 12);
        Pool::get().guess(upscaleName(Detail::Fine), upscaleName(Detail::Live), 22);
    });
}

bool motionStarted()
{
    static std::atomic<int> state{0};
    return started(state, [] {
        const int w = 320, h = 192;
        std::vector<uint8_t> a(size_t(w) * h * 4, 128), b(a.size());
        for (int i = 0; i < 3; ++i) between(a.data(), a.data(), w, h, 0.5f, b.data(), w, h, w, h);
    });
}

} // namespace favor
