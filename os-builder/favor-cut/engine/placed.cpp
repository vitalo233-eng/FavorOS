// SPDX-License-Identifier: GPL-3.0-or-later
#include "placed.h"
#include <chrono>
#include <unistd.h>
#include <thread>
#include <cpu.h>
#include <ctime>
#include <filesystem>
#include <sstream>

namespace favor {

struct Placed::Net {
    ncnn::Net net;
    std::string weights; // the network may point into it
};

Placed::Placed(std::string kind, std::string file, std::function<std::string()> weights)
    : m_kind(std::move(kind)), m_file(std::move(file)), m_weights(std::move(weights))
{
}

Placed::Net *Placed::load(const Gpu *gpu)
{
    std::lock_guard<std::mutex> g(m_loading);
    auto &n = m_nets[gpu ? gpu->key : std::string()];
    if (n) return n.get();
    auto m = std::make_shared<Net>();
    ncnn::Option &o = m->net.opt;
    o.use_vulkan_compute = gpu != nullptr;
    // Half of the good cores: the film is also read, drawn and written.
    o.num_threads = gpu ? 1 : std::clamp(ncnn::get_big_cpu_count() / 2, 2, 8);
    if (gpu) {
        o.use_fp16_packed = o.use_fp16_storage = o.use_fp16_arithmetic = true;
        m->net.set_vulkan_device(gpu->index);
    }
    m->weights = m_weights ? m_weights() : readFile(m_file + ".bin");
    const unsigned char *mem = reinterpret_cast<const unsigned char *>(m->weights.data());
    ncnn::DataReaderFromMemory reader(mem);
    if (m->weights.empty() || m->net.load_param_mem(readFile(m_file + ".param").c_str()) != 0 || m->net.load_model(reader) != 0) return nullptr;
    return (n = m).get();
}

bool Placed::runOn(const Gpu *gpu, const In &in, const std::vector<const char *> &names, std::vector<ncnn::Mat> &out)
{
    Net *m = load(gpu);
    if (!m) return false;
    ncnn::Extractor ex = m->net.create_extractor();
    std::unique_ptr<Memory> mem;
    if (gpu) {
        mem = std::make_unique<Memory>(*gpu, m->net.opt);
        ex.set_blob_vkallocator(mem->blob);
        ex.set_workspace_vkallocator(mem->blob);
        ex.set_staging_vkallocator(mem->staging);
    }
    for (const auto &[name, mat] : in) ex.input(name, mat);
    out.resize(names.size());
    for (size_t i = 0; i < names.size(); ++i) {
        ncnn::Mat got;
        if (ex.extract(names[i], got) != 0 || got.empty()) return false;
        out[i] = got.clone(); // its memory goes with the extractor
    }
    return true;
}

/// What was measured is kept for two weeks: an export starts many programs, and every one of them would begin with a test.
static std::string notes(const std::string &kind)
{
    const char *cache = getenv("XDG_CACHE_HOME"), *home = getenv("HOME");
    if ((!cache || !*cache) && (!home || !*home)) return {};
    return (cache && *cache ? std::string(cache) : std::string(home) + "/.cache") + "/favor-cut/speed-" + kind;
}

bool Placed::recall()
{
    std::ifstream f(notes(m_kind));
    long when = 0;
    double own = 0;
    if (!(f >> when >> own) || own <= 0 || std::abs(double(time(nullptr) - when)) > 14 * 86400) return false;
    std::map<std::string, double> cards;
    std::string key;
    for (double ms; f >> key >> ms;) cards[key] = ms;
    // Another card in the machine, or one allowed since: measured anew.
    const auto now = Pool::get().cards();
    for (const Gpu *g : now)
        if (!cards.count(g->key)) return false;
    for (const Gpu *g : now) Pool::get().set(*g, m_kind, cards[g->key]);
    m_slow = own;
    return true;
}

void Placed::remember()
{
    const std::string file = notes(m_kind), draft = file + "." + std::to_string(getpid());
    if (file.empty()) return;
    std::error_code e;
    std::filesystem::create_directories(std::filesystem::path(file).parent_path(), e);
    {
        std::ofstream f(draft);
        f << time(nullptr) << ' ' << m_slow.load() << '\n';
        for (const Gpu *g : Pool::get().cards())
            // A card that was never tried is as slow as it would have to be not to be taken.
            f << g->key << ' ' << (Pool::get().speedOf(*g, m_kind) > 0 ? Pool::get().speedOf(*g, m_kind) : m_slow * 4) << '\n';
    }
    std::filesystem::rename(draft, file, e);
}

bool Placed::ready(const std::function<In()> &sample, double megapixels, const char *out, bool wait)
{
    if (m_state == 2) return true;
    const auto work = [this, sample, megapixels, out, wait] {
        std::lock_guard<std::mutex> g(m_measuring);
        if (m_state == 2) return;
        if (recall()) {
            m_state = 2;
            return;
        }
        const In in = sample();
        std::vector<ncnn::Mat> got;
        const auto time = [&](const Gpu *gpu) {
            const auto t = std::chrono::steady_clock::now();
            const bool ok = runOn(gpu, in, {out}, got);
            return ok ? std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t).count() : 1e9;
        };
        double best = 1e9;
        for (int i = 0; i < 3; ++i) best = std::min(best, time(nullptr));
        m_slow = best / megapixels;
        // The processor is known and may begin; the card is tried behind it.
        if (!wait && best < 1e8) m_state = 2;
        // A card inside the processor is behind it here, and while it is tried nothing else is drawn. On ARM it is the other way round.
#if defined(__x86_64__)
        const auto cards = Pool::get().cards();
        if (!wait && std::none_of(cards.begin(), cards.end(), [](const Gpu *g) { return g->discrete; })) {
            remember();
            return;
        }
#endif
        // The first run builds the programs of the card. One that is far behind is not asked again.
        for (int i = 0; i < 3; ++i) {
            Pool::get().run(m_kind, megapixels, [&](Gpu &gpu) { return runOn(&gpu, in, {out}, got); });
            if (i && Pool::get().cards().size() < 2 && Pool::get().wait(m_kind, megapixels) > 3 * best) break;
        }
        if (getenv("FAVOR_CUT_DEBUG")) fprintf(stderr, "PLACE %s: processor %.0f, card %.0f ms\n", m_kind.c_str(), best, Pool::get().wait(m_kind, megapixels));
        remember();
        m_state = 2;
    };
    if (wait) {
        work();
        return true;
    }
    int idle = 0;
    if (m_state.compare_exchange_strong(idle, 1)) std::thread(work).detach();
    return m_state == 2;
}

bool Placed::run(const In &in, const std::vector<const char *> &names, std::vector<ncnn::Mat> &out, double megapixels)
{
    const double card = Pool::get().wait(m_kind, megapixels), own = m_slow * megapixels * (1 + m_busy);
    const auto processor = [&] {
        ++m_busy;
        const auto t = std::chrono::steady_clock::now();
        const bool ok = runOn(nullptr, in, names, out);
        if (m_slow > 0) m_slow = m_slow * 0.9 + 0.1 * std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t).count() / megapixels;
        --m_busy;
        return ok;
    };
    if (own > 0 && (card <= 0 || own < card)) return processor();
    return Pool::get().run(m_kind, megapixels, [&](Gpu &gpu) { return runOn(&gpu, in, names, out); }) || processor();
}

void Placed::like(const Placed &other)
{
    if (m_state != 2) m_slow = other.m_slow.load();
    m_state = 2;
}

double Placed::within(double ms)
{
    return std::max(Pool::get().within(m_kind, ms), m_slow > 0 ? ms / m_slow : 0.);
}

ncnn::Mat shrunk(const uint8_t *rgba, int w, int h, int nw, int nh, bool bgr255)
{
    ncnn::Mat m(nw, nh, 3);
    if (m.empty()) return m;
    const double kx = double(w) / nw, ky = double(h) / nh;
    const int sx = std::clamp(int(std::ceil(kx)), 1, 6), sy = std::clamp(int(std::ceil(ky)), 1, 6);
    const float part = (bgr255 ? 1.f : 1.f / 255) / (sx * sy);
#pragma omp parallel for num_threads(4)
    for (int y = 0; y < nh; ++y) {
        float *to[3] = {m.channel(bgr255 ? 2 : 0).row(y), m.channel(1).row(y), m.channel(bgr255 ? 0 : 2).row(y)};
        for (int x = 0; x < nw; ++x) {
            float sum[3] = {0, 0, 0};
            for (int j = 0; j < sy; ++j) {
                const float fy = std::clamp(float((y + (j + 0.5) / sy) * ky - 0.5), 0.f, float(h - 1));
                const int y0 = int(fy), y1 = std::min(y0 + 1, h - 1);
                const float v = fy - y0;
                for (int i = 0; i < sx; ++i) {
                    const float fx = std::clamp(float((x + (i + 0.5) / sx) * kx - 0.5), 0.f, float(w - 1));
                    const int x0 = int(fx), x1 = std::min(x0 + 1, w - 1);
                    const float u = fx - x0;
                    const uint8_t *a = rgba + (size_t(y0) * w + x0) * 4, *b = rgba + (size_t(y0) * w + x1) * 4, *c = rgba + (size_t(y1) * w + x0) * 4, *d = rgba + (size_t(y1) * w + x1) * 4;
                    for (int k = 0; k < 3; ++k) sum[k] += (a[k] * (1 - u) + b[k] * u) * (1 - v) + (c[k] * (1 - u) + d[k] * u) * v;
                }
            }
            for (int k = 0; k < 3; ++k) to[k][x] = sum[k] * part;
        }
    }
    return m;
}

} // namespace favor
