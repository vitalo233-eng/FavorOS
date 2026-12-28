//! Two frames on the way instead of one. A frame is prepared by the processor and then drawn by
//! the graphics chip; where both together take longer than one refresh of the screen, one after
//! the other they show every second refresh only. There the next frame is prepared while the
//! chip still draws the last one, as phones do. Costs one refresh of delay, so it is used only
//! where a frame does not fit, and never for the windows of games.

use std::collections::VecDeque;
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::Duration;

/// Most frames on the way: one the screen waits for and one behind it.
const DEPTH: usize = 2;
/// A frame that did not fit counts this much, one that did takes one off.
const SLOW_STEP: u8 = 5;
/// So much lets the second frame in: two slow ones close together, or every third one.
const SLOW: u8 = 8;
/// Easy frames in a row before one is enough again.
const EASY: u16 = 120;
/// Between the end of the drawing and the refresh the kernel needs a moment.
const COMMIT: Duration = Duration::from_millis(1);

#[derive(Debug)]
struct Flight {
    target: Duration,
    began: Duration,
    moves: bool,
    drawn: Option<OwnedFd>,
}

/// The frames of one screen between the start of their drawing and the refresh that shows them.
#[derive(Debug, Default)]
pub struct FrameAhead {
    flights: VecDeque<Flight>,
    on: bool,
    slow: u8,
    easy: u16,
    took: Duration,
    /// The same at rest, where the chip runs at its lowest clock and only the wallpaper goes on.
    rests: Duration,
}

/// What became of a frame that is on the screen now.
#[derive(Debug, PartialEq, Eq)]
pub struct Shown {
    pub target: Duration,
    /// The way of drawing has changed with this frame.
    pub changed: bool,
}

impl FrameAhead {
    /// A frame went to the screen, something `moves` in it. `drawn` is the kernel's fence of its
    /// drawing.
    pub fn sent(&mut self, target: Duration, began: Duration, moves: bool, drawn: Option<OwnedFd>) {
        // More than the screen can hold: an answer of the driver has got lost.
        while self.flights.len() >= DEPTH {
            self.flights.pop_front();
        }
        self.flights.push_back(Flight { target, began, moves, drawn });
    }

    /// The screen shows the oldest frame on the way since the refresh at `clock`.
    pub fn shown(&mut self, clock: Duration, frame: Duration) -> Option<Shown> {
        let flight = self.flights.pop_front()?;
        // The one behind a late frame comes a refresh later too: it is not late once more.
        let mut earliest = clock + frame * 3 / 4;
        for f in &mut self.flights {
            if f.target < earliest {
                f.target = clock + frame;
            }
            earliest = f.target + frame * 3 / 4;
        }
        let took = flight.drawn.as_ref().and_then(signalled).and_then(|end| end.checked_sub(flight.began));
        // How long the kernel needs before the refresh differs between screens: a frame that
        // came late did not fit, whatever its time says.
        let late = clock > flight.target + frame / 2;
        let changed = match took {
            Some(took) if flight.moves => self.learn(took, frame, late),
            Some(took) => {
                self.rests = took.max((self.rests * 7 + took) / 8);
                false
            }
            None => false,
        };
        Some(Shown { target: flight.target, changed })
    }

    fn learn(&mut self, took: Duration, frame: Duration, late: bool) -> bool {
        self.took = took.max((self.took * 7 + took) / 8);
        let was = self.on;
        if self.on {
            self.easy = if took < frame * 6 / 10 { self.easy + 1 } else { 0 };
            self.on = self.easy < EASY;
        } else {
            self.slow = if late || took + COMMIT > frame { self.slow + SLOW_STEP } else { self.slow.saturating_sub(1) };
            self.on = self.slow >= SLOW;
        }
        if was != self.on {
            (self.slow, self.easy) = (0, 0);
        }
        was != self.on
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    /// One more frame may be prepared now, before the refresh of the last one.
    pub fn has_room(&self) -> bool {
        self.on && self.flights.len() == 1
    }

    /// When the frame after those on the way is shown, seen from a refresh at `clock`.
    pub fn next_target(&self, clock: Duration, frame: Duration) -> Duration {
        self.flights.back().map_or(clock, |f| f.target.max(clock)) + frame
    }

    /// How long after a refresh the next frame may wait when one is still on the way: the later
    /// it starts, the closer the picture stays to the finger.
    pub fn wait(&self, frame: Duration, margin: Duration) -> Option<Duration> {
        (!self.flights.is_empty()).then(|| {
            (frame * 2).saturating_sub(self.took * 5 / 4 + COMMIT * 3 + margin).min(frame * 2 / 5)
        })
    }

    /// How long before its refresh a frame at rest has to be started.
    pub fn head_start(&self, frame: Duration) -> Duration {
        (self.rests * 5 / 4 + COMMIT).max(frame.saturating_sub(COMMIT.min(frame / 4)))
    }

    /// The screen was switched or taken away: nothing is on the way any more.
    pub fn forget(&mut self) {
        self.flights.clear();
    }
}

/// When the drawing behind a fence of the kernel ended, on the monotonic clock.
fn signalled(fence: &OwnedFd) -> Option<Duration> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FenceInfo {
        obj_name: [u8; 32],
        driver_name: [u8; 32],
        status: i32,
        flags: u32,
        timestamp_ns: u64,
    }
    #[repr(C)]
    struct FileInfo {
        name: [u8; 32],
        status: i32,
        flags: u32,
        num_fences: u32,
        pad: u32,
        sync_fence_info: u64,
    }
    const { assert!(std::mem::size_of::<FileInfo>() == 56 && std::mem::size_of::<FenceInfo>() == 80) };
    /// `SYNC_IOC_FILE_INFO`: `_IOWR('>', 4, struct sync_file_info)`.
    const ASK: u32 = 0xc038_3e04;
    let mut parts = [FenceInfo { obj_name: [0; 32], driver_name: [0; 32], status: 0, flags: 0, timestamp_ns: 0 }; 8];
    let mut file = FileInfo {
        name: [0; 32],
        status: 0,
        flags: 0,
        num_fences: parts.len() as u32,
        pad: 0,
        sync_fence_info: parts.as_mut_ptr() as u64,
    };
    // SAFETY: both structures are the kernel's, and it writes at most `num_fences` parts.
    let ok = unsafe { libc::ioctl(fence.as_raw_fd(), ASK as _, &mut file) } == 0;
    // 1: over. 0 is still drawing, less is an error.
    (ok && file.status == 1).then_some(())?;
    let end = parts.iter().take(file.num_fences as usize).map(|p| p.timestamp_ns).max()?;
    (end > 0).then(|| Duration::from_nanos(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(8333);
    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn a_second_frame_is_let_in_only_where_one_does_not_fit() {
        let mut a = FrameAhead::default();
        for n in 0..500 {
            assert!(!a.learn(ms(5), FRAME, n % 10 == 0), "single slow frames change nothing");
        }
        a.learn(ms(20), FRAME, false);
        assert!(a.learn(ms(9), FRAME, false) && a.is_on());
        for _ in 0..1000 {
            assert!(!a.learn(ms(8), FRAME, false), "it stays as long as a frame is close to the limit");
        }
        assert_eq!((0..200).filter(|_| a.learn(ms(3), FRAME, false)).count(), 1);
        assert!(!a.is_on());
    }

    /// It should have been in time, yet every third frame came late: the kernel of this screen
    /// needs longer.
    #[test]
    fn late_frames_let_the_second_one_in_too() {
        let mut a = FrameAhead::default();
        assert_eq!((1..=9).find(|n| a.learn(ms(6), FRAME, n % 3 == 0)), Some(6));
        assert!(a.is_on());
    }

    #[test]
    fn frames_follow_each_other_by_one_refresh() {
        let mut a = FrameAhead { on: true, took: ms(9), ..Default::default() };
        assert!(!a.has_room() && a.wait(FRAME, Duration::ZERO).is_none(), "nothing on the way: the usual way");
        a.sent(FRAME, Duration::ZERO, true, None);
        assert!(a.has_room());
        assert_eq!(a.next_target(Duration::ZERO, FRAME), FRAME * 2);
        a.sent(FRAME * 2, ms(4), true, None);
        assert!(!a.has_room(), "two are enough");
        assert_eq!(a.shown(FRAME, FRAME), Some(Shown { target: FRAME, changed: false }));
        assert_eq!(a.next_target(FRAME, FRAME), FRAME * 3);
        // Started then, it is over before the refresh it is for.
        let wait = a.wait(FRAME, Duration::ZERO).unwrap();
        assert!(wait > Duration::ZERO && wait + ms(9) + COMMIT < FRAME * 2);
        assert!(a.wait(FRAME, FRAME).unwrap() < wait, "late frames start earlier");
        // A refresh that was missed is not made up for.
        assert_eq!(a.next_target(FRAME * 9, FRAME), FRAME * 10);
        a.forget();
        assert_eq!(a.shown(FRAME, FRAME), None);
    }

    #[test]
    fn a_slow_clock_at_rest_starts_earlier() {
        let mut a = FrameAhead::default();
        assert_eq!(a.head_start(FRAME), FRAME - COMMIT, "one refresh, as ever");
        a.rests = ms(10);
        assert_eq!(a.head_start(FRAME), Duration::from_micros(13_500));
    }

    #[test]
    fn one_late_frame_does_not_make_the_next_ones_late() {
        let mut a = FrameAhead { on: true, ..Default::default() };
        a.sent(FRAME, Duration::ZERO, true, None);
        a.sent(FRAME * 2, ms(2), true, None);
        assert_eq!(a.shown(FRAME * 2, FRAME).unwrap().target, FRAME, "this one is late");
        assert_eq!(a.next_target(FRAME * 2, FRAME), FRAME * 4);
        a.sent(FRAME * 4, FRAME * 2, true, None);
        assert_eq!(a.shown(FRAME * 3, FRAME).unwrap().target, FRAME * 3);
        assert_eq!(a.shown(FRAME * 4, FRAME).unwrap().target, FRAME * 4);
    }

    #[test]
    fn a_lost_answer_does_not_stop_the_screen() {
        let mut a = FrameAhead { on: true, ..Default::default() };
        for n in 1..=5 {
            a.sent(FRAME * n, FRAME * (n - 1), true, None);
        }
        assert_eq!(a.flights.len(), DEPTH);
        assert_eq!(a.shown(FRAME * 4, FRAME).unwrap().target, FRAME * 4);
    }

    #[test]
    fn something_that_is_no_fence_has_no_time() {
        assert_eq!(signalled(&std::fs::File::open("/dev/null").unwrap().into()), None);
    }
}
