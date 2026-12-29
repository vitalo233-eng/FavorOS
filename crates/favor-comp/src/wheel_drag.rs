//! Settings → Mouse → "Wheel click". Scrolling as in Windows: the wheel is held and the mouse is
//! pulled where the page should go, the further the faster. A short click still reaches the
//! program: it opens a link in a new tab and closes one. In the other two modes a click pastes
//! what was selected with the mouse, or the clipboard.

use std::time::{Duration, Instant};

use favor_config::MiddleClick;
use smithay::backend::input::{Axis, AxisSource, ButtonState};
use smithay::backend::renderer::element::Id;
use smithay::input::pointer::{AxisFrame, ButtonEvent, CursorIcon, MotionEvent};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::pointer_constraints::with_pointer_constraint;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::{current_data_device_selection_userdata, request_data_device_client_selection};
use smithay::wayland::selection::primary_selection::{clear_primary_selection, set_primary_selection};
use smithay::wayland::selection::SelectionTarget;

use crate::focus::PointerFocusTarget;
use crate::state::{Backend, CompositorClipboard, FavorState};

pub const BTN_MIDDLE: u32 = 0x112;
/// The mouse may tremble this far around the press.
const REST: f64 = 12.0;
/// Held this long without moving, the mark appears.
const HOLD: Duration = Duration::from_millis(180);
const FADE: f32 = 0.14;
const TICK: Duration = Duration::from_millis(8);

#[derive(Debug)]
pub struct WheelDrag {
    /// Where the wheel was pressed: the mark stands and the page scrolls there.
    pub origin: Point<f64, Logical>,
    /// Where the pointer is.
    pub at: Point<f64, Logical>,
    pub id: Id,
    pressed: Instant,
    last: Instant,
    shown: Option<Instant>,
    ended: Option<Instant>,
    moved: bool,
}

impl WheelDrag {
    fn new(at: Point<f64, Logical>) -> Self {
        let now = Instant::now();
        Self { origin: at, at, id: Id::new(), pressed: now, last: now, shown: None, ended: None, moved: false }
    }

    pub fn holds_pointer(&self) -> bool {
        self.ended.is_none()
    }

    /// How much of the mark is there: 0 to 1.
    pub fn visible(&self, animate: bool) -> f32 {
        let part = |since: Instant| if animate { (since.elapsed().as_secs_f32() / FADE).min(1.0) } else { 1.0 };
        let shown = self.shown.map_or(0.0, |t| 1.0 - (1.0 - part(t)).powi(3));
        shown * self.ended.map_or(1.0, |t| 1.0 - part(t))
    }

    /// Up, right, down, left: where the page goes now.
    pub fn directions(&self) -> [bool; 4] {
        let (x, y) = speed(self.at - self.origin);
        [y < 0.0, x > 0.0, y > 0.0, x < 0.0]
    }
}

/// Scrolling in pixels a second for a pull of `d`. A pull mostly along one axis moves only along it.
fn speed(d: Point<f64, Logical>) -> (f64, f64) {
    let (ax, ay) = (d.x.abs(), d.y.abs());
    let one = |v: f64, other: f64| {
        let pull = v.abs() - REST;
        if pull <= 0.0 || v.abs() < other * 0.45 {
            0.0
        } else {
            (5.0 * pull.powf(1.18)).min(12_000.0).copysign(v)
        }
    };
    (one(d.x, ay), one(d.y, ax))
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Where the pointer is drawn: during the pull it leaves the place that scrolls.
    pub fn drawn_pointer_location(&self) -> Point<f64, Logical> {
        self.wm.wheel_drag.as_ref().filter(|w| w.holds_pointer()).map_or_else(|| self.pointer.current_location(), |w| w.at)
    }

    fn wheel_drag_may_start(&self, at: Point<f64, Logical>) -> bool {
        let shell = &self.builtin_shell;
        if self.wm.settings.pointer.middle_click != MiddleClick::Scroll
            || crate::release_intro::is_active()
            || self.is_session_locked()
            || self.is_calibrating_pen()
            || shell.is_power_menu_open()
            || shell.is_screenshot_ui_open()
            || shell.is_overview_open()
            || shell.is_switcher_open()
            || shell.is_context_menu_open()
            || shell.is_radial_menu_open()
            || self.wm.region_select.is_some()
            || self.pointer.is_grabbed()
        {
            return false;
        }
        // The contents of a window, not a title bar or a panel over it.
        let Some((PointerFocusTarget::WlSurface(_) | PointerFocusTarget::X11Surface(_), _)) = self.surface_under(at) else { return false };
        let Some((_, window)) = self.wm_window_under(at) else { return false };
        // A game that takes the mouse for itself uses the wheel its own way.
        let Some(surface) = window.0.wl_surface() else { return false };
        !with_pointer_constraint(&surface, &self.pointer, |c| c.is_some())
    }

    /// `true`: the button is dealt with here.
    pub(crate) fn wheel_drag_button(&mut self, button: u32, pressed: bool, time: u32) -> bool {
        let at = self.pointer.current_location();
        if button != BTN_MIDDLE {
            if pressed {
                self.end_wheel_drag(time);
            }
            return false;
        }
        if !pressed {
            let Some(moved) = self.wm.wheel_drag.as_ref().filter(|w| w.holds_pointer()).map(|w| w.moved || w.shown.is_some()) else { return false };
            self.end_wheel_drag(time);
            if !moved {
                let pointer = self.pointer.clone();
                for state in [ButtonState::Pressed, ButtonState::Released] {
                    pointer.button(self, &ButtonEvent { button, state, serial: SERIAL_COUNTER.next_serial(), time });
                    pointer.frame(self);
                }
            }
            return true;
        }
        if !self.wheel_drag_may_start(at) {
            return false;
        }
        let running = self.wm.wheel_drag.replace(WheelDrag::new(at)).is_some();
        self.update_keyboard_focus(at, SERIAL_COUNTER.next_serial());
        if !running {
            let timer = Timer::from_duration(TICK);
            if self.handle.insert_source(timer, |_, _, data| data.wheel_drag_tick()).is_err() {
                self.wm.wheel_drag = None;
                return false;
            }
        }
        true
    }

    /// The mouse moved by `delta`; `true`: the pointer of programs stays where it is.
    pub(crate) fn wheel_drag_motion(&mut self, to: impl FnOnce(Point<f64, Logical>) -> Point<f64, Logical>) -> bool {
        let Some(at) = self.wm.wheel_drag.as_ref().filter(|w| w.holds_pointer()).map(|w| w.at) else { return false };
        let at = self.clamp_coords(to(at));
        if let Some(w) = self.wm.wheel_drag.as_mut() {
            w.at = at;
            let d = w.at - w.origin;
            if !w.moved && d.x.hypot(d.y) > REST {
                w.moved = true;
                w.shown.get_or_insert_with(Instant::now);
            }
            if w.moved {
                self.wm.cursor_override = Some(CursorIcon::AllScroll);
            }
        }
        self.mark_dirty();
        true
    }

    pub(crate) fn end_wheel_drag(&mut self, time: u32) {
        let Some(w) = self.wm.wheel_drag.as_mut().filter(|w| w.ended.is_none()) else { return };
        w.ended = Some(Instant::now());
        let (at, moved) = (w.at, w.at != w.origin);
        self.wm.cursor_override = None;
        if moved {
            // Programs hear of the pointer again where it is now.
            let under = self.surface_under(at);
            let pointer = self.pointer.clone();
            pointer.motion(self, under, &MotionEvent { location: at, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
        }
        self.mark_dirty();
    }

    fn wheel_drag_tick(&mut self) -> TimeoutAction {
        let factor = self.wm.settings.pointer.mouse_scroll_speed.clamp(0.25, 4.0);
        // Locked or switched off meanwhile: nothing scrolls behind the lock screen.
        if self.is_session_locked() || self.wm.settings.pointer.middle_click != MiddleClick::Scroll {
            self.end_wheel_drag(self.clock.now().as_millis());
        }
        let Some(w) = self.wm.wheel_drag.as_mut() else { return TimeoutAction::Drop };
        if let Some(t) = w.ended {
            let over = t.elapsed().as_secs_f32() > FADE;
            if over {
                self.wm.wheel_drag = None;
            }
            self.mark_dirty();
            return if over { TimeoutAction::Drop } else { TimeoutAction::ToDuration(TICK) };
        }
        let dt = w.last.elapsed().as_secs_f64().min(0.05);
        w.last = Instant::now();
        if w.shown.is_none() && w.pressed.elapsed() > HOLD {
            w.shown = Some(Instant::now());
        }
        let appearing = w.shown.is_some_and(|t| t.elapsed().as_secs_f32() < FADE + 0.05);
        let (x, y) = speed(w.at - w.origin);
        if appearing {
            self.mark_dirty();
        }
        if x != 0.0 || y != 0.0 {
            let mut frame = AxisFrame::new(self.clock.now().as_millis()).source(AxisSource::Continuous);
            if x != 0.0 {
                frame = frame.value(Axis::Horizontal, x * dt * factor);
            }
            if y != 0.0 {
                frame = frame.value(Axis::Vertical, y * dt * factor);
            }
            let pointer = self.pointer.clone();
            pointer.axis(self, frame);
            pointer.frame(self);
        }
        TimeoutAction::ToDuration(TICK)
    }

    /// What a wheel click pastes follows the setting. Programs paste the "primary selection" on
    /// their own, so that is where the clipboard or nothing goes.
    pub(crate) fn sync_middle_paste(&mut self) {
        // From inside a request of a program: its answer comes first.
        self.handle.insert_idle(|state| state.sync_middle_paste_now());
    }

    fn sync_middle_paste_now(&mut self) {
        let mode = self.wm.settings.pointer.middle_click;
        let mimes = match mode {
            MiddleClick::PasteSelected => {
                if std::mem::take(&mut self.middle_paste_ours) {
                    clear_primary_selection(&self.display_handle, &self.seat);
                }
                return;
            }
            MiddleClick::PasteClipboard => self.builtin_shell.clipboard_mimes().to_vec(),
            MiddleClick::Scroll => Vec::new(),
        };
        self.middle_paste_ours = true;
        if let Some(xwm) = self.xwm.as_mut() {
            let _ = xwm.new_selection(SelectionTarget::Primary, Some(mimes.clone()));
        }
        if mimes.is_empty() {
            clear_primary_selection(&self.display_handle, &self.seat);
        } else {
            set_primary_selection(&self.display_handle, &self.seat, mimes, CompositorClipboard { clipboard: true, ..Default::default() });
        }
    }

    /// The clipboard for somebody who asks for the primary selection.
    pub(crate) fn send_clipboard(&mut self, mime: String, fd: std::os::fd::OwnedFd) {
        let owned = current_data_device_selection_userdata(&self.seat).map(|d| d.clone());
        match owned {
            Some(d) if !d.is_empty() => {
                let _ = crate::state::serve_compositor_clipboard(&d, &mime, fd);
            }
            Some(_) => {
                if let Some(xwm) = self.xwm.as_mut() {
                    if let Err(err) = xwm.send_selection(SelectionTarget::Clipboard, mime, fd, self.handle.clone()) {
                        tracing::debug!(?err, "The clipboard of an X11 program was not read");
                    }
                }
            }
            None => {
                if let Err(err) = request_data_device_client_selection(&self.seat, mime, fd) {
                    tracing::debug!(?err, "The clipboard was not read");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_further_the_faster_and_along_one_axis() {
        let v = |x: f64, y: f64| speed(Point::from((x, y)));
        assert_eq!(v(5.0, -8.0), (0.0, 0.0));
        let (near, far) = (v(0.0, 40.0), v(0.0, 200.0));
        assert!(near.0 == 0.0 && near.1 > 100.0 && far.1 > near.1 * 5.0);
        // A hand is never quite straight.
        assert_eq!(v(30.0, 200.0).0, 0.0);
        let (x, y) = v(-150.0, 160.0);
        assert!(x < 0.0 && y > 0.0);
        assert_eq!(v(0.0, -200.0).1, -far.1);
    }

    #[test]
    fn the_mark_points_where_it_scrolls() {
        let mut w = WheelDrag::new(Point::from((100.0, 100.0)));
        assert_eq!(w.directions(), [false; 4]);
        assert_eq!(w.visible(true), 0.0);
        w.at = Point::from((100.0, 180.0));
        w.shown = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(w.directions(), [false, false, true, false]);
        assert_eq!(w.visible(true), 1.0);
        w.ended = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(w.visible(true), 0.0);
    }
}
