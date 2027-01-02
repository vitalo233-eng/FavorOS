//! Who gets the warmth. The processor and the graphics of a tablet share one chip and what it can
//! give off: one at its highest frequencies warms it until the other has to slow down. One of the
//! two goes first, and the highest frequency of the other moves in small steps to what is left.
//!
//! On the tablet with the Adreno 840 3DMark Steel Nomad Light gives 2430 and 2452 with the processor
//! at a constant maximum, 2549 with one that follows its load, and 2589 below the limits of its
//! maker; 2631 this way.

use std::time::Duration;

/// How often to look while there is work, and at other times.
const CLOSE: Duration = Duration::from_secs(2);
const LOOSE: Duration = Duration::from_secs(6);
/// The highest frequency of the one that yields, in hundredths of what it can do.
const STEPS: [u32; 7] = [100, 85, 70, 55, 45, 35, 30];
/// Where a scene begins: the usual mode of a maker for games.
const START: usize = 3;
/// After a rest as long as this a new scene begins.
const REST: Duration = Duration::from_secs(10);
/// Looks without want of warmth before the other may go a step higher; twice as many each time that
/// this was too much.
const PATIENCE: u32 = 8;
const LONGEST: u32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum First {
    /// The graphics, and the processor no lower than in the usual mode of a maker for games.
    Auto,
    Graphics,
    Processor,
}

impl First {
    fn deepest(self) -> usize {
        match self {
            First::Auto => START,
            First::Graphics | First::Processor => STEPS.len() - 1,
        }
    }
}

/// What is to be seen of the two.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seen {
    /// The one that goes first is at the end of its strength, or not even half way there.
    pub busy: bool,
    pub rests: bool,
    /// Heat holds it down.
    pub hot: bool,
}

impl Seen {
    pub fn of(is: u64, limit: u64, top: u64) -> Self {
        Self { busy: is * 5 >= limit * 4, rests: is * 2 < limit, hot: limit < top }
    }
}

#[derive(Debug, Default)]
pub struct Share {
    first: Option<First>,
    level: usize,
    /// Looks in a row at which the first one was busy, and at which it had all the warmth it wants.
    full: u32,
    well: u32,
    patience: u32,
    /// Since when nobody had to yield.
    free: Option<Duration>,
    works: bool,
}

impl Share {
    /// `now` by any clock that goes on.
    pub fn look(&mut self, first: First, seen: Seen, now: Duration) {
        if self.first != Some(first) {
            *self = Self { first: Some(first), patience: PATIENCE, ..Self::default() };
        }
        self.works = !seen.rests;
        self.full = if seen.busy { self.full + 1 } else { 0 };
        if self.level == 0 {
            // A picture that opens is no scene.
            if self.full >= 2 && (first != First::Processor || seen.hot) {
                // Let go a moment ago for want of the other one: no more than a step.
                let soon = self.free.is_some_and(|f| now.saturating_sub(f) < REST);
                self.level = if soon || first == First::Processor { 1 } else { START };
                self.well = 0;
            }
            return;
        }
        if seen.rests {
            // It may be waiting for the other one.
            self.up(now);
        } else if seen.hot {
            if self.level < first.deepest() {
                self.level += 1;
            }
            if self.well > 0 {
                self.patience = (self.patience * 2).min(LONGEST);
            }
            self.well = 0;
        } else {
            self.well += 1;
            if self.well >= self.patience && self.level > 1 {
                self.up(now);
            }
        }
    }

    fn up(&mut self, now: Duration) {
        self.level -= 1;
        self.well = 0;
        if self.level == 0 {
            self.free = Some(now);
            self.patience = PATIENCE;
        }
    }

    pub fn forget(&mut self) {
        *self = Self::default();
    }

    /// The highest frequency of the one that yields, in hundredths; `None`: it is free.
    pub fn cap(&self) -> Option<u32> {
        (self.level > 0).then(|| STEPS[self.level])
    }

    /// When to look again; `None`: nobody goes first.
    pub fn next(&self) -> Option<Duration> {
        self.first.map(|_| if self.works || self.level > 0 { CLOSE } else { LOOSE })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    const IDLE: Seen = Seen { busy: false, rests: true, hot: false };
    const FULL: Seen = Seen { busy: true, rests: false, hot: false };
    const HOT: Seen = Seen { busy: true, rests: false, hot: true };

    #[test]
    fn what_is_seen() {
        assert_eq!(Seen::of(160, 1200, 1200), IDLE);
        assert_eq!(Seen::of(1200, 1200, 1200), FULL);
        // At a lower limit it is just as busy.
        assert_eq!(Seen::of(902, 902, 1200), HOT);
        assert_eq!(Seen::of(700, 1200, 1200), Seen { busy: false, rests: false, hot: false });
    }

    /// AnTuTu: a burst at the start, and one second of rest between two halves of a scene.
    #[test]
    fn a_scene_begins_and_ends() {
        let mut g = Share::default();
        g.look(First::Auto, IDLE, s(0));
        assert_eq!((g.cap(), g.next()), (None, Some(LOOSE)));
        g.look(First::Auto, FULL, s(6));
        assert_eq!((g.cap(), g.next()), (None, Some(CLOSE)));
        g.look(First::Auto, FULL, s(8));
        assert_eq!(g.cap(), Some(55));
        for t in 5..10 {
            g.look(First::Auto, HOT, s(2 * t));
        }
        assert_eq!(g.cap(), Some(55), "no lower by itself");
        g.look(First::Auto, IDLE, s(20));
        g.look(First::Auto, HOT, s(22));
        assert_eq!(g.cap(), Some(55), "a moment of rest costs nothing");
        for t in 12..15 {
            g.look(First::Auto, IDLE, s(2 * t));
        }
        assert_eq!(g.cap(), None);
        for t in [60, 62] {
            g.look(First::Auto, FULL, s(t));
        }
        assert_eq!(g.cap(), Some(55), "the next scene");
        g.forget();
        assert_eq!((g.cap(), g.next()), (None, None));
    }

    #[test]
    fn graphics_first_take_what_they_need() {
        let mut g = Share::default();
        for t in 0..8 {
            g.look(First::Graphics, HOT, s(2 * t));
        }
        assert_eq!(g.cap(), Some(30));
        // Cool again: the processor gets what is left, slowly, and is never quite free.
        let mut caps = Vec::new();
        for t in 8..100 {
            g.look(First::Graphics, FULL, s(2 * t));
            caps.extend(g.cap());
        }
        caps.dedup();
        assert_eq!(caps, [30, 35, 45, 55, 70, 85]);
        // That was too much: the next time it takes longer.
        g.look(First::Graphics, HOT, s(200));
        for t in 0..PATIENCE as u64 {
            g.look(First::Graphics, FULL, s(202 + 2 * t));
        }
        assert_eq!(g.cap(), Some(70));
    }

    /// The benchmark goes on without graphics, and the mode holds their frequency up.
    #[test]
    fn the_processor_is_free_when_nothing_is_drawn() {
        let mut g = Share::default();
        (0..5).for_each(|t| g.look(First::Auto, FULL, s(2 * t)));
        assert_eq!(g.cap(), Some(55));
        (5..8).for_each(|t| g.look(First::Auto, Seen::of(826 * 3 / 100, 1200, 1200), s(2 * t)));
        assert_eq!(g.cap(), None);
    }

    /// Below half its speed the graphics of this game wait for the processor.
    #[test]
    fn a_game_that_waits_for_the_processor_gets_it() {
        for first in [First::Auto, First::Graphics] {
            let mut g = Share::default();
            let mut caps = Vec::new();
            for t in 0..300 {
                g.look(first, if g.cap().is_some_and(|c| c < 85) { IDLE } else { FULL }, s(2 * t));
                caps.push(g.cap().unwrap_or(100));
            }
            assert!(caps[10..].iter().all(|c| *c >= 85), "{caps:?}");
        }
    }

    #[test]
    fn processor_first() {
        let mut g = Share::default();
        for t in 0..10 {
            g.look(First::Processor, FULL, s(2 * t));
        }
        assert_eq!(g.cap(), None, "warm enough for both");
        for t in 10..13 {
            g.look(First::Processor, HOT, s(2 * t));
        }
        assert_eq!(g.cap(), Some(55));
        for t in 13..16 {
            g.look(First::Processor, IDLE, s(2 * t));
        }
        assert_eq!(g.cap(), None);
    }
}
