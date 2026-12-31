// Windows of Android programs on the FavorOS desktop.
//
// Every program gets an Android display of its own, and every display is one Wayland window: its
// size, title, focus and closing are those of the window. Display 0 is Android's own and has no
// window. FavorBridge (`Windows.java`) decides which task lives on which display and talks to this
// process over the `favor_windows` socket, one line per message, fields separated by tabs:
//
//   to us:    open port w h app_id title | title port text | size port w h | raise port token
//             close port | fullscreen port 0|1 | cursor port shape
//             shape port n    (its program is: 0 of any shape, 1 wide only, 2 tall only)
//             turn port n     (its page wants the screen: 0 as it is held, 1 lying, 2 standing)
//             field kind asked x y h   (typed into in the window with the keys; see TypingService)
//             capitals 0|1    (the next letter begins a sentence)
//             edges port x y w h x y w h …   (parts where the edge of the screen is the program's)
//   from us:  scale port dpi w h | closed port | focus port 0|1 | shown port 0|1 | layout n
//             p port action x y button ms    (0 move, 1 press, 2 release, 3 leave)
//             s port x y h v ms              (scroll, in wheel steps)
//             t port action id x y ms        (0 down, 1 up, 2 move, 3 cancel)
//             text 0 string   (put into the field) | back port | hints port x|y|name x|y|name …
//
// Fingers from TouchMap::kFirst on are keys and the like (see touchmap.h), not the user's own.
#pragma once

#include <android-base/unique_fd.h>
#include <cutils/native_handle.h>
#include <wayland-client.h>

#include <condition_variable>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <thread>
#include <vector>

#include "gamepads.h"
#include "touchmap.h"

struct favor_gesture_exclusion_manager_v1;
struct wp_cursor_shape_device_v1;
struct wp_cursor_shape_manager_v1;
struct wp_fractional_scale_manager_v1;
struct wp_fractional_scale_v1;
struct wp_viewport;
struct wp_viewporter;
struct xdg_activation_v1;
struct xdg_surface;
struct xdg_toplevel;
struct xdg_wm_base;
struct zwp_idle_inhibit_manager_v1;
struct zwp_linux_dmabuf_v1;
struct zwp_pointer_constraints_v1;
struct zwp_relative_pointer_manager_v1;
struct zwp_relative_pointer_v1;
struct zxdg_decoration_manager_v1;
struct zxdg_toplevel_decoration_v1;
struct zwp_text_input_manager_v3;
struct zwp_text_input_v3;

namespace favor::hwc {

// What a display looks like to Android.
struct DisplayMode {
    int32_t id = 0;
    int32_t width = 1280;
    int32_t height = 800;
    int32_t period_ns = 16666667;
};

// A picture of one display, as SurfaceFlinger hands it over.
struct Picture {
    std::shared_ptr<native_handle_t> handle;
    wl_buffer* buffer = nullptr;
    bool pending = false;  // the compositor has not answered yet whether it can use it
    bool copied = false;   // it cannot: the pixels are copied
};

// A layer of a program that goes to the desktop as it is, without SurfaceFlinger drawing it anew.
struct Plane {
    int64_t layer = 0;
    int slot = -1;
    std::shared_ptr<native_handle_t> handle;
    android::base::unique_fd fence;  // when it is drawn
    bool fresh = false;              // a new picture, not the one of the last time
    bool opaque = false;
    double crop[4] = {};  // left, top, right, bottom in the picture
    int frame[4] = {};    // and on the display
};
// When the layer's previous picture may be drawn into again.
using Released = std::vector<std::pair<int64_t, android::base::unique_fd>>;

struct Window;

class Windows {
  public:
    // `connected` is told about displays that appear, change their size (again true) or go away.
    using Hotplug = std::function<void(int port, bool connected)>;

    Windows();
    ~Windows();
    bool start(const char* wayland_socket, int control_fd);
    void set_hotplug(Hotplug cb);

    std::vector<int> ports();
    DisplayMode mode(int port);
    // `fills`: something the program drew covers the whole display.
    void present(int port, int slot, std::shared_ptr<native_handle_t> new_handle,
                 android::base::unique_fd fence, bool fills);

    // Whether the window can show these layers themselves; `show` does it, lowest first. False when
    // the desktop refused one of them: from then on SurfaceFlinger composes this window.
    bool can_show(int port, const std::vector<Plane>& planes);
    bool show(int port, std::vector<Plane> planes, Released* released);
    // After `present`: the layers shown before that are off the screen.
    void leave_planes(int port, Released* released);
    void forget_layer(int port, int64_t layer);

    // Everything below is for the Wayland callbacks of windows.cpp.
    void dispatch_loop();
    void control_loop(int listen_fd);
    void present_loop();
    void resize_loop();
    void command(const std::vector<std::string>& f);
    void send(const std::string& line);
    void open_window(int port, int w, int h, const std::string& app_id, const std::string& title);
    void close_window(int port, bool tell);
    void apply_size(Window& w);
    void commit(Window& w);
    void stretch(Window& w);
    void drop_pictures(Window& w);
    bool copy_picture(Window& w, const Picture& p, wl_surface* to);
    wl_buffer* black();
    void import(Window& w, Picture& p, int64_t layer, int slot, bool opaque);
    void lay_planes(Window& w);
    void hide_planes(Window& w);
    void drop_plane(struct PlaneSurface& s);
    void release_wait(std::unique_lock<std::recursive_mutex>& lock, wl_buffer* buffer);
    Window* by_surface(wl_surface* s);
    void key(uint32_t code, bool down);
    void release_keys();
    void init_keyboard();
    void flush();
    // Keys, the mouse and gamepads as fingers.
    Window* in_front();
    void load_layout(Window& w);
    void show_hints(Window& w);
    void layouts_loop();
    void touch_loop();
    void hold_mouse(Window& w);
    // Programs that ask to keep the screen on (`favor.awake`, set by Android's power service).
    void awake_loop();
    void keep_awake(Window& w);
    // The text field of the program in front, for the keyboard of the desktop.
    void tell_field(bool anew);
    void tell_edges(Window& w);

    wl_display* display = nullptr;
    wl_registry* registry = nullptr;
    wl_compositor* compositor = nullptr;
    wl_subcompositor* subcompositor = nullptr;
    wl_shm* shm = nullptr;
    wl_seat* seat = nullptr;
    wl_keyboard* keyboard = nullptr;
    wl_pointer* pointer = nullptr;
    wl_touch* touch = nullptr;
    xdg_wm_base* wm_base = nullptr;
    zwp_linux_dmabuf_v1* dmabuf = nullptr;
    wp_viewporter* viewporter = nullptr;
    wp_fractional_scale_manager_v1* scales = nullptr;
    wp_cursor_shape_manager_v1* cursors = nullptr;
    wp_cursor_shape_device_v1* cursor = nullptr;
    zxdg_decoration_manager_v1* decorations = nullptr;
    xdg_activation_v1* activation = nullptr;
    zwp_pointer_constraints_v1* constraints = nullptr;
    zwp_relative_pointer_manager_v1* relatives = nullptr;
    zwp_relative_pointer_v1* relative = nullptr;
    uint32_t enter_serial = 0;
    favor_gesture_exclusion_manager_v1* exclusions = nullptr;
    zwp_idle_inhibit_manager_v1* idle = nullptr;
    bool awake_all = false;
    std::set<int> awake;  // windows
    zwp_text_input_manager_v3* typing = nullptr;
    zwp_text_input_v3* text_input = nullptr;
    bool text_entered = false;  // the desktop listens for the window in front
    bool field_on = false;
    int field_kind = 0, field_x = -1, field_y = -1, field_h = 0;
    bool capitals = false;
    std::string typed;

    std::recursive_mutex mu;
    std::condition_variable_any resize_cv;
    std::condition_variable_any touch_cv;
    std::condition_variable_any planes_cv;
    std::set<wl_buffer*> busy;  // pictures of layers the desktop still reads
    std::map<int, std::unique_ptr<Window>> windows;
    std::set<uint32_t> keys_down;
    std::map<int32_t, int> touches;  // finger -> window
    int32_t period_ns = 16666667;
    int pointer_port = 0;
    int keyboard_port = 0;
    double pointer_x = 0, pointer_y = 0;
    double scroll_h = 0, scroll_v = 0;
    bool scroll_steps = false;
    uint32_t scroll_time = 0;
    uint32_t layout = UINT32_MAX;

    Gamepads& pads() { return pads_; }

  private:
    struct Job {
        int port;
        int slot;
        android::base::unique_fd fence;
        bool fills;
        uint64_t seq;
    };
    uint64_t seq_ = 0;
    Hotplug hotplug_;
    wl_buffer* black_ = nullptr;
    std::mutex jobs_mu_;
    std::condition_variable jobs_cv_;
    std::vector<Job> jobs_;
    std::mutex control_mu_;
    int control_ = -1;
    int uinput_ = -1;
    Gamepads pads_;
};

}  // namespace favor::hwc
