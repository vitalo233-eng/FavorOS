// Light into a dark film.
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
    const mlt_position at = mlt_filter_get_position(filter, frame), length = mlt_filter_get_length2(filter, frame);
    *format = mlt_image_rgba;
    if (const int error = mlt_frame_get_image(frame, image, format, width, height, 0); error || !*image || *format != mlt_image_rgba) return error ? error : 1;

    const auto number = [&](const char *name) { return float(mlt_properties_anim_get_double(props, name, at, length) / 100); };
    LightLook look;
    look.amount = std::clamp(number("amount"), 0.f, 1.f);
    look.black = std::clamp(number("black"), 0.f, 1.f);
    look.clean = std::clamp(number("clean"), 0.f, 1.f);
    look.rich = std::clamp(number("rich"), 0.f, 1.f);
    const int size = *width * *height * 4;
    auto *drawn = static_cast<uint8_t *>(mlt_pool_alloc(size));
    if (!light(*image, *width, *height, drawn, look, *static_cast<LightMemory *>(filter->child), at)) {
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
    delete static_cast<LightMemory *>(filter->child);
    filter->child = nullptr;
    filter->close = nullptr;
    filter->parent.close = nullptr;
    mlt_service_close(&filter->parent);
}

} // namespace

extern "C" mlt_filter filter_favor_light_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        filter->close = close;
        filter->child = new LightMemory;
        mlt_properties p = MLT_FILTER_PROPERTIES(filter);
        mlt_properties_set_double(p, "amount", 70);
        mlt_properties_set_double(p, "black", 60);
        mlt_properties_set_double(p, "clean", 50);
        mlt_properties_set_double(p, "rich", 40);
    }
    return filter;
}
