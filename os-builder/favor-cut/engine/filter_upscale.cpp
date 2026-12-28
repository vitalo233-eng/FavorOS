// Upscale: a small or soft clip is redrawn larger by a network that adds the missing detail.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "neural.h"
#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <cstdio>

using namespace favor;

namespace {

double nowMs()
{
    timespec t{};
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec % 100000 * 1e3 + t.tv_nsec / 1e6;
}

int get_image(mlt_frame frame, uint8_t **image, mlt_image_format *format, int *width, int *height, int)
{
    auto filter = static_cast<mlt_filter>(mlt_frame_pop_service(frame));
    const int nativeH = mlt_frame_pop_service_int(frame), nativeW = mlt_frame_pop_service_int(frame);
    mlt_properties props = MLT_FILTER_PROPERTIES(filter);
    mlt_profile profile = mlt_service_profile(MLT_FILTER_SERVICE(filter));
    const mlt_position at = mlt_filter_get_position(filter, frame), length = mlt_filter_get_length2(filter, frame);
    const int W = *width > 0 ? *width : profile->width, H = *height > 0 ? *height : profile->height;
    const float strength = std::clamp(mlt_properties_anim_get_double(props, "strength", at, length) / 100, 0., 1.);
    const float denoise = std::clamp(mlt_properties_anim_get_double(props, "denoise", at, length) / 100, 0., 1.);
    const int speed = mlt_properties_get_int(props, "quality"); // 0 automatic, 1 fast, 2 fine, 3 light

    // The clip at its own size, inside the shape that was asked for.
    const double fit = nativeW > 0 && nativeH > 0 ? std::min(double(W) / nativeW, double(H) / nativeH) : 1;
    const double shrink = std::max(1., fit);
    double w = W / shrink, h = H / shrink;
    const Detail wanted = speed == 3 ? Detail::Live : speed == 1 ? Detail::Fast : Detail::Fine;
    Detail detail = wanted;
    bool plain = strength <= 0 || !haveUpscale();
    const bool playing = playback(props, frame);
    if (!plain && !exporting()) {
        const double ms = playing ? (mlt_properties_get_int(MLT_FRAME_PROPERTIES(frame), "favor.motion") ? 350. : 700.) / std::max(1., mlt_profile_fps(profile)) : 1500;
        const double need = w * h / 1e6;
        if (!upscaleStarted()) {
            roughFrame();
            return mlt_frame_get_image(frame, image, format, width, height, 0);
        }
        // The best network that manages the whole picture in time; the small one when none does.
        double can = upscaleWithin(detail, ms);
        for (Detail less : {Detail::Fast, Detail::Live}) {
            if (can >= need || less > detail || (speed == 2 && !playing)) break;
            detail = less;
            can = upscaleWithin(detail, ms);
        }
        const double part = std::sqrt(std::min(1., can * 1e6 / (w * h)));
        if (playing && (part < 0.95 || detail != wanted)) roughFrame();
        if (part < 0.95) {
            // A clip that is not enlarged would only lose from a smaller source.
            if (fit <= 1 || part < 0.3) plain = true;
            w *= part;
            h *= part;
        }
    }
    if (plain) return mlt_frame_get_image(frame, image, format, width, height, 0);

    int iw = std::max(16, int(std::lround(w / 2)) * 2), ih = std::max(16, int(std::lround(h / 2)) * 2);
    *format = mlt_image_rgba;
    uint8_t *source = nullptr;
    const double t0 = nowMs();
    int error = mlt_frame_get_image(frame, &source, format, &iw, &ih, 0);
    if (error || !source || *format != mlt_image_rgba) return error ? error : 1;
    const int size = W * H * 4;
    auto *drawn = static_cast<uint8_t *>(mlt_pool_alloc(size));
    const double t1 = nowMs();
    const bool done = upscale(source, iw, ih, drawn, W, H, detail, denoise, strength);
    if (getenv("FAVOR_CUT_DEBUG")) fprintf(stderr, "U pos %d asked %dx%d in %dx%d net %d source %.1f net %.1f at %.1f\n", at, W, H, iw, ih, int(detail), t1 - t0, nowMs() - t1, nowMs());
    if (!done) {
        mlt_pool_release(drawn);
        // The picture is there anyway, as the engine enlarges it by itself.
        *width = iw;
        *height = ih;
        *image = source;
        return 0;
    }
    *image = drawn;
    *width = W;
    *height = H;
    mlt_frame_set_image(frame, drawn, size, mlt_pool_release);
    mlt_frame_set_alpha(frame, nullptr, 0, nullptr);
    return 0;
}

mlt_frame process(mlt_filter filter, mlt_frame frame)
{
    const char *strength = mlt_properties_get(MLT_FILTER_PROPERTIES(filter), "strength");
    if (strength && !strchr(strength, '=') && atof(strength) <= 0) return frame; // switched off
    mlt_properties p = MLT_FRAME_PROPERTIES(frame);
    const int w = mlt_properties_get_int(p, "meta.media.width"), h = mlt_properties_get_int(p, "meta.media.height");
    if (w > 0 && h > 0) {
        // What comes after (position and size, for one) must see a large picture and ask for all of it.
        int k = std::max(w, h) * 4 <= 8192 ? 4 : std::max(w, h) * 2 <= 8192 ? 2 : 1;
        // On the screen nothing larger than the film itself is needed, and turning and blending a large picture takes time.
        if (mlt_profile profile = mlt_service_profile(MLT_FILTER_SERVICE(filter)); profile && !exporting())
            k = std::clamp(int(std::ceil(std::max(double(profile->width) / w, double(profile->height) / h) - 0.01)), 1, k);
        mlt_properties_set_int(p, "meta.media.width", w * k);
        mlt_properties_set_int(p, "meta.media.height", h * k);
    }
    mlt_frame_push_service_int(frame, w);
    mlt_frame_push_service_int(frame, h);
    mlt_frame_push_service(frame, filter);
    mlt_frame_push_get_image(frame, get_image);
    return frame;
}

} // namespace

extern "C" mlt_filter filter_favor_upscale_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        mlt_properties p = MLT_FILTER_PROPERTIES(filter);
        mlt_properties_set_double(p, "strength", 100);
        mlt_properties_set_double(p, "denoise", 30);
        mlt_properties_set_int(p, "quality", 0);
    }
    return filter;
}
