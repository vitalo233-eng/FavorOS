// Grade: one node of the colour page. Colours go through a cube baked from the node, places through its window.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "grade.h"
#include "module.h"
#include <cstring>
#include <memory>
#include <mutex>

using namespace favor;
using grade::Node;

namespace {

typedef float Four __attribute__((vector_size(16)));

struct Baked
{
    std::string from;
    Node node;
    int size = 33;
    std::vector<Four> cube; // red runs fastest; the fourth number is the key
};

struct Private
{
    std::mutex lock;
    std::shared_ptr<const Baked> ready;
    std::string from;
    std::shared_ptr<const grade::Moving> film;
};

std::shared_ptr<const grade::Moving> film(Private *p, const char *text)
{
    std::lock_guard guard(p->lock);
    if (!p->film || p->from != text) {
        p->film = std::make_shared<grade::Moving>(grade::readMoving(text));
        p->from = text;
    }
    return p->film;
}

/// What the cube is made of: a window that only moves needs no new one.
Node coloursOf(Node n)
{
    const Node r;
    n.shape = 0; n.shapeInvert = false;
    n.x = r.x; n.y = r.y; n.w = r.w; n.h = r.h; n.turn = r.turn; n.soft = r.soft;
    n.detail = r.detail;
    return n;
}

struct Bake
{
    Baked *to;
    const grade::Colour *colour;
};

int bakeSlice(int, int index, int count, void *data)
{
    auto &b = *static_cast<Bake *>(data);
    const int n = b.to->size, from = n * index / count, end = n * (index + 1) / count;
    for (int z = from; z < end; ++z)
        for (int y = 0; y < n; ++y)
            for (int x = 0; x < n; ++x) {
                const float in[3] = {x / (n - 1.f), y / (n - 1.f), z / (n - 1.f)};
                float out[3];
                (*b.colour)(in, out);
                b.to->cube[(size_t(z) * n + y) * n + x] = Four{out[0], out[1], out[2], b.colour->key(in)};
            }
    return 0;
}

std::shared_ptr<const Baked> baked(Private *p, const Node &node)
{
    const std::string text = grade::write(node);
    std::lock_guard guard(p->lock);
    if (p->ready && p->ready->from == text) return p->ready;
    auto b = std::make_shared<Baked>();
    b->from = text;
    b->node = node;
    bool fine = b->node.key || !b->node.lut.empty();
    for (const auto &c : b->node.curve) fine |= !c.empty();
    b->size = fine ? 65 : 33;
    b->cube.resize(size_t(b->size) * b->size * b->size);
    const grade::Colour colour(b->node);
    Bake job{b.get(), &colour};
    mlt_slices_run_normal(0, bakeSlice, &job);
    return p->ready = b;
}

/// The four corners of the tetrahedron a colour lies in.
inline Four look(const Baked &b, float r, float g, float bl)
{
    const int n = b.size;
    const float k = n - 1;
    r *= k; g *= k; bl *= k;
    const int x = std::min(int(r), n - 2), y = std::min(int(g), n - 2), z = std::min(int(bl), n - 2);
    const float fx = r - x, fy = g - y, fz = bl - z;
    const Four *c = &b.cube[(size_t(z) * n + y) * n + x];
    const int X = 1, Y = n, Z = n * n;
    const auto s = [](float v) { return Four{v, v, v, v}; };
    int one, two;
    float a, m, i;
    if (fx > fy) {
        if (fy > fz) { one = X; two = X + Y; a = fx; m = fy; i = fz; }
        else if (fx > fz) { one = X; two = X + Z; a = fx; m = fz; i = fy; }
        else { one = Z; two = X + Z; a = fz; m = fx; i = fy; }
    } else {
        if (fz > fy) { one = Z; two = Y + Z; a = fz; m = fy; i = fx; }
        else if (fz > fx) { one = Y; two = Y + Z; a = fy; m = fz; i = fx; }
        else { one = Y; two = X + Y; a = fy; m = fx; i = fz; }
    }
    return c[0] * s(1 - a) + c[one] * s(a - m) + c[two] * s(m - i) + c[X + Y + Z] * s(i);
}

struct Job
{
    const Baked *b;
    const Node *node;
    void *image;
    int width, height;
    bool deep, show;
    // The light around every place, for the detail of the middle tones.
    std::vector<float> near;
    int nw = 0, nh = 0, step = 1;
};

template<class T> void rows(const Job &j, int from, int to)
{
    constexpr float top = sizeof(T) == 1 ? 255 : 65535;
    const Four up{top, top, top, 1}, half{0.5f, 0.5f, 0.5f, 0};
    const Node &n = *j.node;
    const grade::Window window(n, j.width, j.height);
    const float detail = n.detail / 100 * 1.5f;
    for (int y = from; y < to; ++y) {
        T *p = static_cast<T *>(j.image) + size_t(y) * j.width * 4;
        for (int x = 0; x < j.width; ++x, p += 4) {
            const Four in{p[0] / top, p[1] / top, p[2] / top, 0};
            Four out = look(*j.b, in[0], in[1], in[2]);
            float a = out[3];
            if (n.shape != Node::None) a *= window(x, y);
            if (detail != 0) {
                const float gx = std::clamp((x + 0.5f) / j.step - 0.5f, 0.f, j.nw - 1.001f), gy = std::clamp((y + 0.5f) / j.step - 0.5f, 0.f, j.nh - 1.001f);
                const int ix = int(gx), iy = int(gy);
                const float fx = gx - ix, fy = gy - iy, *q = &j.near[size_t(iy) * j.nw + ix];
                const float around = (q[0] * (1 - fx) + q[1] * fx) * (1 - fy) + (q[j.nw] * (1 - fx) + q[j.nw + 1] * fx) * fy;
                const float l = 0.2126f * in[0] + 0.7152f * in[1] + 0.0722f * in[2], add = (l - around) * detail * 4 * l * (1 - l);
                out += Four{add, add, add, 0};
            }
            if (j.show) { // what the key and the window take, as light; the rest is grey
                const float grey = 0.3f;
                out = in * Four{a, a, a, a} + Four{grey, grey, grey, 0} * Four{1 - a, 1 - a, 1 - a, 0};
            } else {
                out = in + (out - in) * Four{a, a, a, 0};
            }
            const Four v = out * up + half;
            for (int c = 0; c < 3; ++c) p[c] = T(std::clamp(v[c], 0.f, top));
        }
    }
}

int slice(int, int index, int count, void *data)
{
    const auto &j = *static_cast<Job *>(data);
    const int from = j.height * index / count, to = j.height * (index + 1) / count;
    if (j.deep) rows<uint16_t>(j, from, to);
    else rows<uint8_t>(j, from, to);
    return 0;
}

/// Brightness of the picture, small and blurred.
void around(Job &j)
{
    j.step = std::max(2, j.height / 135);
    j.nw = std::max(2, j.width / j.step);
    j.nh = std::max(2, j.height / j.step);
    j.near.resize(size_t(j.nw) * j.nh);
    const float top = j.deep ? 65535 : 255;
    for (int y = 0; y < j.nh; ++y)
        for (int x = 0; x < j.nw; ++x) {
            const size_t at = (size_t(std::min(j.height - 1, y * j.step + j.step / 2)) * j.width + std::min(j.width - 1, x * j.step + j.step / 2)) * 4;
            float c[3];
            for (int i = 0; i < 3; ++i) c[i] = (j.deep ? static_cast<uint16_t *>(j.image)[at + i] : static_cast<uint8_t *>(j.image)[at + i]) / top;
            j.near[size_t(y) * j.nw + x] = grade::luma(c);
        }
    std::vector<float> line;
    const auto blur = [&](float *p, int n, int stride) {
        constexpr int R = 3;
        line.resize(n);
        for (int i = 0; i < n; ++i) line[i] = p[size_t(i) * stride];
        float sum = 0;
        for (int i = -R; i <= R; ++i) sum += line[std::clamp(i, 0, n - 1)];
        for (int i = 0; i < n; ++i) {
            p[size_t(i) * stride] = sum / (2 * R + 1);
            sum += line[std::min(n - 1, i + R + 1)] - line[std::max(0, i - R)];
        }
    };
    for (int pass = 0; pass < 2; ++pass) {
        for (int y = 0; y < j.nh; ++y) blur(&j.near[size_t(y) * j.nw], j.nw, 1);
        for (int x = 0; x < j.nw; ++x) blur(&j.near[x], j.nh, j.nw);
    }
}

bool showing(mlt_properties p) { return !exporting() && mlt_properties_get_int(p, "_show"); }

int get_image(mlt_frame frame, uint8_t **image, mlt_image_format *format, int *width, int *height, int)
{
    const int at = mlt_frame_pop_service_int(frame);
    auto filter = static_cast<mlt_filter>(mlt_frame_pop_service(frame));
    mlt_properties props = MLT_FILTER_PROPERTIES(filter);
    const bool deep = *format == mlt_image_rgba64 || *format == mlt_image_yuv422p16 || *format == mlt_image_yuv420p10 || *format == mlt_image_yuv444p10;
    *format = deep ? mlt_image_rgba64 : mlt_image_rgba;
    const int error = mlt_frame_get_image(frame, image, format, width, height, 1);
    if (error || !*image || (*format != mlt_image_rgba && *format != mlt_image_rgba64)) return error;
    const char *text = mlt_properties_get(props, "grade");
    const std::string safe = text ? text : "";
    auto own = static_cast<Private *>(filter->child);
    const Node node = film(own, safe.c_str())->at(at);
    const auto b = baked(own, coloursOf(node));
    Job j;
    j.b = b.get();
    j.node = &node;
    j.image = *image;
    j.width = *width;
    j.height = *height;
    j.deep = *format == mlt_image_rgba64;
    j.show = showing(props);
    if (node.detail != 0) around(j);
    mlt_slices_run_normal(0, slice, &j);
    return 0;
}

mlt_frame process(mlt_filter filter, mlt_frame frame)
{
    mlt_properties p = MLT_FILTER_PROPERTIES(filter);
    const char *text = mlt_properties_get(p, "grade");
    if ((text && *text && strcmp(text, "0")) || showing(p)) {
        mlt_frame_push_service(frame, filter);
        mlt_frame_push_service_int(frame, mlt_frame_get_position(frame)); // of the clip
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

} // namespace

extern "C" mlt_filter filter_favor_grade_init(mlt_profile, mlt_service_type, const char *, char *)
{
    mlt_filter filter = mlt_filter_new();
    if (filter) {
        filter->process = process;
        filter->close = close;
        filter->child = new Private;
        mlt_properties_set(MLT_FILTER_PROPERTIES(filter), "grade", "");
    }
    return filter;
}
