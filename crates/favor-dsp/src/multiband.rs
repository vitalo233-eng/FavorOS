//! Night mode: a compressor of four bands. An explosion is made softer without pulling the
//! voices down with it, as one compressor for all of the sound does.

use crate::dynamics::compress_db;
use crate::filters::{db_to_gain, time_coef, Biquad, Coefs, Shape};

pub const BANDS: usize = 4;
const SPLITS: [f32; BANDS - 1] = [120.0, 1000.0, 5500.0];
const ATTACK_MS: [f32; BANDS] = [30.0, 14.0, 7.0, 3.0];
const RELEASE_MS: [f32; BANDS] = [320.0, 220.0, 160.0, 110.0];

/// Linkwitz–Riley crossover of the fourth order; the two parts add up to an all-pass.
#[derive(Clone, Copy)]
struct Split {
    lo: [Biquad; 2],
    hi: [Biquad; 2],
}

impl Split {
    fn new(f: f32, rate: f32) -> Self {
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let lo = Biquad::new(Coefs::design(Shape::LowPass, f, q, 0.0, rate));
        let hi = Biquad::new(Coefs::design(Shape::HighPass, f, q, 0.0, rate));
        Split { lo: [lo, lo], hi: [hi, hi] }
    }

    #[inline]
    fn run(&mut self, x: f32) -> (f32, f32) {
        let l = self.lo[0].run(x);
        let h = self.hi[0].run(x);
        (self.lo[1].run(l), self.hi[1].run(h))
    }

    /// The all-pass the two parts add up to (keeps the other branch in step).
    #[inline]
    fn both(&mut self, x: f32) -> f32 {
        let (l, h) = self.run(x);
        l + h
    }
}

#[derive(Clone, Copy)]
struct Side {
    mid: Split,
    low: Split,
    high: Split,
    low_step: Split,
    high_step: Split,
}

pub struct Multiband {
    sides: [Side; 2],
    env: [f32; BANDS],
    fall: [f32; BANDS],
    att: [f32; BANDS],
    rel: [f32; BANDS],
    /// Gain of each band now, dB (≤ 0), without the make-up.
    pub gr: [f32; BANDS],
}

impl Multiband {
    pub fn new(rate: f32) -> Self {
        let s = Side {
            mid: Split::new(SPLITS[1], rate),
            low: Split::new(SPLITS[0], rate),
            high: Split::new(SPLITS[2], rate),
            low_step: Split::new(SPLITS[2], rate),
            high_step: Split::new(SPLITS[0], rate),
        };
        Multiband {
            sides: [s, s],
            env: [0.0; BANDS],
            fall: RELEASE_MS.map(|ms| time_coef(ms * 0.25, rate)),
            att: ATTACK_MS.map(|ms| time_coef(ms, rate)),
            rel: RELEASE_MS.map(|ms| time_coef(ms, rate)),
            gr: [0.0; BANDS],
        }
    }

    /// `amount` 0..1.
    #[inline]
    pub fn run(&mut self, l: f32, r: f32, amount: f32) -> (f32, f32) {
        let mut b = [[0f32; BANDS]; 2];
        for (ch, x) in [l, r].into_iter().enumerate() {
            let s = &mut self.sides[ch];
            let (lo, hi) = s.mid.run(x);
            let lo = s.low_step.both(lo);
            let hi = s.high_step.both(hi);
            (b[ch][0], b[ch][1]) = s.low.run(lo);
            (b[ch][2], b[ch][3]) = s.high.run(hi);
        }
        let threshold = -20.0 - 18.0 * amount;
        let ratio = 1.6 + 3.4 * amount;
        // Quiet scenes come up by about half of what the loudest lose.
        let makeup = -threshold * (1.0 - 1.0 / ratio) * 0.5;
        let mut out = [0f32; 2];
        for k in 0..BANDS {
            let p = b[0][k].abs().max(b[1][k].abs());
            self.env[k] = if p > self.env[k] { p } else { p + self.fall[k] * (self.env[k] - p) };
            let level = 20.0 * self.env[k].max(1e-6).log10();
            let goal = compress_db(level, threshold, ratio, 10.0);
            let c = if goal < self.gr[k] { self.att[k] } else { self.rel[k] };
            self.gr[k] = goal + c * (self.gr[k] - goal);
            // Hiss is not lifted: under −60 dB the make-up goes away.
            let lift = makeup * ((level + 75.0) / 15.0).clamp(0.0, 1.0);
            let g = db_to_gain(self.gr[k] + lift);
            out[0] += b[0][k] * g;
            out[1] += b[1][k] * g;
        }
        (out[0], out[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts put back together are the whole: same level at every frequency.
    #[test]
    fn bands_add_up_without_seams() {
        for f in [40.0, 120.0, 400.0, 1000.0, 2500.0, 5500.0, 12000.0] {
            let mut m = Multiband::new(48000.0);
            let (mut a, mut b) = (0f64, 0f64);
            for i in 0..48000 {
                // Far under the threshold and under the make-up: only the crossovers act.
                let x = (2.0 * std::f32::consts::PI * f * i as f32 / 48000.0).sin() * 1e-4;
                let (y, _) = m.run(x, x, 0.0);
                if i > 24000 {
                    a += (x * x) as f64;
                    b += (y * y) as f64;
                }
            }
            let db = 10.0 * (b / a).log10();
            assert!(db.abs() < 0.2, "{f}: {db}");
        }
    }

    /// A loud bass takes nothing from a voice over it.
    #[test]
    fn an_explosion_does_not_pull_voices_down() {
        let voice = |bass: f32| {
            let mut m = Multiband::new(48000.0);
            let (mut re, mut im) = (0f64, 0f64);
            for i in 0..96000 {
                let t = i as f64 / 48000.0;
                let w = 2.0 * std::f64::consts::PI * t;
                let x = ((w * 2500.0).sin() * 0.05 + (w * 45.0).sin() * bass as f64) as f32;
                let (y, _) = m.run(x, x, 0.8);
                if i >= 48000 {
                    re += y as f64 * (w * 2500.0).cos();
                    im += y as f64 * (w * 2500.0).sin();
                }
            }
            (re * re + im * im).sqrt()
        };
        let db = 20.0 * (voice(0.8) / voice(0.0)).log10();
        assert!(db.abs() < 1.0, "{db}");
    }
}
