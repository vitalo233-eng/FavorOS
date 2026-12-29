// Skin Retouch - makes the skin of faces smooth and leaves everything else as it is.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "faces.h"
#include <algorithm>
#include <cmath>

using namespace favor;

namespace {

int get_image(mlt_frame frame, uint8_t **image, mlt_image_format *format, int *width, int *height, int)
{
    auto filter = static_cast<mlt_filter>(mlt_frame_pop_service(frame));
    mlt_properties props = MLT_FILTER_PROPERTIES(filter);
    const mlt_position at = mlt_filter_get_position(filter, frame), length = mlt_filter_get_length2(filter, frame);
    if (!haveFaces()) return mlt_frame_get_image(frame, image, format, width, height, 0);
    *format = mlt_image_rgba;
    if (const int error = mlt_frame_get_image(frame, image, format, width, height, 0); error || !*image || *format != mlt_image_rgba) return error ? error : 1;

    const auto number = [&](const char *name) { return float(mlt_properties_anim_get_double(props, name, at, length) / 100); };
    FaceLook look;
    look.mode = 3;
    look.who = std::clamp(mlt_properties_get_int(props, "who"), 0, 2);
    look.amount = std::clamp(number("amount"), 0.f, 1.f);
    look.texture = std::clamp(number("texture"), 0.f, 1.f);
    look.even = std::clamp(number("even"), 0.f, 1.f);
    look.light = std::clamp(number("light"), -1.f, 1.f);
    look.eyes = std::clamp(number("eyes"), 0.f, 1.f);
    const int side = playback(props, frame) && !exporting() ? 640 : 1280; // small faces, too, where there is time
    const int size = *width * *height * 4;
    auto *drawn = static_cast<uint8_t *>(mlt_pool_alloc(size));
    if (!faces(*image, *width, *height, drawn, look, *static_cast<FaceMemory *>(filter->child), at, side)) {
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
    delete static_cast<FaceMemory *>(filter->child);
    filter->child = nullptr;
    filter->close = nullptr;
    filter->parent.close = nullptr;
    mlt_service_close(&filter->parent);
}

} // namespace

extern "C" mlt_filter filter_favor_skin_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        filter->close = close;
        filter->child = new FaceMemory;
        mlt_properties p = MLT_FILTER_PROPERTIES(filter);
        mlt_properties_set_double(p, "amount", 70);
        mlt_properties_set_double(p, "texture", 50);
        mlt_properties_set_double(p, "even", 30);
        mlt_properties_set_double(p, "eyes", 25);
    }
    return filter;
}
