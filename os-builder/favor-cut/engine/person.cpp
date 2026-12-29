// The person is found by Robust Video Matting, a network that remembers the frames before: the edge does not tremble.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "person.h"
#include "placed.h"
#include "shaders.h"
#include <map>

namespace favor {

struct PersonMemory::Data {
    std::mutex lock;
    int position = -1000, w = 0, h = 0;
    ncnn::Mat r[4];
};
PersonMemory::PersonMemory() : d(new Data) {}
PersonMemory::~PersonMemory() = default;

namespace {

Placed &network()
{
    static Placed n("person", "person");
    return n;
}

struct Programs {
    std::unique_ptr<ncnn::Pipeline> shrink, lens, over;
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
    m->shrink = pipeline(gpu.device, shader_shrink, m->opt);
    m->lens = pipeline(gpu.device, shader_lens, m->opt);
    m->over = pipeline(gpu.device, shader_person, m->opt);
    if (!m->shrink || !m->lens || !m->over) return nullptr;
    return (known[gpu.key] = std::move(m)).get();
}

void forget(ncnn::Mat (&r)[4], int nw, int nh)
{
    static constexpr int planesOf[] = {16, 20, 40, 64};
    for (int i = 0; i < 4; ++i) {
        r[i].create(nw >> (i + 1), nh >> (i + 1), planesOf[i]);
        r[i].fill(0.f);
    }
}

/// The eight numbers for every small pixel.
bool look_for(const uint8_t *in, int w, int h, PersonMemory::Data &before, int position, int nw, int nh, ncnn::Mat &field)
{
    // Neighbours help; after a jump the network looks at the same frame a few times instead.
    const bool goes = before.w == nw && before.h == nh && std::abs(position - before.position) <= 6;
    if (!goes) forget(before.r, nw, nh);
    before.position = -1000;
    const ncnn::Mat small = shrunk(in, w, h, nw, nh);
    std::vector<ncnn::Mat> got;
    for (int turn = goes ? 1 : 3; turn > 0; --turn) {
        if (!network().run({{"in0", small}, {"in1", before.r[0]}, {"in2", before.r[1]}, {"in3", before.r[2]}, {"in4", before.r[3]}}, {"out0", "out1", "out2", "out3", "out4"}, got, nw * nh / 1e6)) return false;
        for (int i = 0; i < 4; ++i) before.r[i] = got[i + 1];
    }
    field = got[0];
    before.position = position;
    before.w = nw;
    before.h = nh;
    return true;
}

ncnn::VkMat colours(int w, int h, const Memory &mem)
{
    ncnn::VkMat m;
    m.create(w * h, size_t(16), 1, mem.blob);
    return m;
}

bool paint(Gpu &gpu, const uint8_t *in, int w, int h, uint8_t *out, const PersonLook &look, const ncnn::Mat &found)
{
    Programs *m = programs(gpu);
    if (!m) return false;
    Memory mem(gpu, m->opt);
    ncnn::VkCompute cmd(gpu.device);
    ncnn::VkMat src, field, dst, first, blurred;
    cmd.record_clone(pixels(in, w, h), src, mem.opt);
    cmd.record_upload(found, field, mem.opt);
    if (src.empty() || field.empty()) return false;
    field = flat(gpu, field, cmd, mem.opt);
    dst.create(w * h, size_t(4), 1, mem.blob);
    int bw = 0, bh = 0;
    const float radius = look.blur * look.blur * 0.07f * std::max(w, h);
    if (look.mode == 1 && radius > 0.5f) {
        // The wider the disc, the smaller the picture it is drawn in: always as many points as the eye needs.
        const float k = std::min(1.f, 13.f / radius);
        bw = std::max(16, int(w * k));
        bh = std::max(16, int(h * k));
        first = colours(bw, bh, mem);
        blurred = colours(bw, bh, mem);
        if (first.empty() || blurred.empty()) return false;
        cmd.record_pipeline(m->shrink.get(), {src, field, first}, {}, {num(field.w), num(field.h), num(int(field.cstep)), num(w), num(h), num(bw), num(bh), num(3.f)}, area(bw, bh));
        cmd.record_pipeline(m->lens.get(), {first, blurred}, {}, {num(bw), num(bh), num(radius * k), num(std::clamp(int(radius * k * radius * k * 1.1f), 12, 180))}, area(bw, bh));
    } else {
        blurred = colours(1, 1, mem);
    }
    if (dst.empty() || blurred.empty()) return false;
    cmd.record_pipeline(m->over.get(), {src, field, blurred, dst}, {},
                        {num(field.w), num(field.h), num(int(field.cstep)), num(w), num(h), num(bw), num(bh), num(look.mode), num(look.grow), num(look.hard), num(look.light), num(look.grey),
                         num(look.colour[0]), num(look.colour[1]), num(look.colour[2])},
                        area(w, h));
    ncnn::Mat back;
    cmd.record_clone(dst, back, mem.opt);
    if (cmd.submit_and_wait() != 0 || back.empty()) return false;
    memcpy(out, back.data, size_t(w) * h * 4);
    return true;
}

void shape(int longSide, int w, int h, int &nw, int &nh)
{
    const double k = std::min(1., double(longSide) / std::max(w, h));
    nw = std::max(96, int(std::lround(w * k / 32)) * 32);
    nh = std::max(96, int(std::lround(h * k / 32)) * 32);
}

} // namespace

bool havePerson() { return haveMotion(); }

bool person(const uint8_t *in, int w, int h, uint8_t *out, const PersonLook &look, PersonMemory &memory, int position, int longSide)
{
    int nw, nh;
    shape(longSide, w, h, nw, nh);
    ncnn::Mat field;
    {
        std::lock_guard<std::mutex> g(memory.d->lock);
        if (!look_for(in, w, h, *memory.d, position, nw, nh, field)) return false;
    }
    return Pool::get().run("person-paint", w * h / 1e6, [&](Gpu &gpu) { return paint(gpu, in, w, h, out, look, field); });
}

int personWithin(double ms, int w, int h)
{
    const double can = network().within(ms);
    return can <= 0 ? 0 : int(std::sqrt(can * 1e6 * std::max(w, h) / std::max(1, std::min(w, h))));
}

bool personReady(bool wait)
{
    return network().ready([] {
        ncnn::Mat small(512, 288, 3), r[4];
        small.fill(0.5f);
        forget(r, 512, 288);
        return Placed::In{{"in0", small}, {"in1", r[0]}, {"in2", r[1]}, {"in3", r[2]}, {"in4", r[3]}};
    }, 512 * 288 / 1e6, "out0", wait);
}

} // namespace favor
