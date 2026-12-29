// The sound of a clip: an equaliser of six bands, a gate, a compressor and a limiter. The mathematics is shared by the
// filter and by the curve in the editor.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <string>

namespace favor::sound {

struct Band
{
    enum Kind { LowCut, LowShelf, Bell, HighShelf, HighCut } kind;
    double freq, gain, q;
    bool on; // of the two cuts
    bool works() const { return kind == LowCut || kind == HighCut ? on : std::abs(gain) > 0.005; }
    bool operator==(const Band &) const = default;
};

struct Sound
{
    std::array<Band, 6> band{{{Band::LowCut, 80, 0, 0.71, false},
                              {Band::LowShelf, 120, 0, 0.71, false},
                              {Band::Bell, 450, 0, 1, false},
                              {Band::Bell, 2000, 0, 1, false},
                              {Band::HighShelf, 7000, 0, 0.71, false},
                              {Band::HighCut, 14000, 0, 0.71, false}}};
    double gate = -80;                // dB; -80: off
    double threshold = 0, ratio = 3;  // dB; 0: off
    double attack = 10, release = 150; // ms
    double makeup = 0;                // dB
    double limit = 0;                 // dB; 0: off
    bool equalises() const { return std::any_of(band.begin(), band.end(), [](const Band &b) { return b.works(); }); }
    bool works() const { return equalises() || gate > -80 || threshold < 0 || limit < 0 || makeup != 0; }
    bool operator==(const Sound &) const = default;
};

/// "b2:450|3.5|1|0 gate:-50 …": only what differs from the rest state.
inline std::string write(const Sound &s)
{
    std::string out;
    char t[128];
    const Sound rest;
    const auto num = [&](const char *format, auto... v) {
        snprintf(t, sizeof t, format, v...);
        for (char *c = t; *c; ++c)
            if (*c == ',') *c = '.'; // whatever the language writes between the digits
        out += out.empty() ? "" : " ";
        out += t;
    };
    for (size_t i = 0; i < s.band.size(); ++i)
        if (!(s.band[i] == rest.band[i])) num("b%d:%.1f|%.2f|%.3f|%d", int(i), s.band[i].freq, s.band[i].gain, s.band[i].q, int(s.band[i].on));
    const auto one = [&](const char *name, double v, double r) {
        if (v != r) num("%s:%.2f", name, v);
    };
    one("gate", s.gate, rest.gate);
    one("comp", s.threshold, rest.threshold);
    one("ratio", s.ratio, rest.ratio);
    one("attack", s.attack, rest.attack);
    one("release", s.release, rest.release);
    one("makeup", s.makeup, rest.makeup);
    one("limit", s.limit, rest.limit);
    return out;
}

namespace detail {
/// strtod without the language of the program.
inline double number(const char *&p)
{
    double v = 0, part = 1;
    bool minus = false;
    if (*p == '-') { minus = true; ++p; }
    for (; *p >= '0' && *p <= '9'; ++p) v = v * 10 + (*p - '0');
    if (*p == '.')
        for (++p; *p >= '0' && *p <= '9'; ++p) v += (*p - '0') * (part /= 10);
    return minus ? -v : v;
}
}

inline Sound read(const char *p)
{
    Sound s;
    while (p && *p) {
        while (*p == ' ') ++p;
        const char *name = p;
        while (*p && *p != ':' && *p != ' ') ++p;
        const std::string id(name, p);
        if (*p != ':') continue;
        ++p;
        double v[4] = {0, 0, 0, 0};
        int n = 0;
        while (n < 4) {
            v[n++] = detail::number(p);
            if (*p != '|') break;
            ++p;
        }
        while (*p && *p != ' ') ++p;
        if (id.size() == 2 && id[0] == 'b' && id[1] >= '0' && id[1] < '6' && n == 4) {
            Band &b = s.band[id[1] - '0'];
            b.freq = std::clamp(v[0], 20.0, 20000.0);
            b.gain = std::clamp(v[1], -24.0, 24.0);
            b.q = std::clamp(v[2], 0.1, 12.0);
            b.on = v[3] != 0;
        } else if (id == "gate") s.gate = std::clamp(v[0], -80.0, 0.0);
        else if (id == "comp") s.threshold = std::clamp(v[0], -60.0, 0.0);
        else if (id == "ratio") s.ratio = std::clamp(v[0], 1.0, 50.0);
        else if (id == "attack") s.attack = std::clamp(v[0], 0.1, 500.0);
        else if (id == "release") s.release = std::clamp(v[0], 5.0, 5000.0);
        else if (id == "makeup") s.makeup = std::clamp(v[0], -24.0, 24.0);
        else if (id == "limit") s.limit = std::clamp(v[0], -40.0, 0.0);
    }
    return s;
}

/// The well known formulas of R. Bristow-Johnson.
struct Biquad
{
    double b0 = 1, b1 = 0, b2 = 0, a1 = 0, a2 = 0;
    Biquad() = default;
    Biquad(const Band &b, double rate)
    {
        const double w = 2 * M_PI * std::min(b.freq, rate * 0.47) / rate, c = std::cos(w), al = std::sin(w) / (2 * b.q), A = std::pow(10, b.gain / 40), r = 2 * std::sqrt(A) * al;
        double a0 = 1;
        switch (b.kind) {
        case Band::LowCut: b0 = (1 + c) / 2; b1 = -(1 + c); b2 = b0; a0 = 1 + al; a1 = -2 * c; a2 = 1 - al; break;
        case Band::HighCut: b0 = (1 - c) / 2; b1 = 1 - c; b2 = b0; a0 = 1 + al; a1 = -2 * c; a2 = 1 - al; break;
        case Band::Bell: b0 = 1 + al * A; b1 = -2 * c; b2 = 1 - al * A; a0 = 1 + al / A; a1 = -2 * c; a2 = 1 - al / A; break;
        case Band::LowShelf:
            b0 = A * ((A + 1) - (A - 1) * c + r); b1 = 2 * A * ((A - 1) - (A + 1) * c); b2 = A * ((A + 1) - (A - 1) * c - r);
            a0 = (A + 1) + (A - 1) * c + r; a1 = -2 * ((A - 1) + (A + 1) * c); a2 = (A + 1) + (A - 1) * c - r;
            break;
        case Band::HighShelf:
            b0 = A * ((A + 1) + (A - 1) * c + r); b1 = -2 * A * ((A - 1) + (A + 1) * c); b2 = A * ((A + 1) + (A - 1) * c - r);
            a0 = (A + 1) - (A - 1) * c + r; a1 = 2 * ((A - 1) - (A + 1) * c); a2 = (A + 1) - (A - 1) * c - r;
            break;
        }
        b0 /= a0; b1 /= a0; b2 /= a0; a1 /= a0; a2 /= a0;
    }
    /// dB at a frequency.
    double at(double freq, double rate) const
    {
        const double w = 2 * M_PI * freq / rate, c1 = std::cos(w), c2 = std::cos(2 * w), s1 = std::sin(w), s2 = std::sin(2 * w);
        const double nr = b0 + b1 * c1 + b2 * c2, ni = b1 * s1 + b2 * s2, dr = 1 + a1 * c1 + a2 * c2, di = a1 * s1 + a2 * s2;
        return 10 * std::log10(std::max(1e-12, (nr * nr + ni * ni) / std::max(1e-18, dr * dr + di * di)));
    }
};

/// What the compressor takes away at a level, dB, not more than zero; the bend is 6 dB wide.
inline double squeeze(const Sound &s, double level)
{
    constexpr double knee = 6;
    const double over = level - s.threshold, k = 1 / s.ratio - 1;
    if (s.threshold >= 0 || over <= -knee / 2) return 0;
    if (over < knee / 2) return k * (over + knee / 2) * (over + knee / 2) / (2 * knee);
    return k * over;
}

/// The last moments of the sound for the picture in the editor; written by the filter, read by the window.
struct Tap
{
    static constexpr uint32_t SIZE = 8192;
    std::atomic<uint32_t> at{0};
    std::array<std::atomic<float>, SIZE> v{};
    std::atomic<float> less{0}; // how much the compressor takes now, dB
    std::atomic<int> rate{48000};
};

} // namespace favor::sound
