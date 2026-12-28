//! Microphone chain (mono): low cut → noise suppression (RNNoise) → noise gate → automatic
//! gain → de-esser → voice equalizer → gain → limiter.
//!
//! RNNoise works on 10 ms frames at 48 kHz, so the chain always delays the sound by one frame
//! (also with suppression off: switching it never makes the voice jump) and by the look-ahead
//! of the limiter. At other rates the suppression is skipped.

use nnnoiseless::DenoiseState;

use crate::dynamics::{Compressor, DeEsser, Gate, Limiter};
use crate::filters::{db_to_gain, gain_to_db, time_coef, Biquad, Coefs, Shape, Smoothed};
use crate::loudness::k_weighting;
use crate::{mic, MIC_CONTROLS};

const FRAME: usize = DenoiseState::FRAME_SIZE;
const CEILING: f32 = 0.891;
const STEP: usize = 64;

/// Brings a voice to an even level. It listens only while somebody speaks: in the pauses the
/// gain stands still, so the noise of the room does not come up between the words.
struct Leveler {
    k: [Biquad; 2],
    energy: f32,
    coef: f32,
    /// dB.
    gain: f32,
    up: f32,
    down: f32,
    spoken: usize,
    settle: usize,
}

impl Leveler {
    const TARGET: f32 = -20.0;

    fn new(rate: f32) -> Self {
        let c = k_weighting(rate);
        Leveler {
            k: [Biquad::new(c[0]), Biquad::new(c[1])],
            energy: 0.0,
            coef: time_coef(300.0, rate),
            gain: 0.0,
            up: 9.0 / rate,
            down: 30.0 / rate,
            spoken: 0,
            settle: (0.15 * rate) as usize,
        }
    }

    #[inline]
    fn run(&mut self, x: f32, voice: bool, most: f32) -> f32 {
        let y = self.k[0].run(x);
        let y = self.k[1].run(y);
        if voice {
            self.energy = y * y + self.coef * (self.energy - y * y);
            self.spoken += 1;
            if self.spoken > self.settle {
                let level = 10.0 * (self.energy + 1e-10).log10();
                let goal = (Self::TARGET - level).clamp(-12.0, most);
                self.gain += (goal - self.gain).clamp(-self.down, self.up);
            }
        } else {
            self.spoken = 0;
        }
        db_to_gain(self.gain.min(most))
    }
}

/// What the chain is doing now, for the pictures in Settings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meters {
    /// Peaks, falling 20 dB in a third of a second (linear).
    pub input: f32,
    pub output: f32,
    /// Voice probability (0..1).
    pub voice: f32,
    /// How much of the sound was noise and went away (dB, ≤ 0).
    pub noise: f32,
    /// Gain of the gate, the automatic gain, the de-esser and the limiter (dB).
    pub gate: f32,
    pub agc: f32,
    pub deess: f32,
    pub limiter: f32,
}

impl Meters {
    pub const COUNT: usize = 8;

    pub fn to_array(self) -> [f32; Self::COUNT] {
        [self.input, self.output, self.voice, self.noise, self.gate, self.agc, self.deess, self.limiter]
    }

    pub fn from_array(v: &[f32]) -> Option<Meters> {
        let v: &[f32; Self::COUNT] = v.get(..Self::COUNT)?.try_into().ok()?;
        Some(Meters { input: v[0], output: v[1], voice: v[2], noise: v[3], gate: v[4], agc: v[5], deess: v[6], limiter: v[7] })
    }
}

pub struct MicChain {
    rate: f32,
    p: [Smoothed; mic::COUNT],
    hpf: [Biquad; 2],
    low: Biquad,
    presence: Biquad,
    air: Biquad,
    eq_set: [f32; 3],
    denoise: Option<Box<DenoiseState<'static>>>,
    fifo_in: Vec<f32>,
    fifo_out: std::collections::VecDeque<(f32, f32)>,
    frame_in: Vec<f32>,
    frame_out: Vec<f32>,
    /// Voice probability of the last frame (0..1).
    pub vad: f32,
    /// Samples left of "somebody speaks" after the last sure frame.
    speaking: usize,
    /// Level where there is no RNNoise to tell a voice.
    heard: f32,
    heard_fall: f32,
    gate: Gate,
    agc: Leveler,
    comp: Compressor,
    deess: DeEsser,
    limiter: Limiter,
    top_fall: f32,
    top_in: f32,
    top_out: f32,
    noise: f32,
}

impl MicChain {
    pub fn new(rate: f32) -> Self {
        let rate = rate.max(8000.0);
        let with_rnn = (rate - 48000.0).abs() < 1.0;
        let hp = |q| Biquad::new(Coefs::design(Shape::HighPass, 80.0, q, 0.0, rate));
        let mut c = MicChain {
            rate,
            p: MIC_CONTROLS.map(|c| Smoothed::new(c.default)),
            // Fourth order Butterworth.
            hpf: [hp(0.541), hp(1.307)],
            low: Biquad::default(),
            presence: Biquad::default(),
            air: Biquad::default(),
            eq_set: [f32::NAN; 3],
            denoise: with_rnn.then(DenoiseState::new),
            fifo_in: Vec::with_capacity(FRAME),
            fifo_out: std::collections::VecDeque::with_capacity(FRAME * 4),
            frame_in: vec![0.0; FRAME],
            frame_out: vec![0.0; FRAME],
            vad: 0.0,
            speaking: 0,
            heard: 0.0,
            heard_fall: time_coef(60.0, rate),
            gate: Gate::new(rate),
            agc: Leveler::new(rate),
            comp: Compressor::new(6.0, 140.0, rate),
            deess: DeEsser::new(rate),
            limiter: Limiter::new(rate),
            top_fall: time_coef(145.0, rate),
            top_in: 0.0,
            top_out: 0.0,
            noise: 0.0,
        };
        if c.denoise.is_some() {
            c.fifo_out.extend(std::iter::repeat_n((0.0, 0.0), FRAME));
        }
        c.update_filters();
        c
    }

    pub fn set(&mut self, i: usize, v: f32) {
        if let (Some(s), Some(c)) = (self.p.get_mut(i), MIC_CONTROLS.get(i)) {
            let v = if v.is_finite() { v.clamp(c.min, c.max) } else { c.default };
            s.target = if c.toggle { if v >= 0.5 { 1.0 } else { 0.0 } } else { v };
        }
    }

    pub fn set_now(&mut self, values: &[f32]) {
        for (i, v) in values.iter().enumerate() {
            self.set(i, *v);
        }
        for s in &mut self.p {
            s.cur = s.target;
        }
        self.update_filters();
    }

    fn v(&self, i: usize) -> f32 {
        self.p[i].cur
    }

    fn update_filters(&mut self) {
        let g = [self.v(mic::VOICE_LOW), self.v(mic::VOICE_PRESENCE), self.v(mic::VOICE_AIR)];
        let rate = self.rate;
        let design = |shape, f, q, g: f32| if g.abs() < 1e-4 { Coefs::IDENTITY } else { Coefs::design(shape, f, q, g, rate) };
        if g[0] != self.eq_set[0] {
            self.low.c = design(Shape::LowShelf, 180.0, 0.707, g[0]);
        }
        if g[1] != self.eq_set[1] {
            self.presence.c = design(Shape::Peaking, 3200.0, 0.8, g[1]);
        }
        if g[2] != self.eq_set[2] {
            self.air.c = design(Shape::HighShelf, 9000.0, 0.707, g[2]);
        }
        self.eq_set = g;
    }

    /// Runs the suppressor on a full frame: (dry, wet) pairs go to the output queue.
    fn flush_frame(&mut self) {
        let Some(d) = self.denoise.as_mut() else { return };
        for (o, x) in self.frame_in.iter_mut().zip(&self.fifo_in) {
            *o = x * 32768.0;
        }
        self.vad = d.process_frame(&mut self.frame_out, &self.frame_in);
        if self.vad > 0.6 {
            self.speaking = (0.25 * self.rate) as usize;
        }
        let (mut before, mut after) = (1e-10f32, 1e-10f32);
        for (dry, wet) in self.fifo_in.iter().zip(&self.frame_out) {
            let wet = if wet.is_finite() { wet / 32768.0 } else { 0.0 };
            before += dry * dry;
            after += wet * wet;
            self.fifo_out.push_back((*dry, wet));
        }
        let gone = (10.0 * (after / before).log10()).clamp(-60.0, 0.0);
        self.noise += (gone - self.noise) * 0.2;
        self.fifo_in.clear();
    }

    /// Processes a block in place.
    pub fn run(&mut self, buf: &mut [f32]) {
        for b in buf.chunks_mut(STEP) {
            self.step(b);
        }
    }

    fn step(&mut self, buf: &mut [f32]) {
        let mut changed = false;
        for s in &mut self.p {
            changed |= s.step(buf.len(), self.rate);
        }
        if changed {
            self.update_filters();
        }
        let hpf = self.v(mic::HPF_ON);
        let denoise = self.v(mic::DENOISE_ON) * self.v(mic::DENOISE);
        let gate_on = self.v(mic::GATE_ON);
        let gate_thr = self.v(mic::GATE);
        let agc = self.v(mic::AGC_ON);
        let agc_amt = self.v(mic::AGC);
        let most = 6.0 + 18.0 * agc_amt;
        let (threshold, ratio) = (-18.0 - 6.0 * agc_amt, 1.8 + 1.7 * agc_amt);
        let deess_on = self.v(mic::DEESS_ON);
        let deess = self.v(mic::DEESS);
        let gain = db_to_gain(self.v(mic::GAIN));
        let eq_on = self.eq_set.iter().any(|g| g.abs() > 1e-4);

        for x in buf.iter_mut() {
            let mut s = if x.is_finite() { *x } else { 0.0 };
            self.top_in = s.abs().max(self.top_in * self.top_fall);
            let f = self.hpf[0].run(s);
            let f = self.hpf[1].run(f);
            s += hpf * (f - s);
            if self.denoise.is_some() {
                self.fifo_in.push(s);
                if self.fifo_in.len() == FRAME {
                    self.flush_frame();
                }
                let (dry, wet) = self.fifo_out.pop_front().unwrap_or((0.0, 0.0));
                s = dry + denoise * (wet - dry);
            }
            self.speaking = self.speaking.saturating_sub(1);
            if gate_on > 1e-4 {
                // With suppression on, noise above the threshold (keys, fans) keeps it shut
                // unless the frame sounds like a voice.
                let voice = denoise < 0.5 || self.vad > 0.25;
                let g = self.gate.gain(s, gate_thr, 0.003, voice);
                s *= 1.0 + gate_on * (g - 1.0);
            }
            if agc > 1e-4 {
                let voice = if self.denoise.is_some() { self.speaking > 0 } else { self.heard > 0.004 };
                self.heard = s.abs().max(self.heard * self.heard_fall);
                let g = self.agc.run(s, voice, most);
                let g = g * self.comp.gain((s * g).abs(), threshold, ratio, 2.0);
                s *= 1.0 + agc * (g - 1.0);
            }
            if deess_on > 1e-4 {
                s += deess_on * (self.deess.run(s, deess) - s);
            }
            if eq_on {
                s = self.air.run(self.presence.run(self.low.run(s)));
            }
            s *= gain;
            if !s.is_finite() {
                s = 0.0;
            }
            s = self.limiter.run(s, s, CEILING, 1.0).0;
            self.top_out = s.abs().max(self.top_out * self.top_fall);
            *x = s;
        }
    }

    /// Delay of the chain in samples.
    pub fn latency(&self) -> usize {
        self.limiter.latency() + if self.denoise.is_some() { FRAME } else { 0 }
    }

    pub fn meters(&self) -> Meters {
        let on = |v: f32, i: usize| if self.p[i].cur > 0.5 { v } else { 0.0 };
        let agc = self.agc.gain.min(6.0 + 18.0 * self.p[mic::AGC].cur) + self.comp.gr;
        Meters {
            input: self.top_in,
            output: self.top_out,
            voice: self.vad,
            noise: on(self.noise * self.p[mic::DENOISE].cur, mic::DENOISE_ON),
            gate: on(gain_to_db(self.gate.g), mic::GATE_ON),
            agc: on(agc, mic::AGC_ON),
            deess: on(self.deess.gr, mic::DEESS_ON),
            limiter: gain_to_db(self.limiter.gain),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defaults;

    fn noise(n: usize, amp: f32, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                ((s >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * amp
            })
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    #[test]
    fn suppression_takes_steady_noise_away() {
        let mut c = MicChain::new(48000.0);
        c.set_now(&defaults(&MIC_CONTROLS));
        let mut x = noise(48000 * 3, 0.05, 7);
        let before = rms(&x[96000..]);
        for b in x.chunks_mut(480) {
            c.run(b);
        }
        let after = rms(&x[96000..]);
        assert!(after < before * 0.3, "{before} -> {after}");
    }

    #[test]
    fn everything_off_is_a_pure_delay() {
        let mut v = defaults(&MIC_CONTROLS);
        v[mic::HPF_ON] = 0.0;
        v[mic::DENOISE_ON] = 0.0;
        let mut c = MicChain::new(48000.0);
        c.set_now(&v);
        let x0 = noise(9600, 0.2, 3);
        let mut x = x0.clone();
        for b in x.chunks_mut(256) {
            c.run(b);
        }
        let d = c.latency();
        for i in d..9600 {
            assert!((x[i] - x0[i - d]).abs() < 1e-5);
        }
    }

    #[test]
    fn other_rates_work_without_suppression() {
        let mut c = MicChain::new(44100.0);
        assert!(c.latency() < FRAME);
        let mut x = noise(4410, 0.2, 5);
        c.run(&mut x);
        assert!(x.iter().all(|v| v.is_finite()));
    }

    /// Something like a voice: a buzz of 140 Hz with formants, in syllables.
    fn voice(n: usize, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / 48000.0;
                let w = 2.0 * std::f32::consts::PI * t * (140.0 + 12.0 * (t * 5.0).sin());
                let s: f32 = (1..24).map(|h| (w * h as f32).sin() / (1.0 + ((h as f32 * 140.0 - 700.0) / 400.0).powi(2))).sum();
                s * amp * (0.5 - 0.5 * (t * 2.0 * std::f32::consts::PI * 3.0).cos())
            })
            .collect()
    }

    #[test]
    fn quiet_and_loud_voices_come_out_alike_and_pauses_stay_quiet() {
        let mut v = defaults(&MIC_CONTROLS);
        v[mic::DENOISE_ON] = 0.0;
        v[mic::AGC_ON] = 1.0;
        v[mic::AGC] = 1.0;
        let level = |amp: f32| {
            let mut c = MicChain::new(48000.0);
            // Whether RNNoise takes this buzz for a voice is not what is tested here.
            c.denoise = None;
            c.set_now(&v);
            let mut x = voice(48000 * 8, amp);
            c.run(&mut x);
            let spoken = 20.0 * rms(&x[48000 * 5..]).log10();
            let mut pause = noise(48000 * 2, 0.0005, 9);
            c.run(&mut pause);
            (spoken, 20.0 * rms(&pause[48000..]).log10())
        };
        let (quiet, pause) = level(0.012);
        let (loud, _) = level(0.2);
        assert!((quiet - loud).abs() < 5.0, "{quiet} {loud}");
        assert!(quiet > -30.0);
        assert!(pause < quiet - 20.0, "{pause} {quiet}");
    }

    #[test]
    fn readings_survive_the_way() {
        let m = crate::output::Meters { input: [0.1, 0.2], loudness: -18.0, bands: [0.0, -1.0, -2.0, -3.0], width: 0.4, ..Default::default() };
        assert_eq!(crate::output::Meters::from_array(&m.to_array()), Some(m));
        let m = crate::voice::Meters { voice: 0.9, noise: -20.0, limiter: -1.0, ..Default::default() };
        assert_eq!(crate::voice::Meters::from_array(&m.to_array()), Some(m));
        assert_eq!(crate::voice::Meters::from_array(&[0.0; 3]), None);
    }
}
