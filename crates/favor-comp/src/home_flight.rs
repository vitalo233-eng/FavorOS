//! A window let go of on its way home flies into its icon.
//!
//! Ported from the Android Open Source Project (Apache License 2.0), Launcher3
//! `quickstep/util/RectFSpringAnim` with the springs of `res/values/config.xml`: sideways, up and down
//! and the size have a spring each, so a window thrown up goes on up before it falls into the icon.

use std::time::Duration;

use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::anim::{smoothstep, WindowVisualTransform};

/// Pixels to a dp of the phones Android gives its speeds for.
const DENSITY: f64 = 2.625;

#[derive(Debug, Clone, Copy)]
struct Spring {
    pos: f64,
    to: f64,
    speed: f64,
    stiffness: f64,
    damping: f64,
}

impl Spring {
    fn advance(&mut self, seconds: f64) {
        let w = self.stiffness.sqrt();
        let n = (seconds / 0.001).ceil().max(1.0);
        let dt = seconds / n;
        for _ in 0..n as usize {
            self.speed += (w * w * (self.to - self.pos) - 2.0 * self.damping * w * self.speed) * dt;
            self.pos += self.speed * dt;
        }
    }
}

/// `adjustVelocity`: not slower than `min`, and beyond `max` it grows ever less.
fn adjusted(speed: f64, min: f64, max: f64) -> f64 {
    let v = speed.abs();
    let v = if v < min {
        min
    } else if v <= max {
        v
    } else {
        max + (v - max).powf(1.0 / 1.4)
    };
    if speed == 0.0 { 0.0 } else { v * speed.signum() }
}

#[derive(Debug)]
pub struct Flight {
    from: WindowVisualTransform,
    icon: Rectangle<f64, Logical>,
    way: f64,
    x: Spring,
    y: Spring,
    size: Spring,
    /// Its icon flies with it (`FloatingIconView`): the window turns into it on the way.
    pub with_icon: bool,
    /// One of a pair: it has no icon to fly into and is gone before it arrives (`getWindowAlpha`).
    pub in_pair: bool,
}

impl Flight {
    /// `v`: speed of the finger, dp/ms.
    pub fn new(from: WindowVisualTransform, icon: Rectangle<f64, Logical>, v: (f64, f64)) -> Self {
        let c = |r: &Rectangle<f64, Logical>| (r.loc.x + r.size.w / 2.0, r.loc.y + r.size.h / 2.0);
        let (a, b) = (c(&from.rect), c(&icon));
        let vx = adjusted(v.0 * 1000.0 * DENSITY, 300.0, 500.0) / DENSITY;
        let vy = adjusted(v.1 * 1000.0 * DENSITY, 2000.0, 5000.0) / DENSITY;
        Self {
            from,
            icon,
            way: (b.0 - a.0).hypot(b.1 - a.1).max(1.0),
            x: Spring { pos: a.0, to: b.0, speed: vx, stiffness: 450.0, damping: 0.965 },
            y: Spring { pos: a.1, to: b.1, speed: vy, stiffness: 400.0, damping: 0.95 },
            size: Spring { pos: 0.0, to: 1.0, speed: 0.0, stiffness: 500.0, damping: 0.99 },
            with_icon: false,
            in_pair: false,
        }
    }

    pub fn advance(&mut self, dt: Duration) {
        for s in [&mut self.x, &mut self.y, &mut self.size] {
            s.advance(dt.as_secs_f64());
        }
        self.size.pos = self.size.pos.min(1.0);
    }

    /// How near it is, 0..1: in place and in size.
    fn near(&self) -> f64 {
        let left = (self.x.to - self.x.pos).hypot(self.y.to - self.y.pos) / self.way;
        self.size.pos.min(1.0 - left).clamp(0.0, 1.0)
    }

    pub fn is_over(&self) -> bool {
        self.near() > 0.985
    }

    /// The window keeps its shape and dives under the icon at the end.
    pub fn sample(&self) -> WindowVisualTransform {
        let t = self.size.pos.clamp(0.0, 1.0);
        let r = self.from.rect;
        let w = r.size.w + (self.icon.size.w - r.size.w) * t;
        let h = w * r.size.h / r.size.w.max(1.0);
        let gone = if self.in_pair {
            (self.near() / 0.85).min(1.0).powf(1.5)
        } else if self.with_icon { (self.near() / 0.85).min(1.0).powi(3) } else { smoothstep(0.72, 0.98, self.near()) };
        let alpha = (1.0 - gone) as f32 * self.from.alpha;
        WindowVisualTransform {
            rect: Rectangle::new(Point::from((self.x.pos - w / 2.0, self.y.pos - h / 2.0)), Size::from((w.max(1.0), h.max(1.0)))),
            alpha,
            // It turns round on the way, as the icon is.
            roundness: self.from.roundness.max(1.0) * (1.0 + 2.5 * t as f32),
            shadow_alpha: alpha,
        }
    }

    /// The icon that flies with the window, and how much of it is seen.
    pub fn icon(&self) -> (Rectangle<f64, Logical>, f32) {
        let r = self.sample().rect;
        let t = self.size.pos.clamp(0.0, 1.0);
        // It lies within the window and is as large as the dock's icon at the end.
        let side = r.size.w.min(r.size.h) * (1.0 - t) + r.size.w * t;
        let at = Point::from((self.x.pos - side / 2.0, self.y.pos - side / 2.0));
        (Rectangle::new(at, Size::from((side, side))), (self.near() / 0.9).min(1.0) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flight(v: (f64, f64)) -> Flight {
        let rect = Rectangle::new((200.0, 150.0).into(), (800.0, 500.0).into());
        let icon = Rectangle::new((616.0, 740.0).into(), (48.0, 48.0).into());
        Flight::new(WindowVisualTransform { rect, alpha: 1.0, roundness: 1.0, shadow_alpha: 1.0 }, icon, v)
    }

    #[test]
    fn it_starts_where_the_window_is_and_ends_unseen_in_the_icon() {
        let mut f = flight((0.0, 0.0));
        assert_eq!(f.sample().rect.loc, (200.0, 150.0).into());
        let mut ms = 0;
        while !f.is_over() {
            f.advance(Duration::from_millis(8));
            ms += 8;
            assert!(ms < 800, "{f:?}");
        }
        let end = f.sample();
        assert!((end.rect.loc.x + end.rect.size.w / 2.0 - 640.0).abs() < 12.0 && end.alpha < 0.01, "{end:?}");
        assert!(ms > 150, "{ms}");
    }

    #[test]
    fn the_window_turns_into_its_icon() {
        let mut f = flight((0.0, 0.0));
        f.with_icon = true;
        assert_eq!((f.sample().alpha, f.icon().1), (1.0, 0.0));
        while !f.is_over() {
            f.advance(Duration::from_millis(8));
            assert!(f.sample().alpha + f.icon().1 > 0.9, "never nothing: {f:?}");
        }
        let (r, seen) = f.icon();
        assert!(seen == 1.0 && f.sample().alpha == 0.0 && (r.size.w - 48.0).abs() < 12.0, "{r:?}");
    }

    #[test]
    fn one_of_a_pair_is_gone_before_it_arrives() {
        let mut f = flight((0.0, 0.0));
        f.in_pair = true;
        assert_eq!(f.sample().alpha, 1.0);
        while f.near() < 0.86 {
            f.advance(Duration::from_millis(8));
        }
        assert_eq!(f.sample().alpha, 0.0);
    }

    #[test]
    fn thrown_up_it_goes_on_up_first() {
        let mut f = flight((0.2, -3.0));
        let y = f.y.pos;
        f.advance(Duration::from_millis(8));
        assert!(f.y.pos < y - 5.0, "{f:?}");
        assert!(f.sample().alpha > 0.99);
        (0..75).for_each(|_| f.advance(Duration::from_millis(8)));
        assert!(f.is_over(), "{f:?}");
    }

    #[test]
    fn speeds_are_held_between_androids_limits() {
        assert_eq!(adjusted(0.0, 300.0, 500.0), 0.0);
        assert_eq!(adjusted(-10.0, 300.0, 500.0), -300.0);
        assert_eq!(adjusted(400.0, 300.0, 500.0), 400.0);
        assert!(adjusted(5000.0, 300.0, 500.0) < 1000.0);
    }
}
