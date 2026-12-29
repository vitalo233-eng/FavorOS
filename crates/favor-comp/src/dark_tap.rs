//! Two taps on a dark screen or on the resting clock. One touch means nothing there: a sleeve, a
//! palm or a cable touches the glass too.

use smithay::{
    backend::input::TouchSlot,
    utils::{Logical, Point},
};

/// Longer than this it is a finger that lies.
const TAP: u32 = 300;
/// From the first tap to the second touch (`ViewConfiguration.DOUBLE_TAP_TIMEOUT`).
const BETWEEN: u32 = 300;
/// The taps are aimed at nothing, so they may be this far from each other (`DOUBLE_TAP_SLOP`).
const APART: f64 = 100.0;
/// A finger that goes further draws, it does not tap.
const STILL: f64 = 24.0;

#[derive(Debug, Default)]
pub(crate) struct DarkTaps {
    lying: Vec<TouchSlot>,
    /// Where and when the only finger came down, while it may still be a tap.
    down: Option<(Point<f64, Logical>, u32)>,
    /// Where the first tap was and when it ended.
    first: Option<(Point<f64, Logical>, u32)>,
}

fn apart(a: Point<f64, Logical>, b: Point<f64, Logical>) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

impl DarkTaps {
    pub fn down(&mut self, slot: TouchSlot, at: Point<f64, Logical>, time: u32) {
        self.lying.retain(|s| *s != slot);
        self.lying.push(slot);
        if self.lying.len() > 1 {
            (self.down, self.first) = (None, None);
            return;
        }
        self.first = self.first.filter(|(p, t)| time.wrapping_sub(*t) <= BETWEEN && apart(*p, at) <= APART);
        self.down = Some((at, time));
    }

    pub fn motion(&mut self, at: Point<f64, Logical>) {
        if self.down.is_some_and(|(p, _)| apart(p, at) > STILL) {
            (self.down, self.first) = (None, None);
        }
    }

    /// `true`: that was the second tap.
    pub fn up(&mut self, slot: TouchSlot, time: u32) -> bool {
        self.lying.retain(|s| *s != slot);
        let tap = self.down.take().filter(|(_, t)| time.wrapping_sub(*t) <= TAP);
        let first = self.first.take();
        let Some((at, _)) = tap else { return false };
        if first.is_some() {
            return true;
        }
        self.first = Some((at, time));
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(n: u32) -> TouchSlot {
        Some(n).into()
    }

    fn tap(d: &mut DarkTaps, x: f64, at: u32, long: u32) -> bool {
        d.down(slot(0), (x, 100.0).into(), at);
        d.up(slot(0), at + long)
    }

    #[test]
    fn only_two_quick_taps_count() {
        let mut d = DarkTaps::default();
        assert!(!tap(&mut d, 100.0, 1000, 60), "one touch means nothing");
        assert!(tap(&mut d, 120.0, 1200, 60));
        assert!(!tap(&mut d, 120.0, 1400, 60), "the third one begins anew");
        assert!(!tap(&mut d, 120.0, 2400, 60), "too late");
        assert!(!tap(&mut d, 400.0, 2600, 60), "somewhere else");
        assert!(!tap(&mut d, 400.0, 2800, 900), "the finger lies");
        assert!(!tap(&mut d, 400.0, 3800, 60) && tap(&mut d, 400.0, 3950, 60));
    }

    #[test]
    fn a_palm_and_a_stroke_are_no_taps() {
        let mut d = DarkTaps::default();
        assert!(!tap(&mut d, 100.0, 1000, 50));
        d.down(slot(0), (100.0, 100.0).into(), 1100);
        d.down(slot(1), (160.0, 100.0).into(), 1105);
        assert!(!d.up(slot(1), 1150) && !d.up(slot(0), 1155), "two fingers at once");
        assert!(!tap(&mut d, 100.0, 1200, 50), "they were not the first tap either");
        d.down(slot(0), (100.0, 100.0).into(), 1300);
        d.motion((180.0, 100.0).into());
        assert!(!d.up(slot(0), 1350), "a stroke");
    }

    #[test]
    fn the_clock_of_the_events_may_start_over() {
        let mut d = DarkTaps::default();
        assert!(!tap(&mut d, 100.0, u32::MAX - 80, 60));
        assert!(tap(&mut d, 100.0, 90, 60));
    }
}
