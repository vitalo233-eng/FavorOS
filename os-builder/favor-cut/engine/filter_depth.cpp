// Depth - the blur of a lens, fog and other things that need to know how far everything is.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "depth.h"
#include <algorithm>
#include <cmath>

using namespace favor;

namespace {

int get_image(mlt_frame frame, uint8_t **image, mlt_image_format *format, int *width, int *height, int)
{
    auto filter = static_cast<mlt_filter>(mlt_frame_pop_service(frame));
    mlt_properties props = MLT_FILTER_PROPERTIES(filter);
    mlt_profile profile = mlt_service_profile(MLT_FILTER_SERVICE(filter));
    const mlt_position at = mlt_filter_get_position(filter, frame), length = mlt_filter_get_length2(filter, frame);
    if (!depthReady(exporting())) {
        roughFrame();
        return mlt_frame_get_image(frame, image, format, width, height, 0);
    }
    *format = mlt_image_rgba;
    if (const int error = mlt_frame_get_image(frame, image, format, width, height, 0); error || !*image || *format != mlt_image_rgba) return error ? error : 1;

    const auto number = [&](const char *name) { return float(mlt_properties_anim_get_double(props, name, at, length) / 100); };
    DepthLook look;
    look.mode = std::clamp(mlt_properties_get_int(props, "mode"), 0, 4);
    look.follow = mlt_properties_get_int(props, "follow");
    look.x = std::clamp(number("x"), 0.f, 1.f);
    look.y = std::clamp(number("y"), 0.f, 1.f);
    look.distance = std::clamp(number("distance"), 0.f, 1.f);
    look.zone = std::clamp(number("zone"), 0.f, 0.7f);
    look.amount = std::clamp(number("amount"), 0.f, 1.f);
    const mlt_color c = mlt_properties_anim_get_color(props, "colour", at, length);
    look.colour[0] = c.r / 255.f;
    look.colour[1] = c.g / 255.f;
    look.colour[2] = c.b / 255.f;
    int again = 0;
    if (const bool playing = playback(props, frame); playing && !exporting()) {
        // A slow machine finds the distances of every second or fifth frame only.
        again = std::clamp(int(depthTime() * mlt_profile_fps(profile) / 700), 0, 12);
        if (again) roughFrame();
    }
    const int size = *width * *height * 4;
    auto *drawn = static_cast<uint8_t *>(mlt_pool_alloc(size));
    if (!depth(*image, *width, *height, drawn, look, *static_cast<DepthMemory *>(filter->child), at, again)) {
        mlt_pool_release(drawn);
        return 0; // the picture as it is
    }
    *image = drawn;
    mlt_frame_set_image(frame, drawn, size, mlt_pool_release);
    mlt_frame_set_alpha(frame, nullptr, 0, nullptr);
    return 0;
}

mlt_frame process(mlt_filter filter, mlt_frame frame)
{
    mlt_frame_push_service(frame, filter);
    mlt_frame_push_get_image(frame, get_image);
    return frame;
}

void close(mlt_filter filter)
{
    delete static_cast<DepthMemory *>(filter->child);
    filter->child = nullptr;
    filter->close = nullptr;
    filter->parent.close = nullptr;
    mlt_service_close(&filter->parent);
}

} // namespace

extern "C" mlt_filter filter_favor_depth_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        filter->close = close;
        filter->child = new DepthMemory;
        mlt_properties p = MLT_FILTER_PROPERTIES(filter);
        mlt_properties_set_int(p, "follow", 1);
        mlt_properties_set_double(p, "x", 50);
        mlt_properties_set_double(p, "y", 50);
        mlt_properties_set_double(p, "distance", 80);
        mlt_properties_set_double(p, "zone", 10);
        mlt_properties_set_double(p, "amount", 60);
        mlt_properties_set(p, "colour", "#ffcfd8e3");
    }
    return filter;
}
