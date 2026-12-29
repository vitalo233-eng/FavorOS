// Checks of nodes in time and of the tracker, without a film.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "grade.h"
#include "track.h"
#include <chrono>
#include <cstdio>
#include <random>

using namespace favor;

static track::Sizes picture(double turn, double size, double x, double y)
{
    // Blobs of light on a still ground of other blobs; the first lie inside a circle that moves.
    static const auto blobs = [] {
        std::mt19937 r(7);
        std::uniform_real_distribution<double> u(0, 1);
        std::vector<std::array<double, 5>> b;
        for (int i = 0; i < 420; ++i) b.push_back({u(r) * 640, u(r) * 360, 3 + u(r) * 9, u(r) * 150 - 75, 0});
        for (int i = 0; i < 90; ++i) b.push_back({u(r) * 120 - 60, u(r) * 120 - 60, 3 + u(r) * 6, u(r) * 200 - 100, 1});
        return b;
    }();
    std::vector<double> v(640 * 360, 120);
    const double c = std::cos(turn) * size, s = std::sin(turn) * size;
    std::vector<uint8_t> out(640 * 360);
    const auto draw = [&](bool moving) {
        for (const auto &b : blobs) {
            if ((b[4] != 0) != moving) continue;
            const double bx = moving ? x + c * b[0] - s * b[1] : b[0], by = moving ? y + s * b[0] + c * b[1] : b[1], br = moving ? b[2] * size : b[2];
            for (int j = std::max(0, int(by - 3 * br)); j < std::min(360.0, by + 3 * br); ++j)
                for (int i = std::max(0, int(bx - 3 * br)); i < std::min(640.0, bx + 3 * br); ++i)
                    if (moving == (std::hypot(i - x, j - y) < 66 * size)) v[j * 640 + i] += b[3] * std::exp(-((i - bx) * (i - bx) + (j - by) * (j - by)) / (2 * br * br));
        }
    };
    draw(false);
    for (int j = 0; j < 360; ++j)
        for (int i = 0; i < 640; ++i)
            if (std::hypot(i - x, j - y) < 66 * size) v[j * 640 + i] = 130;
    draw(true);
    std::mt19937 grain(unsigned(x * 1000));
    for (size_t i = 0; i < out.size(); ++i) out[i] = uint8_t(std::clamp(v[i] + double(grain() % 7) - 3, 0., 255.));
    return {out.data(), 640, 360, 640};
}

int main()
{
    int bad = 0;
    // A node in time, written and read.
    const std::string text = "track:10|1/2/1/0;2/4/1.1/5 @0 sat:50 window:1 @20 sat:90 wx:0.7 cm:0/0;1/1";
    const auto m = grade::readMoving(text);
    const auto at = m.at(10);
    if (m.keys.size() != 2 || m.track.size() != 2 || std::abs(at.sat - 70) > 0.01f || std::abs(at.x - 0.61f) > 0.001f || at.shape != 1) { std::puts("a node in time is read wrongly"); ++bad; }
    if (grade::write(grade::readMoving(grade::write(m))) != grade::write(m)) { std::puts("a node in time is not the same after writing"); ++bad; }
    if (grade::write(grade::readMoving("lift:0|0|0.1 sat:60")) != "lift:0|0|0.1 sat:60") { std::puts("a still node has changed"); ++bad; }
    auto n = m.at(11);
    m.unfollow(n, 11);
    if (std::abs(n.x - m.set(11).x) > 1e-5f || std::abs(n.turn - m.set(11).turn) > 1e-4f) { std::puts("what follows does not go back"); ++bad; }
    // Something that goes, turns and grows before a still ground.
    const auto way = [](int f) { return std::array<double, 4>{f * 0.6 * M_PI / 180, 1 + f * 0.004, 200 + f * 5.3, 170 + 25 * std::sin(f * 0.15)}; };
    auto w = way(0);
    auto was = picture(w[0], w[1], w[2], w[3]);
    double x = w[2], y = w[3], turn = 0, size = 1, worst = 0, ms = 0;
    int f = 1;
    for (; f <= 40; ++f) {
        w = way(f);
        auto now = picture(w[0], w[1], w[2], w[3]);
        const auto t0 = std::chrono::steady_clock::now();
        const auto by = track::follow(was, now, [&](float px, float py) { return std::hypot(px - x, py - y) < 55 * size; });
        ms += std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count();
        if (!by) break;
        const auto p = (*by)({float(x), float(y)});
        x = p.x; y = p.y; turn += by->turn(); size *= by->size();
        worst = std::max(worst, std::hypot(x - w[2], y - w[3]));
        was = std::move(now);
    }
    printf("track: %d frames, worst %.2f px, turn %.2f of 24, size %.3f of 1.160, %.1f ms a frame\n", f - 1, worst, turn, size, ms / 40);
    if (f != 41 || worst > 2 || std::abs(turn - 24) > 1.5 || std::abs(size - 1.16) > 0.03) ++bad;
    return bad;
}
