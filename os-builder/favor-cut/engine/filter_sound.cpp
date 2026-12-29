// Sound: the equaliser and the dynamics of a clip or a track.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "sound.h"
#include "module.h"
#include <cstring>
#include <mutex>
#include <vector>

using namespace favor;
using sound::Band;
using sound::Biquad;
using sound::Sound;

namespace {

struct Private
{
    std::mutex lock;
    std::string from;
    Sound sound;
    int rate = 0, channels = 0;
    mlt_position next = -1;
    std::vector<Biquad> chain;
    std::vector<double> state; // two for every filter of every channel
    double gate = 0, gateHold = 0, squeeze = 0, limit = 1;
    sound::Tap tap;
};

double db(double v) { return 20 * std::log10(std::max(v, 1e-6)); }
double gain(double d) { return std::pow(10, d / 20); }

int get_audio(mlt_frame frame, void **buffer, mlt_audio_format *format, int *rate, int *channels, int *samples)
{
    auto filter = static_cast<mlt_filter>(mlt_frame_pop_audio(frame));
    *format = mlt_audio_f32le;
    const int error = mlt_frame_get_audio(frame, buffer, format, rate, channels, samples);
    if (error || !*buffer || *format != mlt_audio_f32le || *channels < 1 || *samples < 1) return error;
    auto &p = *static_cast<Private *>(filter->child);
    std::lock_guard guard(p.lock);
    mlt_properties props = MLT_FILTER_PROPERTIES(filter);
    const char *raw = mlt_properties_get(props, "sound");
    const std::string text = raw ? raw : "";
    const int C = *channels, N = *samples;
    const bool other = p.rate != *rate || p.channels != C;
    if (other || text != p.from) {
        const auto old = p.sound;
        p.from = text;
        p.sound = sound::read(text.c_str());
        p.rate = *rate;
        p.channels = C;
        // Every band keeps its place, so that turning a knob does not break the sound that runs.
        p.chain.clear();
        for (const Band &b : p.sound.band) p.chain.push_back(b.works() ? Biquad(b, p.rate) : Biquad());
        p.state.resize(p.chain.size() * 2 * C);
        if (other) std::fill(p.state.begin(), p.state.end(), 0);
        for (size_t i = 0; i < p.chain.size(); ++i)
            if (!old.band[i].works() && p.sound.band[i].works()) std::fill_n(p.state.begin() + i * 2 * C, 2 * C, 0);
    }
    const mlt_position at = mlt_frame_get_position(frame);
    if (at != p.next && at != p.next - 1) { // another place of the film
        std::fill(p.state.begin(), p.state.end(), 0);
        p.gate = p.sound.gate > -80 ? 0 : 1;
        p.squeeze = 0;
        p.limit = 1;
        p.gateHold = 0;
    }
    p.next = at + 1;
    const Sound &s = p.sound;
    auto *x = static_cast<float *>(*buffer);
    if (s.equalises())
        for (size_t f = 0; f < p.chain.size(); ++f) {
            if (!s.band[f].works()) continue;
            const Biquad q = p.chain[f];
            for (int c = 0; c < C; ++c) {
                double z1 = p.state[(f * C + c) * 2], z2 = p.state[(f * C + c) * 2 + 1];
                for (int i = c; i < N * C; i += C) {
                    const double in = x[i], out = q.b0 * in + z1;
                    z1 = q.b1 * in - q.a1 * out + z2;
                    z2 = q.b2 * in - q.a2 * out;
                    x[i] = float(out);
                }
                p.state[(f * C + c) * 2] = std::abs(z1) < 1e-20 ? 0 : z1;
                p.state[(f * C + c) * 2 + 1] = std::abs(z2) < 1e-20 ? 0 : z2;
            }
        }
    const bool gates = s.gate > -80, squeezes = s.threshold < 0, limits = s.limit < 0;
    if (gates || squeezes || limits || s.makeup != 0) {
        const auto pace = [&](double ms) { return 1 - std::exp(-1000.0 / (ms * p.rate)); };
        const double open = pace(2), shut = pace(120), in = pace(s.attack), out = pace(s.release), back = pace(80), more = gain(s.makeup), top = gain(s.limit);
        const double lets = gain(s.gate);
        for (int i = 0; i < N; ++i, x += C) {
            double peak = 0;
            for (int c = 0; c < C; ++c) peak = std::max(peak, double(std::abs(x[c])));
            double g = more;
            if (gates) {
                p.gateHold = peak >= lets ? p.rate * 0.08 : p.gateHold - 1;
                const double to = p.gateHold > 0 ? 1 : 0;
                p.gate += (to - p.gate) * (to > p.gate ? open : shut);
                g *= p.gate;
            }
            if (squeezes) {
                const double to = sound::squeeze(s, db(peak));
                p.squeeze += (to - p.squeeze) * (to < p.squeeze ? in : out);
                g *= gain(p.squeeze);
            }
            if (limits) {
                const double loud = peak * g;
                p.limit = std::min(p.limit + (1 - p.limit) * back, loud > top ? top / loud : 1.0);
                g *= p.limit;
            }
            for (int c = 0; c < C; ++c) x[c] = float(x[c] * g);
        }
        x -= size_t(N) * C;
    }
    p.tap.less.store(float(squeezes ? p.squeeze : 0) + float(limits ? db(p.limit) : 0), std::memory_order_relaxed);
    p.tap.rate.store(p.rate, std::memory_order_relaxed);
    uint32_t w = p.tap.at.load(std::memory_order_relaxed);
    for (int i = 0; i < N; ++i, ++w) {
        float sum = 0;
        for (int c = 0; c < C; ++c) sum += x[size_t(i) * C + c];
        p.tap.v[w % sound::Tap::SIZE].store(sum / C, std::memory_order_relaxed);
    }
    p.tap.at.store(w, std::memory_order_release);
    return 0;
}

mlt_frame process(mlt_filter filter, mlt_frame frame)
{
    const char *text = mlt_properties_get(MLT_FILTER_PROPERTIES(filter), "sound");
    if (text && *text) {
        mlt_frame_push_audio(frame, filter);
        mlt_frame_push_audio(frame, reinterpret_cast<void *>(get_audio));
    }
    return frame;
}

void close(mlt_filter filter)
{
    delete static_cast<Private *>(filter->child);
    filter->child = nullptr;
    filter->close = nullptr;
    filter->parent.close = nullptr;
    mlt_service_close(&filter->parent);
}

} // namespace

extern "C" mlt_filter filter_favor_sound_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        auto *p = new Private;
        filter->process = process;
        filter->close = close;
        filter->child = p;
        mlt_properties_set(MLT_FILTER_PROPERTIES(filter), "sound", "");
        mlt_properties_set_data(MLT_FILTER_PROPERTIES(filter), "_tap", &p->tap, 0, nullptr, nullptr);
    }
    return filter;
}
