// Follows a piece of the picture from one frame to the next: points with something to see in them are found again by
// their surroundings (Lucas and Kanade, in several sizes), and most of them agree on one shift, turn and size.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <functional>
#include <optional>
#include <vector>

namespace favor::track {

struct Grey
{
    int w = 0, h = 0;
    std::vector<float> v;
    float at(int x, int y) const { return v[size_t(std::clamp(y, 0, h - 1)) * w + std::clamp(x, 0, w - 1)]; }
    float at(float x, float y) const
    {
        const int ix = int(std::floor(x)), iy = int(std::floor(y));
        const float fx = x - ix, fy = y - iy;
        return (at(ix, iy) * (1 - fx) + at(ix + 1, iy) * fx) * (1 - fy) + (at(ix, iy + 1) * (1 - fx) + at(ix + 1, iy + 1) * fx) * fy;
    }
};

struct Point { float x, y; };

/// One picture in several sizes, each half of the one before.
struct Sizes
{
    std::vector<Grey> level;
    Sizes() = default;
    Sizes(const uint8_t *luma, int w, int h, int stride)
    {
        Grey g{w, h, std::vector<float>(size_t(w) * h)};
        for (int y = 0; y < h; ++y)
            for (int x = 0; x < w; ++x) g.v[size_t(y) * w + x] = luma[size_t(y) * stride + x];
        level.push_back(std::move(g));
        while (level.size() < 5 && std::min(level.back().w, level.back().h) >= 48) {
            const Grey &a = level.back();
            Grey b{a.w / 2, a.h / 2, {}}, row{a.w / 2, a.h, {}};
            constexpr float k[5] = {1 / 16.f, 4 / 16.f, 6 / 16.f, 4 / 16.f, 1 / 16.f};
            row.v.resize(size_t(row.w) * row.h);
            b.v.resize(size_t(b.w) * b.h);
            for (int y = 0; y < row.h; ++y)
                for (int x = 0; x < row.w; ++x) {
                    float s = 0;
                    for (int i = -2; i <= 2; ++i) s += k[i + 2] * a.at(2 * x + i, y);
                    row.v[size_t(y) * row.w + x] = s;
                }
            for (int y = 0; y < b.h; ++y)
                for (int x = 0; x < b.w; ++x) {
                    float s = 0;
                    for (int i = -2; i <= 2; ++i) s += k[i + 2] * row.at(x, 2 * y + i);
                    b.v[size_t(y) * b.w + x] = s;
                }
            level.push_back(std::move(b));
        }
    }
};

/// The best points of a picture where `in` allows, spread over the place.
inline std::vector<Point> points(const Grey &g, const std::function<bool(float, float)> &in, int most = 180)
{
    struct Found { float worth; Point p; };
    std::vector<Found> all;
    constexpr int R = 3;
    int x0 = g.w, y0 = g.h, x1 = 0, y1 = 0;
    for (int y = 6; y < g.h - 6; y += 2)
        for (int x = 6; x < g.w - 6; x += 2)
            if (in(x, y)) { x0 = std::min(x0, x); x1 = std::max(x1, x); y0 = std::min(y0, y); y1 = std::max(y1, y); }
    const int cell = std::clamp(int(std::sqrt(std::max(1.0, double(x1 - x0) * (y1 - y0) / most))), 4, 24);
    for (int cy = y0; cy <= y1; cy += cell)
        for (int cx = x0; cx <= x1; cx += cell) {
            Found best{0, {}};
            for (int y = cy; y < std::min(cy + cell, y1 + 1); y += 2)
                for (int x = cx; x < std::min(cx + cell, x1 + 1); x += 2) {
                    if (!in(x, y)) continue;
                    float a = 0, b = 0, c = 0;
                    for (int j = -R; j <= R; ++j)
                        for (int i = -R; i <= R; ++i) {
                            const float dx = (g.at(x + i + 1, y + j) - g.at(x + i - 1, y + j)) / 2, dy = (g.at(x + i, y + j + 1) - g.at(x + i, y + j - 1)) / 2;
                            a += dx * dx; b += dx * dy; c += dy * dy;
                        }
                    const float worth = (a + c) / 2 - std::sqrt((a - c) * (a - c) / 4 + b * b);
                    if (worth > best.worth) best = {worth, {float(x), float(y)}};
                }
            if (best.worth > 40) all.push_back(best);
        }
    std::sort(all.begin(), all.end(), [](const Found &a, const Found &b) { return a.worth > b.worth; });
    std::vector<Point> out;
    for (const Found &f : all) {
        if (int(out.size()) >= most || f.worth < all.front().worth * 0.002f) break;
        out.push_back(f.p);
    }
    return out;
}

/// Where the surroundings of a point of `a` are in `b`.
inline std::optional<Point> find(const Sizes &a, const Sizes &b, Point p)
{
    constexpr int R = 7, N = (2 * R + 1) * (2 * R + 1);
    float dx = 0, dy = 0;
    for (int l = int(std::min(a.level.size(), b.level.size())) - 1; l >= 0; --l) {
        const Grey &A = a.level[l], &B = b.level[l];
        const float k = 1.f / (1 << l), x = (p.x + 0.5f) * k - 0.5f, y = (p.y + 0.5f) * k - 0.5f;
        float was[N], gx[N], gy[N], a11 = 0, a12 = 0, a22 = 0;
        int n = 0;
        for (int j = -R; j <= R; ++j)
            for (int i = -R; i <= R; ++i, ++n) {
                was[n] = A.at(x + i, y + j);
                gx[n] = (A.at(x + i + 1, y + j) - A.at(x + i - 1, y + j)) / 2;
                gy[n] = (A.at(x + i, y + j + 1) - A.at(x + i, y + j - 1)) / 2;
                a11 += gx[n] * gx[n]; a12 += gx[n] * gy[n]; a22 += gy[n] * gy[n];
            }
        const float det = a11 * a22 - a12 * a12;
        if (l < int(a.level.size()) - 1) { dx *= 2; dy *= 2; }
        if (det < 1) {
            if (l == 0) return std::nullopt;
            continue;
        }
        for (int step = 0; step < 14; ++step) {
            float light = 0;
            float now[N];
            n = 0;
            for (int j = -R; j <= R; ++j)
                for (int i = -R; i <= R; ++i, ++n) { now[n] = B.at(x + dx + i, y + dy + j); light += now[n] - was[n]; }
            light /= N; // a lamp switched on is no movement
            float e = 0, f = 0;
            for (n = 0; n < N; ++n) { const float d = was[n] - now[n] + light; e += d * gx[n]; f += d * gy[n]; }
            const float mx = (a22 * e - a12 * f) / det, my = (a11 * f - a12 * e) / det;
            dx += mx; dy += my;
            if (!std::isfinite(dx) || !std::isfinite(dy)) return std::nullopt;
            if (mx * mx + my * my < 1e-5f) break;
        }
    }
    const Point q{p.x + dx, p.y + dy};
    const Grey &g = b.level.front();
    if (q.x < 2 || q.y < 2 || q.x > g.w - 3 || q.y > g.h - 3) return std::nullopt;
    return q;
}

/// x' = a·x − b·y + c, y' = b·x + a·y + d
struct Move
{
    double a = 1, b = 0, c = 0, d = 0;
    Point operator()(Point p) const { return {float(a * p.x - b * p.y + c), float(b * p.x + a * p.y + d)}; }
    double size() const { return std::hypot(a, b); }
    double turn() const { return std::atan2(b, a) * 180 / M_PI; }
};

inline Move fit(const std::vector<std::pair<Point, Point>> &all)
{
    double mx = 0, my = 0, nx = 0, ny = 0, s = 0, p = 0, q = 0;
    for (const auto &[f, t] : all) { mx += f.x; my += f.y; nx += t.x; ny += t.y; }
    const double n = double(all.size());
    mx /= n; my /= n; nx /= n; ny /= n;
    for (const auto &[f, t] : all) {
        const double x = f.x - mx, y = f.y - my, u = t.x - nx, v = t.y - ny;
        s += x * x + y * y; p += x * u + y * v; q += x * v - y * u;
    }
    Move m;
    if (s > 1e-6) { m.a = p / s; m.b = q / s; }
    m.c = nx - m.a * mx + m.b * my;
    m.d = ny - m.b * mx - m.a * my;
    return m;
}

/// How what `in` holds in `a` has moved in `b`; nothing, when it is lost.
inline std::optional<Move> follow(const Sizes &a, const Sizes &b, const std::function<bool(float, float)> &in)
{
    std::vector<std::pair<Point, Point>> all;
    for (const Point &p : points(a.level.front(), in)) {
        const auto q = find(a, b, p);
        if (!q) continue;
        const auto back = find(b, a, *q); // who does not come back was somewhere else
        if (back && std::hypot(back->x - p.x, back->y - p.y) < 0.7f) all.push_back({p, *q});
    }
    if (all.size() < 4) return std::nullopt;
    const auto near = [&](const Move &m, double r) {
        std::vector<std::pair<Point, Point>> good;
        for (const auto &x : all) {
            const Point t = m(x.first);
            if (std::hypot(t.x - x.second.x, t.y - x.second.y) < r) good.push_back(x);
        }
        return good;
    };
    std::vector<std::pair<Point, Point>> best;
    uint32_t seed = 12345; // the same film gives the same track
    for (int i = 0; i < 160; ++i) {
        seed = seed * 1664525u + 1013904223u;
        const size_t k = (seed >> 8) % all.size();
        seed = seed * 1664525u + 1013904223u;
        const size_t l = (seed >> 8) % all.size();
        if (std::hypot(all[k].first.x - all[l].first.x, all[k].first.y - all[l].first.y) < 6) continue;
        const Move m = fit({all[k], all[l]});
        if (m.size() < 0.7 || m.size() > 1.4) continue;
        auto good = near(m, 1.2);
        if (good.size() > best.size()) best = std::move(good);
    }
    if (best.size() < 4 || best.size() * 4 < all.size()) return std::nullopt;
    for (int i = 0; i < 3; ++i) {
        const auto good = near(fit(best), i ? 0.7 : 1);
        if (good.size() < 4) break;
        best = good;
    }
    return fit(best);
}

/// Where a point of a picture seen long ago is now, when `about` tells nearly: its surroundings are turned and sized
/// by `about` before they are compared, so that small errors of many steps do not add up.
inline std::optional<Point> refind(const Grey &a, const Grey &b, Point p, const Move &about)
{
    constexpr int R = 7, N = (2 * R + 1) * (2 * R + 1);
    const double s2 = about.a * about.a + about.b * about.b;
    const float c = float(about.a / s2), s = float(about.b / s2);
    const auto old = [&](float i, float j) { return a.at(p.x + c * i + s * j, p.y - s * i + c * j); };
    const Point at = about(p);
    float was[N], gx[N], gy[N], a11 = 0, a12 = 0, a22 = 0, mean = 0;
    int n = 0;
    for (int j = -R; j <= R; ++j)
        for (int i = -R; i <= R; ++i, ++n) {
            was[n] = old(i, j);
            mean += was[n];
            gx[n] = (old(i + 1, j) - old(i - 1, j)) / 2;
            gy[n] = (old(i, j + 1) - old(i, j - 1)) / 2;
            a11 += gx[n] * gx[n]; a12 += gx[n] * gy[n]; a22 += gy[n] * gy[n];
        }
    mean /= N;
    const float det = a11 * a22 - a12 * a12;
    if (det < 1) return std::nullopt;
    float dx = 0, dy = 0, now[N], alike = 0;
    for (int step = 0; step < 20; ++step) {
        float light = 0;
        n = 0;
        for (int j = -R; j <= R; ++j)
            for (int i = -R; i <= R; ++i, ++n) { now[n] = b.at(at.x + dx + i, at.y + dy + j); light += now[n]; }
        light /= N;
        float e = 0, f = 0, ab = 0, aa = 0, bb = 0;
        for (n = 0; n < N; ++n) {
            const float u = was[n] - mean, v = now[n] - light, d = u - v;
            e += d * gx[n]; f += d * gy[n];
            ab += u * v; aa += u * u; bb += v * v;
        }
        alike = ab / std::sqrt(std::max(1.f, aa * bb));
        const float mx = (a22 * e - a12 * f) / det, my = (a11 * f - a12 * e) / det;
        dx += mx; dy += my;
        if (!(std::hypot(dx, dy) < 6)) return std::nullopt;
        if (mx * mx + my * my < 1e-5f) break;
    }
    if (alike < 0.85f) return std::nullopt; // hidden, or it looks otherwise now
    return Point{at.x + dx, at.y + dy};
}

/// The whole way from an old picture, made exact; nothing, when too little of it is still to be seen.
inline std::optional<Move> exact(const Grey &old, const Grey &now, const std::vector<Point> &of, const Move &about)
{
    std::vector<std::pair<Point, Point>> all;
    for (const Point &p : of)
        if (const auto q = refind(old, now, p, about)) all.push_back({p, *q});
    const size_t enough = std::max<size_t>(6, of.size() / 4);
    Move m = about;
    for (double r : {4., 1.5, 0.8}) {
        std::vector<std::pair<Point, Point>> good;
        for (const auto &x : all) {
            const Point t = m(x.first);
            if (std::hypot(t.x - x.second.x, t.y - x.second.y) < r) good.push_back(x);
        }
        if (good.size() < enough) return std::nullopt;
        m = fit(good);
    }
    return m;
}

/// One after the other.
inline Move then(const Move &f, const Move &g)
{
    return {g.a * f.a - g.b * f.b, g.b * f.a + g.a * f.b, g.a * f.c - g.b * f.d + g.c, g.b * f.c + g.a * f.d + g.d};
}

} // namespace favor::track
