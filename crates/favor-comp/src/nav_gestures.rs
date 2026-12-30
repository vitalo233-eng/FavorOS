//! Navigation gestures of tablet mode: what a finger means. No windows and no drawing here.
//!
//! The rules and the thresholds are those of Android, so that a hand used to Android needs to
//! learn nothing. Ported from the Android Open Source Project (Apache License 2.0):
//! `Launcher3/quickstep` (`AbsSwipeUpHandler`, `OtherActivityInputConsumer`,
//! `MotionPauseDetector`) and `SystemUI/navigationbar/gestural` (`EdgeBackGestureHandler`,
//! `BackPanelController`). Lengths are logical pixels (dp), times milliseconds, speeds dp/ms.

use std::collections::VecDeque;

/// Before this distance the finger may still mean a tap or a scroll of the program.
pub const TOUCH_SLOP: f64 = 8.0;
/// "Back" starts this close to the left and right edges.
pub const BACK_INSET: f64 = 30.0;
/// The strip at the bottom edge that belongs to the open programs; what lies above it pulls up
/// all programs.
pub const BOTTOM_INSET: f64 = 32.0;
/// A finger that rests this long before it moves belongs to the program.
const LONG_PRESS: u32 = 250;
/// So much more up than sideways, about 60 degrees.
const STRAIGHT_UP: f64 = 1.7;

pub const FLING: f64 = 0.5;
const PAUSE_MIN_UP: f64 = 40.0;
/// With the dock out of sight a short way up only brings it, a longer one lifts the window: the
/// `taskbar_*_threshold` of Android on tablets, for a screen this high.
pub const DOCK_FROM: f64 = 30.0;
const WINDOW_FROM: f64 = 100.0;
const HOME_FROM: f64 = 180.0;
const WINDOW_CAUGHT: f64 = 300.0;
const TALL: f64 = 800.0;
const MAX_ANGLE_SWITCH: f64 = 15.0;
const MAX_ANGLE_RECENTS: f64 = 45.0;

const BACK_TRIGGER: f64 = 16.0;
const BACK_CANCEL: f64 = 32.0;
const BACK_AGAIN: f64 = 32.0;
/// The arrow stretches until the finger has gone this far.
pub const BACK_STRETCH: f64 = 412.0;

/// The panels come down after this distance.
pub const SHADE_TRIGGER: f64 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Left,
    Right,
    Bottom,
    Top,
    /// The desktop with no window on it: up pulls all programs.
    Desktop,
    /// The dock above the strip: it pulls them too.
    Dock,
    /// All programs: they scroll, and go down with the finger from their upper end.
    Sheet,
    /// The open programs: the row goes sideways, up and down belong to a card.
    Cards,
    /// A notification that has just come: up puts it away, down pulls the list, sideways is its own.
    Banner,
    /// The open shade at the end of its list: up closes it.
    Shade,
}

/// How far the window has gone when the finger is `up` above the edge and the dock came first:
/// late, and then after the finger until it is with it. `scale`: see `gate_scale`.
pub fn lift_after_dock(up: f64, scale: f64) -> f64 {
    let (from, caught) = (WINDOW_FROM * scale, WINDOW_CAUGHT * scale);
    if up <= from {
        return 0.0;
    }
    if up >= caught {
        return up;
    }
    let t = (up - from) / (caught - from);
    // It ends with the speed of the finger.
    let end = (caught - from) / caught;
    caught * (t * t * (3.0 - 2.0 * t) + (t * t * t - t * t) * end)
}

/// The thresholds are for a tablet lying on its side; a lower screen has shorter ways.
pub fn gate_scale(height: f64) -> f64 {
    (height / TALL).clamp(0.4, 1.0)
}

/// The screen of a phone: the shorter side is under 600, where Android has no taskbar. A short way
/// up leads home at once there.
pub fn is_small(width: i32, height: i32) -> bool {
    width.min(height) < 600
}

/// What a movement did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Not decided yet; the program does not see the movement.
    Wait,
    /// It is a gesture from now on: the program loses this finger.
    Take,
    /// It was meant for the program.
    Yield,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Home,
    Recents,
    /// So many windows further back (positive) or forth.
    Switch(i32),
    /// Back to the window it started from.
    Same,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// It never was a gesture.
    None,
    Back(bool),
    Bottom(Target),
    /// The panels from the top edge.
    Shade(bool),
    /// The banner is pushed away.
    Banner(bool),
    /// All programs.
    Apps(bool),
    /// The finger let go of what it moved.
    Free,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackState {
    /// The arrow comes out of the edge.
    Entry,
    /// Letting go means "back".
    Active,
    /// Pulled back towards the edge: letting go means nothing.
    Inactive,
}

/// Speed of a finger: least squares over the last 100 ms, as `VelocityTracker` does.
#[derive(Debug, Default)]
struct Speed {
    points: VecDeque<(u32, f64, f64)>,
}

impl Speed {
    fn add(&mut self, time: u32, x: f64, y: f64) {
        // A finger that stopped and went on starts anew.
        if self.points.back().is_some_and(|p| time.saturating_sub(p.0) > 40) {
            self.points.clear();
        }
        self.points.push_back((time, x, y));
        while self.points.front().is_some_and(|p| time.saturating_sub(p.0) > 100) {
            self.points.pop_front();
        }
    }

    fn at(&self, now: u32) -> (f64, f64) {
        let Some(last) = self.points.back() else { return (0.0, 0.0) };
        if self.points.len() < 2 || now.saturating_sub(last.0) > 40 {
            return (0.0, 0.0);
        }
        let n = self.points.len() as f64;
        let t = |p: &(u32, f64, f64)| -f64::from(last.0.saturating_sub(p.0));
        let mean = self.points.iter().fold((0.0, 0.0, 0.0), |m, p| (m.0 + t(p) / n, m.1 + p.1 / n, m.2 + p.2 / n));
        let mut var = 0.0;
        let mut cov = (0.0, 0.0);
        for p in &self.points {
            let dt = t(p) - mean.0;
            var += dt * dt;
            cov.0 += dt * (p.1 - mean.1);
            cov.1 += dt * (p.2 - mean.2);
        }
        if var < 1e-6 { (0.0, 0.0) } else { (cov.0 / var, cov.1 / var) }
    }
}

/// Whether the finger has paused on its way up: that is how the open programs are asked for.
#[derive(Debug, Default)]
struct Pause {
    previous: Option<f64>,
    paused: bool,
    ever: bool,
    /// It must be meant (`makePauseHarderToTrigger`): slow since then.
    long: bool,
    slow: Option<u32>,
}

impl Pause {
    const VERY_SLOW: f64 = 0.0285;
    const SOMEWHAT_FAST: f64 = 0.285;
    const FAST: f64 = 1.4;
    const DECELERATION: f64 = 0.6;
    const TIMEOUT: u32 = 300;
    const SLOW: f64 = 0.15;
    const LONG_TIMEOUT: u32 = 400;

    fn timeout(&self) -> u32 {
        if self.long { Self::LONG_TIMEOUT } else { Self::TIMEOUT }
    }

    fn add_long(&mut self, velocity: f64, allowed: bool, time: u32) {
        self.slow = (velocity.abs() < Self::SLOW).then(|| self.slow.unwrap_or(time));
        let paused = self.slow.is_some_and(|t| time.saturating_sub(t) >= Self::LONG_TIMEOUT);
        self.set(paused && allowed);
    }

    fn add(&mut self, velocity: f64, allowed: bool) {
        if let Some(prev) = self.previous {
            let (speed, before) = (velocity.abs(), prev.abs());
            let paused = if self.paused {
                speed < Self::FAST || before < Self::FAST
            } else if (velocity < 0.0) != (prev < 0.0) {
                false
            } else {
                (speed < Self::VERY_SLOW && before < Self::VERY_SLOW)
                    || (!self.ever && speed < before * Self::DECELERATION && speed < Self::SOMEWHAT_FAST)
            };
            self.set(paused && allowed);
        }
        self.previous = Some(velocity);
    }

    fn set(&mut self, paused: bool) {
        self.paused = paused;
        self.ever |= paused;
    }
}

#[derive(Debug)]
pub struct NavGesture {
    pub zone: Zone,
    start: (f64, f64),
    last: (f64, f64),
    start_time: u32,
    last_time: u32,
    taken: bool,
    speed: Speed,
    pause: Pause,
    back: BackState,
    /// From this height on it leads home or to the open programs.
    min_up: f64,
    /// Along the dock the finger scrolls its icons.
    scrolls: bool,
    /// Over the desktop: down is the shade.
    shade: bool,
    /// How far the finger went without turning round, and how far since "back" was cancelled.
    run: f64,
    since_cancel: f64,
    /// Since when the finger is where the arrow would turn, and how long it waits there; when the arrow
    /// came, and its state before this one.
    past: Option<(u32, u32)>,
    since: u32,
    was: BackState,
}

impl NavGesture {
    pub fn new(zone: Zone, x: f64, y: f64, time: u32) -> Self {
        let mut speed = Speed::default();
        speed.add(time, x, y);
        Self {
            zone,
            start: (x, y),
            last: (x, y),
            start_time: time,
            last_time: time,
            taken: false,
            speed,
            pause: Pause::default(),
            back: BackState::Entry,
            min_up: 0.0,
            scrolls: false,
            shade: false,
            run: 0.0,
            since_cancel: 0.0,
            past: None,
            since: time,
            was: BackState::Entry,
        }
    }

    /// Over the desktop the shade comes with a finger that goes down (`StatusBarTouchController`).
    pub fn with_shade(mut self) -> Self {
        self.shade = true;
        self
    }

    /// Taken, it is the shade that goes with the finger.
    pub fn pulls_shade(&self) -> bool {
        self.taken && self.shade
    }

    /// The finger lies on a dock with more icons than fit: it scrolls them. Only straight up is a
    /// gesture; the way of a thumb is an arc.
    pub fn over_long_dock(mut self) -> Self {
        self.scrolls = true;
        self
    }

    /// The dock comes first: home and the open programs are further up.
    /// The pause must be longer.
    pub fn with_long_pause(mut self) -> Self {
        self.pause.long = true;
        self
    }

    pub fn behind_dock(mut self, scale: f64) -> Self {
        self.min_up = HOME_FROM * scale;
        self
    }

    pub fn taken(&self) -> bool {
        self.taken
    }

    /// It has not moved for so long that it is a press for the program.
    pub fn rests(&self, now: u32) -> bool {
        !self.taken && now.saturating_sub(self.start_time) > LONG_PRESS
    }

    pub fn start(&self) -> (f64, f64) {
        self.start
    }

    pub fn last_time(&self) -> u32 {
        self.last_time
    }

    /// Movement since the finger came down.
    pub fn moved(&self) -> (f64, f64) {
        (self.last.0 - self.start.0, self.last.1 - self.start.1)
    }

    /// Way of "back" from the edge inwards.
    pub fn inward(&self) -> f64 {
        let dx = self.moved().0;
        (if self.zone == Zone::Right { -dx } else { dx }).max(0.0)
    }

    pub fn back_state(&self) -> BackState {
        self.back
    }

    pub fn paused(&self) -> bool {
        self.pause.paused
    }

    /// Speed now, dp/ms.
    pub fn velocity(&self, now: u32) -> (f64, f64) {
        self.speed.at(now)
    }

    pub fn motion(&mut self, x: f64, y: f64, time: u32) -> Step {
        let before = self.inward();
        self.last = (x, y);
        self.last_time = time;
        self.speed.add(time, x, y);
        let (dx, dy) = self.moved();
        if !self.taken {
            let (ax, ay) = (dx.abs(), dy.abs());
            if ax.max(ay) <= TOUCH_SLOP {
                return Step::Wait;
            }
            let ours = match self.zone {
                Zone::Bottom | Zone::Dock if self.scrolls => -dy > ax * STRAIGHT_UP,
                Zone::Left => dx > ay,
                Zone::Right => -dx > ay,
                // Along the edge or up. A finger resting on an icon of the dock takes the icon.
                Zone::Bottom => ax > ay || dy < 0.0,
                Zone::Top => dy > ax,
                Zone::Banner => ay > ax,
                Zone::Desktop if self.shade => ay > ax,
                Zone::Desktop | Zone::Shade => -dy > ax,
                Zone::Dock | Zone::Sheet => true,
                Zone::Cards => ax > ay,
            };
            if !ours || (self.zone != Zone::Banner && time.saturating_sub(self.start_time) > LONG_PRESS) {
                return Step::Yield;
            }
            self.taken = true;
            self.shade &= dy > 0.0;
            self.since = time;
            self.track(before);
            return Step::Take;
        }
        self.track(before);
        Step::Move
    }

    fn track(&mut self, inward_before: f64) {
        let (dx, dy) = self.moved();
        match self.zone {
            Zone::Bottom => {
                let up = -dy;
                let allowed = up >= PAUSE_MIN_UP.max(self.min_up) && dx.abs() <= up;
                let vy = self.speed.at(self.last_time).1;
                if self.pause.long {
                    self.pause.add_long(vy, allowed, self.last_time);
                } else {
                    self.pause.add(vy, allowed);
                }
            }
            Zone::Left | Zone::Right => self.track_back(self.inward() - inward_before, dy.abs()),
            Zone::Top | Zone::Desktop | Zone::Dock | Zone::Sheet | Zone::Cards | Zone::Shade | Zone::Banner => {}
        }
    }

    fn track_back(&mut self, delta: f64, along: f64) {
        if delta != 0.0 {
            self.run = if self.run == 0.0 || (delta > 0.0) == (self.run > 0.0) { self.run + delta } else { delta };
            self.since_cancel = (self.since_cancel + delta).max(-TOUCH_SLOP);
        }
        let inward = self.inward();
        self.turn_back(inward, along, self.last_time);
    }

    /// The states of the arrow, with the times Android gives each of them, so that it does not
    /// flicker at the threshold.
    fn turn_back(&mut self, inward: f64, along: f64, now: u32) {
        let straight = inward * 2.0 >= along;
        let past = match self.back {
            BackState::Entry => inward > BACK_TRIGGER,
            BackState::Inactive => inward > BACK_TRIGGER && self.since_cancel >= BACK_AGAIN && straight,
            BackState::Active => {
                let off = self.run <= -BACK_CANCEL || !straight || inward < 1.0;
                if off && now.saturating_sub(self.since) > 300 {
                    self.back_becomes(BackState::Inactive);
                    self.since_cancel = 0.0;
                }
                return;
            }
        };
        if !past {
            self.past = None;
            return;
        }
        // The faster the finger, the sooner.
        let v = self.speed.at(now).0.abs();
        let k = ((v - 0.5) / 0.5).clamp(0.0, 1.0);
        let wait = if self.back == BackState::Inactive { 160 } else { (100.0 - 90.0 * k * k * (3.0 - 2.0 * k)) as u32 };
        let (since, wait) = *self.past.get_or_insert((now, wait));
        if now.saturating_sub(since) > wait {
            self.back_becomes(BackState::Active);
        }
    }

    fn back_becomes(&mut self, state: BackState) {
        (self.was, self.back, self.past) = (self.back, state, None);
    }

    pub fn since_cancel(&self) -> f64 {
        self.since_cancel
    }

    /// Away from the edge at the end: a flick means "back" before the arrow has turned.
    fn flicked(&self, now: u32) -> bool {
        let vx = self.speed.at(now).0;
        let speed = if self.zone == Zone::Right { -vx } else { vx };
        self.run > 3.0 * TOUCH_SLOP && speed > 0.05
    }

    /// The arrow leaves at once instead of from where it rests.
    pub fn back_was_flung(&self, now: u32) -> bool {
        let for_so_long = now.saturating_sub(self.since);
        match self.back {
            BackState::Entry | BackState::Inactive => true,
            BackState::Active => self.was == BackState::Entry && for_so_long < 100,
        }
    }

    /// Time passes with the finger still. Returns true when that changed the meaning.
    pub fn tick(&mut self, now: u32) -> bool {
        let (dx, dy) = self.moved();
        if self.zone == Zone::Bottom
            && self.taken
            && !self.pause.paused
            && now.saturating_sub(self.last_time) >= self.pause.timeout()
            && -dy >= PAUSE_MIN_UP.max(self.min_up)
            && dx.abs() <= -dy
        {
            self.pause.set(true);
            return true;
        }
        if self.taken && matches!(self.zone, Zone::Left | Zone::Right) {
            let before = self.back;
            self.turn_back(self.inward(), dy.abs(), now);
            return self.back != before;
        }
        false
    }

    /// The finger is lifted. `pages`: how many windows the row has been moved (positive: to older
    /// ones); `newer`, `older`: how many windows there are on either side.
    pub fn end(&mut self, now: u32, pages: f64, newer: i32, older: i32) -> End {
        if !self.taken {
            return End::None;
        }
        let (vx, vy) = self.speed.at(now);
        let (dx, dy) = self.moved();
        match self.zone {
            Zone::Left | Zone::Right => {
                End::Back(match self.back {
                    BackState::Entry => self.inward() > BACK_TRIGGER || self.flicked(now),
                    BackState::Inactive => self.flicked(now),
                    BackState::Active => true,
                })
            }
            Zone::Banner if dy < 0.0 => End::Banner(vy < -FLING || (dy < -SHADE_TRIGGER && vy < FLING)),
            Zone::Top | Zone::Banner => End::Shade(vy > FLING || (dy > SHADE_TRIGGER && vy > -FLING)),
            Zone::Sheet | Zone::Cards | Zone::Shade => End::Free,
            Zone::Desktop if self.shade => End::Shade(vy > FLING || (dy > SHADE_TRIGGER && vy > -FLING)),
            Zone::Desktop | Zone::Dock => End::Apps(vy < -FLING || (dy < -PAUSE_MIN_UP * 2.0 && vy < FLING)),
            Zone::Bottom => End::Bottom(self.bottom_target(vx, vy, dx, dy, pages, newer, older)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn bottom_target(&self, vx: f64, vy: f64, dx: f64, dy: f64, pages: f64, newer: i32, older: i32) -> Target {
        let fling_x = vx.abs() > FLING && dx.abs() > TOUCH_SLOP;
        let page = if fling_x {
            let mut whole = if vx > 0.0 { pages.floor() as i32 + 1 } else { pages.ceil() as i32 - 1 };
            // A row caught on its way to a window: one more flick is one more window from there.
            if whole == 0 && (dx > 0.0) == (vx > 0.0) {
                whole = if vx > 0.0 { 1 } else { -1 };
            }
            whole.clamp(-newer, older)
        } else {
            (pages.round() as i32).clamp(-newer, older)
        };
        let to_other = page != 0;
        let angle = dy.abs().atan2(dx.abs()).to_degrees();
        let paused = self.pause.paused;

        if !to_other && -dy < self.min_up {
            return Target::Same;
        }
        if !paused && vy.abs() > FLING {
            if to_other && angle > MAX_ANGLE_SWITCH && angle <= MAX_ANGLE_RECENTS {
                return Target::Recents;
            }
            if to_other && angle <= MAX_ANGLE_SWITCH {
                return Target::Switch(page);
            }
            return if vy < 0.0 { Target::Home } else { Target::Same };
        }
        if to_other && (fling_x || !paused) {
            if angle <= MAX_ANGLE_SWITCH {
                return Target::Switch(page);
            } else if angle <= MAX_ANGLE_RECENTS {
                return Target::Recents;
            }
        }
        if paused {
            Target::Recents
        } else if vy < 0.0 && -dy > dx.abs() {
            Target::Home
        } else {
            Target::Same
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finger that goes through `points` (x, y, ms since the last one), 8 ms between events.
    fn drag(zone: Zone, from: (f64, f64), points: &[(f64, f64, u32)]) -> (NavGesture, u32, Vec<Step>) {
        let mut g = NavGesture::new(zone, from.0, from.1, 1000);
        let (mut at, mut t) = (from, 1000);
        let mut steps = Vec::new();
        for (x, y, ms) in points {
            let n = (ms / 8).max(1);
            for i in 1..=n {
                let k = f64::from(i) / f64::from(n);
                t += 8;
                g.tick(t);
                let to = (at.0 + (x - at.0) * k, at.1 + (y - at.1) * k);
                if to != g.last {
                    steps.push(g.motion(to.0, to.1, t));
                }
            }
            at = (*x, *y);
        }
        (g, t, steps)
    }

    fn bottom(points: &[(f64, f64, u32)], pages: f64) -> End {
        let (mut g, t, _) = drag(Zone::Bottom, (600.0, 790.0), points);
        g.end(t, pages, 1, 3)
    }

    #[test]
    fn a_quick_swipe_up_goes_home() {
        assert_eq!(bottom(&[(605.0, 500.0, 150)], 0.0), End::Bottom(Target::Home));
        // Slowly and without stopping too.
        assert_eq!(bottom(&[(600.0, 560.0, 700)], 0.0), End::Bottom(Target::Home));
    }

    #[test]
    fn with_the_dock_away_a_short_way_up_only_brings_it() {
        let behind = |points: &[(f64, f64, u32)]| {
            let mut g = NavGesture::new(Zone::Bottom, 600.0, 790.0, 1000).behind_dock(1.0);
            let (mut at, mut t) = ((600.0, 790.0), 1000);
            for (x, y, ms) in points {
                let n = (ms / 8).max(1);
                for i in 1..=n {
                    let k = f64::from(i) / f64::from(n);
                    t += 8;
                    g.tick(t);
                    let to = (at.0 + (x - at.0) * k, at.1 + (y - at.1) * k);
                    if to != g.last {
                        g.motion(to.0, to.1, t);
                    }
                }
                at = (*x, *y);
            }
            g.end(t, 0.0, 1, 3)
        };
        assert_eq!(behind(&[(600.0, 700.0, 90)]), End::Bottom(Target::Same));
        assert_eq!(behind(&[(600.0, 680.0, 200), (600.0, 680.0, 400)]), End::Bottom(Target::Same));
        assert_eq!(behind(&[(600.0, 520.0, 150)]), End::Bottom(Target::Home));
        assert_eq!(behind(&[(600.0, 560.0, 200), (600.0, 560.0, 400)]), End::Bottom(Target::Recents));
        // Along the edge the neighbour comes as always.
        let mut g = NavGesture::new(Zone::Bottom, 600.0, 790.0, 1000).behind_dock(1.0);
        for i in 1..=10u32 {
            g.motion(600.0 + 20.0 * f64::from(i), 788.0, 1000 + 8 * i);
        }
        assert_eq!(g.end(1080, 0.2, 1, 3), End::Bottom(Target::Switch(1)));
    }

    #[test]
    fn the_window_waits_for_the_dock_and_then_catches_up() {
        assert_eq!(lift_after_dock(90.0, 1.0), 0.0);
        assert_eq!(lift_after_dock(300.0, 1.0), 300.0);
        assert_eq!(lift_after_dock(350.0, 1.0), 350.0);
        let mut before = 0.0;
        for up in 100..=320 {
            let now = lift_after_dock(f64::from(up), 1.0);
            assert!(now >= before && now - before < 4.0, "{up}: {before} -> {now}");
            before = now;
        }
    }

    #[test]
    fn the_dock_and_the_desktop_pull_up_all_programs() {
        for zone in [Zone::Dock, Zone::Desktop] {
            let (mut g, t, _) = drag(zone, (600.0, 740.0), &[(600.0, 500.0, 200)]);
            assert_eq!(g.end(t, 0.0, 0, 0), End::Apps(true));
            let (mut g, t, _) = drag(zone, (600.0, 740.0), &[(600.0, 500.0, 200), (600.0, 700.0, 100)]);
            assert_eq!(g.end(t, 0.0, 0, 0), End::Apps(false));
        }
    }

    #[test]
    fn along_a_long_dock_the_finger_scrolls_and_up_it_pulls_all_programs() {
        let step = |x: f64, y: f64, long: bool| {
            // The lower edge of the icons lies in the strip where sideways is another window.
            let of = |zone| {
                let g = NavGesture::new(zone, 200.0, 880.0, 1000);
                let mut g = if long { g.over_long_dock() } else { g };
                g.motion(x, y, 1030)
            };
            assert_eq!(of(Zone::Dock), of(Zone::Bottom));
            of(Zone::Dock)
        };
        assert_eq!(step(180.0, 876.0, true), Step::Yield);
        // A thumb: as much up as sideways, or down.
        assert_eq!(step(186.0, 866.0, true), Step::Yield);
        assert_eq!(step(190.0, 892.0, true), Step::Yield);
        assert_eq!(step(204.0, 860.0, true), Step::Take);
        assert_eq!(step(180.0, 876.0, false), Step::Take);
    }

    #[test]
    fn the_row_of_cards_goes_sideways_only() {
        let (_, _, steps) = drag(Zone::Cards, (600.0, 400.0), &[(500.0, 405.0, 100)]);
        assert!(steps.contains(&Step::Take));
        let (_, _, steps) = drag(Zone::Cards, (600.0, 400.0), &[(605.0, 300.0, 100)]);
        assert!(steps.contains(&Step::Yield));
    }

    #[test]
    fn a_pause_on_the_way_shows_the_open_programs() {
        assert_eq!(bottom(&[(600.0, 560.0, 250), (600.0, 555.0, 200), (600.0, 555.0, 80)], 0.0), End::Bottom(Target::Recents));
        // Held still: decided while the finger rests.
        let (g, _, _) = drag(Zone::Bottom, (600.0, 790.0), &[(600.0, 600.0, 200), (600.0, 600.0, 400)]);
        assert!(g.paused());
        // Too low for that: nothing.
        let (g, _, _) = drag(Zone::Bottom, (600.0, 790.0), &[(600.0, 765.0, 200), (600.0, 765.0, 400)]);
        assert!(!g.paused());
    }

    #[test]
    fn a_pinned_program_needs_a_longer_pause() {
        let up = |g: &mut NavGesture| {
            for i in 1..=20u32 {
                g.motion(600.0, 799.0 - f64::from(i) * 10.0, 1000 + i * 8);
            }
        };
        let mut g = NavGesture::new(Zone::Bottom, 600.0, 799.0, 1000).with_long_pause();
        up(&mut g);
        assert!(!g.paused() && !g.tick(1160 + 350) && g.tick(1160 + 410) && g.paused());
        // Creeping counts as a pause too, after the same time.
        let mut g = NavGesture::new(Zone::Bottom, 600.0, 799.0, 1000).with_long_pause();
        up(&mut g);
        let mut since = None;
        for i in 1..=80u32 {
            g.motion(600.0, 599.0 - f64::from(i) * 0.5, 1160 + i * 8);
            if g.paused() {
                since = Some(i * 8);
                break;
            }
        }
        assert!(since.is_some_and(|t| (400..600).contains(&t)), "{since:?}");
    }

    #[test]
    fn a_pause_and_a_flick_up_still_goes_home() {
        let end = bottom(&[(600.0, 600.0, 200), (600.0, 600.0, 400), (600.0, 250.0, 120)], 0.0);
        assert_eq!(end, End::Bottom(Target::Home));
    }

    #[test]
    fn pulled_back_down_nothing_changes() {
        assert_eq!(bottom(&[(600.0, 600.0, 200), (600.0, 780.0, 150)], 0.0), End::Bottom(Target::Same));
    }

    #[test]
    fn along_the_edge_switches_programs() {
        assert_eq!(bottom(&[(760.0, 780.0, 120)], 0.12), End::Bottom(Target::Switch(1)));
        assert_eq!(bottom(&[(440.0, 788.0, 120)], -0.12), End::Bottom(Target::Switch(-1)));
        // Slowly, less than half of the way: it returns; more than half: it goes.
        assert_eq!(bottom(&[(900.0, 789.0, 900), (900.0, 789.0, 60)], 0.3), End::Bottom(Target::Same));
        assert_eq!(bottom(&[(1200.0, 789.0, 1500), (1200.0, 789.0, 60)], 0.6), End::Bottom(Target::Switch(1)));
        // The row was still on its way here: one further. Pulled back: it stays.
        assert_eq!(bottom(&[(440.0, 788.0, 120)], 0.45), End::Bottom(Target::Switch(-1)));
        assert_eq!(bottom(&[(900.0, 789.0, 200), (800.0, 789.0, 80)], 0.4), End::Bottom(Target::Same));
        // Sloping: the open programs.
        assert_eq!(bottom(&[(800.0, 670.0, 200)], 0.2), End::Bottom(Target::Recents));
        // No older program: it stays.
        let (mut g, t, _) = drag(Zone::Bottom, (600.0, 790.0), &[(760.0, 789.0, 120)]);
        assert_eq!(g.end(t, 0.05, 0, 0), End::Bottom(Target::Same));
    }

    #[test]
    fn back_from_both_edges_and_its_cancelling() {
        let back = |zone, from, points: &[(f64, f64, u32)]| {
            let (mut g, t, _) = drag(zone, from, points);
            (g.back_state(), g.end(t, 0.0, 0, 0))
        };
        assert_eq!(back(Zone::Left, (3.0, 400.0), &[(80.0, 405.0, 200)]), (BackState::Active, End::Back(true)));
        assert_eq!(back(Zone::Right, (1277.0, 400.0), &[(1200.0, 405.0, 200)]), (BackState::Active, End::Back(true)));
        // Pulled back by 32: cancelled; out again and a moment there: on.
        assert_eq!(back(Zone::Left, (3.0, 400.0), &[(120.0, 400.0, 200), (70.0, 400.0, 200)]).1, End::Back(false));
        let again = [(120.0, 400.0, 200), (70.0, 400.0, 300), (120.0, 400.0, 200), (120.0, 400.0, 200)];
        assert_eq!(back(Zone::Left, (3.0, 400.0), &again), (BackState::Active, End::Back(true)));
        // A short slow pull is nothing.
        assert_eq!(back(Zone::Left, (3.0, 400.0), &[(16.0, 400.0, 400), (16.0, 400.0, 60)]).1, End::Back(false));
    }

    #[test]
    fn a_scroll_or_a_long_press_at_the_edge_belongs_to_the_program() {
        let steps = |zone, from, points: &[(f64, f64, u32)]| drag(zone, from, points).2;
        let s = steps(Zone::Left, (10.0, 400.0), &[(14.0, 300.0, 200)]);
        assert!(s.contains(&Step::Yield) && !s.contains(&Step::Take), "{s:?}");
        let s = steps(Zone::Bottom, (600.0, 760.0), &[(600.0, 760.0, 400), (600.0, 700.0, 100)]);
        assert_eq!(s.iter().find(|s| **s != Step::Wait), Some(&Step::Yield));
        let s = steps(Zone::Bottom, (600.0, 760.0), &[(600.0, 700.0, 100)]);
        assert_eq!(s.iter().find(|s| **s != Step::Wait), Some(&Step::Take));
    }

    #[test]
    fn panels_come_from_the_top_and_programs_from_the_desktop() {
        let end = |zone, from, to: (f64, f64, u32)| {
            let (mut g, t, _) = drag(zone, from, &[to]);
            g.end(t, 0.0, 0, 0)
        };
        assert_eq!(end(Zone::Top, (900.0, 5.0), (905.0, 200.0, 200)), End::Shade(true));
        assert_eq!(end(Zone::Desktop, (600.0, 500.0), (600.0, 300.0, 150)), End::Apps(true));
        // Down over the desktop: the shade, if it may come.
        let down = |to: (f64, f64)| {
            let mut g = NavGesture::new(Zone::Desktop, 600.0, 300.0, 1000).with_shade();
            let step = g.motion(to.0, to.1, 1050);
            g.motion(to.0, to.1, 1100);
            (step, g.pulls_shade(), g.end(1100, 0.0, 0, 0))
        };
        assert_eq!(down((610.0, 420.0)), (Step::Take, true, End::Shade(true)));
        assert_eq!(down((610.0, 120.0)), (Step::Take, false, End::Apps(true)));
        assert_eq!(down((700.0, 320.0)).0, Step::Yield);
        assert_eq!(NavGesture::new(Zone::Desktop, 600.0, 300.0, 0).motion(600.0, 420.0, 50), Step::Yield);
        assert_eq!(end(Zone::Desktop, (600.0, 500.0), (600.0, 470.0, 400)), End::Apps(false));
    }
}
