//! Dynamics: compressor (with soft knee and make-up gain), peak limiter and noise gate.

use crate::filters::{db_to_gain, time_coef};

/// Gain reduction in dB for an input level in dB.
pub fn compress_db(level: f32, threshold: f32, ratio: f32, knee: f32) -> f32 {
    let over = level - threshold;
    let slope = 1.0 - 1.0 / ratio.max(1.0);
    if knee > 0.0 && over.abs() <= knee / 2.0 {
        -slope * (over + knee / 2.0).powi(2) / (2.0 * knee)
    } else if over > 0.0 {
        -slope * over
    } else {
        0.0
    }
}

/// Feed-forward compressor on a level in dB, smoothing the gain (attack / release).
#[derive(Clone, Debug)]
pub struct Compressor {
    att: f32,
    rel: f32,
    /// Current gain reduction in dB (≤ 0).
    pub gr: f32,
    env: f32,
    env_coef: f32,
}

impl Compressor {
    pub fn new(attack_ms: f32, release_ms: f32, rate: f32) -> Self {
        Compressor { att: time_coef(attack_ms, rate), rel: time_coef(release_ms, rate), gr: 0.0, env: 0.0, env_coef: time_coef(5.0, rate) }
    }

    /// Gain (linear) for the next sample whose peak is `peak`.
    #[inline]
    pub fn gain(&mut self, peak: f32, threshold: f32, ratio: f32, makeup_db: f32) -> f32 {
        // Level: fast peak follower (instant rise, 5 ms fall).
        self.env = if peak > self.env { peak } else { peak + self.env_coef * (self.env - peak) };
        let level = 20.0 * self.env.max(1e-6).log10();
        let target = compress_db(level, threshold, ratio, 6.0);
        let c = if target < self.gr { self.att } else { self.rel };
        self.gr = target + c * (self.gr - target);
        db_to_gain(self.gr + makeup_db)
    }
}

/// The peak between samples, as the sound card will play it (four times finer).
#[derive(Clone, Debug)]
struct TruePeak {
    taps: [[f32; TruePeak::LEN]; 3],
    past: [f32; TruePeak::LEN],
}

impl TruePeak {
    const LEN: usize = 12;

    fn new() -> Self {
        let taps = std::array::from_fn(|p| {
            let at = Self::LEN as f32 / 2.0 - 1.0 + (p + 1) as f32 / 4.0;
            let mut t = std::array::from_fn(|i| {
                let d = std::f32::consts::PI * (i as f32 - at);
                let window = (0.5 * d / (Self::LEN as f32 * 0.5)).cos().powi(2);
                d.sin() / d * window
            });
            let sum: f32 = t.iter().sum();
            t.iter_mut().for_each(|x| *x /= sum);
            t
        });
        TruePeak { taps, past: [0.0; Self::LEN] }
    }

    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        self.past.rotate_right(1);
        self.past[0] = x;
        let mut top = self.past[Self::LEN / 2 - 1].abs().max(self.past[Self::LEN / 2].abs());
        // Between quiet samples there is no loud peak: most of the time this is all.
        if self.past.iter().fold(0f32, |m, v| m.max(v.abs())) > 0.5 {
            for t in &self.taps {
                top = top.max(t.iter().zip(&self.past).map(|(a, b)| a * b).sum::<f32>().abs());
            }
        }
        top
    }
}

/// Peak limiter that sees a few milliseconds ahead: the gain is already down when the peak
/// comes, so there is no click and no crackle, and the next notes come back smoothly.
#[derive(Clone, Debug)]
pub struct Limiter {
    late: Vec<[f32; 2]>,
    pos: usize,
    peak: [TruePeak; 2],
    /// Smallest gain needed within the look-ahead: (value, when) from a rising queue.
    queue: std::collections::VecDeque<(f32, u64)>,
    now: u64,
    /// The last gains, averaged: the way down is a straight line as long as the look-ahead.
    line: Vec<f32>,
    sum: f64,
    fast: f32,
    slow: f32,
    fast_up: f32,
    slow_up: f32,
    slow_down: f32,
    /// Gain in use now.
    pub gain: f32,
}

impl Limiter {
    pub const AHEAD_MS: f32 = 3.0;

    pub fn new(rate: f32) -> Self {
        let n = ((rate * Self::AHEAD_MS / 1000.0) as usize).max(TruePeak::LEN);
        Limiter {
            late: vec![[0.0; 2]; n + TruePeak::LEN / 2],
            pos: 0,
            peak: [TruePeak::new(), TruePeak::new()],
            queue: std::collections::VecDeque::with_capacity(n + 2),
            now: 0,
            line: vec![1.0; n],
            sum: n as f64,
            fast: 1.0,
            slow: 1.0,
            fast_up: time_coef(45.0, rate),
            slow_up: time_coef(500.0, rate),
            slow_down: time_coef(150.0, rate),
            gain: 1.0,
        }
    }

    /// How much later the sound comes out (samples).
    pub fn latency(&self) -> usize {
        self.late.len()
    }

    /// `amount` 0..1: how much of the limiting is applied (it is faded, the delay stays).
    #[inline]
    pub fn run(&mut self, l: f32, r: f32, ceiling: f32, amount: f32) -> (f32, f32) {
        let top = self.peak[0].run(l).max(self.peak[1].run(r));
        let need = if top > ceiling { ceiling / top } else { 1.0 };
        // Smallest of the look-ahead window.
        while self.queue.back().is_some_and(|(v, _)| *v >= need) {
            self.queue.pop_back();
        }
        self.queue.push_back((need, self.now));
        while self.queue.front().is_some_and(|(_, at)| at + self.line.len() as u64 <= self.now) {
            self.queue.pop_front();
        }
        self.now += 1;
        let low = self.queue.front().map(|q| q.0).unwrap_or(1.0);
        // Back up: fast after a single peak, slowly when the sound is loud all the time.
        self.slow = if low < self.slow { low + self.slow_down * (self.slow - low) } else { low + self.slow_up * (self.slow - low) };
        self.fast = if low < self.fast { low } else { low + self.fast_up * (self.fast - low) };
        let held = self.fast.min(self.slow.max(low));
        let i = (self.now % self.line.len() as u64) as usize;
        self.sum += held as f64 - self.line[i] as f64;
        self.line[i] = held;
        self.gain = (self.sum / self.line.len() as f64) as f32;

        let [a, b] = std::mem::replace(&mut self.late[self.pos], [l, r]);
        self.pos = (self.pos + 1) % self.late.len();
        let g = 1.0 + amount * (self.gain - 1.0);
        // The last guard, for what rounding leaves over.
        let edge = if amount > 0.999 { ceiling } else { f32::MAX };
        ((a * g).clamp(-edge, edge), (b * g).clamp(-edge, edge))
    }
}

/// Softens hissing "s" and "sh": only the top of the voice goes down, only while it hisses.
#[derive(Clone, Debug)]
pub struct DeEsser {
    top_split: [crate::filters::Biquad; 2],
    low_split: [crate::filters::Biquad; 2],
    top: f32,
    all: f32,
    fall: f32,
    att: f32,
    rel: f32,
    /// Gain of the top now, dB (≤ 0).
    pub gr: f32,
}

impl DeEsser {
    pub fn new(rate: f32) -> Self {
        use crate::filters::{Biquad, Coefs, Shape};
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let hp = Biquad::new(Coefs::design(Shape::HighPass, 5200.0, q, 0.0, rate));
        let lp = Biquad::new(Coefs::design(Shape::LowPass, 5200.0, q, 0.0, rate));
        DeEsser { top_split: [hp, hp], low_split: [lp, lp], top: 0.0, all: 0.0, fall: time_coef(12.0, rate), att: time_coef(1.0, rate), rel: time_coef(45.0, rate), gr: 0.0 }
    }

    /// `amount` 0..1.
    #[inline]
    pub fn run(&mut self, x: f32, amount: f32) -> f32 {
        // Two halves in step with each other: turning one down never eats into the other.
        let hiss = self.top_split[0].run(x);
        let hiss = self.top_split[1].run(hiss);
        let rest = self.low_split[0].run(x);
        let rest = self.low_split[1].run(rest);
        let follow = |env: f32, a: f32, c: f32| if a > env { a } else { a + c * (env - a) };
        self.top = follow(self.top, hiss.abs(), self.fall);
        self.all = follow(self.all, x.abs(), self.fall);
        // A vowel has little up there; an "s" is almost nothing else.
        let share = 20.0 * ((self.top + 1e-6) / (self.all + 1e-5)).log10();
        let over = (share + 9.0).max(0.0);
        let goal = -(over * 1.6).min(4.0 + 10.0 * amount) * amount.min(1.0);
        let c = if goal < self.gr { self.att } else { self.rel };
        self.gr = goal + c * (self.gr - goal);
        rest + hiss * db_to_gain(self.gr)
    }
}

/// Noise gate: opens fast above the threshold, stays open until 6 dB under it, holds, then
/// closes smoothly to `floor`.
#[derive(Clone, Debug)]
pub struct Gate {
    att: f32,
    rel: f32,
    env_coef: f32,
    env: f32,
    hold: usize,
    hold_left: usize,
    pub g: f32,
}

impl Gate {
    pub fn new(rate: f32) -> Self {
        Gate {
            att: time_coef(2.0, rate),
            rel: time_coef(120.0, rate),
            env_coef: time_coef(8.0, rate),
            env: 0.0,
            hold: (0.2 * rate) as usize,
            hold_left: 0,
            g: 1.0,
        }
    }

    /// Gain for the next sample of amplitude `x`; `allowed` lets a voice detector keep it shut.
    #[inline]
    pub fn gain(&mut self, x: f32, threshold_db: f32, floor: f32, allowed: bool) -> f32 {
        let a = x.abs();
        self.env = if a > self.env { a } else { a + self.env_coef * (self.env - a) };
        let threshold_db = if self.hold_left > 0 { threshold_db - 6.0 } else { threshold_db };
        let open = allowed && 20.0 * self.env.max(1e-7).log10() > threshold_db;
        if open {
            self.hold_left = self.hold;
        } else if self.hold_left > 0 {
            self.hold_left -= 1;
        }
        let target = if open || self.hold_left > 0 { 1.0 } else { floor };
        let c = if target > self.g { self.att } else { self.rel };
        self.g = target + c * (self.g - target);
        self.g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressor_curve() {
        assert_eq!(compress_db(-40.0, -20.0, 4.0, 6.0), 0.0);
        assert!((compress_db(-10.0, -20.0, 4.0, 6.0) + 7.5).abs() < 1e-4);
        // The knee is continuous.
        let a = compress_db(-23.0001, -20.0, 4.0, 6.0);
        assert!(a.abs() < 1e-3);
    }

    #[test]
    fn limiter_holds_the_ceiling_and_leaves_quiet_sound_alone() {
        let mut l = Limiter::new(48000.0);
        let x = |i: usize| (i as f32 * 0.05).sin() * if i > 9000 { 3.0 } else { 0.5 };
        let d = l.latency();
        for i in 0..48000 {
            let (y, z) = l.run(x(i), -x(i), 0.9, 1.0);
            assert!(y.abs() <= 0.9 + 1e-6 && (y + z).abs() < 1e-6);
            if i > d && i < 9000 {
                assert!((y - x(i - d)).abs() < 1e-6);
            }
        }
    }

    /// The gain never moves in a jump: that is what crackles.
    #[test]
    fn limiter_comes_down_before_the_peak() {
        let mut l = Limiter::new(48000.0);
        let mut last = 1.0;
        for i in 0..20000 {
            let x = if i == 10000 { 4.0 } else { 0.3 };
            l.run(x, x, 0.9, 1.0);
            assert!((l.gain - last).abs() < 0.012, "{i}: {last} -> {}", l.gain);
            last = l.gain;
        }
    }

    #[test]
    fn peaks_between_samples_are_seen() {
        // A quarter of the rate, sampled 45° off its tops: samples say 0.707, the wave is 1.
        let mut p = TruePeak::new();
        let mut top = 0f32;
        for i in 0..400 {
            let x = (std::f32::consts::FRAC_PI_2 * i as f32 + std::f32::consts::FRAC_PI_4).sin();
            top = top.max(p.run(x));
        }
        assert!((top - 1.0).abs() < 0.05, "{top}");
    }

    #[test]
    fn hissing_is_softened_and_vowels_are_not() {
        let kept = |f: f32| {
            let mut d = DeEsser::new(48000.0);
            let (mut a, mut b) = (0f32, 0f32);
            for i in 0..24000 {
                let x = (2.0 * std::f32::consts::PI * f * i as f32 / 48000.0).sin() * 0.2;
                let y = d.run(x, 0.7);
                if i > 12000 {
                    a += x * x;
                    b += y * y;
                }
            }
            10.0 * (b / a).log10()
        };
        assert!(kept(7500.0) < -5.0, "{}", kept(7500.0));
        assert!(kept(400.0).abs() < 0.1);
    }

    #[test]
    fn gate_closes_on_quiet_and_opens_on_loud() {
        let mut g = Gate::new(48000.0);
        let mut last = 1.0;
        for _ in 0..48000 {
            last = g.gain(0.0005, -40.0, 0.01, true);
        }
        assert!(last < 0.02);
        for _ in 0..480 {
            last = g.gain(0.3, -40.0, 0.01, true);
        }
        assert!(last > 0.95);
    }
}
