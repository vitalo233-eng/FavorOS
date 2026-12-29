//! How the cards of the recent windows move in tablet mode.
//!
//! Ported from the Android Open Source Project (Apache License 2.0), Launcher3:
//! `TaskViewDismissTouchController` and `RecentsDismissUtils` with the springs of
//! `quickstep/res/values/config.xml`. A card holds on to its place until it is pulled hard enough, the
//! row shrinks a little meanwhile; let go, the card flies off or falls back and knocks its neighbours.

use std::collections::HashMap;

/// `expressive_dismiss_task_trans_y`, `_x`, the detaching and `swipe_up_rect_scale`: stiffness, damping.
const UP: (f32, f32) = (850.0, 0.65);
const ASIDE: (f32, f32) = (2800.0, 0.8);
const LOOSE: (f32, f32) = (800.0, 0.95);
const SHRINK: (f32, f32) = (200.0, 0.75);
const GROW: (f32, f32) = (400.0, 1.0);
/// A new touch does not wait for what still moves (`speedUpSpringsToEnd`).
const HURRY: (f32, f32) = (100_000.0, 1.0);
/// The more so the further a neighbour is.
const NEIGHBOUR_DAMPING: f32 = 0.15;
/// `task_dismiss_detach_threshold`, and how much of the way a card goes along before it.
const DETACH: f32 = 72.0;
const ATTACHED: f32 = 0.35;
/// The part of the way out beyond which a card does not come back.
const GONE: f32 = 0.5;
const SCALE_HELD: f32 = 0.9875;
const SCALE_GONE: f32 = 0.975;
/// Downwards the card grows to the whole screen (`TaskViewLaunchTouchController`): the part of the
/// way from which it opens.
const LAUNCH: f32 = 0.5;
/// dp per ms.
const FLING: f32 = 1.0;

#[derive(Debug, Clone, Copy, Default)]
struct Spring {
    pos: f32,
    to: f32,
    speed: f32,
}

impl Spring {
    fn at(pos: f32) -> Self {
        Self { pos, to: pos, speed: 0.0 }
    }

    /// True while it moves.
    fn advance(&mut self, (stiffness, damping): (f32, f32), near: f32, seconds: f32) -> bool {
        if self.rests(near) {
            (self.pos, self.speed) = (self.to, 0.0);
            return false;
        }
        let w = stiffness.sqrt();
        let n = (seconds * (w * 20.0).max(1000.0)).ceil().max(1.0);
        let dt = seconds / n;
        for _ in 0..n as usize {
            self.speed += (stiffness * (self.to - self.pos) - 2.0 * damping * w * self.speed) * dt;
            self.pos += self.speed * dt;
        }
        true
    }

    fn rests(&self, near: f32) -> bool {
        (self.pos - self.to).abs() < near && self.speed.abs() < near * 20.0
    }
}

/// `Interpolators.ZOOM_IN`: as if the card came nearer.
fn zoom_in(v: f32) -> f32 {
    const FOCAL: f32 = 0.35;
    let out = |x: f32| (1.0 - FOCAL / (FOCAL + x)) / (1.0 - FOCAL / (FOCAL + 1.0));
    1.0 - out(1.0 - v.clamp(0.0, 1.0)).powi(6)
}

/// The card under the finger.
#[derive(Debug, Clone, Copy)]
struct Pull {
    id: u64,
    /// Where it was when it was taken.
    from: f32,
    way: f32,
    /// How far down the card fills the screen.
    down: f32,
    /// The way of the finger with that, and whether the card has let go of its place.
    raw: f32,
    loose: bool,
    /// What is left of the jump when it let go.
    gap: Spring,
}

impl Pull {
    fn follow(raw: f32, loose: bool) -> f32 {
        if raw > 0.0 {
            0.0
        } else if loose {
            raw
        } else {
            raw * ATTACHED
        }
    }
}

/// A card that fell back into its place knocks the others.
#[derive(Debug, Clone, Copy)]
struct Knock {
    id: u64,
    spring: Spring,
    least: f32,
    started: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Release {
    Away,
    Open,
    Back,
}

#[derive(Debug, Default)]
pub(crate) struct CardMotions {
    /// Offset of each card from its place.
    cards: HashMap<u64, (Spring, Spring)>,
    pull: Option<Pull>,
    knock: Option<Knock>,
    /// The place in the row where a card went out of it: the next ones close up.
    hole: Option<usize>,
    /// How much smaller the row is, in thousandths: springs do not care for small numbers.
    shrink: Spring,
    /// The card that grows to the whole screen, and how far it is, in thousandths.
    grown: Option<u64>,
    grow: Spring,
    hurry: bool,
    felt: bool,
}

impl CardMotions {
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn offset(&self, id: u64) -> (f32, f32) {
        self.cards.get(&id).map_or((0.0, 0.0), |(x, y)| (x.pos, y.pos))
    }

    pub(crate) fn scale(&self) -> f32 {
        1.0 - self.shrink.pos / 1000.0
    }

    /// The card on its way to the whole screen, `0..=1`.
    pub(crate) fn growing(&self) -> Option<(u64, f32)> {
        self.grown.map(|id| (id, zoom_in(self.grow.pos / 1000.0)))
    }

    /// A card passed the point of no return, there or back.
    pub(crate) fn take_felt(&mut self) -> bool {
        std::mem::take(&mut self.felt)
    }

    /// The places have changed: each card stays where it is seen and goes to its new one.
    pub(crate) fn moved(&mut self, id: u64, dx: f32, dy: f32) {
        let (x, y) = self.cards.entry(id).or_default();
        x.pos += dx;
        y.pos += dy;
    }

    pub(crate) fn closed(&mut self, hole: usize) {
        self.hole = Some(hole);
    }

    pub(crate) fn retain(&mut self, there: impl Fn(u64) -> bool) {
        self.cards.retain(|id, _| there(*id));
        self.pull = self.pull.filter(|p| there(p.id));
    }

    /// A finger came down: what still moves gets there at once.
    pub(crate) fn hasten(&mut self) {
        self.hurry = self.cards.values().any(|(x, y)| !x.rests(0.3) || !y.rests(0.3));
    }

    /// `way`: how far up the card is out of sight; `down`: how far down it fills the screen.
    pub(crate) fn take(&mut self, id: u64, way: f32, down: f32) {
        let y = self.offset(id).1;
        let loose = y < -DETACH;
        self.knock = None;
        self.pull = Some(Pull { id, from: y, way, down: down.max(1.0), raw: y, loose, gap: Spring { pos: y - Pull::follow(y, loose), ..Spring::default() } });
        self.place_pulled();
    }

    pub(crate) fn pull(&mut self, dy: f32) {
        let Some(p) = &mut self.pull else { return };
        p.raw = (dy + p.from).max(-p.way);
        let part = (p.raw / p.down).clamp(0.0, 1.0);
        if part > 0.0 || self.grown == Some(p.id) {
            self.felt |= (part > LAUNCH) != (self.grow.pos > LAUNCH * 1000.0);
            self.grown = Some(p.id);
            self.grow = Spring::at(part * 1000.0);
        }
        let loose = p.raw < -DETACH;
        if loose != p.loose {
            p.gap.pos += Pull::follow(p.raw, p.loose) - Pull::follow(p.raw, loose);
            p.loose = loose;
        }
        // The row shrinks as the card begins to move, and again once it will go.
        let part = -dy / p.way;
        let between = |a: f32, b: f32| ((part - a) / (b - a)).clamp(0.0, 1.0);
        let scale = 1.0 + (SCALE_HELD - 1.0) * between(0.0, 0.2) + (SCALE_GONE - SCALE_HELD) * between(0.5, 0.575);
        self.shrink = Spring::at((1.0 - scale) * 1000.0);
        self.place_pulled();
    }

    fn place_pulled(&mut self) {
        let Some(p) = self.pull else { return };
        let to = Pull::follow(p.raw, p.loose) + p.gap.pos;
        let y = &mut self.cards.entry(p.id).or_default().1;
        self.felt |= (y.pos < -GONE * p.way) != (to < -GONE * p.way);
        *y = Spring::at(to);
    }

    /// `v`: dp per ms, up is negative; `height` of the card.
    pub(crate) fn let_go(&mut self, v: f32, height: f32) -> Release {
        let Some(p) = self.pull.take() else { return Release::Back };
        self.shrink.to = 0.0;
        if self.grown == Some(p.id) && self.grow.pos > 0.0 {
            let open = v > FLING || (self.grow.pos > LAUNCH * 1000.0 && v >= -FLING);
            self.grow.to = if open { 1000.0 } else { 0.0 };
            self.grow.speed = (v * 1000.0 / p.down * 1000.0).clamp(-8000.0, 8000.0);
            self.hurry = false;
            return if open { Release::Open } else { Release::Back };
        }
        let y = &mut self.cards.entry(p.id).or_default().1;
        let away = v < -FLING || (y.pos < -GONE * p.way && v <= FLING);
        let least = if v == 0.0 { 0.0 } else { height };
        y.speed = (v * 1000.0).abs().max(least) * v.signum();
        self.hurry = false;
        if away {
            return Release::Away;
        }
        y.to = 0.0;
        self.knock = Some(Knock { id: p.id, spring: Spring::default(), least, started: false });
        Release::Back
    }

    /// The card flies out; true once it is out of sight.
    pub(crate) fn fly(&mut self, id: u64, way: f32, seconds: f32) -> bool {
        let y = &mut self.cards.entry(id).or_default().1;
        y.to = -way;
        let before = y.pos < -GONE * way;
        y.advance(UP, 0.3, seconds);
        self.felt |= before != (y.pos < -GONE * way);
        if y.pos > -way + 0.5 {
            return false;
        }
        *y = Spring::at(-way);
        true
    }

    /// Moves all but the cards `out` (flying off or gone); `row`: the cards in their order.
    pub(crate) fn advance(&mut self, row: &[u64], out: impl Fn(u64) -> bool, seconds: f32) -> bool {
        let strong = |s: (f32, f32)| if self.hurry { HURRY } else { s };
        let (up, aside) = (strong(UP), strong(ASIDE));
        let mut moving = self.shrink.advance(SHRINK, 0.02, seconds);
        let held = self.pull.map(|p| p.id);
        if held.is_none() && self.grown.is_some() {
            let on = self.grow.advance(GROW, 0.3, seconds);
            moving |= on;
            self.grow.pos = self.grow.pos.clamp(0.0, 1000.0);
            if !on && self.grow.to == 0.0 {
                self.grown = None;
            }
        }
        if let Some(p) = &mut self.pull {
            moving |= p.gap.advance(LOOSE, 0.3, seconds);
        }
        self.place_pulled();

        // Sideways: the one next to the hole goes first, each other follows the one before it.
        for (i, id) in row.iter().enumerate() {
            let lead = match self.hole {
                Some(hole) if i > hole => self.offset(row[i - 1]).0,
                _ => 0.0,
            };
            let x = &mut self.cards.entry(*id).or_default().0;
            x.to = lead;
            moving |= x.advance(aside, 0.3, seconds);
        }

        // The card that comes back, then those it knocks.
        if let Some(k) = &mut self.knock {
            if k.started {
                if !k.spring.advance(up, 0.3, seconds) {
                    k.started = false;
                }
                moving = true;
            }
        }
        let from = self.knock.and_then(|k| row.iter().position(|id| *id == k.id));
        let order = from.map_or_else(
            || (0..row.len()).map(|i| (i, 0)).collect::<Vec<_>>(),
            |c| std::iter::once((c, 0)).chain((0..c).rev().map(|i| (i, c - i))).chain((c + 1..row.len()).map(|i| (i, i - c))).collect(),
        );
        for (i, far) in order {
            let id = row[i];
            if held == Some(id) || out(id) {
                continue;
            }
            let to = match (far, from) {
                (0, _) | (_, None) => 0.0,
                (1, _) => self.knock.map_or(0.0, |k| k.spring.pos),
                (_, Some(c)) => {
                    let nearer = row[if i < c { i + 1 } else { i - 1 }];
                    if out(nearer) { 0.0 } else { self.offset(nearer).1 }
                }
            };
            let y = &mut self.cards.entry(id).or_default().1;
            y.to = to;
            let before = y.pos;
            let damping = if self.hurry { up.1 } else { up.1 + NEIGHBOUR_DAMPING * far as f32 };
            moving |= y.advance((up.0, damping), 0.3, seconds);
            let (now, speed) = (y.pos, y.speed);
            if far == 0 {
                if let Some(k) = self.knock.as_mut().filter(|k| k.id == id && k.least > 0.0) {
                    if (before < 0.0 && now >= 0.0) || (before > 0.0 && now <= 0.0) {
                        k.spring.speed = speed.abs().max(k.least) * speed.signum();
                        k.least = 0.0;
                        k.started = true;
                        moving = true;
                    }
                }
            }
        }
        if !moving {
            self.hurry = false;
            self.hole = None;
            self.knock = None;
        }
        moving
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: [u64; 3] = [1, 2, 3];

    fn run(m: &mut CardMotions, ms: u32) -> (f32, f32) {
        let mut most = (0.0f32, 0.0f32);
        for _ in 0..ms / 8 {
            m.advance(&ROW, |_| false, 0.008);
            most = (most.0.max(m.offset(1).1.abs()), most.1.max(m.offset(3).1.abs()));
        }
        most
    }

    #[test]
    fn it_holds_on_to_its_place_and_then_lets_go() {
        let mut m = CardMotions::default();
        m.take(2, 700.0, 200.0);
        m.pull(-60.0);
        assert!((m.offset(2).1 + 21.0).abs() < 0.1);
        assert!(m.scale() < 1.0 && m.scale() > SCALE_HELD);
        // It jumps after the finger, not at once.
        m.pull(-80.0);
        assert!(m.offset(2).1 > -30.0);
        run(&mut m, 400);
        assert!((m.offset(2).1 + 80.0).abs() < 0.5);
        assert!(!m.take_felt());
        m.pull(-420.0);
        assert!(m.take_felt() && (m.scale() - SCALE_GONE).abs() < 1e-4);
        m.pull(-300.0);
        assert!(m.take_felt());
        // Let go before half of the way it comes back; nothing is left of it.
        assert_eq!(m.let_go(0.0, 400.0), Release::Back);
        run(&mut m, 1600);
        assert_eq!((m.offset(2), m.scale()), ((0.0, 0.0), 1.0));
        assert!(!m.advance(&ROW, |_| false, 0.008));
    }

    #[test]
    fn thrown_or_carried_far_it_goes() {
        let mut m = CardMotions::default();
        m.take(2, 700.0, 200.0);
        m.pull(-40.0);
        assert_eq!(m.let_go(-1.5, 400.0), Release::Away);
        let ms = (1..100).find(|_| m.fly(2, 700.0, 0.008)).unwrap() * 8;
        assert!((40..200).contains(&ms), "{ms}");
        assert_eq!(m.offset(2).1, -700.0);

        let mut m = CardMotions::default();
        m.take(2, 700.0, 200.0);
        m.pull(-500.0);
        assert_eq!(m.let_go(1.5, 400.0), Release::Back, "thrown back down");
        m.take(2, 700.0, 200.0);
        m.pull(-500.0);
        run(&mut m, 400);
        assert_eq!(m.let_go(0.0, 400.0), Release::Away);
    }

    #[test]
    fn pulled_down_it_grows_and_opens() {
        let mut m = CardMotions::default();
        m.take(2, 700.0, 200.0);
        m.pull(60.0);
        let small = m.growing().unwrap().1;
        assert!(small > 0.0 && !m.take_felt());
        m.pull(120.0);
        assert!(m.take_felt() && m.growing().unwrap().1 > small);
        assert_eq!(m.offset(2), (0.0, 0.0), "it grows in its place");
        assert_eq!(m.let_go(0.0, 400.0), Release::Open);
        run(&mut m, 800);
        assert_eq!(m.growing(), Some((2, 1.0)));

        // Not far enough, or thrown back up: it stays a card.
        for (dy, v) in [(60.0, 0.0), (150.0, -1.5)] {
            let mut m = CardMotions::default();
            m.take(2, 700.0, 200.0);
            m.pull(dy);
            assert_eq!(m.let_go(v, 400.0), Release::Back);
            run(&mut m, 1600);
            assert_eq!((m.growing(), m.offset(2)), (None, (0.0, 0.0)));
        }
        let mut m = CardMotions::default();
        m.take(2, 700.0, 200.0);
        m.pull(30.0);
        assert_eq!(m.let_go(1.5, 400.0), Release::Open, "flicked down");
    }

    #[test]
    fn falling_back_it_knocks_its_neighbours() {
        let mut m = CardMotions::default();
        m.take(2, 700.0, 200.0);
        m.pull(-200.0);
        run(&mut m, 400);
        m.let_go(0.5, 400.0);
        let (first, third) = run(&mut m, 700);
        assert!(first > 1.0 && first < 60.0 && (first - third).abs() < 0.1, "{first} {third}");
        run(&mut m, 1500);
        assert_eq!(m.offset(1), (0.0, 0.0));

        // The further one less.
        m.take(1, 700.0, 200.0);
        m.pull(-200.0);
        run(&mut m, 400);
        m.let_go(0.5, 400.0);
        let mut most = (0.0f32, 0.0f32);
        for _ in 0..90 {
            m.advance(&ROW, |_| false, 0.008);
            most = (most.0.max(m.offset(2).1.abs()), most.1.max(m.offset(3).1.abs()));
        }
        assert!(most.0 > most.1 && most.1 > 0.3, "{most:?}");
    }

    #[test]
    fn the_row_closes_up_one_after_another() {
        let mut m = CardMotions::default();
        // The first is gone: two are left, both one place away.
        m.closed(0);
        m.moved(1, -300.0, 0.0);
        m.moved(2, -300.0, 0.0);
        (0..3).for_each(|_| {
            m.advance(&[1, 2], |_| false, 0.008);
        });
        assert!(m.offset(1).0 > m.offset(2).0 + 5.0, "{:?} {:?}", m.offset(1), m.offset(2));
        m.hasten();
        (0..8).for_each(|_| {
            m.advance(&[1, 2], |_| false, 0.008);
        });
        assert_eq!((m.offset(1).0, m.offset(2).0), (0.0, 0.0));
    }
}
