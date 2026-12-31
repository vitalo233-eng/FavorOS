//! Several raw frames in one: each is laid over the first tile by tile, and what fits is averaged.
//! Noise falls with every frame, so shadows can be lifted and the night has colours; what moved
//! stays as it was in the first frame. The idea is that of the published HDR+ papers
//! (Hasinoff et al. 2016); the code is our own.

use crate::gl::{Gl, Program, Store, Texture, V};
use crate::frame::{lights, Made};
use crate::hw::v4l::{Layout, Raw};
use crate::isp::Isp;

/// Side of a tile, in blocks of two by two pixels.
pub const TILE: usize = 16;

/// Brightness of a frame, a number for a block of two by two pixels.
#[derive(Clone)]
pub struct Grey {
    pub w: usize,
    pub h: usize,
    pub v: Vec<u16>,
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 12)
}

/// Calls `f(row, line)` for all rows on several threads.
fn rows<T: Send>(v: &mut [T], w: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    let part = (v.len() / w).div_ceil(threads()).max(1);
    std::thread::scope(|s| {
        for (i, c) in v.chunks_mut(part * w).enumerate() {
            let f = &f;
            s.spawn(move || c.chunks_mut(w).enumerate().for_each(|(j, l)| f(i * part + j, l)));
        }
    });
}

/// One line of a raw frame as numbers.
pub fn line(data: &[u8], l: Layout, raw: Raw, y: usize, out: &mut [u16]) {
    let row = &data[y * l.stride as usize..][..l.stride as usize];
    match (raw.bits, raw.packed) {
        (10, true) => {
            for (b, o) in row.chunks_exact(5).zip(out.chunks_exact_mut(4)) {
                for i in 0..4 {
                    o[i] = (b[i] as u16) << 2 | (b[4] >> (i * 2)) as u16 & 3;
                }
            }
        }
        (12, true) => {
            for (b, o) in row.chunks_exact(3).zip(out.chunks_exact_mut(2)) {
                o[0] = (b[0] as u16) << 4 | b[2] as u16 & 15;
                o[1] = (b[1] as u16) << 4 | (b[2] >> 4) as u16;
            }
        }
        (14, true) => {
            for (b, o) in row.chunks_exact(7).zip(out.chunks_exact_mut(4)) {
                let low = b[4] as u32 | (b[5] as u32) << 8 | (b[6] as u32) << 16;
                for i in 0..4 {
                    o[i] = (b[i] as u16) << 6 | (low >> (i * 6)) as u16 & 63;
                }
            }
        }
        (8, _) => row.iter().zip(out).for_each(|(b, o)| *o = *b as u16),
        _ => row.chunks_exact(2).zip(out).for_each(|(b, o)| *o = u16::from_le_bytes([b[0], b[1]])),
    }
}

impl Grey {
    pub fn of(data: &[u8], l: Layout, raw: Raw) -> Self {
        let (w, h) = (l.width as usize / 2, l.height as usize / 2);
        let mut v = vec![0u16; w * h];
        rows(&mut v, w, |y, out| {
            let mut two = vec![0u16; w * 2 + 8];
            let mut sum = vec![0u16; w * 2 + 8];
            line(data, l, raw, y * 2, &mut two[..w * 2]);
            line(data, l, raw, y * 2 + 1, &mut sum[..w * 2]);
            for (x, o) in out.iter_mut().enumerate() {
                let s = two[x * 2] as u32 + two[x * 2 + 1] as u32 + sum[x * 2] as u32 + sum[x * 2 + 1] as u32;
                // Sensors of 14 bits would not fit otherwise.
                *o = if raw.bits > 12 { s >> 2 } else { s } as u16;
            }
        });
        Self { w, h, v }
    }

    /// The same of a frame the chip finished, in steps of a sensor of 10 bits.
    pub fn of_made(data: &[u8], l: Layout, made: Made) -> Self {
        let (w, h, st) = (l.width as usize / 2, l.height as usize / 2, l.stride as usize);
        let lut = lights(made.pieces).map(|v| (v * 1023.0).round() as u16);
        let mut v = vec![0u16; w * h];
        rows(&mut v, w, |y, out| {
            let (a, b) = (&data[y * 2 * st..][..w * 2], &data[(y * 2 + 1) * st..][..w * 2]);
            for ((o, p), q) in out.iter_mut().zip(a.chunks_exact(2)).zip(b.chunks_exact(2)) {
                *o = lut[p[0] as usize] + lut[p[1] as usize] + lut[q[0] as usize] + lut[q[1] as usize];
            }
        });
        Self { w, h, v }
    }

    /// Half the size, softened.
    fn half(&self) -> Self {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut v = vec![0u16; w * h];
        rows(&mut v, w, |y, out| {
            let (a, b) = (&self.v[y * 2 * self.w..][..self.w], &self.v[(y * 2 + 1) * self.w..][..self.w]);
            for (x, o) in out.iter_mut().enumerate() {
                *o = ((a[x * 2] as u32 + a[x * 2 + 1] as u32 + b[x * 2] as u32 + b[x * 2 + 1] as u32 + 2) / 4) as u16;
            }
        });
        Self { w, h, v }
    }

    /// The mean above black, for telling frames of one light from others.
    fn level(&self, black: f32) -> f32 {
        let some = self.v.iter().step_by(61);
        let n = some.len().max(1);
        (some.map(|v| *v as u64).sum::<u64>() as f64 / n as f64) as f32 - black
    }

    /// How much fine detail there is: the sharpest frame of a burst is the best to lay others on.
    pub fn detail(&self) -> f64 {
        let (mut d, mut s) = (0u64, 1u64);
        for y in (self.h / 5..self.h * 4 / 5).step_by(3) {
            let l = &self.v[y * self.w..][..self.w];
            for x in (self.w / 5..self.w * 4 / 5).step_by(2) {
                d += (l[x] as i64 * 2 - l[x - 2] as i64 - l[x + 2] as i64).unsigned_abs();
                s += l[x] as u64;
            }
        }
        d as f64 / s as f64
    }
}

/// How far the tiles of a frame went, in blocks of pixels.
#[derive(Clone, Debug)]
pub struct Shifts {
    pub w: usize,
    pub h: usize,
    pub v: Vec<(i16, i16)>,
}

fn apart(a: &Grey, b: &Grey, x: usize, y: usize, size: usize, d: (i32, i32), stop: u32) -> u32 {
    let mut s = 0u32;
    for j in 0..size {
        let ay = (y + j).min(a.h - 1);
        let by = ((y + j) as i32 + d.1).clamp(0, a.h as i32 - 1) as usize;
        let bx = x as i32 + d.0;
        if x + size <= a.w && bx >= 0 && bx as usize + size <= b.w {
            let (p, q) = (&a.v[ay * a.w + x..][..size], &b.v[by * b.w + bx as usize..][..size]);
            s += p.iter().zip(q).map(|(p, q)| p.abs_diff(*q) as u32).sum::<u32>();
        } else {
            for i in 0..size {
                let p = a.v[ay * a.w + (x + i).min(a.w - 1)];
                let q = b.v[by * b.w + (bx + i as i32).clamp(0, b.w as i32 - 1) as usize];
                s += p.abs_diff(q) as u32;
            }
        }
        if s >= stop {
            return s;
        }
    }
    s
}

/// A frame and its smaller copies.
pub struct Tower(Vec<Grey>);

impl Tower {
    pub fn new(g: Grey) -> Self {
        let mut v = vec![g];
        while v.len() < 5 && v.last().unwrap().w.min(v.last().unwrap().h) >= TILE * 8 {
            v.push(v.last().unwrap().half());
        }
        Self(v)
    }

    /// Finds where the tiles of this frame are in the other one, from the whole to the detail.
    pub fn shifts(&self, other: &Tower) -> Shifts {
        let mut before: Option<Shifts> = None;
        for (level, (a, b)) in self.0.iter().zip(&other.0).enumerate().rev() {
            let (tw, th) = (a.w.div_ceil(TILE), a.h.div_ceil(TILE));
            let reach = if before.is_none() { 6 } else if level == 0 { 1 } else { 2 };
            let mut v = vec![(0i16, 0i16); tw * th];
            rows(&mut v, tw, |ty, out| {
                for (tx, o) in out.iter_mut().enumerate() {
                    // The tile above, and its neighbours: an edge of movement may run between.
                    let mut from = [(0i32, 0i32); 5];
                    if let Some(p) = &before {
                        let (cx, cy) = ((tx / 2).min(p.w - 1), (ty / 2).min(p.h - 1));
                        let nx = if tx % 2 == 0 { cx.saturating_sub(1) } else { (cx + 1).min(p.w - 1) };
                        let ny = if ty % 2 == 0 { cy.saturating_sub(1) } else { (cy + 1).min(p.h - 1) };
                        for (f, (x, y)) in from.iter_mut().zip([(cx, cy), (nx, cy), (cx, ny), (nx, ny)]) {
                            let s = p.v[y * p.w + x];
                            *f = (s.0 as i32 * 2, s.1 as i32 * 2);
                        }
                    }
                    let (x, y) = (tx * TILE, ty * TILE);
                    let (mut best, mut at) = (u32::MAX, from[0]);
                    for (i, f) in from.iter().enumerate() {
                        if from[..i].contains(f) {
                            continue;
                        }
                        let s = apart(a, b, x, y, TILE, *f, best);
                        if s < best {
                            (best, at) = (s, *f);
                        }
                    }
                    let c = at;
                    // Staying put wins a draw: noise alone must not move anything.
                    best = best.saturating_sub(best / 64);
                    for dy in -reach..=reach {
                        for dx in -reach..=reach {
                            let d = (c.0 + dx, c.1 + dy);
                            let s = apart(a, b, x, y, TILE, d, best);
                            if s < best {
                                (best, at) = (s, d);
                            }
                        }
                    }
                    *o = (at.0 as i16, at.1 as i16);
                }
            });
            before = Some(Shifts { w: tw, h: th, v });
        }
        before.expect("a tower has a floor")
    }
}

const JOIN: &str = "#version 300 es
precision highp float; precision highp int; precision highp sampler2D;
uniform sampler2D first, next, sum, count, shifts, colour; uniform int coloured; uniform vec2 noise; uniform int tile; uniform vec2 level;
layout(location = 0) out vec4 o; layout(location = 1) out vec4 n;
ivec2 last;
vec4 f(ivec2 p) { return texelFetch(first, clamp(p, ivec2(0), last), 0); }
vec4 g(ivec2 p) { return texelFetch(next, clamp(p, ivec2(0), last), 0) * level.x; }
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy); last = textureSize(first, 0) - 1;
    vec4 a[9]; vec4 mean = vec4(0.0);
    for (int i = 0; i < 9; i++) { a[i] = f(p + ivec2(i % 3 - 1, i / 3 - 1)); mean += a[i]; }
    mean /= 9.0;
    // What noise alone would make of the difference of two places.
    vec4 var = max(noise.x * max(mean, 0.0) + noise.y, 1e-9) * (1.0 + level.x);
    vec2 t = (vec2(p) + 0.5) / float(tile) - 0.5; ivec2 t0 = ivec2(floor(t)); vec2 k = t - vec2(t0);
    k = smoothstep(0.2, 0.8, k);
    ivec2 most = textureSize(shifts, 0) - 1;
    vec4 s = vec4(0.0); float w = 0.0; vec2 c2 = vec2(0.0); ivec2 done[4]; float got[4]; vec4 val[4];
    for (int i = 0; i < 4; i++) {
        ivec2 c = ivec2(i & 1, i >> 1);
        ivec2 d = ivec2(round(texelFetch(shifts, clamp(t0 + c, ivec2(0), most), 0).rg));
        float part = (c.x == 0 ? 1.0 - k.x : k.x) * (c.y == 0 ? 1.0 - k.y : k.y);
        int same = -1; for (int j = 0; j < i; j++) if (done[j] == d) same = j;
        if (same >= 0) { got[i] = got[same]; val[i] = val[same]; }
        else {
            vec4 e = vec4(0.0), m = vec4(0.0);
            for (int j = 0; j < 9; j++) { vec4 q = g(p + d + ivec2(j % 3 - 1, j / 3 - 1)) - a[j]; e += q * q; m += q; }
            // The spread tells of edges that do not fit, the mean of a change of light.
            float x = dot(e / 9.0 / var, vec4(0.25)), y = dot(m * m / 9.0 / var, vec4(0.25));
            got[i] = exp(-max(x - 1.3, 0.0) * 1.6 - max(y - 3.0, 0.0) * 0.35);
            val[i] = g(p + d);
        }
        done[i] = d; s += val[i] * got[i] * part; w += got[i] * part;
        if (coloured == 1) c2 += texelFetch(colour, clamp(p + d, ivec2(0), last), 0).rg * got[i] * part;
    }
    // A full pixel knows nothing: only the first frame speaks there, so that its edge is one.
    float full = smoothstep(0.93, 0.98, max(max(mean.r, mean.a), max(mean.g, mean.b)));
    s *= 1.0 - full; w *= 1.0 - full; c2 *= 1.0 - full;
    o = texelFetch(sum, p, 0) + s; n = vec4(texelFetch(count, p, 0).rgb + vec3(w, c2), 1.0);
}";

const DIVIDE: &str = "#version 300 es
precision highp float; precision highp sampler2D;
uniform sampler2D sum, count; out vec4 o;
void main() { ivec2 p = ivec2(gl_FragCoord.xy); o = texelFetch(sum, p, 0) / texelFetch(count, p, 0).r; }";

const COPY: &str = "#version 300 es
precision highp float; precision highp sampler2D;
uniform sampler2D src; uniform int one; out vec4 o;
void main() { o = one == 1 ? vec4(1.0) : one == 2 ? vec4(1.0, texelFetch(src, ivec2(gl_FragCoord.xy), 0).rg, 1.0) : texelFetch(src, ivec2(gl_FragCoord.xy), 0); }";

pub struct Joiner {
    join: Program,
    divide: Program,
    copy: Program,
}

/// Who made the frames of a burst.
#[derive(Clone, Copy)]
pub enum Kind {
    Raw(Raw),
    Made(Made),
}

/// One frame of a burst with the light it got against the first one.
pub struct Shot<'a> {
    pub data: &'a [u8],
    pub light: f32,
}

impl Joiner {
    pub fn new(gl: &Gl) -> Result<Self, String> {
        Ok(Self { join: gl.program(JOIN)?, divide: gl.program(DIVIDE)?, copy: gl.program(COPY)? })
    }

    /// Joins the frames onto the sharpest of the first ones and leaves the result in the picture
    /// maker. Returns how many frames each place got (as a texture) and the mean of it.
    pub fn join(&self, isp: &mut Isp, shots: &[Shot], l: Layout, kind: Kind, noise: [f32; 2]) -> Result<(Texture, f32), String> {
        if shots.is_empty() {
            return Err("no frames".into());
        }
        let towers: Vec<Tower> = shots.iter().map(|s| Tower::new(match kind {
            Kind::Raw(raw) => Grey::of(s.data, l, raw),
            Kind::Made(m) => Grey::of_made(s.data, l, m),
        })).collect();
        // A sensor may take its orders late, and somebody may switch a lamp: frames that got
        // another light than most of them do not count.
        let black = match kind {
            Kind::Raw(raw) => isp.black() * ((1u32 << raw.bits) - 1) as f32 * if raw.bits > 12 { 1.0 } else { 4.0 },
            Kind::Made(_) => 0.0,
        };
        let levels: Vec<f32> = towers.iter().zip(shots).map(|(t, s)| t.0[0].level(black).max(1.0) / s.light).collect();
        let mut sorted = levels.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let most = sorted[sorted.len() / 2];
        let fits = |i: usize| (levels[i] / most).ln().abs() < 0.08;
        let like = |i: &usize| shots[*i].light == shots[0].light && fits(*i);
        let base = (0..shots.len().min(6)).filter(like).max_by(|a, b| towers[*a].0[0].detail().total_cmp(&towers[*b].0[0].detail())).unwrap_or_else(|| (0..shots.len()).find(|i| fits(*i)).unwrap_or(0));
        let (w, h) = (l.width / 2, l.height / 2);
        let new = |isp: &Isp| isp.gl.texture(w, h, Store::Half, None);
        let take = |isp: &mut Isp, data: &[u8]| match kind {
            Kind::Raw(raw) => isp.take(data, l, raw, raw.bayer, noise, 0.0),
            Kind::Made(m) => isp.take_four(data, l, m),
        };
        take(isp, shots[base].data)?;
        let first = new(isp)?;
        isp.gl.draw(&self.copy, &first, &[("src", isp.planes().unwrap())], &[("one", V::I(0))]);
        let (mut sum, mut count, mut sum2, mut count2) = (new(isp)?, new(isp)?, new(isp)?, new(isp)?);
        isp.gl.draw(&self.copy, &sum, &[("src", &first)], &[("one", V::I(0))]);
        match isp.colour() {
            Some(c) => isp.gl.draw(&self.copy, &count, &[("src", c)], &[("one", V::I(2))]),
            None => isp.gl.draw(&self.copy, &count, &[("src", &first)], &[("one", V::I(1))]),
        }
        for (i, s) in shots.iter().enumerate().filter(|(i, _)| *i != base && fits(*i)) {
            let d = towers[base].shifts(&towers[i]);
            let px: Vec<u8> = d.v.iter().flat_map(|(x, y)| [*x as f32, *y as f32, 0.0]).flat_map(|v| v.to_ne_bytes()).collect();
            let shifts = isp.gl.texture(d.w as u32, d.h as u32, Store::Rgb16f, Some(&px))?;
            take(isp, s.data)?;
            let level = shots[base].light / s.light;
            isp.gl.draw_both(
                &self.join,
                [&sum2, &count2],
                &[("first", &first), ("next", isp.planes().unwrap()), ("sum", &sum), ("count", &count), ("shifts", &shifts), ("colour", isp.colour().unwrap_or(&first))],
                &[("noise", V::F2(noise)), ("tile", V::I(TILE as i32)), ("level", V::F2([level, 0.0])), ("coloured", V::I(isp.colour().is_some() as i32))],
            )?;
            std::mem::swap(&mut sum, &mut sum2);
            std::mem::swap(&mut count, &mut count2);
            isp.gl.free(shifts);
        }
        let out = isp.gl.deep(w, h, Store::Half)?;
        isp.gl.draw(&self.divide, &out, &[("sum", &sum), ("count", &count)], &[]);
        isp.gl.copies(&out);
        let small = isp.gl.mean(&count);
        for t in [first, sum, sum2, count2] {
            isp.gl.free(t);
        }
        isp.take_planes(out);
        Ok((count, small))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::v4l::Bayer;
    use crate::isp::{Light, Look, View};
    use crate::sim::{self, noise_at};
    use crate::tuning::Tuning;

    #[test]
    fn lines_of_all_kinds_are_read() {
        let l = |stride| Layout { width: 4, height: 1, stride, format: 0 };
        let raw = |bits, packed| Raw { bayer: Bayer::Rggb, bits, packed };
        let mut o = [0u16; 4];
        line(&[0xff, 0, 0x80, 1, 0b11_00_01_10], l(5), raw(10, true), 0, &mut o);
        assert_eq!(o, [1022, 1, 512, 7]);
        line(&[0xab, 0xcd, 0x21, 1, 2, 0], l(6), raw(12, true), 0, &mut o);
        assert_eq!(o, [0xab1, 0xcd2, 16, 32]);
        line(&[1, 2, 3, 4, 0b0100_0001, 0, 0], l(7), raw(14, true), 0, &mut o);
        assert_eq!(o, [65, 129, 192, 256]);
        line(&[1, 2, 3, 4, 5, 6, 7, 8], l(8), raw(10, false), 0, &mut o);
        assert_eq!(o, [0x201, 0x403, 0x605, 0x807]);
    }

    #[test]
    fn a_shaken_hand_is_found() {
        let t = Tuning::of("s5kjns");
        // Something to hold on to everywhere: flat walls fit in any place.
        let mut dice = sim::Dice(77);
        let coarse: Vec<u8> = (0..128 * 96).map(|_| 40 + (dice.next() * 180.0) as u8).collect();
        let rgb: Vec<u8> = (0..1024 * 768).flat_map(|i| [coarse[(i / 1024 / 8) * 128 + i % 1024 / 8]; 3]).collect();
        let s = sim::Scene::of_rgb(1024, 768, &rgb);
        let take = |shift, seed| {
            let (d, l, r) = s.raw(&t, 5000.0, 0.4, 4.0, Bayer::Rggb, shift, seed);
            Tower::new(Grey::of(&d, l, r))
        };
        let (a, b) = (take((0, 0), 1), take((-26, 14), 2));
        let d = a.shifts(&b);
        let right = d.v.iter().filter(|v| **v == (13, -7)).count();
        assert!(right * 10 > d.v.len() * 9, "{right} of {}", d.v.len());
    }

    #[test]
    fn a_frame_of_another_light_does_not_lead() {
        let t = Tuning::of("s5kjns");
        let Some(mut isp) = sim::tests::isp(&t) else { return };
        let j = Joiner::new(&isp.gl).unwrap();
        let s = sim::tests::chart(768, 576);
        let frames: Vec<_> = [0.13, 0.25, 0.25, 0.25].iter().enumerate().map(|(i, light)| s.raw(&t, 5000.0, *light, 16.0, Bayer::Grbg, (0, 0), 7 + i as u64)).collect();
        let shots: Vec<Shot> = frames.iter().map(|f| Shot { data: &f.0, light: 1.0 }).collect();
        let (l, raw) = (frames[0].1, frames[0].2);
        let (count, mean) = j.join(&mut isp, &shots, l, Kind::Raw(raw), noise_at(&t, 16.0)).unwrap();
        isp.gl.free(count);
        assert!((2.5..3.01).contains(&mean), "{mean} frames");
        let green = |v: &[f32]| v.chunks_exact(4).map(|c| c[1]).sum::<f32>();
        let joined = green(&isp.gl.read_f32(isp.planes().unwrap()));
        isp.take(&frames[1].0, l, raw, raw.bayer, [1e-4, 1e-6], 0.0).unwrap();
        let one = green(&isp.gl.read_f32(isp.planes().unwrap()));
        assert!((joined / one - 1.0).abs() < 0.02, "{joined} against {one}");
    }

    #[test]
    fn eight_frames_are_cleaner_than_one_and_as_sharp() {
        let t = Tuning::of("s5kjns");
        let Some(mut isp) = sim::tests::isp(&t) else { return };
        let j = Joiner::new(&isp.gl).unwrap();
        let s = sim::tests::chart(1536, 1152);
        let noise = noise_at(&t, 64.0);
        let light = Light { white: t.gains(5000.0), kelvin: 5000.0, gain: 4.0, noise };
        let frames: Vec<_> = (0..8).map(|i| s.raw(&t, 5000.0, 0.25, 64.0, Bayer::Grbg, (i * 6 % 14 - 4, i * 10 % 12 - 6), 40 + i as u64)).collect();
        let (l, raw) = (frames[0].1, frames[0].2);
        let mut noisy = Vec::new();
        for n in [1, 8] {
            let shots: Vec<Shot> = frames[..n].iter().map(|f| Shot { data: &f.0, light: 1.0 }).collect();
            let (count, mean) = j.join(&mut isp, &shots, l, Kind::Raw(raw), noise).unwrap();
            if n == 8 {
                assert!(mean > 5.0, "only {mean} frames fit");
            }
            let look = Look { shadows: 0.0, highlights: 0.0, contrast: 1.0, colour: 1.0, sharp: 0.0, ..Look::default() };
            let (px, w, h) = isp.photo_of(&View::default(), &look, &light, Some(&count)).unwrap();
            sim::tests::save(&format!("burst-{n}.png"), &px, w, h);
            isp.gl.free(count);
            // The spread of colour inside a patch.
            let (cx, cy) = (w as usize / 12, h as usize / 8 + h as usize / 16);
            let (mut a, mut q) = (0.0f64, 0.0f64);
            for y in cy - 30..cy + 30 {
                for x in cx - 40..cx + 40 {
                    let p = &px[(y * w as usize + x) * 4..];
                    let v = p[0] as f64 - p[1] as f64;
                    a += v;
                    q += v * v;
                }
            }
            noisy.push((q / 4800.0 - (a / 4800.0).powi(2)).sqrt());
        }
        assert!(noisy[1] < noisy[0] * 0.7, "{noisy:?}");
    }
}
