#[path = "audio_react.rs"]
pub mod audio_react;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use self::audio_react::{AudioBands, AudioReactor};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Element, Id, Kind, RenderElement, UnderlyingStorage,
            },
            gles::{
                GlesError, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
                UniformType,
            },
            utils::{CommitCounter, OpaqueRegions},
            Bind, ContextId, Frame, ImportMem, Offscreen, Renderer, Texture,
        },
    },
    reexports::calloop::channel,
    utils::{Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};
use tracing::{debug, info, warn};
use favor_config::{Accent, Appearance, LiveWallpaper, WallpaperFit, WallpaperFps};
use favor_wallpaper::{
    adaptive::AdaptiveShading,
    accent_from_rgb, tint_rgba_with_accent, Kind as WallpaperKind, LockTransition,
    Params as WallpaperParams, ACCENT_UNIFORM, UNIFORMS,
};

use crate::{
    anim::{Easing, Tween},
    blur::{mica_action, mica_texture_size, MicaAction, MicaFrame, MicaTargets, MICA_DEMAND_HOLD},
    render::{OutputRenderElements, ShaderCache, FavorPixelShaderElement, FavorRenderer},
    shell::WindowRenderElement,
};

/// Crossfade duration when switching wallpapers.
pub const WALLPAPER_CROSSFADE_DURATION: Duration = Duration::from_millis(400);
/// Full-screen view whose look the wallpaper takes while the lock morph is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperView {
    /// The wallpaper's own lock-screen transformation.
    Lock,
    /// Overview: the wallpaper recedes into depth, muted, with a vignette.
    Overview,
    /// App menu: frosted, softly zoomed-in glass tinted by the accent colour.
    Menu,
}

impl WallpaperView {
    fn weights(self) -> [f32; 3] {
        match self {
            WallpaperView::Lock => [1.0, 0.0, 0.0],
            WallpaperView::Overview => [0.0, 1.0, 0.0],
            WallpaperView::Menu => [0.0, 0.0, 1.0],
        }
    }
}

/// Time constant of the overview ↔ menu look blend.
const VIEW_BLEND_TAU: f32 = 0.12;

/// Default lock/overview transition duration (used for static images; live wallpapers use per-kind 600–900 ms).
pub const WALLPAPER_LOCK_TRANSITION_DURATION: Duration = Duration::from_millis(760);
/// Smooth two-frame static crossfade duration on the Pixman software renderer.
pub const PIXMAN_LOCK_CROSSFADE_DURATION: Duration = Duration::from_millis(320);
/// Maximum continuous refresh rate for animated live wallpapers when nothing else changes.
pub const WALLPAPER_MAX_FPS: u32 = 30;
/// Fixed shader timestamp used when `animate_wallpaper` is false (matches `favor-wallpaper` previews).
pub const WALLPAPER_STATIC_TIME_SECS: f32 = 37.0;
/// Natural frequency (rad/s) of the critically damped per-frame audio smoother: ~0.1 s rise.
const AUDIO_SMOOTH_OMEGA: f32 = 24.0;

/// Name of the `vec4` smoothed audio-reactivity uniform (`level, bass, mid, high`) in wallpaper shaders.
pub const AUDIO_UNIFORM: &str = "u_audio";
/// `vec4` ages (seconds) of the last four bass beats, newest first; 99 = none.
pub const BEATS_UNIFORM: &str = "u_beats";
/// Audio uniforms when there is no music: zero bands, no beats.
/// `float` bass-weighted clock: seconds of music time integrated over the bass level, so shaders
/// can speed motion up with the bass without any jump.
pub const BASS_TIME_UNIFORM: &str = "u_bass_time";
pub const NO_AUDIO: [f32; 9] = [0.0, 0.0, 0.0, 0.0, 99.0, 99.0, 99.0, 99.0, 0.0];
/// Hard ceiling for decoded static wallpaper textures (4K UHD).
pub const MAX_DECODE_WIDTH: u32 = 3840;
pub const MAX_DECODE_HEIGHT: u32 = 2160;

const BLUR_MAX_WIDTH: i32 = 960;
const BLUR_MAX_HEIGHT: i32 = 540;
const LOCK_DIM_STRENGTH: f32 = 0.38;
const MAX_ANIM_DT_SECS: f32 = 0.1;

/// GLSL ES 1.00 texture shader for static wallpaper images with cover/contain/center UV fit,
/// letterbox fill, dimming, and premultiplied alpha crossfade.
pub(crate) const WALLPAPER_IMAGE_TEX_SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

uniform vec2 u_uv_scale;
uniform vec2 u_uv_offset;
uniform vec3 u_bg_color;
uniform float u_dim;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec2 uv = v_coords * u_uv_scale + u_uv_offset;
    vec3 rgb;
    if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
        rgb = u_bg_color;
    } else {
        rgb = texture2D(tex, clamp(uv, vec2(0.0), vec2(1.0))).rgb;
    }
    vec4 color = vec4(rgb * u_dim, 1.0) * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif

    gl_FragColor = color;
}
"#;

/// GLSL ES 1.00 separable 13-tap Gaussian blur shader (two passes: horizontal, then vertical).
pub(crate) const GAUSSIAN_BLUR_TEX_SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

uniform vec2 u_texel_dir;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec2 uv = clamp(v_coords, vec2(0.0), vec2(1.0));
    vec3 sum = texture2D(tex, uv).rgb * 0.133571;
    sum += (texture2D(tex, clamp(uv + u_texel_dir * 1.0, vec2(0.0), vec2(1.0))).rgb
          + texture2D(tex, clamp(uv - u_texel_dir * 1.0, vec2(0.0), vec2(1.0))).rgb) * 0.126397;
    sum += (texture2D(tex, clamp(uv + u_texel_dir * 2.0, vec2(0.0), vec2(1.0))).rgb
          + texture2D(tex, clamp(uv - u_texel_dir * 2.0, vec2(0.0), vec2(1.0))).rgb) * 0.107268;
    sum += (texture2D(tex, clamp(uv + u_texel_dir * 3.0, vec2(0.0), vec2(1.0))).rgb
          + texture2D(tex, clamp(uv - u_texel_dir * 3.0, vec2(0.0), vec2(1.0))).rgb) * 0.081643;
    sum += (texture2D(tex, clamp(uv + u_texel_dir * 4.0, vec2(0.0), vec2(1.0))).rgb
          + texture2D(tex, clamp(uv - u_texel_dir * 4.0, vec2(0.0), vec2(1.0))).rgb) * 0.055726;
    sum += (texture2D(tex, clamp(uv + u_texel_dir * 5.0, vec2(0.0), vec2(1.0))).rgb
          + texture2D(tex, clamp(uv - u_texel_dir * 5.0, vec2(0.0), vec2(1.0))).rgb) * 0.034105;
    sum += (texture2D(tex, clamp(uv + u_texel_dir * 6.0, vec2(0.0), vec2(1.0))).rgb
          + texture2D(tex, clamp(uv - u_texel_dir * 6.0, vec2(0.0), vec2(1.0))).rgb) * 0.018725;
    // Normalize exact sum (0.98130 -> 1.0).
    vec4 color = vec4(sum * 1.01905, 1.0) * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif

    gl_FragColor = color;
}
"#;

/// Convert `favor_config::LiveWallpaper` into `favor_wallpaper::Kind`.
pub fn map_live_wallpaper(wallpaper: LiveWallpaper) -> WallpaperKind {
    match wallpaper {
        LiveWallpaper::Aurora => WallpaperKind::Aurora,
        LiveWallpaper::Waves => WallpaperKind::Waves,
        LiveWallpaper::Particles => WallpaperKind::Particles,
        LiveWallpaper::Folds => WallpaperKind::Folds,
        LiveWallpaper::Hills => WallpaperKind::Hills,
        LiveWallpaper::Petals => WallpaperKind::Petals,
        LiveWallpaper::Prism => WallpaperKind::Prism,
        LiveWallpaper::Bloom => WallpaperKind::Bloom,
        LiveWallpaper::Dunes => WallpaperKind::Dunes,
        LiveWallpaper::Horizon => WallpaperKind::Horizon,
    }
}

/// Stable numeric key for caching compiled live wallpaper shaders in `ShaderCache`.
pub fn live_wallpaper_cache_key(kind: WallpaperKind) -> u8 {
    match kind {
        WallpaperKind::Aurora => 0,
        WallpaperKind::Bloom => 1,
        WallpaperKind::Dunes => 2,
        WallpaperKind::Horizon => 3,
        WallpaperKind::Waves => 4,
        WallpaperKind::Particles => 5,
        WallpaperKind::Folds => 6,
        WallpaperKind::Hills => 7,
        WallpaperKind::Petals => 8,
        WallpaperKind::Prism => 9,
    }
}

/// Geometry and UV mapping for fitting a static wallpaper image into an output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageFitGeometry {
    /// Source crop rectangle inside the image in pixels `[0..img_w, 0..img_h]`.
    pub src: Rectangle<f64, BufferCoord>,
    /// Destination rectangle inside the output in pixels `[0..out_w, 0..out_h]`.
    pub dst: Rectangle<i32, Physical>,
    /// UV scale for full-output GPU shader (`uv = v_coords * uv_scale + uv_offset`).
    pub uv_scale: [f32; 2],
    /// UV offset for full-output GPU shader (`uv = v_coords * uv_scale + uv_offset`).
    pub uv_offset: [f32; 2],
}

/// Compute crop, destination rectangle, and GPU UV mapping for `Cover`, `Contain`, or `Center`.
pub fn compute_image_fit(
    img_size: (u32, u32),
    out_size: (u32, u32),
    fit: WallpaperFit,
) -> ImageFitGeometry {
    let iw = img_size.0.max(1) as f64;
    let ih = img_size.1.max(1) as f64;
    let ow = out_size.0.max(1) as f64;
    let oh = out_size.1.max(1) as f64;
    let ow_i = out_size.0.max(1) as i32;
    let oh_i = out_size.1.max(1) as i32;

    let scale = match fit {
        WallpaperFit::Cover => (ow / iw).max(oh / ih),
        WallpaperFit::Contain => (ow / iw).min(oh / ih),
        WallpaperFit::Center => 1.0,
    };

    let uv_sx = (ow / (iw * scale)) as f32;
    let uv_sy = (oh / (ih * scale)) as f32;
    let uv_scale = [uv_sx, uv_sy];
    let uv_offset = [0.5 - 0.5 * uv_sx, 0.5 - 0.5 * uv_sy];

    let (src, dst) = match fit {
        WallpaperFit::Cover => {
            let src_w = (ow / scale).min(iw);
            let src_h = (oh / scale).min(ih);
            let src_x = ((iw - src_w) * 0.5).max(0.0);
            let src_y = ((ih - src_h) * 0.5).max(0.0);
            (
                Rectangle::new(Point::from((src_x, src_y)), Size::from((src_w, src_h))),
                Rectangle::from_size(Size::from((ow_i, oh_i))),
            )
        }
        WallpaperFit::Contain => {
            let dst_w = (iw * scale).round().clamp(1.0, ow) as i32;
            let dst_h = (ih * scale).round().clamp(1.0, oh) as i32;
            let dst_x = ((ow_i - dst_w) / 2).max(0);
            let dst_y = ((oh_i - dst_h) / 2).max(0);
            (
                Rectangle::from_size(Size::from((iw, ih))),
                Rectangle::new(Point::from((dst_x, dst_y)), Size::from((dst_w, dst_h))),
            )
        }
        WallpaperFit::Center => {
            let (src_x, src_w, dst_x, dst_w) = if iw <= ow {
                let dw = iw.round() as i32;
                (0.0, iw, (ow_i - dw) / 2, dw)
            } else {
                ((iw - ow) * 0.5, ow, 0, ow_i)
            };
            let (src_y, src_h, dst_y, dst_h) = if ih <= oh {
                let dh = ih.round() as i32;
                (0.0, ih, (oh_i - dh) / 2, dh)
            } else {
                ((ih - oh) * 0.5, oh, 0, oh_i)
            };
            (
                Rectangle::new(Point::from((src_x, src_y)), Size::from((src_w, src_h))),
                Rectangle::new(Point::from((dst_x, dst_y)), Size::from((dst_w, dst_h))),
            )
        }
    };

    ImageFitGeometry {
        src,
        dst,
        uv_scale,
        uv_offset,
    }
}

/// Choose target downscale resolution when decoding a static image on a background thread.
///
/// Never upscales small images, reduces oversized images to match `output_size` (preserving
/// aspect ratio so `Cover` stays 1:1 sharp), and enforces a hard 4K (`3840x2160`) ceiling.
pub fn choose_downscale_size(img_size: (u32, u32), output_size: (u32, u32)) -> (u32, u32) {
    let iw = img_size.0.max(1);
    let ih = img_size.1.max(1);
    let cap_w = output_size.0.clamp(1, MAX_DECODE_WIDTH);
    let cap_h = output_size.1.clamp(1, MAX_DECODE_HEIGHT);

    if iw <= cap_w && ih <= cap_h {
        return (iw, ih);
    }

    let iwf = iw as f64;
    let ihf = ih as f64;
    let s_cover = ((cap_w as f64) / iwf).max((cap_h as f64) / ihf).min(1.0);
    let s_4k = ((MAX_DECODE_WIDTH as f64) / iwf)
        .min((MAX_DECODE_HEIGHT as f64) / ihf)
        .min(1.0);
    let scale = s_cover.min(s_4k);
    if scale >= 0.999 {
        return (iw, ih);
    }

    let w = (iwf * scale).round().clamp(1.0, MAX_DECODE_WIDTH as f64) as u32;
    let h = (ihf * scale).round().clamp(1.0, MAX_DECODE_HEIGHT as f64) as u32;
    (w, h)
}

/// Number of display vblanks between consecutive animated wallpaper updates in Eco mode (~30 fps).
pub fn vblanks_per_wallpaper_frame(refresh_mhz: u32) -> u32 {
    if refresh_mhz == 0 {
        return 1;
    }
    // Nearest whole divisor: 60.003 Hz → 2 (30 fps). Rounding up gave 3 (20 fps, ~15 in
    // practice with timer slack) — the live wallpaper visibly stuttered.
    let cap = WALLPAPER_MAX_FPS * 1000;
    ((refresh_mhz + cap / 2) / cap).max(1)
}

/// Number of display vblanks between consecutive animated wallpaper updates for `mode`.
/// - `Eco`: ~30 fps (2 at 60 Hz, 3 at 75 Hz, 4 at 120 Hz, 5 at 144 Hz, 6 at 165 Hz).
/// - `Smooth`: 1 (every display vblank).
pub fn vblanks_per_wallpaper_frame_for_mode(refresh_mhz: u32, mode: WallpaperFps) -> u32 {
    match mode {
        WallpaperFps::Smooth => 1,
        WallpaperFps::Eco => vblanks_per_wallpaper_frame(refresh_mhz),
    }
}

/// Target time interval between live wallpaper frames in Eco mode (~30 fps).
pub fn wallpaper_frame_interval(refresh_mhz: u32) -> Duration {
    wallpaper_frame_interval_for_mode(refresh_mhz, WallpaperFps::Eco)
}

/// Target time interval between live wallpaper frames for a display with `refresh_mhz` milli-Hz
/// and the selected `WallpaperFps` mode.
pub fn wallpaper_frame_interval_for_mode(refresh_mhz: u32, mode: WallpaperFps) -> Duration {
    if refresh_mhz == 0 {
        let fps = match mode {
            WallpaperFps::Eco => WALLPAPER_MAX_FPS,
            WallpaperFps::Smooth => 60,
        };
        return Duration::from_nanos(1_000_000_000 / u64::from(fps) + 1);
    }
    let vblanks = u64::from(vblanks_per_wallpaper_frame_for_mode(refresh_mhz, mode));
    let frame_ns = 1_000_000_000_000u64 / u64::from(refresh_mhz);
    Duration::from_nanos(frame_ns.saturating_mul(vblanks))
}

/// Phase-locked frame rate pacer supporting `Eco` (~30 fps) and `Smooth` (display refresh rate).
#[derive(Debug, Default, Clone, Copy)]
pub struct WallpaperFramePacer {
    last_tick: Option<Duration>,
    next_due: Option<Duration>,
}

impl WallpaperFramePacer {
    const VBLANK_JITTER_TOLERANCE: Duration = Duration::from_micros(500);

    pub fn new() -> Self {
        Self::default()
    }

    /// Reset pacing state (called when resuming from pause, changing FPS mode, or toggling animation).
    pub fn reset(&mut self) {
        self.last_tick = None;
        self.next_due = None;
    }

    /// Check whether a live wallpaper frame should advance at presentation timestamp `now`
    /// in Eco mode (~30 fps).
    pub fn try_advance(&mut self, now: Duration, refresh_mhz: u32) -> Option<Duration> {
        self.try_advance_with_mode(now, refresh_mhz, WallpaperFps::Eco)
    }

    /// Check whether a live wallpaper frame should advance at presentation timestamp `now`
    /// under `mode` (`Eco` = ~30 fps, `Smooth` = every display vblank).
    pub fn try_advance_with_mode(
        &mut self,
        now: Duration,
        refresh_mhz: u32,
        mode: WallpaperFps,
    ) -> Option<Duration> {
        let interval = wallpaper_frame_interval_for_mode(refresh_mhz, mode);
        match (self.last_tick, self.next_due) {
            (None, _) => {
                self.last_tick = Some(now);
                self.next_due = Some(now + interval);
                Some(Duration::ZERO)
            }
            (Some(last), Some(due)) => {
                // Presentation targets are vblank-aligned but jitter by more than 0.5 ms; with a
                // tiny tolerance every second due tick was rejected and Eco ran at 20 fps on 60 Hz.
                // Half a refresh interval keeps the cadence locked to whole vblanks.
                let half_frame = if refresh_mhz > 0 {
                    Duration::from_nanos(500_000_000_000u64 / u64::from(refresh_mhz))
                } else {
                    Self::VBLANK_JITTER_TOLERANCE
                };
                if now + half_frame.max(Self::VBLANK_JITTER_TOLERANCE) < due {
                    return None;
                }
                let dt = now.saturating_sub(last);
                self.last_tick = Some(now);
                self.next_due = Some(if now >= due {
                    now + interval
                } else {
                    due + interval
                });
                Some(dt)
            }
            (Some(last), None) => {
                let dt = now.saturating_sub(last);
                self.last_tick = Some(now);
                self.next_due = Some(now + interval);
                Some(dt)
            }
        }
    }

    /// Remaining duration from `now` until the next live wallpaper tick is due in Eco mode.
    pub fn delay_until_next(&self, now: Duration, refresh_mhz: u32) -> Duration {
        self.delay_until_next_with_mode(now, refresh_mhz, WallpaperFps::Eco)
    }

    /// Remaining duration from `now` until the next live wallpaper tick is due under `mode`.
    pub fn delay_until_next_with_mode(
        &self,
        now: Duration,
        refresh_mhz: u32,
        mode: WallpaperFps,
    ) -> Duration {
        let interval = wallpaper_frame_interval_for_mode(refresh_mhz, mode);
        match self.next_due {
            Some(due) if due > now => due.saturating_sub(now),
            _ => interval,
        }
    }
}

/// Decoded static wallpaper RGBA8 image ready for GPU upload or Pixman CPU scaling.
#[derive(Debug)]
pub struct DecodedWallpaperImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Completion message sent from the background decode thread to the compositor event loop.
#[derive(Debug)]
pub struct WallpaperDecodeMessage {
    pub generation: u64,
    pub path: String,
    pub result: Result<Arc<DecodedWallpaperImage>, String>,
}

#[derive(Debug, Clone)]
struct GlesWallpaperImage {
    context_id: ContextId<GlesTexture>,
    sharp: GlesTexture,
    blurred: Option<GlesTexture>,
    size: Size<i32, BufferCoord>,
}

#[derive(Debug, Clone)]
enum WallpaperLayer {
    Live {
        kind: WallpaperKind,
        dark: bool,
    },
    Image {
        path: String,
        fit: WallpaperFit,
        dark: bool,
        generation: u64,
        cpu: Option<Arc<DecodedWallpaperImage>>,
        gles: Option<GlesWallpaperImage>,
    },
}

#[derive(Debug, Clone)]
struct OutputWallpaperIds {
    prev_primary: Id,
    prev_blur: Id,
    curr_primary: Id,
    curr_blur: Id,
}

impl OutputWallpaperIds {
    fn new() -> Self {
        Self {
            prev_primary: Id::new(),
            prev_blur: Id::new(),
            curr_primary: Id::new(),
            curr_blur: Id::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PixmanCacheKey {
    phys_size: (u32, u32),
    layer_tag: PixmanLayerTag,
    dark: bool,
    accent_rgb: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PixmanLayerTag {
    Live(u8),
    Image { generation: u64, fit: WallpaperFit },
}

#[derive(Debug)]
struct PixmanCachedBg {
    key: PixmanCacheKey,
    desktop: Option<MemoryRenderBuffer>,
    locked: Option<MemoryRenderBuffer>,
}

/// Cached last-rendered live wallpaper frame per output on GLES.
/// Avoids re-running fragment shaders on 60 fps UI frames when wallpaper state has not changed.
#[derive(Debug)]
struct GlesLiveFrameCache {
    context_id: ContextId<GlesTexture>,
    texture: GlesTexture,
    size: Size<i32, Physical>,
    state_hash: u64,
    /// `state_hash` without the time and the music: the same wallpaper with the same look.
    look_hash: u64,
    /// Every pixel was shaded; an adaptive frame is only shown while the picture moves.
    exact: bool,
    id: Id,
    commit: CommitCounter,
    /// Textures for adaptive frames, made with the first one; `None` inside: not possible here.
    shading: Option<Option<AdaptiveShading>>,
    /// Look and time of the last adaptive frame.
    adaptive_at: Option<(u64, f32)>,
}

/// An adaptive frame builds on the previous ones: after a longer step in time it starts anew.
const ADAPTIVE_MAX_STEP_SECS: f32 = 0.3;

/// Fast opaque texture-blit element for the cached last-rendered live wallpaper frame.
#[derive(Debug, Clone)]
pub struct CachedWallpaperElement {
    texture: GlesTexture,
    id: Id,
    commit: CommitCounter,
    area: Rectangle<i32, Logical>,
    phys_size: Size<i32, Physical>,
    zoom: f32,
}

/// When the wallpaper stands still, see `WallpaperManager::set_rest`.
#[derive(Debug)]
struct Rest {
    /// It is to stand still.
    hold: bool,
    /// Something of the desktop moves.
    motion: bool,
    /// How fast its time runs, 0 to 1.
    pace: f32,
    last: Option<Duration>,
    /// Frames with a newly shaded wallpaper that came late: up; in time: slowly down.
    late: u8,
    /// This graphics chip has no time for the wallpaper while the desktop moves.
    weak: bool,
    /// The wallpaper was shaded for the frame on its way to the screen.
    drew: bool,
}

impl Default for Rest {
    fn default() -> Self {
        Self { hold: false, motion: false, pace: 1.0, last: None, late: 0, weak: false, drew: false }
    }
}

/// The wallpaper comes to a stop and gets going again, in seconds.
const REST_IN: f32 = 0.16;
const REST_OUT: f32 = 1.1;
const WEAK_FROM: u8 = 24;

impl CachedWallpaperElement {
    pub fn new(
        texture: GlesTexture,
        id: Id,
        commit: CommitCounter,
        area: Rectangle<i32, Logical>,
        phys_size: Size<i32, Physical>,
    ) -> Self {
        Self {
            texture,
            id,
            commit,
            area,
            phys_size,
            zoom: 1.0,
        }
    }

    /// Drawn larger than the screen, about its middle.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom;
    }
}

fn zoomed(r: Rectangle<i32, Physical>, zoom: f32) -> Rectangle<i32, Physical> {
    if zoom <= 1.0 {
        return r;
    }
    let grow = |len: i32| (f64::from(len) * (f64::from(zoom) - 1.0) / 2.0).round() as i32;
    let (dx, dy) = (grow(r.size.w), grow(r.size.h));
    Rectangle::new((r.loc.x - dx, r.loc.y - dy).into(), (r.size.w + 2 * dx, r.size.h + 2 * dy).into())
}

impl Element for CachedWallpaperElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        if self.phys_size.w > 0 && self.phys_size.h > 0 {
            zoomed(Rectangle::new(self.area.loc.to_physical_precise_round(scale), self.phys_size), self.zoom)
        } else {
            zoomed(self.area.to_physical_precise_round(scale), self.zoom)
        }
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
    }

    fn alpha(&self) -> f32 {
        1.0
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for CachedWallpaperElement {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        let Some(gles_frame) = R::frame_as_gles_mut(frame) else {
            return Ok(());
        };
        gles_frame
            .render_texture_from_to(
                &self.texture,
                src,
                dst,
                damage,
                opaque_regions,
                Transform::Normal,
                1.0,
                None,
                &[],
            )
            .map_err(R::map_gles_error)
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// GPU texture render element for a static wallpaper image using `WALLPAPER_IMAGE_TEX_SHADER`.
#[derive(Debug, Clone)]
pub struct WallpaperImageElement {
    texture: GlesTexture,
    program: GlesTexProgram,
    id: Id,
    commit: CommitCounter,
    area: Rectangle<i32, Logical>,
    phys_size: Size<i32, Physical>,
    fit: WallpaperFit,
    bg_color: [f32; 3],
    dim: f32,
    alpha: f32,
    opaque: bool,
    zoom: f32,
}

impl WallpaperImageElement {
    /// Drawn larger than the screen, about its middle.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        texture: GlesTexture,
        program: GlesTexProgram,
        id: Id,
        commit: CommitCounter,
        area: Rectangle<i32, Logical>,
        phys_size: Size<i32, Physical>,
        fit: WallpaperFit,
        bg_color: [f32; 3],
        dim: f32,
        alpha: f32,
        opaque: bool,
    ) -> Self {
        Self {
            texture,
            program,
            id,
            commit,
            area,
            phys_size,
            fit,
            bg_color,
            dim,
            alpha,
            opaque,
            zoom: 1.0,
        }
    }
}

impl Element for WallpaperImageElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        if self.phys_size.w > 0 && self.phys_size.h > 0 {
            zoomed(Rectangle::new(self.area.loc.to_physical_precise_round(scale), self.phys_size), self.zoom)
        } else {
            zoomed(self.area.to_physical_precise_round(scale), self.zoom)
        }
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.opaque && self.alpha >= 0.999 {
            OpaqueRegions::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
        } else {
            OpaqueRegions::default()
        }
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for WallpaperImageElement {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        let Some(gles_frame) = R::frame_as_gles_mut(frame) else {
            return Ok(());
        };
        let tex_size = self.texture.size();
        let fit_out = if self.phys_size.w > 0 && self.phys_size.h > 0 {
            (self.phys_size.w as u32, self.phys_size.h as u32)
        } else {
            (dst.size.w.max(1) as u32, dst.size.h.max(1) as u32)
        };
        let fit_geo = compute_image_fit(
            (tex_size.w.max(1) as u32, tex_size.h.max(1) as u32),
            fit_out,
            self.fit,
        );
        let uniforms = [
            Uniform::new("u_uv_scale", fit_geo.uv_scale),
            Uniform::new("u_uv_offset", fit_geo.uv_offset),
            Uniform::new("u_bg_color", self.bg_color),
            Uniform::new("u_dim", self.dim),
        ];
        gles_frame
            .render_texture_from_to(
                &self.texture,
                src,
                dst,
                damage,
                opaque_regions,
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

/// Manages live shader wallpapers, asynchronously decoded static image wallpapers,
/// 400 ms crossfades, per-wallpaper 600–900 ms lock/unlock transitions with distinct unlock breath,
/// eco (30 fps) / smooth (display refresh) pacing, Pixman dual-frame crossfade caching,
/// and offscreen texture rendering (for Overview thumbnails).
#[derive(Debug)]
pub struct WallpaperManager {
    current: WallpaperLayer,
    previous: Option<WallpaperLayer>,
    crossfade: Option<Tween>,
    lock_morph: f32,
    lock_target: f32,
    unlock_breath: f32,
    unlock_burst: f32,
    lock_transition: Option<LockTransition>,
    /// What the lock morph currently shows: lock screen, overview or app menu (each has its own
    /// look). Weights `[lock, overview, menu]` glide toward the active view (sum = 1) so switching
    /// overview ↔ menu cross-blends; with no view active the last one stays for the fade-out.
    view: WallpaperView,
    view_w: [f32; 3],
    view_last: Option<Duration>,

    desired_live: WallpaperKind,
    desired_dark: bool,
    desired_accent: Accent,
    accent_from: [f32; 3],
    accent_to: [f32; 3],
    accent_current: [f32; 3],
    accent_tween: Option<Tween>,
    desired_image_path: String,
    desired_fit: WallpaperFit,
    animate_wallpaper: bool,
    wallpaper_fps: WallpaperFps,
    animations_enabled: bool,
    audio_reactive_enabled: bool,
    effects_auto_off: bool,

    live_time: f32,
    pacer: WallpaperFramePacer,
    live_paused: bool,
    audio_reactor: Option<AudioReactor>,
    audio_bands: AudioBands,
    /// Second-order smoother state per band (`level, bass, mid, high`): value and velocity.
    audio_pos: [f32; 4],
    audio_vel: [f32; 4],
    /// `live_time` of the last four bass beats (newest first), the bass dip/peak around it and whether
    /// the detector is armed for the next beat.
    beat_times: [f32; 4],
    beat_trough: f32,
    beat_peak: f32,
    bass_time: f32,
    beat_armed: bool,

    decode_gen: u64,
    decode_in_flight: Option<u64>,
    decode_tx: Option<channel::Sender<WallpaperDecodeMessage>>,
    max_output_size: (u32, u32),

    output_ids: HashMap<String, OutputWallpaperIds>,
    live_cache: HashMap<String, GlesLiveFrameCache>,
    rest: Rest,
    /// Outputs whose wallpaper is behind a maximized or fullscreen window.
    covered: HashSet<String>,
    pixman_cache: HashMap<String, PixmanCachedBg>,
    has_rendered_once: bool,
    pixman_mode: bool,

    /// Effective frosted-glass level of app windows (0 = off).
    glass_level: u8,
    /// Blurred wallpaper per output for glass windows (GLES only).
    mica: HashMap<String, MicaCache>,
    /// When a glass window was last drawn on each output.
    mica_demand: HashMap<String, Instant>,
}

/// One output's blurred wallpaper for glass windows and the state it was built from.
#[derive(Debug)]
struct MicaCache {
    targets: MicaTargets,
    key: u64,
    built: bool,
    built_at: Instant,
    generation: u64,
}

impl Default for WallpaperManager {
    fn default() -> Self {
        Self::new(&Appearance::default(), None)
    }
}

impl WallpaperManager {
    pub fn new(
        appearance: &Appearance,
        decode_tx: Option<channel::Sender<WallpaperDecodeMessage>>,
    ) -> Self {
        let live_kind = map_live_wallpaper(appearance.wallpaper);
        let accent_rgb = accent_from_rgb(appearance.accent.wallpaper_rgb());
        let mut mgr = Self {
            current: WallpaperLayer::Live {
                kind: live_kind,
                dark: appearance.dark,
            },
            previous: None,
            crossfade: None,
            lock_morph: 0.0,
            lock_target: 0.0,
            unlock_breath: 0.0,
            unlock_burst: 0.0,
            lock_transition: None,
            view: WallpaperView::Lock,
            view_w: [1.0, 0.0, 0.0],
            view_last: None,
            desired_live: live_kind,
            desired_dark: appearance.dark,
            desired_accent: appearance.accent,
            accent_from: accent_rgb,
            accent_to: accent_rgb,
            accent_current: accent_rgb,
            accent_tween: None,
            desired_image_path: String::new(),
            desired_fit: appearance.wallpaper_fit,
            animate_wallpaper: appearance.animate_wallpaper,
            wallpaper_fps: appearance.wallpaper_fps,
            animations_enabled: appearance.animations,
            audio_reactive_enabled: appearance.wallpaper_audio_reactive,
            effects_auto_off: appearance.effects_auto_off,
            live_time: WALLPAPER_STATIC_TIME_SECS,
            pacer: WallpaperFramePacer::new(),
            live_paused: false,
            audio_reactor: None,
            audio_bands: AudioBands::ZERO,
            audio_pos: [0.0; 4],
            audio_vel: [0.0; 4],
            beat_times: [-1.0e4; 4],
            beat_trough: 0.0,
            beat_peak: 0.0,
            bass_time: 0.0,
            beat_armed: true,
            decode_gen: 0,
            decode_in_flight: None,
            decode_tx,
            max_output_size: (1920, 1080),
            output_ids: HashMap::new(),
            live_cache: HashMap::new(),
            rest: Rest::default(),
            covered: HashSet::new(),
            pixman_cache: HashMap::new(),
            has_rendered_once: false,
            pixman_mode: false,
            glass_level: appearance.effective_window_transparency(),
            mica: HashMap::new(),
            mica_demand: HashMap::new(),
        };
        let trimmed = appearance.wallpaper_image.trim();
        if !trimmed.is_empty() {
            mgr.desired_image_path = trimmed.to_string();
            mgr.spawn_image_decode(trimmed.to_string());
        }
        mgr.sync_audio_reactor();
        mgr
    }

    /// Update the maximum known physical output resolution (used for downscaling large images).
    pub fn update_max_output_size(&mut self, size: (u32, u32)) {
        let w = size.0.clamp(1, MAX_DECODE_WIDTH);
        let h = size.1.clamp(1, MAX_DECODE_HEIGHT);
        if w > self.max_output_size.0 || h > self.max_output_size.1 {
            self.max_output_size = (self.max_output_size.0.max(w), self.max_output_size.1.max(h));
        }
    }

    /// Apply updated `Appearance` settings live (from `favor.toml` hot-reload).
    pub fn apply_appearance(&mut self, appearance: &Appearance, now: Duration) -> bool {
        let new_live = map_live_wallpaper(appearance.wallpaper);
        let new_dark = appearance.dark;
        let new_accent = appearance.accent;
        let new_path = appearance.wallpaper_image.trim().to_string();
        let new_fit = appearance.wallpaper_fit;
        let new_animate = appearance.animate_wallpaper;
        let new_fps = appearance.wallpaper_fps;
        let new_anims = appearance.animations;
        let new_audio_reactive = appearance.wallpaper_audio_reactive;
        let new_effects_auto_off = appearance.effects_auto_off;

        let glass = appearance.effective_window_transparency();
        let glass_changed = glass != self.glass_level;
        if glass_changed {
            self.glass_level = glass;
            if glass == 0 {
                // Free the blur textures while glass is off.
                self.mica.clear();
                self.mica_demand.clear();
            }
        }

        let changed = new_live != self.desired_live
            || new_dark != self.desired_dark
            || new_accent != self.desired_accent
            || new_path != self.desired_image_path
            || new_fit != self.desired_fit
            || new_animate != self.animate_wallpaper
            || new_fps != self.wallpaper_fps
            || new_anims != self.animations_enabled
            || new_audio_reactive != self.audio_reactive_enabled
            || new_effects_auto_off != self.effects_auto_off;
        if !changed {
            return glass_changed;
        }

        self.animations_enabled = new_anims;
        self.audio_reactive_enabled = new_audio_reactive;
        self.effects_auto_off = new_effects_auto_off;
        if !new_anims {
            self.finish_transitions_immediately();
        }

        if new_accent != self.desired_accent {
            self.desired_accent = new_accent;
            let target_rgb = accent_from_rgb(new_accent.wallpaper_rgb());
            if self.animations_enabled && self.has_rendered_once {
                self.accent_from = self.accent_current;
                self.accent_to = target_rgb;
                self.accent_tween = Some(Tween::new(
                    now,
                    WALLPAPER_CROSSFADE_DURATION,
                    0.0,
                    1.0,
                    Easing::EaseInOutCubic,
                ));
            } else {
                self.accent_from = target_rgb;
                self.accent_to = target_rgb;
                self.accent_current = target_rgb;
                self.accent_tween = None;
            }
        }

        if new_animate != self.animate_wallpaper {
            self.animate_wallpaper = new_animate;
            self.pacer.reset();
            if !new_animate {
                self.live_time = WALLPAPER_STATIC_TIME_SECS;
            }
        }
        if new_fps != self.wallpaper_fps {
            self.wallpaper_fps = new_fps;
            self.pacer.reset();
        }

        let prev_path = self.desired_image_path.clone();
        self.desired_live = new_live;
        self.desired_dark = new_dark;
        self.desired_image_path = new_path.clone();
        self.desired_fit = new_fit;

        if new_path.is_empty() {
            // Cancel any in-flight image decode and transition to live shader.
            self.decode_gen = self.decode_gen.wrapping_add(1);
            self.decode_in_flight = None;
            let target = WallpaperLayer::Live {
                kind: new_live,
                dark: new_dark,
            };
            let need_switch = match &self.current {
                WallpaperLayer::Live { kind, dark } => *kind != new_live || *dark != new_dark,
                WallpaperLayer::Image { .. } => true,
            };
            if need_switch {
                self.transition_to(target, now);
            }
        } else if new_path != prev_path {
            // Start async decode for the new static image; keep current wallpaper visible until ready.
            self.spawn_image_decode(new_path);
        } else if let WallpaperLayer::Image { fit, dark, .. } = &mut self.current {
            // Same image path; update fit mode and letterbox theme immediately.
            *fit = new_fit;
            *dark = new_dark;
        } else if self.decode_in_flight.is_none() {
            // Previously fell back to live wallpaper because the image failed; update live fallback.
            let target = WallpaperLayer::Live {
                kind: new_live,
                dark: new_dark,
            };
            self.transition_to(target, now);
        }

        self.sync_audio_reactor();
        true
    }

    /// Handle completion of a background static image decode.
    pub fn on_image_decoded(&mut self, msg: WallpaperDecodeMessage, now: Duration) -> bool {
        if msg.generation != self.decode_gen {
            debug!(
                gen = msg.generation,
                current = self.decode_gen,
                "Ignoring stale wallpaper decode result"
            );
            return false;
        }
        self.decode_in_flight = None;

        match msg.result {
            Ok(decoded) => {
                info!(
                    path = %msg.path,
                    width = decoded.width,
                    height = decoded.height,
                    "Loaded static wallpaper image"
                );
                let next = WallpaperLayer::Image {
                    path: msg.path,
                    fit: self.desired_fit,
                    dark: self.desired_dark,
                    generation: msg.generation,
                    cpu: Some(decoded),
                    gles: None,
                };
                if self.has_rendered_once {
                    self.transition_to(next, now);
                } else {
                    self.previous = None;
                    self.crossfade = None;
                    self.current = next;
                }
                self.sync_audio_reactor();
                true
            }
            Err(err) => {
                warn!(path = %msg.path, %err, "Failed to load static wallpaper image, falling back to live wallpaper");
                let fallback = WallpaperLayer::Live {
                    kind: self.desired_live,
                    dark: self.desired_dark,
                };
                let need_switch = match &self.current {
                    WallpaperLayer::Live { kind, dark } => {
                        *kind != self.desired_live || *dark != self.desired_dark
                    }
                    WallpaperLayer::Image { .. } => true,
                };
                if need_switch {
                    self.transition_to(fallback, now);
                }
                self.sync_audio_reactor();
                true
            }
        }
    }

    /// Active live wallpaper kind (or desired live kind when showing a static image).
    fn active_live_kind(&self) -> WallpaperKind {
        match &self.current {
            WallpaperLayer::Live { kind, .. } => *kind,
            WallpaperLayer::Image { .. } => self.desired_live,
        }
    }

    /// Which full-screen view the lock morph belongs to (call before [`Self::set_lock_active`]).
    pub fn set_view(&mut self, view: WallpaperView) -> bool {
        if self.view == view {
            return false;
        }
        self.view = view;
        // Entering from the desktop: take the new look at once, nothing to blend from.
        if self.lock_morph < 0.002 || !self.animations_enabled {
            self.view_w = view.weights();
        }
        true
    }

    /// Wallpaper shader weights of the lock-screen, overview and menu looks.
    pub fn view_weights(&self) -> [f32; 3] {
        let m = self.lock_morph;
        [m * self.view_w[0], m * self.view_w[1], m * self.view_w[2]]
    }

    /// Set whether lock screen or overview transition (`lock = 1.0`) is active.
    pub fn set_lock_active(&mut self, active: bool, now: Duration) -> bool {
        let target = if active { 1.0_f32 } else { 0.0_f32 };
        if (self.lock_target - target).abs() < 1e-4 {
            return false;
        }
        self.lock_target = target;
        if self.animations_enabled && self.has_rendered_once {
            let kind = self.active_live_kind();
            let tr = if self.pixman_mode {
                LockTransition::start_with_duration(
                    kind,
                    self.lock_morph,
                    active,
                    now,
                    PIXMAN_LOCK_CROSSFADE_DURATION,
                )
            } else {
                LockTransition::start(kind, self.lock_morph, active, now)
            };
            let sample = tr.sample();
            self.lock_morph = sample.lock;
            self.unlock_breath = sample.unlock;
            self.unlock_burst = sample.burst;
            self.lock_transition = if tr.is_finished() { None } else { Some(tr) };
        } else {
            self.lock_morph = target;
            self.unlock_breath = 0.0;
            self.unlock_burst = 0.0;
            self.lock_transition = None;
        }
        true
    }

    /// True while a 400 ms crossfade/accent tween or 600–900 ms lock/unlock transition is running.
    pub fn has_transition_animations(&self) -> bool {
        self.crossfade.is_some()
            || self.accent_tween.is_some()
            || self.lock_transition.is_some()
            || self.view_w != self.view.weights()
    }

    /// Current interpolated normalized RGB accent colour passed to live wallpaper shaders.
    pub fn current_accent_rgb(&self) -> [f32; 3] {
        self.accent_current
    }

    /// Current live wallpaper FPS mode (`Eco` or `Smooth`).
    pub fn wallpaper_fps(&self) -> WallpaperFps {
        self.wallpaper_fps
    }

    /// Number of vblanks between consecutive live wallpaper frames for `refresh_mhz`.
    pub fn vblanks_per_frame(&self, refresh_mhz: u32) -> u32 {
        vblanks_per_wallpaper_frame_for_mode(refresh_mhz, self.wallpaper_fps)
    }

    /// True if continuous live shader animation is enabled and a live shader is currently visible.
    pub fn is_live_animating(&self) -> bool {
        if !self.animate_wallpaper {
            return false;
        }
        matches!(self.current, WallpaperLayer::Live { .. })
            || matches!(self.previous, Some(WallpaperLayer::Live { .. }))
    }

    /// `motion`: something of the desktop moves. The wallpaper then comes to a gentle stop, in full
    /// sharpness, and the graphics chip is there for what moves; so it does while something lies
    /// over it (`behind`). On screens under fingers (`touch`) and on chips too weak for both.
    pub fn set_rest(&mut self, motion: bool, behind: bool, touch: bool) {
        self.rest.motion = motion;
        self.rest.hold = (motion || behind) && self.gives_way(touch);
    }

    /// The looks behind the overview and the menu wait until nothing moves.
    pub fn look_waits(&self) -> bool {
        self.rest.hold && self.rest.motion
    }

    /// Whether the wallpaper steps back for what moves at all.
    pub fn gives_way(&self, touch: bool) -> bool {
        touch || self.rest.weak
    }

    /// The lock screen's look, whole or on its way in or out.
    pub fn is_locked_look(&self) -> bool {
        self.view == WallpaperView::Lock && (self.lock_target > 0.0 || self.lock_morph > 0.002)
    }

    /// Stands still, and nothing on the desktop will set it going by itself.
    pub fn is_resting(&self) -> bool {
        self.rest.hold && !self.rest.motion && self.rest.pace <= 0.0 && !self.has_transition_animations()
    }

    /// A frame reached the screen, `late`: after the refresh it was made for.
    pub fn frame_shown(&mut self, late: bool) {
        let r = &mut self.rest;
        // Only movement with a newly shaded wallpaper tells whether there is time for both.
        if std::mem::take(&mut r.drew) && r.motion {
            r.late = if late { (r.late + 4).min(64) } else { r.late.saturating_sub(1) };
            r.weak |= r.late >= WEAK_FROM;
        }
    }

    /// Moves the pace on; how fast the wallpaper's time runs now.
    fn rest_pace(&mut self, now: Duration) -> f32 {
        let r = &mut self.rest;
        let dt = r.last.map_or(0.0, |t| now.saturating_sub(t).as_secs_f32()).min(0.1);
        r.last = Some(now);
        r.pace = if r.hold { r.pace - dt / REST_IN } else { r.pace + dt / REST_OUT }.clamp(0.0, 1.0);
        r.pace * r.pace * (3.0 - 2.0 * r.pace)
    }

    /// Nothing moves (any more): the frame that stays on screen gets every pixel shaded.
    fn at_rest(&self) -> bool {
        (!self.is_live_animating() || self.live_paused) && !self.has_transition_animations()
    }

    /// Tells whether a maximized or fullscreen window hides the wallpaper of `output_name`. Its
    /// last frame is then kept while other monitors go on: windows drawing over it must not pay
    /// for a wallpaper nobody sees.
    pub fn set_covered(&mut self, output_name: &str, covered: bool) {
        if !covered {
            self.covered.remove(output_name);
        } else if !self.covered.contains(output_name) {
            self.covered.insert(output_name.to_string());
        }
    }

    /// The kept live frame of `output_name`, if it is (still) the one to show.
    fn live_frame(
        &self,
        key: &str,
        covered: bool,
        ctx: &ContextId<GlesTexture>,
        size: Size<i32, Physical>,
        state_hash: u64,
        look_hash: u64,
    ) -> Option<&GlesLiveFrameCache> {
        self.live_cache.get(key).filter(|c| {
            c.context_id == *ctx
                && c.size == size
                && (c.state_hash == state_hash || (c.look_hash == look_hash && covered))
        })
    }

    /// True when the background PipeWire audio capture should be active.
    pub fn should_run_audio_reactor(&self) -> bool {
        self.audio_reactive_enabled
            && !self.effects_auto_off
            && !self.pixman_mode
            && self.animate_wallpaper
            && !self.live_paused
            && self.has_live_layer()
    }

    /// Current smoothed audio bands passed to live wallpaper shaders.
    /// `u_audio` bands followed by `u_beats` ages.
    fn audio_uniform(&self) -> [f32; 9] {
        let b = self.audio_bands.as_array();
        let age = |t: f32| (self.live_time - t).clamp(0.0, 99.0);
        let a = self.beat_times.map(age);
        [b[0], b[1], b[2], b[3], a[0], a[1], a[2], a[3], self.bass_time]
    }

    pub fn audio_bands(&self) -> AudioBands {
        self.audio_bands
    }

    /// True while the background audio capture thread is running.
    pub fn is_audio_reactor_running(&self) -> bool {
        self.audio_reactor.is_some()
    }

    fn sync_audio_reactor(&mut self) {
        if self.should_run_audio_reactor() {
            if self.audio_reactor.is_none() {
                self.audio_reactor = AudioReactor::start();
            }
        } else {
            if let Some(mut reactor) = self.audio_reactor.take() {
                reactor.stop();
            }
            if !self.animate_wallpaper
                || self.effects_auto_off
                || self.pixman_mode
                || !self.has_live_layer()
                || !self.animations_enabled
            {
                self.audio_bands = AudioBands::ZERO;
            }
        }
    }

    /// Current lock/overview transition progress in `0.0..=1.0`.
    pub fn lock_morph(&self) -> f32 {
        self.lock_morph
    }

    /// Current asymmetric unlock breath impulse in `0.0..=1.0`.
    pub fn unlock_breath(&self) -> f32 {
        self.unlock_breath
    }

    /// Remaining delay until the next live wallpaper tick under the active FPS mode.
    pub fn delay_until_next_live_frame(&self, now: Duration, refresh_mhz: u32) -> Duration {
        self.pacer
            .delay_until_next_with_mode(now, refresh_mhz, self.wallpaper_fps)
    }

    /// Advance crossfade, lock/unlock transition, and (when unpaused & due) live wallpaper `time`.
    /// Returns `true` if any wallpaper visual state changed.
    pub fn advance(&mut self, now: Duration, refresh_mhz: u32, live_paused: bool) -> bool {
        let mut progressed = false;

        if let Some(tween) = self.crossfade.as_mut() {
            if tween.advance(now) {
                progressed = true;
            }
            if tween.is_finished() {
                self.crossfade = None;
                self.previous = None;
                self.sync_audio_reactor();
                progressed = true;
            }
        }

        if let Some(tween) = self.accent_tween.as_mut() {
            if tween.advance(now) {
                let k = tween.value().clamp(0.0, 1.0) as f32;
                self.accent_current = lerp_rgb(self.accent_from, self.accent_to, k);
                progressed = true;
            }
            if tween.is_finished() {
                self.accent_current = self.accent_to;
                self.accent_from = self.accent_to;
                self.accent_tween = None;
                progressed = true;
            }
        }

        // The looks behind the overview and the menu wait for what moves; the lock screen does not.
        if self.look_waits() && !self.is_locked_look() {
            let dt = self.view_last.map_or(Duration::ZERO, |t| now.saturating_sub(t));
            if let Some(tr) = self.lock_transition.as_mut() {
                tr.wait(dt);
            }
        }
        let target_w = self.view.weights();
        if self.view_w != target_w {
            let dt = self.view_last.map(|t| now.saturating_sub(t).as_secs_f32()).unwrap_or(0.0).min(0.1);
            let k = 1.0 - (-dt / VIEW_BLEND_TAU).exp();
            let mut done = true;
            for i in 0..3 {
                self.view_w[i] += (target_w[i] - self.view_w[i]) * k;
                if (self.view_w[i] - target_w[i]).abs() > 0.004 {
                    done = false;
                }
            }
            if done {
                self.view_w = target_w;
            }
            progressed = true;
        }
        self.view_last = Some(now);

        if let Some(tr) = self.lock_transition.as_mut() {
            if tr.advance(now) {
                let sample = tr.sample();
                self.lock_morph = sample.lock;
                self.unlock_breath = sample.unlock;
                self.unlock_burst = sample.burst;
                progressed = true;
            }
            if tr.is_finished() {
                self.lock_morph = self.lock_target;
                self.unlock_breath = 0.0;
                self.unlock_burst = 0.0;
                self.lock_transition = None;
                progressed = true;
            }
        }

        if !self.is_live_animating() || live_paused {
            if !self.live_paused {
                self.live_paused = true;
                self.pacer.reset();
                self.sync_audio_reactor();
            }
            if !self.is_live_animating() && self.audio_bands != AudioBands::ZERO {
                self.audio_bands = AudioBands::ZERO;
                self.audio_pos = [0.0; 4];
                self.audio_vel = [0.0; 4];
                progressed = true;
            }
            return progressed;
        }

        if self.live_paused {
            self.live_paused = false;
            self.pacer.reset();
            self.sync_audio_reactor();
        }

        let pace = self.rest_pace(now);
        if pace <= 0.0 && self.rest.hold {
            self.pacer.reset();
            return progressed;
        }

        if let Some(dt) = self
            .pacer
            .try_advance_with_mode(now, refresh_mhz, self.wallpaper_fps)
        {
            let dt_secs = dt.as_secs_f32().min(MAX_ANIM_DT_SECS);
            let next_audio = if let Some(reactor) = self.audio_reactor.as_ref() {
                reactor.latest()
            } else if !self.audio_bands.is_silent() {
                self.audio_bands.decay_toward_zero(dt_secs)
            } else {
                AudioBands::ZERO
            };
            // Second-order smoothing per frame (critically damped: no overshoot): each value
            // starts and stops moving gently instead of snapping, yet reaches the target in ~0.1 s.
            let next_audio = {
                let target = next_audio.as_array();
                let mut out = [0.0f32; 4];
                let w = AUDIO_SMOOTH_OMEGA;
                let steps = ((dt_secs / 0.002).ceil() as u32).clamp(1, 64);
                let h = dt_secs / steps as f32;
                for k in 0..4 {
                    let (mut x, mut v) = (self.audio_pos[k], self.audio_vel[k]);
                    for _ in 0..steps {
                        v += (w * w * (target[k] - x) - 2.0 * w * v) * h;
                        x += v * h;
                    }
                    if target[k] == 0.0 && x.abs() < 0.002 && v.abs() < 0.02 {
                        (x, v) = (0.0, 0.0);
                    }
                    self.audio_pos[k] = x;
                    self.audio_vel[k] = v;
                    out[k] = x.clamp(0.0, 1.0);
                }
                AudioBands { level: out[0], bass: out[1], mid: out[2], high: out[3] }
            };
            // Time runs at a steady pace: speeding it up with the music slid every wave sideways
            // on each beat. Music only lifts and lights things in the shaders.
            if dt_secs > 0.0 {
                self.live_time += dt_secs * pace;
                progressed = true;
            }
            // Bass beats: a rise from the last dip, armed again as soon as the bass falls back a
            // little from its peak, so hits on top of a held bass count too. At most one per 0.14 s.
            let b = next_audio.bass;
            let since = self.live_time - self.beat_times[0];
            // The bass clock runs at the held bass (100 %) and each beat kicks it up to 150 %,
            // springing straight back.
            let kick = (-since.max(0.0) * 7.0).exp();
            self.bass_time += b * (1.0 + 0.5 * kick) * dt_secs;
            if self.beat_armed {
                self.beat_trough = self.beat_trough.min(b);
                if b > 0.18 && b - self.beat_trough > 0.08 && since > 0.14 {
                    self.beat_times.rotate_right(1);
                    self.beat_times[0] = self.live_time;
                    self.beat_armed = false;
                    self.beat_peak = b;
                    progressed = true;
                }
            } else {
                self.beat_peak = self.beat_peak.max(b);
                if b < self.beat_peak - 0.05 {
                    self.beat_armed = true;
                    self.beat_trough = b;
                }
            }
            if next_audio != self.audio_bands {
                self.audio_bands = next_audio;
                progressed = true;
            }
        }

        progressed
    }

    /// Stable hashes of the visual state that determines a cached live wallpaper frame: of all of
    /// it, and of its look alone (without the time and the music).
    fn compute_live_frame_hash(
        &self,
        phys_size: Size<i32, Physical>,
        live_time: f32,
        crossfade_alpha: f32,
        has_prev: bool,
    ) -> (u64, u64) {
        /// Where the time and the music are in `vals`.
        const MOVING: std::ops::Range<usize> = 2..4;
        let mut vals = [0u64; 28];
        let mut n = 0usize;
        let mut push = |v: u64| {
            vals[n] = v;
            n += 1;
        };
        push(phys_size.w as u64);
        push(phys_size.h as u64);
        push(live_time.to_bits() as u64);
        push(self.audio_bands.pack_u64());
        push(self.lock_morph.to_bits() as u64);
        push(self.unlock_breath.to_bits() as u64);
        push(self.unlock_burst.to_bits() as u64);
        for w in self.view_w {
            push(w.to_bits() as u64);
        }
        push(self.accent_current[0].to_bits() as u64);
        push(self.accent_current[1].to_bits() as u64);
        push(self.accent_current[2].to_bits() as u64);
        push(crossfade_alpha.to_bits() as u64);
        match &self.current {
            WallpaperLayer::Live { kind, dark } => {
                push(1);
                push(live_wallpaper_cache_key(*kind) as u64);
                push(u64::from(*dark));
            }
            WallpaperLayer::Image {
                generation,
                fit,
                dark,
                ..
            } => {
                push(2);
                push(*generation);
                push((*fit as u64) | (u64::from(*dark) << 8));
            }
        }
        if has_prev {
            match self.previous.as_ref() {
                Some(WallpaperLayer::Live { kind, dark }) => {
                    push(1);
                    push(live_wallpaper_cache_key(*kind) as u64);
                    push(u64::from(*dark));
                }
                Some(WallpaperLayer::Image {
                    generation,
                    fit,
                    dark,
                    ..
                }) => {
                    push(2);
                    push(*generation);
                    push((*fit as u64) | (u64::from(*dark) << 8));
                }
                None => push(0),
            }
        }
        let state = hash_u64s(&vals[..n]);
        vals[MOVING].fill(0);
        (state, hash_u64s(&vals[..n]))
    }

    /// Effective frosted-glass level of app windows (0 = off).
    pub fn glass_level(&self) -> u8 {
        self.glass_level
    }

    /// True while a live wallpaper or wallpaper transition is actively changing frames.
    pub fn wallpaper_animating(&self) -> bool {
        self.is_live_animating() || self.has_transition_animations()
    }

    /// The blurred wallpaper of `output_name` for glass windows, when built on GPU context `ctx`.
    pub fn mica_frame(&self, output_name: &str, ctx: &ContextId<GlesTexture>) -> Option<MicaFrame> {
        let m = self.mica.get(output_name)?;
        (self.glass_level > 0 && m.built && m.targets.context_id == *ctx).then(|| MicaFrame {
            context_id: m.targets.context_id.clone(),
            texture: m.targets.out.clone(),
            generation: m.generation,
        })
    }

    /// A glass window was drawn on `output_name`: keep its blur following an animated wallpaper.
    pub fn note_glass_demand(&mut self, output_name: &str) {
        self.mica_demand.insert(output_name.to_string(), Instant::now());
    }

    /// Hash of everything that changes the wallpaper under glass windows (not the lock/overview
    /// look: the glass always shows the plain desktop wallpaper).
    fn mica_key(&self, size: Size<i32, Physical>) -> u64 {
        fn tag(layer: &WallpaperLayer) -> [u64; 4] {
            match layer {
                WallpaperLayer::Live { kind, dark } => [1, live_wallpaper_cache_key(*kind) as u64, u64::from(*dark), 0],
                WallpaperLayer::Image { generation, fit, dark, gles, cpu, .. } => [
                    2,
                    *generation,
                    (*fit as u64) | (u64::from(*dark) << 8),
                    u64::from(gles.is_some()) | (u64::from(cpu.is_some()) << 1),
                ],
            }
        }
        let crossfade = self.crossfade.map(|t| t.value().clamp(0.0, 1.0) as f32).unwrap_or(1.0);
        let has_prev = self.previous.is_some() && crossfade < 0.999;
        let live_time = if self.animate_wallpaper { self.live_time } else { WALLPAPER_STATIC_TIME_SECS };
        let mut v: Vec<u64> = vec![size.w as u64, size.h as u64, crossfade.to_bits() as u64];
        if self.has_live_layer() {
            v.push(live_time.to_bits() as u64);
            v.extend(self.accent_current.map(|c| c.to_bits() as u64));
        }
        v.extend(tag(&self.current));
        if has_prev {
            if let Some(prev) = self.previous.as_ref() {
                v.extend(tag(prev));
            }
        }
        hash_u64s(&v)
    }

    /// Builds or refreshes the blurred wallpaper for glass windows on `output_name` (see
    /// [`crate::blur::mica_action`]); nothing happens while glass is off or the state is unchanged.
    fn prepare_mica(
        &mut self,
        gles: &mut GlesRenderer,
        shader_cache: &mut ShaderCache,
        blur_prog: Option<&GlesTexProgram>,
        output_name: &str,
        output_phys_size: Size<i32, Physical>,
    ) {
        if self.glass_level == 0 || output_phys_size.w <= 0 || output_phys_size.h <= 0 {
            return;
        }
        let Some(blur_prog) = blur_prog else { return };
        let size = mica_texture_size(output_phys_size);
        let ctx = gles.context_id();
        let key = self.mica_key(size);
        let usable = self
            .mica
            .get(output_name)
            .filter(|m| m.targets.context_id == ctx && m.targets.size == size);
        let cached_key = usable.and_then(|m| m.built.then_some(m.key));
        let since_build = usable.map(|m| m.built_at.elapsed()).unwrap_or(Duration::MAX);
        let animating = self.is_live_animating() || self.has_transition_animations();
        let demanded = self
            .mica_demand
            .get(output_name)
            .is_some_and(|t| t.elapsed() <= MICA_DEMAND_HOLD);
        if mica_action(cached_key, since_build, key, animating, demanded) == MicaAction::Keep {
            return;
        }

        let mut entry = match self.mica.remove(output_name) {
            Some(m) if m.targets.context_id == ctx && m.targets.size == size => m,
            _ => match MicaTargets::new(gles, size) {
                Ok(targets) => MicaCache { targets, key: 0, built: false, built_at: Instant::now(), generation: 0 },
                Err(err) => {
                    warn!("Failed to allocate glass blur textures: {err}");
                    return;
                }
            },
        };
        let res = self
            .render_to_texture(gles, shader_cache, &mut entry.targets.src, size, Some(0.0))
            .and_then(|()| entry.targets.blur(gles, blur_prog));
        match res {
            Ok(()) => {
                entry.key = key;
                entry.built = true;
                entry.built_at = Instant::now();
                entry.generation = entry.generation.wrapping_add(1);
            }
            Err(err) => {
                warn!("Failed to blur the wallpaper for glass windows: {err}");
                entry.built = false;
            }
        }
        self.mica.insert(output_name.to_string(), entry);
    }

    /// The ways to draw the live wallpaper are being compared on some screen.
    pub fn is_comparing(&self) -> bool {
        self.live_cache.values().any(|c| matches!(&c.shading, Some(Some(s)) if s.is_comparing()))
    }

    fn has_live_layer(&self) -> bool {
        matches!(self.current, WallpaperLayer::Live { .. })
            || matches!(self.previous, Some(WallpaperLayer::Live { .. }))
    }

    /// Prepare GPU textures, cached live wallpaper frame, and two-pass Gaussian blur targets
    /// BEFORE the output framebuffer is bound (required so offscreen FBO binds never disturb
    /// `WinitGraphicsBackend::bind()`).
    pub fn prepare_render<R: FavorRenderer>(
        &mut self,
        renderer: &mut R,
        shader_cache: &mut ShaderCache,
        output_name: &str,
        output_phys_size: Size<i32, Physical>,
    ) {
        self.update_max_output_size((
            output_phys_size.w.max(1) as u32,
            output_phys_size.h.max(1) as u32,
        ));

        let Some(gles) = renderer.as_gles_renderer_mut() else {
            return;
        };

        let need_blur = self.lock_morph > 0.001 || self.lock_target > 0.001;
        let gles_shaders = shader_cache.get_or_compile(gles);
        let blur_prog = gles_shaders.as_ref().map(|s| s.gaussian_blur.clone());

        let max_output_size = self.max_output_size;
        ensure_layer_gles(
            &mut self.current,
            gles,
            blur_prog.as_ref(),
            need_blur,
            max_output_size,
        );
        if let Some(prev) = self.previous.as_mut() {
            ensure_layer_gles(prev, gles, blur_prog.as_ref(), need_blur, max_output_size);
        }

        self.prepare_mica(gles, shader_cache, blur_prog.as_ref(), output_name, output_phys_size);

        // Release cached live frame textures once switched to a pure static image wallpaper.
        if !self.has_live_layer() {
            self.live_cache.clear();
            return;
        }
        if output_phys_size.w <= 0 || output_phys_size.h <= 0 {
            return;
        }

        let covered = self.covered.contains(output_name);

        let live_time = if self.animate_wallpaper {
            self.live_time
        } else {
            WALLPAPER_STATIC_TIME_SECS
        };
        let crossfade_alpha = self
            .crossfade
            .map(|t| t.value().clamp(0.0, 1.0) as f32)
            .unwrap_or(1.0);
        let has_prev = self.previous.is_some() && crossfade_alpha < 0.999;
        let (state_hash, look_hash) =
            self.compute_live_frame_hash(output_phys_size, live_time, crossfade_alpha, has_prev);
        let ctx_id = gles.context_id();

        let at_rest = self.at_rest();
        let kept = self.live_frame(output_name, covered, &ctx_id, output_phys_size, state_hash, look_hash);
        if kept.is_some_and(|c| c.exact || !at_rest || covered) {
            // Same wallpaper visual state as last rendered frame: reuse cached texture without
            // re-running the wallpaper fragment shader during 60 fps UI animations.
            return;
        }
        self.rest.drew = true;

        // Pre-compile live shader(s) before binding the offscreen cache framebuffer.
        let curr_live_prog = match &self.current {
            WallpaperLayer::Live { kind, .. } => {
                shader_cache.get_or_compile_wallpaper(gles, *kind)
            }
            WallpaperLayer::Image { .. } => None,
        };
        let prev_live_prog = if has_prev {
            match self.previous.as_ref() {
                Some(WallpaperLayer::Live { kind, .. }) => {
                    shader_cache.get_or_compile_wallpaper(gles, *kind)
                }
                _ => None,
            }
        } else {
            None
        };
        let img_prog = gles_shaders.as_ref().map(|s| &s.wallpaper_image);
        // A lone moving live wallpaper is drawn the cheap way; stills and crossfades in full.
        let adaptive = match &self.current {
            WallpaperLayer::Live { kind, dark } if !at_rest && !has_prev && crossfade_alpha >= 0.999 => {
                shader_cache.get_or_compile_adaptive_wallpaper(gles, *kind).map(|programs| (programs, *dark))
            }
            _ => None,
        };

        let need_alloc = self
            .live_cache
            .get(output_name)
            .is_none_or(|c| c.context_id != ctx_id || c.size != output_phys_size);
        if need_alloc {
            if self.live_cache.len() >= 8 && !self.live_cache.contains_key(output_name) {
                self.live_cache.clear();
            }
            let buf_size = Size::<i32, BufferCoord>::from((output_phys_size.w, output_phys_size.h));
            match gles.create_buffer(Fourcc::Abgr8888, buf_size) {
                Ok(texture) => {
                    let prev_id = self
                        .live_cache
                        .get(output_name)
                        .map(|c| c.id.clone())
                        .unwrap_or_else(Id::new);
                    let mut commit = self
                        .live_cache
                        .get(output_name)
                        .map(|c| c.commit)
                        .unwrap_or_default();
                    commit.increment();
                    self.live_cache.insert(
                        output_name.to_string(),
                        GlesLiveFrameCache {
                            context_id: ctx_id,
                            texture,
                            size: output_phys_size,
                            state_hash: state_hash.wrapping_sub(1),
                            look_hash: look_hash.wrapping_sub(1),
                            exact: false,
                            id: prev_id,
                            commit,
                            shading: None,
                            adaptive_at: None,
                        },
                    );
                }
                Err(err) => {
                    warn!("Failed to allocate cached live wallpaper texture: {err}");
                    self.live_cache.remove(output_name);
                    return;
                }
            }
        }

        let audio = self.audio_uniform();
        let Some(entry) = self.live_cache.get_mut(output_name) else {
            return;
        };
        if let (Some((programs, dark)), Some(plain)) = (adaptive, curr_live_prog.as_ref()) {
            let shading = entry.shading.get_or_insert_with(|| match AdaptiveShading::new(gles, output_phys_size) {
                Ok(shading) => Some(shading),
                Err(err) => {
                    warn!("No cheap live wallpaper frames on this GPU: {err}");
                    None
                }
            });
            if let Some(shading) = shading {
                let follows = entry.adaptive_at.is_some_and(|(kind, time)| {
                    kind == live_wallpaper_identity(&self.current)
                        && (live_time - time).abs() <= ADAPTIVE_MAX_STEP_SECS
                });
                if !entry.adaptive_at.is_some_and(|(kind, _)| kind == live_wallpaper_identity(&self.current)) {
                    shading.choose_again();
                } else if !follows {
                    shading.restart();
                }
                let uniforms = live_layer_uniforms(
                    dark,
                    live_time,
                    self.lock_morph,
                    self.unlock_breath,
                    self.unlock_burst,
                    self.view_w,
                    self.accent_current,
                    audio,
                );
                match shading.draw(gles, plain, &programs, &uniforms, &mut entry.texture) {
                    Ok(chosen) => {
                        if let Some(way) = chosen {
                            info!("Live wallpaper frames on {output_name}: {way:?} is the cheapest way here");
                        }
                        entry.adaptive_at = Some((live_wallpaper_identity(&self.current), live_time));
                        entry.state_hash = state_hash;
                        entry.look_hash = look_hash;
                        entry.exact = false;
                        entry.commit.increment();
                        return;
                    }
                    Err(err) => {
                        warn!("Cheap live wallpaper frame failed, drawing full ones: {err}");
                        entry.shading = Some(None);
                    }
                }
            }
        }
        let render_res = (|| -> Result<(), GlesError> {
            let mut fb = gles.bind(&mut entry.texture)?;
            let mut frame = gles.render(&mut fb, output_phys_size, Transform::Normal)?;
            if has_prev {
                if let Some(prev) = self.previous.as_ref() {
                    draw_layer_into_frame(
                        &mut frame,
                        prev,
                        output_phys_size,
                        live_time,
                        self.lock_morph,
                        self.unlock_breath,
                        self.unlock_burst,
                        self.view_w,
                        self.accent_current,
                        audio,
                        1.0,
                        prev_live_prog.as_ref(),
                        img_prog,
                    )?;
                }
            }
            draw_layer_into_frame(
                &mut frame,
                &self.current,
                output_phys_size,
                live_time,
                self.lock_morph,
                self.unlock_breath,
                self.unlock_burst,
                self.view_w,
                self.accent_current,
                audio,
                crossfade_alpha,
                curr_live_prog.as_ref(),
                img_prog,
            )?;
            // Do not stall CPU waiting on the fence: GLES guarantees in-order sampling within
            // the same context when the output frame subsequently blits `entry.texture`.
            let _ = frame.finish()?;
            Ok(())
        })();

        match render_res {
            Ok(()) => {
                entry.state_hash = state_hash;
                entry.look_hash = look_hash;
                entry.exact = true;
                entry.commit.increment();
            }
            Err(err) => {
                warn!("Failed to render cached live wallpaper frame: {err}");
                self.live_cache.remove(output_name);
            }
        }
    }

    /// Append background render elements (front-to-back: crossfade-in current over previous)
    /// for `output_name` to `elements`.
    #[allow(clippy::too_many_arguments)]
    pub fn push_output_elements<R>(
        &mut self,
        elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
        output_name: &str,
        output_logical_size: Size<i32, Logical>,
        output_phys_size: Size<i32, Physical>,
        shader_cache: &mut ShaderCache,
        renderer: &mut R,
    ) where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if output_logical_size.w <= 0 || output_logical_size.h <= 0 {
            return;
        }
        self.has_rendered_once = true;

        let is_gles = renderer.as_gles_renderer_mut().is_some();
        if self.pixman_mode != !is_gles {
            self.pixman_mode = !is_gles;
            self.sync_audio_reactor();
        }
        if !is_gles {
            self.push_pixman_element(
                elements,
                output_name,
                output_logical_size,
                output_phys_size,
                renderer,
            );
            return;
        }

        let Some(gles_shaders) = renderer.gles_shaders(shader_cache) else {
            return;
        };

        let ids = self
            .output_ids
            .entry(output_name.to_string())
            .or_insert_with(OutputWallpaperIds::new)
            .clone();

        let area = Rectangle::from_size(output_logical_size);
        let live_time = if self.animate_wallpaper {
            self.live_time
        } else {
            WALLPAPER_STATIC_TIME_SECS
        };
        let lock_morph = self.lock_morph;
        let unlock_breath = self.unlock_breath;
        let unlock_burst = self.unlock_burst;
        let view_w = self.view_w;
        let accent = self.accent_current;
        let audio = self.audio_uniform();

        let crossfade_alpha = self
            .crossfade
            .map(|t| t.value().clamp(0.0, 1.0) as f32)
            .unwrap_or(1.0);
        let has_prev = self.previous.is_some() && crossfade_alpha < 0.999;

        // Reuse the cached live wallpaper texture whenever `prepare_render` populated it for
        // this output & state, avoiding re-running the shader on 60 fps UI-only frames.
        if self.has_live_layer() {
            let (state_hash, look_hash) = self.compute_live_frame_hash(
                output_phys_size,
                live_time,
                crossfade_alpha,
                has_prev,
            );
            let ctx_id = renderer.as_gles_renderer_mut().map(|g| g.context_id());
            if let Some(ctx_id) = ctx_id {
                if let Some(cached) = self.live_frame(output_name, self.covered.contains(output_name), &ctx_id, output_phys_size, state_hash, look_hash) {
                    elements.push(OutputRenderElements::CachedWallpaper(
                        CachedWallpaperElement::new(
                            cached.texture.clone(),
                            cached.id.clone(),
                            cached.commit,
                            area,
                            output_phys_size,
                        ),
                    ));
                    return;
                }
            }
        }

        // Smithay renders elements front-to-back: push current (with alpha = crossfade_alpha)
        // on top of previous (with alpha = 1.0).
        push_gles_layer_elements(
            elements,
            &self.current,
            &ids.curr_primary,
            &ids.curr_blur,
            area,
            output_phys_size,
            live_time,
            lock_morph,
            unlock_breath,
            unlock_burst,
            view_w,
            accent,
            audio,
            crossfade_alpha,
            !has_prev,
            &gles_shaders.wallpaper_image,
            shader_cache,
            renderer,
        );

        if has_prev {
            if let Some(prev) = self.previous.as_ref() {
                push_gles_layer_elements(
                    elements,
                    prev,
                    &ids.prev_primary,
                    &ids.prev_blur,
                    area,
                    output_phys_size,
                    live_time,
                    lock_morph,
                    unlock_breath,
                    unlock_burst,
                    view_w,
                    accent,
                    audio,
                    1.0,
                    true,
                    &gles_shaders.wallpaper_image,
                    shader_cache,
                    renderer,
                );
            }
        }
    }

    /// Append crisp, un-blurred wallpaper render elements for small offscreen workspace thumbnails
    /// (works on both GLES and Pixman without disturbing the main output's blur state).
    pub fn push_thumbnail_elements<R>(
        &mut self,
        elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
        output_logical_size: Size<i32, Logical>,
        thumb_phys_size: Size<i32, Physical>,
        shader_cache: &mut ShaderCache,
        renderer: &mut R,
    ) where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let saved_target = self.lock_target;
        let saved_morph = self.lock_morph;
        let saved_breath = self.unlock_breath;
        let saved_burst = self.unlock_burst;
        self.lock_target = 0.0;
        self.lock_morph = 0.0;
        self.unlock_breath = 0.0;
        self.unlock_burst = 0.0;
        self.push_output_elements(
            elements,
            "__favor-ws-thumb",
            output_logical_size,
            thumb_phys_size,
            shader_cache,
            renderer,
        );
        self.lock_target = saved_target;
        self.lock_morph = saved_morph;
        self.unlock_breath = saved_breath;
        self.unlock_burst = saved_burst;
    }

    /// Render the current wallpaper (live shader or static image, including crossfade and
    /// optional lock/overview blur+dim) into an arbitrary offscreen `GlesTexture`.
    ///
    /// Used by workspace thumbnails in Overview (task 09). Must be called on the GLES thread
    /// when no output framebuffer is currently bound.
    pub fn render_to_texture(
        &mut self,
        renderer: &mut GlesRenderer,
        shader_cache: &mut ShaderCache,
        target: &mut GlesTexture,
        target_size: Size<i32, Physical>,
        lock_override: Option<f32>,
    ) -> Result<(), GlesError> {
        if target_size.w <= 0 || target_size.h <= 0 {
            return Ok(());
        }

        let lock_val = lock_override.unwrap_or(self.lock_morph).clamp(0.0, 1.0);
        let need_blur = lock_val > 0.001;
        let gles_shaders = shader_cache.get_or_compile(renderer);
        let blur_prog = gles_shaders.as_ref().map(|s| s.gaussian_blur.clone());

        let max_output_size = self.max_output_size;
        ensure_layer_gles(
            &mut self.current,
            renderer,
            blur_prog.as_ref(),
            need_blur,
            max_output_size,
        );
        if let Some(prev) = self.previous.as_mut() {
            ensure_layer_gles(
                prev,
                renderer,
                blur_prog.as_ref(),
                need_blur,
                max_output_size,
            );
        }

        let live_time = if self.animate_wallpaper {
            self.live_time
        } else {
            WALLPAPER_STATIC_TIME_SECS
        };
        let crossfade_alpha = self
            .crossfade
            .map(|t| t.value().clamp(0.0, 1.0) as f32)
            .unwrap_or(1.0);
        let has_prev = self.previous.is_some() && crossfade_alpha < 0.999;

        // Pre-compile live shader(s) before binding the target framebuffer.
        let curr_live_prog = match &self.current {
            WallpaperLayer::Live { kind, .. } => {
                shader_cache.get_or_compile_wallpaper(renderer, *kind)
            }
            WallpaperLayer::Image { .. } => None,
        };
        let prev_live_prog = if has_prev {
            match self.previous.as_ref() {
                Some(WallpaperLayer::Live { kind, .. }) => {
                    shader_cache.get_or_compile_wallpaper(renderer, *kind)
                }
                _ => None,
            }
        } else {
            None
        };
        let img_prog = gles_shaders.map(|s| s.wallpaper_image);

        let mut fb = renderer.bind(target)?;
        let mut frame = renderer.render(&mut fb, target_size, Transform::Normal)?;

        let unlock_breath = if lock_override.is_some() { 0.0 } else { self.unlock_breath };
        let unlock_burst = if lock_override.is_some() { 0.0 } else { self.unlock_burst };
        let view_w = if lock_override.is_some() { [1.0, 0.0, 0.0] } else { self.view_w };
        let audio = if lock_override.is_some() {
            // Keep the bass clock so motion does not jump; just no bands or beats.
            let mut a = NO_AUDIO;
            a[8] = self.bass_time;
            a
        } else {
            self.audio_uniform()
        };
        // Offscreen draw is painter's order (bottom-to-top): previous first, then current on top.
        if has_prev {
            if let Some(prev) = self.previous.as_ref() {
                draw_layer_into_frame(
                    &mut frame,
                    prev,
                    target_size,
                    live_time,
                    lock_val,
                    unlock_breath,
                    unlock_burst,
                    view_w,
                    self.accent_current,
                    audio,
                    1.0,
                    prev_live_prog.as_ref(),
                    img_prog.as_ref(),
                )?;
            }
        }
        draw_layer_into_frame(
            &mut frame,
            &self.current,
            target_size,
            live_time,
            lock_val,
            unlock_breath,
            unlock_burst,
            view_w,
            self.accent_current,
            audio,
            crossfade_alpha,
            curr_live_prog.as_ref(),
            img_prog.as_ref(),
        )?;

        // No CPU wait: whoever samples `target` does so later in the same GL context.
        let _ = frame.finish()?;
        Ok(())
    }

    /// Allocate a fresh `Abgr8888` `GlesTexture` of `target_size` and render the current
    /// wallpaper into it.
    pub fn render_to_new_texture(
        &mut self,
        renderer: &mut GlesRenderer,
        shader_cache: &mut ShaderCache,
        target_size: Size<i32, Physical>,
        lock_override: Option<f32>,
    ) -> Result<GlesTexture, GlesError> {
        let mut tex: GlesTexture = renderer.create_buffer(
            Fourcc::Abgr8888,
            Size::from((target_size.w.max(1), target_size.h.max(1))),
        )?;
        self.render_to_texture(renderer, shader_cache, &mut tex, target_size, lock_override)?;
        Ok(tex)
    }

    fn transition_to(&mut self, next: WallpaperLayer, now: Duration) {
        if self.animations_enabled && self.has_rendered_once {
            let old = std::mem::replace(&mut self.current, next);
            self.previous = Some(old);
            self.crossfade = Some(Tween::new(
                now,
                WALLPAPER_CROSSFADE_DURATION,
                0.0,
                1.0,
                Easing::EaseInOutCubic,
            ));
        } else {
            self.previous = None;
            self.crossfade = None;
            self.current = next;
        }
    }

    fn finish_transitions_immediately(&mut self) {
        self.crossfade = None;
        self.previous = None;
        self.accent_current = self.accent_to;
        self.accent_from = self.accent_to;
        self.accent_tween = None;
        self.lock_morph = self.lock_target;
        self.unlock_breath = 0.0;
        self.unlock_burst = 0.0;
        self.lock_transition = None;
    }

    fn spawn_image_decode(&mut self, path: String) {
        self.decode_gen = self.decode_gen.wrapping_add(1);
        let generation = self.decode_gen;
        self.decode_in_flight = Some(generation);
        let target_output = self.max_output_size;

        let Some(tx) = self.decode_tx.clone() else {
            // Headless tests without an async channel decode synchronously if the file exists.
            let result = decode_image_file(&path, target_output).map(Arc::new);
            let _ = self.on_image_decoded(
                WallpaperDecodeMessage {
                    generation,
                    path,
                    result,
                },
                Duration::ZERO,
            );
            return;
        };

        let spawn_res = std::thread::Builder::new()
            .name("favor-wp-decode".to_string())
            .spawn(move || {
                let result = decode_image_file(&path, target_output).map(Arc::new);
                let _ = tx.send(WallpaperDecodeMessage {
                    generation,
                    path,
                    result,
                });
            });
        if let Err(err) = spawn_res {
            warn!(%err, "Failed to spawn wallpaper image decode thread");
            self.decode_in_flight = None;
        }
    }

    fn build_pixman_buffer(
        &self,
        dst_size: (u32, u32),
        locked: bool,
    ) -> MemoryRenderBuffer {
        let accent = accent_from_rgb(self.desired_accent.wallpaper_rgb());
        match &self.current {
            WallpaperLayer::Live { kind, dark }
                if !kind.has_cpu_renderer() && live_still_path(*kind, *dark).is_some() =>
            {
                let path = live_still_path(*kind, *dark).unwrap_or_default();
                match render_image_file_to_pixman_buffer(
                    &path,
                    dst_size,
                    WallpaperFit::Cover,
                    *dark,
                    locked,
                    Some(accent),
                ) {
                    Ok(buf) => buf,
                    Err(err) => {
                        warn!("Live wallpaper still {}: {err}", path.display());
                        render_live_cpu_to_pixman_buffer(*kind, *dark, locked, accent, dst_size)
                    }
                }
            }
            WallpaperLayer::Live { kind, dark } => {
                render_live_cpu_to_pixman_buffer(*kind, *dark, locked, accent, dst_size)
            }
            WallpaperLayer::Image {
                path,
                cpu,
                fit,
                dark,
                ..
            } => {
                if let Some(decoded) = cpu.as_ref() {
                    render_decoded_to_pixman_buffer(decoded, dst_size, *fit, *dark, locked)
                } else {
                    match render_image_file_to_pixman_buffer(
                        Path::new(path),
                        dst_size,
                        *fit,
                        *dark,
                        locked,
                        None,
                    ) {
                        Ok(buf) => buf,
                        Err(err) => {
                            warn!(path = %path, %err, "Failed to re-decode static wallpaper for Pixman");
                            render_live_cpu_to_pixman_buffer(
                                self.desired_live,
                                *dark,
                                locked,
                                accent,
                                dst_size,
                            )
                        }
                    }
                }
            }
        }
    }

    fn push_pixman_element<R>(
        &mut self,
        elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
        output_name: &str,
        output_logical_size: Size<i32, Logical>,
        output_phys_size: Size<i32, Physical>,
        renderer: &mut R,
    ) where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        // Pixman caches two static buffers (desktop and locked) per output and smoothly
        // crossfades between them during lock/unlock transitions without per-frame CPU rendering.
        let dst_w = output_phys_size.w.max(1) as u32;
        let dst_h = output_phys_size.h.max(1) as u32;
        let blend = favor_wallpaper::smootherstep(self.lock_morph.clamp(0.0, 1.0));
        let need_desktop = blend < 0.998;
        let need_locked = blend > 0.002;

        let (layer_tag, dark) = match &self.current {
            WallpaperLayer::Live { kind, dark } => {
                (PixmanLayerTag::Live(live_wallpaper_cache_key(*kind)), *dark)
            }
            WallpaperLayer::Image {
                generation,
                fit,
                dark,
                ..
            } => (
                PixmanLayerTag::Image {
                    generation: *generation,
                    fit: *fit,
                },
                *dark,
            ),
        };
        let key = PixmanCacheKey {
            phys_size: (dst_w, dst_h),
            layer_tag,
            dark,
            accent_rgb: match &self.current {
                WallpaperLayer::Live { .. } => self.desired_accent.wallpaper_rgb(),
                WallpaperLayer::Image { .. } => 0,
            },
        };

        let key_changed = self
            .pixman_cache
            .get(output_name)
            .is_none_or(|c| c.key != key);
        if key_changed {
            if self.pixman_cache.len() >= 8 && !self.pixman_cache.contains_key(output_name) {
                self.pixman_cache.clear();
            }
            self.pixman_cache.insert(
                output_name.to_string(),
                PixmanCachedBg {
                    key,
                    desktop: None,
                    locked: None,
                },
            );
        }

        let missing_desktop = need_desktop
            && self
                .pixman_cache
                .get(output_name)
                .is_none_or(|c| c.desktop.is_none());
        let missing_locked = need_locked
            && self
                .pixman_cache
                .get(output_name)
                .is_none_or(|c| c.locked.is_none());

        if missing_desktop {
            let buf = self.build_pixman_buffer((dst_w, dst_h), false);
            if let Some(entry) = self.pixman_cache.get_mut(output_name) {
                entry.desktop = Some(buf);
            }
        }
        if missing_locked {
            let buf = self.build_pixman_buffer((dst_w, dst_h), true);
            if let Some(entry) = self.pixman_cache.get_mut(output_name) {
                entry.locked = Some(buf);
            }
        }

        // Release full-size decoded RGBA buffers once Pixman's `MemoryRenderBuffer` is built.
        if let WallpaperLayer::Image { cpu, .. } = &mut self.current {
            *cpu = None;
        }
        if let Some(WallpaperLayer::Image { cpu, .. }) = self.previous.as_mut() {
            *cpu = None;
        }

        let Some(cached) = self.pixman_cache.get(output_name) else {
            return;
        };

        // Smithay renders elements front-to-back: during a transition, push the locked frame
        // on top with `alpha = blend` over the opaque desktop frame underneath.
        if need_locked && need_desktop {
            if let Some(locked_buf) = cached.locked.as_ref() {
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::from((0.0, 0.0)),
                    locked_buf,
                    Some(blend),
                    None,
                    Some(output_logical_size),
                    Kind::Unspecified,
                ) {
                    Ok(elem) => elements.push(OutputRenderElements::Memory(elem)),
                    Err(err) => warn!("Failed to create Pixman locked wallpaper element: {err}"),
                }
            }
            if let Some(desktop_buf) = cached.desktop.as_ref() {
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::from((0.0, 0.0)),
                    desktop_buf,
                    Some(1.0),
                    None,
                    Some(output_logical_size),
                    Kind::Unspecified,
                ) {
                    Ok(elem) => elements.push(OutputRenderElements::Memory(elem)),
                    Err(err) => warn!("Failed to create Pixman desktop wallpaper element: {err}"),
                }
            }
        } else {
            let buf = if need_locked {
                cached.locked.as_ref().or(cached.desktop.as_ref())
            } else {
                cached.desktop.as_ref().or(cached.locked.as_ref())
            };
            if let Some(buf) = buf {
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::from((0.0, 0.0)),
                    buf,
                    Some(1.0),
                    None,
                    Some(output_logical_size),
                    Kind::Unspecified,
                ) {
                    Ok(elem) => elements.push(OutputRenderElements::Memory(elem)),
                    Err(err) => warn!("Failed to create Pixman wallpaper element: {err}"),
                }
            }
        }
    }
}

fn letterbox_rgb(dark: bool) -> [f32; 3] {
    if dark {
        [0x0B as f32 / 255.0, 0x12 as f32 / 255.0, 0x30 as f32 / 255.0]
    } else {
        [0.88, 0.90, 0.95]
    }
}

fn lock_dim_factor(lock_morph: f32) -> f32 {
    let m = favor_wallpaper::smootherstep(lock_morph.clamp(0.0, 1.0));
    1.0 - LOCK_DIM_STRENGTH * m
}

fn ensure_layer_gles(
    layer: &mut WallpaperLayer,
    renderer: &mut GlesRenderer,
    blur_prog: Option<&GlesTexProgram>,
    need_blur: bool,
    max_output_size: (u32, u32),
) {
    let WallpaperLayer::Image {
        path, cpu, gles, ..
    } = layer
    else {
        return;
    };

    let ctx_id = renderer.context_id();
    let need_upload = gles
        .as_ref()
        .is_none_or(|g| g.context_id != ctx_id);

    if need_upload {
        let owned_reload;
        let decoded: &DecodedWallpaperImage = match cpu.as_deref() {
            Some(img) => img,
            None => match decode_image_file(path, max_output_size) {
                Ok(img) => {
                    owned_reload = img;
                    &owned_reload
                }
                Err(err) => {
                    warn!(path = %path, %err, "Failed to re-decode static wallpaper for GLES upload");
                    return;
                }
            },
        };
        let size = Size::from((decoded.width as i32, decoded.height as i32));
        match renderer.import_memory(&decoded.rgba, Fourcc::Abgr8888, size, false) {
            Ok(sharp) => {
                *gles = Some(GlesWallpaperImage {
                    context_id: ctx_id,
                    sharp,
                    blurred: None,
                    size,
                });
                // Free the full-size CPU RGBA image immediately once resident on GPU.
                *cpu = None;
            }
            Err(err) => {
                warn!("Failed to upload static wallpaper texture to GLES: {err}");
                return;
            }
        }
    } else if cpu.is_some() {
        *cpu = None;
    }

    if need_blur {
        if let (Some(img), Some(blur_prog)) = (gles.as_mut(), blur_prog) {
            if img.blurred.is_none() {
                match build_blurred_texture(renderer, blur_prog, &img.sharp, img.size) {
                    Ok(tex) => {
                        img.blurred = Some(tex);
                    }
                    Err(err) => {
                        warn!("Failed to generate blurred static wallpaper texture: {err}");
                    }
                }
            }
        }
    }
}

/// Two-pass separable GPU Gaussian blur (horizontal pass into temp texture, vertical pass into output).
fn build_blurred_texture(
    renderer: &mut GlesRenderer,
    blur_program: &GlesTexProgram,
    sharp: &GlesTexture,
    src_size: Size<i32, BufferCoord>,
) -> Result<GlesTexture, GlesError> {
    let blur_w = (src_size.w / 4).clamp(16, BLUR_MAX_WIDTH);
    let blur_h = (src_size.h / 4).clamp(16, BLUR_MAX_HEIGHT);
    let blur_buf_size = Size::<i32, BufferCoord>::from((blur_w, blur_h));
    let blur_phys_size = Size::<i32, Physical>::from((blur_w, blur_h));

    let mut temp: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, blur_buf_size)?;
    let mut out: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, blur_buf_size)?;

    let dst_rect = Rectangle::from_size(blur_phys_size);
    let damage = [dst_rect];

    // Pass 1: Horizontal Gaussian blur (sharp -> temp).
    {
        let mut fb = renderer.bind(&mut temp)?;
        let mut frame = renderer.render(&mut fb, blur_phys_size, Transform::Normal)?;
        frame.render_texture_from_to(
            sharp,
            Rectangle::from_size(src_size.to_f64()),
            dst_rect,
            &damage,
            &[],
            Transform::Normal,
            1.0,
            Some(blur_program),
            &[Uniform::new("u_texel_dir", [1.5 / blur_w as f32, 0.0])],
        )?;
        let sync = frame.finish()?;
        let _ = sync.wait();
    }

    // Pass 2: Vertical Gaussian blur (temp -> out).
    {
        let mut fb = renderer.bind(&mut out)?;
        let mut frame = renderer.render(&mut fb, blur_phys_size, Transform::Normal)?;
        frame.render_texture_from_to(
            &temp,
            Rectangle::from_size(blur_buf_size.to_f64()),
            dst_rect,
            &damage,
            &[],
            Transform::Normal,
            1.0,
            Some(blur_program),
            &[Uniform::new("u_texel_dir", [0.0, 1.5 / blur_h as f32])],
        )?;
        let sync = frame.finish()?;
        let _ = sync.wait();
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn push_gles_layer_elements<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    layer: &WallpaperLayer,
    primary_id: &Id,
    blur_id: &Id,
    area: Rectangle<i32, Logical>,
    phys_size: Size<i32, Physical>,
    live_time: f32,
    lock_morph: f32,
    unlock_breath: f32,
    unlock_burst: f32,
    view_w: [f32; 3],
    accent: [f32; 3],
    audio: [f32; 9],
    alpha: f32,
    opaque: bool,
    img_program: &GlesTexProgram,
    shader_cache: &mut ShaderCache,
    renderer: &mut R,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if alpha <= 0.002 {
        return;
    }

    match layer {
        WallpaperLayer::Live { kind, dark } => {
            let Some(gles) = renderer.as_gles_renderer_mut() else {
                return;
            };
            let Some(program) = shader_cache.get_or_compile_wallpaper(gles, *kind) else {
                return;
            };
            let params = WallpaperParams {
                time: live_time,
                phase: 0.0,
                lock: lock_morph * view_w[0],
                burst: unlock_burst * view_w[0],
                energy: 0.85,
                dark: *dark,
                unlock: unlock_breath * view_w[0],
                overview: lock_morph * view_w[1],
                menu: lock_morph * view_w[2],
                accent,
            };
            let uniforms = build_wallpaper_uniforms_with_audio(&params, audio);

            let audio_packed = AudioBands {
                level: audio[0],
                bass: audio[1],
                mid: audio[2],
                high: audio[3],
            }
            .pack_u64();
            let state_hash = hash_u64s(&[
                live_wallpaper_cache_key(*kind) as u64,
                phys_size.w as u64,
                phys_size.h as u64,
                live_time.to_bits() as u64,
                lock_morph.to_bits() as u64,
                unlock_breath.to_bits() as u64,
                unlock_burst.to_bits() as u64,
                accent[0].to_bits() as u64,
                accent[1].to_bits() as u64,
                accent[2].to_bits() as u64,
                audio_packed,
                u64::from(*dark),
                alpha.to_bits() as u64,
            ]);
            let commit = shader_cache.commit_for(primary_id, state_hash);
            elements.push(OutputRenderElements::Shader(
                FavorPixelShaderElement::new_with_phys_size(
                    program,
                    primary_id.clone(),
                    commit,
                    area,
                    phys_size,
                    opaque,
                    alpha,
                    uniforms,
                ),
            ));
        }
        WallpaperLayer::Image {
            fit,
            dark,
            generation,
            gles: Some(gles_img),
            ..
        } => {
            let bg = letterbox_rgb(*dark);
            let m = favor_wallpaper::smootherstep(lock_morph.clamp(0.0, 1.0));
            let dim = lock_dim_factor(lock_morph);

            if m >= 0.999 {
                let tex = gles_img.blurred.as_ref().unwrap_or(&gles_img.sharp);
                let state_hash = hash_u64s(&[
                    *generation,
                    *fit as u64,
                    u64::from(*dark),
                    phys_size.w as u64,
                    phys_size.h as u64,
                    dim.to_bits() as u64,
                    alpha.to_bits() as u64,
                    1,
                ]);
                let commit = shader_cache.commit_for(blur_id, state_hash);
                elements.push(OutputRenderElements::WallpaperImage(
                    WallpaperImageElement::new(
                        tex.clone(),
                        img_program.clone(),
                        blur_id.clone(),
                        commit,
                        area,
                        phys_size,
                        *fit,
                        bg,
                        dim,
                        alpha,
                        opaque,
                    ),
                ));
            } else {
                // During 0 -> 1 lock morph, blend blurred texture smoothly over sharp texture.
                if m > 0.002 {
                    if let Some(blurred) = gles_img.blurred.as_ref() {
                        let blur_alpha = (alpha * m).clamp(0.0, 1.0);
                        let blur_hash = hash_u64s(&[
                            *generation,
                            *fit as u64,
                            u64::from(*dark),
                            phys_size.w as u64,
                            phys_size.h as u64,
                            dim.to_bits() as u64,
                            blur_alpha.to_bits() as u64,
                            2,
                        ]);
                        let blur_commit = shader_cache.commit_for(blur_id, blur_hash);
                        elements.push(OutputRenderElements::WallpaperImage(
                            WallpaperImageElement::new(
                                blurred.clone(),
                                img_program.clone(),
                                blur_id.clone(),
                                blur_commit,
                                area,
                                phys_size,
                                *fit,
                                bg,
                                dim,
                                blur_alpha,
                                false,
                            ),
                        ));
                    }
                }

                let sharp_hash = hash_u64s(&[
                    *generation,
                    *fit as u64,
                    u64::from(*dark),
                    phys_size.w as u64,
                    phys_size.h as u64,
                    dim.to_bits() as u64,
                    alpha.to_bits() as u64,
                    0,
                ]);
                let sharp_commit = shader_cache.commit_for(primary_id, sharp_hash);
                elements.push(OutputRenderElements::WallpaperImage(
                    WallpaperImageElement::new(
                        gles_img.sharp.clone(),
                        img_program.clone(),
                        primary_id.clone(),
                        sharp_commit,
                        area,
                        phys_size,
                        *fit,
                        bg,
                        dim,
                        alpha,
                        opaque,
                    ),
                ));
            }
        }
        WallpaperLayer::Image { gles: None, .. } => {}
    }
}

/// Which live wallpaper (and theme) `layer` is; 0 for a picture.
fn live_wallpaper_identity(layer: &WallpaperLayer) -> u64 {
    match layer {
        WallpaperLayer::Live { kind, dark } => {
            1 | u64::from(*dark) << 1 | u64::from(live_wallpaper_cache_key(*kind)) << 2
        }
        WallpaperLayer::Image { .. } => 0,
    }
}

/// Uniforms of a live wallpaper drawn into an offscreen frame.
#[allow(clippy::too_many_arguments)]
fn live_layer_uniforms(
    dark: bool,
    live_time: f32,
    lock_morph: f32,
    unlock_breath: f32,
    unlock_burst: f32,
    view_w: [f32; 3],
    accent: [f32; 3],
    audio: [f32; 9],
) -> Vec<Uniform<'static>> {
    let params = WallpaperParams {
        time: live_time,
        phase: 0.0,
        lock: lock_morph * view_w[0],
        burst: unlock_burst * view_w[0],
        energy: 0.85,
        dark,
        unlock: unlock_breath * view_w[0],
        overview: lock_morph * view_w[1],
        menu: lock_morph * view_w[2],
        accent,
    };
    build_wallpaper_uniforms_with_audio(&params, audio)
}

#[allow(clippy::too_many_arguments)]
fn draw_layer_into_frame(
    frame: &mut smithay::backend::renderer::gles::GlesFrame<'_, '_>,
    layer: &WallpaperLayer,
    target_size: Size<i32, Physical>,
    live_time: f32,
    lock_morph: f32,
    unlock_breath: f32,
    unlock_burst: f32,
    view_w: [f32; 3],
    accent: [f32; 3],
    audio: [f32; 9],
    alpha: f32,
    live_prog: Option<&smithay::backend::renderer::gles::GlesPixelProgram>,
    img_prog: Option<&GlesTexProgram>,
) -> Result<(), GlesError> {
    if alpha <= 0.002 {
        return Ok(());
    }
    let dst_rect = Rectangle::from_size(target_size);
    let damage = [dst_rect];

    match layer {
        WallpaperLayer::Live { dark, .. } => {
            let Some(prog) = live_prog else {
                return Ok(());
            };
            let uniforms =
                live_layer_uniforms(*dark, live_time, lock_morph, unlock_breath, unlock_burst, view_w, accent, audio);
            let buf_size = Size::<i32, BufferCoord>::from((target_size.w, target_size.h));
            frame.render_pixel_shader_to(
                prog,
                Rectangle::from_size(buf_size.to_f64()),
                dst_rect,
                buf_size,
                Some(&damage),
                alpha,
                &uniforms,
            )
        }
        WallpaperLayer::Image {
            fit,
            dark,
            gles: Some(gles_img),
            ..
        } => {
            let Some(prog) = img_prog else {
                return Ok(());
            };
            let bg = letterbox_rgb(*dark);
            let m = favor_wallpaper::smootherstep(lock_morph.clamp(0.0, 1.0));
            let dim = lock_dim_factor(lock_morph);

            let draw_tex = |frame: &mut smithay::backend::renderer::gles::GlesFrame<'_, '_>,
                            tex: &GlesTexture,
                            tex_alpha: f32|
             -> Result<(), GlesError> {
                let ts = tex.size();
                let fit_geo = compute_image_fit(
                    (ts.w.max(1) as u32, ts.h.max(1) as u32),
                    (target_size.w.max(1) as u32, target_size.h.max(1) as u32),
                    *fit,
                );
                let uniforms = [
                    Uniform::new("u_uv_scale", fit_geo.uv_scale),
                    Uniform::new("u_uv_offset", fit_geo.uv_offset),
                    Uniform::new("u_bg_color", bg),
                    Uniform::new("u_dim", dim),
                ];
                frame.render_texture_from_to(
                    tex,
                    Rectangle::from_size(ts.to_f64()),
                    dst_rect,
                    &damage,
                    &[],
                    Transform::Normal,
                    tex_alpha,
                    Some(prog),
                    &uniforms,
                )
            };

            if m >= 0.999 {
                let tex = gles_img.blurred.as_ref().unwrap_or(&gles_img.sharp);
                draw_tex(frame, tex, alpha)?;
            } else {
                draw_tex(frame, &gles_img.sharp, alpha)?;
                if m > 0.002 {
                    if let Some(blurred) = gles_img.blurred.as_ref() {
                        draw_tex(frame, blurred, (alpha * m).clamp(0.0, 1.0))?;
                    }
                }
            }
            Ok(())
        }
        WallpaperLayer::Image { gles: None, .. } => Ok(()),
    }
}

/// Compile the uniform descriptors required by all `favor-wallpaper` GLSL shaders.
pub(crate) fn wallpaper_uniform_names() -> Vec<UniformName<'static>> {
    let mut names: Vec<UniformName<'static>> = UNIFORMS
        .iter()
        .map(|name| UniformName::new(*name, UniformType::_1f))
        .collect();
    names.push(UniformName::new(ACCENT_UNIFORM, UniformType::_3f));
    names.push(UniformName::new(AUDIO_UNIFORM, UniformType::_4f));
    names.push(UniformName::new(BEATS_UNIFORM, UniformType::_4f));
    names.push(UniformName::new(BASS_TIME_UNIFORM, UniformType::_1f));
    names
}

/// Build the full uniform list (all scalar uniforms + `u_accent` vec3 + zero `u_audio` vec4).
#[allow(dead_code)]
pub(crate) fn build_wallpaper_uniforms(params: &WallpaperParams) -> Vec<Uniform<'static>> {
    build_wallpaper_uniforms_with_audio(params, NO_AUDIO)
}

/// Build the full uniform list including `u_audio` `(level, bass, mid, high)`.
pub(crate) fn build_wallpaper_uniforms_with_audio(
    params: &WallpaperParams,
    audio: [f32; 9],
) -> Vec<Uniform<'static>> {
    let mut uniforms: Vec<Uniform<'static>> = UNIFORMS
        .iter()
        .zip(params.uniform_values())
        .map(|(n, v)| Uniform::new(*n, v))
        .collect();
    uniforms.push(Uniform::new(ACCENT_UNIFORM, params.accent));
    uniforms.push(Uniform::new(AUDIO_UNIFORM, [audio[0], audio[1], audio[2], audio[3]]));
    uniforms.push(Uniform::new(BEATS_UNIFORM, [audio[4], audio[5], audio[6], audio[7]]));
    uniforms.push(Uniform::new(BASS_TIME_UNIFORM, audio[8]));
    uniforms
}

fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let k = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * k,
        a[1] + (b[1] - a[1]) * k,
        a[2] + (b[2] - a[2]) * k,
    ]
}

/// Pre-rendered frame of a live wallpaper (`favor-<kind>-4k-<dark|light>.jpg`) for the
/// Pixman fallback; the system set, or the repository images in development.
fn live_still_path(kind: WallpaperKind, dark: bool) -> Option<PathBuf> {
    let name = format!("favor-{}-4k-{}.jpg", kind.key(), if dark { "dark" } else { "light" });
    [PathBuf::from("/usr/share/favor/wallpapers"), PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../favor-wallpaper/images")]
        .into_iter()
        .map(|d| d.join(&name))
        .find(|p| p.is_file())
}

/// Decode a static wallpaper image on a worker thread, downscaling oversized images directly
/// without allocating full-resolution intermediate RGBA buffers.
fn decode_image_file(
    path: &str,
    output_size: (u32, u32),
) -> Result<DecodedWallpaperImage, String> {
    let reader = image::ImageReader::open(PathBuf::from(path))
        .map_err(|e| format!("open failed: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("format probe failed: {e}"))?;
    let img = reader.decode().map_err(|e| format!("decode failed: {e}"))?;

    let (orig_w, orig_h) = (img.width().max(1), img.height().max(1));
    let (target_w, target_h) = choose_downscale_size((orig_w, orig_h), output_size);
    if target_w == orig_w && target_h == orig_h {
        let rgba = img.into_rgba8();
        let (width, height) = rgba.dimensions();
        return Ok(DecodedWallpaperImage {
            width,
            height,
            rgba: rgba.into_raw(),
        });
    }

    // A real resampling filter (every source pixel contributes): bilinear sampling skipped
    // pixels when shrinking a 4K picture to the screen, which made it jagged and grainy.
    let rgba = image::imageops::resize(&img.into_rgba8(), target_w, target_h, image::imageops::FilterType::CatmullRom);
    Ok(DecodedWallpaperImage {
        width: target_w,
        height: target_h,
        rgba: rgba.into_raw(),
    })
}

fn render_live_cpu_to_pixman_buffer(
    kind: WallpaperKind,
    dark: bool,
    locked: bool,
    accent: [f32; 3],
    out_size: (u32, u32),
) -> MemoryRenderBuffer {
    let (dst_w, dst_h) = (out_size.0.max(1), out_size.1.max(1));
    let src_w = (dst_w / 2).clamp(160, 1280);
    let src_h = (dst_h / 2).clamp(120, 800);
    let params = WallpaperParams {
        time: WALLPAPER_STATIC_TIME_SECS,
        phase: 0.0,
        lock: if locked { 1.0 } else { 0.0 },
        burst: 0.0,
        energy: 0.85,
        dark,
        unlock: 0.0,
        overview: 0.0,
        menu: 0.0,
        accent,
    };
    let (buf_w, buf_h, pixels) = favor_wallpaper::render_cpu(kind, (src_w, src_h), (dst_w, dst_h), &params);
    let size = Size::from((buf_w as i32, buf_h as i32));
    MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Abgr8888,
        size,
        1,
        Transform::Normal,
        Some(vec![Rectangle::from_size(size)]),
    )
}

/// Decodes `path` and downscales directly into a target-sized Pixman `MemoryRenderBuffer`,
/// dropping the decoded image immediately so no full-size RGBA buffer is retained.
fn render_image_file_to_pixman_buffer(
    path: &Path,
    out_size: (u32, u32),
    fit: WallpaperFit,
    dark: bool,
    locked: bool,
    accent_tint: Option<[f32; 3]>,
) -> Result<MemoryRenderBuffer, String> {
    let reader = image::ImageReader::open(path)
        .map_err(|e| format!("open failed: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("format probe failed: {e}"))?;
    let img = reader.decode().map_err(|e| format!("decode failed: {e}"))?;

    let (dst_w, dst_h) = (out_size.0.max(1), out_size.1.max(1));
    let size = Size::from((dst_w as i32, dst_h as i32));
    let mut buffer = MemoryRenderBuffer::new(Fourcc::Abgr8888, size, 1, Transform::Normal, None);
    {
        let mut ctx = buffer.render();
        let _ = ctx.draw(|dst| {
            fill_letterbox_rgba(dst, dark);
            let fit_geo = compute_image_fit((img.width().max(1), img.height().max(1)), (dst_w, dst_h), fit);
            blit_dynamic_image_to_rgba(
                &img,
                fit_geo.src,
                dst,
                dst_w as usize,
                dst_h as usize,
                fit_geo.dst,
            );
            if let Some(accent) = accent_tint {
                tint_rgba_with_accent(dst, accent);
            }
            if locked {
                apply_lock_dim_rgba(dst);
            }
            Ok::<_, ()>(vec![Rectangle::from_size(size)])
        });
    }
    drop(img);
    Ok(buffer)
}

/// Renders an already-decoded RGBA wallpaper directly into a Pixman `MemoryRenderBuffer`
/// without allocating an intermediate output `Vec<u8>`.
fn render_decoded_to_pixman_buffer(
    img: &DecodedWallpaperImage,
    out_size: (u32, u32),
    fit: WallpaperFit,
    dark: bool,
    locked: bool,
) -> MemoryRenderBuffer {
    let (dst_w, dst_h) = (out_size.0.max(1), out_size.1.max(1));
    let size = Size::from((dst_w as i32, dst_h as i32));
    let mut buffer = MemoryRenderBuffer::new(Fourcc::Abgr8888, size, 1, Transform::Normal, None);
    {
        let mut ctx = buffer.render();
        let _ = ctx.draw(|dst| {
            fill_letterbox_rgba(dst, dark);
            let fit_geo = compute_image_fit((img.width.max(1), img.height.max(1)), (dst_w, dst_h), fit);
            blit_raw_bilinear_to_rgba(
                &img.rgba,
                img.width.max(1) as usize,
                img.height.max(1) as usize,
                4,
                fit_geo.src,
                dst,
                dst_w as usize,
                dst_h as usize,
                fit_geo.dst,
            );
            if locked {
                apply_lock_dim_rgba(dst);
            }
            Ok::<_, ()>(vec![Rectangle::from_size(size)])
        });
    }
    buffer
}

fn fill_letterbox_rgba(out: &mut [u8], dark: bool) {
    let bg = letterbox_rgb(dark);
    let bg_r = (bg[0] * 255.0).round().clamp(0.0, 255.0) as u8;
    let bg_g = (bg[1] * 255.0).round().clamp(0.0, 255.0) as u8;
    let bg_b = (bg[2] * 255.0).round().clamp(0.0, 255.0) as u8;
    for px in out.as_chunks_mut::<4>().0 {
        px[0] = bg_r;
        px[1] = bg_g;
        px[2] = bg_b;
        px[3] = 255;
    }
}

fn apply_lock_dim_rgba(out: &mut [u8]) {
    let dim = ((1.0 - LOCK_DIM_STRENGTH) * 256.0) as u32;
    for px in out.as_chunks_mut::<4>().0 {
        px[0] = ((px[0] as u32 * dim) >> 8) as u8;
        px[1] = ((px[1] as u32 * dim) >> 8) as u8;
        px[2] = ((px[2] as u32 * dim) >> 8) as u8;
        px[3] = 255;
    }
}

fn blit_dynamic_image_to_rgba(
    img: &image::DynamicImage,
    src_rect: Rectangle<f64, BufferCoord>,
    dst: &mut [u8],
    ow: usize,
    oh: usize,
    dst_rect: Rectangle<i32, Physical>,
) {
    if let Some(rgb) = img.as_rgb8() {
        blit_raw_bilinear_to_rgba(
            rgb.as_raw(),
            rgb.width().max(1) as usize,
            rgb.height().max(1) as usize,
            3,
            src_rect,
            dst,
            ow,
            oh,
            dst_rect,
        );
    } else if let Some(rgba) = img.as_rgba8() {
        blit_raw_bilinear_to_rgba(
            rgba.as_raw(),
            rgba.width().max(1) as usize,
            rgba.height().max(1) as usize,
            4,
            src_rect,
            dst,
            ow,
            oh,
            dst_rect,
        );
    } else {
        let rgb = img.to_rgb8();
        blit_raw_bilinear_to_rgba(
            rgb.as_raw(),
            rgb.width().max(1) as usize,
            rgb.height().max(1) as usize,
            3,
            src_rect,
            dst,
            ow,
            oh,
            dst_rect,
        );
    }
}

/// Bilinear sampler from packed RGB8 (`bpp = 3`) or RGBA8 (`bpp = 4`) straight into an RGBA8 target.
#[allow(clippy::too_many_arguments)]
fn blit_raw_bilinear_to_rgba(
    src: &[u8],
    iw: usize,
    ih: usize,
    bpp: usize,
    src_rect: Rectangle<f64, BufferCoord>,
    out: &mut [u8],
    ow: usize,
    oh: usize,
    dst_rect: Rectangle<i32, Physical>,
) {
    let dst_x0 = dst_rect.loc.x.max(0) as usize;
    let dst_y0 = dst_rect.loc.y.max(0) as usize;
    let dst_w = (dst_rect.size.w.max(0) as usize).min(ow.saturating_sub(dst_x0));
    let dst_h = (dst_rect.size.h.max(0) as usize).min(oh.saturating_sub(dst_y0));

    if dst_w == 0 || dst_h == 0 || iw == 0 || ih == 0 || bpp < 3 {
        return;
    }

    let row_stride = iw * bpp;
    let sx_step = src_rect.size.w / dst_w as f64;
    let sy_step = src_rect.size.h / dst_h as f64;
    let max_sx = (iw - 1) as f64;
    let max_sy = (ih - 1) as f64;

    for dy in 0..dst_h {
        let sy = (src_rect.loc.y + (dy as f64 + 0.5) * sy_step - 0.5).clamp(0.0, max_sy);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(ih - 1);
        let fy = ((sy - y0 as f64) * 256.0) as u32;
        let ify = 256 - fy;

        let row0 = &src[y0 * row_stride..(y0 + 1) * row_stride];
        let row1 = &src[y1 * row_stride..(y1 + 1) * row_stride];
        let out_row = &mut out[(dst_y0 + dy) * ow * 4..(dst_y0 + dy + 1) * ow * 4];

        for dx in 0..dst_w {
            let sx = (src_rect.loc.x + (dx as f64 + 0.5) * sx_step - 0.5).clamp(0.0, max_sx);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(iw - 1);
            let fx = ((sx - x0 as f64) * 256.0) as u32;
            let ifx = 256 - fx;

            let w00 = ifx * ify;
            let w10 = fx * ify;
            let w01 = ifx * fy;
            let w11 = fx * fy;

            let o0 = x0 * bpp;
            let o1 = x1 * bpp;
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

            let di = (dst_x0 + dx) * 4;
            out_row[di] = r as u8;
            out_row[di + 1] = g as u8;
            out_row[di + 2] = b as u8;
            out_row[di + 3] = 255;
        }
    }
}

fn hash_u64s(values: &[u64]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &v in values {
        h ^= v;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nearer_wallpaper_covers_the_screen_and_keeps_its_middle() {
        let screen = Rectangle::from_size((1920, 1080).into());
        assert_eq!(zoomed(screen, 1.0), screen);
        let near = zoomed(screen, 1.045);
        assert!(near.contains_rect(screen) && near.size.w > 1990);
        assert_eq!((near.loc.x * 2 + near.size.w, near.loc.y * 2 + near.size.h), (1920, 1080));
    }

    #[test]
    fn image_fit_cover_crops_wider_and_taller_images_centered() {
        // 4:3 image (1600x1200) on 16:9 output (1920x1080): fills width, crops top/bottom.
        let wide_out = compute_image_fit((1600, 1200), (1920, 1080), WallpaperFit::Cover);
        assert_eq!(wide_out.dst, Rectangle::from_size(Size::from((1920, 1080))));
        assert!((wide_out.src.loc.x - 0.0).abs() < 1e-6);
        assert!((wide_out.src.size.w - 1600.0).abs() < 1e-6);
        assert!((wide_out.src.size.h - 900.0).abs() < 1e-6);
        assert!((wide_out.src.loc.y - 150.0).abs() < 1e-6);
        assert!((wide_out.uv_scale[0] - 1.0).abs() < 1e-5);
        assert!((wide_out.uv_scale[1] - 0.75).abs() < 1e-5);
        assert!((wide_out.uv_offset[1] - 0.125).abs() < 1e-5);

        // Ultra-wide 21:9 image (2520x1080) on 16:9 output (1920x1080): fills height, crops sides.
        let wide_img = compute_image_fit((2520, 1080), (1920, 1080), WallpaperFit::Cover);
        assert_eq!(wide_img.dst, Rectangle::from_size(Size::from((1920, 1080))));
        assert!((wide_img.src.loc.x - 300.0).abs() < 1e-6);
        assert!((wide_img.src.size.w - 1920.0).abs() < 1e-6);
        assert!((wide_img.src.loc.y - 0.0).abs() < 1e-6);
        assert!((wide_img.src.size.h - 1080.0).abs() < 1e-6);
        assert!((wide_img.uv_scale[1] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn image_fit_contain_letterboxes_preserving_aspect_ratio() {
        // 4:3 image (1600x1200) on 16:9 output (1920x1080): scales to 1440x1080 centered horizontally.
        let fit = compute_image_fit((1600, 1200), (1920, 1080), WallpaperFit::Contain);
        assert_eq!(fit.src, Rectangle::from_size(Size::from((1600.0, 1200.0))));
        assert_eq!(
            fit.dst,
            Rectangle::new(Point::from((240, 0)), Size::from((1440, 1080)))
        );
        // Output left edge (v=0) maps to uv.x < 0 (letterbox), image left edge (240/1920=0.125) maps to 0.
        let u_left_edge = (240.0_f32 / 1920.0) * fit.uv_scale[0] + fit.uv_offset[0];
        let u_right_edge = (1680.0_f32 / 1920.0) * fit.uv_scale[0] + fit.uv_offset[0];
        assert!(u_left_edge.abs() < 1e-5);
        assert!((u_right_edge - 1.0).abs() < 1e-5);

        // Portrait rotated output (1080x1920) with landscape 16:9 image (1920x1080).
        let rot = compute_image_fit((1920, 1080), (1080, 1920), WallpaperFit::Contain);
        assert_eq!(rot.dst.size.w, 1080);
        assert_eq!(rot.dst.size.h, 608);
        assert_eq!(rot.dst.loc.x, 0);
        assert_eq!(rot.dst.loc.y, (1920 - 608) / 2);
    }

    #[test]
    fn image_fit_center_handles_smaller_larger_and_mixed_images() {
        // Smaller than output: centered with margins, no scaling.
        let small = compute_image_fit((800, 600), (1920, 1080), WallpaperFit::Center);
        assert_eq!(small.src, Rectangle::from_size(Size::from((800.0, 600.0))));
        assert_eq!(
            small.dst,
            Rectangle::new(Point::from((560, 240)), Size::from((800, 600)))
        );

        // Larger than output: centered crop at 1:1 pixels.
        let big = compute_image_fit((2560, 1440), (1920, 1080), WallpaperFit::Center);
        assert_eq!(
            big.src,
            Rectangle::new(Point::from((320.0, 180.0)), Size::from((1920.0, 1080.0)))
        );
        assert_eq!(big.dst, Rectangle::from_size(Size::from((1920, 1080))));

        // Wider but shorter than output: crops X, letterboxes Y.
        let mixed = compute_image_fit((2400, 600), (1920, 1080), WallpaperFit::Center);
        assert_eq!(
            mixed.src,
            Rectangle::new(Point::from((240.0, 0.0)), Size::from((1920.0, 600.0)))
        );
        assert_eq!(
            mixed.dst,
            Rectangle::new(Point::from((0, 240)), Size::from((1920, 600)))
        );
    }

    #[test]
    fn downscale_size_respects_output_resolution_4k_cap_and_never_upscales() {
        // Small images are never upscaled.
        assert_eq!(choose_downscale_size((800, 600), (1920, 1080)), (800, 600));
        assert_eq!(choose_downscale_size((1920, 1080), (1920, 1080)), (1920, 1080));

        // 8K image on 1080p output downscales directly to 1920x1080.
        assert_eq!(choose_downscale_size((7680, 4320), (1920, 1080)), (1920, 1080));

        // 4:3 large image on 1080p downscales so cover stays 1:1 sharp (1920x1440).
        assert_eq!(choose_downscale_size((4000, 3000), (1920, 1080)), (1920, 1440));

        // 8K image on 5K output is still capped at 4K (3840x2160).
        assert_eq!(choose_downscale_size((7680, 4320), (5120, 2880)), (3840, 2160));

        // Extremely wide panoramic image stays strictly within 4K bounds.
        let (w, h) = choose_downscale_size((12000, 1000), (1920, 1080));
        assert!(w <= MAX_DECODE_WIDTH && h <= MAX_DECODE_HEIGHT);
        assert_eq!((w, h), (3840, 320));
    }

    #[test]
    fn wallpaper_frame_pacer_caps_fps_at_30_across_refresh_rates() {
        assert_eq!(vblanks_per_wallpaper_frame(60_000), 2);
        assert_eq!(vblanks_per_wallpaper_frame(59_940), 2);
        assert_eq!(vblanks_per_wallpaper_frame(75_000), 3);
        assert_eq!(vblanks_per_wallpaper_frame(120_000), 4);
        assert_eq!(vblanks_per_wallpaper_frame(144_000), 5);
        assert_eq!(vblanks_per_wallpaper_frame(30_000), 1);

        // Simulate 10 seconds at 60 Hz (600 vblanks): must produce <= 300 ticks (<= 30 fps).
        let mut pacer_60 = WallpaperFramePacer::new();
        let mut ticks_60 = 0u32;
        for frame in 0..600u64 {
            let now = Duration::from_nanos(frame * 16_666_667);
            if pacer_60.try_advance(now, 60_000).is_some() {
                ticks_60 += 1;
            }
        }
        assert!(
            (295..=300).contains(&ticks_60),
            "expected ~300 ticks (30 fps) over 10s at 60Hz, got {ticks_60}"
        );

        // Simulate 10 seconds at 144 Hz (1440 vblanks): must produce <= 300 ticks (28.8 fps).
        let mut pacer_144 = WallpaperFramePacer::new();
        let mut ticks_144 = 0u32;
        for frame in 0..1440u64 {
            let now = Duration::from_nanos(frame * 6_944_444);
            if pacer_144.try_advance(now, 144_000).is_some() {
                ticks_144 += 1;
            }
        }
        assert!(
            (280..=300).contains(&ticks_144),
            "expected ~288 ticks (<=30 fps) over 10s at 144Hz, got {ticks_144}"
        );

        // Simulate 10 seconds at 1000 Hz burst calls: still strictly <= 300 ticks.
        let mut pacer_1k = WallpaperFramePacer::new();
        let mut ticks_1k = 0u32;
        for ms in 0..10_000u64 {
            if pacer_1k.try_advance(Duration::from_millis(ms), 60_000).is_some() {
                ticks_1k += 1;
            }
        }
        assert!(
            (295..=301).contains(&ticks_1k),
            "expected <=30 fps under 1000Hz stress, got {ticks_1k}"
        );
    }

    /// Needs a GPU: `FAVOR_RENDER_NODE=/dev/dri/renderD129 cargo test -- --ignored live_frames_`.
    #[test]
    fn the_wallpaper_stands_still_while_the_desktop_moves() {
        let mut appearance = Appearance::default();
        appearance.wallpaper = LiveWallpaper::Petals;
        appearance.animate_wallpaper = true;
        let mut mgr = WallpaperManager::new(&appearance, None);
        let mut now = Duration::from_secs(1);
        let mut run = |mgr: &mut WallpaperManager, ms: u64| {
            let from = mgr.live_time;
            for _ in 0..ms / 8 {
                now += Duration::from_millis(8);
                mgr.advance(now, 120_000, false);
            }
            mgr.live_time - from
        };
        let second = run(&mut mgr, 1000);
        assert!(second > 0.9, "{second}");
        // A mouse and a chip that keeps up: it goes on.
        mgr.set_rest(true, false, false);
        assert!(run(&mut mgr, 1000) > 0.9);
        // Under a finger it comes to a stop, a little later altogether.
        mgr.set_rest(true, false, true);
        let stop = run(&mut mgr, 300);
        assert!(stop > 0.02 && stop < 0.15, "{stop}");
        assert_eq!(run(&mut mgr, 1000), 0.0);
        assert!(mgr.look_waits() && !mgr.is_resting());
        // Something lies over it: still, and no frames are asked for.
        mgr.set_rest(false, true, true);
        assert!(run(&mut mgr, 100) == 0.0 && mgr.is_resting() && !mgr.look_waits());
        // It gets going again without a jump.
        mgr.set_rest(false, false, true);
        let (first, then) = (run(&mut mgr, 200), run(&mut mgr, 2000));
        assert!(!mgr.is_resting() && first < 0.06 && then > 1.2, "{first} {then}");
        // Frames that come late in movement tell a chip that is too weak.
        mgr.set_rest(true, false, false);
        assert!(!mgr.rest.hold);
        for _ in 0..8 {
            mgr.rest.drew = true;
            mgr.frame_shown(true);
        }
        mgr.set_rest(true, false, false);
        assert!(mgr.rest.hold);
    }

    #[test]
    #[ignore]
    fn live_frames_are_cheap_in_motion_and_exact_at_rest() {
        let node = std::env::var("FAVOR_RENDER_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
        let mut gles = crate::headless::open_renderer(&node).expect("open GPU");
        let mut shaders = ShaderCache::default();
        let size = Size::<i32, Physical>::from((1280, 720));
        let pixels = |gles: &mut GlesRenderer, tex: &mut GlesTexture| -> Vec<u8> {
            use smithay::backend::renderer::ExportMem;
            let fb = gles.bind(tex).expect("bind");
            let map = gles
                .copy_framebuffer(&fb, Rectangle::from_size(Size::from((size.w, size.h))), Fourcc::Abgr8888)
                .expect("copy");
            gles.map_texture(&map).expect("map").to_vec()
        };
        for kind in [LiveWallpaper::Aurora, LiveWallpaper::Prism, LiveWallpaper::Petals] {
            let mut appearance = Appearance::default();
            appearance.wallpaper = kind;
            appearance.animate_wallpaper = true;
            let mut mgr = WallpaperManager::new(&appearance, None);
            let mut now = Duration::from_secs(1);
            for _ in 0..20 {
                now += Duration::from_millis(40);
                mgr.advance(now, 60_000, false);
                mgr.prepare_render(&mut gles, &mut shaders, "A", size);
            }
            assert!(!mgr.live_cache["A"].exact && matches!(mgr.live_cache["A"].shading, Some(Some(_))));

            // Behind a window: the frame stays while time goes on.
            let commit = mgr.live_cache["A"].commit;
            mgr.set_covered("A", true);
            now += Duration::from_millis(40);
            mgr.advance(now, 60_000, false);
            mgr.prepare_render(&mut gles, &mut shaders, "A", size);
            assert_eq!(mgr.live_cache["A"].commit, commit);
            mgr.set_covered("A", false);
            mgr.prepare_render(&mut gles, &mut shaders, "A", size);
            assert_ne!(mgr.live_cache["A"].commit, commit);
            assert!(!mgr.live_cache["A"].exact);

            // Paused: one more frame, with every pixel shaded, and nothing after it.
            now += Duration::from_millis(40);
            mgr.advance(now, 60_000, true);
            mgr.prepare_render(&mut gles, &mut shaders, "A", size);
            assert!(mgr.live_cache["A"].exact);
            let commit = mgr.live_cache["A"].commit;
            mgr.prepare_render(&mut gles, &mut shaders, "A", size);
            assert_eq!(mgr.live_cache["A"].commit, commit);
            let mut shown = mgr.live_cache["A"].texture.clone();
            let mut full = mgr.render_to_new_texture(&mut gles, &mut shaders, size, None).expect("full frame");
            assert!(pixels(&mut gles, &mut shown) == pixels(&mut gles, &mut full), "{kind:?} at rest");
        }
    }

    #[test]
    fn wallpaper_manager_crossfade_and_lock_transition_settle_cleanly() {
        let mut appearance = Appearance::default();
        // Still wallpaper: this test is about crossfades, not the live animation.
        appearance.animate_wallpaper = false;
        let mut mgr = WallpaperManager::new(&appearance, None);
        mgr.has_rendered_once = true;
        assert!(!mgr.has_transition_animations());
        assert!(!mgr.is_live_animating());

        // Switching live wallpaper starts a 400 ms crossfade.
        appearance.wallpaper = LiveWallpaper::Prism;
        assert!(mgr.apply_appearance(&appearance, Duration::from_millis(1000)));
        assert!(mgr.has_transition_animations());
        assert!(mgr.advance(Duration::from_millis(1200), 60_000, false));
        assert!(mgr.has_transition_animations());
        assert!(mgr.advance(Duration::from_millis(1400), 60_000, false));
        assert!(!mgr.has_transition_animations());

        // Entering lock/overview starts a per-kind 600–900 ms lock transition (Prism = 700 ms).
        assert!(mgr.set_lock_active(true, Duration::from_millis(2000)));
        assert!(mgr.has_transition_animations());
        assert!(mgr.advance(Duration::from_millis(2350), 60_000, false));
        assert!(mgr.lock_morph() > 0.2 && mgr.lock_morph() < 0.8);
        assert!(mgr.unlock_breath().abs() < 1e-6);
        assert!(mgr.advance(Duration::from_millis(2700), 60_000, false));
        assert!((mgr.lock_morph() - 1.0).abs() < 1e-6);
        assert!(!mgr.has_transition_animations());

        // Leaving lock starts an asymmetric unlock transition (Prism = 640 ms) with breath impulse.
        assert!(mgr.set_lock_active(false, Duration::from_millis(3000)));
        assert!(mgr.has_transition_animations());
        assert!(mgr.advance(Duration::from_millis(3220), 60_000, false));
        assert!(mgr.lock_morph() > 0.05 && mgr.lock_morph() < 0.95);
        assert!(mgr.unlock_breath() > 0.5, "expected unlock breath impulse mid-unlock");
        assert!(mgr.advance(Duration::from_millis(3640), 60_000, false));
        assert!(mgr.lock_morph().abs() < 1e-6);
        assert!(mgr.unlock_breath().abs() < 1e-6);
        assert!(!mgr.has_transition_animations());
    }

    #[test]
    fn wallpaper_fps_eco_and_smooth_across_60_75_120_144_165_hz() {
        let rates = [
            (60_000u32, 2u32, 600u32),
            (75_000, 3, 750),
            (120_000, 4, 1200),
            (144_000, 5, 1440),
            (165_000, 6, 1650),
        ];
        for (refresh_mhz, expected_eco_vblanks, frames_in_10s) in rates {
            assert_eq!(
                vblanks_per_wallpaper_frame_for_mode(refresh_mhz, WallpaperFps::Eco),
                expected_eco_vblanks,
                "eco vblanks mismatch for {refresh_mhz} mHz"
            );
            assert_eq!(
                vblanks_per_wallpaper_frame_for_mode(refresh_mhz, WallpaperFps::Smooth),
                1,
                "smooth vblanks must be 1 for {refresh_mhz} mHz"
            );

            let frame_ns = 1_000_000_000_000u64 / u64::from(refresh_mhz);
            let mut eco_pacer = WallpaperFramePacer::new();
            let mut smooth_pacer = WallpaperFramePacer::new();
            let mut eco_ticks = 0u32;
            let mut smooth_ticks = 0u32;
            for frame in 0..u64::from(frames_in_10s) {
                let now = Duration::from_nanos(frame * frame_ns);
                if eco_pacer
                    .try_advance_with_mode(now, refresh_mhz, WallpaperFps::Eco)
                    .is_some()
                {
                    eco_ticks += 1;
                }
                if smooth_pacer
                    .try_advance_with_mode(now, refresh_mhz, WallpaperFps::Smooth)
                    .is_some()
                {
                    smooth_ticks += 1;
                }
            }
            let expected_eco_ticks = frames_in_10s / expected_eco_vblanks;
            assert!(
                eco_ticks.abs_diff(expected_eco_ticks) <= 5,
                "eco at {refresh_mhz} mHz: expected ~{expected_eco_ticks} ticks, got {eco_ticks}"
            );
            assert_eq!(
                smooth_ticks, frames_in_10s,
                "smooth at {refresh_mhz} mHz must hit every display frame"
            );
        }

        // Live switching between eco and smooth updates manager immediately without restart.
        let mut appearance = Appearance {
            animate_wallpaper: true,
            wallpaper_fps: WallpaperFps::Eco,
            ..Appearance::default()
        };
        let mut mgr = WallpaperManager::new(&appearance, None);
        assert_eq!(mgr.vblanks_per_frame(60_000), 2);
        assert_eq!(mgr.vblanks_per_frame(144_000), 5);
        appearance.wallpaper_fps = WallpaperFps::Smooth;
        assert!(mgr.apply_appearance(&appearance, Duration::from_millis(500)));
        assert_eq!(mgr.wallpaper_fps(), WallpaperFps::Smooth);
        assert_eq!(mgr.vblanks_per_frame(60_000), 1);
        assert_eq!(mgr.vblanks_per_frame(144_000), 1);
    }

    #[test]
    fn pixman_lock_transition_crossfades_two_static_frames() {
        let appearance = Appearance::default();
        let mut mgr = WallpaperManager::new(&appearance, None);
        let mut renderer = smithay::backend::renderer::pixman::PixmanRenderer::new()
            .expect("create pixman renderer");
        let mut shaders = ShaderCache::default();
        let mut elements = Vec::new();

        // Settled desktop: emits 1 opaque buffer.
        mgr.push_output_elements(
            &mut elements,
            "Virtual-1",
            Size::from((160, 100)),
            Size::from((160, 100)),
            &mut shaders,
            &mut renderer,
        );
        assert_eq!(elements.len(), 1);

        // Start lock transition and advance to midpoint (160 ms of 320 ms Pixman crossfade):
        // emits 2 buffers (locked blended over desktop).
        assert!(mgr.set_lock_active(true, Duration::from_millis(1000)));
        assert!(mgr.advance(Duration::from_millis(1160), 60_000, false));
        elements.clear();
        mgr.push_output_elements(
            &mut elements,
            "Virtual-1",
            Size::from((160, 100)),
            Size::from((160, 100)),
            &mut shaders,
            &mut renderer,
        );
        assert_eq!(
            elements.len(),
            2,
            "Pixman lock transition must crossfade between desktop and locked static frames"
        );
        assert!(elements[0].alpha() > 0.1 && elements[0].alpha() < 0.9);
        assert!((elements[1].alpha() - 1.0).abs() < 1e-6);

        // Settled locked: emits 1 opaque locked buffer.
        assert!(mgr.advance(Duration::from_millis(2000), 60_000, false));
        elements.clear();
        mgr.push_output_elements(
            &mut elements,
            "Virtual-1",
            Size::from((160, 100)),
            Size::from((160, 100)),
            &mut shaders,
            &mut renderer,
        );
        assert_eq!(elements.len(), 1);
        assert!((elements[0].alpha() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn pixman_static_wallpaper_releases_cpu_rgba_after_cache_build_and_rebuilds_on_resize() {
        let tmp = std::env::temp_dir().join(format!(
            "favor-wp-rss-test-{}.png",
            std::process::id()
        ));
        let img = image::RgbImage::from_fn(64, 48, |x, y| {
            image::Rgb([(x * 4) as u8, (y * 5) as u8, 128])
        });
        img.save(&tmp).expect("save test wallpaper png");

        let appearance = Appearance {
            wallpaper_image: tmp.to_string_lossy().into_owned(),
            ..Appearance::default()
        };
        let mut mgr = WallpaperManager::new(&appearance, None);

        // Before first Pixman render, the decoded image is staged in `cpu`.
        assert!(matches!(
            mgr.current,
            WallpaperLayer::Image { cpu: Some(_), .. }
        ));

        let mut renderer = smithay::backend::renderer::pixman::PixmanRenderer::new()
            .expect("create pixman renderer");
        let mut shaders = ShaderCache::default();
        let mut elements = Vec::new();
        mgr.push_output_elements(
            &mut elements,
            "Virtual-1",
            Size::from((160, 100)),
            Size::from((160, 100)),
            &mut shaders,
            &mut renderer,
        );
        assert_eq!(elements.len(), 1);
        assert!(mgr.pixman_cache.contains_key("Virtual-1"));
        assert!(
            matches!(mgr.current, WallpaperLayer::Image { cpu: None, .. }),
            "full-size decoded RGBA buffer must be released after building Pixman MemoryRenderBuffer"
        );

        // Output resize rebuilds the Pixman cache cleanly from disk and again drops the decoded image.
        elements.clear();
        mgr.push_output_elements(
            &mut elements,
            "Virtual-1",
            Size::from((200, 120)),
            Size::from((200, 120)),
            &mut shaders,
            &mut renderer,
        );
        assert_eq!(elements.len(), 1);
        assert_eq!(
            mgr.pixman_cache.get("Virtual-1").map(|c| c.key.phys_size),
            Some((200, 120))
        );
        assert!(matches!(
            mgr.current,
            WallpaperLayer::Image { cpu: None, .. }
        ));

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wallpaper_uniforms_include_accent_vec3_and_value() {
        let names = wallpaper_uniform_names();
        assert!(
            names
                .iter()
                .any(|u| u.name == ACCENT_UNIFORM && u.type_ == UniformType::_3f),
            "wallpaper_uniform_names must register u_accent as vec3 (_3f)"
        );
        assert!(
            names
                .iter()
                .any(|u| u.name == AUDIO_UNIFORM && u.type_ == UniformType::_4f),
            "wallpaper_uniform_names must register u_audio as vec4 (_4f)"
        );

        let coral = accent_from_rgb(Accent::Coral.rgb());
        let params = WallpaperParams {
            accent: coral,
            ..WallpaperParams::default()
        };
        let uniforms = build_wallpaper_uniforms_with_audio(&params, [0.4, 0.6, 0.3, 0.2, 99.0, 99.0, 99.0, 99.0, 0.0]);
        let accent_uniform = uniforms
            .iter()
            .find(|u| u.name == ACCENT_UNIFORM)
            .expect("build_wallpaper_uniforms must pass u_accent");
        assert_eq!(accent_uniform.name, ACCENT_UNIFORM);
        let audio_uniform = uniforms
            .iter()
            .find(|u| u.name == AUDIO_UNIFORM)
            .expect("build_wallpaper_uniforms must pass u_audio");
        assert_eq!(audio_uniform.name, AUDIO_UNIFORM);
        assert_eq!(uniforms.len(), UNIFORMS.len() + 4);
    }

    #[test]
    fn audio_reactor_gates_on_setting_gpu_effects_and_pause() {
        // The default is on; start from a setting the user turned off.
        let mut appearance = Appearance { wallpaper_audio_reactive: false, ..Appearance::default() };
        let mut mgr = WallpaperManager::new(&appearance, None);
        assert!(!mgr.should_run_audio_reactor());
        assert!(!mgr.is_audio_reactor_running());
        assert_eq!(mgr.audio_bands(), AudioBands::ZERO);

        // Turning off effects_auto_off or enabling pixman keeps audio capture off even when setting is on.
        appearance.wallpaper_audio_reactive = true;
        appearance.effects_auto_off = true;
        assert!(mgr.apply_appearance(&appearance, Duration::from_millis(100)));
        assert!(!mgr.should_run_audio_reactor());
        assert!(!mgr.is_audio_reactor_running());

        // With effects_auto_off cleared and animate_wallpaper on, audio reactor starts live.
        appearance.effects_auto_off = false;
        assert!(mgr.apply_appearance(&appearance, Duration::from_millis(200)));
        assert!(mgr.should_run_audio_reactor());
        assert!(mgr.is_audio_reactor_running());

        // Pausing live wallpaper (e.g. screen off or occluded by fullscreen window) stops capture.
        mgr.advance(Duration::from_millis(250), 60_000, true);
        assert!(!mgr.should_run_audio_reactor());
        assert!(!mgr.is_audio_reactor_running());

        // Switching to Pixman software renderer keeps capture off.
        mgr.advance(Duration::from_millis(300), 60_000, false);
        assert!(mgr.is_audio_reactor_running());
        let mut renderer = smithay::backend::renderer::pixman::PixmanRenderer::new()
            .expect("create pixman renderer");
        let mut shaders = ShaderCache::default();
        let mut elements = Vec::new();
        mgr.push_output_elements(
            &mut elements,
            "Virtual-1",
            Size::from((120, 80)),
            Size::from((120, 80)),
            &mut shaders,
            &mut renderer,
        );
        assert!(!mgr.should_run_audio_reactor());
        assert!(!mgr.is_audio_reactor_running());
        assert_eq!(mgr.audio_bands(), AudioBands::ZERO);
    }

    #[test]
    fn wallpaper_manager_accent_crossfades_over_400ms_and_invalidates_pixman_cache() {
        let mut appearance = Appearance {
            accent: Accent::Ocean,
            ..Appearance::default()
        };
        let mut mgr = WallpaperManager::new(&appearance, None);
        mgr.has_rendered_once = true;
        let ocean = accent_from_rgb(Accent::Ocean.rgb());
        let coral = accent_from_rgb(Accent::Coral.rgb());
        assert_eq!(mgr.current_accent_rgb(), ocean);

        // Changing accent starts a smooth 400 ms transition.
        appearance.accent = Accent::Coral;
        assert!(mgr.apply_appearance(&appearance, Duration::from_millis(1000)));
        assert!(mgr.has_transition_animations());

        // Midpoint (200 ms): RGB is smoothly interpolated between Ocean and Coral.
        assert!(mgr.advance(Duration::from_millis(1200), 60_000, false));
        let mid = mgr.current_accent_rgb();
        assert!(
            (mid[0] - ocean[0]).abs() > 0.1 && (mid[0] - coral[0]).abs() > 0.1,
            "expected midpoint accent between Ocean {ocean:?} and Coral {coral:?}, got {mid:?}"
        );
        assert!(mgr.has_transition_animations());

        // End (400 ms): settles cleanly on Coral.
        assert!(mgr.advance(Duration::from_millis(1400), 60_000, false));
        let settled = mgr.current_accent_rgb();
        for c in 0..3 {
            assert!((settled[c] - coral[c]).abs() < 1e-5);
        }
        assert!(!mgr.has_transition_animations());

        // Pixman cache key tracks accent RGB and rebuilds on accent change.
        let mut renderer = smithay::backend::renderer::pixman::PixmanRenderer::new()
            .expect("create pixman renderer");
        let mut shaders = ShaderCache::default();
        let mut elements = Vec::new();
        mgr.push_output_elements(
            &mut elements,
            "Virtual-1",
            Size::from((120, 80)),
            Size::from((120, 80)),
            &mut shaders,
            &mut renderer,
        );
        assert_eq!(
            mgr.pixman_cache.get("Virtual-1").map(|c| c.key.accent_rgb),
            Some(Accent::Coral.rgb())
        );

        appearance.accent = Accent::Emerald;
        assert!(mgr.apply_appearance(&appearance, Duration::from_millis(2000)));
        elements.clear();
        mgr.push_output_elements(
            &mut elements,
            "Virtual-1",
            Size::from((120, 80)),
            Size::from((120, 80)),
            &mut shaders,
            &mut renderer,
        );
        assert_eq!(
            mgr.pixman_cache.get("Virtual-1").map(|c| c.key.accent_rgb),
            Some(Accent::Emerald.rgb())
        );
    }
}
