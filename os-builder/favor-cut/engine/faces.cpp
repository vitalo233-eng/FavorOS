// Faces are found by YuNet, a network so small that the processor does it in passing.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "faces.h"
#include "placed.h"
#include "shaders.h"

namespace favor {

struct FaceMemory::Data {
    std::mutex lock;
    int position = -1000;
    std::vector<Face> known;
};
FaceMemory::FaceMemory() : d(new Data) {}
FaceMemory::~FaceMemory() = default;

namespace {

ncnn::Net *network()
{
    static std::string weights;
    static std::unique_ptr<ncnn::Net> net = [] {
        auto n = std::make_unique<ncnn::Net>();
        n->opt.num_threads = 4;
        weights = readFile("faces.bin");
        const unsigned char *mem = reinterpret_cast<const unsigned char *>(weights.data());
        ncnn::DataReaderFromMemory reader(mem);
        if (weights.empty() || n->load_param_mem(readFile("faces.param").c_str()) != 0 || n->load_model(reader) != 0) n.reset();
        return n;
    }();
    return net.get();
}

float common(const Face &a, const Face &b)
{
    const float w = std::min(a.x + a.w, b.x + b.w) - std::max(a.x, b.x), h = std::min(a.y + a.h, b.y + b.h) - std::max(a.y, b.y);
    return w <= 0 || h <= 0 ? 0 : w * h / (a.w * a.h + b.w * b.h - w * h);
}

ncnn::Pipeline *program(const Gpu &gpu)
{
    static std::mutex loading;
    static std::map<std::string, std::unique_ptr<ncnn::Pipeline>> known;
    std::lock_guard<std::mutex> g(loading);
    auto &p = known[gpu.key];
    if (!p) {
        ncnn::Option o;
        o.use_vulkan_compute = o.use_fp16_packed = o.use_fp16_storage = o.use_fp16_arithmetic = true;
        p = pipeline(gpu.device, shader_faces, o);
    }
    return p.get();
}

/// The colour of the cheeks and the nose.
void skinOf(const uint8_t *in, int w, int h, const Face &f, float *c)
{
    const float ex = (f.points[0] + f.points[2]) / 2, ey = (f.points[1] + f.points[3]) / 2, mx = (f.points[6] + f.points[8]) / 2, my = (f.points[7] + f.points[9]) / 2;
    std::vector<int> all[3];
    for (const float side : {-1.f, 1.f})
        for (int i = 0; i < 49; ++i) {
            const float px = (ex + mx) / 2 + side * f.w * 0.21f + (i % 7 - 3) * f.w * 0.022f, py = ey + (my - ey) * 0.58f + (i / 7 - 3) * f.h * 0.018f;
            const int x = std::clamp(int(px * w), 0, w - 1), y = std::clamp(int(py * h), 0, h - 1);
            for (int k = 0; k < 3; ++k) all[k].push_back(in[(size_t(y) * w + x) * 4 + k]);
        }
    for (int k = 0; k < 3; ++k) {
        std::nth_element(all[k].begin(), all[k].begin() + 49, all[k].end());
        c[k] = all[k][49] / 255.f;
    }
}

} // namespace

bool haveFaces() { return network() && haveMotion(); }

std::vector<Face> findFaces(const uint8_t *in, int w, int h, int longSide, float sure)
{
    std::vector<Face> found;
    ncnn::Net *net = network();
    if (!net) return found;
    const double k = std::min(1., double(longSide) / std::max(w, h));
    const int nw = std::max(64, int(std::ceil(w * k / 32)) * 32), nh = std::max(64, int(std::ceil(h * k / 32)) * 32);
    ncnn::Extractor ex = net->create_extractor();
    ex.input("input", shrunk(in, w, h, nw, nh, true));
    for (const int s : {8, 16, 32}) {
        ncnn::Mat m[4];
        const char *names[] = {"cls_", "obj_", "bbox_", "kps_"};
        for (int i = 0; i < 4; ++i)
            if (ex.extract((names[i] + std::to_string(s)).c_str(), m[i]) != 0) return {};
        for (int y = 0; y < m[0].h; ++y)
            for (int x = 0; x < m[0].w; ++x) {
                const float score = std::sqrt(std::clamp(m[0].channel(0).row(y)[x], 0.f, 1.f) * std::clamp(m[1].channel(0).row(y)[x], 0.f, 1.f));
                if (score < sure) continue;
                Face f;
                f.sure = score;
                f.w = std::exp(m[2].channel(2).row(y)[x]) * s / nw;
                f.h = std::exp(m[2].channel(3).row(y)[x]) * s / nh;
                f.x = (x + m[2].channel(0).row(y)[x]) * s / nw - f.w / 2;
                f.y = (y + m[2].channel(1).row(y)[x]) * s / nh - f.h / 2;
                for (int i = 0; i < 5; ++i) {
                    f.points[i * 2] = (x + m[3].channel(i * 2).row(y)[x]) * s / nw;
                    f.points[i * 2 + 1] = (y + m[3].channel(i * 2 + 1).row(y)[x]) * s / nh;
                }
                found.push_back(f);
            }
    }
    std::sort(found.begin(), found.end(), [](const Face &a, const Face &b) { return a.sure > b.sure; });
    std::vector<Face> best;
    for (const Face &f : found)
        if (best.size() < 24 && std::none_of(best.begin(), best.end(), [&](const Face &g) { return common(f, g) > 0.3f; })) best.push_back(f);
    return best;
}

bool faces(const uint8_t *in, int w, int h, uint8_t *out, const FaceLook &look, FaceMemory &memory, int position, int longSide)
{
    std::vector<Face> now;
    {
        FaceMemory::Data &m = *memory.d;
        std::lock_guard<std::mutex> g(m.lock);
        const int away = std::abs(position - m.position);
        if (away > 0 || m.known.empty()) {
            // A face to be hidden must not flash up: one that is lost for a moment stays covered where it was.
            std::vector<Face> found = findFaces(in, w, h, longSide, 0.35f);
            if (away <= 6) {
                for (Face &old : m.known) {
                    auto it = std::max_element(found.begin(), found.end(), [&](const Face &a, const Face &b) { return common(old, a) < common(old, b); });
                    if (it != found.end() && common(old, *it) > 0.15f) {
                        // Trembles are taken away, real movements are not.
                        const float moved = (std::fabs(it->x - old.x) + std::fabs(it->y - old.y)) / std::max(0.001f, old.w), k = std::clamp(0.35f + moved * 8, 0.f, 1.f);
                        const auto to = [k](float &a, float b) { a = b + (a - b) * k; };
                        to(it->x, old.x);
                        to(it->y, old.y);
                        to(it->w, old.w);
                        to(it->h, old.h);
                        for (int i = 0; i < 10; ++i) to(it->points[i], old.points[i]);
                        it->seen = std::min(1.f, old.seen + 0.34f);
                    } else if (old.missed < 10) {
                        Face f = old;
                        ++f.missed;
                        f.seen = f.missed > 6 ? f.seen * 0.6f : f.seen;
                        found.push_back(f);
                    }
                }
            }
            // A new one has to be certain; one that was there before may turn away or be half hidden.
            const float certain = look.mode < 3 ? 0.68f : 0.75f;
            std::erase_if(found, [&](const Face &f) { return f.sure < certain && std::none_of(m.known.begin(), m.known.end(), [&](const Face &old) { return away <= 6 && common(old, f) > 0.15f; }); });
            m.known = found;
            m.position = position;
        }
        now = m.known;
    }
    if (!now.empty() && look.who) {
        const auto main = std::max_element(now.begin(), now.end(), [](const Face &a, const Face &b) { return a.w * a.h < b.w * b.h; });
        if (look.who == 1) now.erase(main);
        else now = {*main};
    }
    if (now.empty()) {
        memcpy(out, in, size_t(w) * h * 4);
        return true;
    }
    ncnn::Mat list(int(now.size()) * 5, size_t(16), 1);
    float *v = list;
    for (const Face &f : now) {
        const float dx = (f.points[2] - f.points[0]) * w, dy = (f.points[3] - f.points[1]) * h, l = std::max(1.f, std::hypot(dx, dy));
        // The box ends at the brows and the chin; what is to be covered is the whole head.
        const float bigger = look.mode < 3 ? 0.68f * look.size : 0.62f, up = look.mode < 3 ? 0.06f : 0.03f;
        const float one[16] = {(f.x + f.w / 2) * w, (f.y + f.h * (0.5f - up)) * h, f.w * w * bigger, f.h * h * bigger, dx / l, dy / l, f.seen, 0,
                               f.points[0] * w, f.points[1] * h, f.points[2] * w, f.points[3] * h, 0, 0, 0, 0};
        memcpy(v, one, sizeof one);
        skinOf(in, w, h, f, v + 12);
        const float mouth[4] = {f.points[6] * w, f.points[7] * h, f.points[8] * w, f.points[9] * h};
        memcpy(v + 16, mouth, sizeof mouth);
        v += 20;
    }
    return Pool::get().run("faces", w * h / 1e6, [&](Gpu &gpu) {
        ncnn::Pipeline *p = program(gpu);
        if (!p) return false;
        ncnn::Option o;
        o.use_vulkan_compute = o.use_fp16_packed = o.use_fp16_storage = o.use_fp16_arithmetic = true;
        Memory mem(gpu, o);
        ncnn::VkCompute cmd(gpu.device);
        ncnn::VkMat src, which, dst;
        cmd.record_clone(pixels(in, w, h), src, mem.opt);
        cmd.record_clone(list, which, mem.opt);
        dst.create(w * h, size_t(4), 1, mem.blob);
        if (src.empty() || which.empty() || dst.empty()) return false;
        cmd.record_pipeline(p, {src, which, dst}, {}, {num(w), num(h), num(int(now.size())), num(look.mode), num(look.amount), num(look.texture), num(look.even), num(look.light), num(look.eyes)}, area(w, h));
        ncnn::Mat done;
        cmd.record_clone(dst, done, mem.opt);
        if (cmd.submit_and_wait() != 0 || done.empty()) return false;
        memcpy(out, done.data, size_t(w) * h * 4);
        return true;
    });
}

} // namespace favor
