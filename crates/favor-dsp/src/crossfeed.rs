//! Headphones as speakers: each ear hears the low part of the other side, a little later and
//! quieter, as from two speakers in front.
//!
//! The filters are those of bs2b (Bauer stereophonic-to-binaural, © 2005 Boris Mikhaylov, MIT
//! licence), which Easy Effects uses for the same; their low-pass also makes the delay.

const CUT_HZ: f64 = 700.0;

#[derive(Clone, Copy, Default)]
struct Ear {
    lo: f64,
    hi: f64,
    x1: f64,
}

pub struct Crossfeed {
    rate: f64,
    ears: [Ear; 2],
    feed: f32,
    a_lo: f64,
    b_lo: f64,
    a_hi: f64,
    a1_hi: f64,
    b_hi: f64,
    gain: f64,
}

impl Crossfeed {
    pub fn new(rate: f32) -> Self {
        let mut c = Crossfeed {
            rate: rate as f64,
            ears: [Ear::default(); 2],
            feed: f32::NAN,
            a_lo: 0.0,
            b_lo: 0.0,
            a_hi: 1.0,
            a1_hi: 0.0,
            b_hi: 0.0,
            gain: 1.0,
        };
        c.set(0.5);
        c
    }

    /// `amount` 0..1: from a hint of the other side to speakers right in front.
    pub fn set(&mut self, amount: f32) {
        if amount == self.feed {
            return;
        }
        self.feed = amount;
        // bs2b's "feed": the difference between the ears in dB, 9.5 (a hint) … 3 (strong).
        let level = 9.5 - 6.5 * amount.clamp(0.0, 1.0) as f64;
        let gb_lo = level * -5.0 / 6.0 - 3.0;
        let gb_hi = level / 6.0 - 3.0;
        let g_lo = 10f64.powf(gb_lo / 20.0);
        let g_hi = 1.0 - 10f64.powf(gb_hi / 20.0);
        let cut_hi = CUT_HZ * 2f64.powf((gb_lo - 20.0 * g_hi.log10()) / 12.0);
        let x = (-2.0 * std::f64::consts::PI * CUT_HZ / self.rate).exp();
        self.b_lo = x;
        self.a_lo = g_lo * (1.0 - x);
        let x = (-2.0 * std::f64::consts::PI * cut_hi / self.rate).exp();
        self.b_hi = x;
        self.a_hi = 1.0 - g_hi * (1.0 - x);
        self.a1_hi = -x;
        self.gain = 1.0 / (1.0 - g_hi + g_lo);
    }

    #[inline]
    pub fn run(&mut self, l: f32, r: f32) -> (f32, f32) {
        for (e, x) in self.ears.iter_mut().zip([l as f64, r as f64]) {
            e.lo = self.a_lo * x + self.b_lo * e.lo;
            e.hi = self.a_hi * x + self.a1_hi * e.x1 + self.b_hi * e.hi;
            e.x1 = x;
            if e.lo.abs() < 1e-25 {
                e.lo = 0.0;
            }
            if e.hi.abs() < 1e-25 {
                e.hi = 0.0;
            }
        }
        let [a, b] = &self.ears;
        (((a.hi + b.lo) * self.gain) as f32, ((b.hi + a.lo) * self.gain) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(f: f32, amount: f32) -> (f32, f32) {
        let mut c = Crossfeed::new(48000.0);
        c.set(amount);
        let (mut near, mut far) = (0f32, 0f32);
        for i in 0..48000 {
            let x = (2.0 * std::f32::consts::PI * f * i as f32 / 48000.0).sin();
            let (l, r) = c.run(x, 0.0);
            if i > 24000 {
                near = near.max(l.abs());
                far = far.max(r.abs());
            }
        }
        (near, far)
    }

    #[test]
    fn the_other_ear_hears_the_low_part_quieter() {
        let (near, far) = heard(200.0, 0.5);
        let apart = 20.0 * (near / far).log10();
        assert!(apart > 3.0 && apart < 9.5, "{apart}");
        let (near, far) = heard(8000.0, 0.5);
        assert!(20.0 * (near / far).log10() > 18.0);
        assert!(heard(200.0, 1.0).1 > heard(200.0, 0.0).1);
    }

    /// What is in the middle stays as loud and as bright as it was.
    #[test]
    fn the_middle_is_kept() {
        for f in [60.0, 700.0, 3000.0, 12000.0] {
            let mut c = Crossfeed::new(48000.0);
            let mut top = 0f32;
            for i in 0..48000 {
                let x = (2.0 * std::f32::consts::PI * f * i as f32 / 48000.0).sin();
                let (l, r) = c.run(x, x);
                assert_eq!(l, r);
                if i > 24000 {
                    top = top.max(l.abs());
                }
            }
            let db = 20.0 * top.log10();
            assert!(db.abs() < 2.5, "{f}: {db}");
        }
    }
}
