// FavorOS: a finger that rests is the right button of a mouse.
//
//! A finger that stays in place for a while does what the right button does, so that menus made
//! for the mouse open on a touch screen. The left press it began with is taken back. If the
//! finger then goes on, it is the left button again from where it is: something that was held
//! before it is dragged, or an entry of the menu that has opened.

use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::items::PointerEventButton;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;

pub(crate) const HOLD: core::time::Duration = core::time::Duration::from_millis(400);
/// A finger never rests quite still.
const SLOP: f32 = 8.;
/// This far from where it rested the finger moves on purpose.
const TAKE: f32 = 16.;
/// Slint ends a cancelled touch with a release: out here nothing is under it.
const NOWHERE: LogicalPoint = LogicalPoint::new(-100_000., -100_000.);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum State {
    #[default]
    Idle,
    /// The only finger, where it came down.
    Rests(i32, LogicalPoint),
    /// The menu was asked for; the program thinks the finger is gone.
    Held(i32, LogicalPoint),
}

#[derive(Debug, Default)]
pub(crate) struct TouchHold {
    state: State,
    fingers: Vec<i32>,
}

fn touch(id: i32, position: LogicalPoint, phase: TouchPhase) -> InternalEvent {
    InternalEvent::Touch { id, position, phase, event_time: None, history: Default::default() }
}

/// Takes a touch back without anything being clicked.
fn cancel(id: i32) -> [InternalEvent; 2] {
    [BackendMouseEvent::Exit.into(), touch(id, NOWHERE, TouchPhase::Cancelled)]
}

impl TouchHold {
    /// What the window is told of a touch.
    pub(crate) fn touch(&mut self, id: i32, position: LogicalPoint, phase: TouchPhase) -> Vec<InternalEvent> {
        match phase {
            TouchPhase::Started => self.fingers.push(id),
            TouchPhase::Ended | TouchPhase::Cancelled => self.fingers.retain(|f| *f != id),
            TouchPhase::Moved => {}
        }
        match (self.state, phase) {
            (State::Held(held, at), TouchPhase::Moved) if held == id => {
                if (position - at).length() < TAKE {
                    return Vec::new();
                }
                self.state = State::Idle;
                return vec![touch(id, position, TouchPhase::Started)];
            }
            (State::Held(held, _), TouchPhase::Ended | TouchPhase::Cancelled) if held == id => {
                self.state = State::Idle;
                return Vec::new();
            }
            (State::Rests(..), TouchPhase::Started | TouchPhase::Ended | TouchPhase::Cancelled) => {
                self.state = State::Idle;
            }
            (State::Rests(_, at), TouchPhase::Moved) if (position - at).length() > SLOP => {
                self.state = State::Idle;
            }
            (State::Idle, TouchPhase::Started) if self.fingers.len() == 1 => {
                self.state = State::Rests(id, position);
            }
            _ => {}
        }
        if phase == TouchPhase::Cancelled {
            return cancel(id).into();
        }
        vec![touch(id, position, phase)]
    }

    /// Whether the finger may still become the right button.
    pub(crate) fn rests(&self) -> bool {
        matches!(self.state, State::Rests(..))
    }

    /// The window took the rest for itself: the finger goes on as it was.
    pub(crate) fn given_up(&mut self) -> Vec<InternalEvent> {
        self.state = State::Idle;
        Vec::new()
    }

    /// The finger has rested for `HOLD`.
    pub(crate) fn held(&mut self) -> Vec<InternalEvent> {
        let State::Rests(id, position) = self.state else { return Vec::new() };
        self.state = State::Held(id, position);
        let button = PointerEventButton::Right;
        let mut events: Vec<InternalEvent> = cancel(id).into();
        events.push(BackendMouseEvent::Pressed { position, button, click_count: 0, touch_finger_id: 0 }.into());
        events.push(BackendMouseEvent::Released { position, button, click_count: 0, touch_finger_id: 0 }.into());
        events.push(BackendMouseEvent::Exit.into());
        events
    }
}
