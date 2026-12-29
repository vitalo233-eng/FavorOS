// The colour of one node: primaries, curves, a key and a window. The same mathematics makes the film
// (filter_grade.cpp) and the small pictures of the nodes in the editor.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <charconv>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace favor::grade {

using Points = std::vector<std::pair<float, float>>;

/// A table of colours from a .cube file, of one or of three dimensions.
struct Cube
{
    int size = 0;
    bool deep = false; // three dimensions
    float low[3] = {0, 0, 0}, high[3] = {1, 1, 1};
    std::vector<std::array<float, 3>> v; // red runs fastest

    /// Nothing, if the file is not such a table.
    static std::shared_ptr<const Cube> load(const std::string &path)
    {
        std::ifstream f(std::filesystem::path(path), std::ios::binary);
        auto c = std::make_shared<Cube>();
        size_t want = 0;
        const auto three = [](std::string_view s, float *to) {
            for (int i = 0; i < 3; ++i) {
                s.remove_prefix(std::min(s.find_first_not_of(" \t"), s.size()));
                if (!s.empty() && s[0] == '+') s.remove_prefix(1);
                const auto r = std::from_chars(s.data(), s.data() + s.size(), to[i]);
                if (r.ec != std::errc() || !std::isfinite(to[i])) return false;
                s.remove_prefix(r.ptr - s.data());
            }
            return true;
        };
        for (std::string line; std::getline(f, line) && line.size() < 4096;) {
            std::string_view s = line;
            s.remove_prefix(std::min(s.find_first_not_of(" \t\r"), s.size()));
            if (s.empty() || s[0] == '#') continue;
            const auto starts = [&s](std::string_view w) { return s.substr(0, w.size()) == w; };
            if (starts("LUT_3D_SIZE") || starts("LUT_1D_SIZE")) {
                c->deep = starts("LUT_3D_SIZE");
                c->size = std::atoi(std::string(s.substr(11)).c_str());
                if (c->size < 2 || c->size > (c->deep ? 129 : 65536)) return nullptr;
                want = c->deep ? size_t(c->size) * c->size * c->size : c->size;
                c->v.reserve(want);
            } else if (starts("DOMAIN_MIN")) {
                if (!three(s.substr(10), c->low)) return nullptr;
            } else if (starts("DOMAIN_MAX")) {
                if (!three(s.substr(10), c->high)) return nullptr;
            } else if ((s[0] >= '0' && s[0] <= '9') || s[0] == '-' || s[0] == '+' || s[0] == '.') {
                std::array<float, 3> a;
                if (!want || c->v.size() >= want || !three(s, a.data())) return nullptr;
                c->v.push_back(a);
            }
        }
        if (!want || c->v.size() != want) return nullptr;
        for (int i = 0; i < 3; ++i)
            if (!(c->high[i] > c->low[i])) return nullptr;
        return c;
    }

    /// The same table for all who ask; read again when the file has changed.
    static std::shared_ptr<const Cube> of(const std::string &path)
    {
        struct Known { std::filesystem::file_time_type when; std::shared_ptr<const Cube> cube; };
        static std::mutex lock;
        static std::map<std::string, Known> known;
        if (path.empty()) return nullptr;
        std::error_code no;
        const auto when = std::filesystem::last_write_time(path, no);
        if (no) return nullptr;
        std::lock_guard guard(lock);
        const auto it = known.find(path);
        if (it != known.end() && it->second.when == when) return it->second.cube;
        if (known.size() > 64) known.clear();
        return (known[path] = {when, load(path)}).cube;
    }

    void operator()(float *c) const
    {
        float at[3], part[3];
        int cell[3];
        for (int i = 0; i < 3; ++i) {
            at[i] = std::clamp((c[i] - low[i]) / (high[i] - low[i]), 0.f, 1.f) * (size - 1);
            cell[i] = std::min(int(at[i]), size - 2);
            part[i] = at[i] - cell[i];
        }
        if (!deep) {
            for (int i = 0; i < 3; ++i) c[i] = v[cell[i]][i] * (1 - part[i]) + v[cell[i] + 1][i] * part[i];
            return;
        }
        // Along the widest part first: greys stay grey, as in the programs that make such tables.
        int order[3] = {0, 1, 2};
        std::sort(order, order + 3, [&](int a, int b) { return part[a] > part[b]; });
        const size_t stride[3] = {1, size_t(size), size_t(size) * size};
        size_t i = cell[0] + cell[1] * stride[1] + cell[2] * stride[2];
        float out[3];
        for (int k = 0; k < 3; ++k) out[k] = v[i][k] * (1 - part[order[0]]);
        for (int s = 0; s < 3; ++s) {
            i += stride[order[s]];
            const float w = part[order[s]] - (s < 2 ? part[order[s + 1]] : 0);
            for (int k = 0; k < 3; ++k) out[k] += v[i][k] * w;
        }
        std::copy(out, out + 3, c);
    }
};

/// As it is written in the project: `lift:0|0|0.1 sat:60 cm:0/0;0.5/0.6;1/1`; what is neutral is left out.
struct Node
{
    float lift[3] = {0, 0, 0}, gamma[3] = {1, 1, 1}, gain[3] = {1, 1, 1}, offset[3] = {0, 0, 0};
    float temp = 0, tint = 0, contrast = 1, pivot = 0.435f, detail = 0;
    float boost = 0, shadows = 0, highlights = 0, sat = 50, hue = 50, mix = 100;
    /// Master, red, green, blue; hue against hue, saturation, brightness; brightness and saturation against saturation.
    enum Curve { Master, Red, Green, Blue, HueHue, HueSat, HueLum, LumSat, SatSat, Curves };
    Points curve[Curves];
    bool key = false, keyInvert = false;
    float keyHue[3] = {0.5f, 0.12f, 0.05f};                                           // centre, half width, softness
    float keySat[4] = {0.1f, 1, 0.08f, 0.05f}, keyLum[4] = {0, 1, 0.05f, 0.05f};      // low, high and their softness
    enum Shape { None, Circle, Box, Gradient };
    int shape = None;
    bool shapeInvert = false;
    float x = 0.5f, y = 0.5f, w = 0.25f, h = 0.25f, turn = 0, soft = 0.1f; // parts of the picture's height, the place in parts of both sides
    float opacity = 100;
    std::string lut; // the path of a .cube file

    bool operator==(const Node &) const = default;
    bool colourless() const
    {
        Node a = *this, b;
        a.key = a.keyInvert = a.shapeInvert = false;
        a.shape = None;
        std::copy(b.keyHue, b.keyHue + 3, a.keyHue);
        std::copy(b.keySat, b.keySat + 4, a.keySat);
        std::copy(b.keyLum, b.keyLum + 4, a.keyLum);
        a.x = b.x; a.y = b.y; a.w = b.w; a.h = b.h; a.turn = b.turn; a.soft = b.soft; a.pivot = b.pivot;
        a.opacity = b.opacity;
        return a == b;
    }
};

inline constexpr const char *curveNames[Node::Curves] = {"cm", "cr", "cg", "cb", "hh", "hs", "hl", "ls", "ss"};
inline bool neutralIsHalf(int curve) { return curve >= Node::HueHue; }
inline bool aroundTheWheel(int curve) { return curve >= Node::HueHue && curve <= Node::HueLum; }

/// Calls `f(name, pointer, count)` for every group of numbers; the one list for reading and writing.
template<class N, class F> void numbers(N &n, F f)
{
    f("lift", n.lift, 3); f("gamma", n.gamma, 3); f("gain", n.gain, 3); f("offset", n.offset, 3);
    f("temp", &n.temp, 1); f("tint", &n.tint, 1); f("contrast", &n.contrast, 1); f("pivot", &n.pivot, 1); f("detail", &n.detail, 1);
    f("boost", &n.boost, 1); f("shadows", &n.shadows, 1); f("highlights", &n.highlights, 1);
    f("sat", &n.sat, 1); f("hue", &n.hue, 1); f("mix", &n.mix, 1); f("opacity", &n.opacity, 1);
    f("kh", n.keyHue, 3); f("ks", n.keySat, 4); f("kl", n.keyLum, 4);
    f("wx", &n.x, 1); f("wy", &n.y, 1); f("ww", &n.w, 1); f("wh", &n.h, 1); f("wt", &n.turn, 1); f("wsoft", &n.soft, 1);
}

/// Numbers with a point in any language of the computer.
inline float number(std::string_view s, size_t *used = nullptr)
{
    size_t i = 0;
    double sign = 1, v = 0, part = 0.1;
    if (i < s.size() && (s[i] == '-' || s[i] == '+')) sign = s[i++] == '-' ? -1 : 1;
    for (; i < s.size() && s[i] >= '0' && s[i] <= '9'; ++i) v = v * 10 + (s[i] - '0');
    if (i < s.size() && s[i] == '.')
        for (++i; i < s.size() && s[i] >= '0' && s[i] <= '9'; ++i, part /= 10) v += (s[i] - '0') * part;
    if (used) *used = i;
    return float(sign * v);
}

inline std::string text(float v)
{
    long n = std::lround(std::abs(double(v)) * 10000);
    std::string s = std::to_string(n / 10000), rest = std::to_string(10000 + n % 10000).substr(1);
    while (!rest.empty() && rest.back() == '0') rest.pop_back();
    return (v < 0 && n ? "-" : "") + s + (rest.empty() ? "" : "." + rest);
}

/// A path in one word, without what divides words here.
inline std::string packed(const std::string &s)
{
    std::string out;
    for (const char ch : s) {
        const auto c = static_cast<unsigned char>(ch);
        if (c <= ' ' || c == '%' || c == '=' || c == '|' || c == ';' || c >= 127) {
            constexpr char hex[] = "0123456789ABCDEF";
            out += {'%', hex[c >> 4], hex[c & 15]};
        } else out += ch;
    }
    return out;
}

inline std::string unpacked(std::string_view s)
{
    std::string out;
    for (size_t i = 0; i < s.size(); ++i) {
        int c = 0;
        if (s[i] == '%' && i + 2 < s.size() && std::from_chars(&s[i + 1], &s[i + 1] + 2, c, 16).ptr == &s[i + 1] + 2) {
            out += char(c);
            i += 2;
        } else out += s[i];
    }
    return out;
}

inline Node read(std::string_view all)
{
    Node n;
    while (!all.empty()) {
        const size_t end = std::min(all.find(' '), all.size());
        std::string_view token = all.substr(0, end);
        all.remove_prefix(std::min(end + 1, all.size()));
        const size_t colon = token.find(':');
        if (colon == token.npos) continue;
        const std::string_view name = token.substr(0, colon);
        std::string_view value = token.substr(colon + 1);
        if (name == "key") { n.key = true; n.keyInvert = value == "-1"; continue; }
        if (name == "lut") { n.lut = unpacked(value); continue; }
        if (name == "window") {
            const int s = int(number(value));
            n.shape = std::clamp(std::abs(s), 0, 3);
            n.shapeInvert = s < 0;
            continue;
        }
        const auto next = [&value]() {
            size_t used = 0;
            const float v = number(value, &used);
            value.remove_prefix(std::min(used + 1, value.size()));
            return v;
        };
        numbers(n, [&](const char *is, float *to, int count) {
            if (name == is)
                for (int i = 0; i < count && !value.empty(); ++i) to[i] = next();
        });
        for (int c = 0; c < Node::Curves; ++c)
            if (name == curveNames[c]) {
                while (!value.empty() && n.curve[c].size() < 64) {
                    const float x = next(), y = value.empty() ? 0 : next();
                    n.curve[c].emplace_back(std::clamp(x, 0.f, 1.f), std::clamp(y, 0.f, 1.f));
                }
                std::stable_sort(n.curve[c].begin(), n.curve[c].end(), [](auto &a, auto &b) { return a.first < b.first; });
            }
    }
    return n;
}

inline std::string write(const Node &n)
{
    static const Node plain;
    std::string out;
    std::vector<const float *> was;
    numbers(plain, [&](const char *, const float *p, int) { was.push_back(p); });
    size_t at = 0;
    numbers(n, [&](const char *name, const float *p, int count) {
        const float *q = was[at++];
        if (std::equal(p, p + count, q)) return;
        out += std::string(name) + ":";
        for (int i = 0; i < count; ++i) out += (i ? "|" : "") + text(p[i]);
        out += " ";
    });
    for (int c = 0; c < Node::Curves; ++c)
        if (!n.curve[c].empty()) {
            out += std::string(curveNames[c]) + ":";
            for (size_t i = 0; i < n.curve[c].size(); ++i) out += (i ? ";" : "") + text(n.curve[c][i].first) + "/" + text(n.curve[c][i].second);
            out += " ";
        }
    if (n.key) out += n.keyInvert ? "key:-1 " : "key:1 ";
    if (n.shape) out += "window:" + std::to_string(n.shapeInvert ? -n.shape : n.shape) + " ";
    if (!n.lut.empty()) out += "lut:" + packed(n.lut) + " ";
    if (!out.empty()) out.pop_back();
    return out;
}

/// A node in time: `@0 lift:… @50 lift:…` are its states at frames of the clip, between which it goes over from one to
/// the next; `track:20|dx/dy/size/turn;…` is where its window was taken by what it follows, frame after frame.
struct Moving
{
    struct Track { float x = 0, y = 0, size = 1, turn = 0; }; // the way in hundredths of both sides
    Node base;
    std::vector<std::pair<int, Node>> keys; // by time
    int from = 0;
    std::vector<Track> track;

    static Node between(const Node &a, const Node &b, float t)
    {
        if (t <= 0) return a;
        if (t >= 1) return b;
        Node n = a;
        std::vector<const float *> to;
        numbers(b, [&](const char *, const float *p, int) { to.push_back(p); });
        size_t at = 0;
        numbers(n, [&](const char *, float *p, int count) {
            const float *q = to[at++];
            for (int i = 0; i < count; ++i) p[i] += (q[i] - p[i]) * t;
        });
        for (int c = 0; c < Node::Curves; ++c)
            if (a.curve[c].size() == b.curve[c].size())
                for (size_t i = 0; i < n.curve[c].size(); ++i) {
                    n.curve[c][i].first += (b.curve[c][i].first - a.curve[c][i].first) * t;
                    n.curve[c][i].second += (b.curve[c][i].second - a.curve[c][i].second) * t;
                }
        return n;
    }
    /// What was set by hand.
    Node set(int frame) const
    {
        if (keys.empty()) return base;
        size_t i = 0;
        while (i < keys.size() && keys[i].first <= frame) ++i;
        if (i == 0) return keys.front().second;
        if (i == keys.size()) return keys.back().second;
        const auto &a = keys[i - 1], &b = keys[i];
        return between(a.second, b.second, float(frame - a.first) / (b.first - a.first));
    }
    Track taken(int frame) const { return track.empty() ? Track() : track[std::clamp(frame - from, 0, int(track.size()) - 1)]; }
    void follow(Node &n, int frame) const
    {
        const Track t = taken(frame);
        n.x += t.x / 100; n.y += t.y / 100; n.w *= t.size; n.h *= t.size; n.turn += t.turn;
    }
    void unfollow(Node &n, int frame) const
    {
        const Track t = taken(frame);
        n.x -= t.x / 100; n.y -= t.y / 100; n.w /= t.size; n.h /= t.size; n.turn -= t.turn;
    }
    Node at(int frame) const
    {
        Node n = set(frame);
        follow(n, frame);
        return n;
    }
    /// The state at a frame; without keys that of all.
    void put(int frame, const Node &n)
    {
        if (keys.empty()) base = n;
        else key(frame, n);
    }
    void key(int frame, const Node &n)
    {
        auto it = std::lower_bound(keys.begin(), keys.end(), frame, [](const auto &k, int f) { return k.first < f; });
        if (it != keys.end() && it->first == frame) it->second = n;
        else keys.insert(it, {frame, n});
    }
    bool keyAt(int frame) const { return std::any_of(keys.begin(), keys.end(), [&](const auto &k) { return k.first == frame; }); }
    bool still() const { return keys.size() < 2 && track.empty(); }
};

inline Moving readMoving(std::string_view all)
{
    Moving m;
    size_t start = 0;
    int key = -1;
    const auto part = [&](size_t end) {
        const Node n = read(all.substr(start, end - start));
        if (key < 0) m.base = n; else m.key(key, n);
    };
    for (size_t i = 0; i < all.size();) {
        const size_t end = std::min(all.find(' ', i), all.size());
        std::string_view token = all.substr(i, end - i);
        if (!token.empty() && token[0] == '@') {
            part(i);
            key = std::max(0, int(number(token.substr(1))));
            start = end;
        } else if (token.substr(0, 6) == "track:") {
            token.remove_prefix(6);
            const auto next = [&token]() {
                size_t used = 0;
                const float v = number(token, &used);
                token.remove_prefix(std::min(used + 1, token.size()));
                return v;
            };
            m.from = int(next());
            while (!token.empty() && m.track.size() < 1000000) {
                Moving::Track t;
                t.x = next(); t.y = next(); t.size = std::clamp(next(), 0.01f, 100.f); t.turn = next();
                m.track.push_back(t);
            }
        }
        i = end + 1;
    }
    part(all.size());
    return m;
}

inline std::string write(const Moving &m)
{
    std::string out;
    if (!m.track.empty()) {
        out = "track:" + std::to_string(m.from) + "|";
        for (size_t i = 0; i < m.track.size(); ++i) {
            const auto &t = m.track[i];
            out += (i ? ";" : "") + text(t.x) + "/" + text(t.y) + "/" + text(t.size) + "/" + text(t.turn);
        }
    }
    const auto more = [&out](const std::string &s) { if (!s.empty()) out += (out.empty() ? "" : " ") + s; };
    if (m.keys.empty()) more(write(m.base));
    for (const auto &[frame, n] : m.keys) {
        more("@" + std::to_string(frame));
        more(write(n));
    }
    return out;
}

/// A smooth line through the points that never swings past them (Fritsch–Carlson).
class Line
{
public:
    Line(Points p, bool ring) : m_p(std::move(p))
    {
        if (ring && !m_p.empty()) { // hue goes round: the ends know of each other
            const Points own = m_p;
            m_p.insert(m_p.begin(), {own.back().first - 1, own.back().second});
            if (own.size() > 1) m_p.insert(m_p.begin(), {own[own.size() - 2].first - 1, own[own.size() - 2].second});
            m_p.emplace_back(own.front().first + 1, own.front().second);
            if (own.size() > 1) m_p.emplace_back(own[1].first + 1, own[1].second);
        }
        for (size_t i = 1; i < m_p.size();)
            if (m_p[i].first - m_p[i - 1].first < 1e-4f) m_p.erase(m_p.begin() + i); else ++i;
        const size_t n = m_p.size();
        m_t.assign(n, 0);
        if (n < 2) return;
        std::vector<float> d(n - 1);
        for (size_t i = 0; i + 1 < n; ++i) d[i] = (m_p[i + 1].second - m_p[i].second) / (m_p[i + 1].first - m_p[i].first);
        m_t[0] = d[0];
        m_t[n - 1] = d[n - 2];
        for (size_t i = 1; i + 1 < n; ++i) m_t[i] = d[i - 1] * d[i] <= 0 ? 0 : (d[i - 1] + d[i]) / 2;
        for (size_t i = 0; i + 1 < n; ++i) {
            if (d[i] == 0) { m_t[i] = m_t[i + 1] = 0; continue; }
            const float a = m_t[i] / d[i], b = m_t[i + 1] / d[i], s = a * a + b * b;
            if (s > 9) { const float k = 3 / std::sqrt(s); m_t[i] = k * a * d[i]; m_t[i + 1] = k * b * d[i]; }
        }
    }
    bool empty() const { return m_p.empty(); }
    float operator()(float x) const
    {
        if (m_p.empty()) return x;
        if (x <= m_p.front().first) return m_p.front().second;
        if (x >= m_p.back().first) return m_p.back().second;
        size_t i = 1;
        while (m_p[i].first < x) ++i;
        const auto &a = m_p[i - 1], &b = m_p[i];
        const float h = b.first - a.first, t = (x - a.first) / h, t2 = t * t, t3 = t2 * t;
        return std::clamp((2 * t3 - 3 * t2 + 1) * a.second + (t3 - 2 * t2 + t) * h * m_t[i - 1] + (3 * t2 - 2 * t3) * b.second + (t3 - t2) * h * m_t[i], 0.f, 1.f);
    }

private:
    Points m_p;
    std::vector<float> m_t;
};

inline float luma(const float *c) { return 0.2126f * c[0] + 0.7152f * c[1] + 0.0722f * c[2]; }

/// Hue, saturation and lightness, each 0…1.
inline std::array<float, 3> hsl(const float *c)
{
    const float hi = std::max({c[0], c[1], c[2]}), lo = std::min({c[0], c[1], c[2]}), d = hi - lo, l = (hi + lo) / 2;
    if (d < 1e-5f) return {0, 0, l};
    float h = hi == c[0] ? (c[1] - c[2]) / d : hi == c[1] ? 2 + (c[2] - c[0]) / d : 4 + (c[0] - c[1]) / d;
    h /= 6;
    return {h < 0 ? h + 1 : h, d / std::max(1e-4f, 1 - std::abs(2 * l - 1)), l};
}

inline float step(float a, float b, float x)
{
    if (b - a < 1e-5f) return x >= b ? 1 : 0;
    const float t = std::clamp((x - a) / (b - a), 0.f, 1.f);
    return t * t * (3 - 2 * t);
}

/// A node made ready for many colours.
class Colour
{
public:
    explicit Colour(const Node &n) : m(n), m_cube(Cube::of(n.lut))
    {
        for (int i = 0; i < Node::Curves; ++i) m_line.emplace_back(n.curve[i], aroundTheWheel(i));
        const float t = n.temp / 100, g = n.tint / 100;
        m_white[0] = 1 + 0.22f * t + 0.07f * g;
        m_white[1] = 1 - 0.13f * g;
        m_white[2] = 1 - 0.28f * t + 0.07f * g;
        const float y = luma(m_white);
        for (float &w : m_white) w /= y; // warmer, not brighter
        const float a = (n.hue - 50) / 50 * float(M_PI);
        m_cos = std::cos(a);
        m_sin = std::sin(a);
    }

    float key(const float *in) const
    {
        if (!m.key) return 1;
        const auto c = hsl(in);
        float d = std::abs(c[0] - m.keyHue[0]);
        d = std::min(d, 1 - d);
        float k = m.keyHue[1] >= 0.5f ? 1 : 1 - step(m.keyHue[1], m.keyHue[1] + m.keyHue[2], d);
        const auto in2 = [](const float *r, float v) {
            return (r[0] <= 0 ? 1 : step(r[0] - r[2], r[0], v)) * (r[1] >= 1 ? 1 : 1 - step(r[1], r[1] + r[3], v));
        };
        k *= in2(m.keySat, std::min(c[1], 1.f)) * in2(m.keyLum, c[2]);
        return m.keyInvert ? 1 - k : k;
    }

    void operator()(const float *in, float *c) const
    {
        const float was = luma(in);
        for (int i = 0; i < 3; ++i) {
            float v = in[i] * m_white[i] + m.offset[i];
            v = m.gain[i] * (v + m.lift[i] * (1 - v));
            v = v <= 0 ? v : std::pow(v, 1 / std::max(0.02f, m.gamma[i]));
            if (m.contrast != 1) v = contrast(v);
            c[i] = v;
        }
        if (m.shadows != 0 || m.highlights != 0) {
            const float y = std::clamp(luma(c), 0.f, 1.f), low = 1 - y;
            const float to = y + m.shadows / 100 * 1.6f * y * low * low * low + m.highlights / 100 * 1.6f * low * y * y * y;
            const float k = y > 1e-4f ? to / y : 1;
            for (int i = 0; i < 3; ++i) c[i] *= k;
        }
        float sat = m.sat / 50;
        if (m.boost != 0) { // dull colours first
            const float d = std::max({c[0], c[1], c[2]}) - std::min({c[0], c[1], c[2]});
            sat *= 1 + m.boost / 100 * (1 - std::clamp(d, 0.f, 1.f));
        }
        if (!m_line[Node::LumSat].empty()) sat *= 2 * m_line[Node::LumSat](std::clamp(luma(c), 0.f, 1.f));
        const bool turn = m.hue != 50;
        if (sat != 1 || turn) {
            const float y = luma(c);
            float u = (c[2] - y) * sat, v = (c[0] - y) * sat;
            if (turn) {
                const float cb = u / 1.8556f, cr = v / 1.5748f;
                u = (cb * m_cos - cr * m_sin) * 1.8556f;
                v = (cb * m_sin + cr * m_cos) * 1.5748f;
            }
            c[0] = y + v;
            c[2] = y + u;
            c[1] = (y - 0.2126f * c[0] - 0.0722f * c[2]) / 0.7152f;
        }
        byColour(c);
        for (int i = 0; i < 3; ++i) {
            c[i] = std::clamp(c[i], 0.f, 1.f);
            if (!m_line[Node::Red + i].empty()) c[i] = m_line[Node::Red + i](c[i]);
            if (!m_line[Node::Master].empty()) c[i] = m_line[Node::Master](c[i]);
        }
        if (m_cube) {
            (*m_cube)(c);
            for (int i = 0; i < 3; ++i) c[i] = std::clamp(c[i], 0.f, 1.f);
        }
        if (m.mix < 100) { // colours change, brightness comes back
            const float k = (1 - m.mix / 100) * (was - luma(c));
            for (int i = 0; i < 3; ++i) c[i] = std::clamp(c[i] + k, 0.f, 1.f);
        }
        if (m.opacity < 100)
            for (int i = 0; i < 3; ++i) c[i] = in[i] + (c[i] - in[i]) * m.opacity / 100;
    }

private:
    float contrast(float v) const
    {
        const float p = std::clamp(m.pivot, 0.02f, 0.98f), k = m.contrast;
        if (k < 1 || v <= 0 || v >= 1) return k < 1 ? (v - p) * k + p : v;
        return v < p ? p * std::pow(v / p, k) : 1 - (1 - p) * std::pow((1 - v) / (1 - p), k);
    }
    void byColour(float *c) const
    {
        const auto &hh = m_line[Node::HueHue], &hs = m_line[Node::HueSat], &hl = m_line[Node::HueLum], &ss = m_line[Node::SatSat];
        if (hh.empty() && hs.empty() && hl.empty() && ss.empty()) return;
        for (int i = 0; i < 3; ++i) c[i] = std::clamp(c[i], 0.f, 1.f);
        const float hi = std::max({c[0], c[1], c[2]}), lo = std::min({c[0], c[1], c[2]}), d = hi - lo;
        if (d < 1e-4f) return;
        float h = hsl(c)[0], s = d / hi, v = hi;
        const float weight = std::min(1.f, s * 4); // grey has no hue to speak of
        const float y = luma(c);
        float turn = 0, more = 1, light = 1;
        if (!hh.empty()) turn = (hh(h) - 0.5f) / 3;
        if (!hs.empty()) more *= 2 * hs(h);
        if (!hl.empty()) light = 1 + (2 * hl(h) - 1) * weight;
        if (!ss.empty()) more *= 2 * ss(std::min(1.f, s));
        if (turn != 0) {
            h += turn * 1.f;
            h -= std::floor(h);
            for (int i = 0; i < 3; ++i) {
                const float k = std::fmod((i == 0 ? 5.f : i == 1 ? 3.f : 1.f) + h * 6, 6.f);
                c[i] = v - v * s * std::max(0.f, std::min({k, 4 - k, 1.f}));
            }
            const float back = y - luma(c);
            for (int i = 0; i < 3; ++i) c[i] += back;
        }
        for (int i = 0; i < 3; ++i) c[i] = (y + (c[i] - y) * more) * light;
    }

    Node m;
    std::shared_ptr<const Cube> m_cube;
    std::vector<Line> m_line;
    float m_white[3], m_cos, m_sin;
};

/// How much of the node a place of the picture gets: 0…1.
class Window
{
public:
    Window(const Node &n, int width, int height)
        : m(n), m_w(width), m_h(height), m_cos(std::cos(n.turn / 180 * float(M_PI))), m_sin(std::sin(n.turn / 180 * float(M_PI)))
    {
    }
    float operator()(int px, int py) const
    {
        if (m.shape == Node::None) return 1;
        const float dx = (px + 0.5f - m.x * m_w) / m_h, dy = (py + 0.5f - m.y * m_h) / m_h;
        const float x = dx * m_cos + dy * m_sin, y = -dx * m_sin + dy * m_cos;
        const float w = std::max(0.005f, m.w), h = std::max(0.005f, m.h), soft = std::max(0.002f, m.soft);
        float far; // from the edge, outwards, in heights of the picture
        if (m.shape == Node::Circle) {
            const float r = std::hypot(x / w, y / h);
            far = r < 1e-4f ? -std::min(w, h) : (r - 1) * std::hypot(x, y) / r;
        } else if (m.shape == Node::Box) {
            const float ex = std::abs(x) - w, ey = std::abs(y) - h;
            far = std::hypot(std::max(ex, 0.f), std::max(ey, 0.f)) + std::min(std::max(ex, ey), 0.f);
        } else {
            far = y;
        }
        const float a = 1 - step(-soft, soft, far);
        return m.shapeInvert ? 1 - a : a;
    }

private:
    Node m;
    float m_w, m_h, m_cos, m_sin;
};

} // namespace favor::grade
