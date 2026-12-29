// SPDX-License-Identifier: GPL-3.0-or-later
#include "voice.h"
#include "network.h"
#include <cmath>
#include <complex>
#include <cstring>
#include <mutex>
#include <vector>

#if defined(__x86_64__) && defined(__GNUC__) && !defined(__clang__)
#define FAST __attribute__((target_clones("default", "arch=x86-64-v3"), optimize("O3")))
#elif defined(__GNUC__) && !defined(__clang__)
#define FAST __attribute__((optimize("O3")))
#else
#define FAST
#endif

namespace favor {
namespace {
constexpr int HOP = 480, N = 960, BINS = N / 2 + 1, BANDS = 32, DEEP = 96, C = 64, H = 256, ORDER = 5, AHEAD = 2;
using cf = std::complex<float>;
using Weights = std::vector<float>;

/// out += x · w, w lying by input.
FAST void add(const float *__restrict x, const float *__restrict w, float *__restrict out, int in, int n)
{
    int i = 0;
    for (; i + 4 <= in; i += 4, w += 4 * n) {
        const float a = x[i], b = x[i + 1], c = x[i + 2], d = x[i + 3];
        for (int j = 0; j < n; ++j) out[j] += a * w[j] + b * w[n + j] + c * w[2 * n + j] + d * w[3 * n + j];
    }
    for (; i < in; ++i, w += n)
        for (int j = 0; j < n; ++j) out[j] += x[i] * w[j];
}
FAST void each(const float *__restrict x, const float *__restrict w, float *__restrict out, int n)
{
    for (int j = 0; j < n; ++j) out[j] += x[j] * w[j];
}
void relu(float *x, int n)
{
    for (int i = 0; i < n; ++i) x[i] = x[i] > 0 ? x[i] : 0;
}
float sigmoid(float x) { return 1 / (1 + std::exp(-x)); }

struct Gru { Weights w, r, bw, br; };
/// Every channel by itself over the neighbouring bands, then all the channels together.
struct Pair { Weights own, all, bias; };
struct Shift { Weights w, bias; };
struct Net {
    Weights erb0, erb0b, deep0;
    Pair e1, e2, e3, c0, c1;
    Weights deepIn, in, out, sureW, sureB;
    Gru mind;
    Weights bIn, bOut;
    Gru b1, b2;
    Shift s3, s2, s1, s0;
    Pair t3, t2, t1;
    Weights last, lastB;
    Weights dIn, dSkip, dPath, dPath2, dPathB, alphaW, alphaB, dOut;
    Gru d1, d2;
    bool good = false;
};

float half(uint16_t h)
{
    const int e = h >> 10 & 31, m = h & 1023;
    const float v = e ? std::ldexp(float(m + 1024), e - 25) : std::ldexp(float(m), -24);
    return h & 0x8000 ? -v : v;
}

Net load()
{
    Net n;
    const std::string raw = readFile("voice.bin");
    size_t at = 0;
    const auto take = [&](size_t count) {
        Weights v(count);
        if (at + count * 2 > raw.size()) {
            at = raw.size() + 1;
            return v;
        }
        for (size_t i = 0; i < count; ++i) {
            uint16_t h;
            memcpy(&h, raw.data() + (at + i * 2), 2);
            v[i] = half(h);
        }
        at += count * 2;
        return v;
    };
    // The authors' files lie by output.
    const auto turned = [&](int outs, int ins) {
        const Weights v = take(size_t(outs) * ins);
        Weights t(v.size());
        for (int o = 0; o < outs; ++o)
            for (int i = 0; i < ins; ++i) t[size_t(i) * outs + o] = v[size_t(o) * ins + i];
        return t;
    };
    const auto pair = [&]() { Pair p; p.own = turned(C, 3); p.all = turned(C, C); p.bias = take(C); return p; };
    const auto gru = [&]() { Gru g; g.w = turned(3 * H, H); g.r = turned(3 * H, H); g.bw = take(3 * H); g.br = take(3 * H); return g; };
    const auto shift = [&]() { Shift s; s.w = take(C); s.bias = take(C); return s; };
    if (raw.empty()) return n;
    n.erb0 = turned(C, 9), n.erb0b = take(C);
    n.e1 = pair(), n.e2 = pair(), n.e3 = pair();
    n.c0.own = turned(C, 9), n.c0.all = turned(C, C), n.c0.bias = take(C);
    n.c1 = pair();
    n.deepIn = take(32 * 96 * 16), n.in = take(16 * 32 * 16);
    n.mind = gru();
    n.out = take(16 * 16 * 32), n.sureW = take(512), n.sureB = take(1);
    n.bIn = take(16 * 32 * 16), n.b1 = gru(), n.b2 = gru(), n.bOut = take(16 * 16 * 32);
    n.s3 = shift(), n.t3 = pair(), n.s2 = shift(), n.t2 = pair(), n.s1 = shift(), n.t1 = pair(), n.s0 = shift();
    n.last = take(C * 3), n.lastB = take(1);
    n.dIn = take(8 * 64 * 32), n.d1 = gru(), n.d2 = gru(), n.dSkip = take(16 * 32 * 16);
    n.dPath = take(10 * 32 * 5), n.dPath2 = turned(10, 10), n.dPathB = take(10);
    n.alphaW = take(H), n.alphaB = take(1), n.dOut = take(16 * 16 * 60);
    n.good = at == raw.size();
    return n;
}
const Net &net()
{
    static const Net n = load();
    return n;
}

void grouped(const float *x, const Weights &w, float *out, int groups, int in, int n)
{
    std::fill_n(out, groups * n, 0.f);
    for (int g = 0; g < groups; ++g) add(x + g * in, w.data() + size_t(g) * in * n, out + g * n, in, n);
}
void remember(const float *x, const Gru &g, float *h)
{
    float a[3 * H], b[3 * H];
    std::copy(g.bw.begin(), g.bw.end(), a);
    std::copy(g.br.begin(), g.br.end(), b);
    add(x, g.w.data(), a, H, 3 * H);
    add(h, g.r.data(), b, H, 3 * H);
    for (int i = 0; i < H; ++i) {
        const float z = sigmoid(a[i] + b[i]), r = sigmoid(a[H + i] + b[H + i]);
        h[i] = (1 - z) * std::tanh(a[2 * H + i] + r * b[2 * H + i]) + z * h[i];
    }
}
void together(const float *x, const Pair &p, float *out, int f)
{
    for (int i = 0; i < f; ++i) {
        std::copy(p.bias.begin(), p.bias.end(), out + i * C);
        add(x + i * C, p.all.data(), out + i * C, C, C);
    }
    relu(out, f * C);
}
/// x: f bands of C channels; every step-th comes out.
void layer(const float *x, const Pair &p, float *out, int f, int step)
{
    std::vector<float> t(size_t(f / step) * C);
    for (int i = 0; i < f / step; ++i)
        for (int k = 0; k < 3; ++k)
            if (const int j = i * step + k - 1; j >= 0 && j < f) each(x + j * C, p.own.data() + k * C, t.data() + i * C, C);
    together(t.data(), p, out, f / step);
}
/// Twice as many bands come out.
void wider(const float *x, const Pair &p, float *out, int f)
{
    std::vector<float> t(size_t(f) * 2 * C);
    for (int i = 0; i < f; ++i)
        for (int k = 0; k < 3; ++k)
            if (const int j = i * 2 + k - 1; j >= 0 && j < f * 2) each(x + i * C, p.own.data() + k * C, t.data() + j * C, C);
    together(t.data(), p, out, f * 2);
}
/// to += relu(x · w + bias)
void past(const float *x, const Shift &s, float *to, int f)
{
    for (int i = 0; i < f; ++i)
        for (int c = 0; c < C; ++c) to[i * C + c] += std::max(0.f, x[i * C + c] * s.w[c] + s.bias[c]);
}

/// 960 = 2^6 · 3 · 5
void fourier(const cf *in, cf *out, int n, int stride, const cf *turn, int whole)
{
    if (n == 1) {
        *out = *in;
        return;
    }
    const int r = n % 5 == 0 ? 5 : n % 3 == 0 ? 3 : n % 4 == 0 ? 4 : 2, m = n / r, w = whole / n;
    for (int i = 0; i < r; ++i) fourier(in + i * stride, out + i * m, m, stride * r, turn, whole);
    for (int k = 0; k < m; ++k) {
        cf v[5];
        for (int i = 0; i < r; ++i) v[i] = out[i * m + k] * turn[size_t(i) * k * w % whole];
        for (int j = 0; j < r; ++j) {
            cf s = v[0];
            for (int i = 1; i < r; ++i) s += v[i] * turn[size_t(i) * j % r * (whole / r)];
            out[j * m + k] = s;
        }
    }
}
struct Tables {
    float window[N];
    cf turn[N];
    int band[BINS];
    float wide[BANDS] = {0};
    Tables()
    {
        for (int i = 0; i < N; ++i) {
            const double s = std::sin(M_PI * (i + 0.5) / N);
            window[i] = float(std::sin(M_PI / 2 * s * s));
            turn[i] = std::polar(1.f, float(-2 * M_PI * i / N));
        }
        // Bands as the ear hears them, none narrower than two lines.
        const auto erb = [](double f) { return 9.265 * std::log1p(f / (24.7 * 9.265)); };
        const double top = erb(24000);
        int before = 0, over = 0, at = 0;
        for (int b = 0; b < BANDS; ++b) {
            const int line = int(std::lround(24.7 * 9.265 * std::expm1(top * (b + 1) / BANDS / 9.265) / 50));
            int n = line - before - over;
            over = std::max(0, 2 - n);
            n = std::max(n, 2);
            before = line;
            if (b == BANDS - 1) n = BINS - at;
            for (int i = 0; i < n && at < BINS; ++i) band[at++] = b, ++wide[b];
        }
    }
};
const Tables &tables()
{
    static const Tables t;
    return t;
}
} // namespace

struct Voice::Private {
    // The network
    float erb[3][BANDS], deep[3][DEEP * 2], c0[ORDER][DEEP * C];
    float mind[H], b1[H], b2[H], d1[H], d2[H];
    // The sound
    float levels[BANDS], unit[DEEP];
    float in[N], over[HOP];
    cf spec[ORDER][BINS];
    float fresh[HOP], done[HOP];
    int at = 0;
    bool begun = false;
    void step(Voice &v, float keep);
};

Voice::Voice() : d(new Private) { reset(); }
Voice::~Voice() = default;
bool Voice::ready() { return net().good; }

void Voice::reset()
{
    *d = Private();
    for (int i = 0; i < BANDS; ++i) d->levels[i] = -60 - 30.f * i / (BANDS - 1);
    for (int i = 0; i < DEEP; ++i) d->unit[i] = 0.001f + (0.0001f - 0.001f) * i / (DEEP - 1);
}

bool Voice::begun() const { return d->begun; }
void Voice::like(const Voice &other) { *d = *other.d; }

void Voice::think(const float *levels, const float *spectrum, float *gains, float *filter)
{
    const Net &n = net();
    Private &p = *d;
    memmove(p.erb[0], p.erb[1], sizeof(p.erb[0]) * 2);
    memmove(p.deep[0], p.deep[1], sizeof(p.deep[0]) * 2);
    memmove(p.c0[0], p.c0[1], sizeof(p.c0[0]) * (ORDER - 1));
    std::copy_n(levels, BANDS, p.erb[2]);
    std::copy_n(spectrum, DEEP * 2, p.deep[2]);

    static thread_local std::vector<float> room(size_t(BANDS + 16 + 8 + 8 + 8 + 16 + 32 + DEEP + DEEP / 2) * C);
    float *e0 = room.data(), *e1 = e0 + BANDS * C, *e2 = e1 + 16 * C, *e3 = e2 + 8 * C, *u3 = e3 + 8 * C, *u2 = u3 + 8 * C, *u1 = u2 + 16 * C, *t = u1 + 32 * C, *c1 = t + DEEP * C;
    for (int f = 0; f < BANDS; ++f) {
        std::copy(n.erb0b.begin(), n.erb0b.end(), e0 + f * C);
        for (int s = 0; s < 3; ++s)
            for (int k = 0; k < 3; ++k)
                if (const int j = f + k - 1; j >= 0 && j < BANDS) add(&p.erb[s][j], n.erb0.data() + (s * 3 + k) * C, e0 + f * C, 1, C);
    }
    relu(e0, BANDS * C);
    layer(e0, n.e1, e1, 32, 2);
    layer(e1, n.e2, e2, 16, 2);
    layer(e2, n.e3, e3, 8, 1);
    // One half of the channels sees the real parts, the other the imaginary ones.
    std::fill_n(t, DEEP * C, 0.f);
    for (int f = 0; f < DEEP; ++f)
        for (int s = 0; s < 3; ++s)
            for (int k = 0; k < 3; ++k)
                if (const int j = f + k - 1; j >= 0 && j < DEEP)
                    for (int part = 0; part < 2; ++part) add(&p.deep[s][j * 2 + part], n.c0.own.data() + (s * 3 + k) * C + part * C / 2, t + f * C + part * C / 2, 1, C / 2);
    float *c0 = p.c0[ORDER - 1];
    together(t, n.c0, c0, DEEP);
    layer(c0, n.c1, c1, DEEP, 2);

    float emb[512], a[512], h[H];
    grouped(c1, n.deepIn, emb, 32, 96, 16);
    relu(emb, 512);
    for (int i = 0; i < 512; ++i) emb[i] += e3[i];
    grouped(emb, n.in, h, 16, 32, 16);
    relu(h, H);
    remember(h, n.mind, p.mind);
    grouped(p.mind, n.out, emb, 16, 16, 32);
    relu(emb, 512);

    // The loudness of every band
    grouped(emb, n.bIn, h, 16, 32, 16);
    relu(h, H);
    remember(h, n.b1, p.b1);
    remember(p.b1, n.b2, p.b2);
    grouped(p.b2, n.bOut, a, 16, 16, 32);
    relu(a, 512);
    past(e3, n.s3, a, 8);
    layer(a, n.t3, u3, 8, 1);
    past(e2, n.s2, u3, 8);
    wider(u3, n.t2, u2, 8);
    past(e1, n.s1, u2, 16);
    wider(u2, n.t1, u1, 16);
    past(e0, n.s0, u1, 32);
    for (int f = 0; f < BANDS; ++f) {
        float s = n.lastB[0];
        for (int k = 0; k < 3; ++k)
            if (const int j = f + k - 1; j >= 0 && j < BANDS)
                for (int c = 0; c < C; ++c) s += u1[j * C + c] * n.last[c * 3 + k];
        gains[f] = sigmoid(s);
    }

    // The filter for the voice itself
    grouped(emb, n.dIn, h, 8, 64, 32);
    relu(h, H);
    remember(h, n.d1, p.d1);
    remember(p.d1, n.d2, p.d2);
    grouped(emb, n.dSkip, h, 16, 32, 16);
    for (int i = 0; i < H; ++i) h[i] += p.d2[i];
    grouped(h, n.dOut, filter, 16, 16, 60);
    for (int f = 0; f < DEEP; ++f) {
        float x[10] = {0}, y[10];
        for (int o = 0; o < 10; ++o)
            for (int s = 0; s < ORDER; ++s)
                for (int c = 0; c < 32; ++c) x[o] += p.c0[s][f * C + c + (o >= 5 ? 32 : 0)] * n.dPath[(o * 32 + c) * 5 + s];
        std::copy(n.dPathB.begin(), n.dPathB.end(), y);
        add(x, n.dPath2.data(), y, 10, 10);
        for (int o = 0; o < 10; ++o) filter[f * 10 + o] = std::tanh(filter[f * 10 + o]) + std::max(0.f, y[o]);
    }
}

void Voice::Private::step(Voice &v, float keep)
{
    const Tables &t = tables();
    memmove(in, in + HOP, sizeof(float) * HOP);
    std::copy_n(fresh, HOP, in + HOP);
    memmove(&spec[0], &spec[1], sizeof(spec[0]) * (ORDER - 1));
    cf x[N], y[N];
    for (int i = 0; i < N; ++i) x[i] = in[i] * t.window[i] / float(N);
    fourier(x, y, N, 1, t.turn, N);
    cf *now = spec[ORDER - 1];
    std::copy_n(y, BINS, now);

    float level[BANDS] = {0}, seen[DEEP * 2], gain[BANDS], filter[DEEP * 10];
    for (int i = 0; i < BINS; ++i) level[t.band[i]] += std::norm(now[i]) / t.wide[t.band[i]];
    for (int i = 0; i < BANDS; ++i) {
        level[i] = 10 * std::log10(level[i] + 1e-10f);
        levels[i] = level[i] * 0.01f + levels[i] * 0.99f;
        level[i] = (level[i] - levels[i]) / 40;
    }
    for (int i = 0; i < DEEP; ++i) {
        unit[i] = std::abs(now[i]) * 0.01f + unit[i] * 0.99f;
        const float s = std::sqrt(unit[i]);
        seen[i * 2] = now[i].real() / s;
        seen[i * 2 + 1] = now[i].imag() / s;
    }
    v.think(level, seen, gain, filter);

    // What comes out lies two steps back, between what was before and after it.
    const cf *here = spec[ORDER - 1 - AHEAD];
    for (int i = 0; i < BINS; ++i) {
        cf s = here[i] * gain[t.band[i]];
        if (i < DEEP) {
            s = 0;
            for (int o = 0; o < ORDER; ++o) s += spec[o][i] * cf(filter[i * 10 + o * 2], filter[i * 10 + o * 2 + 1]);
        }
        s = s * (1 - keep) + here[i] * keep;
        x[i] = std::conj(s); // the other way round by the same transform
        if (i && i < N / 2) x[N - i] = s;
    }
    fourier(x, y, N, 1, t.turn, N);
    for (int i = 0; i < HOP; ++i) {
        done[i] = y[i].real() * t.window[i] + over[i];
        over[i] = y[HOP + i].real() * t.window[HOP + i];
    }
}

void Voice::run(float *x, int n, int step, float keep)
{
    if (!ready()) return;
    Private &p = *d;
    p.begun = true;
    for (int i = 0; i < n; ++i, x += step) {
        p.fresh[p.at] = std::isfinite(*x) ? *x : 0;
        *x = p.done[p.at];
        if (++p.at == HOP) {
            p.at = 0;
            p.step(*this, keep);
        }
    }
}
} // namespace favor
