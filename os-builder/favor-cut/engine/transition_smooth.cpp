// Smooth Cut: two shots that look alike are joined by a movement. What stands in both of them is found by the network and is led from
// one place to the other, instead of one picture melting into the next.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "neural.h"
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
    double t = std::clamp((mlt_transition_get_position(transition, a) + 0.5) / length, 0., 1.);
    // It starts and ends gently, like a movement of someone alive.
    const double soft = mlt_properties_exists(props, "ease") ? std::clamp(mlt_properties_get_double(props, "ease") / 100, 0., 1.) : 1;
    t = t * (1 - soft) + t * t * (3 - 2 * t) * soft;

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

    bool ok = false;
    if (haveMotion() && (exporting() || motionStarted())) {
        // Far movements are found better in a smaller picture.
        const double wanted = mlt_properties_exists(props, "detail") ? std::max(128., mlt_properties_get_double(props, "detail")) : 640;
        double part = std::min(1., wanted / std::max(w, h));
        if (const bool playing = playback(props, a); !exporting()) {
            const double can = motionWithin(playing ? 350. / std::max(1., mlt_profile_fps(profile)) : 1500);
            const double fits = std::sqrt(std::min(1., can * 1e6 / (double(w) * h)));
            if (playing && fits < part * 0.95) roughFrame();
            part = std::min(part, fits);
        }
        const int ww = std::max(128, int(w * part)), wh = std::max(72, int(h * part));
        ok = between(from, to, w, h, float(t), drawn, w, h, ww, wh);
    } else if (haveMotion()) {
        roughFrame(); // the network is being started
    }
    // Without a graphics card one picture melts into the other.
    const int k = int(std::lround(t * 256));
    for (int i = ok ? 3 : 0; i < size; i += ok ? 4 : 1) drawn[i] = uint8_t((from[i] * (256 - k) + to[i] * k + 128) >> 8);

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

extern "C" mlt_transition transition_favor_smooth_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_transition transition = mlt_transition_new();
    if (transition) {
        transition->process = process;
        mlt_properties_set_int(MLT_TRANSITION_PROPERTIES(transition), "_transition_type", 1); // pictures only
    }
    return transition;
}
