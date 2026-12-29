// Walks a file forwards and backwards; the pictures must be the same ones.
#include <framework/mlt.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }
static unsigned long look(mlt_producer p, int at)
{
    mlt_frame f = NULL; uint8_t *image = NULL; mlt_image_format format = mlt_image_yuv420p; int w = 1920, h = 1080;
    mlt_producer_seek(p, at);
    mlt_service_get_frame(MLT_PRODUCER_SERVICE(p), &f, 0);
    unsigned long sum = 5381;
    if (!mlt_frame_get_image(f, &image, &format, &w, &h, 0) && image)
        for (int i = 0; i < w * h * 3 / 2; i += 7) sum = sum * 33 + image[i];
    mlt_frame_close(f);
    return sum;
}
int main(int argc, char **argv)
{
    mlt_factory_init(NULL);
    mlt_profile profile = mlt_profile_init(NULL);
    profile->width = 1920; profile->height = 1080; profile->frame_rate_num = argc > 2 ? atoi(argv[2]) : 25; profile->frame_rate_den = 1;
    mlt_producer p = mlt_factory_producer(profile, "avformat", argv[1]);
    if (!p) return 2;
    mlt_properties_set_int(MLT_PRODUCER_PROPERTIES(p), "noimagecache", 1);
    static unsigned long ahead[220], back[220];
    double t = now();
    for (int i = 0; i < 220; i++) ahead[i] = look(p, i);
    double a = now() - t, worst = 0; t = now();
    for (int i = 219; i >= 0; i--) { double s = now(); back[i] = look(p, i); s = now() - s; if (s > worst) worst = s; }
    double b = now() - t; int wrong = 0;
    for (int i = 0; i < 220; i++) wrong += ahead[i] != back[i];
    for (int i = 60; i < 70; i++) wrong += look(p, i) != ahead[i]; // turns round
    for (int i = 68; i > 40; i -= 3) wrong += look(p, i) != ahead[i]; // leaps
    for (int i = 41; i < 45; i++) wrong += look(p, i) != ahead[i];
    int last = mlt_producer_get_length(p) - 1;
    for (int i = last - 14; i <= last; i++) ahead[i - last + 14] = look(p, i); // over the end and back into the film
    worst = 0;
    look(p, last);
    for (int i = last - 14; i <= last; i++) { double s = now(); wrong += look(p, i) != ahead[i - last + 14]; s = now() - s; if (s > worst) worst = s; }
    printf("end: wrong %d worst %.0f ms\n", wrong, worst * 1000);
    printf("wrong %d, ahead %.1f ms, back %.1f ms a frame, worst %.0f ms\n", wrong, a / 220 * 1000, b / 220 * 1000, worst * 1000);
    mlt_producer_close(p);
    return wrong != 0;
}
