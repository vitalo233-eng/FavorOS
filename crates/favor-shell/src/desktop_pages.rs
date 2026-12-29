//! The pages of the desktop under a finger.
//!
//! Ported from Launcher3 of Android 17 (`PagedView`, `Workspace`, `OverScroll`,
//! `SpringLoadedDragController`), Copyright The Android Open Source Project, Apache License 2.0.

use std::time::{Duration, Instant};

/// Columns are numbered `PAGE_COLS * page + column`.
pub const PAGE_COLS: u32 = 100;
pub const MOST_PAGES: u32 = 10;
/// A page comes by itself.
const TURNS: Duration = Duration::from_millis(750);
/// Speeds in dp/s.
const FLING: f32 = 500.0;
const SLOWEST_FLING: f32 = 250.0;
const SLOWEST_SNAP: f32 = 1500.0;
/// Shares of the page.
const FAR: f32 = 0.4;
const RETURNS: f32 = 0.33;
const DAMP: f32 = 0.07;
/// The speed is that of the last movements.
const LATELY: u32 = 100;
/// An icon carried to the side is held there so long before the page turns.
pub const TURN_AFTER: Duration = Duration::from_millis(500);

/// While an icon is carried the pages are smaller and the next ones are seen at the sides
/// (`SpringLoadedState`, `DeviceProfile.getWorkspaceSpringLoadScale`).
const SHRINKS: Duration = Duration::from_millis(150);
const NEXT_SEEN: f32 = 48.0;
/// `dynamic_grid_drop_target_size`
pub const DROP_BAR: f32 = 56.0;

#[derive(Debug, Clone, Copy, Default)]
pub struct Shrink {
    small: bool,
    from: f32,
    since: Option<Instant>,
    /// 0: as always, 1: small.
    at: f32,
}

impl Shrink {
    pub fn at(&self) -> f32 {
        self.at
    }

    pub fn moves(&self) -> bool {
        self.since.is_some()
    }

    /// One frame. Returns true if the size is another one now.
    pub fn tick(&mut self, small: bool, animate: bool, now: Instant) -> bool {
        if small != self.small {
            (self.small, self.from, self.since) = (small, self.at, Some(now));
        }
        let Some(since) = self.since else { return false };
        let t = (now.saturating_duration_since(since).as_secs_f32() / SHRINKS.as_secs_f32()).min(1.0);
        let t = if animate { t } else { 1.0 };
        let to = if self.small { 1.0 } else { 0.0 };
        self.at = self.from + (to - self.from) * (1.0 - (1.0 - t).powi(2));
        if t >= 1.0 {
            self.since = None;
        }
        true
    }

    /// The size of a page `page_w` wide with an area `h` high, and which part of what it loses is
    /// over it: there the places to remove it to have their room.
    pub fn scale(&self, page_w: f32, h: f32) -> (f32, f32) {
        let part = |all: f32, less: f32| (all - less) / all.max(1.0);
        let small = part(page_w, 2.0 * NEXT_SEEN).min(part(h, DROP_BAR)).clamp(0.6, 1.0);
        let over = (DROP_BAR / (h * (1.0 - small)).max(1.0)).clamp(0.5, 1.0);
        (1.0 - (1.0 - small) * self.at, over)
    }
}

#[derive(Debug, Clone, Copy)]
struct Snap {
    from: f32,
    since: Instant,
    takes: Duration,
}

#[derive(Debug)]
struct Pull {
    start: f32,
    /// How far the page was aside when the finger took it.
    base: f32,
    seen: Vec<(u32, f32)>,
}

#[derive(Debug, Default)]
pub struct Pages {
    /// The page that is shown, or comes.
    pub page: u32,
    /// How far it stands aside of its place.
    x: f32,
    snap: Option<Snap>,
    pull: Option<Pull>,
    /// An icon is held at this side.
    turn: Option<(i32, Instant)>,
}

/// Past the first or the last page it goes a little way (`OverScroll.dampedScroll`).
fn damped(way: f32, page_w: f32) -> f32 {
    let f = way / page_w;
    let curve = (f.abs() - 1.0).powi(3) + 1.0;
    DAMP * page_w * curve.clamp(0.0, 1.0).copysign(f)
}

/// How long a page flung at `speed` goes on `way` (`snapToPageWithVelocity`).
fn snap_time(way: f32, speed: f32, page_w: f32) -> Duration {
    if speed.abs() < SLOWEST_FLING {
        return TURNS;
    }
    let half = page_w / 2.0;
    let ratio = (way.abs() / page_w).min(1.0);
    let distance = half + half * ((ratio - 0.5) * 0.3 * std::f32::consts::FRAC_PI_2).sin();
    Duration::from_secs_f32(4.0 * distance / speed.abs().max(SLOWEST_SNAP))
}

impl Pages {
    pub fn x(&self) -> f32 {
        self.x
    }

    pub fn moves(&self) -> bool {
        self.snap.is_some() || self.turn.is_some()
    }

    pub fn is_turning(&self) -> bool {
        self.snap.is_some()
    }

    pub fn take(&mut self, x: f32, time: u32) {
        self.snap = None;
        self.pull = Some(Pull { start: x, base: self.x, seen: vec![(time, x)] });
    }

    pub fn pull(&mut self, x: f32, time: u32, page_w: f32, pages: u32) {
        let Some(p) = self.pull.as_mut() else { return };
        p.seen.retain(|(t, _)| time.wrapping_sub(*t) <= LATELY);
        p.seen.push((time, x));
        let x = p.base + x - p.start;
        let most = self.page as f32 * page_w;
        let least = -(pages.saturating_sub(self.page + 1) as f32) * page_w;
        self.x = if x > most {
            most + damped(x - most, page_w)
        } else if x < least {
            least + damped(x - least, page_w)
        } else {
            x
        };
    }

    /// The finger is up: the page to go to and how long that takes. `None`: nothing was pulled.
    pub fn let_go(&mut self, time: u32, page_w: f32, pages: u32) -> Option<(u32, Duration)> {
        let p = self.pull.take()?;
        let last = p.seen.last()?.1;
        let way = last - p.start;
        let speed = p
            .seen
            .iter()
            .find(|(t, _)| time.wrapping_sub(*t) <= LATELY)
            .map_or(0.0, |(t, x)| (last - x) * 1000.0 / time.wrapping_sub(*t).max(1) as f32);
        let flung = speed.abs() > FLING;
        let left = if flung { speed < 0.0 } else { way < 0.0 };
        let goes = (flung || way.abs() > page_w * FAR)
            && !(flung && way.abs() > page_w * RETURNS && (speed < 0.0) != (way < 0.0));
        let to = match (goes, left) {
            (true, false) if self.page > 0 => self.page - 1,
            (true, true) if self.page + 1 < pages => self.page + 1,
            _ => self.page,
        };
        let rest = self.x + (to as f32 - self.page as f32) * page_w;
        Some((to, snap_time(rest, if goes { speed } else { 0.0 }, page_w)))
    }

    /// Something else took the finger: the nearest page.
    pub fn cancel(&mut self, page_w: f32, pages: u32) -> Option<u32> {
        self.pull.take()?;
        let at = self.page as f32 - self.x / page_w;
        Some((at.round().max(0.0) as u32).min(pages.saturating_sub(1)))
    }

    /// Page `to` is the one now and comes to its place.
    pub fn go(&mut self, to: u32, page_w: f32, takes: Option<Duration>, now: Instant) {
        self.x += (to as f32 - self.page as f32) * page_w;
        self.page = to;
        self.pull = None;
        self.snap = takes.filter(|_| self.x.abs() >= 0.5).map(|takes| Snap { from: self.x, since: now, takes });
        if self.snap.is_none() {
            self.x = 0.0;
        }
    }

    /// The shown page is another one now and comes in from `x`.
    pub fn comes_from(&mut self, x: f32, animate: bool, now: Instant) {
        self.pull = None;
        self.x = if animate { x } else { 0.0 };
        self.snap = animate.then_some(Snap { from: x, since: now, takes: TURNS });
    }

    /// An icon is carried at the side `dir`, or at none (0).
    pub fn held_at(&mut self, dir: i32, now: Instant) {
        self.turn = match self.turn {
            _ if dir == 0 => None,
            Some((d, since)) if d == dir => Some((d, since)),
            _ => Some((dir, now)),
        };
    }

    /// One frame. Returns the side to which the page is to be turned for the carried icon.
    pub fn tick(&mut self, now: Instant) -> Option<i32> {
        if let Some(s) = self.snap {
            let t = now.saturating_duration_since(s.since).as_secs_f32() / s.takes.as_secs_f32().max(0.001);
            self.x = s.from * (1.0 - t.min(1.0)).powi(5);
            if t >= 1.0 {
                (self.x, self.snap) = (0.0, None);
            }
        }
        // It starts anew when the icon is moved again.
        self.turn.take_if(|(_, since)| now.saturating_duration_since(*since) >= TURN_AFTER).map(|(dir, _)| dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pulled(page: u32, steps: &[(u32, f32)]) -> (Pages, Option<u32>) {
        let mut p = Pages { page, ..Pages::default() };
        p.take(steps[0].1, steps[0].0);
        for (t, x) in steps {
            p.pull(*x, *t, 400.0, 3);
        }
        let to = p.let_go(steps.last().unwrap().0, 400.0, 3).map(|(to, _)| to);
        (p, to)
    }

    #[test]
    fn the_pages_shrink_for_a_carried_icon_and_come_back() {
        let (mut s, now) = (Shrink::default(), Instant::now());
        assert!(!s.tick(false, true, now) && s.scale(400.0, 800.0).0 == 1.0);
        s.tick(true, true, now);
        s.tick(true, true, now + SHRINKS / 2);
        assert!(s.moves() && s.scale(400.0, 800.0).0 < 1.0 && s.scale(400.0, 800.0).0 > 0.76);
        s.tick(true, true, now + SHRINKS);
        assert!(!s.moves() && (s.scale(400.0, 800.0).0 - 0.76).abs() < 0.001, "48 dp of the next page at each side");
        let (k, over) = s.scale(1200.0, 300.0);
        assert!(300.0 * (1.0 - k) * over > DROP_BAR - 1.0, "on a low screen too there is room over it");
        s.tick(false, false, now + SHRINKS);
        assert_eq!(s.scale(400.0, 800.0).0, 1.0);
    }

    #[test]
    fn a_pull_turns_the_page_as_in_android() {
        // Slow: from four tenths of the page on.
        assert_eq!(pulled(0, &[(0, 300.0), (500, 150.0), (900, 150.0)]).1, Some(0));
        assert_eq!(pulled(0, &[(0, 300.0), (500, 130.0), (900, 130.0)]).1, Some(1));
        // A flick is enough.
        assert_eq!(pulled(1, &[(0, 300.0), (50, 250.0)]).1, Some(2));
        assert_eq!(pulled(1, &[(0, 300.0), (50, 350.0)]).1, Some(0));
        // Far, then flung back: it stays.
        assert_eq!(pulled(1, &[(0, 390.0), (400, 100.0), (800, 100.0), (850, 160.0)]).1, Some(1));
        // Past the end it only gives way a little.
        let (p, to) = pulled(2, &[(0, 390.0), (500, 0.0), (900, 0.0)]);
        assert_eq!(to, Some(2));
        assert!((-28.0..-10.0).contains(&p.x()), "{}", p.x());
    }

    #[test]
    fn the_page_comes_from_where_it_was() {
        let now = Instant::now();
        let mut p = Pages::default();
        p.take(300.0, 0);
        p.pull(200.0, 300, 400.0, 2);
        p.go(1, 400.0, Some(TURNS), now);
        assert_eq!((p.page, p.x()), (1, 300.0));
        p.tick(now + TURNS / 2);
        assert!(p.x() > 0.0 && p.x() < 30.0);
        p.tick(now + TURNS);
        assert!(p.x() == 0.0 && !p.moves());
        // A quick flick is shorter than a page that comes by itself.
        assert!(snap_time(300.0, 3000.0, 400.0) < Duration::from_millis(400));
        assert_eq!(snap_time(300.0, 0.0, 400.0), TURNS);
    }

    #[test]
    fn an_icon_held_at_the_side_turns_the_page_once() {
        let now = Instant::now();
        let mut p = Pages::default();
        p.held_at(1, now);
        p.held_at(1, now + Duration::from_millis(300));
        assert_eq!(p.tick(now + Duration::from_millis(400)), None);
        assert_eq!(p.tick(now + TURN_AFTER), Some(1));
        assert_eq!(p.tick(now + TURN_AFTER * 3), None);
    }
}
