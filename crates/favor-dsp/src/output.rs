//! Output chain (stereo): even volume → preamp → equalizer → bass → detail → air → speech
//! clarity → surround → width → headphones → room → night mode → limiter. Every switch fades
//! its effect in and out, and every effect at its neutral value leaves the sound untouched
//! (only later by the look-ahead of the limiter).

use crate::crossfeed::Crossfeed;
use crate::detail::Detail;
use crate::dynamics::Limiter;
use crate::filters::{db_to_gain, Biquad, Coefs, Delay, OnePole, Shape, Smoothed};
use crate::harmonics::{Air, Bass};
use crate::loudness::AutoLevel;
use crate::multiband::Multiband;
use crate::reverb::Reverb;
use crate::{out, OUTPUT_CONTROLS};

const CEILING: f32 = 0.891; // −1 dBTP
/// Controls move in steps this short, whatever block the host asks for.
const STEP: usize = 64;

/// What the chain is doing now, for the pictures in Settings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meters {
    /// Peaks, falling 20 dB in a third of a second (linear).
    pub input: [f32; 2],
    pub output: [f32; 2],
    /// Loudness before the effects (LUFS) and the gain of the even volume (dB).
    pub loudness: f32,
    pub level_gain: f32,
    /// Gain of the limiter and of the four bands of the night mode (dB, ≤ 0).
    pub limiter: f32,
    pub bands: [f32; 4],
    /// Movement of the deep bass and of the band the air is made from (linear).
    pub bass: f32,
    pub air: f32,
    /// How the detail is shared between its bands.
    pub detail: [f32; crate::detail::BANDS],
    /// Width of the sound that goes out: 0 mono … 1 as much on the sides as in the middle.
    pub width: f32,
}

impl Meters {
    pub const COUNT: usize = 18;

    pub fn to_array(self) -> [f32; Self::COUNT] {
        let (i, o, b, d) = (self.input, self.output, self.bands, self.detail);
        [i[0], i[1], o[0], o[1], self.loudness, self.level_gain, self.limiter, b[0], b[1], b[2], b[3], self.bass, self.air, d[0], d[1], d[2], d[3], self.width]
    }

    pub fn from_array(v: &[f32]) -> Option<Meters> {
        let v: &[f32; Self::COUNT] = v.get(..Self::COUNT)?.try_into().ok()?;
        Some(Meters {
            input: [v[0], v[1]],
            output: [v[2], v[3]],
            loudness: v[4],
            level_gain: v[5],
            limiter: v[6],
            bands: [v[7], v[8], v[9], v[10]],
            bass: v[11],
            air: v[12],
            detail: [v[13], v[14], v[15], v[16]],
            width: v[17],
        })
    }
}

pub struct OutputChain {
    rate: f32,
    p: [Smoothed; out::COUNT],
    level: AutoLevel,
    eq: [[Biquad; 2]; 10],
    eq_set: [[f32; 3]; 10],
    bass_shelf: [Biquad; 2],
    bass_gain: f32,
    bass: Bass,
    detail: Detail,
    air: Air,
    dialog: [Biquad; 2],
    dialog_gain: f32,
    surround_delay: [Delay; 3],
    surround_band: [Biquad; 2],
    side_low: OnePole,
    cross: Crossfeed,
    reverb: Reverb,
    night: Multiband,
    limiter: Limiter,
    dry: [Delay; 2],
    mid_env: f32,
    side_env: f32,
    env_coef: f32,
    top_fall: f32,
    top_in: [f32; 2],
    top_out: [f32; 2],
}

impl OutputChain {
    pub fn new(rate: f32) -> Self {
        let rate = rate.max(8000.0);
        let limiter = Limiter::new(rate);
        let mut c = OutputChain {
            rate,
            p: OUTPUT_CONTROLS.map(|c| Smoothed::new(c.default)),
            level: AutoLevel::new(rate),
            eq: [[Biquad::default(); 2]; 10],
            eq_set: [[f32::NAN; 3]; 10],
            bass_shelf: [Biquad::default(); 2],
            bass_gain: f32::NAN,
            bass: Bass::new(rate),
            detail: Detail::new(rate),
            air: Air::new(rate),
            dialog: [Biquad::default(); 2],
            dialog_gain: f32::NAN,
            surround_delay: [0.0113, 0.0179, 0.0071].map(|s| Delay::new((s * rate) as usize)),
            surround_band: [
                Biquad::new(Coefs::design(Shape::HighPass, 260.0, 0.707, 0.0, rate)),
                Biquad::new(Coefs::design(Shape::LowPass, 7000.0, 0.707, 0.0, rate)),
            ],
            side_low: OnePole::lowpass(140.0, rate),
            cross: Crossfeed::new(rate),
            reverb: Reverb::new(rate),
            night: Multiband::new(rate),
            dry: [Delay::new(limiter.latency()), Delay::new(limiter.latency())],
            limiter,
            mid_env: 0.0,
            side_env: 0.0,
            env_coef: crate::filters::time_coef(150.0, rate),
            top_fall: crate::filters::time_coef(145.0, rate),
            top_in: [0.0; 2],
            top_out: [0.0; 2],
        };
        c.update_filters();
        c
    }

    /// How much later the sound comes out (samples), whatever is switched on.
    pub fn latency(&self) -> usize {
        self.limiter.latency()
    }

    /// Sets control `i` (clamped to its range).
    pub fn set(&mut self, i: usize, v: f32) {
        if let (Some(s), Some(c)) = (self.p.get_mut(i), OUTPUT_CONTROLS.get(i)) {
            let v = if v.is_finite() { v.clamp(c.min, c.max) } else { c.default };
            let v = if c.toggle { if v >= 0.5 { 1.0 } else { 0.0 } } else { v };
            s.target = v;
        }
    }

    /// Sets every control at once, without fading (a fresh start).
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
        let rate = self.rate;
        for b in 0..10 {
            let set = [self.v(out::EQ + b), self.v(out::EQ_FREQ + b), self.v(out::EQ_WIDTH + b)];
            if set != self.eq_set[b] {
                self.eq_set[b] = set;
                let c = if set[0].abs() < 1e-4 { Coefs::IDENTITY } else { Coefs::design(Shape::Peaking, set[1], set[2], set[0], rate) };
                for ch in &mut self.eq[b] {
                    ch.c = c;
                }
            }
        }
        let bass = 7.0 * self.v(out::BASS_ON) * self.v(out::BASS);
        if bass != self.bass_gain {
            self.bass_gain = bass;
            let c = Coefs::design(Shape::LowShelf, 90.0, 0.707, bass, rate);
            for ch in &mut self.bass_shelf {
                ch.c = c;
            }
        }
        let dialog = self.v(out::DIALOG_ON) * self.v(out::DIALOG);
        if dialog != self.dialog_gain {
            self.dialog_gain = dialog;
            // What makes words clear up, what makes them boom down.
            self.dialog[0].c = Coefs::design(Shape::Peaking, 2900.0, 0.75, 7.0 * dialog, rate);
            self.dialog[1].c = Coefs::design(Shape::Peaking, 240.0, 0.9, -3.5 * dialog, rate);
        }
        self.cross.set(self.p[out::CROSSFEED].cur);
    }

    /// Processes a block in place.
    pub fn run(&mut self, l: &mut [f32], r: &mut [f32]) {
        let n = l.len().min(r.len());
        for (l, r) in l[..n].chunks_mut(STEP).zip(r[..n].chunks_mut(STEP)) {
            self.step(l, r);
        }
    }

    fn step(&mut self, l: &mut [f32], r: &mut [f32]) {
        let n = l.len();
        let mut changed = false;
        for s in &mut self.p {
            changed |= s.step(n, self.rate);
        }
        if changed {
            self.update_filters();
        }
        let level = self.v(out::LEVEL_ON);
        let level_target = self.v(out::LEVEL);
        let preamp = db_to_gain(self.v(out::PREAMP));
        let mut eq_active = [0usize; 10];
        let mut eq_n = 0;
        for b in 0..10 {
            if self.eq_set[b][0].abs() > 1e-4 {
                eq_active[eq_n] = b;
                eq_n += 1;
            }
        }
        let bass = self.v(out::BASS_ON) * self.v(out::BASS);
        let detail_on = self.v(out::DETAIL_ON);
        let detail = 1.6 * self.v(out::DETAIL);
        let air = self.v(out::AIR_ON) * self.v(out::AIR);
        let dialog = self.dialog_gain;
        let surround = self.v(out::SURROUND_ON) * self.v(out::SURROUND);
        let crossfeed = self.v(out::CROSSFEED_ON);
        let width = 1.0 + self.v(out::WIDTH_ON) * (self.v(out::WIDTH) - 1.0) + 0.45 * surround;
        let room = 0.8 * self.v(out::ROOM_ON) * self.v(out::ROOM);
        let room_size = self.v(out::ROOM_SIZE);
        let night = self.v(out::COMP_ON);
        let night_amt = self.v(out::COMP);
        let limiter = self.v(out::LIMITER_ON);
        let bypass = self.v(out::BYPASS);

        for i in 0..n {
            let mut a = if l[i].is_finite() { l[i] } else { 0.0 };
            let mut b = if r[i].is_finite() { r[i] } else { 0.0 };
            self.top_in = [a.abs().max(self.top_in[0] * self.top_fall), b.abs().max(self.top_in[1] * self.top_fall)];
            let dry = [self.dry[0].run(a), self.dry[1].run(b)];
            if level > 1e-4 {
                let g = 1.0 + level * (self.level.run(a, b, level_target) - 1.0);
                a *= g;
                b *= g;
            }
            a *= preamp;
            b *= preamp;
            for &band in &eq_active[..eq_n] {
                a = self.eq[band][0].run(a);
                b = self.eq[band][1].run(b);
            }
            if bass > 1e-4 {
                let (h, lift) = self.bass.run(a, b, bass);
                let (sa, sb) = (self.bass_shelf[0].run(a), self.bass_shelf[1].run(b));
                a += (sa - a) * lift + h;
                b += (sb - b) * lift + h;
            }
            if detail_on > 1e-4 {
                let (x, y) = self.detail.run(a, b, detail);
                a += (x - a) * detail_on;
                b += (y - b) * detail_on;
            }
            if air > 1e-4 {
                let (x, y) = self.air.run(a, b, air);
                a += x;
                b += y;
            }
            let mut mid = 0.5 * (a + b);
            let mut side = 0.5 * (a - b);
            if dialog > 1e-4 {
                mid = self.dialog[0].run(mid);
                mid = self.dialog[1].run(mid);
                side *= 1.0 - 0.4 * dialog;
            }
            if (width - 1.0).abs() > 1e-4 {
                // Deep bass stays in the middle: wide, it only loses its force.
                let low = self.side_low.run(side);
                side = low + (side - low) * width;
            }
            if surround > 1e-4 {
                // The room behind: three late copies of the middle, in opposite phase on each
                // side, without bass and without hiss.
                let m = self.surround_band[0].run(mid);
                let m = self.surround_band[1].run(m);
                let [d1, d2, d3] = &mut self.surround_delay;
                side += (0.5 * d1.run(m) - 0.35 * d2.run(m) + 0.3 * d3.run(m)) * 0.75 * surround;
            }
            a = mid + side;
            b = mid - side;
            if crossfeed > 1e-4 {
                let (x, y) = self.cross.run(a, b);
                a += (x - a) * crossfeed;
                b += (y - b) * crossfeed;
            }
            if room > 1e-4 {
                let (x, y) = self.reverb.run(0.5 * (a + b), room_size);
                a += x * room;
                b += y * room;
            }
            if night > 1e-4 {
                let (x, y) = self.night.run(a, b, night_amt);
                a += (x - a) * night;
                b += (y - b) * night;
            }
            if !(a.is_finite() && b.is_finite()) {
                (a, b) = (0.0, 0.0);
            }
            let (mut a, mut b) = self.limiter.run(a, b, CEILING, limiter);
            if bypass > 1e-4 {
                a += (dry[0] - a) * bypass;
                b += (dry[1] - b) * bypass;
            }
            self.top_out = [a.abs().max(self.top_out[0] * self.top_fall), b.abs().max(self.top_out[1] * self.top_fall)];
            let (m, s) = ((a + b).abs(), (a - b).abs());
            self.mid_env = m + self.env_coef * (self.mid_env - m);
            self.side_env = s + self.env_coef * (self.side_env - s);
            l[i] = a;
            r[i] = b;
        }
    }

    pub fn meters(&self) -> Meters {
        let on = |v: f32, k: f32| if k > 0.5 { v } else { 0.0 };
        let night = self.v(out::COMP_ON);
        Meters {
            input: self.top_in,
            output: self.top_out,
            loudness: if self.v(out::LEVEL_ON) > 0.5 { self.level.meter.momentary } else { -120.0 },
            level_gain: on(crate::filters::gain_to_db(self.level.gain), self.v(out::LEVEL_ON)),
            limiter: on(crate::filters::gain_to_db(self.limiter.gain), self.v(out::LIMITER_ON)),
            bands: self.night.gr.map(|g| on(g, night)),
            bass: on(self.bass.motion, self.v(out::BASS_ON)),
            air: on(self.air.motion, self.v(out::AIR_ON)),
            detail: self.detail.share,
            width: (self.side_env / (self.mid_env + 1e-5)).min(1.5) * f32::from(self.mid_env > 1e-4),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defaults;

    fn sine(f: f32, amp: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| (2.0 * std::f32::consts::PI * f * i as f32 / 48000.0).sin() * amp).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn defaults_leave_the_sound_untouched() {
        let mut c = OutputChain::new(48000.0);
        let mut l = sine(440.0, 0.5, 4800);
        let mut r = sine(660.0, 0.3, 4800);
        let (l0, r0) = (l.clone(), r.clone());
        for (bl, br) in l.chunks_mut(256).zip(r.chunks_mut(256)) {
            c.run(bl, br);
        }
        let d = c.latency();
        assert!(d < 300, "{d}");
        for i in d..4800 {
            assert!((l[i] - l0[i - d]).abs() < 1e-5 && (r[i] - r0[i - d]).abs() < 1e-5);
        }
    }

    #[test]
    fn comparing_gives_the_sound_as_it_came() {
        let mut v = defaults(&OUTPUT_CONTROLS);
        v[out::EQ + 5] = 9.0;
        v[out::ROOM_ON] = 1.0;
        v[out::LEVEL_ON] = 1.0;
        v[out::BYPASS] = 1.0;
        let mut c = OutputChain::new(48000.0);
        c.set_now(&v);
        let mut l = sine(1000.0, 0.2, 9600);
        let mut r = sine(300.0, 0.2, 9600);
        let (l0, r0) = (l.clone(), r.clone());
        c.run(&mut l, &mut r);
        let d = c.latency();
        for i in d..9600 {
            assert!((l[i] - l0[i - d]).abs() < 1e-5 && (r[i] - r0[i - d]).abs() < 1e-5);
        }
    }

    #[test]
    fn equalizer_band_lifts_its_frequency() {
        let mut v = defaults(&OUTPUT_CONTROLS);
        v[out::EQ + 5] = 6.0; // 1 kHz
        let mut c = OutputChain::new(48000.0);
        c.set_now(&v);
        let mut l = sine(1000.0, 0.1, 48000);
        let mut r = l.clone();
        for (bl, br) in l.chunks_mut(512).zip(r.chunks_mut(512)) {
            c.run(bl, br);
        }
        let gain = 20.0 * (rms(&l[24000..]) / rms(&sine(1000.0, 0.1, 24000))).log10();
        assert!((gain - 6.0).abs() < 0.2, "{gain}");
    }

    #[test]
    fn heavy_boost_never_clips_with_the_limiter() {
        let mut v = defaults(&OUTPUT_CONTROLS);
        v[out::PREAMP] = 12.0;
        for b in 0..10 {
            v[out::EQ + b] = 12.0;
        }
        v[out::BASS_ON] = 1.0;
        v[out::BASS] = 1.0;
        v[out::ROOM_ON] = 1.0;
        v[out::SURROUND_ON] = 1.0;
        v[out::DETAIL_ON] = 1.0;
        v[out::AIR_ON] = 1.0;
        let mut c = OutputChain::new(48000.0);
        c.set_now(&v);
        let mut l = sine(80.0, 0.9, 48000);
        let mut r = sine(3000.0, 0.9, 48000);
        for (bl, br) in l.chunks_mut(1024).zip(r.chunks_mut(1024)) {
            c.run(bl, br);
        }
        assert!(l.iter().chain(r.iter()).all(|x| x.is_finite() && x.abs() <= CEILING + 1e-4));
    }

    #[test]
    fn switching_an_effect_fades_without_jumps() {
        let mut c = OutputChain::new(48000.0);
        let mut l = sine(200.0, 0.3, 9600);
        let mut r = l.clone();
        let mut prev = 0f32;
        let mut worst = 0f32;
        for (k, (bl, br)) in l.chunks_mut(256).zip(r.chunks_mut(256)).enumerate() {
            if k == 10 {
                c.set(out::BASS_ON, 1.0);
                c.set(out::BASS, 1.0);
            }
            c.run(bl, br);
            for &x in bl.iter() {
                worst = worst.max((x - prev).abs());
                prev = x;
            }
        }
        // A 200 Hz sine at 0.3 moves at most ~0.008 per sample; boosted, a few times more.
        assert!(worst < 0.06, "{worst}");
    }

    #[test]
    fn compressor_brings_loud_and_quiet_closer() {
        let mut v = defaults(&OUTPUT_CONTROLS);
        v[out::COMP_ON] = 1.0;
        v[out::COMP] = 1.0;
        let level = |amp: f32| {
            let mut c = OutputChain::new(48000.0);
            c.set_now(&v);
            let mut l = sine(500.0, amp, 48000);
            let mut r = l.clone();
            for (bl, br) in l.chunks_mut(512).zip(r.chunks_mut(512)) {
                c.run(bl, br);
            }
            20.0 * rms(&l[24000..]).log10()
        };
        let spread = level(0.8) - level(0.02);
        assert!(spread < 32.0 * 0.6, "{spread}");
    }

    #[test]
    fn a_band_moved_and_narrowed_lifts_only_there() {
        let mut v = defaults(&OUTPUT_CONTROLS);
        v[out::EQ + 5] = 9.0;
        v[out::EQ_FREQ + 5] = 1500.0;
        v[out::EQ_WIDTH + 5] = 6.0;
        let gain = |f: f32| {
            let mut c = OutputChain::new(48000.0);
            c.set_now(&v);
            let mut l = sine(f, 0.1, 48000);
            let mut r = l.clone();
            c.run(&mut l, &mut r);
            20.0 * (rms(&l[24000..]) / rms(&sine(f, 0.1, 24000))).log10()
        };
        assert!((gain(1500.0) - 9.0).abs() < 0.2);
        assert!(gain(1000.0) < 1.0);
        assert!((crate::eq_response_db(&v, 1500.0) - 9.0).abs() < 0.1);
    }

    /// Every effect alone at full strength: finite, not silent, not louder than the ceiling.
    #[test]
    fn every_effect_is_well_behaved_at_every_rate() {
        for rate in [44100.0, 48000.0, 96000.0] {
            for on in (0..out::COUNT).filter(|i| OUTPUT_CONTROLS[*i].toggle && *i != out::LIMITER_ON) {
                let mut v = defaults(&OUTPUT_CONTROLS);
                v[on] = 1.0;
                if OUTPUT_CONTROLS.get(on + 1).is_some_and(|c| !c.toggle) && on != out::LEVEL_ON {
                    v[on + 1] = OUTPUT_CONTROLS[on + 1].max;
                }
                let mut c = OutputChain::new(rate);
                c.set_now(&v);
                let mut l = sine(220.0, 0.4, 48000);
                let mut r = sine(3300.0, 0.4, 48000);
                for (bl, br) in l.chunks_mut(441).zip(r.chunks_mut(441)) {
                    c.run(bl, br);
                }
                assert!(l.iter().chain(&r).all(|x| x.is_finite() && x.abs() <= CEILING + 1e-4), "{rate} {on}");
                assert!(rms(&l[24000..]) > 0.05, "{rate} {}", OUTPUT_CONTROLS[on].name);
                let m = c.meters();
                assert!(m.output[0] > 0.05 && m.input[0] > 0.3);
            }
        }
    }
}
