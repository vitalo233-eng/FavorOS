#include "touchmap.h"

#include <math.h>

#include <algorithm>
#include <sstream>

namespace favor::hwc {

using std::chrono::milliseconds;

static constexpr double kDead = 0.16;               // a stick at rest is never quite in the middle
static constexpr auto kLookRest = milliseconds(160);  // then the finger that turns is lifted
static constexpr size_t kMaxControls = 64;

static std::vector<std::string> split(const std::string& s, char by) {
    std::vector<std::string> out;
    std::stringstream in(s);
    for (std::string part; std::getline(in, part, by);) out.push_back(part);
    return out;
}

static double number(const std::string& s, double low, double high) {
    char* end = nullptr;
    double v = strtod(s.c_str(), &end);
    return end == s.c_str() || !isfinite(v) ? low : std::clamp(v, low, high);
}

static std::vector<int> codes(const std::string& s) {
    std::vector<int> out;
    for (auto& c : split(s, ',')) {
        if (int v = atoi(c.c_str()); v > 0) out.push_back(v);
    }
    return out;
}

bool TouchMap::load(const std::string& text) {
    release();
    controls_.clear();
    mouse_key_ = pause_key_ = 0;
    paused_ = looking_ = uses_pad_ = false;
    for (auto& line : split(text, '\n')) {
        auto f = split(line, '\t');
        if (f.size() == 2 && f[0] == "mouse") mouse_key_ = atoi(f[1].c_str());
        if (f.size() == 2 && f[0] == "pause") pause_key_ = atoi(f[1].c_str());
        if (f.size() < 4 || controls_.size() >= kMaxControls) continue;
        Control c{};
        c.x = number(f[1], 0, 1);
        c.y = number(f[2], 0, 1);
        if (f[0] == "tap" && f.size() == 4) {
            c.kind = kTap;
            c.codes = codes(f[3]);
        } else if (f[0] == "turbo" && f.size() == 5) {
            c.kind = kTurbo;
            c.ms = static_cast<int>(number(f[3], 30, 2000));
            c.codes = codes(f[4]);
        } else if (f[0] == "swipe" && f.size() == 7) {
            c.kind = kSwipe;
            c.dx = number(f[3], -1, 1);
            c.dy = number(f[4], -1, 1);
            c.ms = static_cast<int>(number(f[5], 30, 2000));
            c.codes = codes(f[6]);
        } else if (f[0] == "stick" && f.size() == 9) {
            c.kind = kStick;
            c.r = number(f[3], 0.02, 0.5);
            for (int i = 4; i < 8; i++) c.codes.push_back(atoi(f[i].c_str()));
            c.pad = atoi(f[8].c_str());
        } else if (f[0] == "look" && f.size() == 6) {
            c.kind = kLook;
            c.r = number(f[3], 0.05, 0.5);
            c.speed = number(f[4], 0.05, 10);
            c.pad = atoi(f[5].c_str());
        } else {
            continue;
        }
        uses_pad_ |= c.pad != 0;
        for (int k : c.codes) uses_pad_ |= k >= 0x130 && k < 0x230;
        controls_.push_back(std::move(c));
    }
    loaded_ = !controls_.empty();
    return loaded_;
}

int TouchMap::take() {
    for (int i = kFirst; i < kMouse; i++) {
        if (used_.insert(i).second) return i;
    }
    return -1;
}

void TouchMap::down(Control& c, double x, double y) {
    if (c.finger >= 0 || (c.finger = take()) < 0) return;
    c.at_x = std::clamp(x, 0.0, 1.0);
    c.at_y = std::clamp(y, 0.0, 1.0);
    finger_(0, c.finger, c.at_x, c.at_y);
}

void TouchMap::move(Control& c, double x, double y) {
    x = std::clamp(x, 0.0, 1.0);
    y = std::clamp(y, 0.0, 1.0);
    if (c.finger < 0 || (x == c.at_x && y == c.at_y)) return;
    c.at_x = x;
    c.at_y = y;
    finger_(2, c.finger, x, y);
}

void TouchMap::up(Control& c) {
    if (c.finger < 0) return;
    finger_(1, c.finger, c.at_x, c.at_y);
    used_.erase(c.finger);
    c.finger = -1;
}

void TouchMap::release() {
    for (auto& c : controls_) {
        up(c);
        c.held = false;
    }
    held_.clear();
    std::fill(std::begin(axes_), std::end(axes_), 0.0);
}

bool TouchMap::button(int code, bool down_, Clock::time_point now) {
    if (!loaded_) return false;
    if (code == pause_key_ && pause_key_) {
        if (down_) {
            release();
            paused_ = !paused_;
        }
        return true;
    }
    if (paused_) return false;
    if (code == mouse_key_ && mouse_key_) {
        bool can = std::any_of(controls_.begin(), controls_.end(), [](auto& c) { return c.kind == kLook; });
        if (down_ && can) {
            looking_ = !looking_;
            for (auto& c : controls_) {
                if (c.kind == kLook) up(c);
            }
        }
        return can;
    }
    bool mine = false;
    if (down_) held_.insert(code); else held_.erase(code);
    for (auto& c : controls_) {
        if (std::find(c.codes.begin(), c.codes.end(), code) == c.codes.end()) continue;
        mine = true;
        if (c.kind == kStick) continue;  // tick() steers it
        bool held = std::any_of(c.codes.begin(), c.codes.end(), [&](int k) { return held_.count(k) > 0; });
        if (held == c.held) continue;
        c.held = held;
        if (held && c.finger < 0) {
            c.since = now;
            down(c, c.x, c.y);
        } else if (!held && c.kind != kSwipe) {
            up(c);
        }
    }
    // Buttons of the mouse that have no place do not click under a pointer nobody sees.
    return mine || (looking_ && code >= 0x110 && code < 0x120);
}

void TouchMap::turn(Control& c, double dx, double dy, Clock::time_point now) {
    if (dx == 0 && dy == 0) return;
    c.since = now;
    if (c.finger < 0) down(c, c.x, c.y);
    double x = c.at_x + dx, y = c.at_y + dy;
    // At the end of the field the finger is put down in the middle again.
    if (fabs(x - c.x) > c.r || fabs(y - c.y) > c.r || x <= 0 || x >= 1 || y <= 0 || y >= 1) {
        up(c);
        down(c, c.x, c.y);
        x = c.x + std::clamp(dx, -c.r, c.r);
        y = c.y + std::clamp(dy, -c.r, c.r);
    }
    move(c, x, y);
}

void TouchMap::motion(double dx, double dy, double width, double height, Clock::time_point now) {
    if (!looking() || width <= 0 || height <= 0) return;
    for (auto& c : controls_) {
        if (c.kind == kLook) turn(c, dx * c.speed / width, dy * c.speed / height, now);
    }
}

void TouchMap::axis(Axis a, double value) { axes_[a] = std::clamp(value, -1.0, 1.0); }

void TouchMap::steer(Control& c, double width, double height) {
    auto on = [&](size_t i) { return c.codes.size() > i && c.codes[i] && held_.count(c.codes[i]) > 0; };
    double x = on(3) - on(2), y = on(1) - on(0);
    if (double n = hypot(x, y); n > 1) {
        x /= n;
        y /= n;
    }
    if (c.pad) {
        double px = axes_[c.pad == 1 ? kLeftX : kRightX], py = axes_[c.pad == 1 ? kLeftY : kRightY];
        if (hypot(px, py) > kDead) {
            x = px;
            y = py;
            if (double n = hypot(x, y); n > 1) {
                x /= n;
                y /= n;
            }
        }
    }
    if (x == 0 && y == 0) {
        up(c);
        return;
    }
    // Down in the middle first: many games put their stick where the finger lands.
    if (c.finger < 0) {
        down(c, c.x, c.y);
        return;
    }
    double r = c.r * std::min(width, height);
    move(c, c.x + x * r / width, c.y + y * r / height);
}

bool TouchMap::tick(double width, double height, Clock::time_point now) {
    double passed = std::clamp(std::chrono::duration<double>(now - ticked_).count(), 0.0, 0.05);
    ticked_ = now;
    if (!active() || width <= 0 || height <= 0) return false;
    bool more = false;
    for (auto& c : controls_) {
        switch (c.kind) {
            case kTap:
                break;
            case kTurbo:
                if (!c.held) break;
                more = true;
                if (now - c.since >= milliseconds(c.ms / 2)) {
                    c.since = now;
                    if (c.finger >= 0) up(c); else down(c, c.x, c.y);
                }
                break;
            case kSwipe: {
                if (c.finger < 0) break;
                more = true;
                double part = std::chrono::duration<double, std::milli>(now - c.since).count() / c.ms;
                move(c, c.x + c.dx * std::min(part, 1.0), c.y + c.dy * std::min(part, 1.0));
                if (part >= 1) up(c);
                break;
            }
            case kStick:
                steer(c, width, height);
                more |= c.finger >= 0;
                break;
            case kLook: {
                if (c.pad) {
                    double x = axes_[c.pad == 1 ? kLeftX : kRightX], y = axes_[c.pad == 1 ? kLeftY : kRightY];
                    double n = std::min(hypot(x, y), 1.0);
                    if (n > kDead) {
                        // Slow near the middle, for aiming.
                        double v = pow((n - kDead) / (1 - kDead), 1.7) * c.speed * 1100 * passed / n;
                        turn(c, x * v / width, y * v / height, now);
                    }
                }
                if (c.finger >= 0 && now - c.since > kLookRest) up(c);
                more |= c.finger >= 0;
                break;
            }
        }
    }
    return more;
}

}  // namespace favor::hwc
