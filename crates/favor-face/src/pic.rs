//! Pictures in memory and the few things done to them.

use rten_tensor::prelude::*;
use rten_tensor::Tensor;

/// Red, green, blue, a byte each, line after line.
#[derive(Clone, Default)]
pub struct Pic {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

/// How a model wants its colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Rgb,
    Bgr,
}

/// A turn, a scale and a shift: where a point of the new picture lies in the old one.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    a: f32,
    b: f32,
    x: f32,
    y: f32,
}

impl Place {
    /// The one that brings the points `from` nearest to `to`, looked up backwards.
    pub fn between(from: &[(f32, f32)], to: &[(f32, f32)]) -> Option<Self> {
        let n = from.len().min(to.len()) as f32;
        let mid = |p: &[(f32, f32)]| (p.iter().map(|p| p.0).sum::<f32>() / n, p.iter().map(|p| p.1).sum::<f32>() / n);
        let (f, t) = (mid(from), mid(to));
        let (mut re, mut im, mut size) = (0f32, 0f32, 0f32);
        for (p, q) in from.iter().zip(to) {
            let (px, py, qx, qy) = (p.0 - f.0, p.1 - f.1, q.0 - t.0, q.1 - t.1);
            re += qx * px + qy * py;
            im += qx * py - qy * px;
            size += qx * qx + qy * qy;
        }
        // Backwards: from the new picture to the old one, so the roles are swapped.
        let (a, b) = (re / size, im / size);
        (size > 0.0 && a.is_finite() && b.is_finite() && a.hypot(b) > 1e-6)
            .then(|| Self { a, b, x: f.0 - (a * t.0 - b * t.1), y: f.1 - (b * t.0 + a * t.1) })
    }

    pub fn boxed(x: f32, y: f32, scale: f32) -> Self {
        Self { a: scale, b: 0.0, x, y }
    }

    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        (self.a * x - self.b * y + self.x, self.b * x + self.a * y + self.y)
    }

    fn scale(&self) -> f32 {
        self.a.hypot(self.b)
    }
}

impl Pic {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, rgb: vec![0; width * height * 3] }
    }

    pub fn grey(width: usize, height: usize, grey: &[u8]) -> Self {
        Self { width, height, rgb: grey[..width * height].iter().flat_map(|&g| [g, g, g]).collect() }
    }

    /// Quarters clockwise.
    pub fn turned(&self, quarters: u32) -> Self {
        let (w, h) = (self.width, self.height);
        let (nw, nh) = if quarters % 2 == 0 { (w, h) } else { (h, w) };
        let mut out = Self::new(nw, nh);
        for y in 0..nh {
            for x in 0..nw {
                let (ox, oy) = match quarters % 4 {
                    0 => (x, y),
                    1 => (y, h - 1 - x),
                    2 => (w - 1 - x, h - 1 - y),
                    _ => (w - 1 - y, x),
                };
                let (to, from) = ((y * nw + x) * 3, (oy * w + ox) * 3);
                out.rgb[to..to + 3].copy_from_slice(&self.rgb[from..from + 3]);
            }
        }
        out
    }

    pub fn mirrored(mut self) -> Self {
        for row in self.rgb.chunks_exact_mut(self.width * 3) {
            for x in 0..self.width / 2 {
                for c in 0..3 {
                    row.swap(x * 3 + c, (self.width - 1 - x) * 3 + c);
                }
            }
        }
        self
    }

    /// The middle of the picture as a square of `side`, or the square around `at` (its middle and
    /// half its side).
    pub fn square(&self, at: Option<(f32, f32, f32)>, side: usize) -> Self {
        let (w, h) = (self.width as f32, self.height as f32);
        let (x, y, half) = at.unwrap_or((w / 2.0, h / 2.0, w.min(h) / 2.0));
        self.cut(Place::boxed(x - half, y - half, 2.0 * half / side as f32), side, side)
    }

    fn halved(&self) -> Self {
        let (w, h) = ((self.width / 2).max(1), (self.height / 2).max(1));
        let mut out = Self::new(w, h);
        for y in 0..h {
            for x in 0..w {
                for c in 0..3 {
                    let at = |x: usize, y: usize| {
                        self.rgb[(y.min(self.height - 1) * self.width + x.min(self.width - 1)) * 3 + c] as u32
                    };
                    let s = at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1);
                    out.rgb[(y * w + x) * 3 + c] = ((s + 2) / 4) as u8;
                }
            }
        }
        out
    }

    /// A part of the picture brought to a size; black where there is nothing.
    pub fn cut(&self, place: Place, width: usize, height: usize) -> Self {
        if place.scale() >= 2.0 && self.width > 1 && self.height > 1 {
            let h = Place { a: place.a / 2.0, b: place.b / 2.0, x: (place.x - 0.5) / 2.0, y: (place.y - 0.5) / 2.0 };
            return self.halved().cut(h, width, height);
        }
        let mut out = Self::new(width, height);
        let get = |x: i32, y: i32, c: usize| {
            let inside = x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height;
            if inside { self.rgb[(y as usize * self.width + x as usize) * 3 + c] as f32 } else { 0.0 }
        };
        for y in 0..height {
            for x in 0..width {
                let (sx, sy) = place.at(x as f32, y as f32);
                let (x0, y0) = (sx.floor(), sy.floor());
                let (fx, fy) = (sx - x0, sy - y0);
                let (x0, y0) = (x0 as i32, y0 as i32);
                for c in 0..3 {
                    let top = get(x0, y0, c) * (1.0 - fx) + get(x0 + 1, y0, c) * fx;
                    let low = get(x0, y0 + 1, c) * (1.0 - fx) + get(x0 + 1, y0 + 1, c) * fx;
                    out.rgb[(y * width + x) * 3 + c] = (top * (1.0 - fy) + low * fy + 0.5) as u8;
                }
            }
        }
        out
    }

    /// The numbers a model takes: one plane after another.
    pub fn planes(&self, order: Order, change: impl Fn(f32) -> f32) -> Tensor<f32> {
        let mut v = Vec::with_capacity(self.rgb.len());
        for c in 0..3 {
            let c = if order == Order::Rgb { c } else { 2 - c };
            v.extend(self.rgb.iter().skip(c).step_by(3).map(|&b| change(b as f32)));
        }
        Tensor::from_data(&[1, 3, self.height, self.width], v)
    }

    /// The same for a model that takes the colours of a dot side by side: red, green, blue.
    pub fn rows(&self, change: impl Fn(f32) -> f32) -> Tensor<f32> {
        Tensor::from_data(&[1, self.height, self.width, 3], self.rgb.iter().map(|&b| change(b as f32)).collect::<Vec<_>>())
    }
}

/// The output of a model that is `long` numbers long.
pub(crate) fn lines(m: &rten::Model, input: Tensor<f32>, long: usize) -> Result<Vec<f32>, String> {
    let id = *m.input_ids().first().ok_or("no input")?;
    let out = m.run(vec![(id, input.view().into())], m.output_ids(), None).map_err(|e| e.to_string())?;
    out.into_iter().filter_map(|v| Tensor::<f32>::try_from(v).ok()).map(|t| t.to_vec()).find(|v| v.len() == long).ok_or("no such output".into())
}

/// Numbers of the output of a model by its name.
pub(crate) fn run(m: &rten::Model, input: Tensor<f32>, outputs: &[&str]) -> Result<Vec<Vec<f32>>, String> {
    let e = |e: rten::RunError| e.to_string();
    let ids = outputs.iter().map(|o| m.node_id(o).map_err(e)).collect::<Result<Vec<_>, _>>()?;
    let id = *m.input_ids().first().ok_or("no input")?;
    let out = m.run(vec![(id, input.view().into())], &ids, None).map_err(e)?;
    out.into_iter()
        .map(|v| {
            let t: Tensor<f32> = v.try_into().map_err(|_| "not numbers".to_string())?;
            Ok(t.to_vec())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turned_square_is_brought_back() {
        let to = [(10.0, 10.0), (20.0, 10.0), (20.0, 20.0), (10.0, 20.0)];
        // Twice as large, a quarter turn, elsewhere.
        let from: Vec<_> = to.iter().map(|p| (100.0 - 2.0 * p.1, 7.0 + 2.0 * p.0)).collect();
        let p = Place::between(&from, &to).unwrap();
        for (f, t) in from.iter().zip(&to) {
            let g = p.at(t.0, t.1);
            assert!((g.0 - f.0).abs() < 1e-3 && (g.1 - f.1).abs() < 1e-3, "{g:?} {f:?}");
        }
        assert!(Place::between(&[(1.0, 1.0); 3], &[(1.0, 1.0); 3]).is_none());
    }

    #[test]
    fn a_turn_and_a_mirror() {
        let p = Pic { width: 2, height: 1, rgb: vec![1, 1, 1, 2, 2, 2] };
        let t = p.turned(1);
        assert_eq!((t.width, t.height, &t.rgb[..]), (1, 2, &[1, 1, 1, 2, 2, 2][..]));
        assert_eq!(p.turned(3).rgb, [2, 2, 2, 1, 1, 1]);
        assert_eq!(p.turned(2).rgb, p.clone().mirrored().rgb);
        assert_eq!(p.turned(1).turned(3).rgb, p.rgb);
    }

    #[test]
    fn a_cut_keeps_the_colours_and_is_black_outside() {
        let mut p = Pic::new(64, 64);
        p.rgb.chunks_mut(3).for_each(|c| c.copy_from_slice(&[200, 100, 50]));
        let c = p.cut(Place::boxed(-32.0, 0.0, 4.0), 16, 16);
        assert_eq!(&c.rgb[(8 * 16 + 12) * 3..][..3], &[200, 100, 50]);
        assert_eq!(&c.rgb[(8 * 16 + 2) * 3..][..3], &[0, 0, 0]);
    }
}
