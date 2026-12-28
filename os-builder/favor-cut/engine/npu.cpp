// SPDX-License-Identifier: GPL-3.0-or-later
#include "npu.h"
#include "hardware.h"
#include "neural.h"
extern "C" {
#include "npu/net.h"
#include "npu/proto.h"
}
#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <fstream>
#include <iterator>
#include <thread>
#include <unistd.h>
#include <vector>

namespace favor {

namespace {

double nowMs() { return std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now().time_since_epoch()).count(); }

/// Memory on a border of 4 KiB, taken from whoever hands it out.
struct Block {
    uint8_t *data = nullptr;
    size_t size = 0;
};

} // namespace

class Npu::Link
{
public:
    virtual ~Link() = default;
    virtual std::string name() const = 0;
    /// Empty or what is wrong.
    virtual std::string start(const std::vector<uint8_t> &model) = 0;
    virtual bool run(int w, int h, const Block &in, const Block &out, Said &said) = 0;
    virtual void rest() {}
    virtual Block take(size_t size) = 0;
    virtual void give(Block &block) = 0;

    /// Buffers for a picture, kept while the size stays the same. Two: while the module counts one picture,
    /// the processor prepares the next or finishes the one before.
    struct Room {
        Block in, out;
        int w = 0, h = 0;
        bool busy = false;
    };
    Room rooms[2];

    bool fit(Room &r, int w, int h)
    {
        if (w == r.w && h == r.h) return true;
        give(r.in), give(r.out);
        r.w = r.h = 0;
        r.in = take(net_in_bytes(w, h));
        r.out = take(net_out_bytes(w, h));
        if (!r.in.data || !r.out.data) return false;
        memset(r.in.data, 0, r.in.size);
        r.w = w, r.h = h;
        return true;
    }

protected:
    void clear()
    {
        for (Room &r : rooms) give(r.in), give(r.out);
    }
};

namespace {

/// Hexagon of a Snapdragon, over FastRPC. The library is that of quic/fastrpc (BSD-3-Clause); what is used of it is declared here.
class Hexagon : public Npu::Link
{
public:
    static std::unique_ptr<Hexagon> find()
    {
        bool device = false;
        for (const char *node : {"/dev/fastrpc-cdsp", "/dev/fastrpc-cdsp-secure"}) device |= access(node, F_OK) == 0;
        if (!device) return nullptr;
        return std::unique_ptr<Hexagon>(new Hexagon);
    }

    ~Hexagon() override
    {
        clear();
        if (m_handle) m_close(m_handle);
    }

    std::string name() const override
    {
        char text[32] = "Hexagon";
        if (m_version & 0xff) snprintf(text, sizeof text, "Hexagon v%x", m_version & 0xff);
        return text;
    }

    std::string start(const std::vector<uint8_t> &model) override
    {
        if (!m_lib) return "libcdsprpc.so.1 is missing";
        if (!m_session || !m_open || !m_invoke || !m_close) return "libcdsprpc.so.1 is too old";
        if (access("/dev/fastrpc-cdsp", R_OK | W_OK) != 0 && access("/dev/fastrpc-cdsp-secure", R_OK | W_OK) != 0) return "no permission for /dev/fastrpc-cdsp";
        struct { int domain, enable; } own{3, 1}; // our program is not signed by the maker of the chip
        if (m_session(2 /* DSPRPC_CONTROL_UNSIGNED_MODULE */, &own, sizeof own) != 0) return "the module takes signed programs only";
        const int rc = m_open("file:///" FAVOR_SKEL "?" FAVOR_SKEL_ENTRY "&_modver=1.0&_dom=cdsp", &m_handle);
        if (rc != 0) {
            m_handle = 0;
            char text[64];
            snprintf(text, sizeof text, "the module did not start our program (0x%x)", unsigned(rc));
            return text;
        }
        Block file = take(model.size());
        if (!file.data) return "no memory";
        memcpy(file.data, model.data(), model.size());
        favor_said said{};
        Arg a[2] = {buffer(file.data, model.size()), buffer(&said, sizeof said)};
        const int error = m_invoke(m_handle, RPC_WORD(CALL_MODEL, 1, 1), a);
        give(file);
        return error || said.error ? "the module refused the network (" + std::to_string(error) + ", " + std::to_string(said.error) + ")" : std::string();
    }

    bool run(int w, int h, const Block &from, const Block &to, Npu::Said &told) override
    {
        favor_work work{uint32_t(w), uint32_t(h), m_threads, m_power};
        favor_said said{};
        Arg a[4] = {buffer(&work, sizeof work), buffer(from.data, net_in_bytes(w, h)), buffer(to.data, net_out_bytes(w, h)), buffer(&said, sizeof said)};
        const int error = m_invoke(m_handle, RPC_WORD(CALL_RUN, 2, 2), a);
        if (error || said.error) {
            fprintf(stderr, "favor: neural module: call %d, error %d\n", error, said.error);
            return false;
        }
        told = {said.ticks / 19200., int(said.threads), said.ticks ? said.cycles * 19.2 / said.ticks : 0};
        return true;
    }

    void rest() override
    {
        favor_work work{};
        favor_said said{};
        Arg a[2] = {buffer(&work, sizeof work), buffer(&said, sizeof said)};
        if (m_handle) m_invoke(m_handle, RPC_WORD(CALL_REST, 1, 1), a);
    }

    Block take(size_t size) override
    {
        void *p = m_alloc ? m_alloc(25 /* RPCMEM_HEAP_ID_SYSTEM */, 1 /* cached */, int(size)) : nullptr;
        return {static_cast<uint8_t *>(p), p ? size : 0};
    }
    void give(Block &b) override
    {
        if (b.data && m_free) m_free(b.data);
        b = {};
    }

private:
    union Arg {
        struct { void *data; size_t size; } buf;
        uint64_t handle;
    };
    static Arg buffer(void *p, size_t n)
    {
        Arg a;
        a.buf = {p, n};
        return a;
    }

    /// What is built for the module lies beside this library.
    static std::string home()
    {
        Dl_info info{};
        dladdr(reinterpret_cast<void *>(&Npu::get), &info);
        const std::string file = info.dli_fname ? info.dli_fname : "";
        return file.substr(0, file.rfind('/') + 1) + "favor-cut/npu";
    }

    /// The folders of the module's firmware. What it starts a program with (fastrpc_shell_unsigned_3) is taken only from the
    /// same build as the firmware, so it lies beside it.
    static std::string beside()
    {
        const auto line = [](const std::string &file) {
            std::ifstream in(file);
            std::string s;
            std::getline(in, s);
            return s;
        };
        std::string found;
        for (int i = 0; i < 16; ++i) {
            const std::string at = "/sys/class/remoteproc/remoteproc" + std::to_string(i) + "/";
            if (line(at + "name").find("cdsp") == std::string::npos) continue;
            const std::string file = line(at + "firmware"), folder = file.substr(0, file.rfind('/') + 1);
            for (const std::string &root : {line("/sys/module/firmware_class/parameters/path"), std::string("/lib/firmware/updates"), std::string("/lib/firmware")})
                if (!root.empty()) found += ";" + root + "/" + folder;
        }
        return found;
    }

    Hexagon()
    {
        // The library looks for programs of the module along this path: ours, then the starting program of the device.
        const char *own = getenv("FAVOR_CUT_NPU_PATH");
        const std::string folder = own ? own : home(), path = folder + beside() + ";/usr/lib/dsp/cdsp;/usr/lib/dsp";
        if (!getenv("DSP_LIBRARY_PATH")) setenv("DSP_LIBRARY_PATH", path.c_str(), 1);
        m_lib = dlopen("libcdsprpc.so.1", RTLD_NOW | RTLD_LOCAL);
        if (!m_lib) return;
        const auto get = [&](auto &f, const char *what) { f = reinterpret_cast<std::remove_reference_t<decltype(f)>>(dlsym(m_lib, what)); };
        get(m_session, "remote_session_control");
        get(m_open, "remote_handle64_open");
        get(m_invoke, "remote_handle64_invoke");
        get(m_close, "remote_handle64_close");
        get(m_alloc, "rpcmem_alloc");
        get(m_free, "rpcmem_free");
        int (*ask)(uint32_t, void *, uint32_t) = nullptr;
        get(ask, "remote_handle_control");
        struct { uint32_t domain, attribute, answer; } version{3, 6 /* ARCH_VER */, 0};
        if (ask && ask(2 /* DSPRPC_GET_DSP_INFO */, &version, sizeof version) == 0) m_version = version.answer;
        if (const char *p = getenv("FAVOR_CUT_NPU_POWER")) m_power = uint32_t(atoi(p));
        if (const char *p = getenv("FAVOR_CUT_NPU_THREADS")) m_threads = uint32_t(atoi(p));
    }

    void *m_lib = nullptr;
    int (*m_session)(uint32_t, void *, uint32_t) = nullptr;
    int (*m_open)(const char *, uint64_t *) = nullptr;
    int (*m_invoke)(uint64_t, uint32_t, Arg *) = nullptr;
    int (*m_close)(uint64_t) = nullptr;
    void *(*m_alloc)(int, uint32_t, int) = nullptr;
    void (*m_free)(void *) = nullptr;
    uint64_t m_handle = 0;
    uint32_t m_version = 0, m_power = 6, m_threads = 6;
};

/// The same counting on the processor: only to check the way a picture goes on a machine without a module (FAVOR_CUT_NPU=check).
class Check : public Npu::Link
{
public:
    std::string name() const override { return "Check"; }
    std::string start(const std::vector<uint8_t> &model) override
    {
        m_file = take(model.size());
        memcpy(m_file.data, model.data(), model.size());
        return net_read(&m_model, m_file.data, model.size()) ? "bad network" : "";
    }
    bool run(int w, int h, const Block &from, const Block &to, Npu::Said &told) override
    {
        const double t = nowMs();
        Block work = take(net_work_bytes(w, h));
        memset(work.data, 0, work.size);
        const int threads = std::min(cpuCount(), 16);
        for (int l = 0; l < m_model.layers; ++l) {
#pragma omp parallel num_threads(threads)
            {
                alignas(128) uint8_t look[NET_LOOK];
#pragma omp for schedule(dynamic, 4)
                for (int y = 0; y < h / 2; ++y) net_row(&m_model, l, y, w, h, from.data, work.data, to.data, look);
            }
        }
        give(work);
        told = {nowMs() - t, threads, 0};
        return true;
    }
    Block take(size_t size) override { return {static_cast<uint8_t *>(aligned_alloc(4096, (size + 4095) / 4096 * 4096)), size}; }
    void give(Block &b) override { free(b.data), b = {}; }
    ~Check() override { give(m_file), clear(); }

private:
    Block m_file;
    net_model m_model{};
};

void toPlanes(const uint8_t *rgba, int w, int h, uint8_t *to, int threads)
{
#pragma omp parallel for num_threads(threads)
    for (int y = 0; y < h; ++y) {
        const uint8_t *s = rgba + size_t(y) * w * 4;
        uint8_t *r = to + net_in_at(w, h, 0, y), *g = to + net_in_at(w, h, 1, y), *b = to + net_in_at(w, h, 2, y);
        for (int x = 0; x < w; ++x) r[x] = s[4 * x], g[x] = s[4 * x + 1], b[x] = s[4 * x + 2];
    }
}

/// The picture enlarged the plain way, twice, plus the detail; then brought to the size that was asked for.
void compose(const uint8_t *planes, const uint8_t *detail, int w, int h, uint8_t *rgba, int outW, int outH, float strength, int threads)
{
    const int W = 2 * w, H = 2 * h, amount = int(std::lround(strength * 16));
    const size_t stride = net_out_stride(w);
    // A row of the enlarged picture, 16 units for one. Points lie at 1/4 and 3/4 between those of the source; the border repeats.
    const auto row = [&](int c, int y, int16_t *to) {
        const int near = y / 2, far = std::clamp(y & 1 ? near + 1 : near - 1, 0, h - 1);
        const uint8_t *a = planes + net_in_at(w, h, c, near), *b = planes + net_in_at(w, h, c, far);
        const auto *d = reinterpret_cast<const int8_t *>(detail) + (size_t(c) * H + y) * stride;
        const auto v = [&](int x) { return 3 * a[x] + b[x]; };
        to[0] = int16_t(4 * v(0) + d[0] * amount);
        to[W - 1] = int16_t(4 * v(w - 1) + d[W - 1] * amount);
        for (int x = 0; x < w - 1; ++x) {
            const int p = v(x), q = v(x + 1);
            to[2 * x + 1] = int16_t(3 * p + q + d[2 * x + 1] * amount);
            to[2 * x + 2] = int16_t(p + 3 * q + d[2 * x + 2] * amount);
        }
    };
    const bool same = outW == W && outH == H;
    std::vector<int> at(outW), part(outW);
    for (int x = 0; x < outW; ++x) {
        const double p = std::clamp((x + 0.5) * W / outW - 0.5, 0., W - 1.);
        at[x] = std::min(int(p), W - 2), part[x] = int(std::lround((p - at[x]) * 64));
    }
#pragma omp parallel num_threads(threads)
    {
        std::vector<int16_t> keep[2], mix(W + 1);
        int have[2] = {-1, -1};
        for (auto &k : keep) k.resize(size_t(W) * 3);
        const auto need = [&](int y) -> const int16_t * {
            if (have[y & 1] != y) {
                for (int c = 0; c < 3; ++c) row(c, y, keep[y & 1].data() + size_t(c) * W);
                have[y & 1] = y;
            }
            return keep[y & 1].data();
        };
#pragma omp for schedule(static)
        for (int y = 0; y < outH; ++y) {
            uint8_t *to = rgba + size_t(y) * outW * 4;
            const double p = std::clamp((y + 0.5) * H / outH - 0.5, 0., H - 1.);
            const int y0 = std::min(int(p), H - 2), f = same ? 0 : int(std::lround((p - y0) * 64));
            const int16_t *a = need(same ? y : y0), *b = f ? need(y0 + 1) : a;
            for (int c = 0; c < 3; ++c) {
                const int16_t *a1 = a + size_t(c) * W, *b1 = b + size_t(c) * W;
                if (same) {
                    for (int x = 0; x < outW; ++x) to[4 * x + c] = uint8_t(std::clamp((a1[x] + 8) >> 4, 0, 255));
                    continue;
                }
                for (int x = 0; x < W; ++x) mix[x] = int16_t((a1[x] * (64 - f) + b1[x] * f + 32) >> 6);
                for (int x = 0; x < outW; ++x) to[4 * x + c] = uint8_t(std::clamp((mix[at[x]] * (64 - part[x]) + mix[at[x] + 1] * part[x] + 512) >> 10, 0, 255));
            }
            for (int x = 0; x < outW; ++x) to[4 * x + 3] = 255;
        }
    }
}

} // namespace

Npu &Npu::get()
{
    static Npu *npu = new Npu; // never taken down: a thread may still look after it when the program ends
    return *npu;
}

Npu::Npu() = default;
Npu::~Npu() = default;

/// Once: what is there and whether it starts.
void Npu::look()
{
    static std::once_flag once;
    std::call_once(once, [this] {
        const char *how = getenv("FAVOR_CUT_NPU");
        if (how && !strcmp(how, "check"))
            m_link = std::make_unique<Check>();
        else if (!how || strcmp(how, "0"))
            m_link = Hexagon::find();
        if (!m_link) return;
        m_name = m_link->name();
        std::ifstream file(modelFolder() + "/upscale-live.npu", std::ios::binary);
        const std::vector<uint8_t> model{std::istreambuf_iterator<char>(file), {}};
        m_trouble = model.empty() ? "upscale-live.npu is missing" : m_link->start(model);
        if (!m_trouble.empty()) {
            fprintf(stderr, "favor: neural module %s: %s\n", m_name.c_str(), m_trouble.c_str());
            m_link.reset();
        }
    });
}

std::string Npu::name() { look(); return m_name; }
std::string Npu::trouble() { look(); return m_trouble; }
bool Npu::ready()
{
    look();
    if (!m_link || !hardware().npu) return false;
    std::lock_guard<std::mutex> g(m_plan);
    return m_fails < 3;
}
Npu::Said Npu::last() { std::lock_guard<std::mutex> g(m_plan); return m_last; }

double Npu::wait(double megapixels)
{
    std::lock_guard<std::mutex> g(m_plan);
    return m_speed ? m_planned + m_speed * megapixels : 0;
}

double Npu::within(double ms)
{
    std::lock_guard<std::mutex> g(m_plan);
    return m_speed ? ms / m_speed : 0;
}

bool Npu::upscale(const uint8_t *in, int w, int h, uint8_t *out, int outW, int outH, float strength)
{
    if ((w | h) & 1 || w < 16 || h < 16 || size_t(w) * h > 1920 * 1088 || !ready()) return false;
    const double size = w * h / 1e6;
    double plan;
    Link::Room *room = nullptr;
    {
        std::unique_lock<std::mutex> g(m_plan);
        m_planned += plan = m_counting * size;
        m_free.wait(g, [&] {
            for (Link::Room &r : m_link->rooms)
                if (!r.busy) room = &r;
            return room != nullptr;
        });
        room->busy = true;
    }
    const int threads = std::clamp(cpuCount() / 2, 1, 8);
    bool ok;
    Said said;
    double ms = nowMs(), counting = 0;
    {
        std::unique_lock<std::mutex> g(m_lock);
        ok = m_link->fit(*room, w, h);
    }
    if (ok) {
        toPlanes(in, w, h, room->in.data, threads);
        ms = nowMs() - ms;
        {
            std::lock_guard<std::mutex> g(m_lock);
            const double t = nowMs();
            ok = m_link->run(w, h, room->in, room->out, said);
            counting = nowMs() - t;
        }
        const double t = nowMs();
        if (ok) compose(room->in.data, room->out.data, w, h, out, outW, outH, std::clamp(strength, 0.f, 1.f), threads);
        ms += counting + nowMs() - t;
    }
    std::lock_guard<std::mutex> g(m_plan);
    room->busy = false;
    m_free.notify_one();
    m_planned = std::max(0., m_planned - plan);
    m_fails = ok ? 0 : m_fails + 1;
    if (ok) {
        m_last = said;
        const double speed = ms / size;
        m_speed = m_speed ? m_speed * 0.8 + speed * 0.2 : speed;
        m_counting = m_counting ? m_counting * 0.8 + counting / size * 0.2 : counting / size;
        // Without new pictures for a while the module gets its low clock back.
        static std::atomic<double> used;
        static std::atomic<bool> watching{false};
        used = nowMs();
        if (!watching.exchange(true))
            std::thread([this] {
                while (nowMs() - used < 1500) std::this_thread::sleep_for(std::chrono::milliseconds(500));
                watching = false;
                std::lock_guard<std::mutex> g(m_lock);
                if (m_link && nowMs() - used >= 1500) m_link->rest();
            }).detach();
    }
    return ok;
}

} // namespace favor
