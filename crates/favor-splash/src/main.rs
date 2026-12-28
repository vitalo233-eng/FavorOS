//! FavorOS splash: the animated logo shown from early boot until the compositor's first frame,
//! and again while the system powers off. Draws straight to the framebuffer (`/dev/fb0`,
//! simpledrm / efifb / the GPU driver's fbdev), so no console text is ever visible.
//!
//!   favor-splash --boot       until SIGTERM (the compositor stops it), then fades out
//!   favor-splash --boot --follows   the same, but the logo is on the screen already
//!   favor-splash --shutdown   ignores SIGTERM, runs until the machine powers off
//!   favor-splash --preview OUT_DIR [W H]   writes a few frames as PNG (QA, no framebuffer)

mod fb;

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use resvg::tiny_skia::{self, Color, FillRule, GradientStop, Paint, PathBuilder, Pixmap, Point, RadialGradient, Shader, Stroke, Transform};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

const BG_TOP: (u8, u8, u8) = (0x0B, 0x12, 0x26);
const BG_BOTTOM: (u8, u8, u8) = (0x03, 0x05, 0x0B);
const ACCENT: (u8, u8, u8) = (0x38, 0xBD, 0xF8);
const VIOLET: (u8, u8, u8) = (0xA8, 0x55, 0xF7);

/// Logo search order: the brand mark from the image, then the built-in fallback mark.
const MARK_PATHS: [&str; 2] = ["/usr/share/favoros/brand/favoros-mark.svg", "assets/brand/favoros-mark.svg"];

/// Built-in mark used until the brand asset is installed: two flowing strokes joining into one.
const FALLBACK_MARK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512">
<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#38BDF8"/><stop offset="1" stop-color="#A855F7"/></linearGradient></defs>
<path d="M136 120h240a40 40 0 0 1 0 80H216v56h120a36 36 0 0 1 0 72H216v64a40 40 0 0 1-80 0V160a40 40 0 0 1 40-40z" fill="url(#g)"/>
</svg>"##;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Boot,
    Shutdown,
}

fn load_mark(size: u32) -> Pixmap {
    let svg = MARK_PATHS.iter().find_map(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| FALLBACK_MARK.to_string());
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(&svg, &opt)
        .or_else(|_| resvg::usvg::Tree::from_str(FALLBACK_MARK, &opt))
        .expect("built-in mark parses");
    let mut pm = Pixmap::new(size, size).expect("mark pixmap");
    let s = tree.size();
    let k = size as f32 / s.width().max(s.height());
    let dx = (size as f32 - s.width() * k) / 2.0;
    let dy = (size as f32 - s.height() * k) / 2.0;
    resvg::render(&tree, Transform::from_row(k, 0.0, 0.0, k, dx, dy), &mut pm.as_mut());
    pm
}

fn rgba(c: (u8, u8, u8), a: f32) -> Color {
    Color::from_rgba8(c.0, c.1, c.2, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Static background: vertical night gradient with a faint accent haze in the centre.
fn background(w: u32, h: u32) -> Pixmap {
    let mut pm = Pixmap::new(w, h).expect("background pixmap");
    let lin = tiny_skia::LinearGradient::new(
        Point::from_xy(0.0, 0.0),
        Point::from_xy(0.0, h as f32),
        vec![GradientStop::new(0.0, rgba(BG_TOP, 1.0)), GradientStop::new(1.0, rgba(BG_BOTTOM, 1.0))],
        tiny_skia::SpreadMode::Pad,
        Transform::identity(),
    )
    .expect("gradient");
    let mut p = Paint::default();
    p.shader = lin;
    pm.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32).expect("rect"), &p, Transform::identity(), None);
    pm
}

pub struct Scene {
    w: u32,
    h: u32,
    bg: Pixmap,
    mark: Pixmap,
    mark_size: f32,
    mode: Mode,
    follows: bool,
}

impl Scene {
    pub fn new(w: u32, h: u32, mode: Mode, follows: bool) -> Self {
        let mark_size = ((w.min(h) as f32) * 0.16).clamp(72.0, 220.0).round();
        Scene { w, h, bg: background(w, h), mark: load_mark(mark_size as u32 * 2), mark_size, mode, follows }
    }

    /// Area that changes between frames (logo, glow and spinner), in pixels.
    pub fn dirty_rect(&self) -> (u32, u32, u32, u32) {
        let half = (self.mark_size * 1.9) as u32;
        let cx = self.w / 2;
        let cy = (self.h as f32 * 0.46) as u32;
        let x = cx.saturating_sub(half);
        let y = cy.saturating_sub(half);
        let bottom = (cy as f32 + self.mark_size * 1.6) as u32;
        (x, y, (half * 2).min(self.w - x), (bottom - y).min(self.h - y))
    }

    /// Draws frame `t` (seconds since start; `fade` 0..1 for the exit fade) into `out`, which
    /// covers `dirty_rect`.
    pub fn draw(&self, out: &mut Pixmap, t: f32, fade: f32) {
        let (rx, ry, _, _) = self.dirty_rect();
        // Background slice.
        out.fill(Color::TRANSPARENT);
        out.draw_pixmap(-(rx as i32), -(ry as i32), self.bg.as_ref(), &tiny_skia::PixmapPaint::default(), Transform::identity(), None);
        let cx = self.w as f32 / 2.0 - rx as f32;
        let cy = self.h as f32 * 0.46 - ry as f32;
        let intro = match self.mode {
            Mode::Boot if !self.follows => ease_out(t / 0.9),
            _ => 1.0,
        };
        let alpha = intro * (1.0 - fade);
        // Breathing glow behind the mark.
        let breathe = 0.5 + 0.5 * (t * TAU / 2.6).sin();
        let glow_r = self.mark_size * (1.05 + 0.12 * breathe) * (0.7 + 0.3 * intro);
        if let Some(sh) = RadialGradient::new(
            Point::from_xy(cx, cy),
            Point::from_xy(cx, cy),
            glow_r * 1.6,
            vec![
                GradientStop::new(0.0, rgba(ACCENT, 0.30 * alpha * (0.75 + 0.25 * breathe))),
                GradientStop::new(0.45, rgba(VIOLET, 0.12 * alpha)),
                GradientStop::new(1.0, rgba(BG_TOP, 0.0)),
            ],
            tiny_skia::SpreadMode::Pad,
            Transform::identity(),
        ) {
            let mut p = Paint::default();
            p.shader = sh;
            p.anti_alias = true;
            if let Some(c) = PathBuilder::from_circle(cx, cy, glow_r * 1.6) {
                out.fill_path(&c, &p, FillRule::Winding, Transform::identity(), None);
            }
        }
        // The mark: scales up slightly while fading in.
        let scale = (0.9 + 0.1 * intro) * self.mark_size / (self.mark.width() as f32);
        let mw = self.mark.width() as f32 * scale;
        let mut pp = tiny_skia::PixmapPaint::default();
        pp.opacity = alpha;
        pp.quality = tiny_skia::FilterQuality::Bicubic;
        out.draw_pixmap(
            0,
            0,
            self.mark.as_ref(),
            &pp,
            Transform::from_row(scale, 0.0, 0.0, scale, cx - mw / 2.0, cy - mw / 2.0),
            None,
        );
        // Spinner: a comet arc under the logo (boot and shutdown alike, like macOS / Windows).
        let sr = self.mark_size * 0.16;
        let scy = cy + self.mark_size * 1.15;
        let spin_alpha = alpha * ease_out((t - 0.5) / 0.6);
        if spin_alpha > 0.01 {
            let head = t * TAU * 0.9;
            let segs = 28;
            for i in 0..segs {
                let f = i as f32 / segs as f32;
                let a0 = head - f * TAU * 0.72;
                let a1 = a0 - TAU * 0.72 / segs as f32;
                let mut pb = PathBuilder::new();
                pb.move_to(cx + sr * a0.cos(), scy + sr * a0.sin());
                pb.line_to(cx + sr * a1.cos(), scy + sr * a1.sin());
                if let Some(path) = pb.finish() {
                    let col = if f < 0.5 { ACCENT } else { VIOLET };
                    let mut p = Paint::default();
                    p.shader = Shader::SolidColor(rgba(col, spin_alpha * (1.0 - f).powf(1.6)));
                    p.anti_alias = true;
                    let st = Stroke { width: sr * 0.22, line_cap: tiny_skia::LineCap::Round, ..Default::default() };
                    out.stroke_path(&path, &p, &st, Transform::identity(), None);
                }
            }
        }
    }

    pub fn background(&self) -> &Pixmap {
        &self.bg
    }
}

fn preview(dir: &str, w: u32, h: u32) {
    let _ = std::fs::create_dir_all(dir);
    for (mode, name) in [(Mode::Boot, "boot"), (Mode::Shutdown, "shutdown")] {
        let scene = Scene::new(w, h, mode, false);
        let (rx, ry, rw, rh) = scene.dirty_rect();
        let mut part = Pixmap::new(rw, rh).expect("part");
        for (i, t) in [0.15f32, 0.5, 1.2, 2.0].iter().enumerate() {
            let mut full = scene.background().clone();
            scene.draw(&mut part, *t, 0.0);
            full.draw_pixmap(rx as i32, ry as i32, part.as_ref(), &tiny_skia::PixmapPaint::default(), Transform::identity(), None);
            let _ = full.save_png(format!("{dir}/{name}-{i}.png"));
        }
    }
}

fn write_pid() {
    let _ = std::fs::write("/run/favor-splash.pid", format!("{}\n", std::process::id()));
}

fn run(mode: Mode, follows: bool) {
    // SAFETY: installing a plain async-signal-safe handler that only stores an atomic.
    unsafe {
        let h = on_term as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGTERM, if mode == Mode::Shutdown { libc::SIG_IGN } else { h });
        libc::signal(libc::SIGINT, h);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    write_pid();
    let start = Instant::now();
    let mut fade_from: Option<Instant> = None;
    // The GPU driver may replace simpledrm/efifb while we run: reopen the framebuffer then.
    'outer: loop {
        let Some(mut fbuf) = fb::Framebuffer::open() else {
            if STOP.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let (w, h) = fbuf.size();
        let scene = Scene::new(w, h, mode, follows);
        fbuf.blit(scene.background(), 0, 0);
        let (rx, ry, rw, rh) = scene.dirty_rect();
        let Some(mut part) = Pixmap::new(rw.max(1), rh.max(1)) else { break };
        loop {
            let t = start.elapsed().as_secs_f32();
            if STOP.load(Ordering::SeqCst) && fade_from.is_none() {
                fade_from = Some(Instant::now());
            }
            let fade = fade_from.map(|f| (f.elapsed().as_secs_f32() / 0.3).min(1.0)).unwrap_or(0.0);
            scene.draw(&mut part, t, fade);
            if !fbuf.blit(&part, rx, ry) || !fbuf.still_valid() {
                continue 'outer;
            }
            if fade >= 1.0 {
                break 'outer;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    }
    let _ = std::fs::remove_file("/run/favor-splash.pid");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--preview") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        let w = args.get(i + 2).and_then(|v| v.parse().ok()).unwrap_or(1600);
        let h = args.get(i + 3).and_then(|v| v.parse().ok()).unwrap_or(1000);
        preview(&dir, w, h);
        return;
    }
    let mode = if args.iter().any(|a| a == "--shutdown") { Mode::Shutdown } else { Mode::Boot };
    run(mode, args.iter().any(|a| a == "--follows"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_render_and_mark_is_visible() {
        let scene = Scene::new(800, 500, Mode::Boot, false);
        let (rx, ry, rw, rh) = scene.dirty_rect();
        assert!(rx + rw <= 800 && ry + rh <= 500);
        let mut part = Pixmap::new(rw, rh).unwrap();
        scene.draw(&mut part, 1.5, 0.0);
        // The logo centre is bright compared with the night background.
        let c = part.pixel(rw / 2, (800.0 * 0.0 + 500.0 * 0.46) as u32 - ry).unwrap();
        assert!(c.red() as u32 + c.green() as u32 + c.blue() as u32 > 120, "logo drawn: {c:?}");
        // Fully faded out = background only.
        scene.draw(&mut part, 1.5, 1.0);
        let bg = part.pixel(rw / 2, 2).unwrap();
        assert!(bg.red() < 40 && bg.blue() < 60);
    }
}
