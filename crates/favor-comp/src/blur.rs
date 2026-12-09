//! Frosted-glass app windows ("Mica"): under translucent FavorOS app windows the compositor
//! draws the blurred wallpaper that lies beneath them on screen.
//!
//! The blurred wallpaper is one small texture per output (`WallpaperManager::prepare_mica`),
//! rebuilt only when the wallpaper itself changes — at most ~15 times a second for animated live
//! wallpapers, and only while a glass window is on screen. Each glass window then draws a
//! rounded, clipped quad of that texture between its shadow and its surface
//! ([`MicaUnderlayElement`]); while nothing changes the damage tracker skips it entirely.
//! Blurring the windows below (Acrylic) is deliberately not done here.

use std::{
    cell::{Cell, RefCell},
    time::Duration,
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

/// FavorOS apps whose window body stays opaque (they do not follow Window transparency: photo
/// and video viewers, the installer, the system monitor, the portal file picker, popups): no
/// underlay for them, and their titlebar stays opaque too.
const OPAQUE_FAVOR_APPS: [&str; 7] =
    ["favor-install", "favor-media", "favor-monitor", "favor-picker", "favor-viewer", "favor-osk", "favor-clip"];

/// True for windows of FavorOS apps with a translucent window (`favor-settings`, `favor-files`, …).
pub fn is_glass_app(app_id: &str) -> bool {
    app_id.starts_with("favor-") && app_id.len() > "favor-".len() && !OPAQUE_FAVOR_APPS.contains(&app_id)
}

/// Which windows get the frosted-glass underlay: our own apps with our server-side titlebar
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
        for id in ["favor-viewer", "favor-media", "favor-monitor", "favor-install", "favor-picker"] {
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
}
