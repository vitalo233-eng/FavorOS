// Colour for a black and white film.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "colour.h"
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
    if (!colourReady(exporting())) {
        roughFrame();
        return mlt_frame_get_image(frame, image, format, width, height, 0);
    }
    *format = mlt_image_rgba;
    if (const int error = mlt_frame_get_image(frame, image, format, width, height, 0); error || !*image || *format != mlt_image_rgba) return error ? error : 1;

    const auto number = [&](const char *name) { return float(mlt_properties_anim_get_double(props, name, at, length) / 100); };
    ColourLook look;
    look.amount = std::clamp(number("amount"), 0.f, 1.f);
    look.rich = std::clamp(number("rich"), 0.f, 2.f);
    look.warm = std::clamp(number("warm"), -1.f, 1.f);
    look.steady = std::clamp(number("steady"), 0.f, 1.f) * 0.95f;
    int again = 0;
    if (const bool playing = playback(props, frame); playing && !exporting()) {
        again = std::clamp(int(colourTime() * mlt_profile_fps(profile) / 700), 0, 12);
        if (again) roughFrame();
    }
    const int size = *width * *height * 4;
    auto *drawn = static_cast<uint8_t *>(mlt_pool_alloc(size));
    if (!colour(*image, *width, *height, drawn, look, *static_cast<ColourMemory *>(filter->child), at, again)) {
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
    delete static_cast<ColourMemory *>(filter->child);
    filter->child = nullptr;
    filter->close = nullptr;
    filter->parent.close = nullptr;
    mlt_service_close(&filter->parent);
}

} // namespace

extern "C" mlt_filter filter_favor_colour_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        filter->close = close;
        filter->child = new ColourMemory;
        mlt_properties p = MLT_FILTER_PROPERTIES(filter);
        mlt_properties_set_double(p, "amount", 100);
        mlt_properties_set_double(p, "rich", 100);
        mlt_properties_set_double(p, "warm", 0);
        mlt_properties_set_double(p, "steady", 75);
    }
    return filter;
}
