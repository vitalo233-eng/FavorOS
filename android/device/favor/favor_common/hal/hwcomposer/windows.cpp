#define LOG_TAG "FavorWindows"

#include "windows.h"

#include <linux/capability.h>
#include <sys/sysmacros.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <drm/drm_fourcc.h>
#include <errno.h>
#include <fcntl.h>
#include <android-base/properties.h>
#include <android-base/strings.h>
#include <linux/dma-buf.h>
#include <linux/input-event-codes.h>
#include <dirent.h>
#include <linux/uinput.h>
#include <log/log.h>
#include <math.h>
#include <poll.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/system_properties.h>
#include <unistd.h>

#include <algorithm>
#include <chrono>
#include <fstream>
#include <sstream>

#include "cros_gralloc_handle.h"
#include "cursor-shape-v1-client-protocol.h"
#include "favor-gesture-exclusion-v1-client-protocol.h"
#include "fractional-scale-v1-client-protocol.h"
#include "idle-inhibit-unstable-v1-client-protocol.h"
#include "linux-dmabuf-unstable-v1-client-protocol.h"
#include "pointer-constraints-unstable-v1-client-protocol.h"
#include "relative-pointer-unstable-v1-client-protocol.h"
#include "text-input-unstable-v3-client-protocol.h"
#include "viewporter-client-protocol.h"
#include "xdg-activation-v1-client-protocol.h"
#include "xdg-decoration-unstable-v1-client-protocol.h"
#include "xdg-shell-v6-client-protocol.h"

namespace favor::hwc {

using android::base::unique_fd;
using Lock = std::lock_guard<std::recursive_mutex>;

static constexpr int kMinSize = 160;
static constexpr int kMaxSize = 16384;
// A window that is being resized gets its new Android size once the hand rests this long; until
// then the last picture is stretched.
static constexpr auto kResizeRest = std::chrono::milliseconds(90);
// How long the last picture stays, stretched, while a program draws itself in the new size.
static constexpr auto kDrawnAnew = std::chrono::milliseconds(1000);
static constexpr double kEdge = 14;        // the strip at the sides where a finger starts «back»
static constexpr double kEdgeTravel = 48;  // and how far it has to go

enum Shape { kAny = 0, kWide = 1, kTall = 2 };

// Where in the window Android is, desktop units.
struct Area {
    int x, y, w, h;
    bool holds(double px, double py) const {
        return px >= x && py >= y && px < x + w && py < y + h;
    }
};

// A layer shown by itself: a piece of the window's surface.
struct PlaneSurface {
    int64_t layer = 0;
    wl_surface* surface = nullptr;
    wl_subsurface* sub = nullptr;
    wp_viewport* viewport = nullptr;
    std::map<int, Picture> pictures;
    int slot = -1;  // on the screen; -1: hidden
    bool opaque = false;
    double crop[4] = {};
    int frame[4] = {};
    int still = 0;       // pictures of the window since its own last one
    bool empty = false;  // nothing in it but transparency
};

struct Window {
    Windows* all = nullptr;
    int port = 0;
    int w = 0, h = 0;        // window size, desktop units
    int want_w = 0, want_h = 0;  // size to return to from fullscreen or maximised
    double scale = 1;
    DisplayMode mode;        // what Android was told
    bool configured = false;
    bool connected = false;  // Android knows the display
    bool shown = true;
    bool filled = false;     // maximised or fullscreen
    bool tiled = false;      // or at a side of the screen: the desktop decides about its size
    int shape = kAny;        // what its program can do
    bool resizing = false;
    std::chrono::steady_clock::time_point resized;
    wl_surface* surface = nullptr;
    xdg_surface* xdg = nullptr;
    xdg_toplevel* toplevel = nullptr;
    wp_viewport* viewport = nullptr;
    wp_fractional_scale_v1* fraction = nullptr;
    zxdg_toplevel_decoration_v1* decoration = nullptr;
    std::map<int, Picture> pictures;
    int slot = -1;       // the newest finished picture
    bool dirty = false;  // it is not on the screen yet
    bool drawn = false;  // some picture is
    bool awaiting = false;  // Android knows the new size, the program has not drawn in it yet
    std::chrono::steady_clock::time_point patience;
    int late = -1;  // the newest picture that was held back
    // A program narrower or lower than its window: the picture lies here, over black.
    wl_surface* inner = nullptr;
    wl_subsurface* sub = nullptr;
    wp_viewport* inner_viewport = nullptr;
    bool barred = false;
    // The program's layers themselves, lowest first, over black.
    std::vector<std::unique_ptr<PlaneSurface>> planes;
    bool direct = false;     // they are what is on the screen
    bool no_direct = false;  // the desktop cannot use one of them
    uint64_t seq = 0;        // older finished pictures are not shown any more
    // The copy, when the compositor cannot take Android's memory.
    wl_buffer* copy[2] = {};
    bool copy_busy[2] = {};
    uint8_t* copy_data = nullptr;
    size_t copy_size = 0;
    int copy_w = 0, copy_h = 0;
    // «Back» from the edge.
    int edge_finger = -1;
    double edge_x = 0, edge_y = 0;
    // Where the program needs the edges itself, in pixels of its display.
    struct Part { int x, y, w, h; };
    std::vector<Part> edges;
    // Its layout of keys as fingers.
    std::string program;
    std::unique_ptr<TouchMap> map;
    zwp_locked_pointer_v1* mouse_lock = nullptr;
    zwp_idle_inhibitor_v1* inhibitor = nullptr;  // the screen stays on while it is seen
    std::string hints;
    bool hinted = false;  // the hints of this layout are on the screen
    bool told = false;    // some hints are

    // A wide-only program in a narrow window gets black above and below, not a cut picture.
    Area area() const {
        Area a{0, 0, w, h};
        if (!inner) return a;
        if (shape == kWide && h > w * 3 / 4) a.h = std::max(kMinSize, w * 3 / 4);
        if (shape == kTall && w > h * 3 / 4) a.w = std::max(kMinSize, h * 3 / 4);
        a.x = std::max(0, (w - a.w) / 2);
        a.y = std::max(0, (h - a.h) / 2);
        return a;
    }
    // The program drags something of its own there.
    bool own_edge(double x, double y) const {
        if (edges.empty() || mode.width <= 0 || mode.height <= 0) return false;
        Area a = area();
        double px = (x - a.x) * mode.width / a.w, py = (y - a.y) * mode.height / a.h;
        return std::any_of(edges.begin(), edges.end(), [&](const Part& e) {
            return px >= e.x && px < e.x + e.w && py >= e.y && py < e.y + e.h;
        });
    }
    int32_t pixels(int v) const { return std::clamp<int32_t>(lround(v * scale), kMinSize, kMaxSize); }
};

Windows::Windows() = default;
Windows::~Windows() = default;

static std::string num(double v) {
    char b[32];
    snprintf(b, sizeof(b), "%.2f", v);
    return b;
}

static const cros_gralloc_handle* gralloc(const native_handle_t* h) {
    size_t ints = (sizeof(cros_gralloc_handle) - sizeof(native_handle_t)) / sizeof(int);
    if (!h || static_cast<size_t>(h->numFds + h->numInts) < ints) return nullptr;
    return reinterpret_cast<const cros_gralloc_handle*>(h);
}

// ---- pictures --------------------------------------------------------------------------------

static void plane_released(void* data, wl_buffer* buffer) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    all->busy.erase(buffer);
    all->planes_cv.notify_all();
}
static const wl_buffer_listener kPlane = {.release = plane_released};

struct Import {
    Windows* all;
    int port;
    int64_t layer;  // 0: the picture SurfaceFlinger composed
    int slot;
    std::shared_ptr<native_handle_t> handle;
};

static void import_done(void* data, zwp_linux_buffer_params_v1* params, wl_buffer* buffer) {
    std::unique_ptr<Import> in(static_cast<Import*>(data));
    zwp_linux_buffer_params_v1_destroy(params);
    Lock lock(in->all->mu);
    auto it = in->all->windows.find(in->port);
    Picture* p = nullptr;
    if (it != in->all->windows.end()) {
        auto* pictures = in->layer ? nullptr : &it->second->pictures;
        for (auto& s : it->second->planes) {
            if (in->layer && s->layer == in->layer) pictures = &s->pictures;
        }
        if (pictures) {
            auto pic = pictures->find(in->slot);
            if (pic != pictures->end() && pic->second.handle == in->handle) p = &pic->second;
        }
    }
    if (!p) {
        if (buffer) wl_buffer_destroy(buffer);
        return;
    }
    p->pending = false;
    p->buffer = buffer;
    p->copied = !buffer;
    if (in->layer) {
        if (buffer) wl_buffer_add_listener(buffer, &kPlane, in->all);
        in->all->planes_cv.notify_all();
        return;
    }
    if (!buffer) ALOGW("window %d: the desktop cannot use this memory, copying", in->port);
    if (it->second->slot == in->slot && it->second->dirty) in->all->commit(*it->second);
}
static void import_failed(void* data, zwp_linux_buffer_params_v1* params) {
    import_done(data, params, nullptr);
}
static const zwp_linux_buffer_params_v1_listener kImport = {
    .created = import_done,
    .failed = import_failed,
};

void Windows::import(Window& w, Picture& p, int64_t layer, int slot, bool opaque) {
    const auto* g = gralloc(p.handle.get());
    if (!g || !dmabuf) {
        p.copied = true;
        return;
    }
    uint32_t format = g->format;
    if (opaque && format == DRM_FORMAT_ABGR8888) format = DRM_FORMAT_XBGR8888;
    if (opaque && format == DRM_FORMAT_ARGB8888) format = DRM_FORMAT_XRGB8888;
    auto* params = zwp_linux_dmabuf_v1_create_params(dmabuf);
    uint32_t planes = std::min<uint32_t>(g->num_planes, DRV_MAX_PLANES);
    for (uint32_t i = 0; i < planes; i++) {
        zwp_linux_buffer_params_v1_add(params, g->fds[i], i, g->offsets[i], g->strides[i],
                                       static_cast<uint32_t>(g->format_modifier >> 32),
                                       static_cast<uint32_t>(g->format_modifier & 0xffffffff));
    }
    p.pending = true;
    zwp_linux_buffer_params_v1_add_listener(params, &kImport,
                                            new Import{this, w.port, layer, slot, p.handle});
    zwp_linux_buffer_params_v1_create(params, g->width, g->height, format, 0);
}

static void copy_released(void* data, wl_buffer* buffer) {
    auto* w = static_cast<Window*>(data);
    Lock lock(w->all->mu);
    for (int i = 0; i < 2; i++) {
        if (w->copy[i] == buffer) w->copy_busy[i] = false;
    }
    if (w->dirty) w->all->commit(*w);
}
static const wl_buffer_listener kCopy = {.release = copy_released};

static void drop_copy(Window& w) {
    for (auto*& b : w.copy) {
        if (b) wl_buffer_destroy(b);
        b = nullptr;
    }
    if (w.copy_data) munmap(w.copy_data, w.copy_size);
    w.copy_data = nullptr;
}

bool Windows::copy_picture(Window& w, const Picture& p, wl_surface* to) {
    const auto* g = gralloc(p.handle.get());
    if (!g || !shm) return false;
    if (g->format_modifier != DRM_FORMAT_MOD_LINEAR && g->format_modifier != DRM_FORMAT_MOD_INVALID) {
        ALOGE_IF(w.copy_w != -1, "window %d: tiled memory cannot be copied", w.port);
        w.copy_w = -1;
        return false;
    }
    int width = g->width, height = g->height;
    size_t stride = static_cast<size_t>(width) * 4, one = stride * height;
    if (w.copy_w != width || w.copy_h != height || !w.copy_data) {
        drop_copy(w);
        unique_fd fd(memfd_create("favor-window", MFD_CLOEXEC));
        if (fd < 0 || ftruncate(fd, one * 2) != 0) return false;
        void* m = mmap(nullptr, one * 2, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (m == MAP_FAILED) return false;
        w.copy_data = static_cast<uint8_t*>(m);
        w.copy_size = one * 2;
        w.copy_w = width;
        w.copy_h = height;
        wl_shm_pool* pool = wl_shm_create_pool(shm, fd, one * 2);
        for (int i = 0; i < 2; i++) {
            w.copy[i] = wl_shm_pool_create_buffer(pool, one * i, width, height, stride,
                                                  WL_SHM_FORMAT_XRGB8888);
            wl_buffer_add_listener(w.copy[i], &kCopy, &w);
            w.copy_busy[i] = false;
        }
        wl_shm_pool_destroy(pool);
    }
    int i = !w.copy_busy[0] ? 0 : !w.copy_busy[1] ? 1 : -1;
    if (i < 0) return false;  // copy_released comes back to it
    size_t from_size = g->offsets[0] + static_cast<size_t>(g->strides[0]) * height;
    void* m = mmap(nullptr, from_size, PROT_READ, MAP_SHARED, g->fds[0], 0);
    if (m == MAP_FAILED) return false;
    dma_buf_sync sync{.flags = DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ};
    ioctl(g->fds[0], DMA_BUF_IOCTL_SYNC, &sync);
    bool swap = g->format == DRM_FORMAT_ABGR8888 || g->format == DRM_FORMAT_XBGR8888;
    for (int y = 0; y < height; y++) {
        const auto* s = reinterpret_cast<const uint32_t*>(static_cast<uint8_t*>(m) + g->offsets[0] +
                                                          static_cast<size_t>(g->strides[0]) * y);
        auto* d = reinterpret_cast<uint32_t*>(w.copy_data + one * i + stride * y);
        if (!swap) {
            memcpy(d, s, stride);
            continue;
        }
        for (int x = 0; x < width; x++) {
            uint32_t c = s[x];
            d[x] = (c & 0xff00ff00) | ((c & 0xff) << 16) | ((c >> 16) & 0xff);
        }
    }
    sync.flags = DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ;
    ioctl(g->fds[0], DMA_BUF_IOCTL_SYNC, &sync);
    munmap(m, from_size);
    wl_surface_attach(to, w.copy[i], 0, 0);
    w.copy_busy[i] = true;
    return true;
}

void Windows::drop_pictures(Window& w) {
    for (auto& [slot, p] : w.pictures) {
        if (p.buffer) wl_buffer_destroy(p.buffer);
    }
    w.pictures.clear();
    w.slot = -1;
    drop_copy(w);
}

wl_buffer* Windows::black() {
    if (black_ || !shm) return black_;
    unique_fd fd(memfd_create("favor-black", MFD_CLOEXEC));
    if (fd < 0 || ftruncate(fd, 4) != 0) return nullptr;
    wl_shm_pool* pool = wl_shm_create_pool(shm, fd, 4);
    black_ = wl_shm_pool_create_buffer(pool, 0, 1, 1, 4, WL_SHM_FORMAT_XRGB8888);
    wl_shm_pool_destroy(pool);
    return black_;
}

void Windows::commit(Window& w) {
    if (!w.configured || w.slot < 0) return;
    auto it = w.pictures.find(w.slot);
    if (it == w.pictures.end() || it->second.pending) return;
    Area a = w.area();
    bool bars = a.w != w.w || a.h != w.h;
    wl_surface* to = bars ? w.inner : w.surface;
    if (w.direct) hide_planes(w);
    if (it->second.copied) {
        if (!copy_picture(w, it->second, to)) return;
    } else {
        wl_surface_attach(to, it->second.buffer, 0, 0);
    }
    w.dirty = false;
    w.drawn = true;
    wl_surface_damage_buffer(to, 0, 0, INT32_MAX, INT32_MAX);
    if (bars != w.barred) {
        if (bars) {
            wl_surface_attach(w.surface, black(), 0, 0);
            wl_surface_damage_buffer(w.surface, 0, 0, INT32_MAX, INT32_MAX);
        } else {
            wl_surface_attach(w.inner, nullptr, 0, 0);
        }
        w.barred = bars;
    }
    stretch(w);
}

// Lays out what is on the screen for the size of the window.
void Windows::stretch(Window& w) {
    if (w.direct) lay_planes(w);
    if (w.barred) {
        Area a = w.area();
        wl_subsurface_set_position(w.sub, a.x, a.y);
        wp_viewport_set_destination(w.inner_viewport, a.w, a.h);
    }
    if (w.inner) wl_surface_commit(w.inner);
    if (w.viewport) wp_viewport_set_destination(w.viewport, w.w, w.h);
    wl_surface_commit(w.surface);
    flush();
}

// ---- layers without SurfaceFlinger ------------------------------------------------------------
//
// A game's picture is as large as the screen and new every frame. Composing it costs the video card as
// much as a good part of the game; the desktop composes once more anyway, so it gets the layers.

static constexpr size_t kMaxPlanes = 4;
// A layer over a game is mostly empty: once it rests, it is looked through and left out.
static constexpr int kStill = 20;

static bool whole(double v) { return fabs(v - round(v)) < 0.02; }

bool Windows::can_show(int port, const std::vector<Plane>& planes) {
    Lock lock(mu);
    auto it = windows.find(port);
    if (it == windows.end() || !viewporter || !subcompositor || !dmabuf || !black()) return false;
    const Window& w = *it->second;
    if (w.no_direct || !w.configured || w.awaiting || w.resizing || w.mode.width <= 0 ||
        w.mode.height <= 0 || planes.empty() || planes.size() > kMaxPlanes) {
        return false;
    }
    Area a = w.area();
    double sx = static_cast<double>(a.w) / w.mode.width, sy = static_cast<double>(a.h) / w.mode.height;
    for (const auto& p : planes) {
        const auto* g = gralloc(p.handle.get());
        if (!g) return false;
        switch (g->format) {
            case DRM_FORMAT_ABGR8888:
            case DRM_FORMAT_XBGR8888:
            case DRM_FORMAT_ARGB8888:
            case DRM_FORMAT_XRGB8888:
            case DRM_FORMAT_RGB565: break;
            default: return false;
        }
        if (p.crop[0] < 0 || p.crop[1] < 0 || p.crop[2] - p.crop[0] < 1 ||
            p.crop[3] - p.crop[1] < 1 || p.crop[2] > g->width || p.crop[3] > g->height) {
            return false;
        }
        const int* f = p.frame;
        if (f[0] < 0 || f[1] < 0 || f[2] <= f[0] || f[3] <= f[1] || f[2] > w.mode.width ||
            f[3] > w.mode.height) {
            return false;
        }
        // The desktop places in its own units: what falls between them would be blurred.
        if (!whole(f[0] * sx) || !whole(f[2] * sx) || !whole(f[1] * sy) || !whole(f[3] * sy)) {
            return false;
        }
    }
    return true;
}

void Windows::drop_plane(PlaneSurface& s) {
    for (auto& [slot, p] : s.pictures) {
        if (!p.buffer) continue;
        busy.erase(p.buffer);
        wl_buffer_destroy(p.buffer);
    }
    s.pictures.clear();
    wp_viewport_destroy(s.viewport);
    wl_subsurface_destroy(s.sub);
    wl_surface_destroy(s.surface);
    planes_cv.notify_all();
}

void Windows::forget_layer(int port, int64_t layer) {
    Lock lock(mu);
    auto it = windows.find(port);
    if (it == windows.end()) return;
    auto& planes = it->second->planes;
    for (auto s = planes.begin(); s != planes.end(); ++s) {
        // One that is on the screen goes with the next picture.
        if ((*s)->layer != layer || (*s)->slot >= 0) continue;
        drop_plane(**s);
        planes.erase(s);
        break;
    }
}

void Windows::hide_planes(Window& w) {
    for (auto& s : w.planes) {
        s->slot = -1;
        wl_surface_attach(s->surface, nullptr, 0, 0);
        wl_surface_commit(s->surface);
    }
    w.direct = false;
    planes_cv.notify_all();
}

void Windows::lay_planes(Window& w) {
    Area a = w.area();
    double sx = static_cast<double>(a.w) / w.mode.width, sy = static_cast<double>(a.h) / w.mode.height;
    for (auto& s : w.planes) {
        if (s->slot < 0) continue;
        int x = a.x + lround(s->frame[0] * sx), y = a.y + lround(s->frame[1] * sy);
        int width = std::max<int>(1, a.x + lround(s->frame[2] * sx) - x);
        int height = std::max<int>(1, a.y + lround(s->frame[3] * sy) - y);
        wl_subsurface_set_position(s->sub, x, y);
        wp_viewport_set_source(s->viewport, wl_fixed_from_double(s->crop[0]),
                               wl_fixed_from_double(s->crop[1]),
                               wl_fixed_from_double(s->crop[2] - s->crop[0]),
                               wl_fixed_from_double(s->crop[3] - s->crop[1]));
        wp_viewport_set_destination(s->viewport, width, height);
        if (s->opaque) {
            wl_region* all = wl_compositor_create_region(compositor);
            wl_region_add(all, 0, 0, width, height);
            wl_surface_set_opaque_region(s->surface, all);
            wl_region_destroy(all);
        } else {
            wl_surface_set_opaque_region(s->surface, nullptr);
        }
        wl_surface_commit(s->surface);
    }
}

// Every pixel of it is transparent black.
static bool nothing_in(const Picture& p) {
    const auto* g = gralloc(p.handle.get());
    if (!g || g->format_modifier != DRM_FORMAT_MOD_LINEAR || g->format == DRM_FORMAT_RGB565) return false;
    size_t size = g->offsets[0] + static_cast<size_t>(g->strides[0]) * g->height;
    void* m = mmap(nullptr, size, PROT_READ, MAP_SHARED, g->fds[0], 0);
    if (m == MAP_FAILED) return false;
    dma_buf_sync sync{.flags = DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ};
    ioctl(g->fds[0], DMA_BUF_IOCTL_SYNC, &sync);
    bool empty = true;
    for (uint32_t y = 0; empty && y < g->height; y++) {
        const auto* line = reinterpret_cast<const uint32_t*>(
            static_cast<uint8_t*>(m) + g->offsets[0] + static_cast<size_t>(g->strides[0]) * y);
        uint32_t any = 0;
        for (uint32_t x = 0; x < g->width; x++) any |= line[x];
        empty = any == 0;
    }
    sync.flags = DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ;
    ioctl(g->fds[0], DMA_BUF_IOCTL_SYNC, &sync);
    munmap(m, size);
    return empty;
}

// The desktop lets a picture go once it has the next one; two beats are more than it ever needs.
void Windows::release_wait(std::unique_lock<std::recursive_mutex>& lock, wl_buffer* buffer) {
    auto patience = std::chrono::nanoseconds(2LL * period_ns) + std::chrono::milliseconds(10);
    planes_cv.wait_for(lock, patience, [&] { return !busy.count(buffer); });
}

// The desktop's video card may still read what the desktop has let go: that is in the memory's fences.
static unique_fd free_again(const std::shared_ptr<native_handle_t>& handle) {
    const auto* g = gralloc(handle.get());
    dma_buf_export_sync_file out{.flags = DMA_BUF_SYNC_WRITE, .fd = -1};
    if (!g || ioctl(g->fds[0], DMA_BUF_IOCTL_EXPORT_SYNC_FILE, &out) != 0) return unique_fd();
    return unique_fd(out.fd);
}

bool Windows::show(int port, std::vector<Plane> planes, Released* released) {
    for (auto& p : planes) {
        if (p.fence < 0) continue;
        pollfd f{.fd = p.fence, .events = POLLIN};
        while (poll(&f, 1, 1000) < 0 && errno == EINTR) {
        }
    }
    std::unique_lock<std::recursive_mutex> lock(mu);
    auto it = windows.find(port);
    if (it == windows.end()) return true;
    Window& w = *it->second;

    // The surfaces of these layers, in their order; those of others go.
    std::vector<std::unique_ptr<PlaneSurface>> now;
    bool changed = !w.direct || planes.size() != w.planes.size();
    for (size_t i = 0; i < planes.size(); i++) {
        auto s = std::find_if(w.planes.begin(), w.planes.end(),
                              [&](const auto& o) { return o && o->layer == planes[i].layer; });
        if (s != w.planes.end()) {
            changed |= static_cast<size_t>(s - w.planes.begin()) != i;
            now.push_back(std::move(*s));
            continue;
        }
        changed = true;
        auto n = std::make_unique<PlaneSurface>();
        n->layer = planes[i].layer;
        n->surface = wl_compositor_create_surface(compositor);
        n->sub = wl_subcompositor_get_subsurface(subcompositor, n->surface, w.surface);
        n->viewport = wp_viewporter_get_viewport(viewporter, n->surface);
        // The mouse and fingers stay with the window.
        wl_region* none = wl_compositor_create_region(compositor);
        wl_surface_set_input_region(n->surface, none);
        wl_region_destroy(none);
        now.push_back(std::move(n));
    }
    for (auto& s : w.planes) {
        if (s) drop_plane(*s);
    }
    w.planes = std::move(now);

    for (size_t i = 0; i < planes.size(); i++) {
        PlaneSurface& s = *w.planes[i];
        if (s.opaque != planes[i].opaque) {
            // Imported with or without its transparency: anew.
            for (auto& [slot, p] : s.pictures) {
                if (p.buffer) {
                    busy.erase(p.buffer);
                    wl_buffer_destroy(p.buffer);
                }
            }
            s.pictures.clear();
            s.opaque = planes[i].opaque;
            if (s.slot >= 0) s.slot = -1;
        }
        Picture& p = s.pictures[planes[i].slot];
        if (p.handle == planes[i].handle) continue;
        if (p.buffer) {
            busy.erase(p.buffer);
            wl_buffer_destroy(p.buffer);
        }
        p = Picture{.handle = planes[i].handle};
        if (s.slot == planes[i].slot) s.slot = -1;
        import(w, p, s.layer, planes[i].slot, s.opaque);
    }
    flush();
    auto ready = [&] {
        for (size_t i = 0; i < planes.size() && i < w.planes.size(); i++) {
            if (w.planes[i]->pictures[planes[i].slot].pending) return false;
        }
        return true;
    };
    bool in_time = planes_cv.wait_for(lock, std::chrono::milliseconds(200), [&] {
        return !windows.count(port) || ready();
    });
    // The window may have been closed meanwhile.
    it = windows.find(port);
    if (it == windows.end() || it->second.get() != &w) return true;
    for (size_t i = 0; i < planes.size(); i++) {
        if (!in_time || w.planes[i]->pictures[planes[i].slot].copied) {
            ALOGW("window %d: the desktop does not take a layer, composing", port);
            w.no_direct = true;
            return false;
        }
    }

    struct Old {
        int64_t layer;
        wl_buffer* buffer;
        std::shared_ptr<native_handle_t> handle;
    };
    std::vector<Old> old;
    for (size_t i = 0; i < planes.size(); i++) {
        const Plane& n = planes[i];
        PlaneSurface& s = *w.planes[i];
        std::copy(std::begin(n.crop), std::end(n.crop), s.crop);
        std::copy(std::begin(n.frame), std::end(n.frame), s.frame);
        if (n.fresh) {
            s.still = 0;
            s.empty = false;
        } else if (!s.opaque && !s.empty && ++s.still == kStill) {
            s.empty = nothing_in(s.pictures[n.slot]);
        }
        int want = s.empty ? -1 : n.slot;
        if (want == s.slot && !n.fresh) continue;
        if (s.slot >= 0 && s.slot != want) {
            Picture& was = s.pictures[s.slot];
            old.push_back({s.layer, was.buffer, was.handle});
        }
        s.slot = want;
        if (want < 0) {
            wl_surface_attach(s.surface, nullptr, 0, 0);
            wl_surface_commit(s.surface);
            continue;
        }
        wl_buffer* b = s.pictures[want].buffer;
        busy.insert(b);
        wl_surface_attach(s.surface, b, 0, 0);
        wl_surface_damage_buffer(s.surface, 0, 0, INT32_MAX, INT32_MAX);
    }
    if (changed) {
        wl_surface* below = w.inner ? w.inner : w.surface;
        for (auto& s : w.planes) {
            wl_subsurface_place_above(s->sub, below);
            below = s->surface;
        }
    }
    if (!w.direct) {
        wl_surface_attach(w.surface, black(), 0, 0);
        wl_surface_damage_buffer(w.surface, 0, 0, INT32_MAX, INT32_MAX);
        if (w.barred) wl_surface_attach(w.inner, nullptr, 0, 0);
        w.barred = false;
        w.direct = true;
        w.slot = -1;
        w.dirty = false;
    }
    w.drawn = true;
    w.seq = ++seq_;
    stretch(w);
    for (auto& o : old) {
        release_wait(lock, o.buffer);
        released->emplace_back(o.layer, free_again(o.handle));
    }
    return true;
}

void Windows::leave_planes(int port, Released* released) {
    std::unique_lock<std::recursive_mutex> lock(mu);
    auto it = windows.find(port);
    if (it == windows.end() || !it->second->direct) return;
    struct Old {
        int64_t layer;
        wl_buffer* buffer;
        std::shared_ptr<native_handle_t> handle;
    };
    std::vector<Old> old;
    for (auto& s : it->second->planes) {
        if (s->slot >= 0) old.push_back({s->layer, s->pictures[s->slot].buffer, s->pictures[s->slot].handle});
    }
    planes_cv.wait_for(lock, std::chrono::milliseconds(60), [&] {
        auto w = windows.find(port);
        return w == windows.end() || !w->second->direct;
    });
    for (auto& o : old) {
        release_wait(lock, o.buffer);
        released->emplace_back(o.layer, free_again(o.handle));
    }
}

// ---- pictures composed by SurfaceFlinger ------------------------------------------------------

void Windows::present(int port, int slot, std::shared_ptr<native_handle_t> handle, unique_fd fence,
                      bool fills) {
    uint64_t seq;
    {
        Lock lock(mu);
        auto it = windows.find(port);
        if (it == windows.end()) return;
        if (handle) {
            Window& w = *it->second;
            Picture& p = w.pictures[slot];
            if (p.buffer) wl_buffer_destroy(p.buffer);
            p = Picture{.handle = std::move(handle)};
            // What is on the screen stays there; this slot is another picture now.
            if (w.slot == slot && w.awaiting) w.slot = -1;
            // Android composes over black: the window has nothing to show through.
            import(w, p, 0, slot, true);
            flush();
        }
        seq = ++seq_;
    }
    std::lock_guard<std::mutex> lock(jobs_mu_);
    jobs_.push_back({port, slot, std::move(fence), fills, seq});
    jobs_cv_.notify_one();
}

// The video card may still be drawing: waiting here keeps SurfaceFlinger free.
void Windows::present_loop() {
    for (;;) {
        std::vector<Job> jobs;
        {
            std::unique_lock<std::mutex> lock(jobs_mu_);
            jobs_cv_.wait(lock, [this] { return !jobs_.empty(); });
            jobs.swap(jobs_);
        }
        for (auto& job : jobs) {
            if (job.fence >= 0) {
                pollfd p{.fd = job.fence, .events = POLLIN};
                while (poll(&p, 1, 1000) < 0 && errno == EINTR) {
                }
            }
            Lock lock(mu);
            auto it = windows.find(job.port);
            if (it == windows.end() || !it->second->pictures.count(job.slot)) continue;
            Window& w = *it->second;
            if (job.seq < w.seq) continue;
            if (w.awaiting) {
                // First come the old picture squeezed into the new display, then the program in its
                // old size: neither is shown.
                const auto* g = gralloc(w.pictures[job.slot].handle.get());
                bool sized = g && static_cast<int>(g->width) == w.mode.width &&
                             static_cast<int>(g->height) == w.mode.height;
                if (!(sized && job.fills) && std::chrono::steady_clock::now() < w.patience) {
                    if (sized) w.late = job.slot;
                    continue;
                }
                w.awaiting = false;
                w.late = -1;
            }
            w.slot = job.slot;
            w.dirty = true;
            commit(w);
        }
    }
}

// ---- windows ---------------------------------------------------------------------------------

void Windows::flush() {
    if (display) wl_display_flush(display);
}

Window* Windows::by_surface(wl_surface* s) {
    for (auto& [port, w] : windows) {
        if (w->surface == s) return w.get();
    }
    return nullptr;
}

void Windows::set_hotplug(Hotplug cb) {
    Lock lock(mu);
    hotplug_ = std::move(cb);
    if (!hotplug_) return;
    for (auto& [port, w] : windows) {
        if (w->connected) hotplug_(port, true);
    }
}

std::vector<int> Windows::ports() {
    Lock lock(mu);
    std::vector<int> v;
    for (auto& [port, w] : windows) v.push_back(port);
    return v;
}

DisplayMode Windows::mode(int port) {
    Lock lock(mu);
    auto it = windows.find(port);
    DisplayMode m;
    if (it != windows.end()) m = it->second->mode;
    m.period_ns = period_ns;
    return m;
}

void Windows::apply_size(Window& w) {
    Area a = w.area();
    int32_t pw = w.pixels(a.w), ph = w.pixels(a.h);
    w.resizing = false;
    if (w.connected && pw == w.mode.width && ph == w.mode.height) return;
    w.mode.width = pw;
    w.mode.height = ph;
    w.mode.id++;
    w.connected = true;
    if (!w.edges.empty()) tell_edges(w);
    if (w.drawn) {
        w.awaiting = true;
        w.late = -1;
        w.patience = std::chrono::steady_clock::now() + kDrawnAnew;
        resize_cv.notify_all();
    }
    send("scale\t" + std::to_string(w.port) + "\t" + std::to_string(lround(160 * w.scale)) +
         "\t" + std::to_string(w.want_w) + "\t" + std::to_string(w.want_h));
    if (hotplug_) hotplug_(w.port, true);
}

void Windows::resize_loop() {
    std::unique_lock<std::recursive_mutex> lock(mu);
    for (;;) {
        auto now = std::chrono::steady_clock::now();
        bool more = false;
        for (auto& [port, w] : windows) {
            if (w->awaiting) {
                if (now < w->patience) {
                    more = true;
                } else {
                    // It never filled the display: as it is, then.
                    w->awaiting = false;
                    if (w->late >= 0) {
                        w->slot = w->late;
                        w->dirty = true;
                        commit(*w);
                    }
                }
            }
            if (!w->resizing) continue;
            if (now - w->resized >= kResizeRest) {
                apply_size(*w);
            } else {
                more = true;
            }
        }
        if (more) {
            resize_cv.wait_for(lock, std::chrono::milliseconds(15));
        } else {
            resize_cv.wait(lock);
        }
    }
}

static void surface_configure(void* data, xdg_surface* s, uint32_t serial) {
    auto* w = static_cast<Window*>(data);
    Lock lock(w->all->mu);
    xdg_surface_ack_configure(s, serial);
    bool first = !w->configured;
    w->configured = true;
    if (first) {
        w->all->apply_size(*w);
    } else {
        w->resizing = true;
        w->resized = std::chrono::steady_clock::now();
        w->all->resize_cv.notify_all();
    }
    // The old picture, stretched, until Android has drawn the new size.
    if (w->dirty) w->all->commit(*w);
    if (w->drawn) w->all->stretch(*w);
    w->all->flush();
}
static const xdg_surface_listener kSurface = {.configure = surface_configure};

static void toplevel_configure(void* data, xdg_toplevel*, int32_t width, int32_t height,
                               wl_array* states) {
    auto* w = static_cast<Window*>(data);
    Lock lock(w->all->mu);
    bool filled = false, tiled = false, shown = true;
    const auto* s = static_cast<const uint32_t*>(states->data);
    for (size_t i = 0; i < states->size / sizeof(uint32_t); i++) {
        if (s[i] == XDG_TOPLEVEL_STATE_MAXIMIZED || s[i] == XDG_TOPLEVEL_STATE_FULLSCREEN) filled = true;
        if (s[i] >= XDG_TOPLEVEL_STATE_TILED_LEFT && s[i] <= XDG_TOPLEVEL_STATE_TILED_BOTTOM) tiled = true;
        if (s[i] == XDG_TOPLEVEL_STATE_SUSPENDED) shown = false;
    }
    if (width > 0 && height > 0) {
        w->w = width;
        w->h = height;
        if (!filled) {
            w->want_w = width;
            w->want_h = height;
        }
    } else {
        w->w = w->want_w;
        w->h = w->want_h;
    }
    w->filled = filled;
    w->tiled = tiled;
    if (shown != w->shown) {
        w->shown = shown;
        w->all->send("shown\t" + std::to_string(w->port) + (shown ? "\t1" : "\t0"));
    }
}
static void toplevel_close(void* data, xdg_toplevel*) {
    auto* w = static_cast<Window*>(data);
    w->all->send("closed\t" + std::to_string(w->port));
}
static void toplevel_bounds(void*, xdg_toplevel*, int32_t, int32_t) {}
static void toplevel_capabilities(void*, xdg_toplevel*, wl_array*) {}
static const xdg_toplevel_listener kToplevel = {
    .configure = toplevel_configure,
    .close = toplevel_close,
    .configure_bounds = toplevel_bounds,
    .wm_capabilities = toplevel_capabilities,
};

static void preferred_scale(void* data, wp_fractional_scale_v1*, uint32_t scale) {
    auto* w = static_cast<Window*>(data);
    Lock lock(w->all->mu);
    w->scale = std::clamp(scale / 120.0, 0.5, 8.0);
    if (!w->configured) return;
    w->resizing = true;
    w->resized = std::chrono::steady_clock::now();
    w->all->resize_cv.notify_all();
}
static const wp_fractional_scale_v1_listener kScale = {.preferred_scale = preferred_scale};

static void decoration_configure(void*, zxdg_toplevel_decoration_v1*, uint32_t) {}
static const zxdg_toplevel_decoration_v1_listener kDecoration = {.configure = decoration_configure};

static void send_touch(Windows* all, Window& w, int action, int32_t id, double x, double y,
                       uint32_t ms);

void Windows::open_window(int port, int w, int h, const std::string& app_id,
                          const std::string& title) {
    if (!compositor || !wm_base || port < 1 || port > 250 || windows.count(port)) {
        send("closed\t" + std::to_string(port));
        return;
    }
    auto win = std::make_unique<Window>();
    Window* p = win.get();
    p->all = this;
    p->port = port;
    p->w = p->want_w = std::clamp(w, kMinSize, kMaxSize);
    p->h = p->want_h = std::clamp(h, kMinSize, kMaxSize);
    p->surface = wl_compositor_create_surface(compositor);
    if (viewporter) p->viewport = wp_viewporter_get_viewport(viewporter, p->surface);
    if (subcompositor && viewporter && black()) {
        p->inner = wl_compositor_create_surface(compositor);
        p->sub = wl_subcompositor_get_subsurface(subcompositor, p->inner, p->surface);
        p->inner_viewport = wp_viewporter_get_viewport(viewporter, p->inner);
        // The mouse and fingers stay with the window.
        wl_region* none = wl_compositor_create_region(compositor);
        wl_surface_set_input_region(p->inner, none);
        wl_region_destroy(none);
    }
    if (scales && p->viewport) {
        p->fraction = wp_fractional_scale_manager_v1_get_fractional_scale(scales, p->surface);
        wp_fractional_scale_v1_add_listener(p->fraction, &kScale, p);
    }
    p->xdg = xdg_wm_base_get_xdg_surface(wm_base, p->surface);
    xdg_surface_add_listener(p->xdg, &kSurface, p);
    p->toplevel = xdg_surface_get_toplevel(p->xdg);
    xdg_toplevel_add_listener(p->toplevel, &kToplevel, p);
    // The name of its menu entry (`favor-droid`, apk.rs): the PC may have a program of the same name.
    xdg_toplevel_set_app_id(p->toplevel, ("favordroid-" + app_id).c_str());
    xdg_toplevel_set_title(p->toplevel, title.c_str());
    xdg_toplevel_set_min_size(p->toplevel, kMinSize, kMinSize);
    if (decorations) {
        p->decoration = zxdg_decoration_manager_v1_get_toplevel_decoration(decorations, p->toplevel);
        zxdg_toplevel_decoration_v1_add_listener(p->decoration, &kDecoration, p);
        zxdg_toplevel_decoration_v1_set_mode(p->decoration,
                                             ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE);
    }
    p->program = app_id;
    p->map = std::make_unique<TouchMap>([this, p](int action, int finger, double x, double y) {
        Area a = p->area();
        send_touch(this, *p, action, finger, a.x + x * a.w, a.y + y * a.h, 0);
    });
    load_layout(*p);
    keep_awake(*p);
    windows[port] = std::move(win);
    wl_surface_commit(p->surface);
    flush();
}

void Windows::close_window(int port, bool tell) {
    auto it = windows.find(port);
    if (it == windows.end()) return;
    Window& w = *it->second;
    if (tell && w.connected && hotplug_) hotplug_(port, false);
    if (w.mouse_lock) zwp_locked_pointer_v1_destroy(w.mouse_lock);
    if (w.inhibitor) zwp_idle_inhibitor_v1_destroy(w.inhibitor);
    if (pointer_port == port) pointer_port = 0;
    if (keyboard_port == port) keyboard_port = 0;
    for (auto t = touches.begin(); t != touches.end();) t = t->second == port ? touches.erase(t) : ++t;
    drop_pictures(w);
    for (auto& s : w.planes) drop_plane(*s);
    w.planes.clear();
    if (w.decoration) zxdg_toplevel_decoration_v1_destroy(w.decoration);
    if (w.fraction) wp_fractional_scale_v1_destroy(w.fraction);
    if (w.viewport) wp_viewport_destroy(w.viewport);
    if (w.inner) {
        wp_viewport_destroy(w.inner_viewport);
        wl_subsurface_destroy(w.sub);
        wl_surface_destroy(w.inner);
    }
    xdg_toplevel_destroy(w.toplevel);
    xdg_surface_destroy(w.xdg);
    wl_surface_destroy(w.surface);
    windows.erase(it);
    flush();
}

// ---- the screen stays on ---------------------------------------------------------------------

void Windows::keep_awake(Window& w) {
    bool on = idle && (awake_all || awake.count(w.port));
    if (on == (w.inhibitor != nullptr)) return;
    if (on) {
        w.inhibitor = zwp_idle_inhibit_manager_v1_create_inhibitor(idle, w.surface);
    } else {
        zwp_idle_inhibitor_v1_destroy(w.inhibitor);
        w.inhibitor = nullptr;
    }
}

// `favor.awake`: the displays whose programs hold the screen, "3,5", or "all" for a program that
// did not say where.
void Windows::awake_loop() {
    std::string last;
    uint32_t serial = 0;
    for (;;) {
        std::string now = android::base::GetProperty("favor.awake", "");
        if (now != last) {
            last = now;
            Lock lock(mu);
            awake.clear();
            awake_all = now == "all";
            if (!awake_all) {
                for (const auto& p : android::base::Split(now, ",")) {
                    if (int port = atoi(p.c_str())) awake.insert(port);
                }
            }
            for (auto& [port, w] : windows) keep_awake(*w);
            flush();
        }
        const prop_info* info = __system_property_find("favor.awake");
        // Until somebody sets it for the first time, any property wakes this up.
        __system_property_wait(info, serial, &serial, nullptr);
    }
}

// ---- keys, the mouse and gamepads as fingers -------------------------------------------------

static constexpr char kLayouts[] = "/run/favor-host/touch";
static constexpr auto kTouchStep = std::chrono::milliseconds(8);

// The window that has the keyboard.
Window* Windows::in_front() {
    auto it = windows.find(keyboard_port);
    return it == windows.end() ? nullptr : it->second.get();
}

static bool touch_button(Windows* all, Window* w, int code, bool down) {
    if (!w || !w->map->button(code, down, TouchMap::Clock::now())) return false;
    all->show_hints(*w);
    all->hold_mouse(*w);
    all->touch_cv.notify_all();
    return true;
}

// While the mouse turns the view it stays where it is, unseen.
void Windows::hold_mouse(Window& w) {
    bool want = w.port == keyboard_port && w.map->looking() && constraints && relative && pointer;
    if (want == (w.mouse_lock != nullptr)) return;
    if (want) {
        w.mouse_lock = zwp_pointer_constraints_v1_lock_pointer(
                constraints, w.surface, pointer, nullptr,
                ZWP_POINTER_CONSTRAINTS_V1_LIFETIME_PERSISTENT);
        wl_pointer_set_cursor(pointer, enter_serial, nullptr, 0, 0);
    } else {
        zwp_locked_pointer_v1_destroy(w.mouse_lock);
        w.mouse_lock = nullptr;
        if (cursor) {
            wp_cursor_shape_device_v1_set_shape(cursor, enter_serial,
                                                WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_DEFAULT);
        }
    }
    flush();
}

static void mouse_moved(void* data, zwp_relative_pointer_v1*, uint32_t, uint32_t, wl_fixed_t,
                        wl_fixed_t, wl_fixed_t dx, wl_fixed_t dy) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    Window* w = all->in_front();
    if (!w || !w->mouse_lock) return;
    Area a = w->area();
    w->map->motion(wl_fixed_to_double(dx), wl_fixed_to_double(dy), a.w, a.h,
                   TouchMap::Clock::now());
    all->touch_cv.notify_all();
}
static const zwp_relative_pointer_v1_listener kRelative = {.relative_motion = mouse_moved};

void Windows::load_layout(Window& w) {
    std::ifstream in(std::string(kLayouts) + "/" + w.program);
    std::stringstream text;
    if (in) text << in.rdbuf();
    w.map->load(text.str());
    w.hints.clear();
    for (std::string line; std::getline(text, line);) {
        // Fields of one hint are parted by |, which comes last and only in the name of a key.
        if (line.rfind("hint\t", 0) != 0) continue;
        std::replace(line.begin(), line.end(), '\t', '|');
        w.hints += "\t" + line.substr(5);
    }
    w.hinted = false;
    show_hints(w);
    hold_mouse(w);
}

// The names of the keys over the game; not while the controls are off.
void Windows::show_hints(Window& w) {
    bool want = w.map->active() && !w.hints.empty();
    if (want == w.hinted && !want) {
        if (!w.told) return;
    } else if (want == w.hinted) {
        return;
    }
    w.hinted = w.told = want;
    send("hints\t" + std::to_string(w.port) + (want ? w.hints : ""));
}

// The user changes a layout while the game is open.
void Windows::layouts_loop() {
    unique_fd watch(inotify_init1(IN_CLOEXEC));
    if (watch < 0 ||
        inotify_add_watch(watch, kLayouts, IN_CLOSE_WRITE | IN_MOVED_TO | IN_DELETE) < 0) {
        ALOGI("%s: %s", kLayouts, strerror(errno));
        return;
    }
    alignas(inotify_event) char buf[4096];
    for (ssize_t n; (n = read(watch, buf, sizeof(buf))) > 0;) {
        for (char* at = buf; at < buf + n;) {
            auto* e = reinterpret_cast<inotify_event*>(at);
            at += sizeof(*e) + e->len;
            if (!e->len) continue;
            Lock lock(mu);
            for (auto& [port, w] : windows) {
                if (w->program == e->name) load_layout(*w);
            }
        }
    }
}

// Strokes, repeated touches and sticks go on by themselves.
void Windows::touch_loop() {
    std::unique_lock lock(mu);
    while (true) {
        Window* w = in_front();
        Area a = w ? w->area() : Area{};
        if (w && w->map->tick(a.w, a.h, TouchMap::Clock::now())) {
            touch_cv.wait_for(lock, kTouchStep, [] { return false; });
        } else {
            touch_cv.wait(lock);
        }
    }
}

// ---- keyboard --------------------------------------------------------------------------------

// The one input device Android may open: nobody else makes nodes here, so the PC's own keyboards
// and mice stay out of its reach.
static void publish_keyboard(int uinput) {
    if (DIR* old = opendir("/dev/input")) {
        while (dirent* e = readdir(old)) {
            if (!strncmp(e->d_name, "event", 5)) unlinkat(dirfd(old), e->d_name, 0);
        }
        closedir(old);
    }
    char name[64] = {};
    if (ioctl(uinput, UI_GET_SYSNAME(sizeof(name)), name) < 0) {
        ALOGE("keyboard name: %s", strerror(errno));
        return;
    }
    std::string base = std::string("/sys/devices/virtual/input/") + name;
    DIR* dir = opendir(base.c_str());
    if (!dir) {
        ALOGE("%s: %s", base.c_str(), strerror(errno));
        return;
    }
    while (dirent* e = readdir(dir)) {
        if (strncmp(e->d_name, "event", 5)) continue;
        unsigned major = 0, minor = 0;
        FILE* f = fopen((base + "/" + e->d_name + "/dev").c_str(), "re");
        bool known = f && fscanf(f, "%u:%u", &major, &minor) == 2;
        if (f) fclose(f);
        if (!known) continue;
        std::string node = std::string("/dev/input/") + e->d_name;
        mode_t mask = umask(0);
        if (mknod(node.c_str(), S_IFCHR | 0660, makedev(major, minor))) {
            ALOGE("%s: %s", node.c_str(), strerror(errno));
        }
        umask(mask);
    }
    closedir(dir);
}

void Windows::init_keyboard() {
    uinput_ = open("/dev/uinput", O_WRONLY | O_NONBLOCK | O_CLOEXEC);
    if (uinput_ < 0) {
        ALOGE("/dev/uinput: %s", strerror(errno));
        return;
    }
    ioctl(uinput_, UI_SET_EVBIT, EV_KEY);
    ioctl(uinput_, UI_SET_EVBIT, EV_SYN);
    for (int k = 1; k < 248; ++k) ioctl(uinput_, UI_SET_KEYBIT, k);
    uinput_setup setup{};
    strlcpy(setup.name, "FavorOS Keyboard", sizeof(setup.name));
    setup.id = {.bustype = BUS_VIRTUAL, .vendor = 0x18d1, .product = 0xf001, .version = 1};
    if (ioctl(uinput_, UI_DEV_SETUP, &setup) < 0 || ioctl(uinput_, UI_DEV_CREATE) < 0) {
        ALOGE("keyboard: %s", strerror(errno));
        close(uinput_);
        uinput_ = -1;
        return;
    }
    publish_keyboard(uinput_);
}

void Windows::key(uint32_t code, bool down) {
    // Escape is Android's «back».
    if (code == KEY_ESC) code = KEY_BACK;
    if (uinput_ < 0 || code >= 248) return;
    if (down) {
        keys_down.insert(code);
    } else if (!keys_down.erase(code)) {
        return;
    }
    input_event ev[2]{};
    ev[0].type = EV_KEY;
    ev[0].code = static_cast<uint16_t>(code);
    ev[0].value = down;
    ev[1].type = EV_SYN;
    if (write(uinput_, ev, sizeof(ev)) < 0) ALOGW("key: %s", strerror(errno));
}

void Windows::release_keys() {
    auto keys = keys_down;
    for (uint32_t k : keys) key(k, false);
}

static void kb_keymap(void*, wl_keyboard*, uint32_t, int32_t fd, uint32_t) { close(fd); }
static void kb_enter(void* data, wl_keyboard*, uint32_t, wl_surface* s, wl_array*) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    // The modifiers come next: Android is told the layout again, it may have picked its own.
    all->layout = UINT32_MAX;
    if (Window* w = all->by_surface(s)) {
        all->keyboard_port = w->port;
        all->hold_mouse(*w);
        all->send("focus\t" + std::to_string(w->port) + "\t1");
    }
}
static void kb_leave(void* data, wl_keyboard*, uint32_t, wl_surface* s) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    all->release_keys();
    all->pads().release();
    Window* front = all->in_front();
    all->keyboard_port = 0;
    if (front) {
        front->map->release();
        all->hold_mouse(*front);
    }
    if (Window* w = s ? all->by_surface(s) : nullptr) {
        all->send("focus\t" + std::to_string(w->port) + "\t0");
    }
}
static void kb_key(void* data, wl_keyboard*, uint32_t, uint32_t, uint32_t key, uint32_t state) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    bool down = state == WL_KEYBOARD_KEY_STATE_PRESSED;
    if (touch_button(all, all->in_front(), static_cast<int>(key), down)) return;
    all->key(key, down);
}
static void kb_modifiers(void* data, wl_keyboard*, uint32_t, uint32_t, uint32_t, uint32_t,
                         uint32_t group) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    if (group == all->layout) return;
    all->layout = group;
    all->send("layout\t" + std::to_string(group));
}
static void kb_repeat(void*, wl_keyboard*, int32_t, int32_t) {}
static const wl_keyboard_listener kKeyboard = {
    .keymap = kb_keymap,
    .enter = kb_enter,
    .leave = kb_leave,
    .key = kb_key,
    .modifiers = kb_modifiers,
    .repeat_info = kb_repeat,
};

// ---- mouse -----------------------------------------------------------------------------------

// The mouse in Android's pixels; over the black beside it, the nearest of them.
static std::pair<double, double> pointer_at(Windows* all, const Window& w) {
    Area a = w.area();
    return {std::clamp(all->pointer_x - a.x, 0.0, a.w - 1.0) * w.scale,
            std::clamp(all->pointer_y - a.y, 0.0, a.h - 1.0) * w.scale};
}
static void send_pointer(Windows* all, int action, uint32_t button, uint32_t ms) {
    auto it = all->windows.find(all->pointer_port);
    if (it == all->windows.end()) return;
    auto [x, y] = pointer_at(all, *it->second);
    all->send("p\t" + std::to_string(all->pointer_port) + "\t" + std::to_string(action) + "\t" +
              num(x) + "\t" + num(y) + "\t" +
              std::to_string(button) + "\t" + std::to_string(ms));
}
static void ptr_enter(void* data, wl_pointer*, uint32_t serial, wl_surface* s, wl_fixed_t x,
                      wl_fixed_t y) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    all->enter_serial = serial;
    if (all->cursor) {
        wp_cursor_shape_device_v1_set_shape(all->cursor, serial,
                                            WP_CURSOR_SHAPE_DEVICE_V1_SHAPE_DEFAULT);
    }
    Window* w = all->by_surface(s);
    all->pointer_port = w ? w->port : 0;
    all->pointer_x = wl_fixed_to_double(x);
    all->pointer_y = wl_fixed_to_double(y);
    send_pointer(all, 0, 0, 0);
}
static void ptr_leave(void* data, wl_pointer*, uint32_t, wl_surface*) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    send_pointer(all, 3, 0, 0);
    all->pointer_port = 0;
}
static void ptr_motion(void* data, wl_pointer*, uint32_t ms, wl_fixed_t x, wl_fixed_t y) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    all->pointer_x = wl_fixed_to_double(x);
    all->pointer_y = wl_fixed_to_double(y);
    send_pointer(all, 0, 0, ms);
}
static void ptr_button(void* data, wl_pointer*, uint32_t, uint32_t ms, uint32_t button,
                       uint32_t state) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    bool down = state == WL_POINTER_BUTTON_STATE_PRESSED;
    auto it = all->windows.find(all->pointer_port);
    if (it != all->windows.end() &&
        touch_button(all, it->second.get(), static_cast<int>(button), down)) {
        return;
    }
    if (button == BTN_SIDE || button == BTN_BACK) {
        if (down) all->send("back\t" + std::to_string(all->pointer_port));
        return;
    }
    // Nothing is pressed in the black; a release always gets through.
    if (down && it != all->windows.end() &&
        !it->second->area().holds(all->pointer_x, all->pointer_y)) {
        return;
    }
    send_pointer(all, down ? 1 : 2, button, ms);
}
static void ptr_axis(void* data, wl_pointer*, uint32_t ms, uint32_t axis, wl_fixed_t value) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    all->scroll_time = ms;
    if (all->scroll_steps) return;
    double v = wl_fixed_to_double(value) / 15.0;
    (axis == WL_POINTER_AXIS_VERTICAL_SCROLL ? all->scroll_v : all->scroll_h) += v;
}
static void ptr_frame(void* data, wl_pointer*) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    double h = all->scroll_h, v = all->scroll_v;
    all->scroll_h = all->scroll_v = 0;
    all->scroll_steps = false;
    auto it = all->windows.find(all->pointer_port);
    if ((h == 0 && v == 0) || it == all->windows.end()) return;
    auto [x, y] = pointer_at(all, *it->second);
    all->send("s\t" + std::to_string(all->pointer_port) + "\t" + num(x) + "\t" +
              num(y) + "\t" + num(h) + "\t" + num(-v) + "\t" +
              std::to_string(all->scroll_time));
}
static void ptr_axis_source(void*, wl_pointer*, uint32_t) {}
static void ptr_axis_stop(void*, wl_pointer*, uint32_t, uint32_t) {}
static void ptr_axis_discrete(void* data, wl_pointer*, uint32_t axis, int32_t steps) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    all->scroll_steps = true;
    (axis == WL_POINTER_AXIS_VERTICAL_SCROLL ? all->scroll_v : all->scroll_h) = steps;
}
static const wl_pointer_listener kPointer = [] {
    wl_pointer_listener l{};
    l.enter = ptr_enter;
    l.leave = ptr_leave;
    l.motion = ptr_motion;
    l.button = ptr_button;
    l.axis = ptr_axis;
    l.frame = ptr_frame;
    l.axis_source = ptr_axis_source;
    l.axis_stop = ptr_axis_stop;
    l.axis_discrete = ptr_axis_discrete;
    return l;
}();

// ---- touch -----------------------------------------------------------------------------------

static void send_touch(Windows* all, Window& w, int action, int32_t id, double x, double y,
                       uint32_t ms) {
    Area a = w.area();
    x = std::clamp(x - a.x, 0.0, a.w - 1.0);
    y = std::clamp(y - a.y, 0.0, a.h - 1.0);
    all->send("t\t" + std::to_string(w.port) + "\t" + std::to_string(action) + "\t" +
              std::to_string(id) + "\t" + num(x * w.scale) + "\t" + num(y * w.scale) + "\t" +
              std::to_string(ms));
}
static void touch_down(void* data, wl_touch*, uint32_t, uint32_t ms, wl_surface* s, int32_t id,
                       wl_fixed_t fx, wl_fixed_t fy) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    Window* w = all->by_surface(s);
    if (!w) return;
    double x = wl_fixed_to_double(fx), y = wl_fixed_to_double(fy);
    bool first = std::none_of(all->touches.begin(), all->touches.end(),
                              [&](auto& t) { return t.second == w->port; });
    all->touches[id] = w->port;
    // Held back until it is clear whether this finger means «back».
    if (first && (x < kEdge || x > w->w - kEdge) && !w->own_edge(x, y)) {
        w->edge_finger = id;
        w->edge_x = x;
        w->edge_y = y;
        return;
    }
    if (!w->area().holds(x, y)) {
        all->touches.erase(id);
        return;
    }
    send_touch(all, *w, 0, id, x, y, ms);
}
static Window* touched(Windows* all, int32_t id) {
    auto t = all->touches.find(id);
    if (t == all->touches.end()) return nullptr;
    auto it = all->windows.find(t->second);
    return it == all->windows.end() ? nullptr : it->second.get();
}
static void touch_up(void* data, wl_touch*, uint32_t, uint32_t ms, int32_t id) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    Window* w = touched(all, id);
    all->touches.erase(id);
    if (!w) return;
    if (w->edge_finger == id) {  // a tap at the edge after all
        w->edge_finger = -1;
        send_touch(all, *w, 0, id, w->edge_x, w->edge_y, ms);
        send_touch(all, *w, 1, id, w->edge_x, w->edge_y, ms);
        return;
    }
    send_touch(all, *w, 1, id, 0, 0, ms);
}
static void touch_motion(void* data, wl_touch*, uint32_t ms, int32_t id, wl_fixed_t fx,
                         wl_fixed_t fy) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    Window* w = touched(all, id);
    if (!w) return;
    double x = wl_fixed_to_double(fx), y = wl_fixed_to_double(fy);
    if (w->edge_finger == id) {
        double dx = fabs(x - w->edge_x), dy = fabs(y - w->edge_y);
        if (dy > 12 && dy > dx) {  // scrolling along the edge
            w->edge_finger = -1;
            send_touch(all, *w, 0, id, w->edge_x, w->edge_y, ms);
        } else if (dx > kEdgeTravel) {
            w->edge_finger = -1;
            all->touches.erase(id);
            all->send("back\t" + std::to_string(w->port));
            return;
        } else {
            return;
        }
    }
    send_touch(all, *w, 2, id, x, y, ms);
}
static void touch_frame(void*, wl_touch*) {}
static void touch_cancel(void* data, wl_touch*) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    std::set<int> ports;
    for (auto& [id, port] : all->touches) ports.insert(port);
    all->touches.clear();
    for (int port : ports) {
        auto it = all->windows.find(port);
        if (it == all->windows.end()) continue;
        it->second->edge_finger = -1;
        send_touch(all, *it->second, 3, 0, 0, 0, 0);
    }
}
static void touch_shape(void*, wl_touch*, int32_t, wl_fixed_t, wl_fixed_t) {}
static void touch_orientation(void*, wl_touch*, int32_t, wl_fixed_t) {}
static const wl_touch_listener kTouch = {
    .down = touch_down,
    .up = touch_up,
    .motion = touch_motion,
    .frame = touch_frame,
    .cancel = touch_cancel,
    .shape = touch_shape,
    .orientation = touch_orientation,
};

// ---- the desktop -----------------------------------------------------------------------------

// ---- text fields -----------------------------------------------------------------------------

void Windows::tell_field(bool anew) {
    if (!text_input || !text_entered) return;
    Window* w = in_front();
    if (!field_kind || !w) {
        if (!field_on) return;
        field_on = false;
        zwp_text_input_v3_disable(text_input);
        zwp_text_input_v3_commit(text_input);
        flush();
        return;
    }
    if (!field_on || anew) zwp_text_input_v3_enable(text_input);
    field_on = true;
    static constexpr uint32_t kPurpose[] = {
        ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_NORMAL, ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_NORMAL,
        ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_URL, ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_NUMBER,
        ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_PASSWORD, ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_TERMINAL,
    };
    zwp_text_input_v3_set_content_type(text_input, ZWP_TEXT_INPUT_V3_CONTENT_HINT_NONE,
                                       kPurpose[std::clamp(field_kind, 0, 5)]);
    // What stands before the cursor is the program's own matter: only whether a sentence begins.
    if (field_kind == 1) {
        const char* before = capitals ? "" : "a";
        int at = static_cast<int>(strlen(before));
        zwp_text_input_v3_set_surrounding_text(text_input, before, at, at);
    }
    if (field_h > 0 && w->mode.width > 0 && w->mode.height > 0) {
        Area a = w->area();
        double sx = static_cast<double>(a.w) / w->mode.width;
        double sy = static_cast<double>(a.h) / w->mode.height;
        zwp_text_input_v3_set_cursor_rectangle(text_input, a.x + lround(field_x * sx),
                                               a.y + lround(field_y * sy), 1,
                                               std::max(1L, lround(field_h * sy)));
    }
    zwp_text_input_v3_commit(text_input);
    flush();
}

// ---- the edges of the screen -----------------------------------------------------------------

// «Back» of the desktop's tablet mode leaves these parts alone.
void Windows::tell_edges(Window& w) {
    if (!exclusions || !compositor || w.mode.width <= 0 || w.mode.height <= 0) return;
    wl_region* region = nullptr;
    if (!w.edges.empty()) {
        region = wl_compositor_create_region(compositor);
        Area a = w.area();
        double sx = static_cast<double>(a.w) / w.mode.width;
        double sy = static_cast<double>(a.h) / w.mode.height;
        for (const auto& e : w.edges) {
            int x = floor(e.x * sx), y = floor(e.y * sy);
            wl_region_add(region, a.x + x, a.y + y, static_cast<int>(ceil((e.x + e.w) * sx)) - x,
                          static_cast<int>(ceil((e.y + e.h) * sy)) - y);
        }
    }
    favor_gesture_exclusion_manager_v1_set_exclusion(exclusions, w.surface, region);
    if (region) wl_region_destroy(region);
    flush();
}

static void text_enter(void* data, zwp_text_input_v3*, wl_surface*) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    all->text_entered = true;
    all->field_on = false;
    all->tell_field(false);
}
static void text_leave(void* data, zwp_text_input_v3* input, wl_surface*) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    if (all->field_on) {
        zwp_text_input_v3_disable(input);
        zwp_text_input_v3_commit(input);
        all->flush();
    }
    all->text_entered = all->field_on = false;
    all->field_kind = 0;
}
static void text_preedit(void*, zwp_text_input_v3*, const char*, int32_t, int32_t) {}
static void text_commit(void* data, zwp_text_input_v3*, const char* text) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    all->typed = text ? text : "";
}
static void text_delete(void*, zwp_text_input_v3*, uint32_t, uint32_t) {}
static void text_done(void* data, zwp_text_input_v3*, uint32_t) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    std::string text = std::move(all->typed);
    all->typed.clear();
    for (char& c : text) {
        if (c == '\t' || c == '\n' || c == '\r') c = ' ';
    }
    if (!text.empty()) all->send("text\t0\t" + text);
}
static const zwp_text_input_v3_listener kTextInput = {
    .enter = text_enter,
    .leave = text_leave,
    .preedit_string = text_preedit,
    .commit_string = text_commit,
    .delete_surrounding_text = text_delete,
    .done = text_done,
};

static void seat_capabilities(void* data, wl_seat* seat, uint32_t caps) {
    auto* all = static_cast<Windows*>(data);
    Lock lock(all->mu);
    if ((caps & WL_SEAT_CAPABILITY_KEYBOARD) && !all->keyboard) {
        all->keyboard = wl_seat_get_keyboard(seat);
        wl_keyboard_add_listener(all->keyboard, &kKeyboard, all);
    }
    if (all->typing && !all->text_input) {
        all->text_input = zwp_text_input_manager_v3_get_text_input(all->typing, seat);
        zwp_text_input_v3_add_listener(all->text_input, &kTextInput, all);
    }
    if ((caps & WL_SEAT_CAPABILITY_POINTER) && !all->pointer) {
        all->pointer = wl_seat_get_pointer(seat);
        wl_pointer_add_listener(all->pointer, &kPointer, all);
        if (all->cursors) {
            all->cursor = wp_cursor_shape_manager_v1_get_pointer(all->cursors, all->pointer);
        }
        if (all->relatives) {
            all->relative = zwp_relative_pointer_manager_v1_get_relative_pointer(all->relatives,
                                                                                 all->pointer);
            zwp_relative_pointer_v1_add_listener(all->relative, &kRelative, all);
        }
    }
    if ((caps & WL_SEAT_CAPABILITY_TOUCH) && !all->touch) {
        all->touch = wl_seat_get_touch(seat);
        wl_touch_add_listener(all->touch, &kTouch, all);
    }
}
static void seat_name(void*, wl_seat*, const char*) {}
static const wl_seat_listener kSeat = {.capabilities = seat_capabilities, .name = seat_name};

static void wm_ping(void*, xdg_wm_base* base, uint32_t serial) { xdg_wm_base_pong(base, serial); }
static const xdg_wm_base_listener kWmBase = {.ping = wm_ping};

// How the screen of a tablet or a phone is turned, as Android counts it: quarters of the content
// clockwise. Programs are told of it (frameworks-base-device-rotation.patch), for the cameras turn
// together with the panel. A screen on a cable and one of a PC say nothing.
struct Turned {
    std::string name;
    int transform = 0;
};
static std::map<wl_output*, Turned> sTurned;  // only on the thread of the events

static void output_geometry(void*, wl_output* o, int32_t, int32_t, int32_t, int32_t, int32_t,
                            const char*, const char*, int32_t transform) {
    sTurned[o].transform = transform;
}
static void output_name(void*, wl_output* o, const char* name) { sTurned[o].name = name; }
static void output_text(void*, wl_output*, const char*) {}
static void output_mode(void* data, wl_output*, uint32_t flags, int32_t, int32_t, int32_t mhz) {
    auto* all = static_cast<Windows*>(data);
    if (!(flags & WL_OUTPUT_MODE_CURRENT) || mhz < 20000) return;
    Lock lock(all->mu);
    // The fastest of the screens: windows move between them.
    all->period_ns = std::min<int32_t>(all->period_ns, 1000000000000LL / mhz);
}
static void output_done(void*, wl_output* o) {
    const Turned& t = sTurned[o];
    for (const char* of_device : {"DSI", "eDP", "LVDS"}) {
        if (t.name.rfind(of_device, 0) == 0) {
            android::base::SetProperty("sys.favor.rotation", std::to_string((4 - t.transform % 4) % 4));
        }
    }
}
static void output_scale(void*, wl_output*, int32_t) {}
static const wl_output_listener kOutput = [] {
    wl_output_listener l{};
    l.geometry = output_geometry;
    l.mode = output_mode;
    l.done = output_done;
    l.scale = output_scale;
    l.name = output_name;
    l.description = output_text;
    return l;
}();

static void registry_global(void* data, wl_registry* r, uint32_t name, const char* iface,
                            uint32_t version) {
    auto* all = static_cast<Windows*>(data);
    auto is = [&](const wl_interface& i) { return strcmp(iface, i.name) == 0; };
    auto bind = [&](const wl_interface& i, uint32_t max) {
        return wl_registry_bind(r, name, &i, std::min(version, max));
    };
    if (is(wl_compositor_interface)) {
        all->compositor = static_cast<wl_compositor*>(bind(wl_compositor_interface, 4));
    } else if (is(wl_subcompositor_interface)) {
        all->subcompositor = static_cast<wl_subcompositor*>(bind(wl_subcompositor_interface, 1));
    } else if (is(wl_shm_interface)) {
        all->shm = static_cast<wl_shm*>(bind(wl_shm_interface, 1));
    } else if (is(xdg_wm_base_interface)) {
        all->wm_base = static_cast<xdg_wm_base*>(bind(xdg_wm_base_interface, 6));
        xdg_wm_base_add_listener(all->wm_base, &kWmBase, all);
    } else if (is(zwp_linux_dmabuf_v1_interface) && version >= 3) {
        all->dmabuf = static_cast<zwp_linux_dmabuf_v1*>(bind(zwp_linux_dmabuf_v1_interface, 3));
    } else if (is(wp_viewporter_interface)) {
        all->viewporter = static_cast<wp_viewporter*>(bind(wp_viewporter_interface, 1));
    } else if (is(wp_fractional_scale_manager_v1_interface)) {
        all->scales = static_cast<wp_fractional_scale_manager_v1*>(
            bind(wp_fractional_scale_manager_v1_interface, 1));
    } else if (is(wp_cursor_shape_manager_v1_interface)) {
        all->cursors =
            static_cast<wp_cursor_shape_manager_v1*>(bind(wp_cursor_shape_manager_v1_interface, 1));
    } else if (is(zxdg_decoration_manager_v1_interface)) {
        all->decorations =
            static_cast<zxdg_decoration_manager_v1*>(bind(zxdg_decoration_manager_v1_interface, 1));
    } else if (is(xdg_activation_v1_interface)) {
        all->activation = static_cast<xdg_activation_v1*>(bind(xdg_activation_v1_interface, 1));
    } else if (is(zwp_pointer_constraints_v1_interface)) {
        all->constraints = static_cast<zwp_pointer_constraints_v1*>(
            bind(zwp_pointer_constraints_v1_interface, 1));
    } else if (is(zwp_relative_pointer_manager_v1_interface)) {
        all->relatives = static_cast<zwp_relative_pointer_manager_v1*>(
            bind(zwp_relative_pointer_manager_v1_interface, 1));
    } else if (is(favor_gesture_exclusion_manager_v1_interface)) {
        all->exclusions = static_cast<favor_gesture_exclusion_manager_v1*>(
            bind(favor_gesture_exclusion_manager_v1_interface, 1));
    } else if (is(zwp_idle_inhibit_manager_v1_interface)) {
        all->idle = static_cast<zwp_idle_inhibit_manager_v1*>(
            bind(zwp_idle_inhibit_manager_v1_interface, 1));
    } else if (is(zwp_text_input_manager_v3_interface)) {
        all->typing = static_cast<zwp_text_input_manager_v3*>(
            bind(zwp_text_input_manager_v3_interface, 1));
    } else if (is(wl_seat_interface)) {
        all->seat = static_cast<wl_seat*>(bind(wl_seat_interface, 5));
    } else if (is(wl_output_interface)) {
        auto* o = static_cast<wl_output*>(bind(wl_output_interface, 4));
        wl_output_add_listener(o, &kOutput, all);
    }
}
static void registry_remove(void*, wl_registry*, uint32_t) {}
static const wl_registry_listener kRegistry = {
    .global = registry_global,
    .global_remove = registry_remove,
};

static void dmabuf_format(void*, zwp_linux_dmabuf_v1*, uint32_t) {}
static void dmabuf_modifier(void*, zwp_linux_dmabuf_v1*, uint32_t, uint32_t, uint32_t) {}
static const zwp_linux_dmabuf_v1_listener kDmabuf = {
    .format = dmabuf_format,
    .modifier = dmabuf_modifier,
};

// Only the connection to the desktop and the keyboard needed them.
static void drop_capabilities() {
    prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0);
    __user_cap_header_struct head = {.version = _LINUX_CAPABILITY_VERSION_3, .pid = 0};
    __user_cap_data_struct none[_LINUX_CAPABILITY_U32S_3] = {};
    if (syscall(__NR_capset, &head, none)) ALOGW("capset: %s", strerror(errno));
}

bool Windows::start(const char* socket_path, int control_fd) {
    init_keyboard();
    for (int i = 0; i < 40 && !display; i++) {
        display = wl_display_connect(socket_path);
        if (!display) usleep(250000);
    }
    drop_capabilities();
    if (display) {
        registry = wl_display_get_registry(display);
        wl_registry_add_listener(registry, &kRegistry, this);
        wl_display_roundtrip(display);
        if (dmabuf) zwp_linux_dmabuf_v1_add_listener(dmabuf, &kDmabuf, this);
        // After the registry: the pointer needs the manager of cursor shapes.
        if (seat) wl_seat_add_listener(seat, &kSeat, this);
        wl_display_roundtrip(display);
        ALOGI("desktop: dmabuf=%d scale=%d decoration=%d %d us", dmabuf != nullptr,
              scales != nullptr, decorations != nullptr, period_ns / 1000);
        std::thread([this] { dispatch_loop(); }).detach();
    } else {
        ALOGE("%s: no desktop, programs will have no windows", socket_path);
    }
    std::thread([this] { present_loop(); }).detach();
    std::thread([this] { resize_loop(); }).detach();
    std::thread([this] { touch_loop(); }).detach();
    std::thread([this] { layouts_loop(); }).detach();
    if (idle) std::thread([this] { awake_loop(); }).detach();
    pads_.button = [this](int code, bool down) {
        Lock lock(mu);
        Window* w = in_front();
        // Nobody in front: the press belongs to a program of the PC.
        if (!w) return true;
        if (!w->map->active() || !w->map->uses_pad()) return false;
        touch_button(this, w, code, down);
        return true;
    };
    pads_.axis = [this](int axis, double value) {
        Lock lock(mu);
        Window* w = in_front();
        if (!w) return true;
        if (!w->map->active() || !w->map->uses_pad()) return false;
        if (axis >= 0) {
            w->map->axis(static_cast<TouchMap::Axis>(axis), value);
            touch_cv.notify_all();
        }
        return true;
    };
    pads_.start();
    if (control_fd >= 0) std::thread([this, control_fd] { control_loop(control_fd); }).detach();
    return display != nullptr;
}

void Windows::dispatch_loop() {
    while (wl_display_dispatch(display) != -1) {
    }
    // The desktop was restarted. init starts this process again, and SurfaceFlinger with it.
    ALOGE("the desktop is gone: %s", strerror(wl_display_get_error(display)));
    _exit(1);
}

// ---- FavorBridge -----------------------------------------------------------------------------

void Windows::send(const std::string& line) {
    std::lock_guard<std::mutex> lock(control_mu_);
    if (control_ < 0) return;
    std::string s = line + "\n";
    // Never wait for it: a stuck reader must not stop the desktop's events.
    if (::send(control_, s.data(), s.size(), MSG_DONTWAIT | MSG_NOSIGNAL) != (ssize_t)s.size()) {
        ALOGW("FavorBridge does not read, dropped: %s", line.c_str());
    }
}

void Windows::command(const std::vector<std::string>& f) {
    auto text = [&](size_t i) { return i < f.size() ? f[i] : std::string(); };
    auto n = [&](size_t i) { return atoi(text(i).c_str()); };
    const std::string& c = f[0];
    int port = n(1);
    Lock lock(mu);
    if (c == "open") {
        open_window(port, n(2), n(3), text(4), text(5));
        return;
    }
    if (c == "field") {
        field_kind = n(1);
        field_x = n(3);
        field_y = n(4);
        field_h = n(5);
        tell_field(n(2) != 0);
        return;
    }
    if (c == "capitals") {
        if (capitals == (n(1) != 0)) return;
        capitals = !capitals;
        tell_field(false);
        return;
    }
    auto it = windows.find(port);
    if (it == windows.end()) return;
    Window& w = *it->second;
    if (c == "title") {
        xdg_toplevel_set_title(w.toplevel, text(2).c_str());
    } else if (c == "shape") {
        if (w.shape == n(2)) return;
        w.shape = n(2);
        if (!w.configured) return;
        if (w.drawn) stretch(w);
        apply_size(w);
    } else if (c == "turn") {
        // The desktop reads it from the shape of the smallest size (`turn.rs`).
        const int longer = kMinSize * 4 / 3;
        xdg_toplevel_set_min_size(w.toplevel, n(2) == kWide ? longer : kMinSize, n(2) == kTall ? longer : kMinSize);
        wl_surface_commit(w.surface);
    } else if (c == "size" && !w.filled && !w.tiled) {
        w.w = w.want_w = std::clamp(n(2), kMinSize, kMaxSize);
        w.h = w.want_h = std::clamp(n(3), kMinSize, kMaxSize);
        if (w.drawn) stretch(w);
        apply_size(w);
    } else if (c == "edges") {
        w.edges.clear();
        for (size_t i = 2; i + 3 < f.size() && w.edges.size() < 32; i += 4) {
            Window::Part e{n(i), n(i + 1), n(i + 2), n(i + 3)};
            if (e.w > 0 && e.h > 0) w.edges.push_back(e);
        }
        tell_edges(w);
    } else if (c == "raise") {
        if (activation) xdg_activation_v1_activate(activation, text(2).c_str(), w.surface);
    } else if (c == "fullscreen") {
        n(2) ? xdg_toplevel_set_fullscreen(w.toplevel, nullptr)
             : xdg_toplevel_unset_fullscreen(w.toplevel);
    } else if (c == "cursor") {
        if (cursor && pointer_port == port) {
            wp_cursor_shape_device_v1_set_shape(cursor, enter_serial, std::max(1, n(2)));
        }
    } else if (c == "close") {
        close_window(port, true);
    }
    flush();
}

void Windows::control_loop(int listen_fd) {
    if (listen(listen_fd, 1) != 0) ALOGE("listen: %s", strerror(errno));
    for (;;) {
        unique_fd fd(accept4(listen_fd, nullptr, nullptr, SOCK_CLOEXEC));
        if (fd < 0) {
            sleep(1);
            continue;
        }
        ucred who{};
        socklen_t len = sizeof(who);
        if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &who, &len) != 0 ||
            (who.uid != 0 && who.uid != 1000)) {
            ALOGE("refused uid %d", who.uid);
            continue;
        }
        int room = 1 << 20;
        setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &room, sizeof(room));
        {
            std::lock_guard<std::mutex> lock(control_mu_);
            control_ = fd;
        }
        std::string buf;
        char chunk[4096];
        ssize_t got;
        while ((got = TEMP_FAILURE_RETRY(read(fd, chunk, sizeof(chunk)))) > 0) {
            buf.append(chunk, got);
            size_t nl;
            while ((nl = buf.find('\n')) != std::string::npos) {
                std::vector<std::string> f(1);
                for (char ch : buf.substr(0, nl)) {
                    if (ch == '\t') {
                        f.emplace_back();
                    } else {
                        f.back() += ch;
                    }
                }
                buf.erase(0, nl + 1);
                command(f);
            }
            if (buf.size() > 65536) break;
        }
        {
            std::lock_guard<std::mutex> lock(control_mu_);
            control_ = -1;
        }
        // Nobody is left to look after the windows.
        Lock lock(mu);
        while (!windows.empty()) close_window(windows.begin()->first, true);
    }
}

}  // namespace favor::hwc
