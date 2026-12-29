// favor-cut-people FILE FROM TO STEP SPEED FPS_NUM FPS_DEN : where the main face of a film is, for a frame that follows it.
// Writes "SIZE w h" of the picture as it is shown, then a line for every looked at frame: FRAME x y height, 0…1, or FRAME - .
// SPDX-License-Identifier: GPL-3.0-or-later
#include "faces.h"
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <framework/mlt.h>
#include <string>

int main(int argc, char **argv)
{
    if (argc < 8) return 2;
    const int from = atoi(argv[2]), to = atoi(argv[3]), step = std::max(1, atoi(argv[4]));
    const double speed = atof(argv[5]);
    mlt_factory_init(nullptr);
    mlt_profile probe = mlt_profile_init(nullptr);
    mlt_producer film = mlt_factory_producer(probe, nullptr, argv[1]);
    if (!film) return 1;
    mlt_producer_probe(film);
    mlt_profile_from_producer(probe, film);
    const double shape = mlt_profile_dar(probe) > 0 ? mlt_profile_dar(probe) : 16. / 9;
    printf("SIZE %d %d\n", int(std::lround(probe->height * shape)), probe->height);
    mlt_producer_close(film);
    // Small pictures of the film's own shape and frame rate: at another one it would be read from a key frame every time.
    mlt_profile profile = mlt_profile_init(nullptr);
    const int big = 960;
    profile->width = shape >= 1 ? big : int(big * shape) / 2 * 2;
    profile->height = shape >= 1 ? int(big / shape) / 2 * 2 : big;
    profile->sample_aspect_num = profile->sample_aspect_den = 1;
    profile->display_aspect_num = profile->width;
    profile->display_aspect_den = profile->height;
    profile->frame_rate_num = probe->frame_rate_num;
    profile->frame_rate_den = probe->frame_rate_den;
    const double pace = speed * mlt_profile_fps(probe) * std::max(1, atoi(argv[7])) / std::max(1, atoi(argv[6]));
    profile->is_explicit = 1;
    film = mlt_factory_producer(profile, nullptr, argv[1]);
    if (!film) return 1;
    favor::Face main{};
    bool have = false;
    for (int f = from; f <= to; f += step) {
        mlt_producer_seek(film, mlt_position(std::lround(f * pace)));
        mlt_frame frame = nullptr;
        mlt_service_get_frame(MLT_PRODUCER_SERVICE(film), &frame, 0);
        uint8_t *image = nullptr;
        mlt_image_format format = mlt_image_rgba;
        int w = profile->width, h = profile->height;
        std::vector<favor::Face> faces;
        if (frame && !mlt_frame_get_image(frame, &image, &format, &w, &h, 0) && image && format == mlt_image_rgba) faces = favor::findFaces(image, w, h, big, 0.65f);
        // The largest one; the one that was followed before keeps its place unless another is much larger.
        const favor::Face *best = nullptr;
        double most = 0;
        for (const favor::Face &a : faces) {
            double worth = double(a.w) * a.h * a.sure;
            if (have) {
                const double away = std::hypot(a.x + a.w / 2 - main.x - main.w / 2, a.y + a.h / 2 - main.y - main.h / 2);
                if (away < std::max(a.w, main.w) * 1.2) worth *= 2.5;
            }
            if (worth > most) {
                most = worth;
                best = &a;
            }
        }
        if (best) {
            main = *best;
            have = true;
            printf("%d %.4f %.4f %.4f\n", f, main.x + main.w / 2, main.y + main.h / 2, main.h);
        } else {
            printf("%d -\n", f);
        }
        fflush(stdout);
        if (frame) mlt_frame_close(frame);
    }
    mlt_producer_close(film);
    // Threads of the cards may still be busy: nothing is taken down.
    std::quick_exit(0);
}
