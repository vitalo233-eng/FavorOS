//! How far and how long a list goes on after the finger let go: the numbers of Android's
//! `OverScroller`: friction 0.015, deceleration ln 0.78 / ln 0.9, and its spline.

use std::time::Duration;

const FRICTION: f64 = 0.015;
const INFLEXION: f64 = 0.35;
/// Gravity in dp/s²: 9.80665 m/s² × 39.37 in/m × 160 dp/in × 0.84.
const GRAVITY: f64 = 9.806_65 * 39.37 * 160.0 * 0.84;
/// `ln 0.78 / ln 0.9`
const RATE: f64 = 2.358_201_8;
/// `getScaledMaximumFlingVelocity`, dp/s
const FASTEST: f64 = 8000.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fling {
    way: f64,
    lasts: f64,
    age: f64,
}

impl Fling {
    /// `speed` in dp/s.
    pub fn new(speed: f64) -> Self {
        let speed = speed.clamp(-FASTEST, FASTEST);
        if speed == 0.0 {
            return Self { way: 0.0, lasts: 0.0, age: 0.0 };
        }
        let hard = INFLEXION * speed.abs() / (FRICTION * GRAVITY);
        let way = FRICTION * GRAVITY * hard.powf(RATE / (RATE - 1.0));
        Self { way: way.copysign(speed), lasts: hard.powf(1.0 / (RATE - 1.0)), age: 0.0 }
    }

    fn at(&self) -> f64 {
        if self.age >= self.lasts {
            return self.way;
        }
        self.way * spline(self.age / self.lasts)
    }

    /// How far it goes on in `dt`.
    pub fn step(&mut self, dt: Duration) -> f64 {
        let before = self.at();
        self.age += dt.as_secs_f64();
        self.at() - before
    }

    pub fn is_over(&self) -> bool {
        self.age >= self.lasts
    }
}

/// The share of the way after the share `t` of the time (`SPLINE_POSITION`).
fn spline(t: f64) -> f64 {
    const START: f64 = 0.5;
    const END: f64 = 1.0;
    let (p1, p2) = (START * INFLEXION, 1.0 - END * (1.0 - INFLEXION));
    let (mut low, mut high) = (0.0, 1.0);
    let mut x = 0.5;
    for _ in 0..24 {
        x = (low + high) / 2.0;
        let tx = 3.0 * x * (1.0 - x) * ((1.0 - x) * p1 + x * p2) + x * x * x;
        if tx < t { low = x } else { high = x }
    }
    3.0 * x * (1.0 - x) * ((1.0 - x) * START + x) + x * x * x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_goes_as_far_as_on_android() {
        // OverScroller.getSplineFlingDistance / getSplineFlingDuration at 160 dpi.
        for (v, way, ms) in [(1000.0, 194.3, 555.2), (4000.0, 2157.0, 1540.7)] {
            let mut f = Fling::new(v);
            assert!((f.lasts * 1000.0 - ms).abs() < ms * 0.02, "{v}: {} ms", f.lasts * 1000.0);
            assert!((f.way - way).abs() < way * 0.02, "{v}: {} dp", f.way);
            let (mut gone, mut first) = (0.0, None);
            while !f.is_over() {
                let d = f.step(Duration::from_millis(8));
                first.get_or_insert(d);
                gone += d;
            }
            assert!((gone - f.way).abs() < 0.01);
            // It begins as fast as the finger was.
            assert!((first.unwrap() / 0.008 - v).abs() < v * 0.12, "{v}: {}", first.unwrap() / 0.008);
        }
    }
}
