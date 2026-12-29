//! The arrow of "back" at the edge: how it comes out, stretches after the finger, pops and goes.
//!
//! Ported from the Android Open Source Project (Apache License 2.0), SystemUI
//! `navigationbar/gestural`: `BackPanelController`, `BackPanel` and `EdgePanelParams`, with their
//! sizes, springs and curves. Lengths are logical pixels (dp), times milliseconds.

use std::time::Duration;

use smithay::utils::{Logical, Rectangle};

use crate::nav_gestures::{BackState, BACK_STRETCH};

const PANEL_HEIGHT: f64 = 268.0;
const FINGER_OFFSET: f64 = 64.0;
const MIN_Y: f64 = 64.0;
const TRIGGER: f64 = 16.0;
const REACTIVATE: f64 = 32.0;
/// The arrow itself shows from this share of the way.
const ALPHA_STEP: f64 = 0.165;

/// What is drawn, in pixels of its monitor. The plate is given from the edge it comes out of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArrowSample {
    pub left: bool,
    /// Its middle.
    pub center: (f64, f64),
    pub half: (f32, f32),
    /// Corners towards the edge and away from it.
    pub corners: (f32, f32),
    /// Length and half the height of the arrow.
    pub arrow: (f32, f32),
    pub line: f32,
    pub alpha: f32,
}

/// `AnimatedFloat` over `SpringAnimation`: a resting place, and a stretch away from it.
#[derive(Debug, Clone, Copy)]
struct Float {
    pos: f64,
    rest: f64,
    target: f64,
    speed: f64,
    stiffness: f64,
    damping: f64,
}

impl Float {
    fn new(pos: f64) -> Self {
        Self { pos, rest: pos, target: pos, speed: 0.0, stiffness: 1500.0, damping: 0.5 }
    }

    fn spring(&mut self, (stiffness, damping): (f64, f64)) {
        (self.stiffness, self.damping) = (stiffness, damping);
    }

    fn rest_at(&mut self, at: f64) {
        (self.rest, self.target) = (at, at);
    }

    fn stretch(&mut self, full: f64, amount: f64) {
        self.target = self.rest + amount * (full - self.rest);
    }

    fn pop(&mut self, speed: f64) {
        (self.target, self.speed) = (self.rest, speed);
    }

    fn advance(&mut self, seconds: f64) {
        let w = self.stiffness.sqrt();
        // Steps much shorter than the stiffest spring needs.
        let n = (seconds / 0.001).ceil().max(1.0);
        let dt = seconds / n;
        for _ in 0..n as usize {
            self.speed += (-w * w * (self.pos - self.target) - 2.0 * self.damping * w * self.speed) * dt;
            self.pos += self.speed * dt;
        }
    }

    fn still(&self, by: f64) -> bool {
        (self.pos - self.target).abs() < by && self.speed.abs() < by * 62.5
    }
}

/// `PathInterpolator`: a curve from (0, 0) to (1, 1) that may leave the square.
fn curve((x1, y1, x2, y2): (f64, f64, f64, f64), x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    let at = |a: f64, b: f64, t: f64| 3.0 * (1.0 - t) * (1.0 - t) * t * a + 3.0 * (1.0 - t) * t * t * b + t * t * t;
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if at(x1, x2, mid) < x { lo = mid } else { hi = mid }
    }
    at(y1, y2, (lo + hi) / 2.0)
}

const ENTRY_WIDTH: (f64, f64, f64, f64) = (0.19, 1.27, 0.71, 0.86);
const ACTIVE_WIDTH: (f64, f64, f64, f64) = (0.7, -0.24, 0.48, 1.21);
const ANGLE: (f64, f64, f64, f64) = ENTRY_WIDTH;
const SIDEWAYS: (f64, f64, f64, f64) = (0.2, 1.0, 1.0, 1.0);
const UPRIGHT: (f64, f64, f64, f64) = (0.5, 1.15, 0.41, 0.94);
const FAR_CORNER: (f64, f64, f64, f64) = (0.03, 0.19, 0.14, 1.09);
const EDGE_CORNER: (f64, f64, f64, f64) = (0.0, 1.11, 0.85, 0.84);
const HEIGHT: (f64, f64, f64, f64) = (1.0, 0.05, 0.9, -0.29);

/// How the finger left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    /// A quick flick: it jumps to its full size and goes.
    Flung,
    Committed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Held(BackState),
    Left(Leave),
    /// After the pop: it dissolves.
    Fades,
}

#[derive(Debug)]
pub struct Arrow {
    left: bool,
    pub screen: Rectangle<i32, Logical>,
    y: f64,
    stage: Stage,
    /// Since it came, and since it was let go of.
    age: f64,
    left_for: f64,
    popped: bool,
    /// How far the finger was when letting go began to mean "back".
    active_from: f64,
    margin: Float,
    down: Float,
    scale: Float,
    pivot: f64,
    width: Float,
    height: Float,
    edge: Float,
    far: Float,
    length: Float,
    rise: Float,
    line: Float,
    alpha: Float,
}

impl Arrow {
    pub fn new(left: bool, screen: Rectangle<i32, Logical>, y: f64) -> Self {
        // Above the finger, where it is seen.
        let y = (y - FINGER_OFFSET).max(MIN_Y).min(f64::from(screen.size.h) - 24.0);
        let mut a = Self {
            left,
            screen,
            y,
            stage: Stage::Held(BackState::Entry),
            age: 0.0,
            left_for: 0.0,
            popped: false,
            active_from: 0.0,
            margin: Float::new(-48.0),
            down: Float::new(0.0),
            scale: Float::new(1.0),
            pivot: 51.0,
            width: Float::new(0.0),
            height: Float::new(48.0),
            edge: Float::new(6.0),
            far: Float::new(6.0),
            length: Float::new(8.6),
            rise: Float::new(5.0),
            line: Float::new(0.0),
            alpha: Float::new(1.0),
        };
        a.down.spring((30000.0, 1.0));
        a.enter(BackState::Entry);
        a
    }

    pub fn is_leaving(&self) -> bool {
        !matches!(self.stage, Stage::Held(_))
    }

    /// The springs and the resting shape of a state (`updateRestingArrowDimens`).
    fn enter(&mut self, state: BackState) {
        let springs: [(&mut Float, (f64, f64)); 8] = {
            let s = match state {
                BackState::Entry => [
                    (800.0, 0.76), (120.0, 0.8), (450.0, 0.65), (1500.0, 0.45),
                    (150.0, 0.5), (300.0, 0.5), (600.0, 0.4), (600.0, 0.4),
                ],
                BackState::Active => [
                    (1000.0, 0.8), (325.0, 0.55), (850.0, 0.75), (10000.0, 1.0),
                    (2600.0, 0.855), (1200.0, 0.30), (1500.0, 0.29), (1500.0, 0.29),
                ],
                BackState::Inactive => [
                    (6000.0, 1.0), (120.0, 0.8), (650.0, 1.0), (1500.0, 0.45),
                    (250.0, 0.5), (300.0, 1.0), (100.0, 0.6), (100.0, 0.6),
                ],
            };
            [
                (&mut self.margin, s[0]), (&mut self.scale, s[1]), (&mut self.width, s[2]), (&mut self.height, s[3]),
                (&mut self.edge, s[4]), (&mut self.far, s[5]), (&mut self.length, s[6]), (&mut self.rise, s[7]),
            ]
        };
        for (f, s) in springs {
            f.spring(s);
        }
        let active = state == BackState::Active;
        self.pivot = if active { 48.0 } else { 51.0 };
        self.margin.rest_at(if active { 14.0 } else { 4.0 });
        self.scale.rest_at(if active { 1.0 } else { 0.98 });
        self.width.rest_at(if active { 48.0 } else { 0.0 });
        self.height.rest_at(48.0);
        self.edge.rest_at(if active { 24.0 } else { 6.0 });
        self.far.rest_at(if active { 24.0 } else { 6.0 });
        self.length.rest_at(if active { 6.4 } else { 8.6 });
        self.rise.rest_at(if active { 7.2 } else { 5.0 });
        self.line.rest_at(if active { 1.0 } else { 0.0 });
        self.alpha.rest_at(1.0);
    }

    fn pop_off_edge(&mut self, speed: f64) {
        self.scale.pop(speed * -0.8);
        self.margin.pop(speed * 200.0);
    }

    fn pop_scale(&mut self, speed: f64) {
        self.pivot = self.width.pos / 2.0;
        self.scale.pop(speed);
    }

    /// The finger has gone `inward` from the edge and `along` it; `again`: how far since "back" was
    /// taken back.
    pub fn follow(&mut self, inward: f64, along: f64, again: f64, state: BackState) {
        let Stage::Held(before) = self.stage else { return };
        if before != state {
            self.stage = Stage::Held(state);
            self.enter(state);
            match state {
                BackState::Active => {
                    self.active_from = inward;
                    self.line.spring((180.0, 0.9));
                    self.pop_off_edge(if before == BackState::Inactive { 4.7 } else { 4.5 });
                }
                BackState::Inactive => self.pop_off_edge(-1.5),
                BackState::Entry => {}
            }
        }
        match state {
            BackState::Active => {
                let full = BACK_STRETCH.min(f64::from(self.screen.size.w));
                let p = ((inward - self.active_from) / full).clamp(0.0, 1.0);
                self.margin.stretch(18.0, curve(SIDEWAYS, p));
                self.length.stretch(5.6, curve(ANGLE, p));
                self.rise.stretch(8.0, curve(ANGLE, p));
                self.width.stretch(60.0, curve(ACTIVE_WIDTH, p));
            }
            BackState::Entry | BackState::Inactive => {
                let p = if state == BackState::Entry { inward / TRIGGER } else { again / REACTIVATE }.clamp(0.0, 1.0);
                self.length.stretch(8.0, curve(ANGLE, p));
                self.rise.stretch(5.6, curve(ANGLE, p));
                self.width.stretch(51.0, curve(ENTRY_WIDTH, p).max(0.0));
                self.height.stretch(46.0, curve(HEIGHT, p));
                self.edge.stretch(16.0, curve(EDGE_CORNER, p));
                self.far.stretch(20.0, curve(FAR_CORNER, p));
                let shows = p > ALPHA_STEP;
                self.line.spring(if shows { (180.0, 0.9) } else { (2000.0, 0.6) });
                self.line.stretch(1.0, f64::from(u8::from(shows)));
            }
        }
        let most = (PANEL_HEIGHT - 48.0) / 2.0;
        self.down.target = curve(UPRIGHT, along.abs() / (most * 15.0)) * most * along.signum();
    }

    pub fn leave(&mut self, how: Leave) {
        if self.is_leaving() {
            return;
        }
        self.stage = Stage::Left(how);
        self.left_for = 0.0;
        match how {
            Leave::Flung => {
                self.length.spring((850.0, 0.46));
                self.rise.spring((850.0, 0.46));
                self.margin.rest_at(14.0);
                self.scale.rest_at(1.0);
                for (f, to) in [(&mut self.width, 48.0), (&mut self.height, 48.0), (&mut self.edge, 24.0), (&mut self.far, 24.0)] {
                    f.spring((10000.0, 1.0));
                    f.rest_at(to);
                }
                self.length.rest_at(6.4);
                self.rise.rest_at(7.2);
                self.line.rest_at(1.0);
            }
            Leave::Committed => {
                self.pop_scale(3.0);
                self.popped = true;
            }
            Leave::Cancelled => {
                self.line.spring((2000.0, 0.6));
                self.line.rest_at(0.0);
                self.line.pop(0.0);
            }
        }
    }

    fn fade(&mut self, spring: (f64, f64), scale: Option<f64>) {
        self.stage = Stage::Fades;
        self.alpha.spring(spring);
        self.alpha.rest_at(0.0);
        if let Some(to) = scale {
            self.scale.spring((5700.0, 1.0));
            self.scale.rest_at(to);
        }
    }

    /// Returns false once it is gone.
    pub fn advance(&mut self, dt: Duration) -> bool {
        let ms = dt.as_secs_f64() * 1000.0;
        self.age += ms;
        if let Stage::Left(how) = self.stage {
            self.left_for += ms;
            match how {
                Leave::Flung => {
                    if self.left_for >= 60.0 && !self.popped {
                        self.pop_scale(2.0);
                        self.popped = true;
                    }
                    if self.left_for >= 160.0 {
                        self.fade((1400.0, 1.0), Some(0.86));
                    }
                }
                Leave::Committed if self.left_for >= 80.0 => self.fade((1400.0, 1.0), Some(0.86)),
                // It is seen for a moment even after a touch.
                Leave::Cancelled if self.age >= 200.0 => {
                    self.width.rest_at(0.0);
                    self.fade((450.0, 1.0), None);
                }
                _ => {}
            }
        }
        for f in [
            &mut self.margin, &mut self.down, &mut self.scale, &mut self.width, &mut self.height, &mut self.edge,
            &mut self.far, &mut self.length, &mut self.rise, &mut self.line, &mut self.alpha,
        ] {
            f.advance(dt.as_secs_f64());
        }
        !(self.stage == Stage::Fades && self.alpha.pos < 0.01)
    }

    /// Something moves on its own, whether or not the finger does.
    pub fn is_moving(&self) -> bool {
        self.is_leaving()
            || ![self.margin, self.down, self.width, self.height, self.edge, self.far, self.length, self.rise].iter().all(|f| f.still(0.05))
            || ![self.scale, self.line, self.alpha].iter().all(|f| f.still(0.002))
    }

    pub fn sample(&self) -> ArrowSample {
        let scale = self.scale.pos.max(0.0);
        let width = self.width.pos.max(0.0);
        let pivot = self.pivot.max(width / 2.0);
        let from_edge = self.margin.pos + pivot + (width / 2.0 - pivot) * scale;
        let x = if self.left { from_edge } else { f64::from(self.screen.size.w) - from_edge };
        let alpha = self.alpha.pos.clamp(0.0, 1.0);
        ArrowSample {
            left: self.left,
            center: (x, self.y + self.down.pos),
            half: ((width / 2.0 * scale) as f32, (self.height.pos.max(0.0) / 2.0 * scale) as f32),
            corners: ((self.edge.pos.max(0.0) * scale) as f32, (self.far.pos.max(0.0) * scale) as f32),
            arrow: ((self.length.pos * scale) as f32, (self.rise.pos * scale) as f32),
            line: self.line.pos.clamp(0.0, 1.0) as f32,
            alpha: alpha as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrow() -> Arrow {
        Arrow::new(true, Rectangle::from_size((1280, 800).into()), 400.0)
    }

    fn run(a: &mut Arrow, ms: u64) -> bool {
        (0..ms / 8).all(|_| a.advance(Duration::from_millis(8)))
    }

    #[test]
    fn the_curves_are_those_of_android() {
        for c in [ENTRY_WIDTH, ACTIVE_WIDTH, SIDEWAYS, UPRIGHT, FAR_CORNER, EDGE_CORNER, HEIGHT] {
            assert!(curve(c, 0.0).abs() < 1e-3 && (curve(c, 1.0) - 1.0).abs() < 1e-3, "{c:?}");
        }
        assert!((curve((0.25, 0.25, 0.75, 0.75), 0.3) - 0.3).abs() < 1e-3);
    }

    #[test]
    fn it_becomes_a_round_plate_beside_the_edge_and_stretches() {
        let mut a = arrow();
        a.follow(12.0, 0.0, 0.0, BackState::Entry);
        assert!(run(&mut a, 600));
        let small = a.sample();
        assert!(small.half.0 > 15.0 && small.half.0 < 26.0 && small.corners.0 < 20.0, "{small:?}");
        a.follow(20.0, 0.0, 0.0, BackState::Active);
        assert!(run(&mut a, 900));
        let s = a.sample();
        assert!((s.half.0 - 24.0).abs() < 0.5 && (s.half.1 - 24.0).abs() < 0.5 && (s.corners.1 - 24.0).abs() < 0.5, "{s:?}");
        assert!((s.center.0 - 38.0).abs() < 0.5 && s.line > 0.99 && !a.is_moving(), "{s:?}");
        a.follow(440.0, 300.0, 0.0, BackState::Active);
        assert!(run(&mut a, 900));
        let far = a.sample();
        assert!((far.half.0 - 30.0).abs() < 0.5 && far.center.1 > s.center.1 && far.center.1 < s.center.1 + 110.0, "{far:?}");
    }

    #[test]
    fn it_goes_after_every_ending() {
        for (how, state, least) in [
            (Leave::Flung, BackState::Entry, 160),
            (Leave::Committed, BackState::Active, 80),
            (Leave::Cancelled, BackState::Entry, 0),
        ] {
            let mut a = arrow();
            a.follow(30.0, 0.0, 0.0, state);
            run(&mut a, 40);
            a.leave(how);
            assert!(run(&mut a, least), "{how:?}");
            assert!(!run(&mut a, 700), "{how:?}");
        }
    }
}
