//! XWayland: X11 programs (WinBox, AppImages, Electron/Qt/GTK apps built for X11, Wine's X11
//! driver) run as ordinary FavorOS windows. Managed X11 windows join the window manager like
//! xdg toplevels (dock, Alt+Tab, snapping, animations); override-redirect windows (menus,
//! tooltips, drop-downs) are drawn above them as they ask.

use crate::shell::wm_state;
use std::cell::RefCell;
use std::os::unix::io::OwnedFd;

use smithay::reexports::x11rb::properties::WmHintsState;
use smithay::{
    desktop::Window,
    reexports::wayland_server::protocol::wl_surface::WlSurface,

    utils::{Logical, Point, Rectangle, Size, SERIAL_COUNTER},
    wayland::{
        selection::{
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata, request_primary_client_selection,
                set_primary_selection,
            },
            SelectionTarget,
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{Reorder, ResizeEdge as X11ResizeEdge, WmStateHint, XwmId},
        X11Surface, X11Wm, XwmHandler,
    },
};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use tracing::{trace, warn};

use crate::{focus::KeyboardFocusTarget, state::{Backend, CompositorClipboard, FavorState}};

use super::{ssd::HEADER_BAR_HEIGHT, ResizeEdge, WindowElement};
use crate::wm::WindowLayer;

/// Client size the window manager wants for an X11 window (applied by `sync_x11_windows`).
#[derive(Debug, Default)]
struct PendingSize(RefCell<Option<Size<i32, Logical>>>);

/// The window manager chose the window's size and the program has not asked for one since. Such a
/// window may cover a monitor (maximized where there is no panel) without being fullscreen.
#[derive(Default)]
struct SizedByWm(std::cell::Cell<bool>);

/// Windows 11 DWM attributes mirrored by FavorOS Wine (`dwmapi.dll` + `winex11.drv`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WinDwmHints {
    pub dark: Option<bool>,
    /// `0` = default, `1` = DoNotRound, `2` = Round, `3` = RoundSmall.
    pub corners: Option<u8>,
    /// `0` = auto, `1` = none, `2` = Mica, `3` = Acrylic, `4` = Tabbed.
    pub backdrop: Option<u8>,
}

#[derive(Debug, Default)]
struct CachedWinDwm {
    mtime: Option<std::time::SystemTime>,
    hints: Option<WinDwmHints>,
}

#[derive(Debug, Default)]
struct WinDwmSlot(RefCell<CachedWinDwm>);

/// Parses the 5 space-separated signed integers written by `winex11.drv` (`-1` = unset):
/// `dark corners backdrop caption_color border_color`.
pub fn parse_win_dwm_attr(text: &str) -> Option<WinDwmHints> {
    let vals: Vec<i64> = text
        .split_whitespace()
        .filter_map(|t| t.parse::<i64>().ok())
        .collect();
    if vals.len() < 3 {
        return None;
    }
    Some(WinDwmHints {
        dark: (vals[0] >= 0).then_some(vals[0] != 0),
        corners: (vals[1] >= 0 && vals[1] <= 3).then_some(vals[1] as u8),
        backdrop: (vals[2] >= 0 && vals[2] <= 4).then_some(vals[2] as u8),
    })
}

/// Returns the cached Windows 11 DWM hints for an X11 window, if any.
pub fn win_dwm_hints(window: &WindowElement) -> Option<WinDwmHints> {
    window.user_data().get::<WinDwmSlot>()?.0.borrow().hints
}

fn refresh_win_dwm_hints(window: &WindowElement, xid: u32) {
    let path = std::path::PathBuf::from(format!("/tmp/favor-dwm-{xid}.attr"));
    let meta_mtime = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
    window.user_data().insert_if_missing(WinDwmSlot::default);
    let Some(slot) = window.user_data().get::<WinDwmSlot>() else { return };
    let mut cache = slot.0.borrow_mut();
    if cache.mtime == meta_mtime {
        return;
    }
    cache.mtime = meta_mtime;
    cache.hints = meta_mtime
        .and_then(|_| std::fs::read_to_string(&path).ok())
        .and_then(|t| parse_win_dwm_attr(&t));
}

/// Records the client size the WM chose (snap, maximize, restore, resize) for X11 windows;
/// no-op for Wayland windows.
pub fn request_size(window: &WindowElement, size: Size<i32, Logical>) {
    if window.0.x11_surface().is_some() {
        window.user_data().insert_if_missing(PendingSize::default);
        if let Some(p) = window.user_data().get::<PendingSize>() {
            *p.0.borrow_mut() = Some(size);
        }
        window.user_data().insert_if_missing(SizedByWm::default);
        set_sized_by_wm(window, true);
    }
}

/// Set while an X11 window still has to be told that it is no longer maximized.
#[derive(Debug, Default)]
struct LeavesMaximized(std::cell::Cell<bool>);

/// Tells an X11 program that its window is maximized, or no longer: the latter only after its new
/// size (`sync_x11_windows`). Wine takes the size a window has when the state goes for its ordinary
/// size, and would return to the size of the screen.
pub fn set_x11_maximized(window: &WindowElement, yes: bool) {
    let Some(xs) = window.0.x11_surface() else { return };
    window.user_data().insert_if_missing(LeavesMaximized::default);
    if let Some(leaves) = window.user_data().get::<LeavesMaximized>() {
        leaves.0.set(!yes);
    }
    if yes {
        let _ = xs.set_maximized(true);
    }
}

fn tell_not_maximized(window: &WindowElement) {
    if window.user_data().get::<LeavesMaximized>().is_some_and(|l| l.0.replace(false)) {
        if let Some(xs) = window.0.x11_surface() {
            let _ = xs.set_maximized(false);
        }
    }
}

fn set_sized_by_wm(window: &WindowElement, yes: bool) {
    if let Some(s) = window.user_data().get::<SizedByWm>() {
        s.0.set(yes);
    }
}

fn sized_by_wm(window: &WindowElement) -> bool {
    window.user_data().get::<SizedByWm>().is_some_and(|s| s.0.get())
}

/// A maximized or snapped window asks for another size. Wine rounds to its own pixels and comes out
/// one or two larger: then the picture no longer fits its window, and X copies it at 60 frames a
/// second instead of passing it on. In tablet mode a program does not choose its size at all.
fn keeps_its_place(given: Size<i32, Logical>, asked: Size<i32, Logical>, tablet: bool) -> bool {
    given.w > 16 && given.h > 16 && (tablet || ((asked.w - given.w).abs() <= 2 && (asked.h - given.h).abs() <= 2))
}

fn header_offset(window: &WindowElement) -> Point<i32, Logical> {
    if window.is_ssd() {
        Point::from((0, HEADER_BAR_HEIGHT))
    } else {
        Point::default()
    }
}

impl<BackendData: Backend> XWaylandShellHandler for FavorState<BackendData> {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    /// An X11 window is focused when it is mapped, but XWayland creates its wl_surface only
    /// afterwards, so the wl_keyboard enter could not be sent then and keys would not reach the
    /// window (a starting game ignored the keyboard until clicked). Hand the keyboard over again
    /// now that the surface exists.
    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        // The first picture came before it was known whose it is, and that commit placed no
        // window. A launcher or a dialog draws itself once: it would stay off its place for good.
        let drawn = with_renderer_surface_state(&wl_surface, |s| s.buffer().is_some()).unwrap_or(false);
        if let Some(window) = self.window_for_surface(&wl_surface).filter(|_| drawn) {
            window.0.on_commit();
            self.wm_on_toplevel_commit(&wl_surface);
            self.sync_space_stack_order();
            self.mark_dirty();
        }
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        let focused = matches!(keyboard.current_focus(), Some(KeyboardFocusTarget::Window(w)) if w.x11_surface() == Some(&surface));
        let active = self
            .wm
            .windows
            .iter()
            .find(|w| w.window.0.x11_surface() == Some(&surface))
            .filter(|w| self.wm.active_window_id == Some(w.id))
            .map(|w| w.window.0.clone());
        tracing::info!(
            window = surface.window_id(),
            title = %surface.title(),
            focused,
            active = active.is_some(),
            grabbed = keyboard.is_grabbed(),
            "X11 window got its wl_surface"
        );
        if keyboard.is_grabbed() || self.is_session_locked() {
            return;
        }
        let target = match (focused, active) {
            (_, Some(w)) => w,
            (true, None) => match keyboard.current_focus() {
                Some(KeyboardFocusTarget::Window(w)) => w,
                _ => return,
            },
            (false, None) => return,
        };
        // The X11 focus it has already stays: a game that loses it even for a moment minimizes itself.
        surface.set_keeps_input_focus(focused);
        keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        keyboard.set_focus(self, Some(KeyboardFocusTarget::Window(target)), SERIAL_COUNTER.next_serial());
        surface.set_keeps_input_focus(false);
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn wm_window_for_x11(&self, xs: &X11Surface) -> Option<WindowElement> {
        self.wm
            .windows
            .iter()
            .find(|w| w.window.0.x11_surface() == Some(xs))
            .map(|w| w.window.clone())
    }

    /// The window fills a monitor: asked for by the program, or guessed by us (`x11_guess_fullscreen`),
    /// which the program is not told.
    fn x11_fills_monitor(&self, xs: &X11Surface) -> bool {
        xs.is_fullscreen()
            || self.wm.windows.iter().any(|w| w.window.0.x11_surface() == Some(xs) && w.fullscreen_on.is_some())
    }

    /// Publishes the current work area(s) to XWayland's root window (`_GTK_WORKAREAS_D0` and
    /// `_NET_WORKAREA`) whenever they change, so X11/Wine apps know where the top panel and dock
    /// live and maximize within the work area instead of covering panels.
    /// X11 programs draw at the display's full resolution instead of being stretched by the
    /// compositor: XWayland gets the largest output scale as its client scale (smithay maps its
    /// coordinates), and programs learn the matching DPI from `Xft.dpi` (Wine's LogPixels, GTK
    /// and Qt on X11). Cheap when nothing changed; called before every frame.
    pub fn sync_xwayland_scale(&mut self) {
        let Some(display) = self.xdisplay else { return };
        let scale = xwayland_scale_for(self.space.outputs().map(|o| o.current_scale().fractional_scale()));
        if (scale - self.xwayland_scale).abs() < 1e-3 {
            return;
        }
        self.xwayland_scale = scale;
        if let Some(client) = self.xwayland_client.clone() {
            use smithay::wayland::compositor::CompositorHandler;
            self.client_compositor_state(&client).set_client_scale(scale);
        }
        // Outputs are re-announced to XWayland in its new coordinates; windows get their sizes
        // again in them, and the work area too.
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            output.change_current_state(None, None, None, None);
        }
        for entry in &self.wm.windows {
            if let Some(xs) = entry.window.0.x11_surface() {
                if xs.alive() {
                    let _ = xs.configure(xs.geometry());
                    let _ = xs.set_frame_extents(frame_extents(entry.window.is_ssd()));
                }
            }
        }
        self.x11_workareas.clear();
        tracing::info!(scale, dpi = xft_dpi(scale), "XWayland scale");
        publish_x11_resources(display, scale);
    }

    /// Games open on the main monitor and list it first (SDL, Wine): the X server is told which one
    /// it is. A monitor that returns is a new one there, so any change of them tells it again.
    fn sync_x11_primary(&mut self, display: u32, primary: Option<&str>) {
        let Some(primary) = primary else { return };
        let same = self
            .x11_primary
            .as_ref()
            .is_some_and(|(p, there)| p == primary && self.space.outputs().map(|o| o.name()).eq(there.iter().cloned()));
        if same {
            return;
        }
        self.x11_primary = Some((primary.to_string(), self.space.outputs().map(|o| o.name()).collect()));
        publish_x11_primary(display, primary.to_string());
    }

    pub fn sync_x11_workarea(&mut self) {
        let Some(display) = self.xdisplay else { return };
        let primary = self.shell_primary_output_name();
        self.sync_x11_primary(display, primary.as_deref());
        let mut outputs: Vec<_> = self.space.outputs().cloned().collect();
        if let Some(ref p) = primary {
            outputs.sort_by_key(|o| if o.name() == *p { 0 } else { 1 });
        }
        let areas: Vec<Rectangle<i32, Logical>> = outputs
            .iter()
            .map(|o| self.work_area_for_output(o))
            .filter(|r| r.size.w > 0 && r.size.h > 0)
            .collect();
        if areas.is_empty() || areas == self.x11_workareas {
            return;
        }
        self.x11_workareas = areas.clone();
        // X11 coordinates are XWayland's own: logical × its scale.
        let k = self.xwayland_scale.max(1.0);
        let areas = areas
            .into_iter()
            .map(|r| r.to_f64().upscale(k).to_i32_round())
            .collect();
        publish_x11_workarea(display, areas);
    }

    /// Tells X11 clients where the window manager put them (position after moves, size after
    /// snapping / maximizing). Cheap when nothing changed; called before every frame.
    pub fn sync_x11_windows(&mut self) {
        self.wm_dots_grown();
        self.wm_pointer_follows_windows();
        self.sync_xwayland_scale();
        self.sync_x11_workarea();
        for entry in &self.wm.windows {
            let Some(xs) = entry.window.0.x11_surface() else { continue };
            if !xs.alive() || entry.minimized || entry.pip.is_some() {
                tell_not_maximized(&entry.window);
                continue;
            }
            refresh_win_dwm_hints(&entry.window, xs.window_id());
            let Some(frame_loc) = self.space.element_location(&entry.window) else { continue };
            // Until a new window is placed its frame sits at a tentative spot; the program's own
            // position stays on the X11 window so placement can still honour it.
            let loc = if entry.placed { frame_loc + header_offset(&entry.window) } else { xs.geometry().loc };
            let pending = entry
                .window
                .user_data()
                .get::<PendingSize>()
                .and_then(|p| p.0.borrow_mut().take());
            let size = pending.unwrap_or_else(|| xs.geometry().size);
            let want = Rectangle::new(loc, size);
            if xs.geometry() != want {
                let _ = xs.configure(want);
            }
            tell_not_maximized(&entry.window);
        }
        self.wm.x11_overrides.retain(|s| s.alive());
    }

    pub fn configure_x11_resize(&mut self, window: &WindowElement, client_size: Size<i32, Logical>) {
        request_size(window, client_size);
        self.sync_x11_windows();
    }

    /// What an X11 program's request to move or resize goes on with: it names no press, so the
    /// button held now, else the finger on the screen.
    fn x11_press(&self) -> Option<X11Press<BackendData>> {
        if !self.pointer.current_pressed().is_empty() {
            if let Some(start) = self.pointer.grab_start_data() {
                return Some(X11Press::Pointer(start));
            }
        }
        self.seat.get_touch()?.grab_start_data().map(X11Press::Touch)
    }

    pub fn move_request_x11(&mut self, window: &X11Surface) {
        let Some(press) = self.x11_press() else { return };
        let Some(element) = self.wm_window_for_x11(window) else { return };
        let id = element.id();
        let _ = self.wm_focus_window(id);
        if self.x11_fills_monitor(window) {
            if let Some(e) = self.wm.window_by_id_mut(id).filter(|e| e.fullscreen_guessed) {
                e.fullscreen_guessed = false;
                e.fullscreen_guess_refused = true;
            }
            // Out of fullscreen into its size before; under the pointer, not where it was then.
            let before = self.wm.window_by_id(id).and_then(|w| Some((w.frame_rect(), w.saved_fullscreen_geo?.size)));
            if let Some(xwm) = window.xwm_id() {
                self.unfullscreen_request(xwm, window.clone());
            }
            let floating = self.wm.window_by_id(id).is_some_and(|w| !w.snap_state.is_tiled_or_maximized());
            if let Some((full, size)) = before.filter(|_| floating) {
                let at = press.location();
                let header = if element.is_ssd() { HEADER_BAR_HEIGHT } else { 38 };
                let loc = crate::wm::snap::unsnap_drag_location(at, full, size, self.work_area_for_point(at), header);
                self.space.map_element(element.clone(), loc, false);
                if let Some(entry) = self.wm.window_by_id_mut(id) {
                    entry.location = loc;
                }
            }
        }
        let serial = SERIAL_COUNTER.next_serial();
        match press {
            X11Press::Pointer(start) => self.install_pointer_move_grab(element, start, serial),
            X11Press::Touch(start) => self.install_touch_move_grab(element, start, serial),
        }
    }

    /// Starts XWayland (lazily usable as DISPLAY=:N for every app the session starts).
    pub fn start_xwayland(&mut self) {
        use smithay::xwayland::{XWayland, XWaylandEvent};
        use std::process::Stdio;

        // X11 sockets live in /tmp/.X11-unix (sticky, world-writable); it does not exist on a
        // fresh /tmp.
        let _ = std::fs::create_dir_all("/tmp/.X11-unix");
        let _ = std::fs::set_permissions("/tmp/.X11-unix", std::os::unix::fs::PermissionsExt::from_mode(0o1777));
        let (xwayland, client) = match XWayland::spawn(
            &self.display_handle,
            None,
            std::iter::empty::<(String, String)>(),
            true,
            Stdio::null(),
            Stdio::null(),
            |_| (),
        ) {
            Ok(v) => v,
            Err(err) => {
                warn!(?err, "XWayland is unavailable: X11 programs will not start");
                return;
            }
        };
        std::env::set_var("DISPLAY", format!(":{}", xwayland.display_number()));
        self.xwayland_client = Some(client.clone());
        self.xwayland_scale = 0.0;
        // Session autostart waits until the session user has been let into the X server
        // (or XWayland failed, or 10 s passed).
        self.xwayland_pending = true;
        let (granted_tx, granted_rx) = smithay::reexports::calloop::channel::channel::<()>();
        let _ = self.handle.insert_source(granted_rx, |_, _, data| data.xwayland_settled());
        let _ = self.handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs(10)),
            |_, _, data| {
                if data.xwayland_pending {
                    warn!("XWayland not ready after 10 s: running session autostart anyway");
                    data.xwayland_settled();
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            },
        );
        let handle = self.handle.clone();
        let res = self.handle.insert_source(xwayland, move |event, _, data| match event {
            XWaylandEvent::Ready { x11_socket, display_number } => {
                match X11Wm::start_wm(handle.clone(), x11_socket, client.clone()) {
                    Ok(wm) => {
                        data.xwm = Some(wm);
                        data.xdisplay = Some(display_number);
                        // Programs started from now on find the X server.
                        std::env::set_var("DISPLAY", format!(":{display_number}"));
                        tracing::info!(display_number, "XWayland ready");
                        crate::priority::raise_xwayland();
                        allow_session_user(display_number, granted_tx.clone());
                        data.xwayland_scale = 0.0;
                        data.sync_xwayland_scale();
                        data.sync_x11_workarea();
                    }
                    Err(err) => {
                        warn!(?err, "Failed to attach the X11 window manager");
                        data.xwayland_settled();
                    }
                }
            }
            XWaylandEvent::Error => {
                warn!("XWayland exited");
                data.xwayland_client = None;
                data.xwm = None;
                data.xdisplay = None;
                data.x11_primary = None;
                data.xwayland_settled();
            }
        });
        if let Err(err) = res {
            warn!(?err, "Failed to watch XWayland");
            self.xwayland_settled();
        }
    }

    /// Tells an X11 program it is minimized or restored (Wine keys its own minimized state on it).
    pub(crate) fn x11_set_iconic(&self, window: &X11Surface, iconic: bool) {
        if window.is_override_redirect() {
            return;
        }
        let Some(display) = self.xdisplay else { return };
        let state = if iconic { wm_state::ICONIC } else { wm_state::NORMAL };
        wm_state::set(display, window.window_id(), state);
    }

    /// XWayland is usable by the session user (or will not be): runs the autostart it held back.
    pub(crate) fn xwayland_settled(&mut self) {
        if !self.xwayland_pending {
            return;
        }
        self.xwayland_pending = false;
        if std::mem::take(&mut self.autostart_waiting) {
            self.run_autostart_once();
        }
    }
}

fn is_x11_popup_window(window: &X11Surface) -> bool {
    use smithay::xwayland::xwm::WmWindowType as T;
    matches!(
        window.window_type(),
        Some(T::DropdownMenu | T::PopupMenu | T::Menu | T::Tooltip | T::Splash)
    )
}

enum X11Press<BackendData: Backend + 'static> {
    Pointer(smithay::input::pointer::GrabStartData<FavorState<BackendData>>),
    Touch(smithay::input::touch::GrabStartData<FavorState<BackendData>>),
}

impl<BackendData: Backend + 'static> X11Press<BackendData> {
    fn location(&self) -> Point<f64, Logical> {
        match self {
            X11Press::Pointer(start) => start.location,
            X11Press::Touch(start) => start.location,
        }
    }
}

/// `_NET_FRAME_EXTENTS` (left, right, top, bottom): only the title bar has a size.
pub(super) fn frame_extents(ssd: bool) -> [i32; 4] {
    [0, 0, if ssd { HEADER_BAR_HEIGHT } else { 0 }, 0]
}

/// Whether the positions the program asks for are those of its own window, without the frame
/// (ICCCM: `StaticGravity`).
fn places_client(window: &X11Surface) -> bool {
    window
        .size_hints()
        .and_then(|h| h.win_gravity)
        .is_some_and(|g| g == smithay::reexports::x11rb::protocol::xproto::Gravity::STATIC)
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Above or below the others, out of the dock: what the program asks for in `_NET_WM_STATE`.
    fn x11_apply_state_hints(&mut self, window: &X11Surface, id: u64) {
        let layer = if window.has_state_hint(WmStateHint::Above) {
            WindowLayer::Above
        } else if window.has_state_hint(WmStateHint::Below) {
            WindowLayer::Below
        } else {
            WindowLayer::Normal
        };
        let skip = window.has_state_hint(WmStateHint::SkipTaskbar);
        self.wm_set_layer(id, layer);
        self.wm_set_sticky(id, window.has_state_hint(WmStateHint::Sticky));
        if let Some(entry) = self.wm.window_by_id_mut(id).filter(|e| e.skip_taskbar != skip) {
            entry.skip_taskbar = skip;
            self.sync_shell_wm_state();
        }
    }
}

impl<BackendData: Backend + 'static> XwmHandler for FavorState<BackendData> {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11 events only arrive while the XWM runs")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        wm_state::shown(window.window_id());
        if let Err(err) = window.set_mapped(true) {
            warn!(?err, "X11 map failed");
            return;
        }
        // X11 dropdown lists, menus, tooltips, and splash windows (e.g. Qt/Electron/GTK-X11)
        // must stay at their requested coordinates without stealing keyboard focus or gaining a
        // FavorOS titlebar — stealing focus causes the toolkit to close the dropdown immediately.
        if is_x11_popup_window(&window) {
            let _ = window.configure(window.geometry());
            if let Some(wl) = window.wl_surface() {
                for out in self.space.outputs() {
                    if self.space.output_geometry(out).map_or(true, |og| og.overlaps(window.geometry())) {
                        out.enter(&wl);
                    }
                }
            }
            if !self.wm.x11_overrides.contains(&window) {
                self.wm.x11_overrides.push(window);
            }
            self.mark_dirty();
            return;
        }
        // Delphi/VCL and Wine apps (e.g. FL Studio) sometimes map at a 1x1 placeholder while
        // declaring a larger min_size/base_size or initial _NET_WM_STATE_MAXIMIZED.
        let cur_geo = window.geometry();
        // Where the program put it: a game picks its monitor this way before going fullscreen.
        let asked = cur_geo;
        if cur_geo.size.w <= 4 || cur_geo.size.h <= 4 {
            let hint_size = window
                .base_size()
                .filter(|s| s.w > 16 && s.h > 16)
                .or_else(|| window.min_size().filter(|s| s.w > 16 && s.h > 16));
            if let Some(sz) = hint_size {
                let _ = window.configure(Rectangle::new(cur_geo.loc, sz));
            }
        }
        let element = WindowElement(Window::new_x11_window(window.clone()));
        let elem_id = element.id();
        element.set_ssd(!window.is_decorated());
        self.x11_window_picture_of(&element);
        self.wm_add_window(element);
        self.x11_apply_state_hints(&window, elem_id);
        let _ = window.set_allowed_actions(!self.wm.window_by_id(elem_id).is_some_and(|w| w.window.fixed_size()));
        // A program may ask for a minimized window (ICCCM initial state). Wine does so for a window
        // its program is about to restore, and changes nothing about it, the frame of a game going
        // fullscreen included, until it is told that the window is iconic.
        let starts_minimized = window.hints().is_some_and(|h| matches!(h.initial_state, Some(WmHintsState::Iconic)));
        if starts_minimized {
            let _ = self.wm_minimize_window(elem_id);
            if let Some(entry) = self.wm.window_by_id_mut(elem_id) {
                entry.anim = None;
            }
        } else if window.is_fullscreen() {
            self.x11_enter_fullscreen(window, asked, true);
        } else if window.is_maximized() {
            let _ = self.wm_maximize_window_in(elem_id, None);
        } else if self.x11_is_borderless_fullscreen(&window) {
            self.x11_guess_fullscreen(window, asked);
        } else {
            self.sync_x11_windows();
        }
        self.mark_dirty();
    }

    fn property_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        property: smithay::xwayland::xwm::WmWindowProperty,
    ) {
        use smithay::xwayland::xwm::WmWindowProperty as P;
        match property {
            P::Icon => self.x11_window_picture(&window),
            P::Title | P::Class => {
                if matches!(property, P::Class) {
                    self.x11_window_picture(&window);
                }
                // Taskbar / dock / window switcher show X11 titles like Wayland ones.
                self.sync_foreign_toplevels();
                self.mark_dirty();
            }
            P::Hints => {
                // The urgency hint (ICCCM): the program wants to be looked at.
                let urgent = window.hints().is_some_and(|h| h.urgent);
                if let Some(elem) = self.wm_window_for_x11(&window) {
                    self.wm_set_demands_attention(elem.id(), urgent);
                }
            }
            P::MotifHints => {
                if let Some(elem) = self.wm_window_for_x11(&window) {
                    elem.set_ssd(!window.is_decorated());
                    if !self.x11_fills_monitor(&window)
                        && window.is_mapped()
                        && !sized_by_wm(&elem)
                        && self.x11_is_borderless_fullscreen(&window)
                    {
                        let at = window.geometry();
                        self.x11_guess_fullscreen(window, at);
                        return;
                    }
                    self.mark_dirty();
                }
            }
            _ => {}
        }
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(wl) = window.wl_surface() {
            for out in self.space.outputs() {
                if self.space.output_geometry(out).map_or(true, |og| og.overlaps(window.geometry())) {
                    out.enter(&wl);
                }
            }
        }
        if !self.wm.x11_overrides.contains(&window) {
            self.wm.x11_overrides.push(window);
        }
        self.mark_dirty();
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        // A withdrawal comes as two events, the real one and the copy the program sends. Only the
        // first finds the window here: a second answer could reach the program after it asked to
        // show the window again and look like a refusal.
        let was_shown = self.wm.x11_overrides.contains(&window) || self.wm_window_for_x11(&window).is_some();
        if let Some(display) = self.xdisplay.filter(|_| was_shown && !window.is_override_redirect()) {
            wm_state::withdrawn(display, window.window_id());
        }
        self.wm.x11_overrides.retain(|s| s != &window);
        if let Some(elem) = self.wm_window_for_x11(&window) {
            let was_active = self.wm.windows.iter().any(|w| w.window == elem && self.wm.active_window_id == Some(w.id));
            let owner = self.wm.window_by_id(elem.id()).and_then(|w| w.owner);
            self.wm_set_fullscreen_on(elem.id(), None);
            self.space.unmap_elem(&elem);
            self.wm.windows.retain(|w| w.window != elem);
            self.wm_forget_alive_checks();
            // A hidden X11 window (a closed Wine dialog, a game's launcher window) gives the
            // keyboard back to the window below it, as a closed Wayland window does.
            if was_active {
                self.wm.active_window_id = None;
                self.wm_focus_after_close(owner);
            }
            self.sync_foreign_toplevels();
            self.sync_shell_wm_state();
        }
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
        self.mark_dirty();
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        wm_state::shown(window.window_id());
        self.wm.x11_overrides.retain(|s| s != &window);
        self.wm_cleanup_dead_windows();
        self.mark_dirty();
    }

    fn configure_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let prev = window.geometry();
        let mut geo = prev;
        // A game that fills one monitor and names the place of another goes over to it.
        if self.x11_fills_monitor(&window) {
            let named = Rectangle::new(
                Point::from((x.unwrap_or(prev.loc.x), y.unwrap_or(prev.loc.y))),
                Size::from((w.map_or(prev.size.w, |w| w as i32), h.map_or(prev.size.h, |h| h as i32))),
            );
            let id = self.wm_window_for_x11(&window).map(|e| e.id());
            let own = id.and_then(|id| self.wm_fullscreen_output(id));
            let there = self.space.outputs().find(|o| self.space.output_geometry(o).is_some_and(|g| same_place(named, g))).cloned();
            if let (Some(id), Some(own), Some(there)) = (id, own, there) {
                if own != there {
                    self.wm_move_window_to_output(id, &there);
                    return;
                }
            }
        }
        let is_popup = window.is_override_redirect() || is_x11_popup_window(&window);
        if is_popup {
            if let Some(x) = x {
                geo.loc.x = x;
            }
            if let Some(y) = y {
                geo.loc.y = y;
            }
        } else if self.pointer.is_grabbed() {
            // While the compositor owns an interactive move/resize grab, keep the compositor's
            // live location so delayed X11 ConfigureRequests never snap the window back.
            if let Some(elem) = self.wm_window_for_x11(&window) {
                if let Some(loc) = self.space.element_location(&elem) {
                    geo.loc = loc + header_offset(&elem);
                }
            }
        } else if window.is_mapped()
            && !self.x11_fills_monitor(&window)
            && (x.is_some() || y.is_some())
            && prev.size.w > 4
            && prev.size.h > 4
        {
            // Allow mapped floating windows (e.g. Win32/WinUI custom-titlebar apps like Xbox
            // that move themselves via SetWindowPos -> XConfigureWindow) to relocate smoothly
            // without snapping back to their old position, while staying below the top panel.
            if let Some(elem) = self.wm_window_for_x11(&window) {
                let can_move = self
                    .wm
                    .window_by_id(elem.id())
                    .is_some_and(|e| e.placed && !e.snap_state.is_tiled_or_maximized());
                if can_move {
                    let hdr = header_offset(&elem);
                    let work_area = self.work_area_for_window(&elem);
                    let req_x = x.unwrap_or(prev.loc.x);
                    let req_y = y.unwrap_or(prev.loc.y);
                    let mut frame_loc = Point::from((req_x, req_y));
                    // The program means the corner of the frame, or of its own window when it says
                    // "static" (Wine) or leaves one coordinate as it is.
                    if x.is_none() || places_client(&window) {
                        frame_loc.x -= hdr.x;
                    }
                    if y.is_none() || places_client(&window) {
                        frame_loc.y -= hdr.y;
                    }
                    if frame_loc.y < work_area.loc.y {
                        frame_loc.y = work_area.loc.y;
                    }
                    self.space.map_element(elem.clone(), frame_loc, false);
                    if let Some(entry) = self.wm.window_by_id_mut(elem.id()) {
                        entry.location = frame_loc;
                        entry.anim = None;
                    }
                    geo.loc = frame_loc + hdr;
                }
            }
        }
        // A window that fills its place keeps the size it was given there.
        if !is_popup && window.is_mapped() && !self.x11_fills_monitor(&window) && (w.is_some() || h.is_some()) {
            let asked = Size::from((w.map_or(prev.size.w, |w| w as i32), h.map_or(prev.size.h, |h| h as i32)));
            let filled = self
                .wm_window_for_x11(&window)
                .and_then(|e| self.wm.window_by_id(e.id()))
                .is_some_and(|e| e.snap_state.is_tiled_or_maximized());
            let tablet = self.wm.settings.desktop.tablet_mode;
            if filled && keeps_its_place(prev.size, asked, tablet) && !self.x11_is_borderless_fullscreen_size(&window, asked) {
                let _ = window.configure(prev);
                return;
            }
        }
        if w.is_some() || h.is_some() {
            if let Some(elem) = self.wm_window_for_x11(&window) {
                set_sized_by_wm(&elem, false);
            }
        }
        if let Some(w) = w {
            geo.size.w = w as i32;
        }
        if let Some(h) = h {
            geo.size.h = h as i32;
        }
        if let Some(min_sz) = window.min_size() {
            if min_sz.w > 16 && geo.size.w <= 4 {
                geo.size.w = min_sz.w;
            }
            if min_sz.h > 16 && geo.size.h <= 4 {
                geo.size.h = min_sz.h;
            }
        }
        let _ = window.configure(geo);
        // When a Wine/X11 window expands out of a tiny 1x1 initial placeholder into its real size,
        // re-center it in the work area if it is floating.
        if (prev.size.w <= 4 || prev.size.h <= 4) && geo.size.w > 16 && geo.size.h > 16 {
            if let Some(elem) = self.wm_window_for_x11(&window) {
                let work_area = self.work_area_for_window(&elem);
                let header_h = if elem.is_ssd() { HEADER_BAR_HEIGHT } else { 0 };
                let frame = Size::from((geo.size.w, geo.size.h + header_h));
                // A position the program chose (not Wine's default top-left corner) is kept.
                let asked = Point::<i32, Logical>::from((x.unwrap_or(prev.loc.x), y.unwrap_or(prev.loc.y)));
                let near = |p: Point<i32, Logical>| (asked.x - p.x).abs() <= 1 && (asked.y - p.y).abs() <= 1;
                let loc = if near(Point::from((0, 0))) || near(work_area.loc) {
                    crate::wm::placement::place_centered_cascade(work_area, frame, 0)
                } else {
                    crate::wm::placement::clamp_window_to_work_area(
                        Point::from((asked.x, asked.y - header_h)),
                        frame,
                        work_area,
                    )
                };
                self.space.map_element(elem.clone(), loc, false);
                if let Some(entry) = self.wm.window_by_id_mut(elem.id()) {
                    entry.location = loc;
                    entry.placed = true;
                }
                let _ = window.configure(Rectangle::new(loc + header_offset(&elem), geo.size));
            }
        }
        // A mapped game switching to/from borderless fullscreen in its settings.
        // Check `geo.size` (the requested size) because `window.geometry()` is still `prev` until ConfigureNotify.
        if window.is_mapped() {
            let (ours, guessed) = self
                .wm_window_for_x11(&window)
                .map(|e| {
                    (
                        sized_by_wm(&e),
                        self.wm.window_by_id(e.id()).is_some_and(|w| w.fullscreen_guessed),
                    )
                })
                .unwrap_or((false, false));
            let is_borderless_size = self.x11_is_borderless_fullscreen_size(&window, geo.size);
            if !self.x11_fills_monitor(&window) && !ours && is_borderless_size {
                self.x11_guess_fullscreen(window, geo);
            } else if should_unfullscreen_on_configure(
                self.x11_fills_monitor(&window),
                guessed,
                w.is_some() || h.is_some(),
                is_borderless_size,
            ) {
                self.unfullscreen_request(xwm, window);
            }
        }
        self.mark_dirty();
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        if window.is_override_redirect() || is_x11_popup_window(&window) {
            self.mark_dirty();
            return;
        }
        // A size of ours may still arrive after the window was dragged out of its maximized place.
        if window.is_mapped()
            && !self.x11_fills_monitor(&window)
            && !self.wm_window_for_x11(&window).is_some_and(|e| sized_by_wm(&e))
            && self.x11_is_borderless_fullscreen_size(&window, geometry.size)
        {
            self.x11_guess_fullscreen(window, geometry);
        }
    }

    fn maximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.x11_leave_guessed_fullscreen(xwm, &window);
        let _ = window.set_maximized(true);
        if let Some(elem) = self.wm_window_for_x11(&window) {
            let _ = self.wm_maximize_window_in(elem.id(), None);
        }
    }

    fn unmaximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        if self.x11_leave_guessed_fullscreen(xwm, &window) {
            return;
        }
        let _ = window.set_maximized(false);
        if let Some(elem) = self.wm_window_for_x11(&window) {
            let _ = self.wm_restore_window(elem.id());
        }
    }

    /// The program's own minimize button (Wine: WM_CHANGE_STATE IconicState / _NET_WM_STATE_HIDDEN).
    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        match self.wm_window_for_x11(&window) {
            Some(elem) if self.wm_keeps_fullscreen_shown(self.x11_fills_monitor(&window), &elem) => {
                trace!("X11 fullscreen window kept: focus went to another monitor");
            }
            Some(elem) => {
                self.wm_minimize_for_program(elem.id());
            }
            None => self.x11_set_iconic(&window, true),
        }
    }

    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        match self.wm_window_for_x11(&window) {
            Some(elem) => {
                let _ = self.wm_unminimize_window(elem.id());
                let _ = self.wm_focus_window(elem.id());
            }
            None => self.x11_set_iconic(&window, false),
        }
    }

    fn pong(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(elem) = self.wm_window_for_x11(&window) {
            self.wm_window_answered(&[elem.id()]);
        }
    }

    /// `_NET_ACTIVE_WINDOW`: a program brings its window to the front. Allowed for the program in
    /// use (its own next window) and right after the person asked for it; otherwise the window
    /// only asks for attention, as on Wayland without a token.
    fn activate_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(elem) = self.wm_window_for_x11(&window) else { return };
        let id = elem.id();
        let pid = self.wm_window_pid(&elem);
        let same_program = self
            .wm
            .active_window()
            .is_some_and(|w| w.id == id || (pid.is_some() && self.wm_window_pid(&w.window) == pid));
        let asked = self.wm_user_request_recent();
        let idle_desktop = self.wm.active_window_id.is_none();
        let interrupts = !asked && self.wm_interrupts_by_activation(&elem);
        if (same_program || asked || idle_desktop) && !interrupts && !self.is_session_locked() {
            let _ = self.wm_focus_window(id);
        } else {
            self.wm_set_demands_attention(id, true);
        }
    }

    fn attention_request(&mut self, _xwm: XwmId, window: X11Surface, wanted: bool) {
        if let Some(elem) = self.wm_window_for_x11(&window) {
            self.wm_set_demands_attention(elem.id(), wanted);
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let at = window.geometry();
        self.x11_enter_fullscreen(window, at, true);
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_leave_fullscreen(window);
    }

    fn resize_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32, edges: X11ResizeEdge) {
        let Some(press) = self.x11_press() else { return };
        let Some(element) = self.wm_window_for_x11(&window) else { return };
        let edges = match edges {
            X11ResizeEdge::Top => ResizeEdge::TOP,
            X11ResizeEdge::Bottom => ResizeEdge::BOTTOM,
            X11ResizeEdge::Left => ResizeEdge::LEFT,
            X11ResizeEdge::Right => ResizeEdge::RIGHT,
            X11ResizeEdge::TopLeft => ResizeEdge::TOP_LEFT,
            X11ResizeEdge::TopRight => ResizeEdge::TOP_RIGHT,
            X11ResizeEdge::BottomLeft => ResizeEdge::BOTTOM_LEFT,
            X11ResizeEdge::BottomRight => ResizeEdge::BOTTOM_RIGHT,
        };
        // Same path as the window's own edges: the top-left corner follows while it lasts.
        let serial = SERIAL_COUNTER.next_serial();
        match press {
            X11Press::Pointer(start) => self.install_pointer_resize_grab(element, edges, start, serial),
            X11Press::Touch(start) => self.install_touch_resize_grab(element, edges, start, serial),
        }
    }

    fn keyboard_move_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(elem) = self.wm_window_for_x11(&window) {
            self.start_keyboard_drag(elem.id(), false);
        }
    }

    fn keyboard_resize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(elem) = self.wm_window_for_x11(&window) {
            self.start_keyboard_drag(elem.id(), true);
        }
    }

    fn cancel_move_resize_request(&mut self, _xwm: XwmId, _window: X11Surface) {
        self.end_window_drag();
    }

    fn close_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(elem) = self.wm_window_for_x11(&window) {
            let _ = self.wm_close_window(elem.id());
        }
    }

    fn state_hint_request(&mut self, _xwm: XwmId, window: X11Surface, hint: WmStateHint, on: bool) {
        let _ = window.set_state_hint(hint, on);
        if let Some(elem) = self.wm_window_for_x11(&window) {
            self.x11_apply_state_hints(&window, elem.id());
        }
    }

    fn window_menu_request(&mut self, _xwm: XwmId, window: X11Surface, at: Point<i32, Logical>) {
        if let Some(elem) = self.wm_window_for_x11(&window) {
            self.open_window_menu(elem.id(), Some(at.to_f64()));
        }
    }

    fn frame_extents_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_frame_extents(frame_extents(!window.is_decorated()));
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        self.move_request_x11(&window)
    }

    fn allow_selection_access(&mut self, xwm: XwmId, _selection: SelectionTarget) -> bool {
        if let Some(keyboard) = self.seat.get_keyboard() {
            if let Some(KeyboardFocusTarget::Window(w)) = keyboard.current_focus() {
                if let Some(surface) = w.x11_surface() {
                    return surface.xwm_id() == Some(xwm);
                }
            }
        }
        false
    }

    fn send_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        // Compositor-owned clipboard payloads (screenshots, copied files from Files/Desktop,
        // clipboard history entries) are not backed by a Wayland client data source, so serve
        // them directly before falling back to Wayland client selection requests.
        if selection == SelectionTarget::Clipboard {
            let server_payload = current_data_device_selection_userdata(&self.seat)
                .map(|d| d.clone())
                .filter(|d| !d.is_empty());
            if let Some(payload) = server_payload {
                let _ = crate::state::serve_compositor_clipboard(&payload, &mime_type, fd);
                return;
            }
        }
        if selection == SelectionTarget::Primary && self.middle_paste_ours {
            self.send_clipboard(mime_type, fd);
            return;
        }
        let r = match selection {
            SelectionTarget::Clipboard => request_data_device_client_selection(&self.seat, mime_type, fd).map_err(|e| format!("{e:?}")),
            SelectionTarget::Primary => request_primary_client_selection(&self.seat, mime_type, fd).map_err(|e| format!("{e:?}")),
        };
        if let Err(err) = r {
            warn!(err, "X11 clipboard request failed");
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        match selection {
            SelectionTarget::Clipboard => {
                self.builtin_shell.set_clipboard_mimes(mime_types.clone());
                if let Some((mime, fd)) = self.clip_copied(&mime_types, true) {
                    let handle = self.handle.clone();
                    if let Some(Err(err)) = self.xwm.as_mut().map(|x| x.send_selection(selection, mime, fd, handle)) {
                        tracing::debug!(?err, "The copy of an X11 program was not read");
                    }
                }
                set_data_device_selection(&self.display_handle, &self.seat, mime_types, CompositorClipboard::default())
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display_handle, &self.seat, mime_types, CompositorClipboard::default())
            }
        }
        if self.wm.settings.pointer.middle_click != favor_config::MiddleClick::PasteSelected {
            self.sync_middle_paste();
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(&self.seat).is_some() {
                    clear_data_device_selection(&self.display_handle, &self.seat)
                }
            }
            SelectionTarget::Primary => {
                if current_primary_selection_userdata(&self.seat).is_some() {
                    clear_primary_selection(&self.display_handle, &self.seat)
                }
            }
        }
    }
}

/// The X server only admits its owner (root). Programs of the desktop user (uid 1000) are X11
/// clients too: allow that account, like `xhost +si:localuser:user` (from a helper thread so
/// the event loop never waits on the X server).
/// Lets the session user into the X server (it runs as root). `done` fires when that is over,
/// whatever the outcome.
fn allow_session_user(display: u32, done: smithay::reexports::calloop::channel::Sender<()>) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, Family, HostMode};
    let Some((user, ..)) = favor_config::session_account() else {
        let _ = done.send(());
        return;
    };
    std::thread::spawn(move || {
        struct Done(smithay::reexports::calloop::channel::Sender<()>);
        impl Drop for Done {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let _done = Done(done);
        let Ok((conn, _)) = x11rb::rust_connection::RustConnection::connect(Some(&format!(":{display}"))) else {
            warn!("XWayland: cannot connect to grant access to {user}");
            return;
        };
        let mut addr = b"localuser\0".to_vec();
        addr.extend_from_slice(user.as_bytes());
        match conn.change_hosts(HostMode::INSERT, Family::SERVER_INTERPRETED, &addr) {
            Ok(cookie) => {
                if let Err(err) = cookie.check() {
                    warn!(?err, "XWayland: ChangeHosts failed");
                }
            }
            Err(err) => warn!(?err, "XWayland: ChangeHosts failed"),
        }
        let _ = conn.flush();
    });
}

/// Writes `_GTK_WORKAREAS_D0` (per-output) and `_NET_WORKAREA` (primary output) onto the X11
/// root window in a helper thread so Wine and X11 apps know the panel/dock work area.
/// XWayland runs at the largest output scale: crisp there, scaled down on the others.
fn xwayland_scale_for(scales: impl Iterator<Item = f64>) -> f64 {
    let max = scales.filter(|s| s.is_finite() && *s > 0.0).fold(1.0f64, f64::max);
    (max * 4.0).round() / 4.0
}

/// DPI X11 programs should use at `scale` (96 is 100 %).
fn xft_dpi(scale: f64) -> u32 {
    (96.0 * scale).round() as u32
}

/// `RESOURCE_MANAGER` on the X11 root (what `xrdb` writes): DPI and text rendering matching the
/// rest of FavorOS. Wine's DPI (favor-win), GTK and Qt read `Xft.dpi` from it.
fn publish_x11_resources(display: u32, scale: f64) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, PropMode};
    use x11rb::wrapper::ConnectionExt as _;
    let body = format!(
        "Xft.dpi:\t{}\nXft.antialias:\t1\nXft.hinting:\t1\nXft.hintstyle:\thintslight\nXft.rgba:\tnone\n",
        xft_dpi(scale)
    );
    std::thread::spawn(move || {
        let Ok((conn, screen_num)) = x11rb::rust_connection::RustConnection::connect(Some(&format!(":{display}"))) else {
            return;
        };
        let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else { return };
        match conn.change_property8(PropMode::REPLACE, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, body.as_bytes()) {
            Ok(cookie) => {
                if let Err(err) = cookie.check() {
                    warn!(?err, "XWayland: cannot set RESOURCE_MANAGER");
                }
            }
            Err(err) => warn!(?err, "XWayland: cannot set RESOURCE_MANAGER"),
        }
        let _ = conn.flush();
    });
}

#[cfg(test)]
mod xwayland_scale_tests {
    #[test]
    fn xwayland_follows_the_largest_output_scale() {
        assert_eq!(super::xwayland_scale_for([1.0].into_iter()), 1.0);
        assert_eq!(super::xwayland_scale_for([1.0, 1.5].into_iter()), 1.5);
        assert_eq!(super::xwayland_scale_for(std::iter::empty()), 1.0);
        assert_eq!(super::xft_dpi(1.5), 144);
        assert_eq!(super::xft_dpi(1.25), 120);
    }
}

/// XWayland learns of a monitor a moment after the desktop: the name is looked for until then.
fn publish_x11_primary(display: u32, name: String) {
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt;
    let set = move || -> Result<bool, Box<dyn std::error::Error>> {
        let (conn, screen) = x11rb::rust_connection::RustConnection::connect(Some(&format!(":{display}")))?;
        let root = conn.setup().roots.get(screen).ok_or("no screen")?.root;
        for _ in 0..20 {
            let res = conn.randr_get_screen_resources_current(root)?.reply()?;
            for output in res.outputs {
                let info = conn.randr_get_output_info(output, res.config_timestamp)?.reply()?;
                if info.name == name.as_bytes() {
                    conn.randr_set_output_primary(root, output)?.check()?;
                    return Ok(true);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        Ok(false)
    };
    std::thread::spawn(move || match set() {
        Ok(true) => {}
        Ok(false) => warn!("XWayland does not know the main monitor"),
        Err(err) => warn!(%err, "XWayland: cannot set the main monitor"),
    });
}

fn publish_x11_workarea(display: u32, areas: Vec<Rectangle<i32, Logical>>) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
    use x11rb::wrapper::ConnectionExt as _;
    std::thread::spawn(move || {
        let Ok((conn, screen_num)) = x11rb::rust_connection::RustConnection::connect(Some(&format!(":{display}"))) else {
            return;
        };
        let Some(screen) = conn.setup().roots.get(screen_num) else { return };
        let root = screen.root;
        let gtk_vals: Vec<u32> = areas
            .iter()
            .flat_map(|r| [r.loc.x.max(0) as u32, r.loc.y.max(0) as u32, r.size.w.max(1) as u32, r.size.h.max(1) as u32])
            .collect();
        let net_vals: [u32; 4] = areas
            .first()
            .map(|r| [r.loc.x.max(0) as u32, r.loc.y.max(0) as u32, r.size.w.max(1) as u32, r.size.h.max(1) as u32])
            .unwrap_or([0, 0, 1280, 800]);
        if let Ok(c) = conn.intern_atom(false, b"_GTK_WORKAREAS_D0") {
            if let Ok(reply) = c.reply() {
                let _ = conn.change_property32(
                    PropMode::REPLACE,
                    root,
                    reply.atom,
                    AtomEnum::CARDINAL,
                    &gtk_vals,
                );
            }
        }
        if let Ok(c) = conn.intern_atom(false, b"_NET_WORKAREA") {
            if let Ok(reply) = c.reply() {
                let _ = conn.change_property32(
                    PropMode::REPLACE,
                    root,
                    reply.atom,
                    AtomEnum::CARDINAL,
                    &net_vals,
                );
            }
        }
        let _ = conn.flush();
    });
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Fullscreen on the monitor holding the largest part of `at`, the place the program gave
    /// the window (a game picks its monitor this way), else the monitor it is on.
    fn x11_enter_fullscreen(&mut self, window: X11Surface, at: Rectangle<i32, Logical>, asked_for: bool) {
        let Some(elem) = self.wm_window_for_x11(&window) else { return };
        // Asked for by the program (our guess marks it after this).
        if let Some(e) = self.wm.window_by_id_mut(elem.id()) {
            e.fullscreen_guessed = false;
        }
        let asked = (at.size.w > 4 && at.size.h > 4).then(|| self.output_of_rect(at)).flatten();
        let Some(output) = asked
            .or_else(|| self.wm_output_of_window(&elem))
            .or_else(|| self.space.outputs().next().cloned())
        else {
            return;
        };
        let Some(geometry) = self.space.output_geometry(&output) else { return };
        if asked_for {
            let _ = window.set_fullscreen(true);
        }
        self.wm_place_fullscreen(&elem, &output);
        elem.set_ssd(false);
        self.space.map_element(elem.clone(), geometry.loc, false);
        let _ = window.configure(geometry);
        trace!("X11 fullscreen");
        self.mark_dirty();
    }


    fn x11_leave_fullscreen(&mut self, window: X11Surface) {
        let Some(elem) = self.wm_window_for_x11(&window) else { return };
        let _ = window.set_fullscreen(false);
        elem.set_ssd(!window.is_decorated());
        // Back to where it was: its maximized/snapped place, else its size and place before.
        if let Some((rect, _)) = self.wm_unplace_fullscreen(&elem) {
            crate::shell::x11::request_size(&elem, crate::wm::client_size_for_frame(&elem, rect.size));
        }
        self.sync_x11_windows();
        self.mark_dirty();
    }


    /// The picture an X11 window brings along stands for a program that has no shortcut.
    fn x11_window_picture(&mut self, window: &X11Surface) {
        if let Some(elem) = self.wm_window_for_x11(window) {
            self.x11_window_picture_of(&elem);
        }
    }

    fn x11_window_picture_of(&mut self, elem: &WindowElement) {
        let Some((w, h, rgba)) = elem.0.x11_surface().and_then(|xs| xs.icon(256)) else { return };
        if favor_shell::dock::set_window_picture(&elem.app_id_and_title().0, w, h, rgba) {
            for dock in self.builtin_shell.all_docks_mut() {
                dock.window_picture_came();
            }
            self.mark_dirty();
        }
    }

    /// The keys go to a part of the shell that lies over the windows for a while: the overview, the
    /// window switcher, a field of a panel. The window in use is still the window in use, so an X11
    /// program does not hear of it: a fullscreen game that loses the focus minimizes itself.
    pub(crate) fn shell_takes_keys(&mut self, layer: crate::builtin_shell::ShellLayerId) {
        let Some(keyboard) = self.seat.get_keyboard().filter(|k| !k.is_grabbed()) else { return };
        let target = KeyboardFocusTarget::ShellLayer(layer);
        let window = match keyboard.current_focus() {
            Some(KeyboardFocusTarget::Window(w)) if shell_borrows_keys(Some(&target)) => w.x11_surface().cloned(),
            _ => None,
        };
        if let Some(xs) = &window {
            xs.set_keeps_input_focus(true);
        }
        keyboard.set_focus(self, Some(target), SERIAL_COUNTER.next_serial());
        if let Some(xs) = window {
            xs.set_keeps_input_focus(false);
            self.x11_focus_kept = Some(xs);
        }
    }

    /// The keys go to `target`: the X11 focus left with a window by `shell_takes_keys` ends, unless
    /// the shell still has the keys or another X11 window has just taken it.
    pub(crate) fn x11_focus_goes_to(&mut self, target: Option<&KeyboardFocusTarget>) {
        if shell_borrows_keys(target) {
            return;
        }
        let Some(kept) = self.x11_focus_kept.take() else { return };
        if !matches!(target, Some(KeyboardFocusTarget::Window(w)) if w.x11_surface().is_some()) {
            kept.release_input_focus();
        }
    }

    /// A fullscreen game minimizes itself on losing focus (SDL). With the person now on another
    /// monitor it hides nothing there, so it stays on its own monitor (as Windows does with more
    /// than one screen). Losing focus on its own monitor (Alt+Tab) still minimizes it.
    pub(crate) fn wm_keeps_fullscreen_shown(&self, is_fullscreen: bool, elem: &WindowElement) -> bool {
        if !is_fullscreen {
            return false;
        }
        if self.seat.get_keyboard().is_some_and(|k| shell_borrows_keys(k.current_focus().as_ref())) {
            return true;
        }
        if self.wm.active_window_id == Some(elem.id()) {
            return false;
        }
        let pointer = self.pointer.current_location();
        let Some(here) = self.space.output_under(pointer).next() else { return false };
        self.wm_output_of_window(elem).is_some_and(|own| &own != here)
    }

    /// Fullscreen by our guess (`x11_is_borderless_fullscreen`), not asked for by the program. It is
    /// not told: a game in a frameless window that finds itself fullscreen minimizes itself when it
    /// loses the focus (Counter-Strike 2).
    fn x11_guess_fullscreen(&mut self, window: X11Surface, at: Rectangle<i32, Logical>) {
        let elem = self.wm_window_for_x11(&window);
        self.x11_enter_fullscreen(window, at, false);
        if let Some(e) = elem.and_then(|elem| self.wm.window_by_id_mut(elem.id())) {
            e.fullscreen_guessed = true;
        }
    }

    /// The program's maximize or restore on a window we made fullscreen by guess (a frameless
    /// program that remembered a monitor-sized window, such as Steam): the person wants it as
    /// a normal window, so it leaves fullscreen and is not guessed again. True when it did.
    fn x11_leave_guessed_fullscreen(&mut self, _xwm: XwmId, window: &X11Surface) -> bool {
        let Some(elem) = self.wm_window_for_x11(window) else { return false };
        let Some(e) = self.wm.window_by_id_mut(elem.id()).filter(|e| e.fullscreen_guessed) else {
            return false;
        };
        e.fullscreen_guessed = false;
        e.fullscreen_guess_refused = true;
        if self.x11_fills_monitor(window) {
            self.x11_leave_fullscreen(window.clone());
        }
        true
    }

    /// A frameless X11 window at least as large as an output: a borderless-fullscreen game.
    /// In Smithay, `X11Surface::is_decorated()` is `true` when `_MOTIF_WM_HINTS` sets
    /// `decorations = 0` (client-side decorated / frameless — no WM titlebar).
    fn x11_is_borderless_fullscreen(&self, window: &X11Surface) -> bool {
        self.x11_is_borderless_fullscreen_size(window, window.geometry().size)
    }

    fn x11_is_borderless_fullscreen_size(
        &self,
        window: &X11Surface,
        size: smithay::utils::Size<i32, Logical>,
    ) -> bool {
        if !window.is_decorated() || window.is_override_redirect() || (window.is_maximized() && !self.wm.settings.desktop.tablet_mode) {
            return false;
        }
        if let Some(elem) = self.wm_window_for_x11(window) {
            if self.wm.window_by_id(elem.id()).is_some_and(|e| {
                // Tablet mode maximizes every window itself.
                (e.snap_state == crate::wm::WindowSnapState::Maximized && !self.wm.settings.desktop.tablet_mode)
                    || e.fullscreen_guess_refused
            }) {
                return false;
            }
        }
        let (min, max) = (window.min_size(), window.max_size());
        self.space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .any(|g| is_borderless_fullscreen(size, g.size) && !declares_resizable(min, max, g.size))
    }
}

/// Only a borderless window we guessed was fullscreen leaves fullscreen on a smaller
/// ConfigureRequest; an explicit `_NET_WM_STATE_FULLSCREEN` window stays fullscreen when
/// changing to a lower render resolution.
fn should_unfullscreen_on_configure(
    is_fullscreen: bool,
    fullscreen_guessed: bool,
    has_size: bool,
    is_borderless_size: bool,
) -> bool {
    is_fullscreen && fullscreen_guessed && has_size && !is_borderless_size
}

/// `rect` is the whole monitor `output` (a pixel of slack for rounding).
fn same_place(rect: Rectangle<i32, Logical>, output: Rectangle<i32, Logical>) -> bool {
    let near = |a: i32, b: i32| (a - b).abs() <= 1;
    near(rect.loc.x, output.loc.x) && near(rect.loc.y, output.loc.y) && near(rect.size.w, output.size.w) && near(rect.size.h, output.size.h)
}

/// `size` covers an output of `output` (a pixel of slack for rounding).
fn is_borderless_fullscreen(size: smithay::utils::Size<i32, Logical>, output: smithay::utils::Size<i32, Logical>) -> bool {
    size.w >= output.w - 1 && size.h >= output.h - 1 && output.w > 0 && output.h > 0
}

/// The program says its window may be made clearly smaller than `output` (a minimum size under
/// 90% of it) and larger than that minimum: an application drawing its own frame that
/// remembered a screen-sized window (Steam, Electron programs), not a game's borderless window,
/// whose size is fixed or not given at all.
fn declares_resizable(
    min: Option<smithay::utils::Size<i32, Logical>>,
    max: Option<smithay::utils::Size<i32, Logical>>,
    output: smithay::utils::Size<i32, Logical>,
) -> bool {
    let Some(min) = min.filter(|m| m.w > 0 && m.h > 0) else { return false };
    let smaller = min.w * 10 < output.w * 9 || min.h * 10 < output.h * 9;
    let grows = max.is_none_or(|m| m.w <= 0 || m.h <= 0 || m.w > min.w || m.h > min.h);
    smaller && grows
}

#[cfg(test)]
mod borderless_tests {
    #[test]
    fn screen_sized_frameless_window_is_fullscreen() {
        use smithay::utils::Size;
        assert!(super::is_borderless_fullscreen(Size::from((1920, 1200)), Size::from((1920, 1200))));
        assert!(super::is_borderless_fullscreen(Size::from((1920, 1199)), Size::from((1920, 1200))));
        assert!(!super::is_borderless_fullscreen(Size::from((1920, 1166)), Size::from((1920, 1200))));
        assert!(!super::is_borderless_fullscreen(Size::from((800, 600)), Size::from((1920, 1200))));
    }

    #[test]
    fn a_frameless_program_that_can_be_smaller_is_not_a_borderless_game() {
        use smithay::utils::Size;
        let out = Size::from((1920, 1080));
        // Steam: a minimum size, no maximum.
        assert!(super::declares_resizable(Some(Size::from((1010, 600))), None, out));
        // A game: no size hints, or a fixed size.
        assert!(!super::declares_resizable(None, None, out));
        assert!(!super::declares_resizable(Some(Size::from((1920, 1080))), Some(Size::from((1920, 1080))), out));
        assert!(!super::declares_resizable(Some(Size::from((800, 600))), Some(Size::from((800, 600))), out));
        // A minimum as large as the monitor does not count.
        assert!(!super::declares_resizable(Some(Size::from((1900, 1060))), None, out));
    }

    #[test]
    fn parses_win11_dwm_attr_file() {
        let h = super::parse_win_dwm_attr("1 1 2 -1 -1\n").unwrap();
        assert_eq!(h.dark, Some(true));
        assert_eq!(h.corners, Some(1));
        assert_eq!(h.backdrop, Some(2));

        let unset = super::parse_win_dwm_attr("-1 -1 -1 -1 -1").unwrap();
        assert_eq!(unset.dark, None);
        assert_eq!(unset.corners, None);
        assert_eq!(unset.backdrop, None);
    }

    #[test]
    fn explicit_fullscreen_window_keeps_fullscreen_on_smaller_configure() {
        // Explicit _NET_WM_STATE_FULLSCREEN game switching to 4:3 / lower resolution stays fullscreen.
        assert!(!super::should_unfullscreen_on_configure(true, false, true, false));
        // Borderless-guessed window shrinking to windowed size leaves fullscreen.
        assert!(super::should_unfullscreen_on_configure(true, true, true, false));
        // Borderless-guessed window staying monitor-sized keeps fullscreen.
        assert!(!super::should_unfullscreen_on_configure(true, true, true, true));
    }
}

/// The shell has the keys only for a while and gives them back to the window in use. The desktop
/// itself and the lock screen are places of their own.
fn shell_borrows_keys(focus: Option<&KeyboardFocusTarget>) -> bool {
    use crate::builtin_shell::ShellLayerId;
    matches!(focus, Some(KeyboardFocusTarget::ShellLayer(l)) if !matches!(l, ShellLayerId::Desktop | ShellLayerId::LockScreen))
}

#[cfg(test)]
mod place_tests {
    use super::keeps_its_place;

    #[test]
    fn a_filled_window_keeps_its_size() {
        let given = (1520, 918).into();
        assert!(keeps_its_place(given, (1521, 919).into(), false), "rounding of the program");
        assert!(!keeps_its_place(given, (900, 600).into(), false), "on the desktop it may choose");
        assert!(keeps_its_place(given, (900, 600).into(), true));
        assert!(!keeps_its_place((1, 1).into(), (900, 600).into(), true), "it has no size yet");
    }
}
