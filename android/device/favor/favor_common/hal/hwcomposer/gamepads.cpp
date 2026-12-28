#define LOG_TAG "FavorPads"

#include "gamepads.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/uinput.h>
#include <log/log.h>
#include <math.h>
#include <poll.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include <algorithm>
#include <set>
#include <thread>
#include <vector>

#include "touchmap.h"

namespace favor::hwc {

using android::base::unique_fd;

static constexpr char kDir[] = "/dev/favor-pads";
static constexpr int kStickMax = 32767, kTriggerMax = 255;
static constexpr int kButtons[] = {BTN_SOUTH, BTN_EAST,   BTN_NORTH, BTN_WEST,   BTN_TL,
                                   BTN_TR,    BTN_SELECT, BTN_START, BTN_THUMBL, BTN_THUMBR};

static bool has(const uint8_t* bits, int code) { return bits[code / 8] & (1 << (code % 8)); }

void Gamepads::start() {
    std::thread([this] { loop(); }).detach();
}

void Gamepads::open_pad(const std::string& name) {
    unique_fd fd(open((std::string(kDir) + "/" + name).c_str(), O_RDONLY | O_NONBLOCK | O_CLOEXEC));
    if (fd < 0) {
        ALOGW("%s: %s", name.c_str(), strerror(errno));
        return;
    }
    uint8_t axes[ABS_CNT / 8 + 1] = {};
    ioctl(fd, EVIOCGBIT(EV_ABS, sizeof(axes)), axes);
    Pad p;
    p.meaning = {{ABS_X, ABS_X}, {ABS_Y, ABS_Y}, {ABS_HAT0X, ABS_HAT0X}, {ABS_HAT0Y, ABS_HAT0Y}};
    if (has(axes, ABS_RX) && has(axes, ABS_RY)) {
        p.meaning.insert({{ABS_RX, ABS_RX}, {ABS_RY, ABS_RY}, {ABS_Z, ABS_Z}, {ABS_RZ, ABS_RZ}});
    } else {  // the other habit: Z and RZ are the right stick
        p.meaning.insert({{ABS_Z, ABS_RX}, {ABS_RZ, ABS_RY}, {ABS_BRAKE, ABS_Z}, {ABS_GAS, ABS_RZ}});
    }
    for (auto it = p.meaning.begin(); it != p.meaning.end();) {
        input_absinfo info{};
        if (has(axes, it->first) && ioctl(fd, EVIOCGABS(it->first), &info) == 0 &&
            info.maximum > info.minimum) {
            p.ranges[it->first] = {info.minimum, info.maximum};
            ++it;
        } else {
            it = p.meaning.erase(it);
        }
    }
    p.fd = std::move(fd);
    pads_[name] = std::move(p);
    ALOGI("gamepad %s", name.c_str());
}

// Android's own gamepad: there while the PC has one, under the name every game knows.
static unique_fd make_pad() {
    unique_fd fd(open("/dev/uinput", O_WRONLY | O_NONBLOCK | O_CLOEXEC));
    if (fd < 0) {
        ALOGE("/dev/uinput: %s", strerror(errno));
        return fd;
    }
    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    ioctl(fd, UI_SET_EVBIT, EV_ABS);
    for (int b : kButtons) ioctl(fd, UI_SET_KEYBIT, b);
    auto axis = [&](int code, int low, int high, int fuzz, int flat) {
        uinput_abs_setup a{};
        a.code = static_cast<uint16_t>(code);
        a.absinfo.minimum = low;
        a.absinfo.maximum = high;
        a.absinfo.fuzz = fuzz;
        a.absinfo.flat = flat;
        ioctl(fd, UI_ABS_SETUP, &a);
    };
    for (int a : {ABS_X, ABS_Y, ABS_RX, ABS_RY}) axis(a, -kStickMax - 1, kStickMax, 16, 128);
    for (int a : {ABS_Z, ABS_RZ}) axis(a, 0, kTriggerMax, 0, 0);
    for (int a : {ABS_HAT0X, ABS_HAT0Y}) axis(a, -1, 1, 0, 0);
    uinput_setup setup{};
    // The desktop knows it by this name and keeps it from the programs of the PC.
    strlcpy(setup.name, "FavorOS Gamepad", sizeof(setup.name));
    setup.id = {.bustype = BUS_USB, .vendor = 0x045e, .product = 0x028e, .version = 0x110};
    if (ioctl(fd, UI_DEV_SETUP, &setup) < 0 || ioctl(fd, UI_DEV_CREATE) < 0) {
        ALOGE("gamepad: %s", strerror(errno));
        fd.reset();
    }
    return fd;
}

void Gamepads::scan() {
    std::set<std::string> there;
    if (DIR* dir = opendir(kDir)) {
        while (dirent* e = readdir(dir)) {
            if (!strncmp(e->d_name, "event", 5)) there.insert(e->d_name);
        }
        closedir(dir);
    }
    for (auto it = pads_.begin(); it != pads_.end();) {
        it = there.count(it->first) ? std::next(it) : pads_.erase(it);
    }
    for (auto& name : there) {
        if (!pads_.count(name)) open_pad(name);
    }
    std::lock_guard lock(mu_);
    if (!pads_.empty() && out_ < 0) out_ = make_pad();
    if (pads_.empty() && out_ >= 0) {
        out_.reset();
        state_.clear();
    }
}

void Gamepads::forward(int type, int code, int value) {
    std::lock_guard lock(mu_);
    if (out_ < 0) return;
    int& now = state_[{type, code}];
    if (now == value) return;
    now = value;
    input_event ev{};
    ev.type = static_cast<uint16_t>(type);
    ev.code = static_cast<uint16_t>(code);
    ev.value = value;
    if (write(out_, &ev, sizeof(ev)) < 0) ALOGW("gamepad: %s", strerror(errno));
}

void Gamepads::sync() {
    std::lock_guard lock(mu_);
    if (out_ < 0) return;
    input_event ev{};
    ev.type = EV_SYN;
    if (write(out_, &ev, sizeof(ev)) < 0) ALOGW("gamepad: %s", strerror(errno));
}

void Gamepads::release() {
    std::vector<std::pair<int, int>> held;
    {
        std::lock_guard lock(mu_);
        for (auto& [what, value] : state_) {
            if (value) held.push_back(what);
        }
    }
    for (auto& [type, code] : held) forward(type, code, 0);
    if (!held.empty()) sync();
}

void Gamepads::as_button(Pad& p, int code, bool down) {
    bool& now = p.pressed[code];
    if (now == down) return;
    now = down;
    button(code, down);
}

void Gamepads::moved(Pad& p, int code, int value) {
    auto m = p.meaning.find(code);
    if (m == p.meaning.end()) return;
    const Range& r = p.ranges[code];
    double part = std::clamp(static_cast<double>(value - r.low) / (r.high - r.low), 0.0, 1.0);
    int to = m->second;
    switch (to) {
        case ABS_HAT0X:
        case ABS_HAT0Y: {
            int v = part < 0.25 ? -1 : part > 0.75 ? 1 : 0;
            as_button(p, to == ABS_HAT0X ? BTN_DPAD_LEFT : BTN_DPAD_UP, v < 0);
            as_button(p, to == ABS_HAT0X ? BTN_DPAD_RIGHT : BTN_DPAD_DOWN, v > 0);
            if (!axis(-1, 0)) forward(EV_ABS, to, v);
            break;
        }
        case ABS_Z:
        case ABS_RZ:
            as_button(p, to == ABS_Z ? BTN_TL2 : BTN_TR2, part > 0.4);
            if (!axis(-1, 0)) forward(EV_ABS, to, static_cast<int>(lround(part * kTriggerMax)));
            break;
        default: {
            double v = part * 2 - 1;
            int a = to == ABS_X    ? TouchMap::kLeftX
                    : to == ABS_Y  ? TouchMap::kLeftY
                    : to == ABS_RX ? TouchMap::kRightX
                                   : TouchMap::kRightY;
            if (!axis(a, v)) forward(EV_ABS, to, static_cast<int>(lround(v * kStickMax)));
        }
    }
}

void Gamepads::loop() {
    unique_fd watch(inotify_init1(IN_CLOEXEC | IN_NONBLOCK));
    if (watch < 0 || inotify_add_watch(watch, kDir, IN_CREATE | IN_DELETE | IN_ATTRIB) < 0) {
        ALOGI("%s: %s", kDir, strerror(errno));
        return;
    }
    scan();
    while (true) {
        std::vector<pollfd> fds = {{watch.get(), POLLIN, 0}};
        std::vector<std::string> names;
        for (auto& [name, p] : pads_) {
            fds.push_back({p.fd.get(), POLLIN, 0});
            names.push_back(name);
        }
        if (poll(fds.data(), fds.size(), -1) < 0) continue;
        for (size_t i = 1; i < fds.size(); i++) {
            if (!fds[i].revents) continue;
            Pad& p = pads_[names[i - 1]];
            input_event ev[32];
            ssize_t n = read(p.fd, ev, sizeof(ev));
            if (n < 0 && errno != EAGAIN) {
                pads_.erase(names[i - 1]);  // pulled out
                release();
                continue;
            }
            for (ssize_t k = 0; k < n / static_cast<ssize_t>(sizeof(ev[0])); k++) {
                if (ev[k].type == EV_ABS) moved(p, ev[k].code, ev[k].value);
                if (ev[k].type == EV_SYN) sync();
                if (ev[k].type != EV_KEY || ev[k].value > 1) continue;
                int code = ev[k].code;
                // The cross and the triggers of some are buttons as well; the axis has said it.
                if (p.pressed.count(code)) continue;
                if (button(code, ev[k].value)) continue;
                if (std::find(std::begin(kButtons), std::end(kButtons), code) != std::end(kButtons)) {
                    forward(EV_KEY, code, ev[k].value);
                } else if (code >= BTN_DPAD_UP && code <= BTN_DPAD_RIGHT) {
                    bool up_down = code <= BTN_DPAD_DOWN;
                    int way = code == BTN_DPAD_UP || code == BTN_DPAD_LEFT ? -1 : 1;
                    forward(EV_ABS, up_down ? ABS_HAT0Y : ABS_HAT0X, ev[k].value * way);
                }
            }
        }
        if (fds[0].revents) {
            char buf[4096];
            while (read(watch, buf, sizeof(buf)) > 0) {
            }
            scan();
        }
    }
}

}  // namespace favor::hwc
