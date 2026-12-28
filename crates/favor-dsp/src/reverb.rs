//! A room around the sound: first reflections from the walls, then a dense tail (a feedback
//! network of eight delays, mixed by a Householder matrix and slowly moving, so it never rings
//! like a metal pipe).

use crate::filters::{Biquad, Coefs, Delay, OnePole, Shape};

const LINES: usize = 8;
/// Lengths in ms, with no common divisor.
const LENGTHS_MS: [f32; LINES] = [29.7, 34.1, 38.9, 43.3, 48.7, 53.9, 59.3, 67.1];
const EARLY_MS: [[f32; 5]; 2] = [[7.1, 13.7, 19.3, 29.9, 41.3], [8.3, 11.9, 22.7, 27.1, 45.7]];
const EARLY_GAIN: [f32; 5] = [0.62, 0.5, 0.42, 0.3, 0.22];

struct Line {
    buf: Vec<f32>,
    len: f32,
    damp: OnePole,
    phase: f32,
    step: f32,
}

struct AllPass {
    d: Delay,
}

impl AllPass {
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        // One read-and-write delay: y = d − g·v, v = x + g·d.
        let d = self.d.peek();
        let v = x + 0.6 * d;
        self.d.run(v);
        d - 0.6 * v
    }
}

pub struct Reverb {
    rate: f32,
    pos: usize,
    before: Vec<f32>,
    before_pos: usize,
    smear: Vec<AllPass>,
    lines: Vec<Line>,
    cut: Biquad,
    size: f32,
    feed: [f32; LINES],
}

impl Reverb {
    pub fn new(rate: f32) -> Self {
        let rate = rate.max(8000.0);
        let n = |ms: f32| ((ms * rate / 1000.0) as usize).max(1);
        // One buffer length for all lines: a power of two over the longest.
        let cap = (n(LENGTHS_MS[LINES - 1]) + 64).next_power_of_two();
        Reverb {
            rate,
            pos: 0,
            before: vec![0.0; n(60.0)],
            before_pos: 0,
            smear: [4.7, 3.6, 12.7, 9.3].into_iter().map(|ms| AllPass { d: Delay::new(n(ms)) }).collect(),
            lines: LENGTHS_MS
                .iter()
                .enumerate()
                .map(|(i, ms)| Line { buf: vec![0.0; cap], len: ms * rate / 1000.0, damp: OnePole::lowpass(5500.0, rate), phase: i as f32 / LINES as f32, step: (0.31 + 0.07 * i as f32) / rate })
                .collect(),
            cut: Biquad::new(Coefs::design(Shape::HighPass, 160.0, 0.707, 0.0, rate)),
            size: -1.0,
            feed: [0.0; LINES],
        }
    }

    /// Seconds until the tail is 60 dB down.
    pub fn seconds(size: f32) -> f32 {
        0.35 * 10f32.powf(size.clamp(0.0, 1.0))
    }

    fn set(&mut self, size: f32) {
        if size == self.size {
            return;
        }
        self.size = size;
        let t = Self::seconds(size);
        for (f, ms) in self.feed.iter_mut().zip(LENGTHS_MS) {
            *f = 10f32.powf(-3.0 * ms / 1000.0 / t);
        }
        for l in &mut self.lines {
            // Big halls swallow the top more.
            let y = l.damp.y;
            l.damp = OnePole::lowpass(8500.0 - 4000.0 * size, self.rate);
            l.damp.y = y;
        }
    }

    /// Wet stereo output for a mono input. `size` 0..1 (small room … hall).
    #[inline]
    pub fn run(&mut self, x: f32, size: f32) -> (f32, f32) {
        self.set(size);
        let x = self.cut.run(x);
        let cap = self.before.len();
        self.before[self.before_pos] = x;
        let back = |ms: f32| {
            let n = ((ms * self.rate / 1000.0) as usize).min(cap - 1);
            self.before[(self.before_pos + cap - n) % cap]
        };
        let near = 0.45 + 0.55 * size;
        let mut out = [0f32; 2];
        for (o, times) in out.iter_mut().zip(EARLY_MS) {
            for (ms, g) in times.iter().zip(EARLY_GAIN) {
                *o += back(ms * near) * g * 0.5;
            }
        }
        // The tail starts a little after the first walls.
        let mut v = back(6.0 + 30.0 * size);
        self.before_pos = (self.before_pos + 1) % cap;
        for a in &mut self.smear {
            v = a.run(v);
        }
        let mask = self.lines[0].buf.len() - 1;
        let mut y = [0f32; LINES];
        for (y, l) in y.iter_mut().zip(&mut self.lines) {
            l.phase += l.step;
            if l.phase >= 1.0 {
                l.phase -= 1.0;
            }
            // A slow triangle: ±6 samples.
            let sway = (4.0 * (l.phase - 0.5).abs() - 1.0) * 6.0;
            let at = l.len + sway;
            let whole = at as usize;
            let part = at - whole as f32;
            let a = l.buf[(self.pos + mask + 1 - whole) & mask];
            let b = l.buf[(self.pos + mask - whole) & mask];
            *y = l.damp.run(a + (b - a) * part);
        }
        let turn = y.iter().sum::<f32>() * (2.0 / LINES as f32);
        for (i, l) in self.lines.iter_mut().enumerate() {
            let w = (y[i] - turn) * self.feed[i] + v * 0.35;
            l.buf[self.pos & mask] = if w.abs() < 1e-20 { 0.0 } else { w };
        }
        self.pos = (self.pos + 1) & mask;
        // The same power for a closet and for a hall.
        let even = 0.55 / (Self::seconds(size) * 2.0).sqrt().max(0.8);
        for i in 0..LINES {
            let s = if (i / 2) % 2 == 0 { 1.0 } else { -1.0 };
            out[i % 2] += y[i] * s * even;
        }
        (out[0], out[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail(size: f32) -> Vec<(f32, f32)> {
        let mut r = Reverb::new(48000.0);
        (0..48000 * 5).map(|i| r.run(if i == 0 { 1.0 } else { 0.0 }, size)).collect()
    }

    fn energy(x: &[(f32, f32)]) -> f32 {
        x.iter().map(|(a, b)| a * a + b * b).sum()
    }

    #[test]
    fn an_impulse_leaves_a_decaying_tail() {
        let t = tail(0.5);
        assert!(t.iter().all(|(a, b)| a.is_finite() && b.is_finite()));
        assert!(energy(&t[..24000]) > 0.0);
        assert!(energy(&t[96000..]) < energy(&t[..24000]) * 1e-3);
    }

    /// 60 dB down about when promised, and a hall lasts longer than a room.
    #[test]
    fn the_tail_lasts_as_long_as_the_room_says() {
        for size in [0.1, 0.5, 0.9] {
            let t = tail(size);
            let s = Reverb::seconds(size);
            let from = (0.1 * 48000.0) as usize;
            let n = (0.05 * 48000.0) as usize;
            let at = |sec: f32| {
                let i = from + (sec * 48000.0) as usize;
                10.0 * (energy(&t[i..i + n]) + 1e-20).log10()
            };
            let fell = at(0.0) - at(s * 0.5);
            assert!(fell > 24.0 && fell < 48.0, "{size}: {fell}");
        }
    }

    #[test]
    fn left_and_right_are_different() {
        let t = tail(0.6);
        let t = &t[4800..48000];
        let (mut lr, mut ll, mut rr) = (0f32, 0f32, 0f32);
        for (l, r) in t {
            lr += l * r;
            ll += l * l;
            rr += r * r;
        }
        assert!((lr / (ll * rr).sqrt()).abs() < 0.3);
    }
}
