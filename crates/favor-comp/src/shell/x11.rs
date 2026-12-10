//! XWayland: X11 programs (WinBox, AppImages, Electron/Qt/GTK apps built for X11, Wine's X11
//! driver) run as ordinary FavorOS windows. Managed X11 windows join the window manager like
//! xdg toplevels (dock, Alt+Tab, snapping, animations); override-redirect windows (menus,
//! tooltips, drop-downs) are drawn above them as they ask.

use std::cell::RefCell;
use std::os::unix::io::OwnedFd;

use smithay::{
    desktop::Window,
    input::pointer::Focus,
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
        xwm::{Reorder, ResizeEdge as X11ResizeEdge, XwmId},
        X11Surface, X11Wm, XwmHandler,
    },
};
use tracing::{trace, warn};

use crate::{focus::KeyboardFocusTarget, state::{Backend, CompositorClipboard, FavorState}};

use super::{ssd::HEADER_BAR_HEIGHT, PointerMoveSurfaceGrab, PointerResizeSurfaceGrab, ResizeEdge, WindowElement};

/// Client size the window manager wants for an X11 window (applied by `sync_x11_windows`).
#[derive(Debug, Default)]
struct PendingSize(RefCell<Option<Size<i32, Logical>>>);

/// Records the client size the WM chose (snap, maximize, restore, resize) for X11 windows;
/// no-op for Wayland windows.
pub fn request_size(window: &WindowElement, size: Size<i32, Logical>) {
    if window.0.x11_surface().is_some() {
        window.user_data().insert_if_missing(PendingSize::default);
        if let Some(p) = window.user_data().get::<PendingSize>() {
            *p.0.borrow_mut() = Some(size);
        }
    }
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
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn wm_window_for_x11(&self, xs: &X11Surface) -> Option<WindowElement> {
        self.wm
            .windows
            .iter()
            .find(|w| w.window.0.x11_surface() == Some(xs))
            .map(|w| w.window.clone())
    }

    /// Tells X11 clients where the window manager put them (position after moves, size after
    /// snapping / maximizing). Cheap when nothing changed; called before every frame.
    pub fn sync_x11_windows(&mut self) {
        for entry in &self.wm.windows {
            let Some(xs) = entry.window.0.x11_surface() else { continue };
            if !xs.alive() || entry.minimized {
                continue;
            }
            let Some(frame_loc) = self.space.element_location(&entry.window) else { continue };
            let loc = frame_loc + header_offset(&entry.window);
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
        }
        self.wm.x11_overrides.retain(|s| s.alive());
    }

    pub fn configure_x11_resize(&mut self, window: &WindowElement, client_size: Size<i32, Logical>) {
        request_size(window, client_size);
        self.sync_x11_windows();
    }

    pub fn move_request_x11(&mut self, window: &X11Surface) {
        let Some(start_data) = self.pointer.grab_start_data() else { return };
        let Some(element) = self.wm_window_for_x11(window) else { return };
        let Some(initial_window_location) = self.space.element_location(&element) else { return };
        let grab = PointerMoveSurfaceGrab { start_data, window: element, initial_window_location, pending_unsnap: false };
        let pointer = self.pointer.clone();
        pointer.set_grab(self, grab, SERIAL_COUNTER.next_serial(), Focus::Clear);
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
                        allow_session_user(display_number);
                    }
                    Err(err) => warn!(?err, "Failed to attach the X11 window manager"),
                }
            }
            XWaylandEvent::Error => {
                warn!("XWayland exited");
                data.xwm = None;
                data.xdisplay = None;
            }
        });
        if let Err(err) = res {
            warn!(?err, "Failed to watch XWayland");
        }
    }
}

impl<BackendData: Backend + 'static> XwmHandler for FavorState<BackendData> {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11 events only arrive while the XWM runs")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) {
        if let Err(err) = window.set_mapped(true) {
            warn!(?err, "X11 map failed");
            return;
        }
        let element = WindowElement(Window::new_x11_window(window.clone()));
        element.set_ssd(!window.is_decorated());
        self.wm_add_window(element);
        self.sync_x11_windows();
        // «Fullscreen windowed» (borderless) games: a frameless window the size of the screen
        // is fullscreen — over the top bar, not pushed below it.
        if self.x11_is_borderless_fullscreen(&window) {
            self.fullscreen_request(xwm, window);
        }
        self.mark_dirty();
    }

    fn property_notify(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        property: smithay::xwayland::xwm::WmWindowProperty,
    ) {
        use smithay::xwayland::xwm::WmWindowProperty as P;
        if matches!(property, P::Title | P::Class) {
            // Taskbar / dock / window switcher show X11 titles like Wayland ones.
            self.sync_foreign_toplevels();
            self.mark_dirty();
        }
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if !self.wm.x11_overrides.contains(&window) {
            self.wm.x11_overrides.push(window);
        }
        self.mark_dirty();
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.wm.x11_overrides.retain(|s| s != &window);
        if let Some(elem) = self.wm_window_for_x11(&window) {
            self.space.unmap_elem(&elem);
            self.wm.windows.retain(|w| w.window != elem);
            self.sync_foreign_toplevels();
            self.sync_shell_wm_state();
        }
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
        self.mark_dirty();
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.wm.x11_overrides.retain(|s| s != &window);
        self.wm_cleanup_dead_windows();
        self.mark_dirty();
    }

    fn configure_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        _x: Option<i32>,
        _y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        // Programs may pick their size; the window manager decides the position.
        let mut geo = window.geometry();
        if let Some(w) = w {
            geo.size.w = w as i32;
        }
        if let Some(h) = h {
            geo.size.h = h as i32;
        }
        let _ = window.configure(geo);
        // A mapped game switching to borderless fullscreen in its settings.
        if !window.is_fullscreen() && window.is_mapped() && self.x11_is_borderless_fullscreen(&window) {
            self.fullscreen_request(xwm, window);
        }
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        if window.is_override_redirect() {
            self.mark_dirty();
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(elem) = self.wm_window_for_x11(&window) {
            let _ = window.set_maximized(true);
            let _ = self.wm_toggle_maximize(elem.id());
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(elem) = self.wm_window_for_x11(&window) {
            let _ = window.set_maximized(false);
            let _ = self.wm_toggle_maximize(elem.id());
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(elem) = self.wm_window_for_x11(&window) else { return };
        let Some(output) = self.space.outputs_for_element(&elem).first().cloned().or_else(|| self.space.outputs().next().cloned()) else {
            return;
        };
        let Some(geometry) = self.space.output_geometry(&output) else { return };
        let _ = window.set_fullscreen(true);
        elem.set_ssd(false);
        let _ = window.configure(geometry);
        output.user_data().insert_if_missing(super::FullscreenSurface::default);
        if let Some(f) = output.user_data().get::<super::FullscreenSurface>() {
            f.set(elem.clone());
        }
        trace!("X11 fullscreen");
        self.mark_dirty();
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let Some(elem) = self.wm_window_for_x11(&window) else { return };
        let _ = window.set_fullscreen(false);
        elem.set_ssd(!window.is_decorated());
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            if let Some(f) = output.user_data().get::<super::FullscreenSurface>() {
                if f.get().is_some_and(|w| w == elem) {
                    f.clear();
                    self.backend_data.reset_buffers(&output);
                }
            }
        }
        self.sync_x11_windows();
        self.mark_dirty();
    }

    fn resize_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32, edges: X11ResizeEdge) {
        let Some(start_data) = self.pointer.grab_start_data() else { return };
        let Some(element) = self.wm_window_for_x11(&window) else { return };
        let Some(loc) = self.space.element_location(&element) else { return };
        let size = smithay::desktop::space::SpaceElement::geometry(&element).size;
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
        let grab = PointerResizeSurfaceGrab {
            start_data,
            window: element,
            edges,
            initial_window_location: loc,
            initial_window_size: size,
            last_window_size: size,
        };
        let pointer = self.pointer.clone();
        pointer.set_grab(self, grab, SERIAL_COUNTER.next_serial(), Focus::Clear);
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
                set_data_device_selection(&self.display_handle, &self.seat, mime_types, CompositorClipboard::default())
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display_handle, &self.seat, mime_types, CompositorClipboard::default())
            }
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
fn allow_session_user(display: u32) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, Family, HostMode};
    let Some((user, ..)) = favor_config::session_account() else { return };
    std::thread::spawn(move || {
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

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// An undecorated X11 window at least as large as an output: a borderless-fullscreen game.
    fn x11_is_borderless_fullscreen(&self, window: &X11Surface) -> bool {
        if window.is_decorated() || window.is_override_redirect() {
            return false;
        }
        let size = window.geometry().size;
        self.space.outputs().filter_map(|o| self.space.output_geometry(o)).any(|g| is_borderless_fullscreen(size, g.size))
    }
}

/// `size` covers an output of `output` (a pixel of slack for rounding).
fn is_borderless_fullscreen(size: smithay::utils::Size<i32, Logical>, output: smithay::utils::Size<i32, Logical>) -> bool {
    size.w >= output.w - 1 && size.h >= output.h - 1 && output.w > 0 && output.h > 0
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
}
