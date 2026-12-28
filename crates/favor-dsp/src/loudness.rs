//! Loudness as people hear it (EBU R128 / ITU-R BS.1770) and an even volume built on it.
//!
//! `AutoLevel` follows the Autogain effect of Easy Effects
//! (© 2017-2026 Wellington Wallace, GPL-3.0-or-later, https://github.com/wwmm/easyeffects):
//! the gain comes from the cube root of momentary × short-term × integrated loudness, never
//! lifts a peak over full scale, stands still in silence and moves through a leaky integrator.

use crate::filters::{Biquad, Coefs};

/// Loudness is counted ten times a second.
const HOP_S: f32 = 0.1;
/// Momentary: 400 ms, short-term: 3 s, integrated: the last 15 s (as Autogain's default).
const MOMENTARY: usize = 4;
const SHORT: usize = 30;
const HISTORY: usize = 150;
const SILENCE: f32 = -70.0;

/// The two filters of BS.1770 for any sample rate.
pub fn k_weighting(rate: f32) -> [Coefs; 2] {
    let rate = rate as f64;
    let (f0, g, q) = (1681.974450955533f64, 3.999843853973347f64, 0.7071752369554196f64);
    let k = (std::f64::consts::PI * f0 / rate).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Coefs {
        b0: (vh + vb * k / q + k * k) / a0,
        b1: 2.0 * (k * k - vh) / a0,
        b2: (vh - vb * k / q + k * k) / a0,
        a1: 2.0 * (k * k - 1.0) / a0,
        a2: (1.0 - k / q + k * k) / a0,
    };
    let (f0, q) = (38.13547087602444f64, 0.5003270373238773f64);
    let k = (std::f64::consts::PI * f0 / rate).tan();
    let a0 = 1.0 + k / q + k * k;
    let high = Coefs { b0: 1.0, b1: -2.0, b2: 1.0, a1: 2.0 * (k * k - 1.0) / a0, a2: (1.0 - k / q + k * k) / a0 };
    [shelf, high]
}

fn lufs(energy: f64) -> f32 {
    if energy <= 1e-12 {
        -120.0
    } else {
        (-0.691 + 10.0 * energy.log10()) as f32
    }
}

/// Loudness of a stereo stream; nothing is allocated after `new`.
pub struct Meter {
    k: [[Biquad; 2]; 2],
    hop: usize,
    left: usize,
    acc: f64,
    ring: [f64; HISTORY],
    pos: usize,
    filled: usize,
    pub momentary: f32,
    pub short: f32,
    pub integrated: f32,
    /// Loudness of the last tenth of a second alone.
    pub last: f32,
}

impl Meter {
    pub fn new(rate: f32) -> Self {
        let c = k_weighting(rate);
        let side = [Biquad::new(c[0]), Biquad::new(c[1])];
        let hop = (rate * HOP_S) as usize;
        Meter { k: [side, side], hop, left: hop, acc: 0.0, ring: [0.0; HISTORY], pos: 0, filled: 0, momentary: -120.0, short: -120.0, integrated: -120.0, last: -120.0 }
    }

    /// True when new values are ready.
    #[inline]
    pub fn push(&mut self, l: f32, r: f32) -> bool {
        for (x, k) in [l, r].into_iter().zip(&mut self.k) {
            let y = k[0].run(x);
            let y = k[1].run(y) as f64;
            self.acc += y * y;
        }
        self.left -= 1;
        if self.left > 0 {
            return false;
        }
        self.left = self.hop;
        self.ring[self.pos] = self.acc / self.hop as f64;
        self.acc = 0.0;
        self.pos = (self.pos + 1) % HISTORY;
        self.filled = (self.filled + 1).min(HISTORY);
        self.last = lufs(self.mean(0, 1));
        self.momentary = lufs(self.mean(0, MOMENTARY));
        self.short = lufs(self.mean(0, SHORT));
        self.integrated = self.gated();
        true
    }

    /// Mean energy of `n` hops, the newest of them `back` hops ago.
    fn mean(&self, back: usize, n: usize) -> f64 {
        let n = n.min(self.filled.saturating_sub(back)).max(1);
        (0..n).map(|i| self.ring[(self.pos + HISTORY * 2 - 1 - back - i) % HISTORY]).sum::<f64>() / n as f64
    }

    /// Integrated loudness: silence and what is 10 LU under the rest do not count.
    fn gated(&self) -> f32 {
        let blocks = self.filled.saturating_sub(MOMENTARY - 1).max(1);
        let over = |limit: f32| {
            let (mut sum, mut n) = (0.0, 0);
            for b in 0..blocks {
                let e = self.mean(b, MOMENTARY);
                if lufs(e) > limit {
                    sum += e;
                    n += 1;
                }
            }
            if n == 0 { 0.0 } else { sum / n as f64 }
        };
        let first = lufs(over(SILENCE));
        lufs(over((first - 10.0).max(SILENCE)))
    }
}

/// Keeps songs, films and calls equally loud.
pub struct AutoLevel {
    pub meter: Meter,
    /// Gain in use (linear) and the one it moves to.
    pub gain: f32,
    target: f32,
    peak: f32,
    peak_fall: f32,
    up: f32,
    down: f32,
}

impl AutoLevel {
    /// The most it adds and takes away (dB).
    pub const MOST_UP: f32 = 15.0;
    pub const MOST_DOWN: f32 = -20.0;

    pub fn new(rate: f32) -> Self {
        AutoLevel {
            meter: Meter::new(rate),
            gain: 1.0,
            target: 1.0,
            peak: 0.0,
            peak_fall: crate::filters::time_coef(3000.0, rate),
            // Louder comes slowly, so the pause before a song's chorus is not pumped up.
            up: crate::filters::time_coef(1600.0, rate),
            down: crate::filters::time_coef(250.0, rate),
        }
    }

    /// Gain for this sample pair.
    #[inline]
    pub fn run(&mut self, l: f32, r: f32, target_lufs: f32) -> f32 {
        let p = l.abs().max(r.abs());
        self.peak = if p > self.peak { p } else { p + self.peak_fall * (self.peak - p) };
        if self.meter.push(l, r) {
            let m = &self.meter;
            // A pause, or the end of a song dying away, says nothing about how loud it is.
            if m.last < SILENCE || m.last < m.integrated - 20.0 {
                self.target = self.gain;
            } else {
                let short = if m.short > 10.0 { m.momentary } else { m.short };
                let whole = if m.integrated < SILENCE || m.integrated > 10.0 { m.momentary } else { m.integrated };
                let loud = (m.momentary * short * whole).cbrt();
                let db = (target_lufs - loud).clamp(Self::MOST_DOWN, Self::MOST_UP);
                self.target = crate::filters::db_to_gain(db).min(1.0 / self.peak.max(1e-4));
            }
        }
        let c = if self.target < self.gain { self.down } else { self.up };
        self.gain = self.target + c * (self.gain - self.target);
        self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(f: f32, db: f32, seconds: f32) -> Vec<f32> {
        let a = 10f32.powf(db / 20.0);
        (0..(48000.0 * seconds) as usize).map(|i| (2.0 * std::f64::consts::PI * f as f64 * i as f64 / 48000.0).sin() as f32 * a).collect()
    }

    /// EBU Tech 3341, case 1: a stereo 1 kHz sine at −23 dBFS is −23 LUFS on every scale.
    #[test]
    fn a_reference_tone_reads_as_the_standard_says() {
        let mut m = Meter::new(48000.0);
        for x in sine(1000.0, -23.0, 20.0) {
            m.push(x, x);
        }
        for v in [m.momentary, m.short, m.integrated] {
            assert!((v + 23.0).abs() < 0.1, "{v}");
        }
    }

    /// Case 3 of the same paper: quiet parts are left out of the integrated loudness.
    #[test]
    fn quiet_parts_do_not_count() {
        let mut m = Meter::new(48000.0);
        for (db, s) in [(-36.0, 4.0), (-23.0, 7.0), (-36.0, 4.0)] {
            for x in sine(1000.0, db, s) {
                m.push(x, x);
            }
        }
        assert!((m.integrated + 23.0).abs() < 0.3, "{}", m.integrated);
        assert!(m.short < -30.0);
    }

    #[test]
    fn quiet_and_loud_sound_end_up_equally_loud() {
        let end = |db: f32| {
            let mut a = AutoLevel::new(48000.0);
            let mut m = Meter::new(48000.0);
            for x in sine(1000.0, db, 20.0) {
                let g = a.run(x, x, -18.0);
                m.push(x * g, x * g);
            }
            m.short
        };
        assert!((end(-30.0) + 18.0).abs() < 0.7, "{}", end(-30.0));
        assert!((end(-6.0) + 18.0).abs() < 0.7, "{}", end(-6.0));
    }

    #[test]
    fn silence_keeps_the_gain_where_it_was() {
        let mut a = AutoLevel::new(48000.0);
        for x in sine(1000.0, -10.0, 8.0) {
            a.run(x, x, -18.0);
        }
        let before = a.gain;
        for _ in 0..48000 * 5 {
            a.run(0.0, 0.0, -18.0);
        }
        assert!((a.gain - before).abs() < 0.02, "{before} {}", a.gain);
    }
}
