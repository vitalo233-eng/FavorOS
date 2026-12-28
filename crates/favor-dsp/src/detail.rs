//! Detail: the Crystalizer of Easy Effects
//! (© 2017-2026 Wellington Wallace, GPL-3.0-or-later, https://github.com/wwmm/easyeffects).
//! Every band is sharpened by its own second derivative, and bands that are already full of
//! attacks get less of it than dull ones (their crest, kurtosis and flux against the whole).
//!
//! Differs from the original: the sound itself is not split, only the derivative added to it
//! is, so there are no filter seams and one sample of delay instead of a block; the bands under
//! 1 kHz, where the second derivative is next to nothing, are left out.

use crate::filters::{time_coef, Biquad, Coefs, Shape};

pub const BANDS: usize = 4;
const EDGES: [f32; BANDS + 1] = [1000.0, 2600.0, 5200.0, 9500.0, 20000.0];
const BLOCK: usize = 512;

/// Crest, kurtosis and flux of a block, smoothed.
#[derive(Clone, Copy)]
struct Shape3 {
    crest: f32,
    kurtosis: f32,
    flux: f32,
}

#[derive(Clone, Copy, Default)]
struct Sums {
    peak: f32,
    s2: f32,
    s4: f32,
    flux: f32,
    last: f32,
}

impl Sums {
    #[inline]
    fn add(&mut self, x: f32) {
        let q = x * x;
        self.peak = self.peak.max(x.abs());
        self.s2 += q;
        self.s4 += q * q;
        self.flux += (x - self.last).abs();
        self.last = x;
    }

    fn shape(&mut self) -> Option<Shape3> {
        let n = BLOCK as f32;
        let (m2, m4) = (self.s2 / n, self.s4 / n);
        let out = (m2 > 1e-14).then(|| Shape3 { crest: self.peak / m2.sqrt(), kurtosis: m4 / (m2 * m2), flux: (self.flux / n).max(1e-9) });
        *self = Sums { last: self.last, ..Sums::default() };
        out
    }
}

impl Shape3 {
    fn follow(&mut self, new: Shape3, attack: f32, release: f32) {
        for (old, new) in [(&mut self.crest, new.crest), (&mut self.kurtosis, new.kurtosis), (&mut self.flux, new.flux)] {
            let c = if new > *old { attack } else { release };
            *old = c * *old + (1.0 - c) * new;
        }
    }
}

struct Side {
    x1: f32,
    x2: f32,
    band: [[Biquad; 2]; BANDS],
}

pub struct Detail {
    sides: [Side; 2],
    whole: (Sums, Shape3),
    parts: [(Sums, Shape3); BANDS],
    /// How much of each band is added, against the even amount.
    pub share: [f32; BANDS],
    goal: [f32; BANDS],
    glide: f32,
    attack: f32,
    release: f32,
    n: usize,
}

impl Detail {
    pub fn new(rate: f32) -> Self {
        let band = std::array::from_fn(|b| {
            [
                Biquad::new(Coefs::design(Shape::HighPass, EDGES[b], 0.707, 0.0, rate)),
                if EDGES[b + 1] < rate * 0.45 { Biquad::new(Coefs::design(Shape::LowPass, EDGES[b + 1], 0.707, 0.0, rate)) } else { Biquad::default() },
            ]
        });
        let start = Shape3 { crest: 1.0, kurtosis: 3.0, flux: 1e-3 };
        let block_ms = BLOCK as f32 / rate * 1000.0;
        Detail {
            sides: [Side { x1: 0.0, x2: 0.0, band }, Side { x1: 0.0, x2: 0.0, band }],
            whole: (Sums::default(), start),
            parts: [(Sums::default(), start); BANDS],
            share: [1.0; BANDS],
            goal: [1.0; BANDS],
            glide: time_coef(30.0, rate),
            // 0.4 s up, 3 s down, as the original; counted once a block.
            attack: (-block_ms / 400.0).exp(),
            release: (-block_ms / 3000.0).exp(),
            n: 0,
        }
    }

    /// `amount` 0..1.
    #[inline]
    pub fn run(&mut self, l: f32, r: f32, amount: f32) -> (f32, f32) {
        let mut out = [0f32; 2];
        let mut mono = [0f32; BANDS];
        let mut all = 0.0;
        for (ch, x) in [l, r].into_iter().enumerate() {
            let s = &mut self.sides[ch];
            // −x″ around the sample before this one: that sample is what goes out now.
            let sharp = 2.0 * s.x1 - x - s.x2;
            let dry = s.x1;
            (s.x2, s.x1) = (s.x1, x);
            all += sharp;
            let mut add = 0.0;
            for b in 0..BANDS {
                let y = s.band[b][0].run(sharp);
                let y = s.band[b][1].run(y);
                mono[b] += y;
                add += y * self.share[b];
            }
            out[ch] = dry + add * amount;
        }
        self.whole.0.add(all);
        for b in 0..BANDS {
            self.parts[b].0.add(mono[b]);
            self.share[b] = self.goal[b] + self.glide * (self.share[b] - self.goal[b]);
        }
        self.n += 1;
        if self.n == BLOCK {
            self.n = 0;
            if let Some(w) = self.whole.0.shape() {
                self.whole.1.follow(w, self.attack, self.release);
            }
            for (b, (sums, shape)) in self.parts.iter_mut().enumerate() {
                if let Some(s) = sums.shape() {
                    shape.follow(s, self.attack, self.release);
                }
                let w = &self.whole.1;
                let ratio = (w.crest / shape.crest) * (w.kurtosis / shape.kurtosis) * (w.flux / shape.flux);
                self.goal[b] = ratio.cbrt().clamp(0.25, 2.0);
            }
        }
        (out[0], out[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain_at(f: f32, amount: f32) -> f32 {
        let mut d = Detail::new(48000.0);
        let (mut a, mut b) = (0f32, 0f32);
        for i in 0..48000 {
            let x = (2.0 * std::f32::consts::PI * f * i as f32 / 48000.0).sin() * 0.1;
            let (y, _) = d.run(x, x, amount);
            if i > 24000 {
                a += x * x;
                b += y * y;
            }
        }
        10.0 * (b / a).log10()
    }

    #[test]
    fn nothing_is_added_at_zero_and_only_the_top_is_sharpened() {
        assert!(gain_at(6000.0, 0.0).abs() < 0.01);
        assert!(gain_at(100.0, 1.0).abs() < 0.1);
        let top = gain_at(8000.0, 1.0);
        assert!(top > 1.5 && top < 12.0, "{top}");
    }

    #[test]
    fn silence_stays_silence() {
        let mut d = Detail::new(48000.0);
        for _ in 0..5000 {
            let (l, r) = d.run(0.0, 0.0, 1.0);
            assert_eq!((l, r), (0.0, 0.0));
        }
    }
}
