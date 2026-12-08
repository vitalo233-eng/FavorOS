//! Anti-aliased area charts rendered on the CPU into Slint images. Slint paths keep their
//! aspect ratio and cannot be filled with a vertical fade, so graphs are drawn here: a smooth
//! (Catmull-Rom) curve, a fading fill, a sliding grid. Big graphs are drawn one sample wider
//! than their frame so the UI can slide them left by one step over the sampling interval.

use slint::{Rgba8Pixel, SharedPixelBuffer};

pub struct Series<'a> {
    /// Values 0..1, oldest first, aligned to the right edge.
    pub values: &'a [f32],
    pub color: [u8; 3],
    /// Filled area under the line (the second series of disk/network graphs is a line only).
    pub fill: bool,
}

pub struct Style {
    /// Number of sample slots across the visible width (60 for a minute at 1 Hz).
    pub slots: usize,
    /// Draw one extra slot on the right (for sliding).
    pub extra_slot: bool,
    pub line_width: f32,
    pub grid: Option<[u8; 4]>,
    /// Total samples taken so far: vertical grid lines move with the data.
    pub phase: u64,
    pub fill_top: f32,
    pub fill_bottom: f32,
}

impl Default for Style {
    fn default() -> Self {
        Style { slots: 60, extra_slot: false, line_width: 1.5, grid: None, phase: 0, fill_top: 0.38, fill_bottom: 0.04 }
    }
}

fn catmull(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1) + (-p0 + p2) * t + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2 + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

/// Curve height (0..1) at fractional slot position `s`, or None where there is no data.
fn sample_at(values: &[f32], first_slot: f32, s: f32) -> Option<f32> {
    let i = s - first_slot;
    if values.is_empty() || i < 0.0 || i > (values.len() - 1) as f32 {
        return None;
    }
    let k = i.floor() as isize;
    let t = i - k as f32;
    let at = |j: isize| values[j.clamp(0, values.len() as isize - 1) as usize];
    Some(catmull(at(k - 1), at(k), at(k + 1), at(k + 2), t).clamp(0.0, 1.0))
}

/// Premultiplied RGBA accumulator.
struct Canvas {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
}

impl Canvas {
    fn blend(&mut self, x: usize, y: usize, c: [u8; 3], a: f32) {
        if a <= 0.0 || x >= self.w || y >= self.h {
            return;
        }
        let a = a.min(1.0);
        let p = &mut self.px[y * self.w + x];
        for i in 0..3 {
            p[i] = c[i] as f32 / 255.0 * a + p[i] * (1.0 - a);
        }
        p[3] = a + p[3] * (1.0 - a);
    }
}

pub fn render(width: u32, height: u32, series: &[Series], style: &Style) -> SharedPixelBuffer<Rgba8Pixel> {
    let slots = style.slots.max(2);
    let visible_w = width.max(2) as f32;
    let step = visible_w / (slots - 1) as f32;
    let total_slots = if style.extra_slot { slots + 1 } else { slots };
    let w = if style.extra_slot { (visible_w + step).ceil() as usize } else { width.max(2) as usize };
    let h = height.max(2) as usize;
    let mut cv = Canvas { w, h, px: vec![[0.0; 4]; w * h] };

    if let Some(g) = style.grid {
        let a = g[3] as f32 / 255.0;
        let rgb = [g[0], g[1], g[2]];
        for q in 1..4 {
            let y = (h as f32 * q as f32 / 4.0).round() as usize;
            for x in 0..w {
                cv.blend(x, y.min(h - 1), rgb, a);
            }
        }
        // Vertical lines every 10 samples, moving with the data.
        for slot in 0..total_slots {
            if (slot as u64 + style.phase).is_multiple_of(10) {
                let x = (slot as f32 * step).round() as usize;
                for y in 0..h {
                    cv.blend(x.min(w - 1), y, rgb, a);
                }
            }
        }
    }

    let hf = h as f32;
    let lw = style.line_width;
    for s in series {
        let n = s.values.len().min(total_slots);
        let vals = &s.values[s.values.len() - n..];
        let first_slot = (total_slots - n) as f32;
        let curve: Vec<Option<f32>> =
            (0..w).map(|x| sample_at(vals, first_slot, (x as f32 + 0.5) / step).map(|v| (1.0 - v) * (hf - lw) + lw / 2.0)).collect();
        for x in 0..w {
            let Some(y) = curve[x] else { continue };
            // Slope for distance-to-line anti-aliasing.
            let yl = curve.get(x.wrapping_sub(1)).copied().flatten().unwrap_or(y);
            let yr = curve.get(x + 1).copied().flatten().unwrap_or(y);
            let slope = (yr - yl) / 2.0;
            let norm = (1.0 + slope * slope).sqrt();
            let (lo, hi) = (yl.min(yr).min(y), yl.max(yr).max(y));
            if s.fill {
                for py in (y.floor() as usize)..h {
                    let cover = ((py as f32 + 1.0) - y).clamp(0.0, 1.0);
                    let t = py as f32 / hf;
                    let a = (style.fill_top + (style.fill_bottom - style.fill_top) * t) * cover;
                    cv.blend(x, py, s.color, a);
                }
            }
            let y0 = (lo - lw - 1.0).max(0.0) as usize;
            let y1 = ((hi + lw + 1.0) as usize).min(h - 1);
            for py in y0..=y1 {
                let d = ((py as f32 + 0.5) - y).abs() / norm;
                let d = d.min(if (py as f32 + 0.5) >= lo && (py as f32 + 0.5) <= hi { 0.0 } else { d });
                let a = (lw / 2.0 + 0.5 - d).clamp(0.0, 1.0);
                cv.blend(x, py, s.color, a);
            }
        }
    }

    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w as u32, h as u32);
    for (dst, src) in buf.make_mut_slice().iter_mut().zip(cv.px.iter()) {
        let a = src[3];
        *dst = if a <= 0.0 {
            Rgba8Pixel { r: 0, g: 0, b: 0, a: 0 }
        } else {
            Rgba8Pixel {
                r: (src[0] / a * 255.0).round().clamp(0.0, 255.0) as u8,
                g: (src[1] / a * 255.0).round().clamp(0.0, 255.0) as u8,
                b: (src[2] / a * 255.0).round().clamp(0.0, 255.0) as u8,
                a: (a * 255.0).round() as u8,
            }
        };
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_series_draws_a_line_and_fill() {
        let v = vec![0.5; 60];
        let buf = render(120, 40, &[Series { values: &v, color: [255, 0, 0], fill: true }], &Style::default());
        assert_eq!((buf.width(), buf.height()), (120, 40));
        let px = buf.as_slice();
        let at = |x: usize, y: usize| px[y * 120 + x];
        // Line around the middle is opaque red; the top is empty; below is a faint fill.
        let mid = (0..40).map(|y| at(60, y).a).max().unwrap();
        assert!(mid > 200);
        assert_eq!(at(60, 2).a, 0);
        assert!(at(60, 35).a > 0 && at(60, 35).a < 120);
    }

    #[test]
    fn extra_slot_widens_and_partial_history_is_right_aligned() {
        let v = vec![1.0; 5];
        let st = Style { extra_slot: true, ..Default::default() };
        let buf = render(118, 30, &[Series { values: &v, color: [0, 255, 0], fill: false }], &st);
        assert_eq!(buf.width(), 120);
        let px = buf.as_slice();
        // Left part has no data.
        assert!((0..30).all(|y| px[y * 120 + 10].a == 0));
        assert!((0..30).any(|y| px[y * 120 + 118].a > 0));
    }

    #[test]
    fn catmull_passes_through_points() {
        assert!((catmull(0.0, 0.3, 0.7, 1.0, 0.0) - 0.3).abs() < 1e-6);
        assert!((catmull(0.0, 0.3, 0.7, 1.0, 1.0) - 0.7).abs() < 1e-6);
    }
}
