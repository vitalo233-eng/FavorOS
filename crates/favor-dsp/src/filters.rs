//! Biquad filters (RBJ audio EQ cookbook), one-pole filters, delay lines and parameter
//! smoothing.

use std::f64::consts::PI;

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn gain_to_db(g: f32) -> f32 {
    20.0 * g.max(1e-9).log10()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Peaking,
    LowShelf,
    HighShelf,
    HighPass,
    LowPass,
}

/// Normalised biquad coefficients (a0 = 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coefs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Coefs {
    pub const IDENTITY: Coefs = Coefs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    pub fn design(shape: Shape, freq: f32, q: f32, gain_db: f32, rate: f32) -> Coefs {
        let rate = rate.max(1.0) as f64;
        let f = (freq as f64).clamp(1.0, rate * 0.49);
        let w = 2.0 * PI * f / rate;
        let (sn, cs) = w.sin_cos();
        let q = (q as f64).max(0.05);
        let alpha = sn / (2.0 * q);
        let a = 10f64.powf(gain_db as f64 / 40.0);
        let (b0, b1, b2, a0, a1, a2) = match shape {
            Shape::Peaking => (1.0 + alpha * a, -2.0 * cs, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cs, 1.0 - alpha / a),
            Shape::LowShelf => {
                let s = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cs + s),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cs),
                    a * ((a + 1.0) - (a - 1.0) * cs - s),
                    (a + 1.0) + (a - 1.0) * cs + s,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cs),
                    (a + 1.0) + (a - 1.0) * cs - s,
                )
            }
            Shape::HighShelf => {
                let s = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cs + s),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cs),
                    a * ((a + 1.0) + (a - 1.0) * cs - s),
                    (a + 1.0) - (a - 1.0) * cs + s,
                    2.0 * ((a - 1.0) - (a + 1.0) * cs),
                    (a + 1.0) - (a - 1.0) * cs - s,
                )
            }
            Shape::HighPass => ((1.0 + cs) / 2.0, -(1.0 + cs), (1.0 + cs) / 2.0, 1.0 + alpha, -2.0 * cs, 1.0 - alpha),
            Shape::LowPass => ((1.0 - cs) / 2.0, 1.0 - cs, (1.0 - cs) / 2.0, 1.0 + alpha, -2.0 * cs, 1.0 - alpha),
        };
        Coefs { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 }
    }

    /// Magnitude in dB at `freq`.
    pub fn response_db(&self, freq: f32, rate: f32) -> f32 {
        let w = 2.0 * PI * freq as f64 / rate as f64;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let nr = self.b0 + self.b1 * c1 + self.b2 * c2;
        let ni = -(self.b1 * s1 + self.b2 * s2);
        let dr = 1.0 + self.a1 * c1 + self.a2 * c2;
        let di = -(self.a1 * s1 + self.a2 * s2);
        let mag2 = (nr * nr + ni * ni) / (dr * dr + di * di).max(1e-30);
        (10.0 * mag2.max(1e-30).log10()) as f32
    }
}

/// Transposed direct form II biquad, f64 state.
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    pub c: Coefs,
    z1: f64,
    z2: f64,
}

impl Default for Biquad {
    fn default() -> Self {
        Biquad { c: Coefs::IDENTITY, z1: 0.0, z2: 0.0 }
    }
}

impl Biquad {
    pub fn new(c: Coefs) -> Self {
        Biquad { c, z1: 0.0, z2: 0.0 }
    }

    #[inline]
    pub fn run(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.c.b0 * x + self.z1;
        self.z1 = self.c.b1 * x - self.c.a1 * y + self.z2;
        self.z2 = self.c.b2 * x - self.c.a2 * y;
        if !y.is_finite() {
            self.reset();
            return 0.0;
        }
        y as f32
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// One-pole low-pass (also used as an envelope follower).
#[derive(Clone, Copy, Debug, Default)]
pub struct OnePole {
    a: f32,
    pub y: f32,
}

impl OnePole {
    pub fn lowpass(freq: f32, rate: f32) -> Self {
        OnePole { a: (-2.0 * std::f32::consts::PI * freq / rate.max(1.0)).exp(), y: 0.0 }
    }

    #[inline]
    pub fn run(&mut self, x: f32) -> f32 {
        self.y = x + self.a * (self.y - x);
        if self.y.abs() < 1e-25 {
            self.y = 0.0;
        }
        self.y
    }
}

/// Coefficient of a one-pole smoother reaching ~63 % in `ms` milliseconds.
pub fn time_coef(ms: f32, rate: f32) -> f32 {
    (-1.0 / (ms.max(0.01) * 0.001 * rate.max(1.0))).exp()
}

/// Fixed delay line.
#[derive(Clone, Debug)]
pub struct Delay {
    buf: Vec<f32>,
    pos: usize,
}

impl Delay {
    pub fn new(len: usize) -> Self {
        Delay { buf: vec![0.0; len.max(1)], pos: 0 }
    }

    /// The sample `run` is going to return.
    #[inline]
    pub fn peek(&self) -> f32 {
        self.buf[self.pos]
    }

    /// Writes `x`, returns the sample from `len` samples ago.
    #[inline]
    pub fn run(&mut self, x: f32) -> f32 {
        let y = self.buf[self.pos];
        self.buf[self.pos] = x;
        self.pos += 1;
        if self.pos == self.buf.len() {
            self.pos = 0;
        }
        y
    }
}

/// A parameter moving towards its target over ~30 ms, stepped once per block.
#[derive(Clone, Copy, Debug)]
pub struct Smoothed {
    pub cur: f32,
    pub target: f32,
}

impl Smoothed {
    pub fn new(v: f32) -> Self {
        Smoothed { cur: v, target: v }
    }

    /// Advances by a block of `n` samples; true when the value changed.
    pub fn step(&mut self, n: usize, rate: f32) -> bool {
        if self.cur == self.target {
            return false;
        }
        let k = 1.0 - (-(n as f32) / (0.03 * rate.max(1.0))).exp();
        self.cur += (self.target - self.cur) * k;
        if (self.target - self.cur).abs() < 1e-4 {
            self.cur = self.target;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaking_has_its_gain_at_its_frequency() {
        let c = Coefs::design(Shape::Peaking, 1000.0, 1.41, 6.0, 48000.0);
        assert!((c.response_db(1000.0, 48000.0) - 6.0).abs() < 0.05);
        assert!(c.response_db(50.0, 48000.0).abs() < 0.3);
        let flat = Coefs::design(Shape::Peaking, 1000.0, 1.41, 0.0, 48000.0);
        assert!(flat.response_db(1000.0, 48000.0).abs() < 1e-4);
    }

    #[test]
    fn shelves_and_passes() {
        let lo = Coefs::design(Shape::LowShelf, 100.0, 0.707, 8.0, 48000.0);
        assert!((lo.response_db(20.0, 48000.0) - 8.0).abs() < 0.3);
        assert!(lo.response_db(5000.0, 48000.0).abs() < 0.1);
        let hp = Coefs::design(Shape::HighPass, 80.0, 0.707, 0.0, 48000.0);
        assert!(hp.response_db(20.0, 48000.0) < -20.0);
        assert!(hp.response_db(1000.0, 48000.0).abs() < 0.1);
    }

    #[test]
    fn biquad_matches_its_response() {
        let c = Coefs::design(Shape::Peaking, 1000.0, 1.0, 9.0, 48000.0);
        let mut b = Biquad::new(c);
        let mut peak = 0f32;
        for i in 0..48000 {
            let x = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48000.0).sin() * 0.1;
            let y = b.run(x);
            if i > 24000 {
                peak = peak.max(y.abs());
            }
        }
        assert!((gain_to_db(peak / 0.1) - 9.0).abs() < 0.1);
    }
}
