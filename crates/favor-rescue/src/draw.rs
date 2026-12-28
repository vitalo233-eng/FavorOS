//! Pictures the software renderer of Slint cannot draw by itself: glows and arcs.

use resvg::tiny_skia::{Color, GradientStop, LineCap, LinearGradient, Paint, PathBuilder, Pixmap, Point, RadialGradient, Rect, SpreadMode, Stroke, Transform};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

fn image(pm: &Pixmap) -> Image {
    Image::from_rgba8_premultiplied(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(pm.data(), pm.width(), pm.height()))
}

fn rgba(hex: u32, a: f32) -> Color {
    let c = |s: u32| ((hex >> s) & 255) as f32 / 255.0;
    Color::from_rgba(c(16), c(8), c(0), a).unwrap_or(Color::BLACK)
}

/// Night with two soft lights. Mostly black: on such a screen black gives no light and ages nothing.
pub fn backdrop(w: u32, h: u32) -> Image {
    let Some(mut pm) = Pixmap::new(w, h) else { return Image::default() };
    pm.fill(rgba(0x05070F, 1.0));
    let (fw, fh) = (w as f32, h as f32);
    for (x, y, r, hex, a) in [(0.5, 0.10, 0.85, 0x2B6FD6, 0.42), (1.02, 0.30, 0.60, 0x8B5CF6, 0.26), (-0.05, 0.98, 0.70, 0x0EA5E9, 0.16)] {
        let at = Point::from_xy(x * fw, y * fh);
        let stops = (0..=8).map(|i| { let t = i as f32 / 8.0; GradientStop::new(t, rgba(hex, a * (1.0 - t) * (1.0 - t))) }).collect();
        let Some(shader) = RadialGradient::new(at, at, r * fw.max(fh * 0.5), stops, SpreadMode::Pad, Transform::identity()) else { continue };
        let paint = Paint { shader, ..Paint::default() };
        if let Some(all) = Rect::from_xywh(0.0, 0.0, fw, fh) {
            pm.fill_rect(all, &paint, Transform::identity(), None);
        }
    }
    // Without a grain the slow gradients show steps.
    let mut n = 0x2545_F491u32;
    for p in pm.data_mut().chunks_exact_mut(4) {
        n ^= n << 13;
        n ^= n >> 17;
        n ^= n << 5;
        let d = (n & 1) as u8;
        p[..3].iter_mut().for_each(|c| *c = c.saturating_add(d));
    }
    image(&pm)
}

pub fn mark(size: u32) -> Image {
    let own = include_str!("../../../assets/brand/favoros-mark.svg");
    let Ok(tree) = resvg::usvg::Tree::from_str(own, &resvg::usvg::Options::default()) else { return Image::default() };
    let Some(mut pm) = Pixmap::new(size, size) else { return Image::default() };
    let (tw, th) = (tree.size().width(), tree.size().height());
    let k = size as f32 / tw.max(th);
    resvg::render(&tree, Transform::from_row(k, 0.0, 0.0, k, (size as f32 - tw * k) / 2.0, (size as f32 - th * k) / 2.0), &mut pm.as_mut());
    image(&pm)
}

/// A ring filled to `part`; below zero nobody knows how much, and an arc stands at `turn`.
pub fn ring(size: u32, part: f32, turn: f32) -> Image {
    let Some(mut pm) = Pixmap::new(size, size) else { return Image::default() };
    let s = size as f32;
    let (c, wide) = (s / 2.0, s * 0.055);
    let r = c - wide * 1.6;
    let arc = |from: f32, to: f32| {
        let mut b = PathBuilder::new();
        let steps = (((to - from) * 120.0).ceil() as usize).max(2);
        for i in 0..=steps {
            let a = (from + (to - from) * i as f32 / steps as f32 - 0.25) * std::f32::consts::TAU;
            let (x, y) = (c + r * a.cos(), c + r * a.sin());
            if i == 0 { b.move_to(x, y) } else { b.line_to(x, y) }
        }
        b.finish()
    };
    let mut line = |from: f32, to: f32, width: f32, alpha: f32, plain: bool| {
        let mut paint = Paint { anti_alias: true, ..Paint::default() };
        if plain {
            paint.set_color(rgba(0xFFFFFF, alpha));
        } else if let Some(g) = LinearGradient::new(Point::from_xy(0.0, 0.0), Point::from_xy(s, s), vec![GradientStop::new(0.0, rgba(0x38BDF8, alpha)), GradientStop::new(1.0, rgba(0xA855F7, alpha))], SpreadMode::Pad, Transform::identity()) {
            paint.shader = g;
        }
        let stroke = Stroke { width, line_cap: LineCap::Round, ..Stroke::default() };
        if let Some(p) = arc(from, to) {
            pm.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
        }
    };
    line(0.0, 1.0, wide, 0.08, true);
    let (from, to) = if part < 0.0 { (turn, turn + 0.22) } else { (0.0, part.clamp(0.004, 1.0)) };
    for (k, a) in [(2.6, 0.07), (1.8, 0.10), (1.0, 1.0)] {
        line(from, to, wide * k, a, false);
    }
    image(&pm)
}
