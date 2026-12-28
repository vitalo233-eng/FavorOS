use std::borrow::Cow;

pub use smithay::xwayland::X11Surface;
use smithay::{
    backend::input::KeyState,
    desktop::{LayerSurface, PopupKind},
    input::{
        keyboard::{KeyboardTarget, KeysymHandle, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, MotionEvent, PointerTarget, RelativeMotionEvent},
        Seat,
    },
    reexports::wayland_server::{backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{IsAlive, Serial},
    wayland::seat::WaylandFocus,
};
use smithay::{
    backend::input::ButtonState,
    desktop::{Window, WindowSurface},
    input::{
        pointer::{
            CursorImageStatus, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
            GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
            GestureSwipeEndEvent, GestureSwipeUpdateEvent,
        },
        touch::TouchTarget,
    },
    wayland::session_lock::LockSurface,
};

use crate::{
    builtin_shell::ShellLayerId,
    shell::{Ssd, WindowElement},
    state::{Backend, FavorState},
};

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum KeyboardFocusTarget {
    Window(Window),
    LayerSurface(LayerSurface),
    Popup(PopupKind),
    LockSurface(LockSurface),
    ShellLayer(ShellLayerId),
}

impl IsAlive for KeyboardFocusTarget {
    #[inline]
    fn alive(&self) -> bool {
        match self {
            KeyboardFocusTarget::Window(w) => w.alive(),
            KeyboardFocusTarget::LayerSurface(l) => l.alive(),
            KeyboardFocusTarget::Popup(p) => p.alive(),
            KeyboardFocusTarget::LockSurface(s) => s.alive(),
            KeyboardFocusTarget::ShellLayer(_) => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PointerFocusTarget {
    WlSurface(WlSurface),
    X11Surface(X11Surface),
    Ssd(Ssd),
    ShellLayer(ShellLayerId),
}

impl IsAlive for PointerFocusTarget {
    #[inline]
    fn alive(&self) -> bool {
        match self {
            PointerFocusTarget::WlSurface(w) => w.alive(),
            PointerFocusTarget::X11Surface(w) => w.alive(),
            PointerFocusTarget::Ssd(x) => x.alive(),
            PointerFocusTarget::ShellLayer(_) => true,
        }
    }
}

impl<BackendData: Backend + 'static> PointerTarget<FavorState<BackendData>> for PointerFocusTarget {
    fn enter(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &MotionEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::enter(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::enter(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::enter(w, seat, data, event),
            PointerFocusTarget::ShellLayer(layer) => {
                data.cursor_status = CursorImageStatus::default_named();
                data.shell_pointer_motion(*layer, event.location);
            }
        }
    }
    fn motion(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &MotionEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::motion(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::motion(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::motion(w, seat, data, event),
            PointerFocusTarget::ShellLayer(layer) => {
                data.shell_pointer_motion(*layer, event.location);
            }
        }
    }
    fn relative_motion(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &RelativeMotionEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::relative_motion(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::relative_motion(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::relative_motion(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn button(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &ButtonEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::button(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::button(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::button(w, seat, data, event),
            PointerFocusTarget::ShellLayer(layer) => {
                data.shell_pointer_button(
                    *layer,
                    event.button,
                    event.state == ButtonState::Pressed,
                );
            }
        }
    }
    fn axis(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        frame: AxisFrame,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::axis(w, seat, data, frame),
            PointerFocusTarget::X11Surface(w) => PointerTarget::axis(w, seat, data, frame),
            PointerFocusTarget::Ssd(w) => PointerTarget::axis(w, seat, data, frame),
            PointerFocusTarget::ShellLayer(layer) => {
                let dx = -frame.axis.0 as f32;
                let dy = -frame.axis.1 as f32;
                if matches!(layer, crate::builtin_shell::ShellLayerId::Dock | crate::builtin_shell::ShellLayerId::SideDock(_)) && data.scroll_dock(*layer, &frame) {
                    return;
                }
                if dx != 0.0 || dy != 0.0 {
                    data.shell_pointer_scroll(*layer, dx, dy);
                }
            }
        }
    }
    fn frame(&self, seat: &Seat<FavorState<BackendData>>, data: &mut FavorState<BackendData>) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::frame(w, seat, data),
            PointerFocusTarget::X11Surface(w) => PointerTarget::frame(w, seat, data),
            PointerFocusTarget::Ssd(w) => PointerTarget::frame(w, seat, data),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn leave(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        serial: Serial,
        time: u32,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::leave(w, seat, data, serial, time),
            PointerFocusTarget::X11Surface(w) => PointerTarget::leave(w, seat, data, serial, time),
            PointerFocusTarget::Ssd(w) => PointerTarget::leave(w, seat, data, serial, time),
            PointerFocusTarget::ShellLayer(layer) => {
                data.shell_pointer_leave(*layer);
            }
        }
    }
    fn gesture_swipe_begin(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &GestureSwipeBeginEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::gesture_swipe_begin(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::gesture_swipe_begin(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::gesture_swipe_begin(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn gesture_swipe_update(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &GestureSwipeUpdateEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::gesture_swipe_update(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::gesture_swipe_update(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::gesture_swipe_update(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn gesture_swipe_end(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &GestureSwipeEndEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::gesture_swipe_end(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::gesture_swipe_end(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::gesture_swipe_end(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn gesture_pinch_begin(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &GesturePinchBeginEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::gesture_pinch_begin(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::gesture_pinch_begin(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::gesture_pinch_begin(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn gesture_pinch_update(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &GesturePinchUpdateEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::gesture_pinch_update(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::gesture_pinch_update(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::gesture_pinch_update(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn gesture_pinch_end(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &GesturePinchEndEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::gesture_pinch_end(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::gesture_pinch_end(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::gesture_pinch_end(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn gesture_hold_begin(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &GestureHoldBeginEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::gesture_hold_begin(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::gesture_hold_begin(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::gesture_hold_begin(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
    fn gesture_hold_end(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &GestureHoldEndEvent,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => PointerTarget::gesture_hold_end(w, seat, data, event),
            PointerFocusTarget::X11Surface(w) => PointerTarget::gesture_hold_end(w, seat, data, event),
            PointerFocusTarget::Ssd(w) => PointerTarget::gesture_hold_end(w, seat, data, event),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
}

impl<BackendData: Backend + 'static> KeyboardTarget<FavorState<BackendData>> for KeyboardFocusTarget {
    fn enter(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        match self {
            KeyboardFocusTarget::Window(w) => match w.underlying_surface() {
                WindowSurface::Wayland(w) => KeyboardTarget::enter(w.wl_surface(), seat, data, keys, serial),
                WindowSurface::X11(s) => KeyboardTarget::enter(s, seat, data, keys, serial),
            },
            KeyboardFocusTarget::LayerSurface(l) => {
                KeyboardTarget::enter(l.wl_surface(), seat, data, keys, serial)
            }
            KeyboardFocusTarget::Popup(p) => KeyboardTarget::enter(p.wl_surface(), seat, data, keys, serial),
            KeyboardFocusTarget::LockSurface(s) => {
                KeyboardTarget::enter(s.wl_surface(), seat, data, keys, serial)
            }
            KeyboardFocusTarget::ShellLayer(_) => {}
        }
    }
    fn leave(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        serial: Serial,
    ) {
        // The seat does not report the keys going nowhere: looked at once they have settled.
        if data.x11_focus_kept.is_some() {
            data.handle.insert_idle(|data| {
                let now = data.seat.get_keyboard().and_then(|k| k.current_focus());
                data.x11_focus_goes_to(now.as_ref());
            });
        }
        match self {
            KeyboardFocusTarget::Window(w) => match w.underlying_surface() {
                WindowSurface::Wayland(w) => KeyboardTarget::leave(w.wl_surface(), seat, data, serial),
                WindowSurface::X11(s) => KeyboardTarget::leave(s, seat, data, serial),
            },
            KeyboardFocusTarget::LayerSurface(l) => KeyboardTarget::leave(l.wl_surface(), seat, data, serial),
            KeyboardFocusTarget::Popup(p) => KeyboardTarget::leave(p.wl_surface(), seat, data, serial),
            KeyboardFocusTarget::LockSurface(s) => KeyboardTarget::leave(s.wl_surface(), seat, data, serial),
            KeyboardFocusTarget::ShellLayer(crate::builtin_shell::ShellLayerId::Banner) => data.banner_keys_left(),
            KeyboardFocusTarget::ShellLayer(crate::builtin_shell::ShellLayerId::CalendarPopover) => data.calendar_keys_left(),
            KeyboardFocusTarget::ShellLayer(_) => {}
        }
    }
    fn key(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: u32,
    ) {
        match self {
            KeyboardFocusTarget::Window(w) => match w.underlying_surface() {
                WindowSurface::Wayland(w) => {
                    KeyboardTarget::key(w.wl_surface(), seat, data, key, state, serial, time)
                }
                WindowSurface::X11(s) => KeyboardTarget::key(s, seat, data, key, state, serial, time),
            },
            KeyboardFocusTarget::LayerSurface(l) => {
                KeyboardTarget::key(l.wl_surface(), seat, data, key, state, serial, time)
            }
            KeyboardFocusTarget::Popup(p) => {
                KeyboardTarget::key(p.wl_surface(), seat, data, key, state, serial, time)
            }
            KeyboardFocusTarget::LockSurface(s) => {
                KeyboardTarget::key(s.wl_surface(), seat, data, key, state, serial, time)
            }
            KeyboardFocusTarget::ShellLayer(layer) => {
                let sym = key.modified_sym();
                let utf8 = ::xkbcommon::xkb::keysym_to_utf8(sym);
                let text = (!utf8.is_empty()).then_some(utf8.as_str());
                let mods = data.builtin_shell.shell_modifiers();
                data.shell_key(
                    *layer,
                    sym.raw(),
                    text,
                    state == KeyState::Pressed,
                    mods.ctrl,
                    mods.alt,
                    mods.logo,
                );
            }
        }
    }
    fn modifiers(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        match self {
            KeyboardFocusTarget::Window(w) => match w.underlying_surface() {
                WindowSurface::Wayland(w) => {
                    KeyboardTarget::modifiers(w.wl_surface(), seat, data, modifiers, serial)
                }
                WindowSurface::X11(s) => KeyboardTarget::modifiers(s, seat, data, modifiers, serial),
            },
            KeyboardFocusTarget::LayerSurface(l) => {
                KeyboardTarget::modifiers(l.wl_surface(), seat, data, modifiers, serial)
            }
            KeyboardFocusTarget::Popup(p) => {
                KeyboardTarget::modifiers(p.wl_surface(), seat, data, modifiers, serial)
            }
            KeyboardFocusTarget::LockSurface(s) => {
                KeyboardTarget::modifiers(s.wl_surface(), seat, data, modifiers, serial)
            }
            KeyboardFocusTarget::ShellLayer(_) => {
                data.builtin_shell.set_shell_modifiers(modifiers);
            }
        }
    }
}

impl<BackendData: Backend + 'static> TouchTarget<FavorState<BackendData>> for PointerFocusTarget {
    fn down(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &smithay::input::touch::DownEvent,
        seq: Serial,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => TouchTarget::down(w, seat, data, event, seq),
            PointerFocusTarget::X11Surface(w) => TouchTarget::down(w, seat, data, event, seq),
            PointerFocusTarget::Ssd(w) => TouchTarget::down(w, seat, data, event, seq),
            PointerFocusTarget::ShellLayer(layer) => {
                data.shell_pointer_motion(*layer, event.location);
                data.shell_pointer_button(*layer, 0x110, true);
            }
        }
    }

    fn up(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &smithay::input::touch::UpEvent,
        seq: Serial,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => TouchTarget::up(w, seat, data, event, seq),
            PointerFocusTarget::X11Surface(w) => TouchTarget::up(w, seat, data, event, seq),
            PointerFocusTarget::Ssd(w) => TouchTarget::up(w, seat, data, event, seq),
            PointerFocusTarget::ShellLayer(layer) => {
                data.shell_pointer_button(*layer, 0x110, false);
                data.shell_pointer_leave(*layer);
            }
        }
    }

    fn motion(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &smithay::input::touch::MotionEvent,
        seq: Serial,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => TouchTarget::motion(w, seat, data, event, seq),
            PointerFocusTarget::X11Surface(w) => TouchTarget::motion(w, seat, data, event, seq),
            PointerFocusTarget::Ssd(w) => TouchTarget::motion(w, seat, data, event, seq),
            PointerFocusTarget::ShellLayer(layer) => {
                data.shell_pointer_motion(*layer, event.location);
            }
        }
    }

    fn frame(&self, seat: &Seat<FavorState<BackendData>>, data: &mut FavorState<BackendData>, seq: Serial) {
        match self {
            PointerFocusTarget::WlSurface(w) => TouchTarget::frame(w, seat, data, seq),
            PointerFocusTarget::X11Surface(w) => TouchTarget::frame(w, seat, data, seq),
            PointerFocusTarget::Ssd(w) => TouchTarget::frame(w, seat, data, seq),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }

    fn cancel(&self, seat: &Seat<FavorState<BackendData>>, data: &mut FavorState<BackendData>, seq: Serial) {
        match self {
            PointerFocusTarget::WlSurface(w) => TouchTarget::cancel(w, seat, data, seq),
            PointerFocusTarget::X11Surface(w) => TouchTarget::cancel(w, seat, data, seq),
            PointerFocusTarget::Ssd(w) => TouchTarget::cancel(w, seat, data, seq),
            PointerFocusTarget::ShellLayer(layer) => {
                // Left first, so that the release presses nothing.
                data.shell_pointer_leave(*layer);
                data.shell_pointer_button(*layer, 0x110, false);
            }
        }
    }

    fn shape(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &smithay::input::touch::ShapeEvent,
        seq: Serial,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => TouchTarget::shape(w, seat, data, event, seq),
            PointerFocusTarget::X11Surface(w) => TouchTarget::shape(w, seat, data, event, seq),
            PointerFocusTarget::Ssd(w) => TouchTarget::shape(w, seat, data, event, seq),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }

    fn orientation(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &smithay::input::touch::OrientationEvent,
        seq: Serial,
    ) {
        match self {
            PointerFocusTarget::WlSurface(w) => TouchTarget::orientation(w, seat, data, event, seq),
            PointerFocusTarget::X11Surface(w) => TouchTarget::orientation(w, seat, data, event, seq),
            PointerFocusTarget::Ssd(w) => TouchTarget::orientation(w, seat, data, event, seq),
            PointerFocusTarget::ShellLayer(_) => {}
        }
    }
}

impl WaylandFocus for PointerFocusTarget {
    #[inline]
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            PointerFocusTarget::WlSurface(w) => w.wl_surface(),
            PointerFocusTarget::X11Surface(w) => w.wl_surface().map(Cow::Owned),
            PointerFocusTarget::Ssd(_) | PointerFocusTarget::ShellLayer(_) => None,
        }
    }
    #[inline]
    fn same_client_as(&self, object_id: &ObjectId) -> bool {
        match self {
            PointerFocusTarget::WlSurface(w) => w.same_client_as(object_id),
            PointerFocusTarget::X11Surface(w) => w.same_client_as(object_id),
            PointerFocusTarget::Ssd(w) => w
                .wl_surface()
                .map(|surface| surface.same_client_as(object_id))
                .unwrap_or(false),
            PointerFocusTarget::ShellLayer(_) => false,
        }
    }
}

impl WaylandFocus for KeyboardFocusTarget {
    #[inline]
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            KeyboardFocusTarget::Window(w) => w.wl_surface(),
            KeyboardFocusTarget::LayerSurface(l) => Some(Cow::Borrowed(l.wl_surface())),
            KeyboardFocusTarget::Popup(p) => Some(Cow::Borrowed(p.wl_surface())),
            KeyboardFocusTarget::LockSurface(s) => Some(Cow::Borrowed(s.wl_surface())),
            KeyboardFocusTarget::ShellLayer(_) => None,
        }
    }
}

impl From<WlSurface> for PointerFocusTarget {
    #[inline]
    fn from(value: WlSurface) -> Self {
        PointerFocusTarget::WlSurface(value)
    }
}

impl From<&WlSurface> for PointerFocusTarget {
    #[inline]
    fn from(value: &WlSurface) -> Self {
        PointerFocusTarget::from(value.clone())
    }
}

impl From<PopupKind> for PointerFocusTarget {
    #[inline]
    fn from(value: PopupKind) -> Self {
        PointerFocusTarget::from(value.wl_surface())
    }
}

impl From<WindowElement> for KeyboardFocusTarget {
    #[inline]
    fn from(w: WindowElement) -> Self {
        KeyboardFocusTarget::Window(w.0.clone())
    }
}

impl From<LayerSurface> for KeyboardFocusTarget {
    #[inline]
    fn from(l: LayerSurface) -> Self {
        KeyboardFocusTarget::LayerSurface(l)
    }
}

impl From<PopupKind> for KeyboardFocusTarget {
    #[inline]
    fn from(p: PopupKind) -> Self {
        KeyboardFocusTarget::Popup(p)
    }
}

impl From<KeyboardFocusTarget> for PointerFocusTarget {
    #[inline]
    fn from(value: KeyboardFocusTarget) -> Self {
        match value {
            KeyboardFocusTarget::Window(w) => match w.underlying_surface() {
                WindowSurface::Wayland(w) => PointerFocusTarget::from(w.wl_surface()),
                WindowSurface::X11(s) => PointerFocusTarget::X11Surface(s.clone()),
            },
            KeyboardFocusTarget::LayerSurface(surface) => PointerFocusTarget::from(surface.wl_surface()),
            KeyboardFocusTarget::Popup(popup) => PointerFocusTarget::from(popup.wl_surface()),
            KeyboardFocusTarget::LockSurface(surface) => PointerFocusTarget::from(surface.wl_surface()),
            KeyboardFocusTarget::ShellLayer(layer) => PointerFocusTarget::ShellLayer(layer),
        }
    }
}
