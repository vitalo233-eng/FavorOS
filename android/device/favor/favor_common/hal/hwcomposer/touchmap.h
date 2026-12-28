// Keys, the mouse and a gamepad as fingers, for games made only for touch screens.
//
// The layout of a program is a text file the desktop writes (`favor-droid touch set`), one line
// for each control, fields separated by tabs. Places and sizes are parts of the window, 0..1 (a
// radius: of its shorter side). Codes are those of linux/input-event-codes.h, separated by commas.
//
//   mouse CODE        the key that gives the mouse to «look» and takes it back
//   pause CODE        the key that turns the controls off and on (to type in a chat)
//   tap X Y CODES                       a finger while the key is held
//   turbo X Y MS CODES                  a finger again and again while the key is held
//   swipe X Y DX DY MS CODES            one stroke
//   stick X Y R UP DOWN LEFT RIGHT PAD  the stick on the screen; PAD: 0 none, 1 left, 2 right
//   hint X Y NAME                       what is written over the game there (not for this class)
//   look X Y R SPEED PAD                turning the view: the mouse, PAD as above
#pragma once

#include <chrono>
#include <cstdint>
#include <functional>
#include <map>
#include <set>
#include <string>
#include <vector>

namespace favor::hwc {

class TouchMap {
  public:
    using Clock = std::chrono::steady_clock;
    // action: 0 down, 1 up, 2 move. Place in parts of the window.
    using Finger = std::function<void(int action, int finger, double x, double y)>;

    // Android knows fingers 0..31; the lower half belongs to real ones.
    static constexpr int kFirst = 16, kMouse = 31;
    // Sticks and triggers of a gamepad.
    enum Axis { kLeftX, kLeftY, kRightX, kRightY, kAxes };

    explicit TouchMap(Finger f) : finger_(std::move(f)) {}

    // False when the text has no controls: the program gets keys and the mouse as they are.
    bool load(const std::string& text);
    bool active() const { return loaded_ && !paused_; }
    // The mouse turns the view and does not point.
    bool looking() const { return active() && looking_; }

    // True when the code belongs to the layout (or while the mouse is taken): nobody else gets it.
    bool button(int code, bool down, Clock::time_point now);
    void motion(double dx, double dy, double width, double height, Clock::time_point now);
    void axis(Axis a, double value);
    // True while there is something to do later.
    bool tick(double width, double height, Clock::time_point now);
    void release();

    // A gamepad moves something of this layout.
    bool uses_pad() const { return loaded_ && uses_pad_; }

  private:
    enum Kind { kTap, kTurbo, kSwipe, kStick, kLook };
    struct Control {
        Kind kind;
        double x = 0, y = 0, r = 0;
        double dx = 0, dy = 0;  // swipe
        double speed = 1;
        int ms = 0;
        int pad = 0;
        std::vector<int> codes;  // a stick: up, down, left, right
        // What it does now.
        int finger = -1;
        double at_x = 0, at_y = 0;
        Clock::time_point since;
        bool held = false;
    };

    int take();
    void down(Control& c, double x, double y);
    void move(Control& c, double x, double y);
    void up(Control& c);
    void steer(Control& c, double width, double height);
    void turn(Control& c, double dx, double dy, Clock::time_point now);

    Finger finger_;
    std::vector<Control> controls_;
    std::set<int> held_;
    std::set<int> used_;
    double axes_[kAxes] = {};
    int mouse_key_ = 0, pause_key_ = 0;
    bool loaded_ = false, paused_ = false, looking_ = false, uses_pad_ = false;
    Clock::time_point ticked_;
};

}  // namespace favor::hwc
