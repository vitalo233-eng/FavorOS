//! A sensor made of numbers: a known scene as a real sensor would see it, with its colours, the
//! falloff of the lens and noise. Shows how good the picture maker is without any camera.

use crate::hw::v4l::{Bayer, Layout, Raw};
use crate::tuning::{Tuning, GRID};

/// Linear light, three numbers a pixel.
pub struct Scene {
    pub w: u32,
    pub h: u32,
    pub light: Vec<f32>,
}

/// Small and quick, the same every time.
pub struct Dice(pub u64);

impl Dice {
    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Around zero, with a spread of one.
    pub fn normal(&mut self) -> f32 {
        (-2.0 * self.next().max(1e-9).ln()).sqrt() * (std::f32::consts::TAU * self.next()).cos()
    }
}

pub fn invert(m: [f32; 9]) -> [f32; 9] {
    let c = |a: usize, b: usize, c: usize, d: usize| m[a] * m[d] - m[b] * m[c];
    let k = [c(4, 5, 7, 8), -c(1, 2, 7, 8), c(1, 2, 4, 5), -c(3, 5, 6, 8), c(0, 2, 6, 8), -c(0, 2, 3, 5), c(3, 4, 6, 7), -c(0, 1, 6, 7), c(0, 1, 3, 4)];
    let det = m[0] * k[0] + m[1] * k[3] + m[2] * k[6];
    k.map(|v| v / det)
}

impl Scene {
    /// Of a picture with bytes of the screen, three a pixel.
    pub fn of_rgb(w: u32, h: u32, rgb: &[u8]) -> Self {
        let line = |b: u8| {
            let v = b as f32 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        Self { w, h, light: rgb.iter().map(|b| line(*b)).collect() }
    }

    /// What a sensor with this tuning gives for the scene: a packed raw frame of 10 bits.
    #[allow(clippy::too_many_arguments)]
    pub fn raw(&self, t: &Tuning, kelvin: f32, exposure: f32, gain: f32, bayer: Bayer, shift: (i32, i32), seed: u64) -> (Vec<u8>, Layout, Raw) {
        let (w, h) = (self.w & !3, self.h & !1);
        let stride = w / 4 * 5;
        let m = invert(t.matrix(kelvin));
        let g = t.gains(kelvin);
        let fall = t.falloff(kelvin);
        let mut dice = Dice(seed | 1);
        let mut out = vec![0u8; (stride * h) as usize];
        let red = bayer.red();
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = ((x as i32 + shift.0).clamp(0, self.w as i32 - 1) as usize, (y as i32 + shift.1).clamp(0, self.h as i32 - 1) as usize);
                let p = &self.light[(sy * self.w as usize + sx) * 3..][..3];
                let k = if (x & 1, y & 1) == red { 0 } else if (x & 1 != red.0) && (y & 1 != red.1) { 2 } else { 1 };
                let mut v = m[k * 3] * p[0] + m[k * 3 + 1] * p[1] + m[k * 3 + 2] * p[2];
                v *= exposure / [g[0], 1.0, g[1]][k];
                if let Some(f) = &fall {
                    let (fx, fy) = ((x as f32 + 0.5) / w as f32 * GRID as f32 - 0.5, (y as f32 + 0.5) / h as f32 * GRID as f32 - 0.5);
                    let (fx, fy) = (fx.clamp(0.0, GRID as f32 - 1.001), fy.clamp(0.0, GRID as f32 - 1.001));
                    let (x0, y0) = (fx as usize, fy as usize);
                    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                    let at = |x: usize, y: usize| f[(y * GRID + x) * 3 + k];
                    v /= (at(x0, y0) * (1.0 - tx) + at(x0 + 1, y0) * tx) * (1.0 - ty) + (at(x0, y0 + 1) * (1.0 - tx) + at(x0 + 1, y0 + 1) * tx) * ty;
                }
                let v = v.max(0.0);
                let noise = noise_at(t, gain);
                let v = v + dice.normal() * (noise[0] * v + noise[1]).sqrt();
                let n = ((v * (1.0 - t.black) + t.black) * 1023.0).round().clamp(0.0, 1023.0) as u32;
                let at = (y * stride + x / 4 * 5) as usize;
                out[at + (x % 4) as usize] = (n >> 2) as u8;
                out[at + 4] |= ((n & 3) << (x % 4 * 2)) as u8;
            }
        }
        (out, Layout { width: w, height: h, stride, format: 0 }, Raw { bayer, bits: 10, packed: true })
    }
}

/// The noise of a frame taken with a gain.
pub fn noise_at(t: &Tuning, gain: f32) -> [f32; 2] {
    [t.noise[0] * gain, t.noise[1] * gain * gain + t.noise[2]]
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::gl::Gl;
    use crate::isp::{Isp, Light, Look, View};

    /// Colours, fine lines, a soft ramp and a very bright window in a dark room.
    pub fn chart(w: u32, h: u32) -> Scene {
        let patch = [
            [115, 82, 68], [194, 150, 130], [98, 122, 157], [87, 108, 67], [133, 128, 177], [103, 189, 170],
            [214, 126, 44], [80, 91, 166], [193, 90, 99], [94, 60, 108], [157, 188, 64], [224, 163, 46],
            [56, 61, 150], [70, 148, 73], [175, 54, 60], [231, 199, 31], [187, 86, 149], [8, 133, 161],
            [243, 243, 242], [200, 200, 200], [160, 160, 160], [122, 122, 121], [85, 85, 85], [52, 52, 52],
        ];
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                rgb.extend(if v < 0.5 {
                    let (c, r) = (u * 6.0, v * 8.0);
                    if c.fract() < 0.04 || r.fract() < 0.04 { [30, 30, 30] } else { patch[(r as usize * 6 + c as usize).min(23)] }
                } else if u < 0.5 {
                    // Rings that get finer outwards.
                    let (dx, dy) = (x as f32 - w as f32 * 0.25, y as f32 - h as f32 * 0.75);
                    [((dx * dx + dy * dy) / h as f32 * 1.1).cos().mul_add(90.0, 120.0) as u8; 3]
                } else if v < 0.75 {
                    [((u - 0.5) * 2.0 * 255.0) as u8; 3]
                } else {
                    let on = (x / 3 + y / 3) % 2 == 0;
                    if on { [200, 60, 50] } else { [40, 70, 160] }
                });
            }
        }
        Scene::of_rgb(w, h, &rgb)
    }

    pub fn isp(t: &Tuning) -> Option<Isp> {
        // A machine without a video card and its libraries has nothing to test here.
        let gl = Gl::new(None).map_err(|e| eprintln!("skipped: {e}")).ok()?;
        Some(Isp::new(gl, t.clone()).expect("the programs of the video card"))
    }

    pub fn save(name: &str, rgba: &[u8], w: u32, h: u32) {
        if let Some(d) = std::env::var_os("CAMERA_PICTURES") {
            let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            image::save_buffer(std::path::Path::new(&d).join(name), &rgb, w, h, image::ExtendedColorType::Rgb8).unwrap();
        }
    }

    fn flat() -> Look {
        Look { shadows: 0.0, highlights: 0.0, contrast: 1.0, colour: 1.0, sharp: 0.0, ..Look::default() }
    }

    fn mean(px: &[u8], w: u32, x: u32, y: u32, r: u32) -> [f32; 3] {
        let mut s = [0.0; 3];
        for j in y - r..=y + r {
            for i in x - r..=x + r {
                for (k, v) in s.iter_mut().enumerate() {
                    *v += px[((j * w + i) * 4) as usize + k] as f32;
                }
            }
        }
        s.map(|v| v / ((2 * r + 1) * (2 * r + 1)) as f32)
    }

    #[test]
    fn a_photo_has_the_colours_of_the_scene() {
        let t = Tuning::of("s5kjns");
        let Some(mut isp) = isp(&t) else { return };
        let s = chart(1536, 1152);
        for (name, kelvin, bayer) in [("day", 5000.0, Bayer::Grbg), ("lamp", 3000.0, Bayer::Bggr)] {
            let (data, l, raw) = s.raw(&t, kelvin, 0.5, 1.0, bayer, (0, 0), 7);
            let light = Light { white: t.gains(kelvin), kelvin, gain: 2.0, noise: noise_at(&t, 1.0) };
            isp.take(&data, l, raw, bayer, light.noise, 0.0).unwrap();
            let (px, w, h) = isp.photo(&View::default(), &flat(), &light).unwrap();
            assert_eq!((w, h), (1536, 1152));
            save(&format!("chart-{name}.png"), &px, w, h);
            // Greys stay grey, from the middle to the corner.
            for i in 1..6 {
                let c = mean(&px, w, w / 6 * i + w / 12, h / 2 - h / 16, 20);
                assert!((c[0] - c[1]).abs() < 5.0 && (c[2] - c[1]).abs() < 5.0, "{name} grey {i}: {c:?}");
            }
            // A red patch is red, a blue one blue.
            let r = mean(&px, w, w / 6 * 2 + w / 12, h / 8 * 2 + h / 16, 20);
            let b = mean(&px, w, w / 12, h / 8 * 2 + h / 16, 20);
            assert!(r[0] > r[1] * 1.8 && r[0] > r[2] * 1.8, "{name} red {r:?}");
            assert!(b[2] > b[0] * 1.6 && b[2] > b[1] * 1.6, "{name} blue {b:?}");
        }
    }

    #[test]
    fn noise_goes_and_lines_stay() {
        let t = Tuning::of("s5kjns");
        let Some(mut isp) = isp(&t) else { return };
        let s = chart(1536, 1152);
        let mut spread = Vec::new();
        for calm in [0.0, 1.0] {
            let (data, l, raw) = s.raw(&t, 5000.0, 0.25, 16.0, Bayer::Rggb, (0, 0), 9);
            let light = Light { white: t.gains(5000.0), kelvin: 5000.0, gain: 4.0, noise: noise_at(&t, 16.0) };
            isp.take(&data, l, raw, Bayer::Rggb, light.noise, 0.0).unwrap();
            let (px, w, h) = isp.photo(&View::default(), &Look { calm, ..flat() }, &light).unwrap();
            save(&format!("noise-{calm}.png"), &px, w, h);
            let (cx, cy) = (w / 6 * 3 + w / 12, h / 2 - h / 16);
            let m = mean(&px, w, cx, cy, 30);
            let mut v = 0.0;
            for j in cy - 30..=cy + 30 {
                for i in cx - 30..=cx + 30 {
                    v += (px[((j * w + i) * 4 + 1) as usize] as f32 - m[1]).powi(2);
                }
            }
            spread.push((v / 61.0 / 61.0).sqrt());
        }
        assert!(spread[1] < spread[0] * 0.45, "{spread:?}");
    }

    #[test]
    fn the_finder_turns_and_mirrors() {
        let t = Tuning::of("s5kjns");
        let Some(mut isp) = isp(&t) else { return };
        // The left half bright, the rest dark; the top left quarter red.
        let (w, h) = (640u32, 480u32);
        let rgb: Vec<u8> = (0..w * h).flat_map(|i| if i % w >= w / 2 { [10; 3] } else if i / w < h / 2 { [220, 20, 20] } else { [200; 3] }).collect();
        let s = Scene::of_rgb(w, h, &rgb);
        let (data, l, raw) = s.raw(&t, 5000.0, 0.5, 1.0, Bayer::Gbrg, (0, 0), 3);
        let light = Light { white: t.gains(5000.0), kelvin: 5000.0, gain: 2.0, noise: noise_at(&t, 1.0) };
        isp.take(&data, l, raw, Bayer::Gbrg, light.noise, 0.0).unwrap();
        let red = |c: [f32; 3]| c[0] > 120.0 && c[1] < 90.0;
        // Where the red quarter goes with each turn clockwise.
        for (turn, mirror, x, y) in [(0, false, 1, 1), (1, false, 3, 1), (2, false, 3, 3), (3, false, 1, 3), (0, true, 3, 1), (1, true, 1, 1)] {
            let (vw, vh) = if turn % 2 == 0 { (320, 240) } else { (240, 320) };
            let to = isp.gl.texture(vw, vh, crate::gl::Store::Rgba8, None).unwrap();
            isp.view(&to, &View { turn, mirror, ..View::default() }, &flat(), &light).unwrap();
            let px = isp.gl.read(&to, 0, 0, vw, vh);
            for (i, j) in [(1, 1), (3, 1), (1, 3), (3, 3)] {
                assert_eq!(red(mean(&px, vw, vw / 4 * i, vh / 4 * j, 8)), (i, j) == (x, y), "turn {turn} mirror {mirror} at {i},{j}");
            }
        }
    }

    #[test]
    fn a_part_fills_the_picture_and_stays_inside() {
        let v = View { turn: 1, ..View::default() }.part(4000, 3000, 9.0 / 16.0, 2.0, [0.95, 0.5]);
        assert!((v.crop[0] + v.crop[2] - 1.0).abs() < 1e-6 && v.crop[2] == 0.5);
        let (w, h) = v.size(4000, 3000);
        assert!((w as f32 / h as f32 - 9.0 / 16.0).abs() < 0.002, "{w}x{h}");
        assert_eq!(h, 2000);
    }
}
