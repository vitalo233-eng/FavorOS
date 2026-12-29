//! Two mice during remote help: the person's and the administrator's, each with an arrow of its own.
//!
//! Programs know one pointer, so one of the two has it and the other only moves its arrow. A click
//! or the wheel takes the pointer to where that arrow stands; a movement takes it only when the
//! other mouse rests. While the person holds a button, the administrator cannot interfere; the
//! person's press always goes through and ends what the administrator holds.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use smithay::{
    backend::input::{AbsolutePositionEvent, ButtonState, InputBackend, InputEvent, PointerButtonEvent, PointerMotionEvent},
    input::pointer::MotionEvent,
    reexports::wayland_server::protocol::wl_pointer,
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{pointer_constraints::with_pointer_constraint, seat::WaylandFocus},
};
use xcursor::parser::Image;

use crate::state::{Backend, FavorState};

/// A mouse that has not moved for this long rests.
const RESTS: Duration = Duration::from_millis(500);
/// The administrator's arrow.
const TINT: [u8; 3] = [0xff, 0x6a, 0x13];

#[derive(Debug)]
pub struct Hands {
    /// The administrator has the pointer.
    pub remote: bool,
    /// Where the arrow of the one without the pointer stands, if it has one.
    pub other: Option<Point<f64, Logical>>,
    /// The last event of the one with the pointer.
    last: Option<Instant>,
    /// Presses that were not let through: their releases are not either.
    refused: HashSet<(bool, u32)>,
}

/// `image` in the colour of the administrator's arrow: the dark parts take it, the light ones stay.
pub fn tinted(mut image: Image) -> Image {
    for p in image.pixels_rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        let light = u32::from(p[0].max(p[1]).max(p[2])).min(a);
        for (c, t) in p.iter_mut().zip(TINT) {
            // Colours are multiplied by the opacity.
            *c = (light + (a - light) * u32::from(t) / 255) as u8;
        }
    }
    image
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(crate) fn begin_hands(&mut self) {
        self.remote.hands = Some(Hands { remote: false, other: None, last: None, refused: HashSet::new() });
    }

    /// The administrator is gone: what they held is let go, the pointer is where the person left it.
    pub(crate) fn end_hands(&mut self) {
        let Some(h) = self.remote.hands.take() else { return };
        if h.remote {
            self.held_is_let_go();
            if let Some(at) = h.other {
                self.pointer_jumps(at);
            }
        }
        self.mark_dirty();
    }

    /// Releases every held button of the mouse with the pointer and tells which they were.
    fn held_is_let_go(&mut self) -> HashSet<u32> {
        let time = self.clock.now().as_millis();
        self.end_wheel_drag(time);
        let held: HashSet<u32> = std::mem::take(&mut self.mouse_held).into_iter().collect();
        for &button in &held {
            self.pointer_button_input(button, wl_pointer::ButtonState::Released, time);
        }
        held
    }

    /// An event of one of the two mice, before it goes on. `true`: it goes no further.
    /// `output`: what an absolute position spans, `None` for all monitors.
    pub(crate) fn hands_take<B: InputBackend>(&mut self, event: &InputEvent<B>, remote: bool, output: Option<&str>) -> bool {
        let Some(h) = self.remote.hands.as_mut() else { return false };
        let (owns, now) = (h.remote == remote, Instant::now());
        let rests = h.last.is_none_or(|t| now.duration_since(t) >= RESTS);
        let busy = !self.mouse_held.is_empty() || !self.pen_buttons.is_empty();
        match event {
            InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } if !owns => {
                let from = h.other;
                let to = match event {
                    InputEvent::PointerMotion { event } => from.unwrap_or_else(|| self.pointer.current_location()) + event.delta(),
                    InputEvent::PointerMotionAbsolute { event } => {
                        let area = self
                            .space
                            .outputs()
                            .filter(|o| output.is_none_or(|n| o.name() == n))
                            .filter_map(|o| self.space.output_geometry(o))
                            .reduce(|a, b| a.merge(b));
                        let Some(area) = area else { return true };
                        event.position_transformed(area.size) + area.loc.to_f64()
                    }
                    _ => return false,
                };
                let to = self.clamp_coords(to);
                if rests && !busy && !self.program_holds_pointer() {
                    // The movement itself goes on from where the arrow stood.
                    if from.is_none() {
                        self.set_other_arrow(to);
                    }
                    self.pointer_changes_hands();
                    return false;
                }
                self.set_other_arrow(to);
                true
            }
            InputEvent::PointerButton { event } if event.state() == ButtonState::Released => {
                if h.refused.remove(&(remote, event.button_code())) {
                    return true;
                }
                if owns {
                    h.last = Some(now);
                }
                false
            }
            // The person at the device comes first.
            InputEvent::PointerButton { .. } if !owns && busy && !remote => {
                let held = self.held_is_let_go();
                if let Some(h) = self.remote.hands.as_mut() {
                    h.refused.extend(held.into_iter().map(|b| (true, b)));
                }
                self.pointer_changes_hands();
                false
            }
            InputEvent::PointerButton { event } if !owns && busy => {
                h.refused.insert((remote, event.button_code()));
                true
            }
            InputEvent::PointerAxis { .. } if !owns && busy => true,
            InputEvent::PointerMotion { .. }
            | InputEvent::PointerMotionAbsolute { .. }
            | InputEvent::PointerButton { .. }
            | InputEvent::PointerAxis { .. } => {
                if owns {
                    h.last = Some(now);
                } else {
                    self.pointer_changes_hands();
                }
                false
            }
            // A finger or a pen moves the pointer by itself.
            InputEvent::TouchDown { .. } | InputEvent::TabletToolAxis { .. } | InputEvent::TabletToolProximity { .. } | InputEvent::TabletToolTip { .. } => {
                if owns {
                    h.last = Some(now);
                } else if !busy {
                    self.pointer_changes_hands();
                }
                false
            }
            _ => false,
        }
    }

    fn set_other_arrow(&mut self, at: Point<f64, Logical>) {
        if let Some(h) = self.remote.hands.as_mut() {
            h.other = Some(at);
        }
        self.mark_dirty();
    }

    /// A game that has the mouse for itself keeps it until the other one clicks.
    fn program_holds_pointer(&self) -> bool {
        let Some(surface) = self.pointer.current_focus().and_then(|f| f.wl_surface().map(|s| s.into_owned())) else { return false };
        with_pointer_constraint(&surface, &self.pointer, |c| c.is_some_and(|c| c.is_active()))
    }

    fn pointer_changes_hands(&mut self) {
        let here = self.pointer.current_location();
        // Someone who uses fingers has no arrow to leave behind.
        let fingers = self.finger.active;
        let Some(h) = self.remote.hands.as_mut() else { return };
        let to = h.other.take().unwrap_or(here);
        h.other = (h.remote || !fingers).then_some(here);
        h.remote = !h.remote;
        h.last = Some(Instant::now());
        self.end_wheel_drag(self.clock.now().as_millis());
        self.pointer_jumps(to);
    }

    fn pointer_jumps(&mut self, to: Point<f64, Logical>) {
        self.shell_on_global_pointer_motion(to);
        let under = self.surface_under(to);
        let pointer = self.pointer.clone();
        let event = MotionEvent { location: to, serial: SERIAL_COUNTER.next_serial(), time: self.clock.now().as_millis() };
        pointer.motion(self, under, &event);
        pointer.frame(self);
        self.update_hover_resize_cursor(to);
        self.mark_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dark_parts_take_the_colour() {
        let pixels = vec![0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 128];
        let image = Image { size: 2, width: 2, height: 2, xhot: 0, yhot: 0, delay: 0, pixels_rgba: pixels, pixels_argb: Vec::new() };
        let p = tinted(image).pixels_rgba;
        assert_eq!(p[..4], [0xff, 0x6a, 0x13, 255]);
        assert_eq!(p[4..12], [255, 255, 255, 255, 0, 0, 0, 0]);
        assert_eq!(p[12..], [128, 53, 9, 128]);
    }
}
