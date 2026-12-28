//! Moving and resizing a window with the arrow keys: from the window's menu, or when an X11 program
//! asks for it (`_NET_WM_MOVERESIZE`). The pointer stands on the window meanwhile, so the mouse
//! works too. Enter or a click ends it, Escape puts the window back.

use std::time::Duration;

use smithay::{
    backend::input::{ButtonState, KeyState},
    input::pointer::{ButtonEvent, GrabStartData, MotionEvent},
    reexports::calloop::{
        timer::{TimeoutAction, Timer},
        RegistrationToken,
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER as SCOUNTER},
};

use super::{PointerMoveSurfaceGrab, PointerResizeSurfaceGrab, ResizeEdge};
use crate::{
    decorations::HEADER_BAR_HEIGHT,
    state::{Backend, FavorState},
    wm::WindowSnapState,
};

const BTN_LEFT: u32 = 0x110;
/// One press moves this far, with Ctrl by one pixel.
const STEP: f64 = 10.0;
/// A held key: after this pause, then so far every 16 ms.
const REPEAT_AFTER: Duration = Duration::from_millis(280);
const REPEAT_EVERY: Duration = Duration::from_millis(16);
const REPEAT_STEP: f64 = 9.0;

#[derive(Debug)]
pub struct KeyboardDrag {
    pub id: u64,
    before: Rectangle<i32, Logical>,
    snap: WindowSnapState,
    start: Point<f64, Logical>,
    /// The arrow held down and its repeat.
    held: Option<(u32, RegistrationToken)>,
}

fn arrow(evdev: u32) -> Option<(f64, f64)> {
    match evdev {
        103 => Some((0.0, -1.0)),
        108 => Some((0.0, 1.0)),
        105 => Some((-1.0, 0.0)),
        106 => Some((1.0, 0.0)),
        _ => None,
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub fn start_keyboard_drag(&mut self, id: u64, resize: bool) {
        if self.pointer.is_grabbed() || self.is_session_locked() {
            return;
        }
        let Some((window, before, snap)) = self
            .wm
            .window_by_id(id)
            .filter(|w| !w.minimized && w.saved_fullscreen_geo.is_none())
            .map(|w| (w.window.clone(), w.frame_rect(), w.snap_state))
        else {
            return;
        };
        let start = if resize {
            Point::from((before.loc.x + before.size.w - 1, before.loc.y + before.size.h - 1)).to_f64()
        } else {
            let y = before.loc.y + (HEADER_BAR_HEIGHT / 2).min(before.size.h / 2);
            Point::from((before.loc.x + before.size.w / 2, y)).to_f64()
        };
        let time = self.clock.now().as_millis();
        let serial = SCOUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.motion(self, None, &MotionEvent { location: start, serial, time });
        let start_data = GrabStartData { focus: None, button: BTN_LEFT, location: start };
        if resize {
            self.install_pointer_resize_grab(window, ResizeEdge::BOTTOM_RIGHT, start_data, serial);
        } else {
            self.install_pointer_move_grab(window, start_data, serial);
        }
        self.wm.keyboard_drag = Some(KeyboardDrag { id, before, snap, start, held: None });
    }

    /// Takes the keys while a window is moved with them. Returns `true` when the key was meant for
    /// that.
    pub fn keyboard_drag_key(&mut self, evdev: u32, state: KeyState, slow: bool) -> bool {
        if self.wm.keyboard_drag.is_none() {
            return false;
        }
        if state == KeyState::Released {
            if self.wm.keyboard_drag.as_ref().is_some_and(|d| d.held.as_ref().is_some_and(|(k, _)| *k == evdev)) {
                self.release_keyboard_drag_arrow();
            }
            return false;
        }
        match evdev {
            1 => self.cancel_keyboard_drag(),
            28 | 57 | 96 => self.end_window_drag(),
            _ => {
                let Some((dx, dy)) = arrow(evdev) else { return true };
                self.release_keyboard_drag_arrow();
                let step = if slow { 1.0 } else { STEP };
                self.nudge_window_drag(dx * step, dy * step);
                let timer = Timer::from_duration(REPEAT_AFTER);
                let token = self.handle.insert_source(timer, move |_, _, data| {
                    if data.wm.keyboard_drag.is_none() {
                        return TimeoutAction::Drop;
                    }
                    let step = if slow { 1.0 } else { REPEAT_STEP };
                    data.nudge_window_drag(dx * step, dy * step);
                    TimeoutAction::ToDuration(REPEAT_EVERY)
                });
                if let (Ok(token), Some(drag)) = (token, self.wm.keyboard_drag.as_mut()) {
                    drag.held = Some((evdev, token));
                }
            }
        }
        true
    }

    fn release_keyboard_drag_arrow(&mut self) {
        if let Some((_, token)) = self.wm.keyboard_drag.as_mut().and_then(|d| d.held.take()) {
            self.handle.remove(token);
        }
    }

    fn nudge_window_drag(&mut self, dx: f64, dy: f64) {
        let to = self.pointer.current_location() + Point::from((dx, dy));
        self.move_window_drag_to(to);
    }

    fn move_window_drag_to(&mut self, to: Point<f64, Logical>) {
        let location = self.clamp_coords(to);
        let time = self.clock.now().as_millis();
        let pointer = self.pointer.clone();
        pointer.motion(self, None, &MotionEvent { location, serial: SCOUNTER.next_serial(), time });
        pointer.frame(self);
    }

    /// The mouse is moving a window or its edge now.
    pub(crate) fn window_is_dragged(&self) -> bool {
        self.pointer
            .with_grab(|_, grab| {
                grab.is::<PointerMoveSurfaceGrab<BackendData>>() || grab.is::<PointerResizeSurfaceGrab<BackendData>>()
            })
            .unwrap_or(false)
    }

    /// Ends the move or resize of a window that is going on, whatever started it. The window stays
    /// where it is.
    pub fn end_window_drag(&mut self) {
        let ours = self.window_is_dragged();
        self.pen_drag = false;
        self.release_keyboard_drag_arrow();
        if !ours {
            return;
        }
        let time = self.clock.now().as_millis();
        let pointer = self.pointer.clone();
        for button in pointer.current_pressed().into_iter().chain([BTN_LEFT]) {
            if !pointer.is_grabbed() {
                break;
            }
            let event = ButtonEvent { serial: SCOUNTER.next_serial(), time, button, state: ButtonState::Released };
            pointer.button(self, &event);
        }
        pointer.frame(self);
    }

    fn cancel_keyboard_drag(&mut self) {
        let Some((id, before, snap, start)) =
            self.wm.keyboard_drag.as_ref().map(|d| (d.id, d.before, d.snap, d.start))
        else {
            return;
        };
        self.move_window_drag_to(start);
        self.end_window_drag();
        match snap {
            WindowSnapState::Maximized => {
                let _ = self.wm_maximize_window(id);
            }
            WindowSnapState::Snapped(zone) => {
                let _ = self.wm_snap_window(id, zone);
            }
            WindowSnapState::Floating => {
                if let Some(entry) = self.wm.window_by_id_mut(id) {
                    entry.location = before.loc;
                    let window = entry.window.clone();
                    self.space.map_element(window, before.loc, false);
                    self.sync_space_stack_order();
                    self.sync_x11_windows();
                }
            }
        }
        self.mark_dirty();
    }
}
