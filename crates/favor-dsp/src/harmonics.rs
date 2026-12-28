//! Harmonics: a small speaker cannot play 50 Hz, but the ear hears it from 100, 150 and
//! 200 Hz (bass); and dull recordings get their top back from the octave under it (air).
//!
//! The shaping is squaring and cubing of the band divided by its own level: the harmonics
//! keep the same share of the sound, quiet or loud, and never reach over half the rate.

use crate::filters::{time_coef, Biquad, Coefs, Shape};

/// Level of a band: up at once, down over `ms`.
#[derive(Clone, Copy)]
struct Follow {
    env: f32,
    fall: f32,
}

impl Follow {
    fn new(ms: f32, rate: f32) -> Self {
        Follow { env: 0.0, fall: time_coef(ms, rate) }
    }

    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let a = x.abs();
        self.env = if a > self.env { a } else { a + self.fall * (self.env - a) };
        self.env
    }
}

pub struct Bass {
    low: [Biquad; 2],
    shape: [Biquad; 3],
    level: Follow,
    loud: Follow,
    /// How much the bass moves now (0..1), for the picture.
    pub motion: f32,
}

impl Bass {
    pub fn new(rate: f32) -> Self {
        let lp = Biquad::new(Coefs::design(Shape::LowPass, 110.0, 0.707, 0.0, rate));
        Bass {
            low: [lp, lp],
            shape: [
                Biquad::new(Coefs::design(Shape::HighPass, 85.0, 0.707, 0.0, rate)),
                Biquad::new(Coefs::design(Shape::HighPass, 85.0, 0.707, 0.0, rate)),
                Biquad::new(Coefs::design(Shape::LowPass, 420.0, 0.707, 0.0, rate)),
            ],
            level: Follow::new(60.0, rate),
            loud: Follow::new(250.0, rate),
            motion: 0.0,
        }
    }

    /// What to add to both sides, and how much of the lift under it is allowed: loud bass is
    /// lifted less, so it never pushes the rest of the sound into the limiter.
    #[inline]
    pub fn run(&mut self, l: f32, r: f32, amount: f32) -> (f32, f32) {
        let x = self.low[0].run(0.5 * (l + r));
        let x = self.low[1].run(x);
        let env = self.level.run(x);
        self.motion = env;
        let u = x / (env + 1e-5);
        let h = env * (0.9 * u * u + 0.7 * u * u * u);
        let h = self.shape[0].run(h);
        let h = self.shape[1].run(h);
        let h = self.shape[2].run(h);
        let room = (1.0 - (self.loud.run(x) - 0.12) / 0.5).clamp(0.25, 1.0);
        (h * amount * 1.1, room)
    }
}

pub struct Air {
    band: [[Biquad; 4]; 2],
    level: [Follow; 2],
    pub motion: f32,
}

impl Air {
    pub fn new(rate: f32) -> Self {
        let hp = |f| Biquad::new(Coefs::design(Shape::HighPass, f, 0.707, 0.0, rate));
        // Squares of what is under a quarter of the rate stay under half of it.
        let lp = Biquad::new(Coefs::design(Shape::LowPass, (rate * 0.2).min(9000.0), 0.707, 0.0, rate));
        let side = [hp(3800.0), lp, hp(7500.0), hp(7500.0)];
        Air { band: [side, side], level: [Follow::new(12.0, rate); 2], motion: 0.0 }
    }

    /// What to add to each side.
    #[inline]
    pub fn run(&mut self, l: f32, r: f32, amount: f32) -> (f32, f32) {
        let mut out = [0f32; 2];
        for (ch, x) in [l, r].into_iter().enumerate() {
            let f = &mut self.band[ch];
            let y = f[0].run(x);
            let y = f[1].run(y);
            let env = self.level[ch].run(y);
            let h = y * y / (env + 1e-5);
            let h = f[2].run(h);
            out[ch] = f[3].run(h) * amount * 1.6;
        }
        self.motion = self.level[0].env.max(self.level[1].env);
        (out[0], out[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Level of the frequency `f` in `x` (Goertzel).
    fn tone(x: &[f32], f: f32) -> f32 {
        let w = 2.0 * std::f64::consts::PI * f as f64 / 48000.0;
        let (mut re, mut im) = (0f64, 0f64);
        for (i, v) in x.iter().enumerate() {
            re += *v as f64 * (w * i as f64).cos();
            im += *v as f64 * (w * i as f64).sin();
        }
        (2.0 * (re * re + im * im).sqrt() / x.len() as f64) as f32
    }

    fn sine(f: f32, a: f32) -> impl Iterator<Item = f32> {
        (0..48000).map(move |i| (2.0 * std::f32::consts::PI * f * i as f32 / 48000.0).sin() * a)
    }

    #[test]
    fn deep_bass_gets_harmonics_a_small_speaker_can_play() {
        for a in [0.02, 0.4] {
            let mut b = Bass::new(48000.0);
            let y: Vec<f32> = sine(50.0, a).map(|x| b.run(x, x, 1.0).0).collect();
            let y = &y[24000..];
            assert!(tone(y, 100.0) > 0.12 * a, "{}", tone(y, 100.0) / a);
            assert!(tone(y, 50.0) < tone(y, 100.0));
            // No hiss far above, and no standing offset.
            assert!(tone(y, 2000.0) < 0.002 * a);
            assert!((y.iter().sum::<f32>() / y.len() as f32).abs() < 0.01 * a);
        }
    }

    #[test]
    fn voices_get_no_bass_harmonics() {
        let mut b = Bass::new(48000.0);
        let e: f32 = sine(1000.0, 0.5).map(|x| b.run(x, x, 1.0).0.abs()).fold(0.0, f32::max);
        assert!(e < 0.02, "{e}");
    }

    #[test]
    fn the_top_is_an_octave_above_and_does_not_fold_back() {
        let mut a = Air::new(48000.0);
        let y: Vec<f32> = sine(6000.0, 0.2).map(|x| a.run(x, x, 1.0).0).collect();
        let y = &y[24000..];
        let good = tone(y, 12000.0);
        assert!(good > 0.03, "{good}");
        for f in [1000.0, 3000.0, 6000.0] {
            assert!(tone(y, f) < good * 0.1, "{f}");
        }
    }
}
