//! Scrolling a dock with more icons than the screen has room for: the wheel, a touchpad, a
//! finger. Lengths are logical pixels along the dock.

use std::time::Duration;

/// How soon a flung dock comes to rest, and one moved by the wheel or on its own.
const FLING: f32 = 0.30;
const EASE: f32 = 0.085;
/// Past its end the dock follows the finger only this much.
const RUBBER: f32 = 0.35;
/// A finger that waited this long before it left does not fling, ms.
const STILL: u32 = 80;

#[derive(Debug, Clone, Copy)]
struct Pan {
    /// Where the finger came down and what the dock showed then.
    from: f32,
    grabbed: f32,
    last: f32,
    time: u32,
    /// Pixels per second, towards the end of the dock.
    speed: f32,
}

#[derive(Debug, Clone, Default)]
pub struct DockScroll {
    at: f32,
    to: f32,
    /// Where the wheel has turned it, between two icons as well.
    raw: f32,
    /// It comes to rest with whole icons at its ends: length of a slot.
    step: f32,
    /// How far it can go; 0 when everything fits.
    max: f32,
    tau: f32,
    pan: Option<Pan>,
    /// An icon is carried near an end: -1 to 1.
    pull: f32,
    last: Option<Duration>,
}

impl DockScroll {
    pub fn at(&self) -> f32 {
        self.at
    }

    pub fn max(&self) -> f32 {
        self.max
    }

    /// The dock grew or shrank. Returns true when what it shows moved.
    pub fn set_max(&mut self, max: f32) -> bool {
        let max = max.max(0.0);
        if (max - self.max).abs() < 0.01 {
            return false;
        }
        self.max = max;
        if max == 0.0 {
            self.pan = None;
        }
        self.to = self.to.clamp(0.0, max);
        let before = self.at;
        if self.pan.is_none() {
            self.at = self.at.clamp(0.0, max);
        }
        before != self.at
    }

    /// The seen stretch changed its length: a dock at its end stays there.
    pub fn is_at_end(&self) -> bool {
        self.max > 0.0 && self.pan.is_none() && self.to > self.max - 1.0
    }

    pub fn jump_to_end(&mut self) {
        (self.at, self.to) = (self.max, self.max);
    }

    pub fn moves(&self) -> bool {
        self.pan.is_none() && ((self.to - self.at).abs() > 0.01 || (self.pull != 0.0 && self.room_ahead()))
    }

    /// It moves so fast that a finger can only mean to stop it.
    pub fn is_fast(&self) -> bool {
        self.pan.is_none() && (self.to - self.at).abs() > 60.0 * self.tau.max(0.02)
    }

    pub fn is_panned(&self) -> bool {
        self.pan.is_some()
    }

    fn room_ahead(&self) -> bool {
        if self.pull > 0.0 { self.at < self.max } else { self.at > 0.0 }
    }

    /// Icons of another size: the same ones stay in view.
    pub fn set_step(&mut self, step: f32) {
        if self.step > 0.0 && step > 0.0 && step != self.step {
            let k = step / self.step;
            (self.at, self.to, self.raw, self.max) = (self.at * k, self.to * k, self.raw * k, self.max * k);
        }
        self.step = step;
    }

    fn whole(&self, to: f32) -> f32 {
        let to = if self.step > 0.0 { (to / self.step).round() * self.step } else { to };
        to.clamp(0.0, self.max)
    }

    pub fn go_to(&mut self, to: f32) {
        if self.pan.is_none() {
            self.raw = to.clamp(0.0, self.max);
            self.to = self.whole(to);
            self.tau = EASE;
        }
    }

    /// The wheel goes on from where the dock is going, so quick turns add up.
    pub fn go_by(&mut self, by: f32) {
        // Something else moved it meanwhile.
        if (self.raw - self.to).abs() > self.step.max(1.0) {
            self.raw = self.to;
        }
        self.go_to(self.raw + by);
    }

    /// Shows the stretch from `a` to `b` of the icons when `view` of them is seen.
    pub fn show(&mut self, a: f32, b: f32, view: f32) {
        if a < self.to {
            self.go_to(a);
        } else if b > self.to + view {
            self.go_to(b - view);
        }
    }

    pub fn set_pull(&mut self, pull: f32) {
        let was = std::mem::replace(&mut self.pull, pull.clamp(-1.0, 1.0));
        if was != 0.0 && self.pull == 0.0 {
            self.go_to(self.to);
        }
    }

    pub fn pan_begin(&mut self, pos: f32, time: u32) {
        self.to = self.at;
        self.pan = Some(Pan { from: pos, grabbed: self.at, last: pos, time, speed: 0.0 });
    }

    pub fn pan_to(&mut self, pos: f32, time: u32) {
        let Some(p) = self.pan.as_mut() else { return };
        let dt = time.saturating_sub(p.time);
        if dt > 0 {
            let now = (p.last - pos) * 1000.0 / dt as f32;
            p.speed = if dt > STILL { now } else { p.speed * 0.35 + now * 0.65 };
            (p.last, p.time) = (pos, time);
        }
        let want = p.grabbed + p.from - pos;
        let inside = want.clamp(0.0, self.max);
        self.at = inside + (want - inside) * RUBBER;
        self.to = self.at;
    }

    /// The finger left: the dock glides on, or comes back from beyond its end.
    pub fn pan_end(&mut self, time: u32, glide: bool) {
        let Some(p) = self.pan.take() else { return };
        let speed = if glide && time.saturating_sub(p.time) <= STILL { p.speed } else { 0.0 };
        let to = self.whole(self.at + speed * FLING);
        // Reaching the end early it still leaves the finger with the finger's speed.
        self.tau = if speed.abs() > 1.0 && (to - self.at) * speed > 0.0 {
            ((to - self.at) / speed).clamp(EASE, FLING)
        } else {
            EASE
        };
        (self.to, self.raw) = (to, to);
    }

    /// Returns true while the dock moves. Without animations it is there at once.
    pub fn tick(&mut self, now: Duration, animate: bool) -> bool {
        if !self.moves() {
            self.last = None;
            return false;
        }
        let dt = self.last.map_or(Duration::from_millis(8), |t| now.saturating_sub(t)).min(Duration::from_millis(50)).as_secs_f32();
        self.last = Some(now);
        if self.pull != 0.0 {
            self.to = (self.to + self.pull * 520.0 * dt).clamp(0.0, self.max);
        }
        let left = self.to - self.at;
        if animate {
            self.at += left * (1.0 - (-dt / self.tau.max(0.02)).exp());
        }
        if !animate || (self.to - self.at).abs() < 0.3 {
            self.at = self.to;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &mut DockScroll) -> u64 {
        let mut ms = 1000;
        while s.tick(Duration::from_millis(ms), true) {
            ms += 8;
            assert!(ms < 6000, "never rests");
        }
        ms - 1000
    }

    fn full() -> DockScroll {
        let mut s = DockScroll::default();
        s.set_max(500.0);
        s
    }

    #[test]
    fn a_dock_with_room_does_not_scroll() {
        let mut s = DockScroll::default();
        s.go_by(100.0);
        assert!(!s.moves());
        assert_eq!(s.at(), 0.0);
    }

    #[test]
    fn turns_of_the_wheel_add_up_and_stop_at_the_end() {
        let mut s = full();
        s.go_by(90.0);
        s.go_by(90.0);
        run(&mut s);
        assert_eq!(s.at(), 180.0);
        s.go_by(9000.0);
        run(&mut s);
        assert_eq!(s.at(), 500.0);
        s.go_by(-9000.0);
        run(&mut s);
        assert_eq!(s.at(), 0.0);
    }

    #[test]
    fn the_dock_follows_the_finger_and_glides_on() {
        let mut s = full();
        s.pan_begin(300.0, 0);
        for i in 1..=10u32 {
            s.pan_to(300.0 - i as f32 * 8.0, i * 8);
        }
        assert_eq!(s.at(), 80.0);
        s.pan_end(84, true);
        assert!(run(&mut s) > 300);
        assert!(s.at() > 250.0 && s.at() <= 500.0, "{}", s.at());
    }

    #[test]
    fn it_rests_with_whole_icons_at_its_ends() {
        let mut s = full();
        s.set_step(50.0);
        // Little pushes of a touchpad add up.
        for _ in 0..9 {
            s.go_by(10.0);
        }
        run(&mut s);
        assert_eq!(s.at(), 100.0);
        s.pan_begin(300.0, 0);
        s.pan_to(262.0, 16);
        s.pan_end(400, true);
        run(&mut s);
        assert_eq!(s.at(), 150.0);
        s.set_pull(1.0);
        for i in 0..10 {
            s.tick(Duration::from_millis(9000 + i * 16), true);
        }
        s.set_pull(0.0);
        run(&mut s);
        assert_eq!(s.at() % 50.0, 0.0);
    }

    #[test]
    fn icons_of_another_size_keep_the_same_ones_in_view() {
        let mut s = full();
        s.set_step(50.0);
        s.go_to(200.0);
        run(&mut s);
        s.set_step(60.0);
        s.set_max(600.0);
        assert!((s.at() - 240.0).abs() < 0.01);
        assert!(!s.moves());
    }

    #[test]
    fn a_finger_that_waited_does_not_fling() {
        let mut s = full();
        s.pan_begin(300.0, 0);
        s.pan_to(200.0, 16);
        s.pan_end(400, true);
        run(&mut s);
        assert_eq!(s.at(), 100.0);
    }

    #[test]
    fn beyond_the_end_it_holds_back_and_returns() {
        let mut s = full();
        s.pan_begin(100.0, 0);
        s.pan_to(200.0, 200);
        assert_eq!(s.at(), -35.0);
        s.pan_end(400, true);
        run(&mut s);
        assert_eq!(s.at(), 0.0);
    }

    #[test]
    fn a_hidden_icon_comes_into_view_and_a_seen_one_moves_nothing() {
        let mut s = full();
        s.show(100.0, 160.0, 300.0);
        assert!(!s.moves());
        s.show(400.0, 460.0, 300.0);
        run(&mut s);
        assert_eq!(s.at(), 160.0);
        s.show(60.0, 120.0, 300.0);
        run(&mut s);
        assert_eq!(s.at(), 60.0);
    }

    #[test]
    fn a_dock_that_got_shorter_leaves_no_hole() {
        let mut s = full();
        s.go_to(500.0);
        run(&mut s);
        assert!(s.set_max(200.0));
        assert_eq!(s.at(), 200.0);
        s.set_max(0.0);
        assert_eq!(s.at(), 0.0);
        assert!(!s.moves());
    }

    #[test]
    fn without_animations_it_is_there_at_once() {
        let mut s = full();
        s.go_to(300.0);
        s.tick(Duration::from_millis(5), false);
        assert_eq!(s.at(), 300.0);
        assert!(!s.moves());
    }
}
