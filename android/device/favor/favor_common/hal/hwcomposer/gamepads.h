// The gamepads of the PC. The desktop puts their devices into /dev/favor-pads, which only this
// process may open; Android has one gamepad of its own, which gets what they do while a window of
// Android is in front. So a game of the PC and a game of Android never hear the same press.
#pragma once

#include <android-base/unique_fd.h>

#include <functional>
#include <map>
#include <mutex>
#include <string>

namespace favor::hwc {

class Gamepads {
  public:
    // Buttons by their codes (the cross and the triggers too); sticks as TouchMap::Axis, -1..1.
    // True: the layout of the program took it, Android does not hear it.
    std::function<bool(int code, bool down)> button;
    std::function<bool(int axis, double value)> axis;

    void start();
    // Everything Android's gamepad holds is let go.
    void release();

  private:
    struct Range {
        int low = 0, high = 0;
    };
    struct Pad {
        android::base::unique_fd fd;
        std::map<int, Range> ranges;
        std::map<int, int> meaning;  // its axis -> the one of Android's gamepad
        std::map<int, bool> pressed;  // what its triggers and cross say as buttons
    };

    void loop();
    void scan();
    void open_pad(const std::string& name);
    void moved(Pad& p, int code, int value);
    void as_button(Pad& p, int code, bool down);
    void forward(int type, int code, int value);
    void sync();

    std::map<std::string, Pad> pads_;
    std::mutex mu_;  // Android's gamepad
    android::base::unique_fd out_;
    std::map<std::pair<int, int>, int> state_;
};

}  // namespace favor::hwc
