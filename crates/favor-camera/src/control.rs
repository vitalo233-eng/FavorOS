//! What the hand would do on an old camera: how long the light comes in, what counts as white,
//! where the lens stands. Works on numbers of the raw frame, a small part of its pixels.

use crate::burst;
use crate::hw::v4l::{Layout, Raw};
use crate::tuning::{Tuning, GRID};
use std::collections::VecDeque;
use std::time::Duration;

pub const CELLS: (usize, usize) = (32, 24);
/// Steps of the histogram.
pub const STEPS: usize = 64;

/// The frame in a few numbers. One is a full pixel, black is taken away.
#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    /// Red, green and blue of each cell.
    pub cells: Vec<[f32; 3]>,
    /// Part of each cell that is full.
    pub full: Vec<f32>,
    /// Brightness from dark to full, by the root of the light.
    pub steps: [u32; STEPS],
}

impl Stats {
    pub fn of(data: &[u8], l: Layout, raw: Raw, black: f32) -> Self {
        let (w, h) = (l.width as usize, l.height as usize);
        let (rx, ry) = raw.bayer.red();
        let (rx, ry) = (rx as usize, ry as usize);
        let mut s = Self { cells: vec![[0.0; 3]; CELLS.0 * CELLS.1], full: vec![0.0; CELLS.0 * CELLS.1], steps: [0; STEPS] };
        let top = ((1u32 << raw.bits) - 1) as f32;
        let mut two = [vec![0u16; w + 8], vec![0u16; w + 8]];
        let mut n = vec![0u32; CELLS.0 * CELLS.1];
        // Eight lines and forty eight places of each cell see enough.
        let down = (h / CELLS.1 / 8).max(2) & !1;
        let across = (w / CELLS.0 / 48).max(2) & !1;
        for y in (0..h & !1).step_by(down) {
            burst::line(data, l, raw, y, &mut two[0][..w]);
            burst::line(data, l, raw, y + 1, &mut two[1][..w]);
            let cy = y * CELLS.1 / h;
            for x in (0..w & !1).step_by(across) {
                let c = cy * CELLS.0 + x * CELLS.0 / w;
                let r = two[ry][x + rx] as f32 / top;
                let g = (two[ry][x + 1 - rx] as f32 + two[1 - ry][x + rx] as f32) / 2.0 / top;
                let b = two[1 - ry][x + 1 - rx] as f32 / top;
                let most = r.max(g).max(b);
                s.full[c] += (most > 0.985) as u32 as f32;
                for (k, v) in [r, g, b].into_iter().enumerate() {
                    s.cells[c][k] += (v - black) / (1.0 - black);
                }
                let m = ((most - black) / (1.0 - black)).max(0.0).sqrt();
                s.steps[((m * STEPS as f32) as usize).min(STEPS - 1)] += 1;
                n[c] += 1;
            }
        }
        for (c, n) in n.iter().enumerate() {
            let n = (*n).max(1) as f32;
            s.cells[c] = s.cells[c].map(|v| v / n);
            s.full[c] /= n;
        }
        s
    }

    /// The value below which this part of all pixels lies.
    pub fn below(&self, part: f32) -> f32 {
        let all: u32 = self.steps.iter().sum();
        let mut left = part * all as f32;
        for (i, v) in self.steps.iter().enumerate() {
            left -= *v as f32;
            if left <= 0.0 {
                return ((i as f32 + 1.0) / STEPS as f32).powi(2);
            }
        }
        1.0
    }
}

/// Light a frame got: time and gain of the sensor, and what is added after it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Exposure {
    pub time: Duration,
    pub gain: f32,
    pub after: f32,
}

impl Exposure {
    /// Seconds times gain: what the pixels show.
    pub fn sensor(&self) -> f32 {
        self.time.as_secs_f32() * self.gain
    }
    /// How surely this much light is that of a room, 0..1: the open air needs far less than 1/250 s
    /// at gain one.
    pub fn indoors(&self) -> f32 {
        ((self.sensor() * 800.0).log2() / 1.7).clamp(0.0, 1.0)
    }
    pub fn whole(&self) -> f32 {
        self.sensor() * self.after
    }
}

/// How exposure is shared between time and gain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Program {
    pub time: (Duration, Duration),
    /// A hand holds still this long.
    pub steady: Duration,
    pub gain: f32,
    /// Lamps blink with this period; whole periods show no stripes. Zero: not cared for.
    pub blink: Duration,
}

impl Program {
    pub fn share(&self, whole: f32) -> (Duration, f32) {
        let s = |d: Duration| d.as_secs_f32();
        let (least, steady, most) = (s(self.time.0), s(self.steady).min(s(self.time.1)), s(self.time.1));
        // First time up to a short one, then gain and time together, then gain, then a long time.
        let short = steady.min(0.01);
        let mut t = if whole <= short {
            whole
        } else if whole <= steady * 4.0 {
            short + (steady - short) * ((whole / short).ln() / (steady * 4.0 / short).ln())
        } else if whole <= steady * self.gain {
            steady
        } else {
            (whole / self.gain).min(most)
        }
        .max(least);
        let b = s(self.blink);
        if b > 0.0 && t >= b {
            t = (t / b).round().max(1.0) * b;
            if t > most {
                t = (most / b).floor().max(1.0) * b;
            }
        }
        (Duration::from_secs_f32(t), (whole / t).clamp(1.0, self.gain))
    }
}

/// What the light and the lens go by, on the sensor, of one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Aim {
    /// Someone pointed at it: this place, whatever becomes of the rest.
    Touched([f32; 2]),
    /// A face: it counts most, and bright places are still saved.
    Face([f32; 2]),
}

impl Aim {
    pub fn place(&self) -> [f32; 2] {
        match self {
            Aim::Touched(p) | Aim::Face(p) => *p,
        }
    }
}

/// Keeps the picture as bright as it should be.
pub struct Meter {
    /// The light of the scene as last seen, smoothed: brightness for one second at gain one.
    scene: Option<f32>,
    /// How much darker the sensor is kept to save bright places.
    save: f32,
    given: VecDeque<Exposure>,
    /// Frames until an order shows.
    pub delay: usize,
}

/// Middle grey, a little brighter than on a grey card, as screens want it.
const MIDDLE: f32 = 0.19;

impl Default for Meter {
    fn default() -> Self {
        Self { scene: None, save: 1.0, given: VecDeque::new(), delay: 2 }
    }
}

impl Meter {
    /// Brightness of the picture, the middle of it more than the edges, or a place someone touched.
    fn seen(s: &Stats, white: [f32; 2], at: Option<Aim>) -> f32 {
        let (mut sum, mut all) = (0.0, 0.0);
        for (i, c) in s.cells.iter().enumerate() {
            let (x, y) = ((i % CELLS.0) as f32 / (CELLS.0 - 1) as f32, (i / CELLS.0) as f32 / (CELLS.1 - 1) as f32);
            let w = match at {
                Some(Aim::Touched(p)) => (-((x - p[0]).powi(2) + (y - p[1]).powi(2)) / 0.012).exp() + 0.01,
                Some(Aim::Face(p)) => 3.0 * (-((x - p[0]).powi(2) + (y - p[1]).powi(2)) / 0.015).exp() + 0.12,
                None => 0.35 + (-((x - 0.5).powi(2) + (y - 0.5).powi(2)) / 0.09).exp(),
            };
            let v = (c[0] * white[0] * 0.25 + c[1] * 0.65 + c[2] * white[1] * 0.1).max(0.0);
            // By the root: one lamp does not make a dark room bright.
            sum += v.min(1.2).sqrt() * w;
            all += w;
        }
        (sum / all).powi(2).max(1e-5)
    }

    /// What the next frame should get. `shift` brightens by hand, in stops.
    pub fn next(&mut self, s: &Stats, white: [f32; 2], p: &Program, shift: f32, at: Option<Aim>) -> Exposure {
        // The frame seen now was ordered a few frames ago.
        let was = self.given.front().copied().unwrap_or(Exposure { time: Duration::from_millis(10), gain: 1.0, after: 1.0 });
        let seen = Self::seen(s, white, at) / was.sensor();
        let first = self.scene.is_none();
        let old = self.scene.unwrap_or(seen);
        // Quick far from the aim and slow near it: neither a jump nor a hunt.
        let far = (seen / old).ln().abs();
        let speed = if first { 1.0 } else { (0.08 + far * 0.35).min(0.5) };
        let scene = old * (seen / old).powf(speed);
        self.scene = Some(scene);

        // Night stays a little darker than day: a dark scene is not a grey one.
        let night = (scene.log2() + 1.0).clamp(-6.0, 0.0) * 0.07;
        let want = MIDDLE * (shift + night).exp2() / scene;
        // How far the bright places are over the edge, as the sensor would see them.
        let bright = s.below(0.992) / was.sensor() * want;
        let burnt = s.full.iter().sum::<f32>() / s.full.len() as f32;
        let bright = if burnt > 0.004 { bright.max(self.save * 1.15) } else { bright };
        let save = if matches!(at, Some(Aim::Touched(_))) { 1.0 } else { (bright / 0.9).clamp(1.0, 4.0) };
        self.save *= (save / self.save).powf(if first { 1.0 } else { 0.15 });

        let (time, gain) = p.share(want / self.save);
        let after = (want / (time.as_secs_f32() * gain)).clamp(1.0, 16.0);
        Exposure { time, gain, after }
    }

    /// The light of the scene in every cell, in stops: for seeing that it is another scene.
    pub fn map(&self, s: &Stats) -> Vec<f32> {
        let was = self.shown().map_or(0.01, |e| e.sensor());
        s.cells.iter().map(|c| (c[1].max(1e-4) / was).log2()).collect()
    }

    /// Tells what the sensor was given at last.
    pub fn given(&mut self, e: Exposure) {
        self.given.push_back(e);
        while self.given.len() > self.delay + 1 {
            self.given.pop_front();
        }
    }

    /// Light of the frame that came just now.
    pub fn shown(&self) -> Option<Exposure> {
        self.given.front().copied()
    }

    /// The brightness of the scene in stops, for choosing how a photo is taken.
    pub fn scene(&self) -> f32 {
        self.scene.unwrap_or(1.0).log2()
    }
}

/// Finds what is white in this light.
#[derive(Default)]
pub struct White {
    now: Option<f32>,
    /// How far the light is off the common ones, towards green above zero, by the logarithm.
    tint: f32,
}

impl White {
    /// Returns the red and blue gains and the colour of the light. `indoors`, 0..1: how surely it
    /// is too dark for the open air.
    pub fn next(&mut self, s: &Stats, t: &Tuning, indoors: f32) -> ([f32; 2], f32) {
        let fall = t.falloff(1e6 / self.now.unwrap_or(1e6 / 4800.0));
        let edge = |i: usize, c: usize| {
            let at = |v: usize, n: usize| ((v as f32 + 0.5) / n as f32 * (GRID - 1) as f32).round() as usize;
            fall.as_ref().map_or(1.0, |f| f[(at(i / CELLS.0, CELLS.1) * GRID + at(i % CELLS.0, CELLS.0)) * 3 + c])
        };
        // White under a lamp that is greener than daylight, against white of the other lights.
        let (mut lamp, mut other) = (0.0f32, 0.0f32);
        // Cells that could be grey in a light that exists, each by how near it is.
        let (mut sum, mut all) = (0.0f32, 0.0f32);
        let (mut tint, mut tints) = (0.0f32, 0.0f32);
        for (i, (c, full)) in s.cells.iter().zip(&s.full).enumerate() {
            let c = &[c[0] * edge(i, 0), c[1] * edge(i, 1), c[2] * edge(i, 2)];
            if *full > 0.02 || c[1] < 0.004 || c[0] <= 0.0 || c[2] <= 0.0 {
                continue;
            }
            let g = [c[1] / c[0], c[1] / c[2]];
            let k = t.kelvin(g).clamp(2300.0, 9000.0);
            let e = t.gains(k);
            let off = (g[0] / e[0]).ln().powi(2) + (g[1] / e[1]).ln().powi(2);
            // Daylight and lamps are common, the ends are rare: a red wall is not a candle.
            let common = (-((1e6 / k - 230.0) / 130.0).powi(2)).exp();
            let l = (-t.off_lamps([1.0 / g[0], 1.0 / g[1]]).powi(2) / 0.004).exp() * indoors;
            lamp += l * c[1].min(0.5).sqrt();
            other += (-off / 0.004).exp() * c[1].min(0.5).sqrt();
            let w = (-off / 0.02).exp().max(l) * c[1].min(0.5).sqrt() * (0.25 + common);
            sum += w * 1e6 / k;
            all += w;
            // Coloured lamps: everything is off to one side then. What is grey for sure counts most.
            let w = w + 0.03 * (-off / 0.3).exp() * c[1].min(0.5).sqrt();
            tint += w * (g[0] / e[0]).ln();
            tints += w;
        }
        // Nothing grey in sight: stay, or start from the middle.
        let seen = if all > 0.05 { sum / all } else { self.now.unwrap_or(1e6 / 4800.0) };
        let first = self.now.is_none();
        let old = self.now.unwrap_or(seen);
        let now = old + (seen - old) * 0.08;
        self.now = Some(now);
        // Only a part of it goes: people see that a lamp is coloured. Leaves are green in any light.
        // The green of common lamps goes whole: there nobody sees it.
        let tint = tint / tints.max(1e-3);
        let lamp = lamp / (lamp + other).max(1e-3);
        let tint = if tint < 0.0 { tint * 0.65 } else { tint * (0.3 + 0.7 * lamp) }.clamp(-0.22, 0.12 + 0.13 * lamp);
        self.tint = if first { tint } else { self.tint + (tint - self.tint) * 0.08 };
        (t.gains(1e6 / now).map(|g| g * self.tint.exp()), 1e6 / now)
    }
}

/// How sharp a place is, and how much of that may be nothing but noise.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sharp {
    pub v: f32,
    pub doubt: f32,
}

impl Sharp {
    /// `d` is the mean square of the differences against the square of the brightness, `grain`
    /// what noise alone makes of it. In a dark frame that is more than any edge.
    pub fn of(d: f32, grain: f32) -> Self {
        Self { v: (d - grain).max(1e-7), doubt: 0.3 * grain + 3e-6 }
    }
}

/// The part of a frame a place takes: left, top, width and height in pixels.
pub fn around(w: usize, h: usize, at: [f32; 2], part: f32) -> [usize; 4] {
    let (bw, bh) = (((w as f32 * part) as usize & !7).max(32), ((h as f32 * part) as usize & !1).max(16));
    let x0 = ((at[0].max(0.0) * w as f32) as usize).saturating_sub(bw / 2).min(w - bw) & !1;
    let y0 = ((at[1].max(0.0) * h as f32) as usize).saturating_sub(bh / 2).min(h - bh) & !1;
    [x0, y0, bw, bh]
}

/// Differences of green in a raw frame against its brightness, `part` of the frame around a place.
pub fn sharpness(data: &[u8], l: Layout, raw: Raw, black: f32, noise: [f32; 2], at: [f32; 2], part: f32) -> Sharp {
    let (w, h) = (l.width as usize, l.height as usize);
    let [x0, y0, bw, bh] = around(w, h, at, part);
    let mut v = vec![0u16; w + 8];
    // Green of the row with red.
    let red = raw.bayer.red();
    let from = x0 + (1 - red.0 as usize);
    let low = black * ((1u32 << raw.bits) - 1) as f32;
    let (mut d, mut s, mut n) = (0f64, 0f64, 0u32);
    for y in (y0..y0 + bh).step_by(4) {
        burst::line(data, l, raw, y + red.1 as usize, &mut v[..w]);
        let mut x = from + 4;
        while x + 4 < x0 + bw {
            // Two pixels of a colour together, against the next two: less noise, still fine.
            let a = v[x - 4] as f64 + v[x - 2] as f64 - v[x] as f64 - v[x + 2] as f64;
            d += a * a;
            s += v[x] as f64 - low as f64;
            n += 1;
            x += 4;
        }
    }
    let m = (s / n.max(1) as f64).max(1.0);
    let light = m as f32 / (((1u32 << raw.bits) - 1) as f32 * (1.0 - black));
    // Four pixels in each difference.
    let grain = 4.0 * (noise[0] * light + noise[1]) / (light * light);
    Sharp::of((d / n.max(1) as f64 / (m * m)) as f32, grain)
}

/// Moves the lens until the picture is sharp and leaves it there. It moves again only when the
/// place is far less sharp than it was or the scene is another one, and only after hand and scene
/// came to rest. Then it looks around where it stands first, and runs the whole way only if the
/// sharp place is not near.
pub struct Focus {
    /// Far and near ends worth trying.
    range: [i32; 2],
    /// Width of the sharp place.
    step: i32,
    delay: usize,
    search: Option<Search>,
    at: i32,
    /// Orders not yet seen in a frame; `None` is a frame without a new one.
    sent: VecDeque<Option<i32>>,
    /// Frames a search waits for the light to settle.
    waits: u32,
    /// Sharpness since the last search: the best of it and that of now.
    best: f32,
    slow: f32,
    /// Frames since the last search, and how many it takes at least until the next.
    rest: u32,
    pause: u32,
    /// Frames for which something has been wrong, and for which all has been quiet.
    odd: u32,
    calm: u32,
    /// The scene is another one than that of the last search.
    other: bool,
}

struct Search {
    way: Way,
    seen: Vec<(i32, f32)>,
    left: VecDeque<i32>,
    /// Where the lens stood before.
    home: i32,
    doubt: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// A few places around the present one.
    Near,
    /// From end to end.
    Whole,
    /// Around the top of the whole way.
    Fine,
}

impl Focus {
    pub fn new(range: [i32; 2], step: i32) -> Self {
        let step = if step > 0 { step } else { ((range[1] - range[0]) / 28).max(1) };
        Self { range, step, delay: 2, search: None, at: range[0], sent: VecDeque::new(), waits: 0, best: 0.0, slow: 0.0, rest: 0, pause: PAUSE, odd: 0, calm: 0, other: false }
    }

    /// Looks for the sharp place all over.
    pub fn start(&mut self) {
        self.begin(Way::Whole, self.at);
    }

    /// Somebody chose another place: it may be near the present one.
    pub fn again(&mut self) {
        self.begin(Way::Near, self.at);
    }

    fn begin(&mut self, way: Way, home: i32) {
        let [lo, hi] = self.range;
        let s = self.step;
        let mut left: Vec<i32> = match way {
            Way::Whole => {
                let mut all: Vec<i32> = (lo..=hi).step_by((s * 2) as usize).collect();
                // From the end that is nearer to where the lens stands.
                if self.at > (lo + hi) / 2 {
                    all.reverse();
                }
                all
            }
            Way::Near => (-2..=2).map(|k| (home + k * s * 5 / 4).clamp(lo, hi)).collect(),
            Way::Fine => (-2..=2).map(|k| (home + k * s * 3 / 4).clamp(lo, hi)).collect(),
        };
        left.dedup();
        // A long way takes the lens a moment: its first place is asked for twice.
        left.insert(0, left[0]);
        let home = self.search.as_ref().filter(|_| way == Way::Fine).map_or(home, |s| s.home);
        self.search = Some(Search { way, seen: Vec::new(), left: left.into(), home, doubt: 0.0 });
        self.sent.clear();
        self.waits = if way == Way::Fine { 0 } else { 24 };
        (self.odd, self.other) = (0, false);
    }

    pub fn busy(&self) -> bool {
        self.search.is_some()
    }

    pub fn at(&self) -> i32 {
        self.at
    }

    fn end(&mut self, at: i32, found: bool, home: i32) {
        // Looked in vain, or found what it had: the next time it waits longer.
        self.pause = if found && (at - home).abs() > self.step { PAUSE } else { (self.pause * 2).min(PAUSE * 16) };
        self.at = at;
        self.search = None;
        self.sent.clear();
        (self.best, self.slow, self.rest, self.odd, self.calm) = (0.0, 0.0, 0, 0, 0);
    }

    /// Takes the sharpness of a frame; returns where the lens should go now. While the light is
    /// not `steady` a search does not begin: frames too dark or too bright tell nothing. `other`
    /// says that the scene is not that of the last search any more.
    pub fn next(&mut self, sharp: Sharp, steady: bool, other: bool) -> Option<i32> {
        if self.search.is_none() {
            self.watch(sharp, steady, other);
            return None;
        }
        if self.waits > 0 {
            self.waits = if steady { 0 } else { self.waits - 1 };
            return None;
        }
        let came = if self.sent.len() > self.delay { self.sent.pop_front().flatten() } else { None };
        let s = self.search.as_mut().unwrap();
        if let Some(p) = came {
            // The lens has settled only by the last frame of a place.
            s.seen.retain(|q| q.0 != p);
            s.seen.push((p, sharp.v));
            s.doubt = s.doubt.max(sharp.doubt);
        }
        let top = s.seen.iter().map(|s| s.1).fold(0.0, f32::max);
        // Past the hill: no need to go the whole way.
        if s.way == Way::Whole && top > s.doubt * 3.0 && s.seen.len() > 5 && s.seen.iter().rev().take(4).all(|v| v.1 < top * 0.5) {
            s.left.clear();
        }
        if let Some(p) = s.left.pop_front() {
            self.at = p;
            self.sent.push_back(Some(p));
            return Some(p);
        }
        if self.sent.iter().any(|p| p.is_some()) {
            self.sent.push_back(None);
            return None;
        }
        let low = s.seen.iter().map(|s| s.1).fold(f32::MAX, f32::min);
        let hill = top > low * 1.25 + s.doubt;
        let best = peak(&s.seen).clamp(self.range[0], self.range[1]);
        let (way, home) = (s.way, s.home);
        let ends = s.seen.iter().fold((i32::MAX, i32::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
        match way {
            Way::Fine => self.end(best, true, home),
            Way::Near if hill && (best > ends.0 && best < ends.1 || self.range.contains(&best)) => self.end(best, true, home),
            Way::Near => {
                // Not here. The whole way, unless there is nothing to see at all.
                if top < s.doubt * 2.0 {
                    self.end(home, false, home);
                } else {
                    self.begin(Way::Whole, home);
                    self.waits = 0;
                    return None;
                }
            }
            Way::Whole if hill => {
                self.begin(Way::Fine, best);
                return self.next(sharp, steady, other);
            }
            // A bare wall or the dark: back to where it stood rather than to anywhere.
            Way::Whole => self.end(home, false, home),
        }
        Some(self.at)
    }

    /// While the lens rests: is it time to look again?
    fn watch(&mut self, sharp: Sharp, steady: bool, other: bool) {
        self.rest += 1;
        // The first frames still show the search.
        if self.rest <= self.delay as u32 + 3 {
            return;
        }
        let jump = if self.slow > 0.0 { (sharp.v + sharp.doubt) / (self.slow + sharp.doubt) } else { 1.0 };
        self.slow = if self.slow == 0.0 { sharp.v } else { self.slow * 0.85 + sharp.v * 0.15 };
        // While the hand or the scene moves nothing can be found.
        self.calm = if steady && (0.7..1.45).contains(&jump) { self.calm + 1 } else { 0 };
        self.other |= other;
        self.best = self.best.max(self.slow);
        // Little by little it gets used to a scene; a fall within seconds is still seen.
        self.best += (self.slow - self.best) * 0.004;
        let fell = self.best > sharp.doubt * 4.0 && self.slow < self.best * 0.45;
        self.odd = if fell || self.other { self.odd + 1 } else { 0 };
        // Another scene is a reason of its own, without the long wait after vain searches.
        let pause = if self.other { PAUSE } else { self.pause };
        if self.odd > 10 && self.calm > 6 && self.rest > pause {
            let wide = self.other && self.slow < sharp.doubt * 3.0;
            if wide { self.start() } else { self.again() }
        }
    }
}

/// Frames between two searches at least.
const PAUSE: u32 = 20;

/// The top of the hill through its highest point and the two beside it.
fn peak(seen: &[(i32, f32)]) -> i32 {
    let mut v = seen.to_vec();
    v.sort_by_key(|s| s.0);
    v.dedup_by_key(|s| s.0);
    let Some(i) = (0..v.len()).max_by(|a, b| v[*a].1.total_cmp(&v[*b].1)) else { return 0 };
    if i == 0 || i + 1 == v.len() {
        return v[i].0;
    }
    let ((x0, y0), (x1, y1), (x2, y2)) = (v[i - 1], v[i], v[i + 1]);
    let (a, b) = ((x0 - x1) as f32, (x2 - x1) as f32);
    let (p, q) = (y0 - y1, y2 - y1);
    let d = a * q - b * p;
    if d.abs() < 1e-12 {
        return x1;
    }
    let k = (a * a * q - b * b * p) / (2.0 * d);
    x1 + k.clamp(a, b).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::v4l::Bayer;
    use crate::sim::{self, Scene};

    fn program() -> Program {
        Program { time: (Duration::from_micros(40), Duration::from_millis(600)), steady: Duration::from_micros(33_333), gain: 64.0, blink: Duration::from_millis(10) }
    }

    #[test]
    fn light_is_shared_between_time_and_gain() {
        let p = program();
        for whole in [1e-4f32, 1e-3, 0.02, 0.1, 0.5, 2.0, 20.0] {
            let (t, g) = p.share(whole);
            let got = t.as_secs_f32() * g;
            assert!((got / whole - 1.0).abs() < 0.03 || g == 1.0 || g == 64.0, "{whole}: {t:?} x {g}");
            if t >= Duration::from_millis(10) {
                let n = t.as_secs_f32() / 0.01;
                assert!((n - n.round()).abs() < 1e-3, "stripes at {t:?}");
            }
        }
        assert_eq!(p.share(1e-4).1, 1.0);
        assert!(p.share(1.0).0 <= Duration::from_millis(34));
        assert!(p.share(20.0).0 > Duration::from_millis(250));
    }

    #[test]
    fn a_face_before_a_window_is_seen_and_the_window_too() {
        // A bright scene with a dark face in it, four cells by four.
        let face = |i: usize| (14..18).contains(&(i % CELLS.0)) && (10..14).contains(&(i / CELLS.0));
        let settle = |aim| {
            let mut m = Meter::default();
            let mut e = Exposure { time: Duration::from_millis(10), gain: 1.0, after: 1.0 };
            for _ in 0..80 {
                m.given(e);
                let k = m.shown().unwrap().sensor();
                let cells: Vec<[f32; 3]> = (0..CELLS.0 * CELLS.1).map(|i| [if face(i) { 2.0 * k } else { 40.0 * k }.min(1.0); 3]).collect();
                let s = Stats { full: cells.iter().map(|c| (c[0] >= 1.0) as u32 as f32).collect(), cells, steps: [0; STEPS] };
                e = m.next(&s, [1.0, 1.0], &program(), 0.0, aim);
            }
            e.whole()
        };
        let at = [15.5 / 31.0, 11.5 / 23.0];
        let (none, face, touched) = (settle(None), settle(Some(Aim::Face(at))), settle(Some(Aim::Touched(at))));
        assert!(face > none * 1.15 && touched > face, "{none} {face} {touched}");
    }

    #[test]
    fn the_meter_settles_without_a_hunt() {
        let t = Tuning::of("s5kjns");
        let s = Scene::of_rgb(256, 192, &[118u8; 256 * 192 * 3]);
        for level in [0.05f32, 3.0, 60.0] {
            let mut m = Meter::default();
            let mut e = Exposure { time: Duration::from_millis(10), gain: 1.0, after: 1.0 };
            m.given(e);
            let mut line = VecDeque::from([e, e, e]);
            let mut last = Vec::new();
            for i in 0..90 {
                // Orders show two frames later.
                let now = line.pop_front().unwrap();
                let (d, l, r) = s.raw(&t, 5000.0, level * now.sensor(), 1.0, Bayer::Rggb, (0, 0), i + 1);
                let st = Stats::of(&d, l, r, t.black);
                e = m.next(&st, t.gains(5000.0), &program(), 0.0, None);
                line.push_back(e);
                m.given(e);
                last.push(e.whole());
            }
            let (a, b) = last[75..].iter().fold((f32::MAX, 0f32), |(a, b), v| (a.min(*v), b.max(*v)));
            assert!(b / a < 1.03, "level {level} hunts: {a}..{b}");
            let seen = 0.1812 * level * a / 0.19;
            assert!((0.5..1.6).contains(&seen), "level {level}: {seen}");
        }
    }

    #[test]
    fn white_is_found_in_the_light_of_a_lamp_and_of_the_day() {
        let t = Tuning::of("s5kjns");
        let s = sim::tests::chart(768, 576);
        for kelvin in [2900.0, 4200.0, 6400.0] {
            let (d, l, r) = s.raw(&t, kelvin, 0.6, 1.0, Bayer::Gbrg, (0, 0), 5);
            let st = Stats::of(&d, l, r, t.black);
            let mut w = White::default();
            let got = (0..60).map(|_| w.next(&st, &t, 1.0)).last().unwrap();
            let e = t.gains(kelvin);
            let off = ((got.0[0] / e[0]).ln().abs()).max((got.0[1] / e[1]).ln().abs());
            assert!(off < 0.12, "{kelvin}: found {:.0}, off by {off:.2}", got.1);
        }
    }

    #[test]
    fn a_purple_lamp_loses_a_part_of_its_colour_and_leaves_stay_green() {
        let t = Tuning::of("s5kjns");
        let e = t.gains(5000.0);
        let see = |off: f32| {
            let cell = [0.2 / e[0] / off.exp(), 0.2, 0.2 / e[1] / off.exp()];
            let st = Stats { cells: vec![cell; CELLS.0 * CELLS.1], full: vec![0.0; CELLS.0 * CELLS.1], steps: [0; STEPS] };
            let got = White::default().next(&st, &t, 1.0).0;
            (got[0] / e[0]).ln()
        };
        assert!((-0.23..-0.12).contains(&see(-0.3)), "{}", see(-0.3));
        assert!((0.0..0.13).contains(&see(0.4)), "{}", see(0.4));
        assert!(see(0.0).abs() < 0.02);
    }

    #[test]
    fn white_paper_under_a_green_lamp_is_white() {
        for chip in ["imx766", "ov32b40", "ov13b10", "s5k5e9"] {
            let t = Tuning::of(chip);
            // As green as the norm allows, and a little more.
            for l in t.lamps().iter().flat_map(|l| [*l, [l[0] * 0.97, l[1] * 0.97]]) {
                let cells = vec![[0.2 * l[0], 0.2, 0.2 * l[1]]; CELLS.0 * CELLS.1];
                let st = Stats { cells, full: vec![0.0; CELLS.0 * CELLS.1], steps: [0; STEPS] };
                let green = |indoors: f32| {
                    let mut w = White::default();
                    let g = (0..80).map(|_| w.next(&st, &t, indoors)).last().unwrap().0;
                    // Green against the middle of red and blue.
                    1.0 / (g[0] * l[0] * g[1] * l[1]).sqrt()
                };
                println!("{chip} {l:?}: {:.3} indoors, {:.3} outdoors", green(1.0), green(0.0));
                assert!((green(1.0) - 1.0).abs() < 0.04, "{chip} {l:?}: {}", green(1.0));
            }
        }
    }

    const SURE: f32 = 3e-6;

    /// A lens and a scene whose sharp place may move; the picture follows orders two frames later.
    struct Stand {
        f: Focus,
        line: VecDeque<i32>,
        moves: u32,
    }

    impl Stand {
        fn new(range: [i32; 2], step: i32) -> Self {
            let mut f = Focus::new(range, step);
            f.start();
            Self { f, line: VecDeque::from([range[0]; 2]), moves: 0 }
        }

        fn frame(&mut self, sharp: impl Fn(i32) -> f32, doubt: f32, other: bool) {
            self.line.push_back(self.f.at());
            let now = self.line.pop_front().unwrap();
            let v = sharp(now);
            self.moves += self.f.next(Sharp { v, doubt }, true, other).is_some() as u32;
        }

        fn settle(&mut self, sharp: impl Fn(i32) -> f32, doubt: f32) -> u32 {
            let mut n = 0;
            while self.f.busy() {
                self.frame(&sharp, doubt, false);
                n += 1;
                assert!(n < 80, "never ends");
            }
            n
        }
    }

    fn hill(p: i32, top: i32) -> f32 {
        0.02 + (-((p - top) as f32 / 45.0).powi(2)).exp()
    }

    #[test]
    fn the_lens_finds_the_hill_and_looks_again_when_it_is_gone() {
        for top in [140, 430, 990] {
            let mut s = Stand::new([128, 1023], 32);
            let n = s.settle(|p| hill(p, top), SURE);
            assert!((s.f.at() - top).abs() < 14, "hill {top}, found {} in {n}", s.f.at());
            s.moves = 0;
            (0..200).for_each(|_| s.frame(|p| hill(p, top), SURE, false));
            assert_eq!(s.moves, 0, "it stays where it is sharp");
            // Something else is in front, far from there.
            let next = if top > 500 { 300 } else { 800 };
            (0..150).for_each(|_| s.frame(|p| hill(p, next), SURE, false));
            assert!(!s.f.busy() && (s.f.at() - next).abs() < 14, "hill {next}, found {}", s.f.at());
        }
    }

    #[test]
    fn a_small_step_of_the_scene_does_not_send_the_lens_all_the_way() {
        let mut s = Stand::new([128, 1023], 32);
        s.settle(|p| hill(p, 500), SURE);
        (0..20).for_each(|_| s.frame(|p| hill(p, 500), SURE, false));
        let (mut lo, mut hi) = (i32::MAX, 0);
        for _ in 0..90 {
            s.frame(|p| hill(p, 550), SURE, false);
            (lo, hi) = (lo.min(s.f.at()), hi.max(s.f.at()));
        }
        assert!((s.f.at() - 550).abs() < 14, "found {}", s.f.at());
        assert!(lo > 400 && hi < 640, "it went {lo}..{hi}");
    }

    #[test]
    fn a_bare_wall_and_the_dark_leave_the_lens_in_peace() {
        let mut s = Stand::new([128, 1023], 32);
        s.settle(|p| hill(p, 500), SURE);
        let home = s.f.at();
        s.moves = 0;
        let mut dice = sim::Dice(5);
        // Nothing to hold on to, only what is left of the noise.
        for _ in 0..1800 {
            let v = (dice.next().abs() * 1e-3).max(1e-7);
            s.frame(|_| v, 1e-3, false);
        }
        assert!(s.moves < 60, "{} orders in a minute", s.moves);
        assert_eq!(s.f.at(), home, "and it goes back");
    }

    #[test]
    fn a_shaking_scene_is_waited_for() {
        let mut s = Stand::new([128, 1023], 32);
        s.settle(|p| hill(p, 500), SURE);
        s.moves = 0;
        for i in 0..120 {
            let k = if i % 8 < 4 { 0.1 } else { 1.0 };
            s.frame(|p| hill(p, 500) * k, SURE, false);
        }
        assert_eq!(s.moves, 0);
    }

    #[test]
    fn another_scene_is_looked_at_even_when_it_seems_sharp() {
        let mut s = Stand::new([128, 1023], 32);
        s.settle(|p| hill(p, 300) * 0.01, SURE);
        for i in 0..150 {
            s.frame(|p| hill(p, 700), SURE, i < 20);
        }
        assert!((s.f.at() - 700).abs() < 14, "found {}", s.f.at());
    }

    #[test]
    fn a_blurred_wall_is_less_sharp() {
        let t = Tuning::of("s5kjns");
        let mk = |size: usize| {
            let rgb: Vec<u8> = (0..512 * 384).flat_map(|i| [if (i % 512 / size + i / 512 / size) % 2 == 0 { 190 } else { 60 }; 3]).collect();
            let (d, l, r) = Scene::of_rgb(512, 384, &rgb).raw(&t, 5000.0, 0.5, 1.0, Bayer::Grbg, (0, 0), 3);
            sharpness(&d, l, r, t.black, sim::noise_at(&t, 1.0), [0.5, 0.5], 0.2).v
        };
        assert!(mk(4) > mk(40) * 3.0);
    }

    #[test]
    fn a_dark_beginning_does_not_mislead_the_lens() {
        let sharp = |p: i32| 0.02 + (-((p - 620) as f32 / 70.0).powi(2)).exp();
        let mut f = Focus::new([0, 1023], 0);
        f.start();
        let mut line = VecDeque::from([0, 0]);
        for i in 0..90 {
            line.push_back(f.at());
            let now = line.pop_front().unwrap();
            // Eight frames of grain only.
            f.next(Sharp { v: if i < 8 { 5.0 } else { sharp(now) }, doubt: SURE }, i >= 8, false);
        }
        assert!(!f.busy() && (f.at() - 620).abs() < 25, "found {}", f.at());
        // A light that never settles does not keep the lens for ever.
        let mut f = Focus::new([0, 1023], 0);
        f.start();
        assert!((0..40).any(|_| f.next(Sharp { v: 0.1, doubt: SURE }, false, false).is_some()));
    }

    #[test]
    fn grain_is_not_sharp() {
        let t = Tuning::of("s5kjns");
        let wall = |light: f32, gain: f32| {
            let (d, l, r) = Scene::of_rgb(512, 384, &[120u8; 512 * 384 * 3]).raw(&t, 5000.0, light, gain, Bayer::Grbg, (0, 0), 7);
            sharpness(&d, l, r, t.black, sim::noise_at(&t, gain), [0.5, 0.5], 0.2).v
        };
        let edges: Vec<u8> = (0..512 * 384).flat_map(|i| [if (i % 512 / 4 + i / 512 / 4) % 2 == 0 { 150 } else { 90 }; 3]).collect();
        let (d, l, r) = Scene::of_rgb(512, 384, &edges).raw(&t, 5000.0, 0.5, 1.0, Bayer::Grbg, (0, 0), 3);
        let sharp = sharpness(&d, l, r, t.black, sim::noise_at(&t, 1.0), [0.5, 0.5], 0.2).v;
        assert!(wall(0.02, 16.0) < sharp * 0.2, "{} against {sharp}", wall(0.02, 16.0));
    }
}
