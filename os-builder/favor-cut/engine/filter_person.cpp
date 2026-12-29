// Person and background: the background goes away, is blurred as by a lens, gets a colour or becomes darker.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "person.h"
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
    if (!havePerson()) return mlt_frame_get_image(frame, image, format, width, height, 0);
    if (!personReady(exporting())) {
        roughFrame();
        return mlt_frame_get_image(frame, image, format, width, height, 0);
    }
    *format = mlt_image_rgba;
    if (const int error = mlt_frame_get_image(frame, image, format, width, height, 0); error || !*image || *format != mlt_image_rgba) return error ? error : 1;

    const auto number = [&](const char *name) { return float(mlt_properties_anim_get_double(props, name, at, length) / 100); };
    PersonLook look;
    look.mode = std::clamp(mlt_properties_get_int(props, "mode"), 0, 3);
    look.blur = std::clamp(number("blur"), 0.f, 1.f);
    look.grow = std::clamp(number("grow"), -1.f, 1.f);
    look.hard = std::clamp(number("hard"), 0.f, 1.f);
    look.light = std::clamp(number("light"), -1.f, 1.f);
    look.grey = std::clamp(number("grey"), 0.f, 1.f);
    const mlt_color c = mlt_properties_anim_get_color(props, "colour", at, length);
    look.colour[0] = c.r / 255.f;
    look.colour[1] = c.g / 255.f;
    look.colour[2] = c.b / 255.f;

    int side = 640;
    if (const bool playing = playback(props, frame); !exporting()) {
        const int can = personWithin((playing ? 700. : 1500.) / (playing ? std::max(1., mlt_profile_fps(profile)) : 1.), *width, *height);
        if (playing) {
            side = std::clamp(can, 192, 512);
            if (side < 512) roughFrame();
        }
    }
    const int size = *width * *height * 4;
    auto *drawn = static_cast<uint8_t *>(mlt_pool_alloc(size));
    if (!person(*image, *width, *height, drawn, look, *static_cast<PersonMemory *>(filter->child), at, side)) {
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
    delete static_cast<PersonMemory *>(filter->child);
    filter->child = nullptr;
    filter->close = nullptr;
    filter->parent.close = nullptr;
    mlt_service_close(&filter->parent);
}

} // namespace

extern "C" mlt_filter filter_favor_person_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        filter->close = close;
        filter->child = new PersonMemory;
        mlt_properties p = MLT_FILTER_PROPERTIES(filter);
        mlt_properties_set_int(p, "mode", 1);
        mlt_properties_set_double(p, "blur", 50);
        mlt_properties_set(p, "colour", "#ff00b140");
    }
    return filter;
}
