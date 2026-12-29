// Moving titles over a picture, or alone on nothing.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "title.h"
#include <QApplication>
#include <QImage>
#include <climits>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <mutex>
extern "C" {
#include <framework/mlt.h>
}

using namespace favor;

namespace {

struct Private
{
    std::mutex lock;
    std::string from;
    title::Title title;
    QSize size;
    std::shared_ptr<const title::Letters> letters;
};

int get_image(mlt_frame frame, uint8_t **image, mlt_image_format *format, int *width, int *height, int writable)
{
    const int at = mlt_frame_pop_service_int(frame), length = mlt_frame_pop_service_int(frame);
    auto filter = static_cast<mlt_filter>(mlt_frame_pop_service(frame));
    mlt_properties props = MLT_FILTER_PROPERTIES(filter);
    mlt_profile profile = mlt_service_profile(MLT_FILTER_SERVICE(filter));
    *format = mlt_image_rgba;
    if (mlt_properties_get_int(props, "alone")) {
        if (*width < 1 || *height < 1) {
            *width = profile->width;
            *height = profile->height;
        }
        const int bytes = *width * *height * 4;
        *image = static_cast<uint8_t *>(mlt_pool_alloc(bytes));
        memset(*image, 0, bytes);
        mlt_frame_set_image(frame, *image, bytes, mlt_pool_release);
        mlt_properties_set_int(MLT_FRAME_PROPERTIES(frame), "format", *format);
    } else if (const int error = mlt_frame_get_image(frame, image, format, width, height, 1); error || *format != mlt_image_rgba) {
        return error;
    }
    (void) writable;
    auto own = static_cast<Private *>(filter->child);
    const char *raw = mlt_properties_get(props, "words");
    const std::string text = raw ? raw : "";
    title::Title now;
    std::shared_ptr<const title::Letters> letters;
    {
        std::lock_guard guard(own->lock);
        const QSize size(*width, *height);
        if (!own->letters || own->from != text || own->size != size) {
            own->from = text;
            own->size = size;
            own->title = title::read(QString::fromStdString(text));
            own->letters = std::make_shared<title::Letters>(own->title, QSizeF(size));
        }
        now = own->title;
        letters = own->letters;
    }
    // Painting wants the colours multiplied by their alpha.
    QImage straight(*image, *width, *height, *width * 4, QImage::Format_RGBA8888);
    const bool alone = mlt_properties_get_int(props, "alone");
    QImage canvas = alone ? QImage(*width, *height, QImage::Format_RGBA8888_Premultiplied) : straight.convertToFormat(QImage::Format_RGBA8888_Premultiplied);
    if (alone) canvas.fill(0);
    {
        QPainter p(&canvas);
        const double fps = mlt_profile_fps(profile);
        title::paint(p, QSizeF(canvas.size()), now, *letters, at / fps, std::max(1, length) / fps);
    }
    canvas.convertTo(QImage::Format_RGBA8888);
    for (int y = 0; y < *height; ++y) memcpy(straight.scanLine(y), canvas.constScanLine(y), size_t(*width) * 4);
    return 0;
}

mlt_frame process(mlt_filter filter, mlt_frame frame)
{
    const char *text = mlt_properties_get(MLT_FILTER_PROPERTIES(filter), "words");
    if (text && *text) {
        int length = mlt_filter_get_length2(filter, frame), at = mlt_filter_get_position(filter, frame);
        // On a clip that was cut shorter a title still comes at its beginning and goes at its end.
        auto on = static_cast<mlt_service>(mlt_properties_get_data(MLT_FILTER_PROPERTIES(filter), "service", nullptr));
        if (on && !mlt_filter_get_out(filter) && mlt_service_identify(on) == mlt_service_producer_type) {
            length = mlt_producer_get_playtime(MLT_PRODUCER(on));
            at = mlt_frame_get_position(frame) - mlt_producer_get_in(MLT_PRODUCER(on));
        }
        mlt_frame_push_service(frame, filter);
        mlt_frame_push_service_int(frame, length);
        mlt_frame_push_service_int(frame, at);
        mlt_frame_push_get_image(frame, get_image);
    }
    return frame;
}

void close(mlt_filter filter)
{
    delete static_cast<Private *>(filter->child);
    filter->child = nullptr;
    filter->close = nullptr;
    filter->parent.close = nullptr;
    mlt_service_close(&filter->parent);
}

mlt_filter init(mlt_profile, mlt_service_type, const char *, char *text)
{
    if (!qApp) { // letters need it; the editor has its own
        if (!getenv("DISPLAY") && !getenv("WAYLAND_DISPLAY") && !getenv("QT_QPA_PLATFORM")) setenv("QT_QPA_PLATFORM", "offscreen", 0);
        static int argc = 1;
        static char name[] = "favor-cut", *argv[] = {name, nullptr};
        new QApplication(argc, argv);
        const char *locale = mlt_properties_get_lcnumeric(mlt_global_properties());
        setlocale(LC_NUMERIC, locale && *locale ? locale : "C");
    }
    mlt_filter filter = mlt_filter_new();
    if (!filter) return nullptr;
    filter->child = new Private;
    filter->process = process;
    filter->close = close;
    if (text) mlt_properties_set(MLT_FILTER_PROPERTIES(filter), "words", text);
    return filter;
}

mlt_properties metadata(mlt_service_type, const char *, void *data)
{
    char file[PATH_MAX];
    snprintf(file, PATH_MAX, "%s/favor/%s", mlt_environment("MLT_DATA"), static_cast<char *>(data));
    return mlt_properties_parse_yaml(file);
}

} // namespace

extern "C" __attribute__((visibility("default"))) MLT_REPOSITORY
{
    MLT_REGISTER(mlt_service_filter_type, "favor_title", init);
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_title", metadata, const_cast<char *>("filter_title.yml"));
}
