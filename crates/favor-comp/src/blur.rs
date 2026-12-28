//! Frosted-glass app windows (Acrylic & Mica): under translucent FavorOS app windows the
//! compositor draws a blurred backdrop rounded to the window's corners.
//!
//! - **Acrylic** (floating / snapped glass windows on GPU, up to [`MAX_ACRYLIC_WINDOWS`]): captures
//!   only the padded screen region below each window (wallpaper, desktop layers, lower windows and
//!   their own glass underlays) into a small offscreen texture (1/5 scale), blurs it with the same
//!   separable Gaussian pass as Mica, and caches it across frames. In idle no work is performed;
//!   rebuilds happen only on damage below the window, window motion/resize (capped at ~30 fps), or
//!   wallpaper updates (capped at ~15 fps while animated).
//! - **Mica** (fallback for maximized windows, > [`MAX_ACRYLIC_WINDOWS`] glass windows, Overview,
//!   or after sustained < 50 fps): samples one shared blurred copy of the output's wallpaper
//!   (`WallpaperManager::prepare_mica`).

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
            gles::{GlesError, GlesRenderer, GlesTexProgram, GlesTexture, Uniform},
            utils::{CommitCounter, OpaqueRegions},
            Bind, ContextId, Frame, Offscreen, Renderer,
        },
    },
    utils::{Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};

use crate::render::{frag_to_phys_transform, FavorRenderer};

/// Shortest interval between two rebuilds while the wallpaper animates (≈15 fps).
pub const MICA_MIN_INTERVAL: Duration = Duration::from_millis(66);
/// A glass window drawn within this time keeps an animated wallpaper's blur refreshing.
pub const MICA_DEMAND_HOLD: Duration = Duration::from_millis(500);
/// The wallpaper is rendered at 1/MICA_DOWNSCALE of the output size before blurring.
pub const MICA_DOWNSCALE: i32 = 5;
/// Largest blur texture side (keeps 4K/8K outputs cheap).
const MICA_MAX_SIDE: i32 = 768;
/// Separable gaussian iterations (H+V each). Two at 1/5 scale ≈ σ 32 px on screen.
const MICA_ITERATIONS: usize = 2;
/// Saturation boost of the glass (Windows 11 / macOS vibrancy look).
pub const MICA_SATURATION: f32 = 1.2;
/// Dither amplitude against banding of the smooth gradients (≈1.5 %).
pub const MICA_NOISE: f32 = 0.015;
/// Downscale factor for per-window Acrylic offscreen textures (matches Mica's blur radius).
pub const ACRYLIC_DOWNSCALE: i32 = MICA_DOWNSCALE;
/// Blur padding around each window in downscaled texels (2 iterations × 6 taps × 1.5 step = 18).
pub const ACRYLIC_PAD_TEXELS: i32 = 18;
/// Shortest interval between Acrylic rebuilds while dragging/resizing a window (≈30 fps).
pub const ACRYLIC_DRAG_INTERVAL: Duration = Duration::from_millis(33);
/// Shortest interval between Acrylic rebuilds driven only by an animated wallpaper (≈15 fps).
pub const ACRYLIC_WALLPAPER_INTERVAL: Duration = MICA_MIN_INTERVAL;
/// Maximum number of floating/snapped glass windows using Acrylic simultaneously on an output.
pub const MAX_ACRYLIC_WINDOWS: usize = 4;
/// Sustained frame-rate floor below which Acrylic permanently falls back to Mica for the session.
pub const ACRYLIC_MIN_FPS: f64 = 50.0;
/// Duration FPS must stay continuously below [`ACRYLIC_MIN_FPS`] before latching the Mica fallback.
pub const ACRYLIC_LOW_FPS_DURATION: Duration = Duration::from_secs(2);
const ACRYLIC_STREAK_MAX_GAP: Duration = Duration::from_millis(250);
const ACRYLIC_FPS_WINDOW: Duration = Duration::from_millis(500);
const ACRYLIC_FPS_MIN_SPAN: Duration = Duration::from_millis(200);
const ACRYLIC_SLOW_RENDER_THRESHOLD: Duration = Duration::from_millis(20);

/// FavorOS apps whose window body stays opaque (they do not follow Window transparency: photo
/// and video viewers, the installer, the system monitor, questions about access, popups): no
/// underlay for them, and their titlebar stays opaque too.
const OPAQUE_FAVOR_APPS: [&str; 12] = [
    "favor-shortcuts",
    "favor-install",
    "favor-media",
    "favor-monitor",
    "favor-ask",
    "favor-eyedropper",
    "favor-viewer",
    "favor-camera",
    "favor-osk",
    "favor-clip",
    "favor-gamesync",
    "favor-spotlight",
];

/// True for windows of FavorOS apps with a translucent window (`favor-settings`, `favor-files`, …).
pub fn is_glass_app(app_id: &str) -> bool {
    app_id.starts_with("favor-") && app_id.len() > "favor-".len() && !OPAQUE_FAVOR_APPS.contains(&app_id)
}

/// Which windows get the frosted-glass underlay: our own apps with our server-side titlebar, also
/// while tablet mode keeps it away
/// (frameless helpers such as the on-screen keyboard or clipboard popup draw their own shapes),
/// only when the effective transparency level is above zero and the GPU path is in use.
pub fn window_wants_glass(app_id: &str, server_side_decorated: bool, level: u8, gles: bool) -> bool {
    gles && level > 0 && server_side_decorated && is_glass_app(app_id)
}

/// Background opacity of the server-side titlebar of a glass window: a touch denser than the
/// window body (like the macOS titlebar), so the title and buttons always stand out.
pub fn header_bg_opacity(level: u8, dark: bool) -> f32 {
    (favor_config::window_bg_opacity(level, dark) + 0.08).min(1.0)
}

/// What to do with an output's cached blurred wallpaper this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicaAction {
    /// The cache is current (or a stale frame is good enough for now).
    Keep,
    /// Render and blur the wallpaper again.
    Rebuild,
}

/// Re-blur or reuse the cache:
/// - nothing cached (or cached for another size/GPU context) → rebuild;
/// - same wallpaper state → keep;
/// - the wallpaper settled into a new still state (new picture, end of a crossfade) → rebuild at
///   once, so the glass never stays stale when no more frames follow;
/// - the wallpaper keeps animating → refresh at most every [`MICA_MIN_INTERVAL`], and only while
///   a glass window is actually on screen (`demanded`); otherwise the stale blur is kept.
pub fn mica_action(cached_key: Option<u64>, since_build: Duration, key: u64, animating: bool, demanded: bool) -> MicaAction {
    match cached_key {
        None => MicaAction::Rebuild,
        Some(k) if k == key => MicaAction::Keep,
        Some(_) if !animating => MicaAction::Rebuild,
        Some(_) if demanded && since_build >= MICA_MIN_INTERVAL => MicaAction::Rebuild,
        Some(_) => MicaAction::Keep,
    }
}

/// Size of the blur texture for an output: 1/[`MICA_DOWNSCALE`], aspect kept, side ≤ 768.
pub fn mica_texture_size(output: Size<i32, Physical>) -> Size<i32, Physical> {
    let (w, h) = (output.w.max(1), output.h.max(1));
    let mut tw = (w / MICA_DOWNSCALE).max(16);
    let mut th = (h / MICA_DOWNSCALE).max(16);
    let side = tw.max(th);
    if side > MICA_MAX_SIDE {
        tw = (tw * MICA_MAX_SIDE / side).max(16);
        th = (th * MICA_MAX_SIDE / side).max(16);
    }
    Size::from((tw, th))
}

/// Part of the blur texture (`tex` pixels, covering the whole output of `output_size` logical
/// pixels) that lies under `rect` (output-local logical coordinates).
pub fn mica_src_rect(rect: Rectangle<f64, Logical>, output_size: Size<f64, Logical>, tex: Size<i32, BufferCoord>) -> Rectangle<f64, BufferCoord> {
    let sx = f64::from(tex.w) / output_size.w.max(1.0);
    let sy = f64::from(tex.h) / output_size.h.max(1.0);
    Rectangle::new(
        Point::from((rect.loc.x * sx, rect.loc.y * sy)),
        Size::from(((rect.size.w * sx).max(0.01), (rect.size.h * sy).max(0.01))),
    )
}

/// Downscaled offscreen capture area (output-physical pixels) and texture size for one glass
/// window's Acrylic backdrop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcrylicRegion {
    /// Output-physical rectangle rendered into the offscreen texture (window rect + blur padding,
    /// clamped to output bounds).
    pub capture_phys: Rectangle<i32, Physical>,
    /// Dimensions of the downscaled offscreen texture (`MicaTargets`).
    pub tex_size: Size<i32, Physical>,
}

/// Computes the padded, output-clamped capture rectangle and downscaled texture size for a glass
/// window at `win_phys` on an output of `output_phys` physical pixels. Returns `None` when the
/// window does not intersect the output.
pub fn acrylic_region(win_phys: Rectangle<i32, Physical>, output_phys: Size<i32, Physical>) -> Option<AcrylicRegion> {
    if output_phys.w <= 0 || output_phys.h <= 0 || win_phys.size.w <= 0 || win_phys.size.h <= 0 {
        return None;
    }
    let out_rect = Rectangle::from_size(output_phys);
    let visible = win_phys.intersection(out_rect)?;
    if visible.size.w <= 0 || visible.size.h <= 0 {
        return None;
    }
    let pad = ACRYLIC_PAD_TEXELS * ACRYLIC_DOWNSCALE;
    let x0 = (visible.loc.x - pad).max(0);
    let y0 = (visible.loc.y - pad).max(0);
    let x1 = (visible.loc.x + visible.size.w + pad).min(output_phys.w);
    let y1 = (visible.loc.y + visible.size.h + pad).min(output_phys.h);
    let cw = (x1 - x0).max(1);
    let ch = (y1 - y0).max(1);
    let capture_phys = Rectangle::new(Point::from((x0, y0)), Size::from((cw, ch)));

    let mut tw = ((f64::from(cw) / f64::from(ACRYLIC_DOWNSCALE)).round() as i32).max(16);
    let mut th = ((f64::from(ch) / f64::from(ACRYLIC_DOWNSCALE)).round() as i32).max(16);
    let side = tw.max(th);
    if side > MICA_MAX_SIDE {
        tw = (tw * MICA_MAX_SIDE / side).max(16);
        th = (th * MICA_MAX_SIDE / side).max(16);
    }
    Some(AcrylicRegion { capture_phys, tex_size: Size::from((tw, th)) })
}

/// Part of an Acrylic blur texture (`tex` pixels, covering `capture_phys` in output-physical
/// coordinates) that lies under `win_phys`.
pub fn acrylic_src_rect(
    win_phys: Rectangle<f64, Physical>,
    capture_phys: Rectangle<i32, Physical>,
    tex: Size<i32, BufferCoord>,
) -> Rectangle<f64, BufferCoord> {
    let sx = f64::from(tex.w) / f64::from(capture_phys.size.w.max(1));
    let sy = f64::from(tex.h) / f64::from(capture_phys.size.h.max(1));
    Rectangle::new(
        Point::from((
            (win_phys.loc.x - f64::from(capture_phys.loc.x)) * sx,
            (win_phys.loc.y - f64::from(capture_phys.loc.y)) * sy,
        )),
        Size::from(((win_phys.size.w * sx).max(0.01), (win_phys.size.h * sy).max(0.01))),
    )
}

/// True when `outer` completely encloses `inner`.
pub fn rect_contains_rect(outer: Rectangle<i32, Physical>, inner: Rectangle<i32, Physical>) -> bool {
    inner.loc.x >= outer.loc.x
        && inner.loc.y >= outer.loc.y
        && inner.loc.x + inner.size.w <= outer.loc.x + outer.size.w
        && inner.loc.y + inner.size.h <= outer.loc.y + outer.size.h
}

/// Inputs for deciding whether a glass window's cached Acrylic backdrop can be reused or must be
/// rebuilt this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcrylicCheck {
    /// True when a valid cached backdrop texture exists for this window on the current GPU context.
    pub has_cache: bool,
    /// Time elapsed since the cached backdrop was last rendered.
    pub since_build: Duration,
    /// True when any non-wallpaper element below the window changed or damaged inside its capture
    /// rectangle.
    pub below_damaged: bool,
    /// True when the window's position or size changed since the cache was built.
    pub rect_changed: bool,
    /// True when the visible part of the window now extends outside the cached capture rectangle.
    pub rect_outside_cache: bool,
    /// True when the wallpaper changed since the cache was built.
    pub wallpaper_changed: bool,
    /// True when the wallpaper is actively animating (live shader or transition).
    pub wallpaper_animating: bool,
}

/// Pure cache decision for a glass window's Acrylic backdrop:
/// - nothing cached → rebuild;
/// - idle (nothing below changed, window did not move, wallpaper unchanged) → keep (zero work);
/// - window jumped/grew outside the cached padded capture area → rebuild immediately;
/// - non-wallpaper content below changed → rebuild (still capped at ~30 fps while dragging);
/// - window moved/resized within the cached padding → rebuild at most ~30 times/s;
/// - only wallpaper changed → rebuild at once if settled, or at most ~15 times/s while animated.
pub fn acrylic_action(c: AcrylicCheck) -> MicaAction {
    if !c.has_cache {
        return MicaAction::Rebuild;
    }
    if !c.below_damaged && !c.rect_changed && !c.wallpaper_changed {
        return MicaAction::Keep;
    }
    if c.rect_outside_cache {
        return MicaAction::Rebuild;
    }
    if c.below_damaged {
        return if c.rect_changed && c.since_build < ACRYLIC_DRAG_INTERVAL {
            MicaAction::Keep
        } else {
            MicaAction::Rebuild
        };
    }
    if c.rect_changed {
        return if c.since_build >= ACRYLIC_DRAG_INTERVAL {
            MicaAction::Rebuild
        } else {
            MicaAction::Keep
        };
    }
    if c.wallpaper_changed && (!c.wallpaper_animating || c.since_build >= ACRYLIC_WALLPAPER_INTERVAL) {
        return MicaAction::Rebuild;
    }
    MicaAction::Keep
}

/// Whether Acrylic blur-behind should be used for a glass window (otherwise fall back to Mica).
pub fn should_use_acrylic(
    gles: bool,
    glass_level: u8,
    maximized: bool,
    acrylic_window_count: usize,
    fps_fallback: bool,
) -> bool {
    gles && glass_level > 0 && !maximized && acrylic_window_count <= MAX_ACRYLIC_WINDOWS && !fps_fallback
}

/// Session-long frame-rate guardrail for Acrylic: if sustained FPS drops below
/// [`ACRYLIC_MIN_FPS`] for [`ACRYLIC_LOW_FPS_DURATION`] continuously while Acrylic is active,
/// latches `fallback_to_mica` permanently until the session ends.
#[derive(Debug, Default)]
pub struct AcrylicFpsGuard {
    fallback_to_mica: bool,
    samples: VecDeque<Instant>,
    low_fps_since: Option<Instant>,
    last_good_at: Option<Instant>,
}

impl AcrylicFpsGuard {
    pub fn is_fallback_active(&self) -> bool {
        self.fallback_to_mica
    }

    /// Records a rendered frame while Acrylic is active. Returns `true` on the single frame when
    /// fallback to Mica is newly latched.
    ///
    /// - `high_rate`: true during active drags, window animations, or lower-window updates (false
    ///   for Eco 30 fps live-wallpaper-only ticks so intentional pacing never trips the guard).
    /// - `render_time`: CPU/GPU submission time spent building this frame's Acrylic work.
    /// - `output_refresh_mhz`: display refresh rate in mHz (0 if unknown).
    pub fn record_frame(
        &mut self,
        now: Instant,
        high_rate: bool,
        render_time: Duration,
        output_refresh_mhz: u32,
    ) -> bool {
        if self.fallback_to_mica {
            return false;
        }
        let slow_render = render_time >= ACRYLIC_SLOW_RENDER_THRESHOLD;
        // Displays running below 50 Hz cannot hit 50 fps even under zero load; only trip on them
        // when actual per-frame render work itself exceeds the 20 ms budget.
        if output_refresh_mhz > 0 && output_refresh_mhz < 50_000 && !slow_render {
            return false;
        }
        if !high_rate && !slow_render {
            if self
                .samples
                .back()
                .is_some_and(|&prev| now.saturating_duration_since(prev) > ACRYLIC_STREAK_MAX_GAP)
            {
                self.samples.clear();
                self.low_fps_since = None;
            }
            return false;
        }

        if let Some(&prev) = self.samples.back() {
            let gap = now.saturating_duration_since(prev);
            if gap.is_zero() {
                return false;
            }
            if gap > ACRYLIC_STREAK_MAX_GAP && !slow_render {
                self.samples.clear();
                self.low_fps_since = None;
            }
        }

        self.samples.push_back(now);
        while self.samples.len() > 2 {
            let Some(&front) = self.samples.front() else {
                break;
            };
            if now.saturating_duration_since(front) > ACRYLIC_FPS_WINDOW {
                self.samples.pop_front();
            } else {
                break;
            }
        }

        let Some(&first) = self.samples.front() else {
            return false;
        };
        let span = now.saturating_duration_since(first);
        if self.samples.len() < 2 || span < ACRYLIC_FPS_MIN_SPAN {
            return false;
        }

        let fps = (self.samples.len() - 1) as f64 / span.as_secs_f64();
        if fps < ACRYLIC_MIN_FPS {
            let start = *self
                .low_fps_since
                .get_or_insert_with(|| self.last_good_at.map_or(first, |g| g.max(first)));
            if now.saturating_duration_since(start) >= ACRYLIC_LOW_FPS_DURATION {
                self.fallback_to_mica = true;
                self.samples.clear();
                self.low_fps_since = None;
                return true;
            }
        } else {
            self.last_good_at = Some(now);
            self.low_fps_since = None;
        }
        false
    }
}

/// GLSL ES 1.00: blurred wallpaper sampled under a glass window — rounded clip like the window,
/// saturation boost and a little noise against banding.
pub(crate) const MICA_TEX_SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

uniform vec4 u_frag_mat;
uniform vec2 u_frag_off;
uniform vec2 u_clip_min;
uniform vec2 u_clip_max;
uniform vec4 u_radii;
uniform float u_saturation;
uniform float u_noise;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float sd_rounded_box_4(vec2 p, vec2 b, vec4 r) {
    vec2 lr = (p.x < 0.0) ? vec2(r.x, r.w) : vec2(r.y, r.z);
    float rad = (p.y < 0.0) ? lr.x : lr.y;
    rad = min(rad, min(b.x, b.y));
    vec2 q = abs(p) - b + vec2(rad);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - rad;
}

void main() {
    vec3 rgb = texture2D(tex, v_coords).rgb;
    float luma = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
    rgb = mix(vec3(luma), rgb, u_saturation);
    // Interleaved gradient noise: a fine, even grain that hides 8-bit banding of the blur.
    float n = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
    rgb = clamp(rgb + (n - 0.5) * u_noise, 0.0, 1.0);

    vec2 phys = vec2(
        u_frag_mat.x * gl_FragCoord.x + u_frag_mat.y * gl_FragCoord.y + u_frag_off.x,
        u_frag_mat.z * gl_FragCoord.x + u_frag_mat.w * gl_FragCoord.y + u_frag_off.y
    );
    vec2 center = 0.5 * (u_clip_min + u_clip_max);
    vec2 half_size = max(0.5 * (u_clip_max - u_clip_min), vec2(1.0));
    float d = sd_rounded_box_4(phys - center, half_size, u_radii);
    float mask = 1.0 - smoothstep(-0.75, 0.75, d);

    vec4 color = vec4(rgb, 1.0) * (mask * alpha);

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

/// The blurred wallpaper of one output, ready to be sampled by glass windows.
#[derive(Debug, Clone)]
pub struct MicaFrame {
    pub context_id: ContextId<GlesTexture>,
    pub texture: GlesTexture,
    /// Bumped on every rebuild (drives the underlay elements' damage).
    pub generation: u64,
}

/// Per-render glass context handed to `push_window_elements`.
#[derive(Debug)]
pub struct GlassUnderlay {
    pub frame: MicaFrame,
    pub program: GlesTexProgram,
    /// Added to a window's output-local visual rect to get its position on the blur texture.
    pub uv_offset: Point<f64, Logical>,
    /// Logical size the blur texture covers.
    pub output_size: Size<f64, Logical>,
    /// Explicit source crop inside `frame.texture` for per-window Acrylic backdrops (`None` = Mica).
    pub acrylic_src: Option<Rectangle<f64, BufferCoord>>,
    pub level: u8,
    /// Set when at least one window drew the underlay (keeps live wallpapers' blur fresh).
    pub used: Cell<bool>,
}

/// Rounded quad of the blurred wallpaper under a glass window.
#[derive(Debug, Clone)]
pub struct MicaUnderlayElement {
    texture: GlesTexture,
    program: GlesTexProgram,
    id: Id,
    commit: CommitCounter,
    area: Rectangle<f64, Logical>,
    src: Rectangle<f64, BufferCoord>,
    radius_log: f32,
    alpha: f32,
}

impl MicaUnderlayElement {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        texture: GlesTexture,
        program: GlesTexProgram,
        id: Id,
        commit: CommitCounter,
        area: Rectangle<f64, Logical>,
        src: Rectangle<f64, BufferCoord>,
        radius_log: f32,
        alpha: f32,
    ) -> Self {
        Self { texture, program, id, commit, area, src, radius_log: radius_log.max(0.0), alpha: alpha.clamp(0.0, 1.0) }
    }
}

impl Element for MicaUnderlayElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.src
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        let phys = self.area.to_physical(scale);
        Rectangle::new(
            phys.loc.to_i32_round(),
            Size::from((phys.size.w.round().max(1.0) as i32, phys.size.h.round().max(1.0) as i32)),
        )
    }

    // Opaque except for the rounded corners: the wallpaper under a glass window is never drawn.
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.alpha < 0.999 {
            return OpaqueRegions::default();
        }
        let size = self.geometry(scale).size;
        let r = (f64::from(self.radius_log) * scale.x).ceil() as i32 + 1;
        if size.w <= 2 * r || size.h <= 2 * r {
            return OpaqueRegions::default();
        }
        OpaqueRegions::from_slice(&[
            Rectangle::new((r, 0).into(), (size.w - 2 * r, size.h).into()),
            Rectangle::new((0, r).into(), (r, size.h - 2 * r).into()),
            Rectangle::new((size.w - r, r).into(), (r, size.h - 2 * r).into()),
        ])
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for MicaUnderlayElement {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        let Some(gles_frame) = R::frame_as_gles_mut(frame) else {
            return Ok(());
        };
        let (frag_mat, frag_off) = frag_to_phys_transform(gles_frame.projection());
        let scale_x = dst.size.w.max(1) as f32 / self.area.size.w.max(1.0) as f32;
        let r = self.radius_log * scale_x;
        let clip_min = [dst.loc.x as f32, dst.loc.y as f32];
        let clip_max = [(dst.loc.x + dst.size.w) as f32, (dst.loc.y + dst.size.h) as f32];
        let uniforms = [
            Uniform::new("u_frag_mat", frag_mat),
            Uniform::new("u_frag_off", frag_off),
            Uniform::new("u_clip_min", clip_min),
            Uniform::new("u_clip_max", clip_max),
            Uniform::new("u_radii", [r, r, r, r]),
            Uniform::new("u_saturation", MICA_SATURATION),
            Uniform::new("u_noise", MICA_NOISE),
        ];
        gles_frame
            .render_texture_from_to(
                &self.texture,
                src,
                dst,
                damage,
                &[],
                Transform::Normal,
                self.alpha,
                Some(&self.program),
                &uniforms,
            )
            .map_err(R::map_gles_error)
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Offscreen textures of one output's blur, reused between rebuilds.
#[derive(Debug)]
pub struct MicaTargets {
    pub context_id: ContextId<GlesTexture>,
    pub size: Size<i32, Physical>,
    /// The sharp, downscaled wallpaper (render target of `render_to_texture`).
    pub src: GlesTexture,
    tmp: GlesTexture,
    /// The blurred result sampled by glass windows.
    pub out: GlesTexture,
}

impl MicaTargets {
    pub fn new(renderer: &mut GlesRenderer, size: Size<i32, Physical>) -> Result<Self, GlesError> {
        let buf = Size::<i32, BufferCoord>::from((size.w.max(1), size.h.max(1)));
        Ok(Self {
            context_id: renderer.context_id(),
            size,
            src: renderer.create_buffer(Fourcc::Abgr8888, buf)?,
            tmp: renderer.create_buffer(Fourcc::Abgr8888, buf)?,
            out: renderer.create_buffer(Fourcc::Abgr8888, buf)?,
        })
    }

    /// Blurs `src` into `out` with [`MICA_ITERATIONS`] horizontal + vertical gaussian passes
    /// of the shared `gaussian_blur` program.
    pub fn blur(&mut self, renderer: &mut GlesRenderer, program: &GlesTexProgram) -> Result<(), GlesError> {
        let size = self.size;
        let buf = Size::<i32, BufferCoord>::from((size.w, size.h));
        let rect = Rectangle::from_size(size);
        let h = [1.5 / size.w.max(1) as f32, 0.0];
        let v = [0.0, 1.5 / size.h.max(1) as f32];
        for i in 0..MICA_ITERATIONS {
            pass(renderer, program, if i == 0 { &self.src } else { &self.out }, &mut self.tmp, buf, rect, h)?;
            let tmp = self.tmp.clone();
            pass(renderer, program, &tmp, &mut self.out, buf, rect, v)?;
        }
        Ok(())
    }
}

fn pass(
    renderer: &mut GlesRenderer,
    program: &GlesTexProgram,
    from: &GlesTexture,
    to: &mut GlesTexture,
    buf: Size<i32, BufferCoord>,
    rect: Rectangle<i32, Physical>,
    dir: [f32; 2],
) -> Result<(), GlesError> {
    let mut fb = renderer.bind(to)?;
    let mut frame = renderer.render(&mut fb, rect.size, Transform::Normal)?;
    frame.render_texture_from_to(
        from,
        Rectangle::from_size(buf.to_f64()),
        rect,
        &[rect],
        &[],
        Transform::Normal,
        1.0,
        Some(program),
        &[Uniform::new("u_texel_dir", dir)],
    )?;
    // No CPU wait: the GPU orders the passes and the later sampling by itself.
    let _ = frame.finish()?;
    Ok(())
}

thread_local! {
    /// Last blur per output (global logical geometry), for window snapshots taken outside the
    /// output render pass (minimize / close / maximize animations).
    static OUTPUT_FRAMES: RefCell<Vec<(Rectangle<i32, Logical>, MicaFrame)>> = const { RefCell::new(Vec::new()) };
}

/// Remembers (or forgets, with `None`) the blur drawn for the output at `geo`.
pub fn remember_output_frame(geo: Rectangle<i32, Logical>, frame: Option<MicaFrame>) {
    OUTPUT_FRAMES.with(|f| {
        let mut f = f.borrow_mut();
        f.retain(|(g, _)| !g.overlaps(geo));
        if let Some(frame) = frame {
            f.push((geo, frame));
        }
    });
}

/// The remembered blur of the output containing `point` (global logical) and that output's geometry.
pub fn output_frame_at(point: Point<i32, Logical>) -> Option<(Rectangle<i32, Logical>, MicaFrame)> {
    OUTPUT_FRAMES.with(|f| f.borrow().iter().find(|(g, _)| g.contains(point)).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_decorated_favor_apps_on_gpu_with_transparency_are_glass() {
        assert!(window_wants_glass("favor-settings", true, 1, true));
        assert!(window_wants_glass("favor-files", true, 2, true));
        // Other programs keep their own look.
        assert!(!window_wants_glass("firefox", true, 1, true));
        assert!(!window_wants_glass("org.gnome.Nautilus", true, 2, true));
        assert!(!window_wants_glass("favor-", true, 1, true));
        // Our apps that keep an opaque window (viewers, monitor, installer, file picker).
        for id in ["favor-viewer", "favor-media", "favor-monitor", "favor-install", "favor-ask"] {
            assert!(!window_wants_glass(id, true, 2, true), "{id}");
        }
        assert!(window_wants_glass("favor-terminal", true, 1, true));
        assert!(!window_wants_glass("", true, 1, true));
        // Frameless helpers (on-screen keyboard, clipboard popup) draw their own shapes.
        assert!(!window_wants_glass("favor-osk", false, 1, true));
        // Transparency off, or software rendering.
        assert!(!window_wants_glass("favor-settings", true, 0, true));
        assert!(!window_wants_glass("favor-settings", true, 1, false));
    }

    #[test]
    fn titlebar_is_a_touch_denser_than_the_body() {
        for dark in [false, true] {
            assert_eq!(header_bg_opacity(0, dark), 1.0);
            for level in 1..=2 {
                let body = favor_config::window_bg_opacity(level, dark);
                let head = header_bg_opacity(level, dark);
                assert!(head > body && head < 1.0, "{level} {dark}: {head} vs {body}");
            }
        }
    }

    #[test]
    fn mica_rebuilds_only_when_needed() {
        let ms = Duration::from_millis;
        // Nothing cached yet.
        assert_eq!(mica_action(None, ms(0), 7, false, false), MicaAction::Rebuild);
        assert_eq!(mica_action(None, ms(0), 7, true, false), MicaAction::Rebuild);
        // Idle: same state → no work at all, however long ago it was built.
        assert_eq!(mica_action(Some(7), ms(10_000), 7, false, true), MicaAction::Keep);
        assert_eq!(mica_action(Some(7), ms(1), 7, true, true), MicaAction::Keep);
        // A new still wallpaper (or the end of a crossfade) is picked up at once.
        assert_eq!(mica_action(Some(7), ms(1), 8, false, false), MicaAction::Rebuild);
        // Animated wallpaper with a glass window on screen: ≤ 15 fps.
        assert_eq!(mica_action(Some(7), ms(16), 8, true, true), MicaAction::Keep);
        assert_eq!(mica_action(Some(7), ms(65), 8, true, true), MicaAction::Keep);
        assert_eq!(mica_action(Some(7), ms(66), 8, true, true), MicaAction::Rebuild);
        // Animated wallpaper without glass windows: keep the stale blur, spend nothing.
        assert_eq!(mica_action(Some(7), ms(5_000), 8, true, false), MicaAction::Keep);
    }

    #[test]
    fn texture_size_is_downscaled_and_capped() {
        assert_eq!(mica_texture_size(Size::from((1920, 1080))), Size::from((384, 216)));
        assert_eq!(mica_texture_size(Size::from((2560, 1440))), Size::from((512, 288)));
        let s = mica_texture_size(Size::from((7680, 4320)));
        assert!(s.w <= MICA_MAX_SIDE && s.h <= MICA_MAX_SIDE);
        assert!((f64::from(s.w) / f64::from(s.h) - 16.0 / 9.0).abs() < 0.05);
        assert_eq!(mica_texture_size(Size::from((0, 0))), Size::from((16, 16)));
    }

    #[test]
    fn src_rect_maps_window_onto_texture() {
        let out = Size::from((1920.0, 1080.0));
        let tex = Size::from((384, 216));
        let r = mica_src_rect(Rectangle::new((960.0, 540.0).into(), (480.0, 270.0).into()), out, tex);
        assert!((r.loc.x - 192.0).abs() < 1e-9 && (r.loc.y - 108.0).abs() < 1e-9);
        assert!((r.size.w - 96.0).abs() < 1e-9 && (r.size.h - 54.0).abs() < 1e-9);
        let full = mica_src_rect(Rectangle::from_size(out), out, tex);
        assert!((full.size.w - 384.0).abs() < 1e-9 && (full.size.h - 216.0).abs() < 1e-9);
    }

    #[test]
    fn acrylic_action_rebuilds_only_when_needed() {
        let ms = Duration::from_millis;
        let idle = AcrylicCheck {
            has_cache: true,
            since_build: ms(10_000),
            below_damaged: false,
            rect_changed: false,
            rect_outside_cache: false,
            wallpaper_changed: false,
            wallpaper_animating: false,
        };
        // Nothing cached yet → rebuild at once.
        assert_eq!(acrylic_action(AcrylicCheck { has_cache: false, since_build: ms(0), ..idle }), MicaAction::Rebuild);
        // Idle desktop → zero work regardless of age.
        assert_eq!(acrylic_action(idle), MicaAction::Keep);
        assert_eq!(acrylic_action(AcrylicCheck { wallpaper_animating: true, ..idle }), MicaAction::Keep);
        // Non-wallpaper content damaged below the window → rebuild immediately.
        assert_eq!(
            acrylic_action(AcrylicCheck { since_build: ms(5), below_damaged: true, ..idle }),
            MicaAction::Rebuild
        );
        // Dragging / resizing within cached padding → capped at ~30 fps (33 ms).
        assert_eq!(
            acrylic_action(AcrylicCheck { since_build: ms(16), rect_changed: true, ..idle }),
            MicaAction::Keep
        );
        assert_eq!(
            acrylic_action(AcrylicCheck { since_build: ms(32), rect_changed: true, ..idle }),
            MicaAction::Keep
        );
        assert_eq!(
            acrylic_action(AcrylicCheck { since_build: ms(33), rect_changed: true, ..idle }),
            MicaAction::Rebuild
        );
        // Dragging while content below also updates stays capped at ~30 fps.
        assert_eq!(
            acrylic_action(AcrylicCheck { since_build: ms(16), below_damaged: true, rect_changed: true, ..idle }),
            MicaAction::Keep
        );
        assert_eq!(
            acrylic_action(AcrylicCheck { since_build: ms(33), below_damaged: true, rect_changed: true, ..idle }),
            MicaAction::Rebuild
        );
        // Jumping or growing outside the cached padded region → immediate rebuild.
        assert_eq!(
            acrylic_action(AcrylicCheck {
                since_build: ms(8),
                rect_changed: true,
                rect_outside_cache: true,
                ..idle
            }),
            MicaAction::Rebuild
        );
        // Settled new wallpaper → rebuild immediately.
        assert_eq!(
            acrylic_action(AcrylicCheck { since_build: ms(5), wallpaper_changed: true, ..idle }),
            MicaAction::Rebuild
        );
        // Animated live wallpaper → capped at ~15 fps (66 ms).
        assert_eq!(
            acrylic_action(AcrylicCheck {
                since_build: ms(33),
                wallpaper_changed: true,
                wallpaper_animating: true,
                ..idle
            }),
            MicaAction::Keep
        );
        assert_eq!(
            acrylic_action(AcrylicCheck {
                since_build: ms(66),
                wallpaper_changed: true,
                wallpaper_animating: true,
                ..idle
            }),
            MicaAction::Rebuild
        );
    }

    #[test]
    fn acrylic_region_pads_clamps_and_downscales() {
        let out = Size::from((1920, 1080));
        // Centered window: 90 px padding on all four sides, 1/5 scale.
        let win = Rectangle::new((500, 300).into(), (600, 400).into());
        let reg = acrylic_region(win, out).expect("visible window");
        assert_eq!(reg.capture_phys, Rectangle::new((410, 210).into(), (780, 580).into()));
        assert_eq!(reg.tex_size, Size::from((156, 116)));

        // Window near top-left clamps capture to (0, 0) instead of extending outside the output.
        let corner = Rectangle::new((10, 20).into(), (600, 400).into());
        let reg_corner = acrylic_region(corner, out).expect("corner window");
        assert_eq!(reg_corner.capture_phys, Rectangle::new((0, 0).into(), (700, 510).into()));
        assert_eq!(reg_corner.tex_size, Size::from((140, 102)));

        // Partially offscreen window still captures its visible span + interior padding.
        let partial = Rectangle::new((-100, 100).into(), (400, 300).into());
        let reg_partial = acrylic_region(partial, out).expect("partial window");
        assert_eq!(reg_partial.capture_phys, Rectangle::new((0, 10).into(), (390, 480).into()));

        // Completely offscreen window returns None.
        assert!(acrylic_region(Rectangle::new((2000, 0).into(), (400, 300).into()), out).is_none());
        assert!(acrylic_region(Rectangle::new((0, 0).into(), (0, 300).into()), out).is_none());

        // Large 8K capture is capped at MICA_MAX_SIDE.
        let big = acrylic_region(Rectangle::new((0, 0).into(), (7680, 4320).into()), Size::from((7680, 4320)))
            .expect("8k window");
        assert!(big.tex_size.w <= MICA_MAX_SIDE && big.tex_size.h <= MICA_MAX_SIDE);
    }

    #[test]
    fn acrylic_src_rect_aligns_window_and_drag_shift() {
        let capture = Rectangle::new((410, 210).into(), (780, 580).into());
        let tex = Size::from((156, 116));
        let win = Rectangle::new((500.0, 300.0).into(), (600.0, 400.0).into());
        let src = acrylic_src_rect(win, capture, tex);
        assert!((src.loc.x - 18.0).abs() < 1e-9 && (src.loc.y - 18.0).abs() < 1e-9);
        assert!((src.size.w - 120.0).abs() < 1e-9 && (src.size.h - 80.0).abs() < 1e-9);

        // Shifted 15 px right during a throttled drag frame stays inside the padded texture.
        let dragged = Rectangle::new((515.0, 300.0).into(), (600.0, 400.0).into());
        let src_drag = acrylic_src_rect(dragged, capture, tex);
        assert!((src_drag.loc.x - 21.0).abs() < 1e-9);
        assert!(src_drag.loc.x + src_drag.size.w <= f64::from(tex.w));
        assert!(rect_contains_rect(capture, Rectangle::new((515, 300).into(), (600, 400).into())));
        assert!(!rect_contains_rect(capture, Rectangle::new((600, 300).into(), (600, 400).into())));
    }

    #[test]
    fn should_use_acrylic_enforces_limits_and_fallbacks() {
        assert!(should_use_acrylic(true, 1, false, 1, false));
        assert!(should_use_acrylic(true, 2, false, MAX_ACRYLIC_WINDOWS, false));
        // More than 4 glass windows → Mica.
        assert!(!should_use_acrylic(true, 1, false, MAX_ACRYLIC_WINDOWS + 1, false));
        // Maximized window → Mica.
        assert!(!should_use_acrylic(true, 1, true, 1, false));
        // Software / transparency off / FPS fallback → Mica (or off).
        assert!(!should_use_acrylic(false, 1, false, 1, false));
        assert!(!should_use_acrylic(true, 0, false, 1, false));
        assert!(!should_use_acrylic(true, 1, false, 1, true));
    }

    #[test]
    fn acrylic_fps_guard_latches_only_on_sustained_drop() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;

        // 60 fps sustained for 3 seconds → stays active.
        let mut guard = AcrylicFpsGuard::default();
        for i in 0..180u64 {
            assert!(!guard.record_frame(t0 + Duration::from_micros(i * 16_667), true, ms(2), 60_000));
        }
        assert!(!guard.is_fallback_active());

        // Eco 30 fps live-wallpaper-only ticks (high_rate = false, fast render) → never trips.
        let mut eco = AcrylicFpsGuard::default();
        for i in 0..120u64 {
            assert!(!eco.record_frame(t0 + ms(i * 33), false, ms(2), 60_000));
        }
        assert!(!eco.is_fallback_active());

        // 40 fps for 1.5 s, then recovers to 60 fps → never trips.
        let mut recover = AcrylicFpsGuard::default();
        for i in 0..60u64 {
            assert!(!recover.record_frame(t0 + ms(i * 25), true, ms(6), 60_000));
        }
        let t_rec = t0 + ms(60 * 25);
        for i in 1..=90u64 {
            assert!(!recover.record_frame(t_rec + Duration::from_micros(i * 16_667), true, ms(2), 60_000));
        }
        assert!(!recover.is_fallback_active());

        // 40 fps continuously for > 2 s → latches permanently for the rest of the session.
        let mut slow = AcrylicFpsGuard::default();
        let mut tripped_at = None;
        for i in 0..100u64 {
            let t = t0 + ms(i * 25);
            if slow.record_frame(t, true, ms(8), 60_000) {
                tripped_at = Some(i * 25);
                break;
            }
        }
        assert!(slow.is_fallback_active());
        assert!(tripped_at.is_some_and(|ms_at| (2000..=2100).contains(&ms_at)), "tripped at {tripped_at:?}");
        // Once latched, returning to 60 fps does not re-enable Acrylic.
        assert!(!slow.record_frame(t0 + ms(3000), true, ms(1), 60_000));
        assert!(slow.is_fallback_active());

        // Low-refresh 30 Hz monitor with fast render time does not false-trip.
        let mut low_hz = AcrylicFpsGuard::default();
        for i in 0..120u64 {
            assert!(!low_hz.record_frame(t0 + ms(i * 33), true, ms(3), 30_000));
        }
        assert!(!low_hz.is_fallback_active());
    }
}
