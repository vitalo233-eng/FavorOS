//! Small protocols: the bell of terminals, a pointer moved by a program, the keyboard grab of X11
//! programs, and dialogs of the portal that belong to a window of a program.

use smithay::{
    input::{keyboard::KeyboardHandle, Seat},
    reexports::{
        wayland_protocols::{
            wp::pointer_warp::v1::server::wp_pointer_warp_v1::{self, WpPointerWarpV1},
            xwayland::keyboard_grab::zv1::server::zwp_xwayland_keyboard_grab_v1::ZwpXwaylandKeyboardGrabV1,
        },
        wayland_server::{protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource},
    },
    utils::{Point, SERIAL_COUNTER},
    wayland::{
        compositor::with_states,
        seat::WaylandFocus,
        xdg_system_bell::{XdgSystemBellHandler, XdgSystemBellState},
        xwayland_keyboard_grab::{XWaylandKeyboardGrab, XWaylandKeyboardGrabHandler, XWaylandKeyboardGrabState},
    },
};
use std::time::{Duration, Instant};

use crate::{
    focus::KeyboardFocusTarget,
    state::{Backend, FavorState},
};

#[derive(Debug, Default)]
pub struct SmallProtocols {
    rang: Option<Instant>,
    /// An X11 program (a virtual machine, a remote desktop) has the whole keyboard.
    x11_keyboard: Option<(ZwpXwaylandKeyboardGrabV1, WlSurface)>,
    /// Dialogs of the portal on their way: the process and the window it belongs to.
    dialogs: Vec<(u32, u64)>,
}

pub fn init<BackendData: Backend + 'static>(dh: &DisplayHandle) {
    XdgSystemBellState::new::<FavorState<BackendData>>(dh);
    XWaylandKeyboardGrabState::new::<FavorState<BackendData>>(dh);
    dh.create_global::<FavorState<BackendData>, WpPointerWarpV1, _>(1, ());
}

impl<BackendData: Backend + 'static> XdgSystemBellHandler for FavorState<BackendData> {
    /// A held key may ring dozens of times a second: once in a while is enough.
    fn ring(&mut self, _surface: Option<WlSurface>) {
        if self.small.rang.is_some_and(|t| t.elapsed() < Duration::from_millis(250)) || self.is_session_locked() {
            return;
        }
        self.small.rang = Some(Instant::now());
        favor_config::sound::play(favor_config::sound::event::BELL);
    }
}
smithay::delegate_xdg_system_bell!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend + 'static> XWaylandKeyboardGrabHandler for FavorState<BackendData> {
    fn grab(&mut self, surface: WlSurface, seat: Seat<Self>, grab: XWaylandKeyboardGrab<Self>) {
        // Only the window in use: another one may not take the keys away from it.
        let in_use = self.wm.active_window_id.is_some() && self.window_for_surface(&surface).map(|w| w.id()) == self.wm.active_window_id;
        let Some(keyboard) = seat.get_keyboard().filter(|k| in_use && !k.is_grabbed()) else { return };
        self.small.x11_keyboard = Some((grab.grab().clone(), surface));
        keyboard.set_grab(self, grab, SERIAL_COUNTER.next_serial());
    }

    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<KeyboardFocusTarget> {
        self.window_for_surface(surface).map(|w| KeyboardFocusTarget::Window(w.0))
    }
}
smithay::delegate_xwayland_keyboard_grab!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Whether an X11 program has the whole keyboard, our shortcuts included. Ends the grab when
    /// its window is not in use any more.
    pub(crate) fn x11_has_keyboard(&mut self, keyboard: &KeyboardHandle<Self>) -> bool {
        let Some((grab, surface)) = self.small.x11_keyboard.clone() else { return false };
        let window = self.window_for_surface(&surface).map(|w| w.id());
        if grab.is_alive() && window.is_some() && window == self.wm.active_window_id && !self.is_session_locked() {
            return true;
        }
        self.small.x11_keyboard = None;
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        false
    }

    /// The portal opened a dialog (`pid`) for a window of a program: `wayland:HANDLE`, `x11:HEX`.
    pub fn dialog_of_program(&mut self, pid: u32, parent: &str) {
        let window = if let Some(handle) = parent.strip_prefix("wayland:") {
            self.xdg_foreign_state.exported_surface(handle).and_then(|s| self.window_for_surface(&s)).map(|w| w.id())
        } else {
            let xid = parent.strip_prefix("x11:").and_then(|x| u32::from_str_radix(x.trim_start_matches("0x"), 16).ok());
            self.wm.windows.iter().find(|w| w.window.0.x11_surface().is_some_and(|x| Some(x.window_id()) == xid)).map(|w| w.id)
        };
        let Some(window) = window else { return };
        self.small.dialogs.retain(|(p, _)| *p != pid && std::path::Path::new(&format!("/proc/{p}")).exists());
        self.small.dialogs.push((pid, window));
    }

    /// The first window of such a dialog.
    pub(crate) fn take_dialog_of(&mut self, pid: u32) -> Option<u64> {
        let i = self.small.dialogs.iter().position(|(p, _)| *p == pid)?;
        let (_, window) = self.small.dialogs.remove(i);
        self.wm.window_by_id(window).map(|w| w.id)
    }
}

impl<BackendData: Backend + 'static> GlobalDispatch<WpPointerWarpV1, ()> for FavorState<BackendData> {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpPointerWarpV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl<BackendData: Backend + 'static> Dispatch<WpPointerWarpV1, ()> for FavorState<BackendData> {
    fn request(
        state: &mut Self,
        _client: &Client,
        _warp: &WpPointerWarpV1,
        request: wp_pointer_warp_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let wp_pointer_warp_v1::Request::WarpPointer { surface, x, y, serial, .. } = request else { return };
        let pointer = state.pointer.clone();
        // Only within the surface the pointer is on, by the program that knows it is there.
        if pointer.last_enter().map(u32::from) != Some(serial) || state.is_session_locked() {
            return;
        }
        let here = pointer.current_location();
        let Some((target, origin)) = state.surface_under(here) else { return };
        if target.wl_surface().as_deref() != Some(&surface) {
            return;
        }
        let size = with_states(&surface, |s| {
            let data = s.data_map.get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()?;
            data.lock().ok()?.surface_size()
        });
        if !size.is_some_and(|s| x >= 0.0 && y >= 0.0 && x < f64::from(s.w) && y < f64::from(s.h)) {
            return;
        }
        pointer.set_location(origin + Point::from((x, y)));
        state.schedule_pointer_focus_refresh();
        state.mark_dirty();
    }
}
