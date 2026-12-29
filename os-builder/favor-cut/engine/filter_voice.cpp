// A clear voice: without the noise around it, and as loud in the quiet places as in the others.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "voice.h"
#include <algorithm>
#include <cmath>
#include <mutex>
#include <vector>

using namespace favor;

namespace {

struct Private
{
    std::mutex lock;
    std::vector<std::unique_ptr<Voice>> voice; // one for every channel; one alone while they are the same
    bool one = true;
    int channels = 0, rate = 0;
    mlt_position next = -1;
    double loud = 0, more = 0; // decibels
    void reset()
    {
        for (auto &v : voice) v->reset();
        one = true;
        loud = 0;
        more = 0;
    }
};

int get_audio(mlt_frame frame, void **buffer, mlt_audio_format *format, int *rate, int *channels, int *samples)
{
    auto filter = static_cast<mlt_filter>(mlt_frame_pop_audio(frame));
    *format = mlt_audio_f32le;
    const int error = mlt_frame_get_audio(frame, buffer, format, rate, channels, samples);
    if (error || !*buffer || *format != mlt_audio_f32le || *channels < 1 || *samples < 1) return error;
    auto &p = *static_cast<Private *>(filter->child);
    std::lock_guard guard(p.lock);
    mlt_properties props = MLT_FILTER_PROPERTIES(filter);
    const mlt_position at = mlt_filter_get_position(filter, frame), length = mlt_filter_get_length2(filter, frame);
    const double clean = std::clamp(mlt_properties_anim_get_double(props, "amount", at, length) / 100, 0., 1.);
    const double even = std::clamp(mlt_properties_anim_get_double(props, "level", at, length) / 100, 0., 1.);
    const int C = *channels, N = *samples;
    auto *x = static_cast<float *>(*buffer);
    if (p.channels != C || p.rate != *rate) {
        p.channels = C;
        p.rate = *rate;
        p.voice.clear();
        for (int c = 0; c < C; ++c) p.voice.push_back(std::make_unique<Voice>());
        p.reset();
    }
    const mlt_position place = mlt_frame_get_position(frame);
    if (place != p.next && place != p.next - 1) p.reset(); // another place of the film
    p.next = place + 1;

    // The network knows 48000 samples a second; what is near enough will do. At nothing it still runs: the sound keeps its place.
    if (*rate >= 40000 && *rate <= 50000 && Voice::ready()) {
        if (p.one)
            for (int i = 0; i < N && p.one; ++i)
                for (int c = 1; c < C; ++c)
                    if (x[i * C + c] != x[i * C]) {
                        p.one = false;
                        break;
                    }
        // Most voices are one sound on both sides.
        if (!p.one)
            for (int c = 1; c < C; ++c)
                if (!p.voice[c]->begun()) p.voice[c]->like(*p.voice[0]);
        for (int c = 0; c < (p.one ? 1 : C); ++c) p.voice[c]->run(x + c, N, C, float(1 - clean));
        if (p.one)
            for (int i = 0; i < N; ++i)
                for (int c = 1; c < C; ++c) x[i * C + c] = x[i * C];
    }
    if (even > 0) {
        const auto pace = [&](double ms) { return 1 - std::exp(-1000.0 / (ms * *rate)); };
        const double slow = pace(350), up = pace(600), down = pace(120);
        for (int i = 0; i < N; ++i, x += C) {
            double power = 0;
            for (int c = 0; c < C; ++c) power = std::max(power, double(x[c]) * x[c]);
            p.loud += (power - p.loud) * slow;
            const double now = 10 * std::log10(p.loud + 1e-12);
            // Silence is not made louder: what was last said counts.
            if (now > -48) {
                const double to = std::clamp(-20 - now, -12.0, 18.0);
                p.more += (to - p.more) * (to > p.more ? up : down);
            }
            const float g = float(std::pow(10, p.more * even / 20));
            for (int c = 0; c < C; ++c) {
                const float v = x[c] * g, a = std::abs(v);
                x[c] = a <= 0.8f ? v : std::copysign(0.8f + 0.2f * std::tanh((a - 0.8f) / 0.2f), v);
            }
        }
    }
    return 0;
}

mlt_frame process(mlt_filter filter, mlt_frame frame)
{
    mlt_frame_push_audio(frame, filter);
    mlt_frame_push_audio(frame, reinterpret_cast<void *>(get_audio));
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

extern "C" mlt_filter filter_favor_voice_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        filter->close = close;
        filter->child = new Private;
        mlt_properties_set(MLT_FILTER_PROPERTIES(filter), "amount", "100");
        mlt_properties_set(MLT_FILTER_PROPERTIES(filter), "level", "0");
    }
    return filter;
}
