// FavorOS: the ends of a list as Android 12 and later show them.
//
//! A list pulled or flung past its end gives way a little and comes back. The curve and the spring are
//! those of `android.widget.EdgeEffect` of the Android Open Source Project (Apache License 2.0). Android
//! stretches the picture by this much; here the content moves by it.

use super::{AndroidFlick, AndroidFlickParameters};
use crate::animations::Instant;
use crate::animations::simulations::{PositionSimulation, Simulation};
#[cfg(not(feature = "std"))]
use num_traits::Float;

const NATURAL_FREQUENCY: f32 = 24.657;
const DAMPING_RATIO: f32 = 0.98;
/// What an end takes of the speed of a fling.
const ABSORB: f32 = 13.;
const LINEAR_VELOCITY: f32 = 200.;
const LINEAR_DISTANCE: f32 = 8.;
const LINEAR: f32 = 0.016;
const EXP: f32 = 0.016;
const EXP_RATE: f32 = core::f32::consts::E / 0.33;

/// How far the content shows itself past its end when it was pulled by `distance`.
pub fn compress(distance: f32, length: f32) -> f32 {
    let x = (distance.abs() / length).min(1.);
    (LINEAR * x + EXP * (1. - (-x * EXP_RATE).exp())) * length * distance.signum()
}

pub fn uncompress(shown: f32, length: f32) -> f32 {
    let to = shown.abs() / length;
    let mut x = 0f32;
    // The curve only flattens: from below Newton never goes past the answer.
    for _ in 0..16 {
        let e = (-x * EXP_RATE).exp();
        x = (x + (to - LINEAR * x - EXP * (1. - e)) / (LINEAR + EXP * EXP_RATE * e)).clamp(0., 1.);
    }
    x * length * shown.signum()
}

/// The way back from past the end.
#[derive(Debug)]
pub struct EdgeStretch {
    limit: core::pin::Pin<alloc::boxed::Box<crate::Property<f32>>>,
    length: f32,
    /// Pulled by so much, outwards; the speed is in the same direction.
    distance: f32,
    velocity: f32,
    outwards: f32,
    last: Instant,
}

impl EdgeStretch {
    /// `velocity`: of the finger or of the fling that came to the end.
    pub fn new(
        current: f32,
        limit: core::pin::Pin<alloc::boxed::Box<crate::Property<f32>>>,
        length: f32,
        velocity: f32,
        now: Instant,
    ) -> Self {
        let length = length.max(1.);
        let past = current - limit.as_ref().get();
        let outwards = if past != 0. { past.signum() } else { velocity.signum() };
        Self {
            limit,
            length,
            distance: uncompress(past, length).abs(),
            velocity: velocity * outwards * ABSORB,
            outwards,
            last: now,
        }
    }

    fn advance(&mut self, dt: f32) {
        if self.velocity <= 0. && self.velocity.abs() <= LINEAR_VELOCITY && self.distance < LINEAR_DISTANCE && self.velocity != 0. {
            self.velocity = -LINEAR_VELOCITY;
            self.distance = (self.distance - LINEAR_VELOCITY * dt).max(0.);
        } else {
            let damped = NATURAL_FREQUENCY * (1. - DAMPING_RATIO * DAMPING_RATIO).sqrt();
            let pull = DAMPING_RATIO * NATURAL_FREQUENCY;
            let sin = (pull * self.distance + self.velocity) / damped;
            let cos = self.distance;
            let (s, c) = (damped * dt).sin_cos();
            let fade = (-pull * dt).exp();
            self.distance = fade * (cos * c + sin * s);
            self.velocity = -pull * self.distance + fade * damped * (sin * c - cos * s);
            if self.distance > self.length {
                (self.distance, self.velocity) = (self.length, 0.);
            }
        }
        if self.distance <= 0. || (self.distance < 0.1 && self.velocity.abs() < 1.) {
            (self.distance, self.velocity) = (0., 0.);
        }
    }
}

impl Simulation for EdgeStretch {
    fn step(&mut self, current: &mut f32, new_tick: Instant) -> bool {
        let dt = new_tick.duration_since(self.last).as_secs_f32();
        if dt >= 0.001 {
            self.last = new_tick;
            self.advance(dt);
        }
        *current = self.limit.as_ref().get() + compress(self.distance, self.length) * self.outwards;
        self.distance == 0. && self.velocity == 0.
    }
}

impl PositionSimulation for EdgeStretch {
    fn remaining_distance(&self, _now: Instant) -> f32 {
        -compress(self.distance, self.length) * self.outwards
    }

    fn remaining_velocity(&self, _now: Instant) -> f32 {
        0.
    }
}

/// A fling that hands the rest of its speed to the end of the list.
#[derive(Debug)]
pub struct StretchFlick {
    flick: AndroidFlick,
    length: f32,
    edge: Option<EdgeStretch>,
}

impl StretchFlick {
    pub fn new(
        start_value: f32,
        limit_value: core::pin::Pin<alloc::boxed::Box<crate::Property<f32>>>,
        velocity: f32,
        length: f32,
    ) -> Self {
        // `ViewConfiguration.MAXIMUM_FLING_VELOCITY`
        let data = AndroidFlickParameters::new_with_default_friction(velocity.clamp(-8000., 8000.));
        Self { flick: AndroidFlick::new(start_value, limit_value, data), length, edge: None }
    }
}

impl Simulation for StretchFlick {
    fn step(&mut self, current: &mut f32, new_tick: Instant) -> bool {
        if let Some(edge) = self.edge.as_mut() {
            return edge.step(current, new_tick);
        }
        let velocity = self.flick.remaining_velocity(new_tick);
        if !self.flick.step(current, new_tick) {
            return false;
        }
        let limit = self.flick.limit_value.as_ref().get();
        if *current != limit || velocity.abs() < 1. {
            return true;
        }
        let limit = alloc::boxed::Box::pin(crate::Property::new(limit));
        self.edge = Some(EdgeStretch::new(*current, limit, self.length, velocity, new_tick));
        false
    }
}

impl PositionSimulation for StretchFlick {
    fn remaining_distance(&self, now: Instant) -> f32 {
        self.edge.as_ref().map_or_else(|| self.flick.remaining_distance(now), |e| e.remaining_distance(now))
    }

    fn remaining_velocity(&self, now: Instant) -> f32 {
        if self.edge.is_some() { 0. } else { self.flick.remaining_velocity(now) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animations::simulations::test_limit_property;
    use core::time::Duration;

    #[test]
    fn the_curve_goes_both_ways_and_stays_small() {
        for d in [0.5f32, 20., 150., 600., 1000.] {
            let shown = compress(-d, 1000.);
            assert!(shown < 0. && shown > -33.);
            assert!((uncompress(shown, 1000.) + d).abs() < 1. + d * 0.02, "{d}: {}", uncompress(shown, 1000.));
        }
    }

    fn run(mut s: impl Simulation, from: f32) -> (f32, f32, u64) {
        let t = crate::animations::current_tick();
        let (mut x, mut top) = (from, f32::MIN);
        for i in 1..1000u64 {
            let done = s.step(&mut x, t + Duration::from_micros(8333 * i));
            top = top.max(x);
            if done {
                return (x, top, 8333 * i / 1000);
            }
        }
        panic!("it never ends: {x}");
    }

    #[test]
    fn a_fling_past_the_end_shows_it_and_comes_back() {
        let (x, top, ms) = run(StretchFlick::new(-300., test_limit_property(0.), 4000., 1000.), -300.);
        assert!(x == 0. && top > 10. && top < 33. && ms < 900, "{x} {top} {ms}");
    }

    #[test]
    fn a_pulled_list_goes_back() {
        let from = compress(300., 1000.);
        let limit = test_limit_property(0.);
        let (x, top, ms) = run(EdgeStretch::new(from, limit, 1000., 0., crate::animations::current_tick()), from);
        assert!(x == 0. && top <= from && ms < 500, "{x} {top} {ms}");
    }
}
