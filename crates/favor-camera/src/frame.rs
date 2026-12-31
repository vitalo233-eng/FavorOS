//! What the hand of the camera needs to know of a frame, whoever made it: bytes of the sensor, or a
//! picture the chip finished (NV12, full range of BT.601). Everything is told in the light the
//! sensor saw, before the white balance.

use crate::burst;
use crate::control::{around, Sharp, Stats, CELLS, STEPS};
use crate::hw::v4l::{Layout, Raw};
use crate::track::Grey;

/// How the chip made a picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Made {
    /// Gains of red and blue in it.
    pub white: [f32; 2],
    /// Straight pieces its curve of brightness is made of.
    pub pieces: u32,
}

#[derive(Clone, Copy)]
pub enum Frame<'a> {
    Raw { data: &'a [u8], l: Layout, raw: Raw, black: f32 },
    Made { data: &'a [u8], l: Layout, made: Made },
}

pub fn to_screen(x: f32) -> f32 {
    if x <= 0.0031308 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
}

fn from_screen(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// The light behind a value of a curve that is straight between `pieces` + 1 points.
pub fn light(v: f32, pieces: u32) -> f32 {
    let n = pieces as f32;
    let i = (from_screen(v.clamp(0.0, 1.0)) * n).floor().min(n - 1.0);
    let (a, b) = (to_screen(i / n), to_screen((i + 1.0) / n));
    ((i + (v - a) / (b - a)) / n).clamp(0.0, 1.0)
}

/// The same for every byte.
pub fn lights(pieces: u32) -> [f32; 256] {
    std::array::from_fn(|i| light(i as f32 / 255.0, pieces))
}

impl Frame<'_> {
    pub fn stats(&self) -> Stats {
        let (data, l, made) = match *self {
            Frame::Raw { data, l, raw, black } => return Stats::of(data, l, raw, black),
            Frame::Made { data, l, made } => (data, l, made),
        };
        let (w, h, st) = (l.width as usize, l.height as usize, l.stride as usize);
        let lut = lights(made.pieces);
        let mut s = Stats { cells: vec![[0.0; 3]; CELLS.0 * CELLS.1], full: vec![0.0; CELLS.0 * CELLS.1], steps: [0; STEPS] };
        let mut n = vec![0u32; CELLS.0 * CELLS.1];
        let down = (h / CELLS.1 / 8).max(2) & !1;
        let across = (w / CELLS.0 / 24).max(2) & !1;
        for y in (0..h & !1).step_by(down) {
            let (bright, colour) = (&data[y * st..][..w], &data[(h + y / 2) * st..][..w]);
            for x in (0..w & !1).step_by(across) {
                let c = y * CELLS.1 / h * CELLS.0 + x * CELLS.0 / w;
                let (v, b, r) = (bright[x] as f32, colour[x] as f32 - 128.0, colour[x + 1] as f32 - 128.0);
                let to = |v: f32| lut[v.round().clamp(0.0, 255.0) as usize];
                let c3 = [to(v + 1.402 * r), to(v - 0.344 * b - 0.714 * r), to(v + 1.772 * b)];
                s.full[c] += (c3[0].max(c3[1]).max(c3[2]) > 0.985) as u32 as f32;
                let c3 = [c3[0] / made.white[0], c3[1], c3[2] / made.white[1]];
                s.cells[c].iter_mut().zip(c3).for_each(|(a, v)| *a += v);
                let m = c3[0].max(c3[1]).max(c3[2]).sqrt();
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

    /// See `control::sharpness`.
    pub fn sharpness(&self, noise: [f32; 2], at: [f32; 2], part: f32) -> Sharp {
        let (data, l, made) = match *self {
            Frame::Raw { data, l, raw, black } => return crate::control::sharpness(data, l, raw, black, noise, at, part),
            Frame::Made { data, l, made } => (data, l, made),
        };
        let lut = lights(made.pieces);
        let [x0, y0, bw, bh] = around(l.width as usize, l.height as usize, at, part);
        let (mut d, mut s, mut n) = (0f64, 0f64, 0u32);
        for y in (y0..y0 + bh).step_by(4) {
            let row = &data[y * l.stride as usize + x0..][..bw];
            // As far apart as in a raw frame, so that both tell the same of a scene.
            for p in row.chunks_exact(8).step_by(1) {
                let v = |i: usize| lut[p[i] as usize];
                let a = (v(0) + v(1) + v(2) + v(3) - v(4) - v(5) - v(6) - v(7)) as f64 / 2.0;
                d += a * a;
                s += v(4) as f64;
                n += 1;
            }
        }
        let m = (s / n.max(1) as f64).max(1e-3);
        // Pixels made of their neighbours share their noise.
        let grain = 2.0 * (noise[0] * m as f32 + noise[1]) / (m * m) as f32;
        Sharp::of((d / n.max(1) as f64 / (m * m)) as f32, grain)
    }

    /// A small picture of brightness, for following a thing.
    pub fn grey(&self) -> Grey {
        let (Frame::Raw { l, .. } | Frame::Made { l, .. }) = *self;
        let (w, h) = (l.width as usize, l.height as usize);
        let k = (w.max(h) / Grey::SIDE).max(1);
        let (gw, gh) = (w / k, h / k);
        let mut v = Vec::with_capacity(gw * gh);
        let mut line = vec![0u16; w + 8];
        for y in 0..gh {
            // Two lines of four pixels each speak for a place.
            let mut sum = vec![0f32; gw];
            for j in 0..2 {
                let y = y * k + k * (2 * j + 1) / 4;
                match *self {
                    Frame::Made { data, .. } => {
                        let row = &data[y * l.stride as usize..][..w];
                        sum.iter_mut().enumerate().for_each(|(x, s)| *s += (0..4).map(|i| row[x * k + k * i / 4] as f32).sum::<f32>() / 255.0);
                    }
                    Frame::Raw { data, raw, black, .. } => {
                        let red = raw.bayer.red();
                        burst::line(data, l, raw, (y & !1) + red.1 as usize, &mut line[..w]);
                        let top = ((1u32 << raw.bits) - 1) as f32;
                        let green = 1 - red.0 as usize;
                        sum.iter_mut().enumerate().for_each(|(x, s)| {
                            *s += (0..4).map(|i| ((line[((x * k + k * i / 4) & !1) + green] as f32 / top - black).max(0.0)).sqrt()).sum::<f32>()
                        });
                    }
                }
            }
            v.extend(sum.iter().map(|s| s / 8.0));
        }
        Grey { w: gw, h: gh, v }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::hw::v4l::{fourcc, Bayer};
    use crate::sim;
    use crate::tuning::Tuning;

    /// A raw frame as the chip would finish it: white balance, curve, brightness and colour.
    pub fn finish(data: &[u8], l: Layout, raw: Raw, black: f32, white: [f32; 2], pieces: u32) -> (Vec<u8>, Layout, Made) {
        let (w, h) = (l.width as usize, l.height as usize);
        let top = ((1u32 << raw.bits) - 1) as f32;
        let mut px = vec![0u16; w * h + 8];
        for y in 0..h {
            burst::line(data, l, raw, y, &mut px[y * w..][..w]);
        }
        let (rx, ry) = raw.bayer.red();
        let (rx, ry) = (rx as usize, ry as usize);
        let curve = |x: f32| {
            let n = pieces as f32;
            let i = (x * n).floor().min(n - 1.0);
            let (a, b) = (to_screen(i / n), to_screen((i + 1.0) / n));
            a + (b - a) * (x * n - i)
        };
        let st = w.next_multiple_of(256);
        let mut out = vec![0u8; st * h * 3 / 2];
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let at = |dx: usize, dy: usize| ((px[(y + dy) * w + x + dx] as f32 / top - black) / (1.0 - black)).max(0.0);
                let (r, b) = (at(rx, ry) * white[0], at(1 - rx, 1 - ry) * white[1]);
                let g = [at(1 - rx, ry), at(rx, 1 - ry)];
                let [r, b] = [r, b].map(|v| curve(v.min(1.0)));
                let g = g.map(|v| curve(v.min(1.0)));
                for dy in 0..2 {
                    for dx in 0..2 {
                        out[(y + dy) * st + x + dx] = ((0.299 * r + 0.587 * g[(dy != ry) as usize] + 0.114 * b) * 255.0).round() as u8;
                    }
                }
                let gm = (g[0] + g[1]) / 2.0;
                let v = 0.299 * r + 0.587 * gm + 0.114 * b;
                out[(h + y / 2) * st + x] = (128.0 + (b - v) / 1.772 * 255.0).round().clamp(0.0, 255.0) as u8;
                out[(h + y / 2) * st + x + 1] = (128.0 + (r - v) / 1.402 * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        (out, Layout { width: l.width, height: l.height, stride: st as u32, format: fourcc(b"NV12") }, Made { white, pieces })
    }

    #[test]
    fn the_curve_is_undone() {
        for n in [64, 256] {
            for i in 0..=1000 {
                let x = i as f32 / 1000.0;
                let k = (x * n as f32).floor().min(n as f32 - 1.0);
                let (a, b) = (to_screen(k / n as f32), to_screen((k + 1.0) / n as f32));
                let v = a + (b - a) * (x * n as f32 - k);
                assert!((light(v, n) - x).abs() < 1e-4, "{n} pieces: {x} became {}", light(v, n));
            }
        }
    }

    #[test]
    fn a_made_frame_tells_the_same_as_a_raw_one() {
        let t = Tuning::of("s5kjns");
        let s = sim::tests::chart(768, 576);
        let white = t.gains(4200.0);
        let (d, l, raw) = s.raw(&t, 4200.0, 0.5, 1.0, Bayer::Gbrg, (0, 0), 5);
        let a = Frame::Raw { data: &d, l, raw, black: t.black };
        for pieces in [64, 256] {
            let (m, ml, made) = finish(&d, l, raw, t.black, white, pieces);
            let b = Frame::Made { data: &m, l: ml, made };
            let (x, y) = (a.stats(), b.stats());
            let mean = |s: &Stats, c: usize| s.cells.iter().map(|v| v[c]).sum::<f32>() / s.cells.len() as f32;
            for c in 0..3 {
                assert!((mean(&x, c) / mean(&y, c) - 1.0).abs() < 0.06, "{pieces}: colour {c}: {} {}", mean(&x, c), mean(&y, c));
            }
            let (p, q) = (a.grey(), b.grey());
            assert_eq!((p.w, p.h), (q.w, q.h));
        }
    }

    #[test]
    fn finder_and_photo_are_the_same_whoever_made_the_frame() {
        use crate::burst::{Joiner, Kind, Shot};
        use crate::gl::Store;
        use crate::isp::{Light, Look, View};
        let t = Tuning::of("s5kjns");
        let Some(mut isp) = sim::tests::isp(&t) else { return };
        let j = Joiner::new(&isp.gl).unwrap();
        let s = sim::tests::chart(1536, 1152);
        let white = t.gains(5000.0);
        let light = Light { white, kelvin: 5000.0, gain: 1.0, noise: sim::noise_at(&t, 1.0) };
        let frames: Vec<_> = (0..3).map(|i| s.raw(&t, 5000.0, 0.5, 1.0, Bayer::Grbg, (i * 4, i * -2), 5 + i as u64)).collect();
        let (l, raw) = (frames[0].1, frames[0].2);
        let mut out: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for pieces in [None, Some(64), Some(256)] {
            let made: Vec<_> = frames.iter().map(|f| pieces.map(|p| finish(&f.0, l, raw, t.black, white, p))).collect();
            let to = isp.gl.texture(768, 576, Store::Rgba8, None).unwrap();
            match &made[0] {
                Some((d, ml, m)) => isp.take_made(d, None, *ml, *m, light.noise, 0.0).unwrap(),
                None => isp.take(&frames[0].0, l, raw, raw.bayer, light.noise, 0.0).unwrap(),
            }
            isp.view(&to, &View::default(), &Look::default(), &light).unwrap();
            let finder = isp.gl.read(&to, 0, 0, 768, 576);
            isp.gl.free(to);
            let shots: Vec<Shot> = frames.iter().zip(&made).map(|(f, m)| Shot { data: m.as_ref().map_or(&f.0, |m| &m.0), light: 1.0 }).collect();
            let (ml, kind) = made[0].as_ref().map_or((l, Kind::Raw(raw)), |m| (m.1, Kind::Made(m.2)));
            let (count, mean) = j.join(&mut isp, &shots, ml, kind, light.noise).unwrap();
            assert!(mean > 2.0, "{pieces:?}: only {mean} frames fit");
            let (photo, w, h) = isp.photo_of(&View::default(), &Look::default(), &light, Some(&count)).unwrap();
            isp.gl.free(count);
            assert_eq!((w, h), (1536, 1152));
            sim::tests::save(&format!("made-{pieces:?}.png"), &photo, w, h);
            sim::tests::save(&format!("made-finder-{pieces:?}.png"), &finder, 768, 576);
            out.push((finder, photo));
        }
        // The patches tell; the finest rings below them are beyond the simple chip made above.
        for (f, p) in &out[1..] {
            for (what, a, b) in [("finder", &out[0].0, f), ("photo", &out[0].1, p)] {
                let mut off: Vec<u8> = a.iter().zip(b.iter()).take(a.len() / 2).map(|(a, b)| a.abs_diff(*b)).collect();
                off.sort_unstable();
                let (half, most) = (off[off.len() / 2], off[off.len() * 4 / 5]);
                assert!(half <= 3 && most <= 8, "{what}: half within {half}, most within {most}");
            }
        }
    }
}
