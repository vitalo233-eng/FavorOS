//! Drawing into the pixels.

use cosmic_text::{Attrs, Buffer, Color as TextColor, Family, FontSystem, Metrics, Shaping, SwashCache, Weight};
use image::RgbaImage;
use std::sync::{Mutex, OnceLock};
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PremultipliedColorU8, Rect, Stroke, Transform};

/// x, y, width, height in pixels of the opened picture; width and height may be negative while
/// the mouse is dragged up or to the left.
pub type Area = (f32, f32, f32, f32);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub color: [u8; 3],
    pub width: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Arrow { from: (f32, f32), to: (f32, f32), style: Style },
    Frame { rect: Area, style: Style },
    Pen { points: Vec<(f32, f32)>, style: Style },
    Marker { points: Vec<(f32, f32)>, style: Style },
    Text { at: (f32, f32), text: String, style: Style },
    /// Puts tiles over the area. They carry nothing of what was there but one mean colour.
    Hide { rect: Area, seed: u64 },
    Crop { rect: Area },
}

/// Size of letters for a line width.
pub fn letter_size(width: f32) -> f32 {
    width * 6.0
}

pub fn marker_width(width: f32) -> f32 {
    width * 5.0
}

/// Whole pixels of the area inside a picture of this size: x, y, w, h.
pub fn clip_area(r: Area, w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
    if ![r.0, r.1, r.2, r.3].iter().all(|v| v.is_finite()) {
        return None;
    }
    let side = |a: f32, len: f32, max: u32| {
        let (lo, hi) = (a.min(a + len).floor().max(0.0), a.max(a + len).ceil().min(max as f32));
        (hi > lo).then_some((lo as u32, (hi - lo) as u32))
    };
    let (x, w) = side(r.0, r.2, w)?;
    let (y, h) = side(r.1, r.3, h)?;
    Some((x, y, w, h))
}

/// The picture with everything done to it so far.
#[derive(Clone)]
pub struct Canvas {
    pix: Pixmap,
    crop: Option<(u32, u32, u32, u32)>,
}

impl Canvas {
    pub fn new(img: &RgbaImage) -> Option<Self> {
        let mut pix = Pixmap::new(img.width(), img.height())?;
        for (p, s) in pix.pixels_mut().iter_mut().zip(img.pixels()) {
            *p = tiny_skia::ColorU8::from_rgba(s[0], s[1], s[2], s[3]).premultiply();
        }
        Some(Self { pix, crop: None })
    }

    /// Left top corner of the visible part and its size.
    pub fn visible(&self) -> (u32, u32, u32, u32) {
        self.crop.unwrap_or((0, 0, self.pix.width(), self.pix.height()))
    }

    /// The visible part. Pixels cropped away or hidden are not in it in any way.
    pub fn picture(&self) -> RgbaImage {
        let (x, y, w, h) = self.visible();
        let line = self.pix.width() as usize;
        let mut raw = Vec::with_capacity((w * h * 4) as usize);
        for row in 0..h as usize {
            let at = (y as usize + row) * line + x as usize;
            for p in &self.pix.pixels()[at..at + w as usize] {
                let c = p.demultiply();
                raw.extend([c.red(), c.green(), c.blue(), c.alpha()]);
            }
        }
        RgbaImage::from_raw(w, h, raw).unwrap_or_default()
    }

    /// The visible part as it is on the screen: rows of premultiplied RGBA.
    pub fn write_premultiplied(&self, out: &mut [u8]) {
        let (x, y, w, h) = self.visible();
        let line = self.pix.width() as usize * 4;
        let row = w as usize * 4;
        for (n, out) in out.chunks_exact_mut(row).take(h as usize).enumerate() {
            let at = (y as usize + n) * line + x as usize * 4;
            out.copy_from_slice(&self.pix.data()[at..at + row]);
        }
    }

    pub fn apply(&mut self, op: &Op) {
        match op {
            Op::Arrow { from, to, style } => self.arrow(*from, *to, style),
            Op::Frame { rect, style } => {
                let Some(r) = Rect::from_xywh(rect.0.min(rect.0 + rect.2), rect.1.min(rect.1 + rect.3), rect.2.abs().max(1.0), rect.3.abs().max(1.0)) else { return };
                self.stroke(PathBuilder::from_rect(r), style.color, 1.0, style.width);
            }
            Op::Pen { points, style } => self.line(points, style.color, 1.0, style.width),
            Op::Marker { points, style } => self.line(points, style.color, 0.42, marker_width(style.width)),
            Op::Text { at, text, style } => self.text(*at, text, style),
            Op::Hide { rect, seed } => self.hide(*rect, *seed),
            Op::Crop { rect } => {
                // Never outside of what was visible before.
                let (vx, vy, vw, vh) = self.visible();
                if let Some((x, y, w, h)) = clip_area(*rect, self.pix.width(), self.pix.height()) {
                    let (x0, y0) = (x.max(vx), y.max(vy));
                    let (x1, y1) = ((x + w).min(vx + vw), (y + h).min(vy + vh));
                    if x1 > x0 && y1 > y0 {
                        self.crop = Some((x0, y0, x1 - x0, y1 - y0));
                    }
                }
            }
        }
    }

    fn stroke(&mut self, path: tiny_skia::Path, c: [u8; 3], alpha: f32, width: f32) {
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        paint.set_color(Color::from_rgba8(c[0], c[1], c[2], (alpha * 255.0) as u8));
        let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        self.pix.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    fn line(&mut self, points: &[(f32, f32)], c: [u8; 3], alpha: f32, width: f32) {
        if let Some(p) = smooth(points) {
            self.stroke(p, c, alpha, width);
        }
    }

    fn arrow(&mut self, a: (f32, f32), b: (f32, f32), s: &Style) {
        let len = (b.0 - a.0).hypot(b.1 - a.1);
        if len < 1.0 {
            return;
        }
        let (dx, dy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
        let head = (s.width * 4.5).min(len);
        let neck = (b.0 - dx * head * 0.8, b.1 - dy * head * 0.8);
        let mut line = PathBuilder::new();
        line.move_to(a.0, a.1);
        line.line_to(neck.0, neck.1);
        if let Some(p) = line.finish() {
            self.stroke(p, s.color, 1.0, s.width);
        }
        let side = head * 0.5;
        let back = (b.0 - dx * head, b.1 - dy * head);
        let mut tip = PathBuilder::new();
        tip.move_to(b.0, b.1);
        tip.line_to(back.0 - dy * side, back.1 + dx * side);
        tip.line_to(neck.0, neck.1);
        tip.line_to(back.0 + dy * side, back.1 - dx * side);
        tip.close();
        if let Some(p) = tip.finish() {
            let mut paint = Paint { anti_alias: true, ..Default::default() };
            paint.set_color(Color::from_rgba8(s.color[0], s.color[1], s.color[2], 255));
            self.pix.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            // Rounded like the line.
            self.stroke(p, s.color, 1.0, s.width * 0.35);
        }
    }

    fn text(&mut self, at: (f32, f32), text: &str, s: &Style) {
        let size = letter_size(s.width);
        let (w, h) = (self.pix.width() as i32, self.pix.height() as i32);
        let Ok(mut t) = letters().lock() else { return };
        let (fonts, cache) = &mut *t;
        let mut buf = Buffer::new(fonts, Metrics::new(size, size * 1.25));
        buf.set_size(fonts, None, None);
        let attrs = Attrs::new().family(Family::Name("Inter")).weight(Weight::SEMIBOLD);
        buf.set_text(fonts, text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(fonts, false);
        let color = TextColor::rgb(s.color[0], s.color[1], s.color[2]);
        let line = w as usize;
        let pixels = self.pix.pixels_mut();
        buf.draw(fonts, cache, color, |x, y, pw, ph, c| {
            for py in 0..ph as i32 {
                for px in 0..pw as i32 {
                    let (x, y) = (at.0 as i32 + x + px, at.1 as i32 + y + py);
                    if x < 0 || y < 0 || x >= w || y >= h || c.a() == 0 {
                        continue;
                    }
                    let d = &mut pixels[y as usize * line + x as usize];
                    let a = u32::from(c.a());
                    let mix = |s: u8, d: u8| ((u32::from(s) * a + u32::from(d) * (255 - a)) / 255) as u8;
                    let alpha = mix(255, d.alpha());
                    let (r, g, b) = (mix(c.r(), d.red()).min(alpha), mix(c.g(), d.green()).min(alpha), mix(c.b(), d.blue()).min(alpha));
                    if let Some(p) = PremultipliedColorU8::from_rgba(r, g, b, alpha) {
                        *d = p;
                    }
                }
            }
        });
    }

    fn hide(&mut self, rect: Area, seed: u64) {
        let Some((x, y, w, h)) = clip_area(rect, self.pix.width(), self.pix.height()) else { return };
        let line = self.pix.width();
        let pixels = self.pix.pixels_mut();
        let index = |px: u32, py: u32| (py as usize) * line as usize + px as usize;
        let mut sum = [0u64; 3];
        for py in y..y + h {
            for px in x..x + w {
                let c = pixels[index(px, py)].demultiply();
                sum[0] += u64::from(c.red());
                sum[1] += u64::from(c.green());
                sum[2] += u64::from(c.blue());
            }
        }
        // Tiles made from the pixels under them can be turned back into letters by trying words.
        // These differ from each other only by chance.
        let n = u64::from(w) * u64::from(h);
        let mean = sum.map(|s| (s / n) as i32);
        let tile = (w.min(h) / 3).clamp(6, 48);
        for py in y..y + h {
            for px in x..x + w {
                let t = (u64::from((px - x) / tile) << 32) | u64::from((py - y) / tile);
                let shade = (chance(seed ^ chance(t)) % 53) as i32 - 26;
                let [r, g, b] = mean.map(|m| (m + shade).clamp(0, 255) as u8);
                if let Some(p) = PremultipliedColorU8::from_rgba(r, g, b, 255) {
                    pixels[index(px, py)] = p;
                }
            }
        }
    }
}

fn chance(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A curve through the middles of the points: a hand draws no corners.
fn smooth(points: &[(f32, f32)]) -> Option<tiny_skia::Path> {
    let first = *points.first()?;
    let mut b = PathBuilder::new();
    b.move_to(first.0, first.1);
    if points.len() < 3 {
        let last = points[points.len() - 1];
        // A dot is a line of almost no length.
        b.line_to(last.0 + if points.len() == 1 { 0.1 } else { 0.0 }, last.1);
        return b.finish();
    }
    for w in points[1..].windows(2) {
        b.quad_to(w[0].0, w[0].1, (w[0].0 + w[1].0) / 2.0, (w[0].1 + w[1].1) / 2.0);
    }
    let last = points[points.len() - 1];
    b.line_to(last.0, last.1);
    b.finish()
}

/// The fonts of the system are read once, on the first text.
fn letters() -> &'static Mutex<(FontSystem, SwashCache)> {
    static L: OnceLock<Mutex<(FontSystem, SwashCache)>> = OnceLock::new();
    L.get_or_init(|| Mutex::new((FontSystem::new(), SwashCache::new())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    const RED: Style = Style { color: [230, 30, 30], width: 4.0 };

    /// White paper with black "letters".
    fn secret(n: u32) -> RgbaImage {
        RgbaImage::from_fn(200, 100, |x, y| if (20..180).contains(&x) && (40..60).contains(&y) && chance(u64::from(x / 3 + n * 1000)) % 2 == 0 { Rgba([0, 0, 0, 255]) } else { Rgba([255, 255, 255, 255]) })
    }

    #[test]
    fn hidden_pixels_do_not_depend_on_what_was_there() {
        let area = (10.0, 30.0, 180.0, 40.0);
        let cover = |img: &RgbaImage| {
            let mut c = Canvas::new(img).unwrap();
            c.apply(&Op::Hide { rect: area, seed: 7 });
            c.picture()
        };
        let (a, b) = (secret(1), secret(2));
        let (ca, cb) = (cover(&a), cover(&b));
        // The two secrets differ in thousands of pixels; the covers by one even shade.
        let shift: Vec<i32> = (30..70).flat_map(|y| (10..190).map(move |x| (x, y))).map(|(x, y)| i32::from(ca[(x, y)][0]) - i32::from(cb[(x, y)][0])).collect();
        assert!(shift.iter().all(|d| (d - shift[0]).abs() <= shift[0].abs()), "the difference is only the mean colour");
        // Inside a tile there is no detail at all.
        assert_eq!(ca[(11, 31)], ca[(21, 41)]);
        assert_ne!(a[(5, 5)], Rgba([0, 0, 0, 255]));
        assert_eq!(ca[(5, 5)], a[(5, 5)], "the rest is untouched");
    }

    #[test]
    fn cropping_removes_the_pixels_and_keeps_the_places() {
        let mut c = Canvas::new(&secret(1)).unwrap();
        c.apply(&Op::Crop { rect: (150.0, 80.0, -100.0, -60.0) });
        assert_eq!(c.visible(), (50, 20, 100, 60));
        assert_eq!(c.picture().dimensions(), (100, 60));
        // A second crop cannot bring back what the first took away.
        c.apply(&Op::Crop { rect: (0.0, 0.0, 60.0, 100.0) });
        assert_eq!(c.visible(), (50, 20, 10, 60));
        c.apply(&Op::Crop { rect: (500.0, 0.0, 60.0, 100.0) });
        assert_eq!(c.visible(), (50, 20, 10, 60), "outside: nothing happens");
        assert_eq!(clip_area((f32::NAN, 0.0, 1.0, 1.0), 5, 5), None);
    }

    #[test]
    fn drawing_leaves_marks_where_it_should() {
        let blank = RgbaImage::from_pixel(200, 100, Rgba([255, 255, 255, 255]));
        let after = |op: Op| {
            let mut c = Canvas::new(&blank).unwrap();
            c.apply(&op);
            c.picture()
        };
        let a = after(Op::Arrow { from: (10.0, 50.0), to: (150.0, 50.0), style: RED });
        assert_eq!(a[(60, 50)], Rgba([230, 30, 30, 255]));
        assert_eq!(a[(60, 20)], Rgba([255, 255, 255, 255]));
        let f = after(Op::Frame { rect: (150.0, 80.0, -100.0, -60.0), style: RED });
        assert_eq!(f[(50, 50)], Rgba([230, 30, 30, 255]));
        assert_eq!(f[(100, 50)], Rgba([255, 255, 255, 255]), "a frame is empty inside");
        let m = after(Op::Marker { points: vec![(10.0, 50.0), (60.0, 50.0), (150.0, 50.0)], style: RED });
        let p = m[(60, 50)];
        assert!(p[1] > 100 && p[1] < 220, "the paper shows through: {p:?}");
        assert_ne!(after(Op::Pen { points: vec![(100.0, 50.0)], style: RED })[(100, 50)], Rgba([255, 255, 255, 255]), "a tap leaves a dot");
        after(Op::Pen { points: vec![], style: RED });
        after(Op::Text { at: (190.0, -5.0), text: "Привет 你好".into(), style: RED });
    }
}
