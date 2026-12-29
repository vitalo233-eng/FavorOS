// Ways from one shot into the next: a whip of the camera, a flight through the picture, light, ink; some of them know how far everything is
// or where the person stands.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "network.h"
#include "ways.h"
#include <algorithm>
#include <cmath>
#include <cstring>
#include <vector>

using namespace favor;

namespace {

int get_image(mlt_frame a, uint8_t **image, mlt_image_format *format, int *width, int *height, int)
{
    mlt_frame b = mlt_frame_pop_frame(a);
    auto transition = static_cast<mlt_transition>(mlt_frame_pop_service(a));
    mlt_properties props = MLT_TRANSITION_PROPERTIES(transition), pa = MLT_FRAME_PROPERTIES(a), pb = MLT_FRAME_PROPERTIES(b);
    mlt_profile profile = mlt_service_profile(MLT_TRANSITION_SERVICE(transition));
    if (const char *distort = mlt_properties_get(pa, "distort")) mlt_properties_set(pb, "distort", distort);
    if (*width <= 0 || *height <= 0) {
        *width = profile->width;
        *height = profile->height;
    }

    const int length = std::max(1, int(mlt_transition_get_length(transition)));
    const mlt_position at = mlt_transition_get_position(transition, a);
    const double t = std::clamp((at + 0.5) / length, 0., 1.);

    uint8_t *from = nullptr, *to = nullptr;
    mlt_image_format fa = mlt_image_rgba, fb = mlt_image_rgba;
    int wa = *width, ha = *height, wb = *width, hb = *height;
    int bad = mlt_frame_get_image(a, &from, &fa, &wa, &ha, 0);
    bad = mlt_frame_get_image(b, &to, &fb, &wb, &hb, 0) || bad;
    if (bad || !from || !to || fa != mlt_image_rgba || fb != mlt_image_rgba || wa != wb || ha != hb) {
        mlt_log_error(MLT_TRANSITION_SERVICE(transition), "The two pictures do not go together\n");
        *image = from;
        *format = fa;
        *width = wa;
        *height = ha;
        return bad || !from;
    }
    const int w = wa, h = ha, size = w * h * 4;
    auto *drawn = static_cast<uint8_t *>(mlt_pool_alloc(size));

    Way look;
    look.kind = std::clamp(mlt_properties_get_int(props, "kind"), 0, int(Way::Kinds) - 1);
    look.angle = float(mlt_properties_get_double(props, "angle") * M_PI / 180);
    look.amount = float(std::clamp(mlt_properties_get_double(props, "amount") / 100, 0., 1.));
    const mlt_color c = mlt_properties_get_color(props, "colour");
    look.colour[0] = c.r / 255.f;
    look.colour[1] = c.g / 255.f;
    look.colour[2] = c.b / 255.f;
    const bool person = look.kind == Way::PersonLast;
    bool ok = haveMotion();
    if (ok && ((look.deep() && !depthReady(exporting())) || (person && !personReady(exporting())))) {
        ok = false;
        roughFrame(); // the network is being started
    }
    if (ok) {
        int again = 0, side = 640;
        double ms = 0;
        if (const bool playing = playback(props, a); playing && !exporting()) {
            const double fps = std::max(1., mlt_profile_fps(profile));
            if (look.deep()) again = std::clamp(int(2 * depthTime() * fps / 700), 0, 12);
            if (person) side = std::clamp(personWithin(700 / fps, w, h), 192, 512);
            ms = 500 / fps;
            roughFrame();
        }
        ok = way(from, to, w, h, float(t), drawn, look, *static_cast<WayMemory *>(transition->child), at, again, side, ms);
    }
    // Without a graphics card one picture melts into the other.
    const int k = int(std::lround(t * 256));
    for (int i = 0; !ok && i < size; ++i) drawn[i] = uint8_t((from[i] * (256 - k) + to[i] * k + 128) >> 8);

    *image = drawn;
    *format = mlt_image_rgba;
    *width = w;
    *height = h;
    mlt_properties_set_int(pa, "format", mlt_image_rgba);
    mlt_properties_set_int(pa, "width", w);
    mlt_properties_set_int(pa, "height", h);
    mlt_frame_set_image(a, drawn, size, mlt_pool_release);
    return 0;
}

mlt_frame process(mlt_transition transition, mlt_frame a, mlt_frame b)
{
    mlt_frame_push_service(a, transition);
    mlt_frame_push_frame(a, b);
    mlt_frame_push_get_image(a, get_image);
    return a;
}

} // namespace

extern "C" mlt_transition transition_favor_way_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_transition transition = mlt_transition_new();
    if (transition) {
        transition->child = new WayMemory;
        transition->process = process;
        transition->close = [](mlt_transition t) {
            delete static_cast<WayMemory *>(t->child);
            t->child = nullptr;
            t->close = nullptr;
            mlt_transition_close(t);
        };
        mlt_properties p = MLT_TRANSITION_PROPERTIES(transition);
        mlt_properties_set_int(p, "_transition_type", 1); // pictures only
        mlt_properties_set_int(p, "kind", 0);
        mlt_properties_set_double(p, "angle", 0);
        mlt_properties_set_double(p, "amount", 60);
        mlt_properties_set(p, "colour", "#ffff9a3c");
    }
    return transition;
}
