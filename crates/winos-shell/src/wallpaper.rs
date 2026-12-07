//! Next-Gen Live Animated Wallpapers & Custom Wallpaper Effects for WiLi OS.
//!
//! Renders four distinct, silky-smooth live wallpapers plus custom user image wallpapers:
//! 1. **OviAurora** (Default) — Faithful Rust port of the OVI-Shell `aurora.frag`
//!    pixel shader: FBM nebula, 3 FBM-warped Gaussian-core luminous aqua/violet ribbons,
//!    14 drifting firefly bokeh orbs, monotonic phase surge, and radial `burst` wave,
//!    enhanced with smooth Lock Screen arch & orbital-halo morphing.
//! 2. **SilkWaves** — Flowing translucent silk ribbons, caustic specular threads,
//!    and drifting golden-sapphire bokeh stardust.
//! 3. **PolarAurora** — Liquid-glass polar aurora curtains, twinkling starfield,
//!    and soft horizon mist.
//! 4. **CosmicNebula** — Deep-space swirling nebula clouds, 3D-tilted orbital energy
//!    rings with luminous satellites, parallax stars, and shooting-star streaks.

use iced::mouse;
use iced::widget::canvas::{self, gradient, Frame, Geometry, LineCap, Path, Stroke};
use iced::widget::image;
use iced::{Color, ContentFit, Element, Length, Point, Rectangle, Renderer, Size, Theme};
use std::f32::consts::PI;

const TAU: f32 = PI * 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveWallpaper {
    OviAurora,
    SilkWaves,
    PolarAurora,
    CosmicNebula,
}

impl Default for LiveWallpaper {
    fn default() -> Self {
        Self::OviAurora
    }
}

impl LiveWallpaper {
    #[allow(dead_code)]
    pub const ALL: [LiveWallpaper; 4] = [
        LiveWallpaper::OviAurora,
        LiveWallpaper::SilkWaves,
        LiveWallpaper::PolarAurora,
        LiveWallpaper::CosmicNebula,
    ];

    pub fn as_key(self) -> &'static str {
        match self {
            LiveWallpaper::OviAurora => "ovi_aurora",
            LiveWallpaper::SilkWaves => "silk",
            LiveWallpaper::PolarAurora => "aurora",
            LiveWallpaper::CosmicNebula => "nebula",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "silk" | "waves" | "silk_waves" | "playstation" => LiveWallpaper::SilkWaves,
            "aurora" | "polar" | "polar_aurora" | "macos" | "macos_aurora" => {
                LiveWallpaper::PolarAurora
            }
            "nebula" | "cosmic" | "cosmic_nebula" => LiveWallpaper::CosmicNebula,
            _ => LiveWallpaper::OviAurora,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            LiveWallpaper::OviAurora => "Аврора OVI",
            LiveWallpaper::SilkWaves => "Шёлковые волны",
            LiveWallpaper::PolarAurora => "Северное сияние",
            LiveWallpaper::CosmicNebula => "Космическая туманность",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            LiveWallpaper::OviAurora => "Аква-фиолетовые ленты, туманность и боке",
            LiveWallpaper::SilkWaves => "Световые ленты и золотистое боке",
            LiveWallpaper::PolarAurora => "Полярные переливы и звёзды",
            LiveWallpaper::CosmicNebula => "Орбитальные кольца и звёзды",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperFit {
    Cover,
    Contain,
    Center,
}

impl Default for WallpaperFit {
    fn default() -> Self {
        Self::Cover
    }
}

impl WallpaperFit {
    pub const ALL: [WallpaperFit; 3] = [
        WallpaperFit::Cover,
        WallpaperFit::Contain,
        WallpaperFit::Center,
    ];

    pub fn as_key(self) -> &'static str {
        match self {
            WallpaperFit::Cover => "cover",
            WallpaperFit::Contain => "contain",
            WallpaperFit::Center => "center",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "contain" | "fit" => WallpaperFit::Contain,
            "center" | "none" => WallpaperFit::Center,
            _ => WallpaperFit::Cover,
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            WallpaperFit::Cover => "Заполнить",
            WallpaperFit::Contain => "По размеру",
            WallpaperFit::Center => "По центру",
        }
    }

    pub fn to_content_fit(self) -> ContentFit {
        match self {
            WallpaperFit::Cover => ContentFit::Cover,
            WallpaperFit::Contain => ContentFit::Contain,
            WallpaperFit::Center => ContentFit::None,
        }
    }
}

/// Quintic smootherstep (`6t⁵ - 15t⁴ + 10t³`) for C²-continuous cinematic morphing.
#[inline]
pub fn smootherstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    Color::from_rgba(
        lerp(a.r, b.r, t),
        lerp(a.g, b.g, t),
        lerp(a.b, b.b, t),
        lerp(a.a, b.a, t),
    )
}

#[inline]
fn with_alpha(c: Color, a: f32) -> Color {
    Color::from_rgba(c.r, c.g, c.b, a.clamp(0.0, 1.0))
}

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}

/// Deterministic pseudo-random number in `0.0..1.0` for stars & bokeh particles.
#[inline]
fn hash01(seed: u32) -> f32 {
    let mut x = seed.wrapping_mul(747796405).wrapping_add(2891336453);
    x = ((x >> ((x >> 28).wrapping_add(4))) ^ x).wrapping_mul(277803737);
    x = (x >> 22) ^ x;
    (x & 0x00FF_FFFF) as f32 / 16_777_216.0
}

/// Live animated vector wallpaper widget rendered on `iced::widget::canvas`.
#[derive(Debug, Clone, Copy)]
pub struct LiveWallpaperCanvas {
    pub kind: LiveWallpaper,
    pub time: f32,
    /// `0.0` = Desktop composition, `1.0` = Lock Screen transformed composition.
    pub lock_morph: f32,
    /// `0.0` = inactive; `0.0..=1.0` = expanding luminous unlock shockwave.
    pub unlock_pulse: f32,
    pub dark_mode: bool,
    pub accent: Color,
    /// Lightweight thumbnail mode for Settings preview cards.
    pub preview: bool,
}

impl LiveWallpaperCanvas {
    pub fn view<'a, Message: 'a>(self) -> Element<'a, Message> {
        canvas::Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

impl<Message> canvas::Program<Message> for LiveWallpaperCanvas {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;
        if w <= 2.0 || h <= 2.0 {
            return vec![frame.into_geometry()];
        }

        let m = smootherstep(self.lock_morph);
        let t = self.time;

        match self.kind {
            LiveWallpaper::OviAurora | LiveWallpaper::SilkWaves => {
                draw_silk_waves(&mut frame, w, h, t, m, self.dark_mode, self.preview);
            }
            LiveWallpaper::PolarAurora => {
                draw_polar_aurora(&mut frame, w, h, t, m, self.dark_mode, self.preview);
            }
            LiveWallpaper::CosmicNebula => {
                draw_cosmic_nebula(&mut frame, w, h, t, m, self.dark_mode, self.preview);
            }
        }

        // Subtle cinematic vignette at top/bottom edges for topbar, dock, and lock contrast
        draw_edge_vignette(&mut frame, w, h, m, self.dark_mode, self.preview);

        // Luminous expanding unlock ripple emanating from the avatar card center
        if !self.preview && self.unlock_pulse > 0.001 && self.unlock_pulse < 0.999 {
            draw_unlock_ripple(&mut frame, w, h, self.unlock_pulse, self.accent, self.dark_mode);
        }

        vec![frame.into_geometry()]
    }
}

/// Layered concentric translucent circles with fine Gaussian stepping producing a
/// seamless, zero-banding radial bloom in `tiny-skia`.
fn draw_soft_glow(frame: &mut Frame, center: Point, radius: f32, color: Color, rings: usize) {
    if radius <= 1.0 || color.a <= 0.002 {
        return;
    }
    // Use fine radial steps so individual circle boundaries stay below 1/255 visibility
    let n = (rings * 3).clamp(8, 22);
    let step_scale = 2.65 / (n as f32);
    for i in 0..n {
        let u = (i as f32 + 0.5) / (n as f32); // 0 = center, 1 = outer edge
        let r = radius * (0.10 + 0.90 * u);
        // Smooth bell-shaped derivative falloff: ultra-soft outer feather, rich core
        let falloff = (1.0 - u * u).powi(2);
        let ring_a = (color.a * falloff * step_scale).clamp(0.0, 0.22);
        if ring_a > 0.0015 {
            frame.fill(&Path::circle(center, r), with_alpha(color, ring_a));
        }
    }
}

/// Subtle top & bottom gradient scrims so white text in topbar/lock clock is always crisp.
fn draw_edge_vignette(frame: &mut Frame, w: f32, h: f32, m: f32, dark: bool, preview: bool) {
    if preview {
        return;
    }
    let edge_col = if dark {
        rgb(2, 5, 14)
    } else {
        lerp_color(rgb(20, 32, 64), rgb(8, 14, 32), m)
    };
    let top_a = if dark {
        lerp(0.28, 0.42, m)
    } else {
        lerp(0.06, 0.32, m)
    };
    let bot_a = if dark {
        lerp(0.32, 0.48, m)
    } else {
        lerp(0.08, 0.38, m)
    };

    let top_grad = gradient::Linear::new(Point::new(0.0, 0.0), Point::new(0.0, h * 0.24))
        .add_stop(0.0, with_alpha(edge_col, top_a))
        .add_stop(1.0, with_alpha(edge_col, 0.0));
    frame.fill_rectangle(Point::ORIGIN, Size::new(w, h * 0.24), top_grad);

    let bot_y = h * 0.72;
    let bot_grad = gradient::Linear::new(Point::new(0.0, bot_y), Point::new(0.0, h))
        .add_stop(0.0, with_alpha(edge_col, 0.0))
        .add_stop(1.0, with_alpha(edge_col, bot_a));
    frame.fill_rectangle(Point::new(0.0, bot_y), Size::new(w, h - bot_y), bot_grad);
}

/// Expanding translucent caustic wave + soft glow aura during Lock -> Desktop unlock.
fn draw_unlock_ripple(
    frame: &mut Frame,
    w: f32,
    h: f32,
    pulse: f32,
    accent: Color,
    dark: bool,
) {
    let e = smootherstep(pulse);
    let fade = (1.0 - e).powf(1.35);
    let cx = w * 0.5;
    let cy = h * 0.54;
    let max_r = w.hypot(h) * 0.52;
    let r = lerp(42.0, max_r, e);

    // Expanding soft aura behind the shockwave
    draw_soft_glow(
        frame,
        Point::new(cx, cy),
        lerp(90.0, max_r * 0.65, e),
        with_alpha(accent, fade * if dark { 0.26 } else { 0.18 }),
        5,
    );

    // Primary luminous outer ring + delicate trailing inner ring
    let outer = Path::circle(Point::new(cx, cy), r);
    frame.stroke(
        &outer,
        Stroke::default()
            .with_width(lerp(18.0, 4.0, e))
            .with_color(with_alpha(accent, fade * 0.28)),
    );
    frame.stroke(
        &outer,
        Stroke::default()
            .with_width(lerp(3.5, 1.0, e))
            .with_color(with_alpha(Color::WHITE, fade * 0.55)),
    );

    if r > 65.0 {
        let inner = Path::circle(Point::new(cx, cy), r * 0.82);
        frame.stroke(
            &inner,
            Stroke::default()
                .with_width(lerp(8.0, 1.5, e))
                .with_color(with_alpha(Color::WHITE, fade * 0.22)),
        );
    }
}

// ============================================================================
// 1. SILK WAVES (Flowing luminous silk ribbons + golden-sapphire bokeh)
// ============================================================================

fn draw_silk_waves(
    frame: &mut Frame,
    w: f32,
    h: f32,
    t: f32,
    m: f32,
    dark: bool,
    preview: bool,
) {
    // 1) Base deep midnight-sapphire sky (deepens dramatically on Lock Screen)
    let (c_tl, c_mid, c_br) = if dark {
        (
            lerp_color(rgb(4, 11, 30), rgb(3, 7, 22), m),
            lerp_color(rgb(11, 29, 76), rgb(8, 22, 62), m),
            lerp_color(rgb(5, 13, 36), rgb(3, 8, 24), m),
        )
    } else {
        (
            lerp_color(rgb(214, 230, 252), rgb(17, 36, 84), m * 0.82),
            lerp_color(rgb(234, 242, 255), rgb(26, 56, 122), m * 0.82),
            lerp_color(rgb(206, 222, 248), rgb(14, 28, 68), m * 0.82),
        )
    };

    let sway = (t * 0.18).sin() * 0.08;
    let bg = gradient::Linear::new(
        Point::new(w * (0.12 + sway), 0.0),
        Point::new(w * (0.88 - sway), h),
    )
    .add_stop(0.0, c_tl)
    .add_stop(0.48, c_mid)
    .add_stop(1.0, c_br);
    frame.fill_rectangle(Point::ORIGIN, Size::new(w, h), bg);

    // 2) Ambient volumetric blooms (shift inward into a central lock aura as m -> 1)
    let glow_rings = if preview { 4 } else { 6 };
    let blooms: [(f32, f32, f32, f32, Color); 4] = if dark {
        [
            (0.20, 0.30, 0.45, 0.42, with_alpha(rgb(30, 128, 255), 0.34)),
            (0.78, 0.26, 0.54, 0.36, with_alpha(rgb(99, 102, 241), 0.30)),
            (0.72, 0.74, 0.50, 0.62, with_alpha(rgb(14, 165, 233), 0.28)),
            (0.32, 0.68, 0.50, 0.52, with_alpha(rgb(245, 190, 90), lerp(0.14, 0.24, m))),
        ]
    } else {
        [
            (0.20, 0.30, 0.45, 0.42, with_alpha(rgb(56, 148, 255), 0.26)),
            (0.78, 0.26, 0.54, 0.36, with_alpha(rgb(129, 140, 248), 0.24)),
            (0.72, 0.74, 0.50, 0.62, with_alpha(rgb(56, 189, 248), 0.22)),
            (0.32, 0.68, 0.50, 0.52, with_alpha(rgb(251, 191, 36), lerp(0.14, 0.22, m))),
        ]
    };

    for (idx, (dx, dy, lx, ly, col)) in blooms.iter().enumerate() {
        let phase = t * (0.28 + idx as f32 * 0.07) + idx as f32 * 1.9;
        let bx = lerp(*dx, *lx, m) + phase.cos() * 0.055 * (1.0 - m * 0.4);
        let by = lerp(*dy, *ly, m) + (phase * 0.8).sin() * 0.045;
        let rad = w.min(h) * lerp(0.46, 0.36, m);
        draw_soft_glow(frame, Point::new(bx * w, by * h), rad, *col, glow_rings);
    }

    // 3) Six flowing PlayStation silk wave ribbons
    //    On Desktop (m=0): graceful horizontal sweeping silk curves.
    //    On Lock (m=1): curves arch and cradle around the center clock & user avatar!
    struct RibbonSpec {
        base_y: f32,
        lock_y_offset: f32,
        thickness: f32,
        speed: f32,
        freq: f32,
        amp: f32,
        phase: f32,
        col_dark: (Color, Color, Color),  // (fill_mid, fill_deep, rim)
        col_light: (Color, Color, Color),
    }

    let ribbons = [
        RibbonSpec {
            base_y: 0.34,
            lock_y_offset: -0.22,
            thickness: 0.22,
            speed: 0.42,
            freq: 2.35,
            amp: 0.095,
            phase: 0.2,
            col_dark: (rgb(37, 99, 235), rgb(15, 42, 118), rgb(125, 211, 252)),
            col_light: (rgb(59, 130, 246), rgb(96, 165, 250), rgb(255, 255, 255)),
        },
        RibbonSpec {
            base_y: 0.44,
            lock_y_offset: -0.11,
            thickness: 0.20,
            speed: -0.34,
            freq: 2.85,
            amp: 0.088,
            phase: 1.4,
            col_dark: (rgb(14, 165, 233), rgb(29, 78, 216), rgb(186, 230, 253)),
            col_light: (rgb(14, 165, 233), rgb(99, 102, 241), rgb(255, 255, 255)),
        },
        RibbonSpec {
            base_y: 0.52,
            lock_y_offset: 0.02,
            thickness: 0.17,
            speed: 0.50,
            freq: 3.10,
            amp: 0.075,
            phase: 2.7,
            col_dark: (rgb(99, 102, 241), rgb(49, 46, 129), rgb(199, 210, 254)),
            col_light: (rgb(129, 140, 248), rgb(56, 189, 248), rgb(255, 255, 255)),
        },
        RibbonSpec {
            base_y: 0.58,
            lock_y_offset: 0.11,
            thickness: 0.15,
            speed: -0.44,
            freq: 2.55,
            amp: 0.082,
            phase: 4.0,
            // Iconic PS5 warm champagne-gold silk filament!
            col_dark: (rgb(245, 190, 88), rgb(56, 120, 230), rgb(254, 240, 178)),
            col_light: (rgb(245, 180, 75), rgb(96, 165, 250), rgb(255, 248, 220)),
        },
        RibbonSpec {
            base_y: 0.66,
            lock_y_offset: 0.20,
            thickness: 0.19,
            speed: 0.31,
            freq: 2.20,
            amp: 0.090,
            phase: 5.1,
            col_dark: (rgb(56, 189, 248), rgb(30, 64, 175), rgb(165, 243, 252)),
            col_light: (rgb(56, 189, 248), rgb(59, 130, 246), rgb(255, 255, 255)),
        },
        RibbonSpec {
            base_y: 0.75,
            lock_y_offset: 0.28,
            thickness: 0.16,
            speed: -0.26,
            freq: 1.95,
            amp: 0.070,
            phase: 0.9,
            col_dark: (rgb(139, 92, 246), rgb(30, 27, 75), rgb(221, 214, 254)),
            col_light: (rgb(167, 139, 250), rgb(129, 140, 248), rgb(255, 255, 255)),
        },
    ];

    let steps = if preview { 18 } else { 34 };
    let mut upper_pts = Vec::with_capacity(steps + 1);
    let mut lower_pts = Vec::with_capacity(steps + 1);

    for (ri, r) in ribbons.iter().enumerate() {
        upper_pts.clear();
        lower_pts.clear();

        let (c_mid, c_deep, c_rim) = if dark {
            r.col_dark
        } else {
            (
                lerp_color(r.col_light.0, r.col_dark.0, m * 0.75),
                lerp_color(r.col_light.1, r.col_dark.1, m * 0.75),
                r.col_light.2,
            )
        };

        let mut min_y = h;
        let mut max_y = 0.0_f32;

        for s in 0..=steps {
            let u = s as f32 / steps as f32;
            let x = u * w;

            // Desktop PlayStation sweeping multi-harmonic silk wave
            let wave_desk = (u * r.freq * PI + t * r.speed + r.phase).sin() * r.amp
                + (u * (r.freq * 1.65) * PI - t * r.speed * 0.72 + r.phase * 1.3).cos()
                    * (r.amp * 0.42);
            let y_desk = r.base_y + wave_desk + (u - 0.5) * 0.08 * if ri % 2 == 0 { -1.0 } else { 1.0 };

            // Lock Screen transformed arch: ribbons gracefully part and bow symmetrically
            // around the Lock Screen card at (0.5, 0.54) like luminous PlayStation wings!
            let dx_c = (u - 0.5) * 2.0; // -1..1
            let bell = (-dx_c * dx_c * 2.4).exp();
            let arch_sign = if r.lock_y_offset < 0.0 { -1.0 } else { 1.0 };
            let wave_lock = (u * (r.freq * 1.2) * PI + t * r.speed * 1.15 + r.phase).sin()
                * (r.amp * 0.52);
            let y_lock = 0.54
                + r.lock_y_offset * (0.58 + 0.55 * bell)
                + arch_sign * bell * 0.14
                + wave_lock;

            let cy = lerp(y_desk, y_lock, m);

            // Organic ribbon twist (thickness pinches & swells along the silk fold!)
            let twist = 0.45
                + 0.55 * ((u * 2.4 * PI - t * r.speed * 0.85 + r.phase).sin() * 0.5 + 0.5);
            let half_thick = r.thickness * (0.48 + 0.52 * twist) * lerp(1.0, 0.82, m);

            let y_top = (cy - half_thick * 0.55) * h;
            let y_bot = (cy + half_thick * 0.72) * h;
            min_y = min_y.min(y_top);
            max_y = max_y.max(y_bot);

            upper_pts.push(Point::new(x, y_top));
            lower_pts.push(Point::new(x, y_bot));
        }

        // Filled translucent silk ribbon body
        let ribbon_path = Path::new(|b| {
            b.move_to(upper_pts[0]);
            for pt in upper_pts.iter().skip(1) {
                b.line_to(*pt);
            }
            for pt in lower_pts.iter().rev() {
                b.line_to(*pt);
            }
            b.close();
        });

        let fill_alpha = if dark {
            if ri == 3 { 0.22 } else { 0.25 }
        } else {
            if ri == 3 { 0.24 } else { 0.26 }
        };
        let ribbon_grad = gradient::Linear::new(
            Point::new(w * 0.5, min_y),
            Point::new(w * 0.5, max_y.max(min_y + 1.0)),
        )
        .add_stop(0.0, with_alpha(c_mid, 0.0))
        .add_stop(0.24, with_alpha(c_mid, fill_alpha * 0.65))
        .add_stop(0.48, with_alpha(c_mid, fill_alpha))
        .add_stop(0.78, with_alpha(c_deep, fill_alpha * 0.45))
        .add_stop(1.0, with_alpha(c_deep, 0.0));
        frame.fill(&ribbon_path, ribbon_grad);

        // Luminous caustic ridge highlight tracing the crest of the silk ribbon
        let ridge = Path::new(|b| {
            b.move_to(upper_pts[0]);
            for pt in upper_pts.iter().skip(1) {
                b.line_to(*pt);
            }
        });
        let rim_a = if ri == 3 { 0.52 } else { 0.34 };
        if !preview {
            frame.stroke(
                &ridge,
                Stroke::default()
                    .with_width(5.5)
                    .with_color(with_alpha(c_rim, rim_a * 0.26)),
            );
        }
        frame.stroke(
            &ridge,
            Stroke::default()
                .with_width(if preview { 1.0 } else { 1.45 })
                .with_color(with_alpha(c_rim, rim_a)),
        );
    }

    // 4) Lock Screen luminous silk halo arcs behind the avatar card (bloom smoothly as m -> 1)
    if m > 0.02 {
        let cx = w * 0.5;
        let cy = h * 0.56;
        let base_r = w.min(h) * lerp(0.55, 0.255, m);
        draw_soft_glow(
            frame,
            Point::new(cx, cy),
            base_r * 1.45,
            with_alpha(rgb(56, 189, 248), m * 0.26),
            if preview { 3 } else { 5 },
        );
        for ring_i in 0..2 {
            let r = base_r * (1.0 + ring_i as f32 * 0.22);
            let rot = t * (0.35 - ring_i as f32 * 0.55) + ring_i as f32 * 1.8;
            let arc_path = build_ellipse_arc(
                Point::new(cx, cy),
                r * 1.18,
                r * 0.88,
                rot,
                0.0,
                PI * 1.35,
                28,
            );
            let col = if ring_i == 0 {
                rgb(125, 211, 252)
            } else {
                rgb(253, 224, 130)
            };
            frame.stroke(
                &arc_path,
                Stroke::default()
                    .with_width(if preview { 1.5 } else { 4.5 })
                    .with_line_cap(LineCap::Round)
                    .with_color(with_alpha(col, m * 0.20)),
            );
            frame.stroke(
                &arc_path,
                Stroke::default()
                    .with_width(if preview { 0.8 } else { 1.4 })
                    .with_line_cap(LineCap::Round)
                    .with_color(with_alpha(col, m * 0.56)),
            );
        }
    }

    // 5) Iconic PlayStation 5 drifting bokeh stardust motes
    //    Desktop: drifting gently upward. Lock Screen: orbiting gracefully around the lock card!
    let count = if preview { 14 } else { 36 };
    for i in 0..count {
        let seed = (i as u32).wrapping_mul(17) + 101;
        let rx = hash01(seed);
        let ry = hash01(seed + 1);
        let speed = 0.014 + hash01(seed + 2) * 0.026;
        let size_f = hash01(seed + 3);
        let is_gold = hash01(seed + 4) > 0.52;

        // Desktop floating upward trajectory
        let dy_desk = (ry - t * speed).rem_euclid(1.0);
        let dx_desk = (rx + (t * 0.45 + rx * TAU).sin() * 0.024).clamp(0.02, 0.98);

        // Lock screen orbital halo trajectory around (0.5, 0.55)
        let angle = rx * TAU + t * (0.14 + speed * 3.8) * if i % 2 == 0 { 1.0 } else { -1.0 };
        let orbit_r = 0.16 + ry * 0.28;
        let dx_lock = 0.5 + angle.cos() * orbit_r * (h / w.max(1.0)) * 1.15;
        let dy_lock = 0.55 + angle.sin() * orbit_r * 0.86;

        let px = lerp(dx_desk, dx_lock, m) * w;
        let py = lerp(dy_desk, dy_lock, m) * h;

        let twinkle = 0.45 + 0.55 * (t * (1.2 + speed * 25.0) + seed as f32).sin().abs();
        let rad = (if preview { 1.4 } else { 2.0 } + size_f * if preview { 2.8 } else { 5.2 })
            * lerp(1.0, 1.15, m);

        let mote_col = if is_gold {
            rgb(253, 224, 130)
        } else {
            rgb(147, 220, 255)
        };

        // Soft multi-step photographic lens bokeh + luminous pearl core
        let p_center = Point::new(px, py);
        frame.fill(&Path::circle(p_center, rad * 2.8), with_alpha(mote_col, twinkle * 0.045));
        frame.fill(&Path::circle(p_center, rad * 1.9), with_alpha(mote_col, twinkle * 0.075));
        frame.fill(&Path::circle(p_center, rad * 1.15), with_alpha(mote_col, twinkle * 0.14));
        frame.fill(&Path::circle(p_center, rad * 0.52), with_alpha(Color::WHITE, twinkle * 0.72));
    }
}

// ============================================================================
// 2. POLAR AURORA (Liquid-glass northern curtains + starfield + cathedral arch)
// ============================================================================

fn draw_polar_aurora(
    frame: &mut Frame,
    w: f32,
    h: f32,
    t: f32,
    m: f32,
    dark: bool,
    preview: bool,
) {
    // 1) Arctic twilight / Sonoma silk base sky
    let (c_top, c_mid, c_bot) = if dark {
        (
            lerp_color(rgb(4, 10, 24), rgb(3, 8, 20), m),
            lerp_color(rgb(9, 25, 48), rgb(7, 21, 44), m),
            lerp_color(rgb(6, 15, 32), rgb(4, 10, 24), m),
        )
    } else {
        (
            lerp_color(rgb(218, 236, 250), rgb(14, 34, 62), m * 0.82),
            lerp_color(rgb(236, 244, 252), rgb(18, 48, 76), m * 0.82),
            lerp_color(rgb(245, 232, 238), rgb(12, 24, 48), m * 0.82),
        )
    };

    let bg = gradient::Linear::new(Point::new(0.0, 0.0), Point::new(w * 0.25, h))
        .add_stop(0.0, c_top)
        .add_stop(0.55, c_mid)
        .add_stop(1.0, c_bot);
    frame.fill_rectangle(Point::ORIGIN, Size::new(w, h), bg);

    // 2) Subtle starry sky (brightens gently on Lock Screen)
    let star_count = if preview { 18 } else { 48 };
    let star_vis = if dark {
        lerp(0.62, 0.92, m)
    } else {
        lerp(0.10, 0.72, m)
    };
    if star_vis > 0.05 {
        for i in 0..star_count {
            let s = (i as u32).wrapping_mul(31) + 409;
            let sx = hash01(s) * w;
            let sy = hash01(s + 1) * h * 0.72;
            let sz = 0.7 + hash01(s + 2) * if preview { 1.1 } else { 1.6 };
            let tw = 0.4 + 0.6 * (t * (0.9 + hash01(s + 3) * 1.8) + s as f32).sin().abs();
            let a = tw * star_vis * (0.35 + 0.65 * hash01(s + 4));
            let dot = Path::circle(Point::new(sx, sy), sz);
            frame.fill(&dot, with_alpha(Color::WHITE, a));

            // 4-point sparkle glint on hero stars during Lock Screen
            if !preview && i % 9 == 0 && m > 0.2 {
                let gl = sz * (3.2 + 2.0 * tw) * m;
                let h_line = Path::line(Point::new(sx - gl, sy), Point::new(sx + gl, sy));
                let v_line = Path::line(Point::new(sx, sy - gl), Point::new(sx, sy + gl));
                let glint_stroke = Stroke::default()
                    .with_width(0.9)
                    .with_color(with_alpha(rgb(209, 250, 229), a * 0.65));
                frame.stroke(&h_line, glint_stroke);
                frame.stroke(&v_line, glint_stroke);
            }
        }
    }

    // 3) Ambient aurora sky glow blooms
    let glow_rings = if preview { 3 } else { 5 };
    let aurora_blooms = [
        (0.24, 0.36, 0.50, 0.30, rgb(16, 185, 129), 0.30),
        (0.56, 0.28, 0.50, 0.42, rgb(34, 211, 238), 0.28),
        (0.80, 0.44, 0.50, 0.54, rgb(168, 85, 247), 0.26),
    ];
    for (i, (dx, dy, lx, ly, col, a)) in aurora_blooms.iter().enumerate() {
        let ph = t * (0.24 + i as f32 * 0.08) + i as f32 * 2.2;
        let cx = (lerp(*dx, *lx, m) + ph.sin() * 0.06) * w;
        let cy = (lerp(*dy, *ly, m) + ph.cos() * 0.04) * h;
        draw_soft_glow(
            frame,
            Point::new(cx, cy),
            w.min(h) * lerp(0.48, 0.40, m),
            with_alpha(*col, if dark { *a } else { *a * 0.78 }),
            glow_rings,
        );
    }

    // 4) Five flowing northern lights curtains
    //    Desktop (m=0): wide diagonal sweeping aurora ribbons across the horizon.
    //    Lock (m=1): dramatic polar zenith dome/crown arching directly behind the clock!
    struct AuroraCurtain {
        base_y: f32,
        curtain_h: f32,
        slope: f32,
        freq: f32,
        speed: f32,
        phase: f32,
        col_edge: Color,
        col_mid: Color,
        col_top: Color,
        alpha: f32,
    }

    let curtains = [
        AuroraCurtain {
            base_y: 0.48,
            curtain_h: 0.36,
            slope: -0.14,
            freq: 2.1,
            speed: 0.36,
            phase: 0.0,
            col_edge: rgb(52, 211, 153),  // vivid emerald
            col_mid: rgb(34, 211, 238),   // glacial cyan
            col_top: rgb(99, 102, 241),   // indigo crown
            alpha: 0.34,
        },
        AuroraCurtain {
            base_y: 0.56,
            curtain_h: 0.34,
            slope: -0.06,
            freq: 2.6,
            speed: -0.29,
            phase: 1.7,
            col_edge: rgb(34, 211, 238),  // turquoise
            col_mid: rgb(59, 130, 246),   // sapphire
            col_top: rgb(168, 85, 247),   // electric violet
            alpha: 0.30,
        },
        AuroraCurtain {
            base_y: 0.62,
            curtain_h: 0.32,
            slope: 0.10,
            freq: 3.0,
            speed: 0.42,
            phase: 3.1,
            col_edge: rgb(16, 185, 129),  // jade
            col_mid: rgb(139, 92, 246),   // orchid
            col_top: rgb(244, 114, 182),  // faint rose upper fringe
            alpha: 0.28,
        },
        AuroraCurtain {
            base_y: 0.40,
            curtain_h: 0.28,
            slope: 0.16,
            freq: 2.3,
            speed: -0.38,
            phase: 4.5,
            col_edge: rgb(125, 211, 252), // ice blue
            col_mid: rgb(52, 211, 153),   // mint
            col_top: rgb(129, 140, 248),  // periwinkle
            alpha: 0.26,
        },
        AuroraCurtain {
            base_y: 0.70,
            curtain_h: 0.24,
            slope: -0.10,
            freq: 1.9,
            speed: 0.25,
            phase: 5.7,
            col_edge: rgb(167, 139, 250), // violet silk
            col_mid: rgb(56, 189, 248),   // cyan silk
            col_top: rgb(236, 72, 153),   // rose
            alpha: 0.24,
        },
    ];

    let steps = if preview { 18 } else { 32 };
    let mut bot_pts = Vec::with_capacity(steps + 1);
    let mut top_pts = Vec::with_capacity(steps + 1);

    for (ci, c) in curtains.iter().enumerate() {
        bot_pts.clear();
        top_pts.clear();

        let mut min_y = h;
        let mut max_y = 0.0_f32;

        for s in 0..=steps {
            let u = s as f32 / steps as f32;
            let x = u * w;

            // Desktop sweeping diagonal aurora fold
            let fold_desk = (u * c.freq * PI + t * c.speed + c.phase).sin() * 0.075
                + (u * (c.freq * 1.8) * PI - t * c.speed * 0.65).cos() * 0.032;
            let y_desk = c.base_y + (u - 0.5) * c.slope + fold_desk;

            // Lock Screen zenith cathedral arch framing the clock at y=0.22..0.44
            let dx_c = (u - 0.5) * 2.0; // -1..1
            let arch = (1.0 - dx_c * dx_c).clamp(0.0, 1.0);
            let fold_lock = (u * (c.freq * 1.4) * PI + t * c.speed * 1.2 + c.phase).sin() * 0.045;
            let layer_y = 0.42 + (ci as f32 - 2.0) * 0.055;
            let y_lock = layer_y - arch * 0.19 + fold_lock;

            let by = lerp(y_desk, y_lock, m);
            let curtain_reach = c.curtain_h * (0.72 + 0.28 * (u * 3.5 + t * 0.4 + c.phase).sin().abs())
                * lerp(1.0, 1.15, m);
            let ty = by - curtain_reach;

            let py_bot = by * h;
            let py_top = ty * h;
            min_y = min_y.min(py_top);
            max_y = max_y.max(py_bot);

            bot_pts.push(Point::new(x, py_bot));
            top_pts.push(Point::new(x, py_top));
        }

        let sheet = Path::new(|b| {
            b.move_to(top_pts[0]);
            for pt in top_pts.iter().skip(1) {
                b.line_to(*pt);
            }
            for pt in bot_pts.iter().rev() {
                b.line_to(*pt);
            }
            b.close();
        });

        let a = if dark { c.alpha } else { c.alpha * 0.82 };
        let grad = gradient::Linear::new(
            Point::new(w * 0.5, min_y),
            Point::new(w * 0.5, max_y.max(min_y + 1.0)),
        )
        .add_stop(0.0, with_alpha(c.col_top, 0.0))
        .add_stop(0.32, with_alpha(c.col_top, a * 0.35))
        .add_stop(0.68, with_alpha(c.col_mid, a * 0.80))
        .add_stop(0.92, with_alpha(c.col_edge, a))
        .add_stop(1.0, with_alpha(c.col_edge, 0.0));
        frame.fill(&sheet, grad);

        // Luminous shimmering bottom edge of the aurora curtain
        let edge_curve = Path::new(|b| {
            b.move_to(bot_pts[0]);
            for pt in bot_pts.iter().skip(1) {
                b.line_to(*pt);
            }
        });
        if !preview {
            frame.stroke(
                &edge_curve,
                Stroke::default()
                    .with_width(6.0)
                    .with_color(with_alpha(c.col_edge, a * 0.40)),
            );
        }
        frame.stroke(
            &edge_curve,
            Stroke::default()
                .with_width(if preview { 1.0 } else { 1.6 })
                .with_color(with_alpha(c.col_edge, (a * 1.45).min(0.68))),
        );
    }

    // 5) Lock Screen soft organic aurora light shafts rising behind the clock & card
    //    (feathered elliptical/ribbon glows — zero hard rectangular borders!)
    if !preview && m > 0.03 {
        let pillar_count = 6usize;
        for i in 0..pillar_count {
            let frac = (i as f32 / (pillar_count - 1) as f32) * 2.0 - 1.0; // -1..1
            let sway = (t * 0.55 + i as f32 * 1.2).sin() * 0.025;
            let px = w * (0.5 + frac * 0.28 + sway);
            let py = h * (0.34 + frac.abs() * 0.06);
            let pcol = if i % 2 == 0 {
                rgb(52, 211, 153)
            } else {
                rgb(56, 189, 248)
            };
            let shimmer = 0.58 + 0.42 * (t * 0.9 + i as f32 * 1.3).sin().abs();
            // Soft elongated vertical bloom cluster (feathered seamlessly on all 4 sides)
            let shaft_r = w.min(h) * (0.14 + 0.04 * (1.0 - frac.abs()));
            draw_soft_glow(
                frame,
                Point::new(px, py - h * 0.06),
                shaft_r,
                with_alpha(pcol, m * shimmer * 0.14),
                5,
            );
            draw_soft_glow(
                frame,
                Point::new(px + sway * w * 0.4, py + h * 0.07),
                shaft_r * 1.12,
                with_alpha(pcol, m * shimmer * 0.11),
                5,
            );
        }
    }

    // 6) Seamless vertical-fading liquid-glass horizon mist (zero horizontal seam)
    if !preview {
        let refl_y = h * 0.68;
        let refl_a = lerp(0.16, 0.08, m);
        let refl_grad = gradient::Linear::new(Point::new(w * 0.5, refl_y), Point::new(w * 0.5, h))
            .add_stop(0.0, with_alpha(rgb(34, 211, 238), 0.0))
            .add_stop(0.48, with_alpha(rgb(34, 211, 238), refl_a * 0.65))
            .add_stop(0.82, with_alpha(rgb(99, 102, 241), refl_a))
            .add_stop(1.0, with_alpha(rgb(16, 185, 129), refl_a * 0.55));
        frame.fill_rectangle(Point::new(0.0, refl_y), Size::new(w, h - refl_y), refl_grad);
    }
}

// ============================================================================
// 3. COSMIC NEBULA (Swirling nebula + 3D orbital rings + planetary lock portal)
// ============================================================================

fn draw_cosmic_nebula(
    frame: &mut Frame,
    w: f32,
    h: f32,
    t: f32,
    m: f32,
    dark: bool,
    preview: bool,
) {
    // 1) Deep velvet cosmos (or opalescent twilight dawn in Light mode)
    let (c0, c1, c2) = if dark {
        (
            lerp_color(rgb(5, 6, 18), rgb(3, 4, 14), m),
            lerp_color(rgb(18, 12, 42), rgb(14, 9, 36), m),
            lerp_color(rgb(7, 15, 34), rgb(5, 9, 24), m),
        )
    } else {
        (
            lerp_color(rgb(228, 232, 252), rgb(18, 13, 44), m * 0.85),
            lerp_color(rgb(245, 228, 248), rgb(28, 18, 58), m * 0.85),
            lerp_color(rgb(218, 240, 252), rgb(12, 20, 46), m * 0.85),
        )
    };
    let bg = gradient::Linear::new(Point::new(0.0, 0.0), Point::new(w, h))
        .add_stop(0.0, c0)
        .add_stop(0.52, c1)
        .add_stop(1.0, c2);
    frame.fill_rectangle(Point::ORIGIN, Size::new(w, h), bg);

    // 2) Multi-depth parallax twinkling starfield + periodic shooting stars
    let stars = if preview { 22 } else { 58 };
    let star_alpha_scale = if dark { 1.0 } else { lerp(0.18, 0.85, m) };
    for i in 0..stars {
        let s = (i as u32).wrapping_mul(43) + 777;
        let bx = hash01(s);
        let by = hash01(s + 1);
        let depth = 0.25 + hash01(s + 2) * 0.75;
        let drift_x = (bx + t * 0.0025 * depth).rem_euclid(1.0);
        let drift_y = (by - t * 0.0012 * depth).rem_euclid(1.0);
        let tw = 0.35 + 0.65 * (t * (0.8 + depth * 2.2) + s as f32).sin().abs();

        let px = drift_x * w;
        let py = drift_y * h;
        let r = (0.65 + depth * if preview { 0.9 } else { 1.45 }) * lerp(1.0, 1.15, m);
        let scol = match i % 5 {
            0 => rgb(196, 181, 253),
            1 => rgb(165, 243, 252),
            2 => rgb(253, 230, 138),
            _ => Color::WHITE,
        };
        frame.fill(
            &Path::circle(Point::new(px, py), r),
            with_alpha(scol, tw * star_alpha_scale * (0.35 + 0.65 * depth)),
        );
    }

    // Periodic delicate shooting star streak across upper space
    if !preview {
        let cycle = (t * 0.22).rem_euclid(1.0);
        if cycle < 0.22 {
            let p = cycle / 0.22;
            let fade = (p * PI).sin();
            let sx = lerp(w * 0.14, w * 0.42, p);
            let sy = lerp(h * 0.10, h * 0.28, p);
            let tail = 76.0 * fade;
            let streak = Path::line(Point::new(sx - tail, sy - tail * 0.58), Point::new(sx, sy));
            let sg = gradient::Linear::new(
                Point::new(sx - tail, sy - tail * 0.58),
                Point::new(sx, sy),
            )
            .add_stop(0.0, with_alpha(rgb(186, 230, 253), 0.0))
            .add_stop(1.0, with_alpha(Color::WHITE, fade * 0.72));
            frame.stroke(&streak, Stroke::default().with_width(1.6).with_color(with_alpha(Color::WHITE, fade * 0.35)));
            frame.stroke(
                &streak,
                Stroke {
                    style: canvas::Gradient::Linear(sg).into(),
                    width: 2.2,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                },
            );
        }
    }

    // 3) Swirling nebula gas clouds (gather into a luminous eclipse corona when locked!)
    let cx = lerp(w * 0.56, w * 0.50, m);
    let cy = lerp(h * 0.50, h * 0.55, m);
    let min_dim = w.min(h);

    let nebula_clouds = [
        (-0.24, -0.14, -0.09, -0.06, rgb(124, 58, 237), 0.36, 0.48), // cosmic violet
        (0.22, -0.12, 0.10, -0.04, rgb(236, 72, 153), 0.30, 0.44),   // magenta-rose
        (0.14, 0.20, 0.05, 0.08, rgb(6, 182, 212), 0.32, 0.42),      // electric cyan
        (-0.16, 0.18, -0.06, 0.07, rgb(245, 158, 11), 0.22, 0.34),   // solar amber gold
    ];
    let rings = if preview { 4 } else { 6 };
    for (i, (dx, dy, lx, ly, col, a, r_scale)) in nebula_clouds.iter().enumerate() {
        let ang = t * (0.16 + i as f32 * 0.04) * if i % 2 == 0 { 1.0 } else { -1.0 };
        let ox = lerp(*dx, *lx, m) + ang.cos() * 0.035;
        let oy = lerp(*dy, *ly, m) + ang.sin() * 0.030;
        let rad = min_dim * (*r_scale) * lerp(1.0, 0.84, m);
        draw_soft_glow(
            frame,
            Point::new(cx + ox * w, cy + oy * h),
            rad,
            with_alpha(*col, if dark { *a } else { *a * 0.72 }),
            rings,
        );
    }

    // Central eclipse core glow (intensifies softly on Lock Screen behind the avatar)
    draw_soft_glow(
        frame,
        Point::new(cx, cy),
        min_dim * lerp(0.24, 0.32, m),
        with_alpha(rgb(167, 139, 250), lerp(0.20, 0.36, m)),
        rings,
    );

    // 4) Four 3D-tilted rotating orbital energy rings
    //    Desktop (m=0): panoramic tilted galactic plane (tilt = -24°, wide ellipses).
    //    Lock (m=1): un-tilts cleanly to 0° & rounds into a centered planetary eclipse portal!
    let tilt = lerp(-0.42, 0.0, m);
    let aspect_y = lerp(0.36, 0.92, m);

    let ring_specs: [(f32, f32, Color, f32); 4] = [
        (0.24, 0.24, rgb(56, 189, 248), 0.56),
        (0.33, -0.18, rgb(192, 132, 252), 0.48),
        (0.43, 0.13, rgb(244, 114, 182), 0.40),
        (0.54, -0.09, rgb(251, 191, 36), 0.32),
    ];

    let segs = if preview { 36 } else { 72 };
    for (ri, (r_frac, speed, col, base_a)) in ring_specs.iter().enumerate() {
        let rx = min_dim * (*r_frac) * lerp(1.38, 0.96, m);
        let ry = rx * (aspect_y + (ri as f32) * 0.035 * (1.0 - m));
        let ring_tilt = tilt + (ri as f32 - 1.5) * 0.07 * (1.0 - m);
        let phase = t * (*speed) + ri as f32 * 1.5;

        // Complete subtle orbital track
        let full_ring = build_ellipse_arc(Point::new(cx, cy), rx, ry, ring_tilt, 0.0, TAU, segs);
        frame.stroke(
            &full_ring,
            Stroke::default()
                .with_width(if preview { 1.0 } else { 1.25 })
                .with_color(with_alpha(*col, base_a * 0.30)),
        );

        // Luminous moving energy comet arc gliding along the orbital ring
        let arc_span = PI * (0.62 + 0.18 * (ri as f32 % 2.0));
        let bright_arc = build_ellipse_arc(
            Point::new(cx, cy),
            rx,
            ry,
            ring_tilt,
            phase,
            arc_span,
            segs / 2,
        );
        if !preview {
            frame.stroke(
                &bright_arc,
                Stroke::default()
                    .with_width(6.5)
                    .with_line_cap(LineCap::Round)
                    .with_color(with_alpha(*col, base_a * 0.26)),
            );
        }
        frame.stroke(
            &bright_arc,
            Stroke::default()
                .with_width(if preview { 1.2 } else { 2.0 })
                .with_line_cap(LineCap::Round)
                .with_color(with_alpha(*col, (base_a * 1.25).min(0.88))),
        );

        // Bright orbiting satellite star-node at the leading tip of the energy arc
        let tip_angle = phase + arc_span;
        let tip = ellipse_point(Point::new(cx, cy), rx, ry, ring_tilt, tip_angle);
        let node_r = if preview { 1.8 } else { 3.0 };
        frame.fill(
            &Path::circle(tip, node_r * 2.8),
            with_alpha(*col, base_a * 0.42),
        );
        frame.fill(
            &Path::circle(tip, node_r),
            with_alpha(Color::WHITE, 0.90),
        );
    }
}

#[inline]
fn ellipse_point(center: Point, rx: f32, ry: f32, tilt: f32, angle: f32) -> Point {
    let lx = angle.cos() * rx;
    let ly = angle.sin() * ry;
    let ct = tilt.cos();
    let st = tilt.sin();
    Point::new(
        center.x + lx * ct - ly * st,
        center.y + lx * st + ly * ct,
    )
}

fn build_ellipse_arc(
    center: Point,
    rx: f32,
    ry: f32,
    tilt: f32,
    start_angle: f32,
    sweep: f32,
    segments: usize,
) -> Path {
    let segs = segments.max(6);
    Path::new(|b| {
        let p0 = ellipse_point(center, rx, ry, tilt, start_angle);
        b.move_to(p0);
        for i in 1..=segs {
            let a = start_angle + sweep * (i as f32 / segs as f32);
            b.line_to(ellipse_point(center, rx, ry, tilt, a));
        }
        if (sweep - TAU).abs() < 0.001 {
            b.close();
        }
    })
}

// ============================================================================
// 0. OVI AURORA — Faithful Rust Port of OVI-Shell `aurora.frag` Pixel Shader
//    + Lock Screen Arch/Halo Morph + Monotonic Phase + Burst Shockwave!
// ============================================================================

/// Renders a single frame of the signature OVI-Shell animated shader (`aurora.frag`)
/// into an RGBA `image::Handle`, smoothly upscaled by `iced::widget::image` with
/// `FilterMethod::Linear`.
///
/// - Exact OVI palette (`#0B1230` deep indigo, `#2FD3FF` aqua, `#7B5CFF` violet) in Dark mode
///   and luminous porcelain-aqua-violet in Light mode (deepening cleanly on Lock Screen).
/// - Exact C² quintic Perlin FBM nebula, 3 FBM-warped Gaussian-core + exponential-halo ribbons,
///   14 drifting twinkling bokeh fireflies, radial `burst` shockwave, vignette, and IGN dither.
/// - Lock morph (`lock_morph: 0.0..=1.0`): ribbons arch symmetrically around the Lock Screen
///   clock & user card, a soft aqua-violet aura blooms behind the avatar, and the 14 bokeh
///   fireflies smoothly transition into a gentle orbital swirl around the lock card!
pub fn render_ovi_aurora_rgba(
    w: u32,
    h: u32,
    time: f32,
    phase: f32,
    lock_morph: f32,
    burst: f32,
    energy: f32,
    dark_mode: bool,
) -> Vec<u8> {
    let wf = w.max(2) as f32;
    let hf = h.max(2) as f32;
    let aspect = wf / hf;
    let m = smootherstep(lock_morph);
    let t = time * 0.22 + phase;

    // Exact OVI-Shell Theme.qml colors (#0b1230, #2fd3ff, #7b5cff)
    let deep_dark = [11.0 / 255.0_f32, 18.0 / 255.0, 48.0 / 255.0];
    let col_a_dark = [47.0 / 255.0_f32, 211.0 / 255.0, 1.0];
    let col_b_dark = [123.0 / 255.0_f32, 92.0 / 255.0, 1.0];

    let (color_deep, color_a, color_b, light_blend) = if dark_mode {
        (deep_dark, col_a_dark, col_b_dark, 0.0_f32)
    } else {
        // Light mode: crisp pearlescent sky-aqua-violet that deepens smoothly on Lock Screen
        let lm = m * 0.86;
        (
            [
                lerp(0.84, deep_dark[0], lm),
                lerp(0.89, deep_dark[1], lm),
                lerp(0.97, deep_dark[2], lm),
            ],
            [
                lerp(0.10, col_a_dark[0], lm),
                lerp(0.68, col_a_dark[1], lm),
                lerp(0.98, col_a_dark[2], lm),
            ],
            [
                lerp(0.48, col_b_dark[0], lm),
                lerp(0.36, col_b_dark[1], lm),
                lerp(0.96, col_b_dark[2], lm),
            ],
            1.0 - lm,
        )
    };

    // 1) Low-frequency FBM nebula precomputed at quarter resolution and bilinearly sampled
    //    (16x faster while visually identical to per-pixel 5-octave FBM fog!)
    let nw = (w / 4).max(16) as usize;
    let nh = (h / 4).max(12) as usize;
    let mut neb_grid = vec![0.0_f32; nw * nh];
    for ny in 0..nh {
        let v = ny as f32 / (nh - 1).max(1) as f32;
        let py = v * 1.4 - t * 0.04;
        for nx in 0..nw {
            let u = nx as f32 / (nw - 1).max(1) as f32;
            let px = u * aspect * 1.4 + t * 0.06;
            neb_grid[ny * nw + nx] = ovi_fbm4(px, py);
        }
    }

    // 2) Precompute the 3 OVI ribbons across columns `x in 0..w`
    //    (each ribbon's curve y(x) and travelling flow(x) depend only on x -> 200x faster!)
    struct OviRibbon {
        freq: f32,
        amp: f32,
        rphase: f32,
        y0: f32,
        width: f32,
        t_mul: f32,
        lock_y_off: f32,
    }
    let specs = [
        OviRibbon { freq: 1.35, amp: 0.11, rphase: 0.0, y0: 0.58, width: 0.060, t_mul: 1.00, lock_y_off: -0.18 },
        OviRibbon { freq: 1.90, amp: 0.07, rphase: 2.1, y0: 0.66, width: 0.040, t_mul: 0.80, lock_y_off: 0.17 },
        OviRibbon { freq: 1.10, amp: 0.14, rphase: 4.0, y0: 0.52, width: 0.090, t_mul: 1.25, lock_y_off: -0.02 },
    ];
    let wu = w as usize;
    let mut ry = [vec![0.0_f32; wu], vec![0.0_f32; wu], vec![0.0_f32; wu]];
    let mut rflow = [vec![0.0_f32; wu], vec![0.0_f32; wu], vec![0.0_f32; wu]];

    for (ri, sp) in specs.iter().enumerate() {
        let rt = t * sp.t_mul;
        for x in 0..wu {
            let u = (x as f32 + 0.5) / wf;
            let px = u * aspect;
            let n = ovi_fbm4(px * 1.6 + rt * 0.15, sp.rphase);
            let y_desk = sp.y0 + sp.amp * (px * sp.freq + rt + sp.rphase).sin() + 0.08 * (n - 0.5);

            // Lock Screen morph: ribbons arch gracefully around centered lock card (0.5, 0.54)
            let dx_c = (u - 0.5) * 2.0;
            let bell = (-dx_c * dx_c * 2.4).exp();
            let arch_sign = if sp.lock_y_off < 0.0 { -1.0 } else { 1.0 };
            let y_lock = 0.54
                + sp.lock_y_off * (0.62 + 0.52 * bell)
                + arch_sign * bell * 0.10
                + (sp.amp * 0.55) * (px * sp.freq * 1.15 + rt * 1.1 + sp.rphase).sin()
                + 0.05 * (n - 0.5);

            ry[ri][x] = lerp(y_desk, y_lock, m);
            rflow[ri][x] = 0.55 + 0.45 * (px * 2.3 - rt * 1.7 + sp.rphase * 3.0).sin();
        }
    }

    // 3) Precompute the 14 signature OVI floating bokeh fireflies
    //    (smoothly swirl into a luminous orbit around the lock card when locked!)
    struct Firefly {
        cx: f32,
        cy: f32,
        r: f32,
        r_inner: f32,
        col: [f32; 3],
        amp: f32,
    }
    let mut flies = Vec::with_capacity(14);
    for i in 0..14 {
        let fi = (i + 1) as f32;
        let hx = ovi_hash(fi, 1.7);
        let hy = ovi_hash(fi, 9.2);
        let speed = 0.015 + 0.02 * ovi_hash(fi, 3.3);

        // Desktop: gentle upward drift
        let dx_desk = hx * aspect;
        let dy_desk = (hy - t * speed).rem_euclid(1.0);

        // Lock Screen: serene orbital halo around (0.5 * aspect, 0.55)
        let ang = hx * TAU + t * (0.35 + speed * 9.0) * if i % 2 == 0 { 1.0 } else { -1.0 };
        let orbit_r = 0.22 + hy * 0.26;
        let dx_lock = 0.5 * aspect + ang.cos() * orbit_r * 1.12;
        let dy_lock = 0.55 + ang.sin() * orbit_r * 0.82;

        let cx = lerp(dx_desk, dx_lock, m);
        let cy = lerp(dy_desk, dy_lock, m);
        let r = (0.006 + 0.022 * ovi_hash(fi, 5.1)) * lerp(1.0, 1.12, m);
        let tw = 0.5 + 0.5 * (time * (0.6 + ovi_hash(fi, 2.4)) + fi).sin();
        let mix_c = ovi_hash(fi, 7.7);
        let col = [
            lerp(color_a[0], color_b[0], mix_c),
            lerp(color_a[1], color_b[1], mix_c),
            lerp(color_a[2], color_b[2], mix_c),
        ];
        flies.push(Firefly {
            cx,
            cy,
            r,
            r_inner: r * 0.2,
            col,
            amp: 0.18 * tw * lerp(1.0, 1.25, m),
        });
    }

    let ribbon_gain = 0.55 + 0.45 * energy;
    let neb_gain = 0.22 + 0.12 * energy;
    let ab_mid = [
        lerp(color_a[0], color_b[0], 0.6),
        lerp(color_a[1], color_b[1], 0.6),
        lerp(color_a[2], color_b[2], 0.6),
    ];

    let has_burst = burst > 0.001 && burst < 0.999;
    let burst_flash = if has_burst {
        (1.0 - ovi_smoothstep(0.0, 0.6, burst)) * ovi_smoothstep(0.0, 0.15, burst) * 0.35
    } else {
        0.0
    };
    let burst_ring_col = [
        lerp(color_b[0], 1.0, 0.5),
        lerp(color_b[1], 1.0, 0.5),
        lerp(color_b[2], 1.0, 0.5),
    ];

    // 4) Full-frame pixel shader evaluation
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let inv_w0 = 1.0 / (specs[0].width * 0.18);
    let inv_h0 = 1.0 / specs[0].width;
    let inv_w1 = 1.0 / (specs[1].width * 0.18);
    let inv_h1 = 1.0 / specs[1].width;
    let inv_w2 = 1.0 / (specs[2].width * 0.18);
    let inv_h2 = 1.0 / specs[2].width;

    for y in 0..h as usize {
        let v = (y as f32 + 0.5) / hf;
        let nfy = v * (nh - 1) as f32;
        let ny0 = (nfy.floor() as usize).min(nh - 1);
        let ny1 = (ny0 + 1).min(nh - 1);
        let fy = nfy - ny0 as f32;

        // Vertical deep gradient
        let base_r = lerp(color_deep[0] * 1.25, color_deep[0] * 0.55, v);
        let base_g = lerp(color_deep[1] * 1.25, color_deep[1] * 0.55, v);
        let base_b = lerp(color_deep[2] * 1.25, color_deep[2] * 0.55, v);

        let dv_center = (v - 0.5) * 1.1;
        let row_off = y * wu * 4;

        for x in 0..wu {
            let u = (x as f32 + 0.5) / wf;
            let px = u * aspect;

            // Bilinear sample from quarter-res FBM nebula
            let nfx = u * (nw - 1) as f32;
            let nx0 = (nfx.floor() as usize).min(nw - 1);
            let nx1 = (nx0 + 1).min(nw - 1);
            let fx = nfx - nx0 as f32;
            let n00 = neb_grid[ny0 * nw + nx0];
            let n10 = neb_grid[ny0 * nw + nx1];
            let n01 = neb_grid[ny1 * nw + nx0];
            let n11 = neb_grid[ny1 * nw + nx1];
            let neb = lerp(lerp(n00, n10, fx), lerp(n01, n11, fx), fy);
            let neb_w = neb * neb * neb_gain;

            let mut cr = base_r + lerp(color_a[0], color_b[0], neb) * neb_w;
            let mut cg = base_g + lerp(color_a[1], color_b[1], neb) * neb_w;
            let mut cb = base_b + lerp(color_a[2], color_b[2], neb) * neb_w;

            // Three OVI luminous Gaussian-core + exponential-halo ribbons (fast exp approximation)
            let d0 = (v - ry[0][x]).abs();
            let w0 = if d0 < 0.42 {
                let cd0 = d0 * inv_w0;
                (fast_exp_neg(cd0 * cd0) + fast_exp_neg(d0 * inv_h0) * 0.35)
                    * rflow[0][x]
                    * (0.75 * ribbon_gain)
            } else {
                0.0
            };

            let d1 = (v - ry[1][x]).abs();
            let w1 = if d1 < 0.42 {
                let cd1 = d1 * inv_w1;
                (fast_exp_neg(cd1 * cd1) + fast_exp_neg(d1 * inv_h1) * 0.35)
                    * rflow[1][x]
                    * (0.55 * ribbon_gain)
            } else {
                0.0
            };

            let d2 = (v - ry[2][x]).abs();
            let w2 = if d2 < 0.42 {
                let cd2 = d2 * inv_w2;
                (fast_exp_neg(cd2 * cd2) + fast_exp_neg(d2 * inv_h2) * 0.35)
                    * rflow[2][x]
                    * (0.45 * ribbon_gain)
            } else {
                0.0
            };

            if light_blend > 0.5 {
                // Soft subtractive/pastel blending in Light Desktop mode so ribbons stay vivid
                cr = cr - color_a[0] * w0 * 0.18 + ab_mid[0] * w1 * 0.22 + color_b[0] * w2 * 0.20;
                cg = cg + color_a[1] * w0 * 0.16 - ab_mid[1] * w1 * 0.12 - color_b[1] * w2 * 0.18;
                cb = cb + color_a[2] * w0 * 0.18 + ab_mid[2] * w1 * 0.16 + color_b[2] * w2 * 0.18;
            } else {
                cr += color_a[0] * w0 + ab_mid[0] * w1 + color_b[0] * w2;
                cg += color_a[1] * w0 + ab_mid[1] * w1 + color_b[1] * w2;
                cb += color_a[2] * w0 + ab_mid[2] * w1 + color_b[2] * w2;
            }

            // Lock Screen luminous aqua-violet portal ring framing the lock avatar card
            if m > 0.01 {
                let ldx = px - 0.5 * aspect;
                let ldy = v - 0.55;
                let ld = (ldx * ldx + ldy * ldy).sqrt();
                let ring_r = lerp(0.46, 0.255, m);
                let rd = (ld - ring_r).abs();
                let halo_core = (-(rd / 0.012).powi(2)).exp() * 0.55 + (-rd / 0.055).exp() * 0.22;
                let ang = ldy.atan2(ldx);
                let shimmer = 0.55 + 0.45 * (ang * 2.0 - t * 2.4).sin();
                let aura = (-ld * ld / 0.12).exp() * 0.20;
                let h_mix = 0.5 + 0.5 * (ang + t * 1.4).cos();
                let hc_r = lerp(color_a[0], color_b[0], h_mix);
                let hc_g = lerp(color_a[1], color_b[1], h_mix);
                let hc_b = lerp(color_a[2], color_b[2], h_mix);
                let h_str = (halo_core * shimmer * 0.52 + aura) * m;
                cr += hc_r * h_str;
                cg += hc_g * h_str;
                cb += hc_b * h_str;
            }

            // 14 floating OVI bokeh fireflies
            for fly in &flies {
                let fdx = px - fly.cx;
                if fdx.abs() >= fly.r {
                    continue;
                }
                let fdy = v - fly.cy;
                if fdy.abs() >= fly.r {
                    continue;
                }
                let d2_f = fdx * fdx + fdy * fdy;
                if d2_f < fly.r * fly.r {
                    let d_f = d2_f.sqrt();
                    let s = ovi_smoothstep(fly.r, fly.r_inner, d_f) * fly.amp;
                    cr += fly.col[0] * s;
                    cg += fly.col[1] * s;
                    cb += fly.col[2] * s;
                }
            }

            // Authentic OVI `burst` expanding shockwave light ring & central flash
            if has_burst {
                let bdx = px - 0.5 * aspect;
                let bdy = v - 0.5;
                let bd = (bdx * bdx + bdy * bdy).sqrt();
                let brd = (bd - burst * 1.4) / 0.09;
                let ring = (-brd * brd).exp() * (1.0 - burst) * 1.6;
                cr += burst_ring_col[0] * ring + color_a[0] * burst_flash;
                cg += burst_ring_col[1] * ring + color_a[1] * burst_flash;
                cb += burst_ring_col[2] * ring + color_a[2] * burst_flash;
            }

            // Radial vignette (softened in Light desktop mode, full cinematic contrast on Dark/Lock)
            let du_center = (u - 0.5) * aspect * 0.9;
            let vig_d = (du_center * du_center + dv_center * dv_center).sqrt();
            let vig = ovi_smoothstep(1.25, 0.35, vig_d);
            let vig_min = lerp(0.55, 0.86, light_blend);
            let vig_mul = lerp(vig_min, 1.0, vig);
            cr *= vig_mul;
            cg *= vig_mul;
            cb *= vig_mul;

            // Triangular Interleaved Gradient Noise dither (zero 8-bit banding, bitmask fast-path)
            let dn1 = ovi_ign_int(x, y);
            let dn2 = ovi_ign_int(x + 17, y + 41);
            let dither = (dn1 + dn2 - 1.0) * (1.0 / 255.0);

            let idx = row_off + x * 4;
            pixels[idx] = ((cr + dither).clamp(0.0, 1.0) * 255.0) as u8;
            pixels[idx + 1] = ((cg + dither).clamp(0.0, 1.0) * 255.0) as u8;
            pixels[idx + 2] = ((cb + dither).clamp(0.0, 1.0) * 255.0) as u8;
            pixels[idx + 3] = 255;
        }
    }

    pixels
}

pub fn render_ovi_aurora_handle(
    w: u32,
    h: u32,
    time: f32,
    phase: f32,
    lock_morph: f32,
    burst: f32,
    energy: f32,
    dark_mode: bool,
) -> image::Handle {
    let pixels = render_ovi_aurora_rgba(w, h, time, phase, lock_morph, burst, energy, dark_mode);
    image::Handle::from_rgba(w, h, pixels)
}

/// Renders OVI Aurora at `(src_w, src_h)` and bilinearly upscales it ONCE in pure integer
/// fixed-point to exact screen `(dst_w, dst_h)`. Lets `tiny-skia` blit the static desktop
/// backdrop at 1:1 (`FilterMethod::Nearest`) with zero per-frame resampling overhead!
pub fn render_ovi_aurora_prescaled_handle(
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    time: f32,
    phase: f32,
    lock_morph: f32,
    burst: f32,
    energy: f32,
    dark_mode: bool,
) -> image::Handle {
    let dw = dst_w.clamp(320, 3840);
    let dh = dst_h.clamp(240, 2160);
    let src = render_ovi_aurora_rgba(src_w, src_h, time, phase, lock_morph, burst, energy, dark_mode);
    if dw == src_w && dh == src_h {
        return image::Handle::from_rgba(src_w, src_h, src);
    }
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dwu = dw as usize;
    let dhu = dh as usize;
    let mut dst = vec![0u8; dwu * dhu * 4];

    // Precompute X lookup table (src x0, x1, and 8-bit fixed-point weight fx)
    let mut x_lut: Vec<(usize, usize, u32)> = Vec::with_capacity(dwu);
    let x_scale = ((sw.saturating_sub(1)) as f64) / ((dwu.saturating_sub(1)).max(1) as f64);
    for x in 0..dwu {
        let sx = x as f64 * x_scale;
        let x0 = (sx.floor() as usize).min(sw - 1);
        let x1 = (x0 + 1).min(sw - 1);
        let fx = ((sx - x0 as f64) * 256.0) as u32;
        x_lut.push((x0 * 4, x1 * 4, fx));
    }

    let y_scale = ((sh.saturating_sub(1)) as f64) / ((dhu.saturating_sub(1)).max(1) as f64);
    for y in 0..dhu {
        let sy = y as f64 * y_scale;
        let y0 = (sy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let fy = ((sy - y0 as f64) * 256.0) as u32;
        let ify = 256 - fy;

        let row0 = &src[y0 * sw * 4..(y0 + 1) * sw * 4];
        let row1 = &src[y1 * sw * 4..(y1 + 1) * sw * 4];
        let out_row = &mut dst[y * dwu * 4..(y + 1) * dwu * 4];

        for (x, &(o0, o1, fx)) in x_lut.iter().enumerate() {
            let ifx = 256 - fx;
            let w00 = ifx * ify;
            let w10 = fx * ify;
            let w01 = ifx * fy;
            let w11 = fx * fy;

            let r = (row0[o0] as u32 * w00
                + row0[o1] as u32 * w10
                + row1[o0] as u32 * w01
                + row1[o1] as u32 * w11)
                >> 16;
            let g = (row0[o0 + 1] as u32 * w00
                + row0[o1 + 1] as u32 * w10
                + row1[o0 + 1] as u32 * w01
                + row1[o1 + 1] as u32 * w11)
                >> 16;
            let b = (row0[o0 + 2] as u32 * w00
                + row0[o1 + 2] as u32 * w10
                + row1[o0 + 2] as u32 * w01
                + row1[o1 + 2] as u32 * w11)
                >> 16;

            let di = x * 4;
            out_row[di] = r as u8;
            out_row[di + 1] = g as u8;
            out_row[di + 2] = b as u8;
            out_row[di + 3] = 255;
        }
    }

    image::Handle::from_rgba(dw, dh, dst)
}

#[inline]
fn ovi_hash(x: f32, y: f32) -> f32 {
    let mut px = (x * 0.1031).fract();
    let mut py = (y * 0.1031).fract();
    let mut pz = px;
    if px < 0.0 { px += 1.0; }
    if py < 0.0 { py += 1.0; }
    if pz < 0.0 { pz += 1.0; }
    let d = px * (py + 33.33) + py * (pz + 33.33) + pz * (px + 33.33);
    px += d;
    py += d;
    pz += d;
    let v = ((px + py) * pz).fract();
    if v < 0.0 { v + 1.0 } else { v }
}

#[inline]
fn ovi_noise(x: f32, y: f32) -> f32 {
    let ix = x.floor();
    let iy = y.floor();
    let fx = x - ix;
    let fy = y - iy;
    let ux = fx * fx * fx * (fx * (fx * 6.0 - 15.0) + 10.0);
    let uy = fy * fy * fy * (fy * (fy * 6.0 - 15.0) + 10.0);
    let a = ovi_hash(ix, iy);
    let b = ovi_hash(ix + 1.0, iy);
    let c = ovi_hash(ix, iy + 1.0);
    let d = ovi_hash(ix + 1.0, iy + 1.0);
    lerp(lerp(a, b, ux), lerp(c, d, ux), uy)
}

#[inline]
fn ovi_fbm4(mut x: f32, mut y: f32) -> f32 {
    let mut v = 0.0_f32;
    let mut a = 0.5_f32;
    for _ in 0..4 {
        v += a * ovi_noise(x, y);
        let nx = (0.8 * x - 0.6 * y) * 2.02 + 17.3;
        let ny = (0.6 * x + 0.8 * y) * 2.02 + 31.7;
        x = nx;
        y = ny;
        a *= 0.5;
    }
    v
}

/// Fast branchless approximation of `e^(-x)` for `x >= 0` (~10× faster than `libm::expf`).
#[inline]
fn fast_exp_neg(x: f32) -> f32 {
    if x >= 10.0 {
        return 0.0;
    }
    let y = 1.0 + x * 0.25;
    let y2 = y * y;
    let y4 = y2 * y2;
    1.0 / y4
}

#[inline]
fn ovi_ign_int(x: usize, y: usize) -> f32 {
    let qx = (x & 255) as f32;
    let qy = (y & 255) as f32;
    let inner = (qx * 0.06711056 + qy * 0.00583715).fract();
    (52.9829189 * inner).fract()
}

#[inline]
fn ovi_smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let denom = e1 - e0;
    if denom.abs() < 1e-6 {
        return if x >= e1 { 1.0 } else { 0.0 };
    }
    let t = ((x - e0) / denom).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Overlay canvas rendered above custom user image wallpapers to deliver smooth
/// Lock Screen cinematic atmosphere, edge contrast vignette, and unlock light ripple.
#[derive(Debug, Clone, Copy)]
pub struct CustomWallpaperOverlayCanvas {
    pub lock_morph: f32,
    pub unlock_pulse: f32,
    pub dark_mode: bool,
    pub accent: Color,
}

impl CustomWallpaperOverlayCanvas {
    pub fn view<'a, Message: 'a>(self) -> Element<'a, Message> {
        canvas::Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

impl<Message> canvas::Program<Message> for CustomWallpaperOverlayCanvas {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;
        if w <= 2.0 || h <= 2.0 {
            return vec![frame.into_geometry()];
        }
        let m = smootherstep(self.lock_morph);
        draw_edge_vignette(&mut frame, w, h, m, self.dark_mode, false);

        if m > 0.01 {
            // Subtle centered lock aura framing the clock & avatar over user's photo
            draw_soft_glow(
                &mut frame,
                Point::new(w * 0.5, h * 0.54),
                w.min(h) * 0.34,
                with_alpha(self.accent, m * 0.18),
                5,
            );
        }
        if self.unlock_pulse > 0.001 && self.unlock_pulse < 0.999 {
            draw_unlock_ripple(&mut frame, w, h, self.unlock_pulse, self.accent, self.dark_mode);
        }
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_wallpaper_keys_and_metadata_roundtrip() {
        for wp in LiveWallpaper::ALL {
            assert_eq!(LiveWallpaper::from_key(wp.as_key()), wp);
            assert!(!wp.title().is_empty());
            assert!(!wp.subtitle().is_empty());
        }
        assert_eq!(LiveWallpaper::from_key("unknown"), LiveWallpaper::OviAurora);
        assert_eq!(LiveWallpaper::from_key("silk"), LiveWallpaper::SilkWaves);
        assert_eq!(LiveWallpaper::from_key("AURORA"), LiveWallpaper::PolarAurora);
        assert_eq!(LiveWallpaper::from_key("nebula"), LiveWallpaper::CosmicNebula);

        for fit in WallpaperFit::ALL {
            assert_eq!(WallpaperFit::from_key(fit.as_key()), fit);
            assert!(!fit.label_ru().is_empty());
        }
    }

    #[test]
    fn ovi_aurora_shader_renders_distinct_desktop_lock_and_burst_frames() {
        let desk = render_ovi_aurora_rgba(80, 50, 3.0, 0.0, 0.0, 0.0, 0.85, true);
        let lock = render_ovi_aurora_rgba(80, 50, 3.0, 0.5, 1.0, 0.0, 0.95, true);
        let burst = render_ovi_aurora_rgba(80, 50, 3.0, 0.25, 0.5, 0.35, 1.0, true);
        assert_eq!(desk.len(), 80 * 50 * 4);
        assert_ne!(desk, lock, "Lock morph must visually transform OVI Aurora");
        assert_ne!(desk, burst, "Burst shockwave must illuminate transition frame");
        // Verify alpha channel is strictly opaque 255
        assert!(desk.chunks_exact(4).all(|px| px[3] == 255));
    }

    #[test]
    fn smootherstep_is_monotonic_and_exact_at_boundaries() {
        assert!((smootherstep(-0.5) - 0.0).abs() < 1e-6);
        assert!((smootherstep(0.0) - 0.0).abs() < 1e-6);
        assert!((smootherstep(0.5) - 0.5).abs() < 1e-6);
        assert!((smootherstep(1.0) - 1.0).abs() < 1e-6);
        assert!((smootherstep(1.5) - 1.0).abs() < 1e-6);

        let mut prev = 0.0;
        for step in 1..=100 {
            let v = smootherstep(step as f32 / 100.0);
            assert!(v >= prev, "smootherstep must be monotonic: {v} < {prev}");
            prev = v;
        }
    }
}
