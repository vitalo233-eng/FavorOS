// Smooth motion: frames that were never filmed are drawn between the filmed ones, for slowed clips and for clips with a low frame rate.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "neural.h"
#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <list>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

using namespace favor;

namespace {

struct Picture {
    int w = 0, h = 0;
    std::vector<uint8_t> rgba;
};

/// The file of the clip, opened once more to read the exact frames it has.
struct Reader {
    std::mutex lock;
    std::string path;
    mlt_profile profile = nullptr;
    mlt_producer producer = nullptr;
    double fps = 0;
    std::list<std::pair<int, std::shared_ptr<Picture>>> recent;

    ~Reader() { close(); }
    void close()
    {
        if (producer) mlt_producer_close(producer);
        if (profile) mlt_profile_close(profile);
        producer = nullptr;
        profile = nullptr;
        recent.clear();
    }
    bool open(mlt_profile like, const std::string &file)
    {
        if (file == path) return producer;
        close();
        path = file;
        // Reading at the frame rate of the file: one position is one filmed frame.
        profile = mlt_profile_clone(like);
        producer = mlt_factory_producer(profile, "avformat", file.c_str());
        if (!producer) return false;
        mlt_producer_probe(producer);
        mlt_properties p = MLT_PRODUCER_PROPERTIES(producer);
        const int num = mlt_properties_get_int(p, "meta.media.frame_rate_num"), den = mlt_properties_get_int(p, "meta.media.frame_rate_den");
        if (num <= 0 || den <= 0) {
            close();
            return false;
        }
        profile->frame_rate_num = num;
        profile->frame_rate_den = den;
        fps = double(num) / den;
        mlt_producer again = mlt_factory_producer(profile, "avformat", file.c_str());
        mlt_producer_close(producer);
        producer = again;
        if (producer) mlt_producer_set_speed(producer, 0);
        return producer;
    }
    std::shared_ptr<Picture> read(int index)
    {
        for (auto it = recent.begin(); it != recent.end(); ++it) {
            if (it->first == index) {
                recent.splice(recent.begin(), recent, it);
                return recent.front().second;
            }
        }
        if (index < 0 || index >= mlt_producer_get_length(producer)) return {};
        mlt_frame frame = nullptr;
        mlt_producer_seek(producer, index);
        mlt_service_get_frame(MLT_PRODUCER_SERVICE(producer), &frame, 0);
        if (!frame) return {};
        std::shared_ptr<Picture> picture;
        uint8_t *image = nullptr;
        mlt_image_format format = mlt_image_rgba;
        int w = mlt_properties_get_int(MLT_FRAME_PROPERTIES(frame), "meta.media.width"), h = mlt_properties_get_int(MLT_FRAME_PROPERTIES(frame), "meta.media.height");
        if (!mlt_frame_is_test_card(frame) && mlt_frame_get_image(frame, &image, &format, &w, &h, 0) == 0 && image) {
            picture = std::make_shared<Picture>();
            picture->w = w;
            picture->h = h;
            picture->rgba.resize(size_t(w) * h * 4);
            if (format == mlt_image_rgba) {
                memcpy(picture->rgba.data(), image, picture->rgba.size());
            } else if (format == mlt_image_rgb) {
                for (size_t i = 0, n = size_t(w) * h; i < n; ++i) {
                    memcpy(&picture->rgba[i * 4], image + i * 3, 3);
                    picture->rgba[i * 4 + 3] = 255;
                }
            } else {
                picture.reset();
            }
        }
        mlt_frame_close(frame);
        if (picture) {
            recent.emplace_front(index, picture);
            if (recent.size() > 4) recent.pop_back();
        }
        return picture;
    }
};

/// Another scene begins between the two frames: nothing lies between them.
bool cut(const Picture &a, const Picture &b)
{
    if (a.w != b.w || a.h != b.h) return true;
    long sum = 0, n = 0;
    for (int y = a.h / 32; y < a.h; y += std::max(1, a.h / 36)) {
        for (int x = a.w / 32; x < a.w; x += std::max(1, a.w / 64)) {
            const size_t i = (size_t(y) * a.w + x) * 4;
            sum += std::abs(a.rgba[i] - b.rgba[i]) + std::abs(a.rgba[i + 1] - b.rgba[i + 1]) + std::abs(a.rgba[i + 2] - b.rgba[i + 2]);
            n += 3;
        }
    }
    return n && sum / double(n) > 48;
}

int get_image(mlt_frame frame, uint8_t **image, mlt_image_format *format, int *width, int *height, int writable)
{
    auto filter = static_cast<mlt_filter>(mlt_frame_pop_service(frame));
    mlt_properties props = MLT_FILTER_PROPERTIES(filter);
    mlt_profile profile = mlt_service_profile(MLT_FILTER_SERVICE(filter));
    auto *reader = static_cast<Reader *>(filter->child);
    const auto plain = [&] { return mlt_frame_get_image(frame, image, format, width, height, writable); };

    mlt_producer producer = mlt_frame_get_original_producer(frame);
    if (!producer || !haveMotion()) return plain();
    producer = mlt_producer_cut_parent(producer);
    double seconds = -1; // in the file, when a link of the clip knows it
    // Editors copy properties between sources, the type with them; only a real chain is its own child.
    if (mlt_service_identify(MLT_PRODUCER_SERVICE(producer)) == mlt_service_chain_type && producer->child == producer) {
        auto *chain = reinterpret_cast<mlt_chain>(producer);
        for (int i = 0; i < mlt_chain_link_count(chain); ++i) {
            mlt_link link = mlt_chain_link(chain, i);
            const char *name = mlt_properties_get(MLT_LINK_PROPERTIES(link), "mlt_service");
            if (!name || strcmp(name, "timeremap")) continue;
            // Time bent by hand, or only brought to another frame rate: the link writes down the moment it shows.
            mlt_properties p = mlt_frame_get_unique_properties(frame, MLT_LINK_SERVICE(link));
            if (!p || !mlt_properties_exists(p, "source_time")) return plain();
            seconds = mlt_properties_get_double(p, "source_time");
        }
        producer = mlt_chain_get_source(chain);
        if (!producer) return plain();
        producer = mlt_producer_cut_parent(producer);
    }
    mlt_properties source = MLT_PRODUCER_PROPERTIES(producer);
    double speed = 1;
    const char *path = mlt_properties_get(source, "resource"), *service = mlt_properties_get(source, "mlt_service");
    if (mlt_properties_get(source, "warp_resource")) {
        speed = std::fabs(mlt_properties_get_double(source, "warp_speed"));
        path = mlt_properties_get(source, "warp_resource");
    } else if (!service || strncmp(service, "avformat", 8)) {
        return plain();
    }
    if (!path || speed <= 0) return plain();

    if (!exporting() && !motionStarted()) {
        roughFrame();
        return plain();
    }

    std::shared_ptr<Picture> a, b;
    double t = 0;
    {
        std::lock_guard<std::mutex> g(reader->lock);
        if (!reader->open(profile, path)) return plain();
        // The frame counts by the clock of the source that made it. Inside a slowed clip that is the file itself with a slowed clock.
        mlt_profile clock = mlt_service_profile(MLT_PRODUCER_SERVICE(producer));
        if (seconds < 0) seconds = mlt_frame_original_position(frame) * speed / mlt_profile_fps(clock ? clock : profile);
        const double x = seconds * reader->fps + 1e-4;
        const int i = int(std::floor(x));
        t = x - i;
        if (t < 0.02 || t > 0.98) return plain();
        a = reader->read(i);
        b = reader->read(i + 1);
    }
    if (!a || !b || cut(*a, *b)) return plain();

    const int W = *width > 0 ? *width : profile->width, H = *height > 0 ? *height : profile->height;
    double shape = mlt_frame_get_aspect_ratio(frame);
    if (shape <= 0) shape = 1;
    // Pixels of the canvas are not square when the preview is scaled unevenly.
    const double canvas = mlt_profile_dar(profile) * profile->height / profile->width; // of a full-size pixel
    const double dar = a->w * shape / a->h, room = double(W) / H * canvas;
    int cw = W, ch = H;
    if (dar > room * 1.01) ch = std::min(H, int(std::lround(H * room / dar)));
    else if (dar < room / 1.01) cw = std::min(W, int(std::lround(W * dar / room)));

    double ww = std::min(cw, a->w), wh = std::min(ch, a->h);
    if (const bool playing = playback(props, frame); !exporting()) {
        double can = motionWithin(playing ? 350. / std::max(1., mlt_profile_fps(profile)) : 1500);
        const double part = std::sqrt(std::min(1., can * 1e6 / (ww * wh)));
        if (playing && part < 0.95) roughFrame();
        ww = std::max(128., ww * part);
        wh = std::max(72., wh * part);
    }
    const int size = W * H * 4;
    auto *drawn = static_cast<uint8_t *>(mlt_pool_alloc(size));
    bool ok;
    if (cw == W && ch == H) {
        ok = between(a->rgba.data(), b->rgba.data(), a->w, a->h, float(t), drawn, W, H, int(ww), int(wh));
    } else {
        std::vector<uint8_t> part(size_t(cw) * ch * 4);
        ok = between(a->rgba.data(), b->rgba.data(), a->w, a->h, float(t), part.data(), cw, ch, int(ww), int(wh));
        memset(drawn, 0, size);
        for (int y = 0; ok && y < ch; ++y) memcpy(drawn + (size_t(y + (H - ch) / 2) * W + (W - cw) / 2) * 4, &part[size_t(y) * cw * 4], size_t(cw) * 4);
    }
    if (!ok) {
        mlt_pool_release(drawn);
        return plain();
    }
    *image = drawn;
    *format = mlt_image_rgba;
    *width = W;
    *height = H;
    mlt_properties_set_int(MLT_FRAME_PROPERTIES(frame), "format", mlt_image_rgba);
    mlt_properties_set_int(MLT_FRAME_PROPERTIES(frame), "width", W);
    mlt_properties_set_int(MLT_FRAME_PROPERTIES(frame), "height", H);
    mlt_frame_set_image(frame, drawn, size, mlt_pool_release);
    return 0;
}

mlt_frame process(mlt_filter filter, mlt_frame frame)
{
    // Super Scale after it leaves time for this work.
    mlt_properties_set_int(MLT_FRAME_PROPERTIES(frame), "favor.motion", 1);
    mlt_frame_push_service(frame, filter);
    mlt_frame_push_get_image(frame, get_image);
    return frame;
}

void close(mlt_filter filter)
{
    delete static_cast<Reader *>(filter->child);
    filter->child = nullptr;
    filter->close = nullptr;
    filter->parent.close = nullptr;
    mlt_service_close(&filter->parent);
}

} // namespace

extern "C" mlt_filter filter_favor_motion_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        filter->close = close;
        filter->child = new Reader;
    }
    return filter;
}
