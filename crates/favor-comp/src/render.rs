use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        drm::DrmDeviceFd,
        renderer::{
            damage::{Error as OutputDamageTrackerError, OutputDamageTracker, RenderOutputResult},
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::{SolidColorBuffer, SolidColorRenderElement},
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                utils::{
                    ConstrainAlign, ConstrainScaleBehavior, CropRenderElement, Relocate, RelocateRenderElement,
                    RescaleRenderElement,
                },
                AsRenderElements, Element, Id, Kind, RenderElement, UnderlyingStorage, Wrap,
            },
            gles::{
                GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture,
                Uniform, UniformName, UniformType,
            },
            multigpu::{gbm::GbmGlesBackend, Error as MultiError, MultiRenderer},
            pixman::{PixmanError, PixmanFrame, PixmanRenderer},
            utils::{CommitCounter, DamageSet, OpaqueRegions},
            Bind, Color32F, ContextId, ImportAll, ImportMem, Offscreen, Renderer, Texture,
        },
    },
    desktop::{
        layer_map_for_output,
        space::{constrain_space_element, ConstrainBehavior, ConstrainReference, Space, SpaceElement},
        PopupManager,
    },
    output::Output,
    utils::{Buffer as BufferCoord, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::shell::wlr_layer::Layer as WlrLayer,
};
use tracing::warn;
use favor_wallpaper::adaptive::AdaptivePrograms;

use crate::{
    anim::{
        aspect_cover_scale, genie_content_alpha, genie_shadow_alpha, genie_shadow_rect,
        genie_uniforms, CrossfadeWeights, GenieParams, GenieUniforms, WindowAnim,
        WindowVisualTransform,
    },
    background::{
        live_wallpaper_cache_key, wallpaper_uniform_names, CachedWallpaperElement,
        WallpaperImageElement, WallpaperManager, GAUSSIAN_BLUR_TEX_SHADER,
        WALLPAPER_IMAGE_TEX_SHADER,
    },
    blur::{
        acrylic_action, acrylic_region, acrylic_src_rect, mica_src_rect, rect_contains_rect,
        should_use_acrylic, window_wants_glass, MAX_ACRYLIC_WINDOWS, AcrylicCheck, AcrylicFpsGuard, GlassUnderlay,
        MicaAction, MicaFrame, MicaTargets, MicaUnderlayElement, MICA_TEX_SHADER,
    },
    builtin_shell::{BuiltinShell, ShellGlesTextureElement},
    soft_fx::{SoftFx, SoftPatchElement},
    decorations::{DecorationTheme, HEADER_BAR_HEIGHT, WINDOW_CORNER_RADIUS},
    drawing::{PointerRenderElement, CLEAR_COLOR, CLEAR_COLOR_FULLSCREEN},
    protocols::{
        screencopy::{fulfill_copy, PendingCopyTarget, PendingScreencopy, ScreencopyRenderer},
        session_lock::{SessionLock, LOCK_FALLBACK_COLOR},
    },
    screenshot::{
        capture_output_to_targets, crop_rgba, logical_rect_to_physical_crop, Shot,
        CaptureResult, CaptureTarget, RecordCapturePlan, RecordTarget, RecordingState,
        ScreenshotRenderer,
    },
    shell::{WindowElement, WindowRenderElement},
    rotation_transition::{RotationStageUniforms, RotationTransition},
    theme_transition::{ThemeRevealUniforms, ThemeTransition},
    wm::{WindowSnapState, WmState},
};
use favor_shell::overview::{
    arrange as arrange_overview_windows, overview_windows_area, RgbaThumb, OVERVIEW_WINDOW_GAP,
};

type GlesUdevRenderer<'a> = MultiRenderer<
    'a,
    'a,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
>;

const WINDOW_SHADOW_SHADER: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec2 u_rect_min;
uniform vec2 u_rect_max;
uniform float u_radius;
// Key shadow (short, offset down) and ambient shadow (wide, centred), like macOS/GNOME.
uniform float u_sigma;
uniform float u_opacity;
uniform float u_key_offset;
uniform float u_sigma2;
uniform float u_opacity2;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// Blurred rounded rectangle (Evan Wallace, "Fast rounded rectangle shadows"): exact gaussian
// blur along x via erf, 4-tap integration along y — soft, physically plausible falloff
// instead of a dark band at the edge.
vec2 erf2(vec2 x) {
    vec2 s = sign(x), a = abs(x);
    x = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    x *= x;
    return s - s / (x * x);
}
float gauss(float x, float sigma) {
    return exp(-(x * x) / (2.0 * sigma * sigma)) / (2.50662827 * sigma);
}
float shadow_x(float x, float y, float sigma, float corner, vec2 half_size) {
    float delta = min(half_size.y - corner - abs(y), 0.0);
    float curved = half_size.x - corner + sqrt(max(0.0, corner * corner - delta * delta));
    vec2 integral = 0.5 + 0.5 * erf2((x + vec2(-curved, curved)) * (0.70710678 / sigma));
    return integral.y - integral.x;
}
float box_shadow(vec2 lower, vec2 upper, vec2 p, float sigma, float corner) {
    vec2 center = (lower + upper) * 0.5;
    vec2 half_size = (upper - lower) * 0.5;
    p -= center;
    float low = p.y - half_size.y;
    float high = p.y + half_size.y;
    float start = clamp(-3.0 * sigma, low, high);
    float end = clamp(3.0 * sigma, low, high);
    float step = (end - start) / 4.0;
    float y = start + step * 0.5;
    float value = 0.0;
    for (int i = 0; i < 4; i++) {
        value += shadow_x(p.x, p.y - y, sigma, corner, half_size) * gauss(y, sigma) * step;
        y += step;
    }
    return value;
}
float sd_rounded_box(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec2 p = v_coords * size;
    vec2 half_size = 0.5 * (u_rect_max - u_rect_min);
    float r = min(u_radius, min(half_size.x, half_size.y));
    float key = box_shadow(u_rect_min + vec2(0.0, u_key_offset), u_rect_max + vec2(0.0, u_key_offset), p, max(u_sigma, 0.5), r);
    float ambient = box_shadow(u_rect_min, u_rect_max, p, max(u_sigma2, 0.5), r);
    float a = clamp(key * u_opacity + ambient * u_opacity2, 0.0, 1.0);
    // Nothing under the window itself (its rounded corners stay clean).
    float d = sd_rounded_box(p - 0.5 * (u_rect_min + u_rect_max), half_size, r);
    a *= smoothstep(-1.0, 1.0, d) * alpha;

    vec4 out_col = vec4(0.0, 0.0, 0.0, a);
#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        out_col = vec4(0.0, 0.2, 0.0, 0.2) + out_col * 0.8;
    }
#endif
    gl_FragColor = out_col;
}
"#;

const SNAP_PREVIEW_SHADER: &str = r#"
precision mediump float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec3 u_color;
uniform float u_radius;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float sd_rounded_box(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec2 p = v_coords * size;
    vec2 center = 0.5 * size;
    vec2 half_size = max(0.5 * size - vec2(1.0), vec2(1.0));
    float r = min(u_radius, min(half_size.x, half_size.y));
    float d = sd_rounded_box(p - center, half_size, r);

    float fill = 1.0 - smoothstep(-0.75, 0.75, d);
    float border = (1.0 - smoothstep(-0.75, 0.75, abs(d + 1.0) - 1.0)) * fill;
    float a = clamp(fill * 0.20 + border * 0.62, 0.0, 1.0) * alpha;

    vec4 out_col = vec4(u_color * a, a);
#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        out_col = vec4(0.0, 0.2, 0.0, 0.2) + out_col * 0.8;
    }
#endif
    gl_FragColor = out_col;
}
"#;

const ROUNDED_TEX_SHADER: &str = r#"#version 100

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

uniform vec4 u_frag_mat;
uniform vec2 u_frag_off;
uniform vec2 u_clip_min;
uniform vec2 u_clip_max;
uniform vec4 u_radii;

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
    vec4 color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0) * alpha;
#else
    color = color * alpha;
#endif

    vec2 phys = vec2(
        u_frag_mat.x * gl_FragCoord.x + u_frag_mat.y * gl_FragCoord.y + u_frag_off.x,
        u_frag_mat.z * gl_FragCoord.x + u_frag_mat.w * gl_FragCoord.y + u_frag_off.y
    );
    vec2 center = 0.5 * (u_clip_min + u_clip_max);
    vec2 half_size = max(0.5 * (u_clip_max - u_clip_min), vec2(1.0));
    float d = sd_rounded_box_4(phys - center, half_size, u_radii);
    float mask = 1.0 - smoothstep(-0.75, 0.75, d);
    color *= mask;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

const GENIE_TEX_SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

uniform vec2 u_win_pull;
uniform vec2 u_icon_pull;
uniform vec2 u_win_cross;
uniform vec2 u_icon_cross;
uniform vec2 u_bbox_size;
uniform float u_progress;
uniform float u_edge;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    float s;
    float c;
    float pull_px;
    float cross_px;
    if (u_edge < 0.5) {
        s = v_coords.y;
        c = v_coords.x;
        pull_px = u_bbox_size.y;
        cross_px = u_bbox_size.x;
    } else if (u_edge < 1.5) {
        s = 1.0 - v_coords.x;
        c = v_coords.y;
        pull_px = u_bbox_size.x;
        cross_px = u_bbox_size.y;
    } else {
        s = v_coords.x;
        c = v_coords.y;
        pull_px = u_bbox_size.x;
        cross_px = u_bbox_size.y;
    }

    float pinch_phase = smoothstep(0.0, 0.55, u_progress);
    float slide_phase = smoothstep(0.18, 1.0, u_progress);
    float s_far = mix(u_win_pull.x, u_icon_pull.x, slide_phase);
    float s_near = mix(u_win_pull.y, u_icon_pull.y, pinch_phase);
    float s_span = max(s_near - s_far, 0.0001);
    float v = (s - s_far) / s_span;

    float funnel_span = max(u_icon_pull.y - u_win_pull.x, 0.0001);
    float q = clamp((s - u_win_pull.x) / funnel_span, 0.0, 1.0);
    float curve = smoothstep(0.0, 1.0, q);
    float k = mix(slide_phase, 1.0, curve) * pinch_phase;

    float c_min = mix(u_win_cross.x, u_icon_cross.x, k);
    float c_max = mix(u_win_cross.y, u_icon_cross.y, k);
    float c_span = max(c_max - c_min, 0.0001);
    float u = (c - c_min) / c_span;

    float ds_min = (s - s_far) * pull_px;
    float ds_max = (s_near - s) * pull_px;
    float dc_min = (c - c_min) * cross_px;
    float dc_max = (c_max - c) * cross_px;
    float edge_px = min(min(ds_min, ds_max), min(dc_min, dc_max));
    float mask = smoothstep(-0.75, 0.75, edge_px);
    if (mask <= 0.001) {
        gl_FragColor = vec4(0.0);
        return;
    }

    vec2 tex_uv;
    if (u_edge < 0.5) {
        tex_uv = vec2(u, v);
    } else if (u_edge < 1.5) {
        tex_uv = vec2(1.0 - v, u);
    } else {
        tex_uv = vec2(v, u);
    }

    vec4 color = texture2D(tex, clamp(tex_uv, vec2(0.0), vec2(1.0)));
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    color *= mask * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif
    gl_FragColor = color;
}
"#;

/// Rounded rectangle with premultiplied fill and border (snap layouts panel).
const ROUNDED_FILL_SHADER: &str = r#"
precision mediump float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec4 u_fill;
uniform vec4 u_border;
uniform float u_radius;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float sd_rounded_box(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec2 p = v_coords * size;
    vec2 half_size = max(0.5 * size - vec2(0.5), vec2(0.5));
    float r = min(u_radius, min(half_size.x, half_size.y));
    float d = sd_rounded_box(p - 0.5 * size, half_size, r);
    float fill = 1.0 - smoothstep(-0.75, 0.75, d);
    float border = (1.0 - smoothstep(-0.6, 0.6, abs(d + 0.75) - 0.75)) * fill;
    vec4 c = u_fill * fill * (1.0 - border) + u_border * border;
    gl_FragColor = c * alpha;
}
"#;

/// The arrow of "back" at the edge (`back_arrow`): a plate with its own corners towards the edge and
/// away from it.
const BACK_ARROW_SHADER: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec2 u_center;
uniform vec2 u_half;
uniform vec4 u_plate;
uniform vec3 u_line;
uniform vec2 u_arrow;
uniform vec2 u_corners;
uniform float u_side;
uniform float u_ink;
uniform float u_alpha;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float segment(vec2 p, vec2 a, vec2 b) {
    vec2 pa = p - a;
    vec2 ba = b - a;
    return length(pa - ba * clamp(dot(pa, ba) / dot(ba, ba), 0.0, 1.0));
}

void main() {
    vec2 p = v_coords * size - u_center;
    p.x *= u_side;
    float r = min(p.x < 0.0 ? u_corners.x : u_corners.y, min(u_half.x, u_half.y));
    vec2 q = abs(p) - u_half + r;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
    float plate = 1.0 - smoothstep(-0.7, 0.7, d);
    plate *= smoothstep(0.0, 2.0, min(u_half.x, u_half.y));
    float shade = exp(-max(d, 0.0) * 0.16) * 0.14 * (1.0 - plate) * smoothstep(0.0, 8.0, u_half.x);
    // It points to the left on both sides.
    vec2 a0 = vec2(p.x * u_side, p.y);
    vec2 tip = vec2(-u_arrow.x * 0.5, 0.0);
    float stroke = min(segment(a0, tip, vec2(u_arrow.x * 0.5, u_arrow.y)), segment(a0, tip, vec2(u_arrow.x * 0.5, -u_arrow.y)));
    float line = (1.0 - smoothstep(1.4, 2.6, stroke)) * u_ink;
    vec3 rgb = u_plate.rgb * u_plate.a * plate;
    float a = u_plate.a * plate + shade;
    rgb = mix(rgb, u_line, line * plate);
    a = mix(a, 1.0, line * plate);
    vec4 out_col = vec4(rgb, a) * u_alpha * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        out_col = vec4(0.0, 0.2, 0.0, 0.2) + out_col * 0.8;
    }
#endif
    gl_FragColor = out_col;
}
"#;

/// The size of the picture the arrow is drawn in.
const BACK_ARROW_AREA: (i32, i32) = (190, 120);

/// Tablet mode comes or goes: a wave of light from the tile that was pressed.
const TABLET_WAVE_SHADER: &str = r#"
precision mediump float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec2 u_origin;
uniform vec3 u_color;
uniform float u_radius;
uniform float u_alpha;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// In units of the screen's height: pixels squared do not fit in mediump on mobile cards.
void main() {
    vec2 p = v_coords * vec2(size.x / max(size.y, 1.0), 1.0);
    float d = length(p - u_origin) - u_radius;
    float crest = exp(-d * d * 1400.0);
    float halo = exp(-d * d * 90.0);
    float wake = d < 0.0 ? exp(d * 4.5) : 0.0;
    float a = clamp(crest * 0.42 + halo * 0.20 + wake * 0.16, 0.0, 0.70) * u_alpha;
    vec3 rgb = mix(u_color, vec3(1.0), clamp(crest * 0.65 + halo * 0.10, 0.0, 1.0));
    vec4 out_col = vec4(rgb * a * alpha, a * alpha);

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        out_col = vec4(0.0, 0.2, 0.0, 0.2) + out_col * 0.8;
    }
#endif
    gl_FragColor = out_col;
}
"#;

/// Hot-corner pressure glow & trigger flash: quarter-circle radial accent gradient with an
/// expanding luminous light-wave ring on activation.
const HOT_CORNER_FX_SHADER: &str = r#"
precision mediump float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec2 u_origin;
uniform vec3 u_color;
uniform float u_glow_radius;
uniform float u_glow_alpha;
uniform float u_ring_radius;
uniform float u_ring_width;
uniform float u_ring_alpha;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec2 p = v_coords * size;
    float dist = length(p - u_origin);

    float r = dist / max(u_glow_radius, 1.0);
    float s = clamp(1.0 - r, 0.0, 1.0);
    float outer = s * s * sqrt(s);
    float core = exp(-r * r * 5.5) * 0.45 * (1.0 - smoothstep(0.80, 1.0, r));
    float glow_a = clamp((outer + core) * u_glow_alpha, 0.0, 0.65);
    vec3 glow_rgb = mix(u_color, vec3(1.0), core * 0.25);

    float ring_a = 0.0;
    vec3 ring_rgb = u_color;
    if (u_ring_alpha > 0.001) {
        float inv_w = 1.0 / max(u_ring_width, 1.0);
        float rd = (dist - u_ring_radius) * inv_w;
        float crest = exp(-(rd * rd) * 2.6);
        float wake_d = (dist - (u_ring_radius - u_ring_width * 0.55)) * inv_w;
        float wake = exp(-(wake_d * wake_d) * 0.7) * 0.35;
        float quad_fade = 1.0 - smoothstep(0.84, 1.0, dist / max(min(size.x, size.y), 1.0));
        ring_a = clamp((crest + wake) * u_ring_alpha * quad_fade, 0.0, 0.70);
        ring_rgb = mix(u_color, vec3(1.0), crest * 0.35);
    }

    vec3 rgb = ring_rgb * ring_a + glow_rgb * glow_a * (1.0 - ring_a);
    float a = clamp(ring_a + glow_a * (1.0 - ring_a), 0.0, 1.0);
    vec4 out_col = vec4(rgb * alpha, a * alpha);

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        out_col = vec4(0.0, 0.2, 0.0, 0.2) + out_col * 0.8;
    }
#endif
    gl_FragColor = out_col;
}
"#;

/// Circular-reveal overlay shader: shows the captured old-theme snapshot outside an expanding
/// soft-feathered circle while leaving the interior transparent, with a luminous accent rim.
const THEME_REVEAL_TEX_SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

uniform vec2 u_size;
uniform vec2 u_center;
uniform float u_radius;
uniform float u_feather;
uniform vec4 u_ring_color;
uniform float u_ring_alpha;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec2 pos = v_coords * u_size;
    float dist = length(pos - u_center);

    float f = max(u_feather, 1.0);
    float eff_f = clamp(u_radius * 1.5, 1.0, f);
    float mask = smoothstep(u_radius - eff_f, u_radius, dist);

    vec4 old_px = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    old_px = vec4(old_px.rgb, 1.0);
#endif
    vec4 base = old_px * mask;

    // Thin luminous accent rim (~2.5-3 px core + subtle soft glow) along the wave front.
    float ring_center = max(u_radius - 0.35 * eff_f, 0.0);
    float ring_d = dist - ring_center;
    float core = exp(-(ring_d * ring_d) / 3.2);
    float halo = exp(-(ring_d * ring_d) / 180.0) * 0.22;
    float ring_a = clamp((core + halo) * u_ring_color.a * u_ring_alpha, 0.0, 1.0);
    vec3 ring_rgb = mix(u_ring_color.rgb, vec3(1.0), core * 0.35);

    // Porter-Duff source-over (premultiplied): rim over masked old-theme snapshot.
    vec4 color = vec4(
        ring_rgb * ring_a + base.rgb * (1.0 - ring_a),
        ring_a + base.a * (1.0 - ring_a)
    ) * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif

    gl_FragColor = color;
}
"#;

/// Smooth screen rotation stage shader (`rotation_transition.rs`):
/// rotates and scales a captured output texture around the screen center with a morphing
/// rounded-rectangle mask, velocity-coupled 5-tap tangential motion blur, dark frosted vignette
/// backdrop + soft drop shadow behind the card, and an accent-tinted luminous glass rim.
const ROTATION_STAGE_TEX_SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

uniform vec2 u_dst_size;
uniform vec2 u_tex_size;
uniform vec2 u_card_size;
uniform float u_angle;
uniform float u_scale;
uniform float u_corner_radius;
uniform float u_blur_angle;
uniform float u_layer_alpha;
uniform float u_draw_backdrop;
uniform vec4 u_rim_color;
uniform float u_rim_alpha;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

vec3 sample_rotated(vec2 p, float ang, float inv_scale, vec2 sampled_size) {
    float c = cos(-ang);
    float s = sin(-ang);
    vec2 q = vec2(p.x * c - p.y * s, p.x * s + p.y * c) * inv_scale;
    vec2 uv = clamp(q / sampled_size + 0.5, vec2(0.0), vec2(1.0));
    return texture2D(tex, uv).rgb;
}

void main() {
    vec2 p = (v_coords - 0.5) * u_dst_size;
    float inv_scale = 1.0 / max(u_scale, 0.01);
    float c = cos(-u_angle);
    float s = sin(-u_angle);
    vec2 q = vec2(p.x * c - p.y * s, p.x * s + p.y * c) * inv_scale;

    // Rounded-rectangle signed distance field for the morphing card.
    vec2 half_card = 0.5 * u_card_size;
    float r = min(u_corner_radius, min(half_card.x, half_card.y));
    vec2 dvec = abs(q) - (half_card - vec2(r));
    float sdf = length(max(dvec, 0.0)) + min(max(dvec.x, dvec.y), 0.0) - r;
    float card_mask = 1.0 - smoothstep(-1.0, 1.0, sdf);

    // Aspect-fill (cover) inside u_card_size so t=0 (old) and t=1 (new) are exact 1:1 pixels.
    float cover = max(u_card_size.x / max(u_tex_size.x, 1.0), u_card_size.y / max(u_tex_size.y, 1.0));
    vec2 sampled_size = max(u_tex_size * cover, vec2(1.0));

    vec3 card_rgb;
    if (abs(u_blur_angle) > 0.00025) {
        vec3 s0 = sample_rotated(p, u_angle - 2.0 * u_blur_angle, inv_scale, sampled_size);
        vec3 s1 = sample_rotated(p, u_angle - 1.0 * u_blur_angle, inv_scale, sampled_size);
        vec3 s2 = sample_rotated(p, u_angle,                      inv_scale, sampled_size);
        vec3 s3 = sample_rotated(p, u_angle + 1.0 * u_blur_angle, inv_scale, sampled_size);
        vec3 s4 = sample_rotated(p, u_angle + 2.0 * u_blur_angle, inv_scale, sampled_size);
        card_rgb = s0 * 0.12 + s1 * 0.22 + s2 * 0.32 + s3 * 0.22 + s4 * 0.12;
    } else {
        vec2 uv = clamp(q / sampled_size + 0.5, vec2(0.0), vec2(1.0));
        card_rgb = texture2D(tex, uv).rgb;
    }

    vec4 color;
    if (u_draw_backdrop > 0.5) {
        // Deep glass ambient stage + soft exponential drop shadow around the turning card.
        vec2 centered_n = (v_coords - 0.5) * 2.0;
        float vig = clamp(1.0 - dot(centered_n, centered_n) * 0.42, 0.0, 1.0);
        vec3 stage_bg = mix(vec3(0.025, 0.032, 0.052), u_rim_color.rgb * 0.14 + vec3(0.05, 0.06, 0.095), vig);
        float shadow = exp(-max(sdf, 0.0) / 42.0) * 0.58 * (1.0 - card_mask);
        vec3 bg_with_shadow = stage_bg * (1.0 - shadow);

        vec3 rgb = mix(bg_with_shadow, card_rgb, card_mask);

        // Luminous glass rim hugging the rounded card contour mid-turn.
        float rim_core = exp(-(sdf * sdf) / 2.6);
        float rim_halo = exp(-(sdf * sdf) / 36.0) * 0.20;
        float rim_a = clamp((rim_core + rim_halo) * u_rim_alpha, 0.0, 1.0);
        vec3 rim_rgb = mix(u_rim_color.rgb, vec3(1.0), rim_core * 0.48);
        rgb = mix(rgb, rim_rgb, rim_a);

        color = vec4(rgb, 1.0) * alpha;
    } else {
        float a = clamp(card_mask * u_layer_alpha, 0.0, 1.0);
        color = vec4(card_rgb * a, a) * alpha;
    }

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif

    gl_FragColor = color;
}
"#;

/// Compiled custom GLES shaders cached per GL context.
#[derive(Debug, Clone)]
pub struct GlesShaders {
    pub shadow: GlesPixelProgram,
    pub snap_preview: GlesPixelProgram,
    pub rounded_fill: GlesPixelProgram,
    pub hot_corner_fx: GlesPixelProgram,
    pub tablet_wave: GlesPixelProgram,
    pub finger_light: GlesPixelProgram,
    pub finger_push: GlesTexProgram,
    pub pen_wave: GlesPixelProgram,
    pub pen_bend: GlesTexProgram,
    pub back_arrow: GlesPixelProgram,
    pub launch_fx: GlesPixelProgram,
    /// Full-screen release intro scene ([`crate::release_intro`]).
    pub release_intro: GlesPixelProgram,
    /// The desktop after the first setup ([`crate::first_light`]).
    pub first_light: GlesPixelProgram,
    pub rounded_tex: GlesTexProgram,
    pub genie: GlesTexProgram,
    pub wallpaper_image: GlesTexProgram,
    pub gaussian_blur: GlesTexProgram,
    pub theme_reveal: GlesTexProgram,
    pub rotation_stage: GlesTexProgram,
    /// Blurred wallpaper under frosted-glass app windows.
    pub mica: GlesTexProgram,
}

impl GlesShaders {
    fn compile(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        let shadow = renderer.compile_custom_pixel_shader(
            WINDOW_SHADOW_SHADER,
            &[
                UniformName::new("u_rect_min", UniformType::_2f),
                UniformName::new("u_rect_max", UniformType::_2f),
                UniformName::new("u_radius", UniformType::_1f),
                UniformName::new("u_sigma", UniformType::_1f),
                UniformName::new("u_opacity", UniformType::_1f),
                UniformName::new("u_key_offset", UniformType::_1f),
                UniformName::new("u_sigma2", UniformType::_1f),
                UniformName::new("u_opacity2", UniformType::_1f),
            ],
        )?;
        let snap_preview = renderer.compile_custom_pixel_shader(
            SNAP_PREVIEW_SHADER,
            &[
                UniformName::new("u_color", UniformType::_3f),
                UniformName::new("u_radius", UniformType::_1f),
            ],
        )?;
        let rounded_fill = renderer.compile_custom_pixel_shader(
            ROUNDED_FILL_SHADER,
            &[
                UniformName::new("u_fill", UniformType::_4f),
                UniformName::new("u_border", UniformType::_4f),
                UniformName::new("u_radius", UniformType::_1f),
            ],
        )?;
        let hot_corner_fx = renderer.compile_custom_pixel_shader(
            HOT_CORNER_FX_SHADER,
            &[
                UniformName::new("u_origin", UniformType::_2f),
                UniformName::new("u_color", UniformType::_3f),
                UniformName::new("u_glow_radius", UniformType::_1f),
                UniformName::new("u_glow_alpha", UniformType::_1f),
                UniformName::new("u_ring_radius", UniformType::_1f),
                UniformName::new("u_ring_width", UniformType::_1f),
                UniformName::new("u_ring_alpha", UniformType::_1f),
            ],
        )?;
        let tablet_wave = renderer.compile_custom_pixel_shader(
            TABLET_WAVE_SHADER,
            &[
                UniformName::new("u_origin", UniformType::_2f),
                UniformName::new("u_color", UniformType::_3f),
                UniformName::new("u_radius", UniformType::_1f),
                UniformName::new("u_alpha", UniformType::_1f),
            ],
        )?;
        let one = |n| UniformName::new(n, UniformType::_1f);
        let finger_light = renderer.compile_custom_pixel_shader(
            crate::finger_light::SHADER,
            &[
                UniformName::new("u_origin", UniformType::_2f),
                UniformName::new("u_color", UniformType::_3f),
                UniformName::new("u_second", UniformType::_3f),
                one("u_charge"),
                one("u_wrong"),
                UniformName::new("u_refused", UniformType::_2f),
                one("u_radius"),
                one("u_way"),
                one("u_time"),
            ],
        )?;
        let finger_push = renderer.compile_custom_texture_shader(
            crate::finger_light::PUSH_SHADER,
            &[UniformName::new("u_origin", UniformType::_2f), one("u_wide"), one("u_radius"), one("u_way")],
        )?;
        let two = |n| UniformName::new(n, UniformType::_2f);
        let pen_wave = renderer.compile_custom_pixel_shader(
            crate::pen_wave::SHADER,
            &[
                two("u_origin"),
                two("u_card"),
                UniformName::new("u_color", UniformType::_3f),
                UniformName::new("u_second", UniformType::_3f),
                one("u_radius"),
                one("u_way"),
                one("u_gather"),
            ],
        )?;
        let pen_bend = renderer.compile_custom_texture_shader(
            crate::pen_wave::BEND_SHADER,
            &[two("u_origin"), UniformName::new("u_rect", UniformType::_4f), one("u_radius"), one("u_strength")],
        )?;
        let back_arrow = renderer.compile_custom_pixel_shader(
            BACK_ARROW_SHADER,
            &[
                UniformName::new("u_center", UniformType::_2f),
                UniformName::new("u_half", UniformType::_2f),
                UniformName::new("u_plate", UniformType::_4f),
                UniformName::new("u_line", UniformType::_3f),
                UniformName::new("u_arrow", UniformType::_2f),
                UniformName::new("u_corners", UniformType::_2f),
                UniformName::new("u_side", UniformType::_1f),
                UniformName::new("u_ink", UniformType::_1f),
                UniformName::new("u_alpha", UniformType::_1f),
            ],
        )?;
        let launch_fx = renderer.compile_custom_pixel_shader(
            crate::launch_fx::LAUNCH_FX_SHADER,
            &[
                UniformName::new("u_tip", UniformType::_2f),
                UniformName::new("u_center", UniformType::_2f),
                UniformName::new("u_color", UniformType::_3f),
                UniformName::new("u_radii", UniformType::_4f),
                UniformName::new("u_arc", UniformType::_4f),
                UniformName::new("u_style", UniformType::_2f),
            ],
        )?;
        let release_intro = renderer.compile_custom_pixel_shader(
            crate::release_intro::SHADER,
            &[UniformName::new("u_t", UniformType::_1f)],
        )?;
        let first_light = renderer.compile_custom_pixel_shader(
            crate::first_light::SHADER,
            &[UniformName::new("u_t", UniformType::_1f)],
        )?;
        let rounded_tex = renderer.compile_custom_texture_shader(
            ROUNDED_TEX_SHADER,
            &[
                UniformName::new("u_frag_mat", UniformType::_4f),
                UniformName::new("u_frag_off", UniformType::_2f),
                UniformName::new("u_clip_min", UniformType::_2f),
                UniformName::new("u_clip_max", UniformType::_2f),
                UniformName::new("u_radii", UniformType::_4f),
            ],
        )?;
        let genie = renderer.compile_custom_texture_shader(
            GENIE_TEX_SHADER,
            &[
                UniformName::new("u_win_pull", UniformType::_2f),
                UniformName::new("u_icon_pull", UniformType::_2f),
                UniformName::new("u_win_cross", UniformType::_2f),
                UniformName::new("u_icon_cross", UniformType::_2f),
                UniformName::new("u_bbox_size", UniformType::_2f),
                UniformName::new("u_progress", UniformType::_1f),
                UniformName::new("u_edge", UniformType::_1f),
            ],
        )?;
        let wallpaper_image = renderer.compile_custom_texture_shader(
            WALLPAPER_IMAGE_TEX_SHADER,
            &[
                UniformName::new("u_uv_scale", UniformType::_2f),
                UniformName::new("u_uv_offset", UniformType::_2f),
                UniformName::new("u_bg_color", UniformType::_3f),
                UniformName::new("u_dim", UniformType::_1f),
            ],
        )?;
        let gaussian_blur = renderer.compile_custom_texture_shader(
            GAUSSIAN_BLUR_TEX_SHADER,
            &[UniformName::new("u_texel_dir", UniformType::_2f)],
        )?;
        let theme_reveal = renderer.compile_custom_texture_shader(
            THEME_REVEAL_TEX_SHADER,
            &[
                UniformName::new("u_size", UniformType::_2f),
                UniformName::new("u_center", UniformType::_2f),
                UniformName::new("u_radius", UniformType::_1f),
                UniformName::new("u_feather", UniformType::_1f),
                UniformName::new("u_ring_color", UniformType::_4f),
                UniformName::new("u_ring_alpha", UniformType::_1f),
            ],
        )?;
        let rotation_stage = renderer.compile_custom_texture_shader(
            ROTATION_STAGE_TEX_SHADER,
            &[
                UniformName::new("u_dst_size", UniformType::_2f),
                UniformName::new("u_tex_size", UniformType::_2f),
                UniformName::new("u_card_size", UniformType::_2f),
                UniformName::new("u_angle", UniformType::_1f),
                UniformName::new("u_scale", UniformType::_1f),
                UniformName::new("u_corner_radius", UniformType::_1f),
                UniformName::new("u_blur_angle", UniformType::_1f),
                UniformName::new("u_layer_alpha", UniformType::_1f),
                UniformName::new("u_draw_backdrop", UniformType::_1f),
                UniformName::new("u_rim_color", UniformType::_4f),
                UniformName::new("u_rim_alpha", UniformType::_1f),
            ],
        )?;
        let mica = renderer.compile_custom_texture_shader(
            MICA_TEX_SHADER,
            &[
                UniformName::new("u_frag_mat", UniformType::_4f),
                UniformName::new("u_frag_off", UniformType::_2f),
                UniformName::new("u_clip_min", UniformType::_2f),
                UniformName::new("u_clip_max", UniformType::_2f),
                UniformName::new("u_radii", UniformType::_4f),
                UniformName::new("u_saturation", UniformType::_1f),
                UniformName::new("u_noise", UniformType::_1f),
            ],
        )?;
        Ok(Self {
            shadow,
            snap_preview,
            rounded_fill,
            hot_corner_fx,
            tablet_wave,
            finger_light,
            finger_push,
            pen_wave,
            pen_bend,
            back_arrow,
            launch_fx,
            release_intro,
            first_light,
            rounded_tex,
            genie,
            wallpaper_image,
            gaussian_blur,
            theme_reveal,
            rotation_stage,
            mica,
        })
    }
}

/// Offscreen backing for a captured window frame (GPU texture on GLES, CPU buffer on Pixman).
#[derive(Debug, Clone)]
pub enum SnapshotBacking {
    Gles {
        context_id: ContextId<GlesTexture>,
        texture: GlesTexture,
    },
    Software {
        buffer: MemoryRenderBuffer,
    },
}

/// Captured snapshot of a window's last rendered frame (headerbar + content, no shadow).
#[derive(Debug, Clone)]
pub struct WindowSnapshot {
    pub id: Id,
    pub backing: SnapshotBacking,
    pub logical_size: Size<i32, Logical>,
    pub phys_size: Size<i32, Physical>,
}

/// Fingerprint of one render element below a glass window, used to detect changes / damage
/// inside the window's Acrylic capture rectangle.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ElementStamp {
    id: Id,
    geo: Rectangle<i32, Physical>,
    commit: CommitCounter,
    src_bits: [u64; 4],
    alpha_bits: u32,
    transform: Transform,
}

impl ElementStamp {
    fn from_element<E: Element>(elem: &E, scale: Scale<f64>) -> Self {
        let src = elem.src();
        Self {
            id: elem.id().clone(),
            geo: elem.geometry(scale),
            commit: elem.current_commit(),
            src_bits: [
                src.loc.x.to_bits(),
                src.loc.y.to_bits(),
                src.size.w.to_bits(),
                src.size.h.to_bits(),
            ],
            alpha_bits: elem.alpha().to_bits(),
            transform: elem.transform(),
        }
    }
}

/// Cached per-(output, window) Acrylic blurred backdrop and the scene state it was built from.
#[derive(Debug)]
struct AcrylicCacheEntry {
    targets: MicaTargets,
    capture_phys: Rectangle<i32, Physical>,
    win_phys: Rectangle<i32, Physical>,
    below_stamps: Vec<ElementStamp>,
    wp_stamps: Vec<ElementStamp>,
    built_at: Instant,
    generation: u64,
}

/// Cached frosted-glass placeholder card for a bufferless minimized window in Overview.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OverviewPlaceholderKey {
    app_id: String,
    title: String,
    dark: bool,
    accent_rgb: [u8; 3],
    phys_w: i32,
    phys_h: i32,
}

#[derive(Debug)]
struct OverviewPlaceholderEntry {
    key: OverviewPlaceholderKey,
    buffer: MemoryRenderBuffer,
}

/// See [`ShaderCache::left_frames`].
#[derive(Debug)]
struct LeftFrame {
    snap: WindowSnapshot,
    at: std::time::Instant,
    /// An X11 window without a title bar of ours: a full screen game among others.
    bare_x11: bool,
}

/// How long after losing the focus a window may still minimize itself because of it.
const LEFT_FRAME_LIFE: std::time::Duration = std::time::Duration::from_secs(3);

/// Is the frame a window had when it lost the focus a better picture of it than what it shows
/// `age` later, while it is being minimized?
fn left_frame_fits(age: std::time::Duration, was: Size<i32, Logical>, now: Size<i32, Logical>, bare_x11: bool) -> bool {
    age < LEFT_FRAME_LIFE && (bare_x11 || was != now)
}

/// Per-context cache of compiled GLES shaders, damage commit trackers, and offscreen window snapshots.
#[derive(Debug, Default)]
pub struct ShaderCache {
    /// The renderer in use has no shaders: effects come from `soft_fx`.
    software: bool,
    soft_fx: SoftFx,
    programs: HashMap<ContextId<GlesTexture>, Option<GlesShaders>>,
    live_wallpapers: HashMap<(ContextId<GlesTexture>, u8), Option<GlesPixelProgram>>,
    /// Programs for their cheap frames, next to the plain ones.
    adaptive_wallpapers: HashMap<(ContextId<GlesTexture>, u8), Option<AdaptivePrograms>>,
    commits: HashMap<Id, (u64, CommitCounter)>,
    window_snapshots: HashMap<u64, WindowSnapshot>,
    closing_snapshots: HashMap<u64, WindowSnapshot>,
    /// Recent frame of the focused window, refreshed while it draws, for the close animation
    /// of apps that close themselves (their own close button, Ctrl+Q): by the time the
    /// compositor learns about it the window is already gone.
    close_frames: HashMap<u64, (WindowSnapshot, std::time::Instant)>,
    /// The last frame of a window that has just lost the focus. A full screen game of Windows
    /// answers that by changing the display mode back: its window shrinks, turns black and only
    /// then asks to be minimized, too late for a picture of it.
    left_frames: HashMap<u64, LeftFrame>,
    /// Recent frames of the windows pressed against the top panel (their color tints it).
    tint_frames: HashMap<u64, (WindowSnapshot, std::time::Instant)>,
    tint_ids: HashMap<u64, Id>,
    launch_fx_sw_cache: Option<(u64, MemoryRenderBuffer)>,
    /// Cached SDF-rasterized corner badge for minimized windows in Overview `(dark, scale_centi, buf)`.
    overview_min_badge: Option<(bool, u32, MemoryRenderBuffer)>,
    /// The signs on the buttons of a small picture: which one, its pixels.
    pip_glyphs: HashMap<(crate::wm::pip::PipPart, i32), MemoryRenderBuffer>,
    /// The shade behind the circle that closes a picture, dark at the bottom.
    pip_shade: Option<MemoryRenderBuffer>,
    /// Pictures of programs in circles: which one, open, accent, dark, pixels.
    bubble_faces: HashMap<(u64, bool, Option<bool>, u32, bool, u32), MemoryRenderBuffer>,
    wheel_mark: Option<(([bool; 4], u32, i32), MemoryRenderBuffer)>,
    /// Cached software buffer upload of `BuiltinShell::cached_minimized_thumb` for Overview fallback.
    overview_min_thumbs: HashMap<u64, (u32, u32, usize, MemoryRenderBuffer)>,
    /// Cached frosted-glass placeholder cards for bufferless minimized windows in Overview.
    overview_placeholders: HashMap<u64, OverviewPlaceholderEntry>,
    /// Damage ids of the glass underlays, per window.
    glass_ids: HashMap<u64, Id>,
    /// Cached per-(output, window) Acrylic blurred backdrops (GLES only).
    acrylic: HashMap<(String, u64), AcrylicCacheEntry>,
    /// Frame-rate guardrail: latches fallback to Mica if FPS stays < 50 for 2 s.
    acrylic_fps_guard: AcrylicFpsGuard,
}

impl ShaderCache {
    pub fn window_snapshot(&self, window_id: u64) -> Option<&WindowSnapshot> {
        self.window_snapshots.get(&window_id)
    }

    pub fn closing_snapshot(&self, closing_id: u64) -> Option<&WindowSnapshot> {
        self.closing_snapshots.get(&closing_id)
    }

    pub fn get_or_compile(&mut self, renderer: &mut GlesRenderer) -> Option<GlesShaders> {
        let ctx_id = renderer.context_id();
        if let Some(cached) = self.programs.get(&ctx_id) {
            return cached.clone();
        }
        let compiled = match GlesShaders::compile(renderer) {
            Ok(shaders) => Some(shaders),
            Err(err) => {
                warn!("Failed to compile custom GLES shaders: {err}");
                None
            }
        };
        self.programs.insert(ctx_id, compiled.clone());
        compiled
    }

    /// Lazily compile and cache a live wallpaper fragment shader for the current GL context.
    pub fn get_or_compile_wallpaper(
        &mut self,
        renderer: &mut GlesRenderer,
        kind: favor_wallpaper::Kind,
    ) -> Option<GlesPixelProgram> {
        let key = (renderer.context_id(), live_wallpaper_cache_key(kind));
        if let Some(cached) = self.live_wallpapers.get(&key) {
            return cached.clone();
        }
        let names = wallpaper_uniform_names();
        let compiled = match renderer.compile_custom_pixel_shader(kind.shader(), &names) {
            Ok(program) => Some(program),
            Err(err) => {
                warn!(wallpaper = kind.key(), "Failed to compile live wallpaper shader: {err}");
                None
            }
        };
        self.live_wallpapers.insert(key, compiled.clone());
        compiled
    }

    /// The same for the programs of its cheap (adaptive) frames; `None` where they do not compile.
    pub fn get_or_compile_adaptive_wallpaper(
        &mut self,
        renderer: &mut GlesRenderer,
        kind: favor_wallpaper::Kind,
    ) -> Option<AdaptivePrograms> {
        let key = (renderer.context_id(), live_wallpaper_cache_key(kind));
        if let Some(cached) = self.adaptive_wallpapers.get(&key) {
            return cached.clone();
        }
        let compiled = match AdaptivePrograms::compile(renderer, kind, &wallpaper_uniform_names()) {
            Ok(programs) => Some(programs),
            Err(err) => {
                warn!(wallpaper = kind.key(), "No cheap frames for the live wallpaper: {err}");
                None
            }
        };
        self.adaptive_wallpapers.insert(key, compiled.clone());
        compiled
    }

    /// Stable damage id of the glass underlay of window `window_id`.
    fn glass_id(&mut self, window_id: u64) -> Id {
        self.glass_ids.entry(window_id).or_insert_with(Id::new).clone()
    }

    /// Reuses an already-cached Acrylic backdrop for `window_id` on GPU context `ctx`, if one
    /// exists (used when capturing window close/minimize snapshots).
    fn cached_acrylic_for_window(
        &self,
        window_id: u64,
        ctx: &ContextId<GlesTexture>,
        win_phys: Rectangle<f64, Physical>,
    ) -> Option<(MicaFrame, Rectangle<f64, BufferCoord>)> {
        let entry = self
            .acrylic
            .iter()
            .find(|((_, wid), e)| *wid == window_id && e.targets.context_id == *ctx)
            .map(|(_, e)| e)?;
        let src = acrylic_src_rect(win_phys, entry.capture_phys, entry.targets.out.size());
        Some((
            MicaFrame {
                context_id: entry.targets.context_id.clone(),
                texture: entry.targets.out.clone(),
                generation: entry.generation,
            },
            src,
        ))
    }

    /// Return a monotonic `CommitCounter` for `id` that increments only when `state_hash` changes.
    pub fn commit_for(&mut self, id: &Id, state_hash: u64) -> CommitCounter {
        let entry = self
            .commits
            .entry(id.clone())
            .or_insert_with(|| (state_hash, CommitCounter::default()));
        if entry.0 != state_hash {
            entry.0 = state_hash;
            entry.1.increment();
        }
        entry.1
    }
}

/// Capability trait bridging GLES (`GlesRenderer` / `MultiRenderer`) and software (`PixmanRenderer`).
pub trait FavorRenderer: Renderer + ImportAll + ImportMem + Sized {
    fn as_gles_renderer_mut(&mut self) -> Option<&mut GlesRenderer>;
    fn gles_shaders(&mut self, cache: &mut ShaderCache) -> Option<GlesShaders>;
    fn frame_as_gles_mut<'a, 'f, 'b>(
        frame: &'a mut Self::Frame<'f, 'b>,
    ) -> Option<&'a mut GlesFrame<'f, 'b>>;
    fn map_gles_error(err: GlesError) -> Self::Error;
    /// The software frame, for effects drawn without shaders.
    fn frame_as_pixman_mut<'a, 'f, 'b>(
        _frame: &'a mut Self::Frame<'f, 'b>,
    ) -> Option<&'a mut PixmanFrame<'f, 'b>> {
        None
    }
    fn map_pixman_error(_err: PixmanError) -> Self::Error {
        unreachable!("only PixmanRenderer draws software effects")
    }
    /// Renders `elements` into an offscreen snapshot backing (GPU texture on GLES, CPU buffer on Pixman).
    /// Must be called when no output framebuffer is currently bound.
    fn render_offscreen_snapshot<E: RenderElement<Self>>(
        &mut self,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
    ) -> Option<SnapshotBacking>;
    /// Renders `elements` into a GPU-resident `GlesTexture` with `clear_color` (no CPU readback).
    /// Returns `None` on non-GLES renderers or allocation/render failure.
    fn render_offscreen_gles_texture<E: RenderElement<Self>>(
        &mut self,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Option<(ContextId<GlesTexture>, GlesTexture)> {
        let _ = (phys_size, scale, elements, clear_color);
        None
    }
    /// Renders `elements` into an existing GPU-resident `GlesTexture` with `clear_color`.
    /// Returns `false` on non-GLES renderers or bind/render failure.
    fn render_elements_to_gles_texture<E: RenderElement<Self>>(
        &mut self,
        target: &mut GlesTexture,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> bool {
        let _ = (target, phys_size, scale, elements, clear_color);
        false
    }
}

impl FavorRenderer for GlesRenderer {
    fn as_gles_renderer_mut(&mut self) -> Option<&mut GlesRenderer> {
        Some(self)
    }

    fn gles_shaders(&mut self, cache: &mut ShaderCache) -> Option<GlesShaders> {
        cache.software = false;
        cache.get_or_compile(self)
    }

    fn frame_as_gles_mut<'a, 'f, 'b>(
        frame: &'a mut Self::Frame<'f, 'b>,
    ) -> Option<&'a mut GlesFrame<'f, 'b>> {
        Some(frame)
    }

    fn map_gles_error(err: GlesError) -> Self::Error {
        err
    }

    fn render_offscreen_snapshot<E: RenderElement<Self>>(
        &mut self,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
    ) -> Option<SnapshotBacking> {
        if phys_size.w <= 0 || phys_size.h <= 0 {
            return None;
        }
        let buf_size: Size<i32, BufferCoord> = (phys_size.w, phys_size.h).into();
        let mut tex: GlesTexture = self.create_buffer(Fourcc::Abgr8888, buf_size).ok()?;
        {
            let mut fb = self.bind(&mut tex).ok()?;
            let mut tracker = OutputDamageTracker::new(phys_size, scale, Transform::Normal);
            tracker
                .render_output(self, &mut fb, 0, elements, Color32F::TRANSPARENT)
                .ok()?;
        }
        Some(SnapshotBacking::Gles {
            context_id: self.context_id(),
            texture: tex,
        })
    }

    fn render_offscreen_gles_texture<E: RenderElement<Self>>(
        &mut self,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Option<(ContextId<GlesTexture>, GlesTexture)> {
        if phys_size.w <= 0 || phys_size.h <= 0 {
            return None;
        }
        let buf_size: Size<i32, BufferCoord> = (phys_size.w, phys_size.h).into();
        let mut tex: GlesTexture = self.create_buffer(Fourcc::Abgr8888, buf_size).ok()?;
        {
            let mut fb = self.bind(&mut tex).ok()?;
            let mut tracker = OutputDamageTracker::new(phys_size, scale, Transform::Normal);
            tracker
                .render_output(self, &mut fb, 0, elements, clear_color)
                .ok()?;
        }
        Some((self.context_id(), tex))
    }

    fn render_elements_to_gles_texture<E: RenderElement<Self>>(
        &mut self,
        target: &mut GlesTexture,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> bool {
        if phys_size.w <= 0 || phys_size.h <= 0 {
            return false;
        }
        let Ok(mut fb) = self.bind(target) else {
            return false;
        };
        let mut tracker = OutputDamageTracker::new(phys_size, scale, Transform::Normal);
        tracker
            .render_output(self, &mut fb, 0, elements, clear_color)
            .is_ok()
    }
}

impl FavorRenderer for GlesUdevRenderer<'_> {
    fn as_gles_renderer_mut(&mut self) -> Option<&mut GlesRenderer> {
        Some(self.as_mut())
    }

    fn gles_shaders(&mut self, cache: &mut ShaderCache) -> Option<GlesShaders> {
        cache.software = false;
        cache.get_or_compile(self.as_mut())
    }

    fn frame_as_gles_mut<'a, 'f, 'b>(
        frame: &'a mut Self::Frame<'f, 'b>,
    ) -> Option<&'a mut GlesFrame<'f, 'b>> {
        Some(frame.as_mut())
    }

    fn map_gles_error(err: GlesError) -> Self::Error {
        MultiError::Render(err)
    }

    fn render_offscreen_snapshot<E: RenderElement<Self>>(
        &mut self,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
    ) -> Option<SnapshotBacking> {
        if phys_size.w <= 0 || phys_size.h <= 0 {
            return None;
        }
        let buf_size: Size<i32, BufferCoord> = (phys_size.w, phys_size.h).into();
        let mut tex: GlesTexture = self.create_buffer(Fourcc::Abgr8888, buf_size).ok()?;
        {
            let mut fb = self.bind(&mut tex).ok()?;
            let mut tracker = OutputDamageTracker::new(phys_size, scale, Transform::Normal);
            tracker
                .render_output(self, &mut fb, 0, elements, Color32F::TRANSPARENT)
                .ok()?;
        }
        Some(SnapshotBacking::Gles {
            context_id: self.as_mut().context_id(),
            texture: tex,
        })
    }

    fn render_offscreen_gles_texture<E: RenderElement<Self>>(
        &mut self,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Option<(ContextId<GlesTexture>, GlesTexture)> {
        if phys_size.w <= 0 || phys_size.h <= 0 {
            return None;
        }
        let buf_size: Size<i32, BufferCoord> = (phys_size.w, phys_size.h).into();
        let mut tex: GlesTexture = self.create_buffer(Fourcc::Abgr8888, buf_size).ok()?;
        {
            let mut fb = self.bind(&mut tex).ok()?;
            let mut tracker = OutputDamageTracker::new(phys_size, scale, Transform::Normal);
            tracker
                .render_output(self, &mut fb, 0, elements, clear_color)
                .ok()?;
        }
        Some((self.as_mut().context_id(), tex))
    }

    fn render_elements_to_gles_texture<E: RenderElement<Self>>(
        &mut self,
        target: &mut GlesTexture,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> bool {
        if phys_size.w <= 0 || phys_size.h <= 0 {
            return false;
        }
        let Ok(mut fb) = self.bind(target) else {
            return false;
        };
        let mut tracker = OutputDamageTracker::new(phys_size, scale, Transform::Normal);
        tracker
            .render_output(self, &mut fb, 0, elements, clear_color)
            .is_ok()
    }
}

impl FavorRenderer for PixmanRenderer {
    fn as_gles_renderer_mut(&mut self) -> Option<&mut GlesRenderer> {
        None
    }

    fn gles_shaders(&mut self, cache: &mut ShaderCache) -> Option<GlesShaders> {
        cache.software = true;
        None
    }

    fn frame_as_pixman_mut<'a, 'f, 'b>(
        frame: &'a mut Self::Frame<'f, 'b>,
    ) -> Option<&'a mut PixmanFrame<'f, 'b>> {
        Some(frame)
    }

    fn map_pixman_error(err: PixmanError) -> Self::Error {
        err
    }

    fn frame_as_gles_mut<'a, 'f, 'b>(
        _frame: &'a mut Self::Frame<'f, 'b>,
    ) -> Option<&'a mut GlesFrame<'f, 'b>> {
        None
    }

    fn map_gles_error(_err: GlesError) -> Self::Error {
        unreachable!("PixmanRenderer never invokes GLES shaders")
    }

    fn render_offscreen_snapshot<E: RenderElement<Self>>(
        &mut self,
        phys_size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &[E],
    ) -> Option<SnapshotBacking> {
        let (w, h, rgba) = self
            .capture_elements_rgba(phys_size, scale, elements, Color32F::TRANSPARENT)
            .ok()?;
        let buffer = MemoryRenderBuffer::from_slice(
            &rgba,
            Fourcc::Abgr8888,
            (w as i32, h as i32),
            1,
            Transform::Normal,
            None,
        );
        Some(SnapshotBacking::Software { buffer })
    }
}

/// Custom pixel-shader element that works on both `GlesRenderer` and `MultiRenderer`.
#[derive(Debug, Clone)]
pub struct FavorPixelShaderElement {
    shader: GlesPixelProgram,
    id: Id,
    commit: CommitCounter,
    area: Rectangle<i32, Logical>,
    phys_size: Option<Size<i32, Physical>>,
    opaque: bool,
    alpha: f32,
    uniforms: Vec<Uniform<'static>>,
}

impl FavorPixelShaderElement {
    pub fn new(
        shader: GlesPixelProgram,
        id: Id,
        commit: CommitCounter,
        area: Rectangle<i32, Logical>,
        opaque: bool,
        alpha: f32,
        uniforms: Vec<Uniform<'_>>,
    ) -> Self {
        Self {
            shader,
            id,
            commit,
            area,
            phys_size: None,
            opaque,
            alpha,
            uniforms: uniforms.into_iter().map(|u| u.into_owned()).collect(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_phys_size(
        shader: GlesPixelProgram,
        id: Id,
        commit: CommitCounter,
        area: Rectangle<i32, Logical>,
        phys_size: Size<i32, Physical>,
        opaque: bool,
        alpha: f32,
        uniforms: Vec<Uniform<'_>>,
    ) -> Self {
        Self {
            shader,
            id,
            commit,
            area,
            phys_size: (phys_size.w > 0 && phys_size.h > 0).then_some(phys_size),
            opaque,
            alpha,
            uniforms: uniforms.into_iter().map(|u| u.into_owned()).collect(),
        }
    }

    fn buffer_size(&self) -> Size<i32, BufferCoord> {
        match self.phys_size {
            Some(phys) => Size::from((phys.w, phys.h)),
            None => self.area.size.to_buffer(1, Transform::Normal),
        }
    }
}

impl Element for FavorPixelShaderElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(self.buffer_size().to_f64())
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        match self.phys_size {
            Some(phys) => Rectangle::new(self.area.loc.to_physical_precise_round(scale), phys),
            None => self.area.to_physical_precise_round(scale),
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

impl<R: FavorRenderer> RenderElement<R> for FavorPixelShaderElement {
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
        gles_frame
            .render_pixel_shader_to(
                &self.shader,
                src,
                dst,
                self.buffer_size(),
                Some(damage),
                self.alpha,
                &self.uniforms,
            )
            .map_err(R::map_gles_error)
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Wraps a window surface element to apply GPU rounded-corner clipping on GLES
/// (and passes through unchanged on Pixman).
#[derive(Debug)]
pub struct RoundedSurfaceElement<E> {
    inner: E,
    program: Option<GlesTexProgram>,
    /// Rounded by the software renderer.
    soft: bool,
    clip_min: [f32; 2],
    clip_max: [f32; 2],
    radii: [f32; 4],
}

impl<E: Element> RoundedSurfaceElement<E> {
    /// Cut the corners in software when there are no shaders.
    pub fn software(mut self, software: bool) -> Self {
        self.soft = software && self.program.is_none() && self.radii.iter().any(|&r| r > 0.5);
        self
    }

    pub fn new(
        inner: E,
        program: Option<GlesTexProgram>,
        clip_rect_phys: Rectangle<f64, Physical>,
        radii: [f32; 4],
    ) -> Self {
        let use_shader = program.is_some() && radii.iter().any(|&r| r > 0.5);
        Self {
            inner,
            program: if use_shader { program } else { None },
            soft: false,
            clip_min: [clip_rect_phys.loc.x as f32, clip_rect_phys.loc.y as f32],
            clip_max: [
                (clip_rect_phys.loc.x + clip_rect_phys.size.w) as f32,
                (clip_rect_phys.loc.y + clip_rect_phys.size.h) as f32,
            ],
            radii,
        }
    }
}

impl<E: Element> Element for RoundedSurfaceElement<E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.inner.src()
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.program.is_some() {
            // Corners require blending so the rounded edge composites smoothly.
            OpaqueRegions::default()
        } else if self.soft {
            // Everything but the corners still hides what is below.
            let origin = self.geometry(scale).loc;
            let (x0, y0) = (self.clip_min[0].floor() as i32 - origin.x, self.clip_min[1].floor() as i32 - origin.y);
            let (x1, y1) = (self.clip_max[0].ceil() as i32 - origin.x, self.clip_max[1].ceil() as i32 - origin.y);
            let corners = self.radii.iter().enumerate().filter(|(_, r)| **r > 0.5).map(|(i, r)| {
                let r = r.ceil() as i32 + 1;
                let x = if i == 1 || i == 2 { x1 - r } else { x0 };
                let y = if i >= 2 { y1 - r } else { y0 };
                Rectangle::<i32, Physical>::new((x, y).into(), (r, r).into())
            });
            let regions = Rectangle::subtract_rects_many_in_place(
                self.inner.opaque_regions(scale).iter().copied().collect::<Vec<_>>(),
                corners,
            );
            OpaqueRegions::from_slice(&regions)
        } else {
            self.inner.opaque_regions(scale)
        }
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<R: FavorRenderer, E: RenderElement<R>> RenderElement<R> for RoundedSurfaceElement<E> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        if let (Some(program), Some(gles_frame)) = (self.program.as_ref(), R::frame_as_gles_mut(frame)) {
            let (frag_mat, frag_off) = frag_to_phys_transform(gles_frame.projection());
            gles_frame.override_default_tex_program(
                program.clone(),
                vec![
                    Uniform::new("u_frag_mat", frag_mat),
                    Uniform::new("u_frag_off", frag_off),
                    Uniform::new("u_clip_min", moved(self.clip_min)),
                    Uniform::new("u_clip_max", moved(self.clip_max)),
                    Uniform::new("u_radii", self.radii),
                ],
            );
            let res = self.inner.draw(frame, src, dst, damage, &[]);
            if let Some(gles_frame) = R::frame_as_gles_mut(frame) {
                gles_frame.clear_tex_program_override();
            }
            res
        } else if self.soft {
            let from = moved(self.clip_min);
            let clip = Rectangle::new(
                Point::from((f64::from(from[0]), f64::from(from[1]))),
                Size::from((
                    f64::from(self.clip_max[0] - self.clip_min[0]),
                    f64::from(self.clip_max[1] - self.clip_min[1]),
                )),
            );
            if let Some(soft) = R::frame_as_pixman_mut(frame) {
                soft.set_rounded_clip(Some((clip, self.radii)));
            }
            let res = self.inner.draw(frame, src, dst, damage, opaque_regions);
            if let Some(soft) = R::frame_as_pixman_mut(frame) {
                soft.set_rounded_clip(None);
            }
            res
        } else {
            self.inner.draw(frame, src, dst, damage, opaque_regions)
        }
    }

    #[inline]
    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        if self.program.is_some() || self.soft {
            // Rounded shader requires compositing rather than direct scanout.
            None
        } else {
            self.inner.underlying_storage(renderer)
        }
    }
}

impl<E> RoundedSurfaceElement<E> {
    /// Draws the rounded surface into an offscreen downscaled region covering `origin_phys` with
    /// physical-to-texture scale `(sx, sy)`, remapping the rounded clip rect into target FBO space.
    #[allow(clippy::too_many_arguments)]
    fn draw_in_region<R: FavorRenderer>(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        origin_phys: Point<f64, Physical>,
        sx: f64,
        sy: f64,
    ) -> Result<(), R::Error>
    where
        E: RenderElement<R>,
    {
        if let (Some(program), Some(gles_frame)) = (self.program.as_ref(), R::frame_as_gles_mut(frame)) {
            let (frag_mat, frag_off) = frag_to_phys_transform(gles_frame.projection());
            let clip_min = [
                ((f64::from(self.clip_min[0]) - origin_phys.x) * sx) as f32,
                ((f64::from(self.clip_min[1]) - origin_phys.y) * sy) as f32,
            ];
            let clip_max = [
                ((f64::from(self.clip_max[0]) - origin_phys.x) * sx) as f32,
                ((f64::from(self.clip_max[1]) - origin_phys.y) * sy) as f32,
            ];
            let rs = sx.min(sy);
            let radii = self.radii.map(|r| (f64::from(r) * rs) as f32);
            gles_frame.override_default_tex_program(
                program.clone(),
                vec![
                    Uniform::new("u_frag_mat", frag_mat),
                    Uniform::new("u_frag_off", frag_off),
                    Uniform::new("u_clip_min", clip_min),
                    Uniform::new("u_clip_max", clip_max),
                    Uniform::new("u_radii", radii),
                ],
            );
            let res = self.inner.draw(frame, src, dst, damage, &[]);
            if let Some(gles_frame) = R::frame_as_gles_mut(frame) {
                gles_frame.clear_tex_program_override();
            }
            res
        } else {
            self.inner.draw(frame, src, dst, damage, opaque_regions)
        }
    }
}

/// Zero-clone wrapper that maps an output render element into a shifted, downscaled offscreen
/// Acrylic texture covering `origin_phys` with physical-to-texture scale `(sx, sy)`.
struct RegionDownscaleElement<'a, R: FavorRenderer>
where
    R::TextureId: Clone + Send + Texture + 'static,
{
    inner: &'a OutputRenderElements<R, WindowRenderElement<R>>,
    mapped_geo: Rectangle<i32, Physical>,
    origin_phys: Point<f64, Physical>,
    sx: f64,
    sy: f64,
}

impl<'a, R: FavorRenderer> RegionDownscaleElement<'a, R>
where
    R::TextureId: Clone + Send + Texture + 'static,
{
    fn new(
        inner: &'a OutputRenderElements<R, WindowRenderElement<R>>,
        geo_phys: Rectangle<i32, Physical>,
        origin_phys: Point<f64, Physical>,
        sx: f64,
        sy: f64,
    ) -> Self {
        let x0 = ((f64::from(geo_phys.loc.x) - origin_phys.x) * sx).round() as i32;
        let y0 = ((f64::from(geo_phys.loc.y) - origin_phys.y) * sy).round() as i32;
        let x1 = ((f64::from(geo_phys.loc.x + geo_phys.size.w) - origin_phys.x) * sx).round() as i32;
        let y1 = ((f64::from(geo_phys.loc.y + geo_phys.size.h) - origin_phys.y) * sy).round() as i32;
        let mapped_geo = Rectangle::new(
            Point::from((x0, y0)),
            Size::from(((x1 - x0).max(1), (y1 - y0).max(1))),
        );
        Self {
            inner,
            mapped_geo,
            origin_phys,
            sx,
            sy,
        }
    }
}

impl<R: FavorRenderer> Element for RegionDownscaleElement<'_, R>
where
    R::TextureId: Clone + Send + Texture + 'static,
{
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.inner.src()
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.mapped_geo
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // Avoid rounding-induced over-culling in the 1/5 downscaled blur buffer.
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<R: FavorRenderer> RenderElement<R> for RegionDownscaleElement<'_, R>
where
    R::TextureId: Clone + Send + Texture + 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        match self.inner {
            OutputRenderElements::RoundedSurface(r) => {
                r.draw_in_region(frame, src, dst, damage, &[], self.origin_phys, self.sx, self.sy)
            }
            OutputRenderElements::RoundedHeader(r) => {
                r.draw_in_region(frame, src, dst, damage, &[], self.origin_phys, self.sx, self.sy)
            }
            other => other.draw(frame, src, dst, damage, &[]),
        }
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

thread_local! {
    static MOVED: std::cell::Cell<(i32, i32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Draws an element elsewhere than it was made for: round corners know their place on the screen
/// and have to come along.
pub(crate) fn drawn_moved<T>(by: Point<i32, Physical>, draw: impl FnOnce() -> T) -> T {
    let before = MOVED.replace((by.x, by.y));
    let res = draw();
    MOVED.set(before);
    res
}

fn moved(at: [f32; 2]) -> [f32; 2] {
    let (x, y) = MOVED.get();
    [at[0] + x as f32, at[1] + y as f32]
}

/// Invert `GlesFrame::projection()` composed with viewport NDC mapping so fragment shaders
/// convert `gl_FragCoord.xy` back to output physical coordinates under any output transform.
pub fn frag_to_phys_transform(projection: &[f32; 9]) -> ([f32; 4], [f32; 2]) {
    let a = projection[0];
    let c = projection[1];
    let b = projection[3];
    let d = projection[4];
    let tx = projection[6];
    let ty = projection[7];

    let det = a * d - b * c;
    if det.abs() < 1e-12 {
        return ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0]);
    }

    let sx = (a * a + b * b).sqrt();
    let sy = (c * c + d * d).sqrt();

    let inv_det = 1.0 / det;
    let m00 = (d * inv_det) * sx;
    let m01 = (-b * inv_det) * sy;
    let m10 = (-c * inv_det) * sx;
    let m11 = (a * inv_det) * sy;

    let rhs_x = -(1.0 + tx);
    let rhs_y = -(1.0 + ty);
    let off_x = (d * rhs_x - b * rhs_y) * inv_det;
    let off_y = (-c * rhs_x + a * rhs_y) * inv_det;

    ([m00, m01, m10, m11], [off_x, off_y])
}

/// GPU texture render element that applies the macOS-style Genie funnel shader (`GENIE_TEX_SHADER`).
#[derive(Debug, Clone)]
pub struct GenieTextureElement {
    texture: GlesTexture,
    program: GlesTexProgram,
    id: Id,
    commit: CommitCounter,
    area_f64: Rectangle<f64, Logical>,
    uniforms: GenieUniforms,
    alpha: f32,
}

impl GenieTextureElement {
    pub fn new(
        texture: GlesTexture,
        program: GlesTexProgram,
        id: Id,
        commit: CommitCounter,
        area_f64: Rectangle<f64, Logical>,
        uniforms: GenieUniforms,
        alpha: f32,
    ) -> Self {
        Self {
            texture,
            program,
            id,
            commit,
            area_f64,
            uniforms,
            alpha: alpha.clamp(0.0, 1.0),
        }
    }
}

impl Element for GenieTextureElement {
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
        let phys = self.area_f64.to_physical(scale);
        Rectangle::new(
            phys.loc.to_i32_round(),
            Size::from((
                phys.size.w.round().max(1.0) as i32,
                phys.size.h.round().max(1.0) as i32,
            )),
        )
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for GenieTextureElement {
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
        let uniforms = [
            Uniform::new("u_win_pull", self.uniforms.win_pull),
            Uniform::new("u_icon_pull", self.uniforms.icon_pull),
            Uniform::new("u_win_cross", self.uniforms.win_cross),
            Uniform::new("u_icon_cross", self.uniforms.icon_cross),
            Uniform::new(
                "u_bbox_size",
                [dst.size.w.max(1) as f32, dst.size.h.max(1) as f32],
            ),
            Uniform::new("u_progress", self.uniforms.progress),
            Uniform::new("u_edge", self.uniforms.edge),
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

/// GPU texture render element for a captured window snapshot (close animation & maximize crossfade)
/// with optional dynamic rounded-corner clipping.
#[derive(Debug, Clone)]
pub struct SnapshotTextureElement {
    texture: GlesTexture,
    rounded_program: Option<GlesTexProgram>,
    id: Id,
    commit: CommitCounter,
    area_f64: Rectangle<f64, Logical>,
    radii_log: [f32; 4],
    alpha: f32,
    src: Option<Rectangle<f64, BufferCoord>>,
}

impl SnapshotTextureElement {
    /// Draws only `src` of the texture (stretched over the area).
    pub fn with_src(mut self, src: Rectangle<f64, BufferCoord>) -> Self {
        self.src = Some(src);
        self
    }

    pub fn new(
        texture: GlesTexture,
        rounded_program: Option<GlesTexProgram>,
        id: Id,
        commit: CommitCounter,
        area_f64: Rectangle<f64, Logical>,
        radii_log: [f32; 4],
        alpha: f32,
    ) -> Self {
        let use_rounded = rounded_program.is_some() && radii_log.iter().any(|&r| r > 0.5);
        Self {
            texture,
            rounded_program: if use_rounded { rounded_program } else { None },
            id,
            commit,
            area_f64,
            radii_log,
            alpha: alpha.clamp(0.0, 1.0),
            src: None,
        }
    }
}

impl Element for SnapshotTextureElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.src.unwrap_or_else(|| Rectangle::from_size(self.texture.size().to_f64()))
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        let phys = self.area_f64.to_physical(scale);
        Rectangle::new(
            phys.loc.to_i32_round(),
            Size::from((
                phys.size.w.round().max(1.0) as i32,
                phys.size.h.round().max(1.0) as i32,
            )),
        )
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for SnapshotTextureElement {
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
        if let Some(program) = self.rounded_program.as_ref() {
            let (frag_mat, frag_off) = frag_to_phys_transform(gles_frame.projection());
            let scale_x = dst.size.w.max(1) as f32 / self.area_f64.size.w.max(1.0) as f32;
            let radii_phys = self.radii_log.map(|r| r * scale_x);
            let clip_min = [dst.loc.x as f32, dst.loc.y as f32];
            let clip_max = [(dst.loc.x + dst.size.w) as f32, (dst.loc.y + dst.size.h) as f32];
            let uniforms = [
                Uniform::new("u_frag_mat", frag_mat),
                Uniform::new("u_frag_off", frag_off),
                Uniform::new("u_clip_min", clip_min),
                Uniform::new("u_clip_max", clip_max),
                Uniform::new("u_radii", radii_phys),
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
                    Some(program),
                    &uniforms,
                )
                .map_err(R::map_gles_error)
        } else {
            gles_frame
                .render_texture_from_to(
                    &self.texture,
                    src,
                    dst,
                    damage,
                    &[],
                    Transform::Normal,
                    self.alpha,
                    None,
                    &[],
                )
                .map_err(R::map_gles_error)
        }
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// GPU texture render element compositing the captured old-theme snapshot with an expanding
/// circular cutout (`THEME_REVEAL_TEX_SHADER`).
#[derive(Debug, Clone)]
pub struct ThemeRevealElement {
    texture: GlesTexture,
    program: GlesTexProgram,
    id: Id,
    commit: CommitCounter,
    phys_size: Size<i32, Physical>,
    uniforms: ThemeRevealUniforms,
}

impl ThemeRevealElement {
    pub fn new(
        texture: GlesTexture,
        program: GlesTexProgram,
        id: Id,
        commit: CommitCounter,
        phys_size: Size<i32, Physical>,
        uniforms: ThemeRevealUniforms,
    ) -> Self {
        Self {
            texture,
            program,
            id,
            commit,
            phys_size,
            uniforms,
        }
    }
}

impl Element for ThemeRevealElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.phys_size)
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        1.0
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for ThemeRevealElement {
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
        let uniforms = [
            Uniform::new("u_size", self.uniforms.size_log),
            Uniform::new("u_center", self.uniforms.center_log),
            Uniform::new("u_radius", self.uniforms.radius_log),
            Uniform::new("u_feather", self.uniforms.feather_log),
            Uniform::new("u_ring_color", self.uniforms.ring_color),
            Uniform::new("u_ring_alpha", self.uniforms.ring_alpha),
        ];
        gles_frame
            .render_texture_from_to(
                &self.texture,
                src,
                dst,
                damage,
                &[],
                Transform::Normal,
                1.0,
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

/// Build the circular-reveal overlay element for `output_name` while `transition` is `Running`.
#[allow(clippy::too_many_arguments)]
pub fn build_theme_reveal_element<R>(
    transition: &ThemeTransition,
    output_name: &str,
    output_phys_size: Size<i32, Physical>,
    output_scale: Scale<f64>,
    now: Duration,
    accent: favor_config::Accent,
    renderer: &mut R,
    shader_cache: &mut ShaderCache,
) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if output_phys_size.w <= 0 || output_phys_size.h <= 0 {
        return None;
    }
    let gles_ctx = renderer.as_gles_renderer_mut().map(|g| g.context_id())?;
    let logical_size = output_phys_size.to_f64().to_logical(output_scale.x);
    let (snap, uniforms) = transition.sample_for_output(output_name, now, logical_size, accent)?;
    if snap.context_id != gles_ctx {
        return None;
    }
    let shaders = renderer.gles_shaders(shader_cache)?;
    let state_hash = hash_f32s(&[
        uniforms.size_log[0],
        uniforms.size_log[1],
        uniforms.center_log[0],
        uniforms.center_log[1],
        uniforms.radius_log,
        uniforms.feather_log,
        uniforms.ring_color[0],
        uniforms.ring_color[1],
        uniforms.ring_color[2],
        uniforms.ring_alpha,
    ]);
    let commit = shader_cache.commit_for(&snap.id, state_hash);
    Some(OutputRenderElements::ThemeReveal(ThemeRevealElement::new(
        snap.texture.clone(),
        shaders.theme_reveal,
        snap.id.clone(),
        commit,
        output_phys_size,
        uniforms,
    )))
}

/// GPU texture render element for one layer of the smooth screen rotation animation
/// (`ROTATION_STAGE_TEX_SHADER`).
#[derive(Debug, Clone)]
pub struct RotationStageElement {
    texture: GlesTexture,
    program: GlesTexProgram,
    id: Id,
    commit: CommitCounter,
    phys_size: Size<i32, Physical>,
    uniforms: RotationStageUniforms,
}

impl RotationStageElement {
    pub fn new(
        texture: GlesTexture,
        program: GlesTexProgram,
        id: Id,
        commit: CommitCounter,
        phys_size: Size<i32, Physical>,
        uniforms: RotationStageUniforms,
    ) -> Self {
        Self {
            texture,
            program,
            id,
            commit,
            phys_size,
            uniforms,
        }
    }
}

impl Element for RotationStageElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.phys_size)
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.uniforms.draw_backdrop > 0.5 {
            OpaqueRegions::from_slice(&[Rectangle::from_size(self.phys_size)])
        } else {
            OpaqueRegions::default()
        }
    }

    fn alpha(&self) -> f32 {
        1.0
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for RotationStageElement {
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
        let u = &self.uniforms;
        let uniforms = [
            Uniform::new("u_dst_size", u.dst_size_px),
            Uniform::new("u_tex_size", u.tex_size_px),
            Uniform::new("u_card_size", u.card_size_px),
            Uniform::new("u_angle", u.angle_rad),
            Uniform::new("u_scale", u.scale),
            Uniform::new("u_corner_radius", u.corner_radius_px),
            Uniform::new("u_blur_angle", u.blur_angle_rad),
            Uniform::new("u_layer_alpha", u.layer_alpha),
            Uniform::new("u_draw_backdrop", u.draw_backdrop),
            Uniform::new("u_rim_color", u.rim_color),
            Uniform::new("u_rim_alpha", u.rim_alpha),
        ];
        gles_frame
            .render_texture_from_to(
                &self.texture,
                src,
                dst,
                damage,
                &[],
                Transform::Normal,
                1.0,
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

/// Build the front-to-back `[old_layer, new_layer]` GPU elements for an active screen rotation.
#[allow(clippy::too_many_arguments)]
pub fn build_rotation_stage_elements<R>(
    transition: &RotationTransition,
    output_name: &str,
    new_texture: GlesTexture,
    new_context_id: smithay::backend::renderer::ContextId<GlesTexture>,
    output_phys_size: Size<i32, Physical>,
    output_scale: Scale<f64>,
    now: Duration,
    accent: favor_config::Accent,
    renderer: &mut R,
    shader_cache: &mut ShaderCache,
) -> Option<Vec<OutputRenderElements<R, WindowRenderElement<R>>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if output_phys_size.w <= 0 || output_phys_size.h <= 0 {
        return None;
    }
    let gles_ctx = renderer.as_gles_renderer_mut().map(|g| g.context_id())?;
    let (old_snap, new_layer_id, sample) = transition.sample_for_output(
        output_name,
        now,
        output_phys_size,
        output_scale.x as f32,
        accent,
    )?;
    if old_snap.context_id != gles_ctx || new_context_id != gles_ctx {
        return None;
    }
    let shaders = renderer.gles_shaders(shader_cache)?;
    let hash_u = |u: &RotationStageUniforms| {
        hash_f32s(&[
            u.dst_size_px[0],
            u.dst_size_px[1],
            u.tex_size_px[0],
            u.tex_size_px[1],
            u.card_size_px[0],
            u.card_size_px[1],
            u.angle_rad,
            u.scale,
            u.corner_radius_px,
            u.blur_angle_rad,
            u.layer_alpha,
            u.draw_backdrop,
            u.rim_alpha,
        ])
    };
    let mut out = Vec::with_capacity(2);
    // Front-to-back: old snapshot fading out on top (only when still visible), then live new frame
    // + glass ambient backdrop + accent rim underneath.
    if sample.old_uniforms.layer_alpha > 0.002 {
        let old_commit = shader_cache.commit_for(&old_snap.id, hash_u(&sample.old_uniforms));
        out.push(OutputRenderElements::RotationStage(
            RotationStageElement::new(
                old_snap.texture.clone(),
                shaders.rotation_stage.clone(),
                old_snap.id.clone(),
                old_commit,
                output_phys_size,
                sample.old_uniforms,
            ),
        ));
    }
    // Always advance commit on the live new layer because its texture contents are re-rendered
    // every frame as windows & shell reflow into the new orientation.
    let new_hash = hash_u(&sample.new_uniforms) ^ (now.as_nanos() as u64);
    let new_commit = shader_cache.commit_for(new_layer_id, new_hash);
    out.push(OutputRenderElements::RotationStage(
        RotationStageElement::new(
            new_texture,
            shaders.rotation_stage,
            new_layer_id.clone(),
            new_commit,
            output_phys_size,
            sample.new_uniforms,
        ),
    ));
    Some(out)
}

type WindowSurfacePipeline<R> =
    RoundedSurfaceElement<RescaleRenderElement<CropRenderElement<WaylandSurfaceRenderElement<R>>>>;
type RoundedHeaderElement<R> = RoundedSurfaceElement<MemoryRenderBufferRenderElement<R>>;

smithay::backend::renderer::element::render_elements! {
    pub CustomRenderElements<R> where
        R: FavorRenderer;
    Pointer=PointerRenderElement<R>,
    Surface=WaylandSurfaceRenderElement<R>,
    Shader=FavorPixelShaderElement,
    Memory=MemoryRenderBufferRenderElement<R>,
}

impl<R: FavorRenderer> std::fmt::Debug for CustomRenderElements<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pointer(arg0) => f.debug_tuple("Pointer").field(arg0).finish(),
            Self::Surface(arg0) => f.debug_tuple("Surface").field(arg0).finish(),
            Self::Shader(arg0) => f.debug_tuple("Shader").field(arg0).finish(),
            Self::Memory(arg0) => f.debug_tuple("Memory").field(arg0).finish(),
            Self::_GenericCatcher(arg0) => f.debug_tuple("_GenericCatcher").field(arg0).finish(),
        }
    }
}

/// Pushes the cursor-adjacent launch feedback droplet/ring into `out` when active.
/// Uses `LAUNCH_FX_SHADER` on GLES and falls back to a cached CPU raster buffer on Pixman.
pub fn push_launch_fx_element<R>(
    out: &mut Vec<CustomRenderElements<R>>,
    wm: &WmState,
    cursor_pos: Point<f64, Logical>,
    scale: Scale<f64>,
    renderer: &mut R,
    shader_cache: &mut ShaderCache,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let Some(sample) = wm.launch_fx.sample(cursor_pos, wm.animations_enabled()) else {
        return;
    };
    let dark = wm.settings.appearance.dark;
    let dark_f = if dark { 1.0_f32 } else { 0.0_f32 };
    let acc = wm.settings.appearance.accent.glow_rgb();
    let accent = [
        ((acc >> 16) & 0xFF) as f32 / 255.0,
        ((acc >> 8) & 0xFF) as f32 / 255.0,
        (acc & 0xFF) as f32 / 255.0,
    ];
    let aa = (0.65 / scale.x.max(1.0) as f32).max(0.35);

    if let Some(shaders) = renderer.gles_shaders(shader_cache) {
        let state_hash = hash_f32s(&[
            sample.area.loc.x as f32,
            sample.area.loc.y as f32,
            sample.tip_in_quad[0],
            sample.tip_in_quad[1],
            sample.center_in_quad[0],
            sample.center_in_quad[1],
            accent[0],
            accent[1],
            accent[2],
            sample.radii[0],
            sample.radii[1],
            sample.radii[2],
            sample.radii[3],
            sample.arc[0],
            sample.arc[1],
            sample.arc[2],
            sample.arc[3],
            sample.alpha,
            dark_f,
            aa,
        ]);
        let id = wm.launch_fx.element_id().clone();
        let commit = shader_cache.commit_for(&id, state_hash);
        out.push(CustomRenderElements::Shader(FavorPixelShaderElement::new(
            shaders.launch_fx,
            id,
            commit,
            sample.area,
            false,
            sample.alpha,
            vec![
                Uniform::new("u_tip", sample.tip_in_quad),
                Uniform::new("u_center", sample.center_in_quad),
                Uniform::new("u_color", accent),
                Uniform::new("u_radii", sample.radii),
                Uniform::new("u_arc", sample.arc),
                Uniform::new("u_style", [dark_f, aa]),
            ],
        )));
    } else {
        let sw_hash = hash_f32s(&[
            sample.tip_in_quad[0],
            sample.tip_in_quad[1],
            sample.center_in_quad[0],
            sample.center_in_quad[1],
            accent[0],
            accent[1],
            accent[2],
            sample.radii[0],
            sample.radii[1],
            sample.radii[2],
            sample.radii[3],
            sample.arc[0],
            sample.arc[1],
            sample.arc[2],
            sample.arc[3],
            sample.alpha,
            dark_f,
            scale.x as f32,
        ]);
        let buffer = match shader_cache.launch_fx_sw_cache.as_ref() {
            Some((cached_hash, buf)) if *cached_hash == sw_hash => buf.clone(),
            _ => {
                let (w, h, rgba) =
                    crate::launch_fx::rasterize_sample_rgba(&sample, accent, dark, scale.x);
                let buf = MemoryRenderBuffer::from_slice(
                    &rgba,
                    Fourcc::Abgr8888,
                    (w, h),
                    1,
                    Transform::Normal,
                    None,
                );
                shader_cache.launch_fx_sw_cache = Some((sw_hash, buf.clone()));
                buf
            }
        };
        let phys_w = ((sample.area.size.w as f64) * scale.x.clamp(1.0, 4.0)).round().max(1.0);
        let phys_h = ((sample.area.size.h as f64) * scale.x.clamp(1.0, 4.0)).round().max(1.0);
        let src = Rectangle::from_size(Size::from((phys_w, phys_h)));
        if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            sample.area.loc.to_f64().to_physical(scale),
            &buffer,
            Some(1.0),
            Some(src),
            Some(sample.area.size),
            Kind::Unspecified,
        ) {
            out.push(CustomRenderElements::Memory(elem));
        }
    }
}

smithay::backend::renderer::element::render_elements! {
    pub OutputRenderElements<R, E> where R: FavorRenderer;
    Window=Wrap<E>,
    Custom=CustomRenderElements<R>,
    Preview=CropRenderElement<RelocateRenderElement<RescaleRenderElement<WindowRenderElement<R>>>>,
    RoundedSurface=WindowSurfacePipeline<R>,
    RoundedHeader=RoundedHeaderElement<R>,
    Surface=WaylandSurfaceRenderElement<R>,
    Memory=MemoryRenderBufferRenderElement<R>,
    Genie=GenieTextureElement,
    Snapshot=SnapshotTextureElement,
    Mica=MicaUnderlayElement,
    ThemeReveal=ThemeRevealElement,
    RotationStage=RotationStageElement,
    ShellTexture=ShellGlesTextureElement,
    CroppedShell=CropRenderElement<ShellGlesTextureElement>,
    CroppedMemory=CropRenderElement<MemoryRenderBufferRenderElement<R>>,
    CachedWallpaper=CachedWallpaperElement,
    WallpaperImage=WallpaperImageElement,
    Shader=FavorPixelShaderElement,
    SoftPatch=SoftPatchElement,
    Solid=SolidColorRenderElement,
}

impl<R: FavorRenderer, E: RenderElement<R> + std::fmt::Debug> std::fmt::Debug
    for OutputRenderElements<R, E>
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Window(arg0) => f.debug_tuple("Window").field(arg0).finish(),
            Self::Custom(arg0) => f.debug_tuple("Custom").field(arg0).finish(),
            Self::Preview(arg0) => f.debug_tuple("Preview").field(arg0).finish(),
            Self::RoundedSurface(arg0) => f.debug_tuple("RoundedSurface").field(arg0).finish(),
            Self::RoundedHeader(arg0) => f.debug_tuple("RoundedHeader").field(arg0).finish(),
            Self::Surface(arg0) => f.debug_tuple("Surface").field(arg0).finish(),
            Self::Memory(arg0) => f.debug_tuple("Memory").field(arg0).finish(),
            Self::Genie(arg0) => f.debug_tuple("Genie").field(arg0).finish(),
            Self::Snapshot(arg0) => f.debug_tuple("Snapshot").field(arg0).finish(),
            Self::Mica(arg0) => f.debug_tuple("Mica").field(arg0).finish(),
            Self::SoftPatch(arg0) => f.debug_tuple("SoftPatch").field(arg0).finish(),
            Self::ThemeReveal(arg0) => f.debug_tuple("ThemeReveal").field(arg0).finish(),
            Self::RotationStage(arg0) => f.debug_tuple("RotationStage").field(arg0).finish(),
            Self::ShellTexture(arg0) => f.debug_tuple("ShellTexture").field(arg0).finish(),
            Self::CroppedShell(arg0) => f.debug_tuple("CroppedShell").field(arg0).finish(),
            Self::CroppedMemory(arg0) => f.debug_tuple("CroppedMemory").field(arg0).finish(),
            Self::CachedWallpaper(arg0) => f.debug_tuple("CachedWallpaper").field(arg0).finish(),
            Self::WallpaperImage(arg0) => f.debug_tuple("WallpaperImage").field(arg0).finish(),
            Self::Shader(arg0) => f.debug_tuple("Shader").field(arg0).finish(),
            Self::Solid(arg0) => f.debug_tuple("Solid").field(arg0).finish(),
            Self::_GenericCatcher(arg0) => f.debug_tuple("_GenericCatcher").field(arg0).finish(),
        }
    }
}

pub fn space_preview_elements<'a, R, C>(
    renderer: &'a mut R,
    space: &'a Space<WindowElement>,
    output: &'a Output,
) -> impl Iterator<Item = C> + 'a
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + Texture + 'static,
    C: From<CropRenderElement<RelocateRenderElement<RescaleRenderElement<WindowRenderElement<R>>>>> + 'a,
{
    let constrain_behavior = ConstrainBehavior {
        reference: ConstrainReference::BoundingBox,
        behavior: ConstrainScaleBehavior::Fit,
        align: ConstrainAlign::CENTER,
    };

    let preview_padding = 10;

    let elements_on_space = space.elements_for_output(output).count();
    let output_scale = output.current_scale().fractional_scale();
    let output_transform = output.current_transform();
    let output_size = output
        .current_mode()
        .map(|mode| {
            output_transform
                .transform_size(mode.size)
                .to_f64()
                .to_logical(output_scale)
        })
        .unwrap_or_default();

    let max_elements_per_row = 4;
    let elements_per_row = usize::min(elements_on_space, max_elements_per_row).max(1);
    let rows = f64::ceil(elements_on_space as f64 / elements_per_row as f64).max(1.0);

    let preview_size = Size::from((
        (f64::round(output_size.w / elements_per_row as f64) as i32 - preview_padding * 2).max(1),
        (f64::round(output_size.h / rows) as i32 - preview_padding * 2).max(1),
    ));

    space
        .elements_for_output(output)
        .enumerate()
        .flat_map(move |(element_index, window)| {
            let column = element_index % elements_per_row;
            let row = element_index / elements_per_row;
            let preview_location = Point::from((
                preview_padding + (preview_padding + preview_size.w) * column as i32,
                preview_padding + (preview_padding + preview_size.h) * row as i32,
            ));
            let constrain = Rectangle::new(preview_location, preview_size);
            constrain_space_element(
                renderer,
                window,
                preview_location,
                1.0,
                output_scale,
                constrain,
                constrain_behavior,
            )
        })
}

struct OwnOsk;

/// Remembers that this layer surface is the on-screen keyboard started by the compositor. Any
/// program can name its surface `favor-osk`; only ours is shown and touched above the lock screen.
pub fn mark_own_osk(surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) {
    smithay::wayland::compositor::with_states(surface, |s| s.data_map.insert_if_missing_threadsafe(|| OwnOsk));
}

pub fn is_own_osk(surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) -> bool {
    smithay::wayland::compositor::with_states(surface, |s| s.data_map.get::<OwnOsk>().is_some())
}

/// The compositor's own on-screen keyboard, drawn above the lock screen.
fn collect_osk_elements<R>(
    renderer: &mut R,
    output: &Output,
    scale: Scale<f64>,
) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let mut out = Vec::new();
    let map = layer_map_for_output(output);
    for layer in map.layers_on(WlrLayer::Overlay) {
        if !is_own_osk(layer.wl_surface()) || crate::osk::is_away() {
            continue;
        }
        if let Some(geo) = map.layer_geometry(layer) {
            let down = Point::<f64, Logical>::from((0.0, crate::osk::offset(geo.size.h)));
            let loc = (geo.loc.to_f64() + down).to_physical_precise_round(scale);
            let elems: Vec<WaylandSurfaceRenderElement<R>> =
                AsRenderElements::render_elements(layer, renderer, loc, scale, 1.0);
            out.extend(elems.into_iter().map(OutputRenderElements::Surface));
        }
    }
    out
}

fn collect_layer_elements<R>(
    renderer: &mut R,
    output: &Output,
    scale: Scale<f64>,
    layers: &[WlrLayer],
) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let mut out = Vec::new();
    let map = layer_map_for_output(output);
    for &target_layer in layers {
        for layer in map.layers_on(target_layer) {
            let keyboard = target_layer == WlrLayer::Overlay && is_own_osk(layer.wl_surface());
            if keyboard && crate::osk::is_away() {
                continue;
            }
            if let Some(geo) = map.layer_geometry(layer) {
                let down = Point::<f64, Logical>::from((0.0, if keyboard { crate::osk::offset(geo.size.h) } else { 0.0 }));
                let loc = (geo.loc.to_f64() + down).to_physical_precise_round(scale);
                let popups: Vec<_> = PopupManager::popups_for_surface(layer.wl_surface()).collect();
                for (popup, popup_offset) in popups.into_iter().rev() {
                    let offset = (popup_offset - popup.geometry().loc)
                        .to_physical_precise_round(scale);
                    let popup_elems: Vec<WaylandSurfaceRenderElement<R>> =
                        render_elements_from_surface_tree(
                            renderer,
                            popup.wl_surface(),
                            loc + offset,
                            scale,
                            1.0,
                            Kind::Unspecified,
                        );
                    out.extend(popup_elems.into_iter().map(OutputRenderElements::Surface));
                }
                let elems: Vec<WaylandSurfaceRenderElement<R>> =
                    AsRenderElements::render_elements(layer, renderer, loc, scale, 1.0);
                out.extend(elems.into_iter().map(OutputRenderElements::Surface));
            }
        }
    }
    out
}

/// Captures offscreen snapshots for windows starting Genie, close, or geometry crossfade
/// animations and prunes snapshots for finished animations.
///
/// Must be called BEFORE binding the output framebuffer so offscreen FBO binds never disturb it.
pub fn prepare_window_snapshots<R>(
    renderer: &mut R,
    wm: &mut WmState,
    shader_cache: &mut ShaderCache,
    scale: Scale<f64>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let gles_ctx = renderer.as_gles_renderer_mut().map(|g| g.context_id());
    let theme = DecorationTheme::from_appearance(&wm.settings.appearance);

    let ctx_matches = |snap: &WindowSnapshot| -> bool {
        match (&snap.backing, gles_ctx.as_ref()) {
            (SnapshotBacking::Gles { context_id, .. }, Some(ctx)) => context_id == ctx,
            (SnapshotBacking::Gles { .. }, None) => false,
            (SnapshotBacking::Software { .. }, _) => true,
        }
    };

    // 1. Transfer pre-captured snapshots (or capture fresh ones) for newly closing windows
    //    BEFORE pruning `window_snapshots`, because `wm_cleanup_dead_windows` already moved
    //    the window out of `wm.windows` into `wm.closing`.
    for closing in &mut wm.closing {
        if !closing.needs_snapshot {
            continue;
        }
        closing.needs_snapshot = false;
        if let Some(pre_captured) = shader_cache.window_snapshots.remove(&closing.window_id) {
            if ctx_matches(&pre_captured) {
                shader_cache.closing_snapshots.insert(closing.id, pre_captured);
                continue;
            }
        }
        if let Some((recent, _)) = shader_cache.close_frames.remove(&closing.window_id) {
            if ctx_matches(&recent) {
                shader_cache.closing_snapshots.insert(closing.id, recent);
                continue;
            }
        }
        // No frame captured before the client went away (it closed itself): its surfaces are
        // already gone, so a fresh capture would hold only the title bar. Skip the animation.
    }

    // 2. Prune stale snapshots for windows/closing entries that are no longer animating
    //    (keep snapshots for minimized windows so Overview always has their crisp last frame).
    shader_cache.window_snapshots.retain(|&wid, snap| {
        ctx_matches(snap)
            && wm.windows.iter().any(|w| {
                w.id == wid && (w.anim.is_some() || w.pending_close_snapshot || w.minimized)
            })
    });
    shader_cache
        .closing_snapshots
        .retain(|&cid, snap| ctx_matches(snap) && wm.closing.iter().any(|c| c.id == cid));

    let live_ids: std::collections::HashSet<u64> = wm.windows.iter().map(|w| w.window.id()).collect();
    let minimized_ids: std::collections::HashSet<u64> = wm
        .windows
        .iter()
        .filter(|w| w.minimized && w.window.alive())
        .map(|w| w.id)
        .collect();
    shader_cache.glass_ids.retain(|wid, _| live_ids.contains(wid));
    shader_cache
        .left_frames
        .retain(|wid, left| left.at.elapsed() < LEFT_FRAME_LIFE && Some(*wid) != wm.active_window_id && ctx_matches(&left.snap));
    let left: Vec<u64> = shader_cache.close_frames.keys().copied().filter(|wid| Some(*wid) != wm.active_window_id).collect();
    for wid in left {
        let Some((snap, _)) = shader_cache.close_frames.remove(&wid) else { continue };
        if let Some(w) = wm.windows.iter().find(|w| w.id == wid && w.window.alive()) {
            let bare_x11 = w.window.0.x11_surface().is_some() && !w.window.is_ssd();
            shader_cache.left_frames.insert(wid, LeftFrame { snap, at: std::time::Instant::now(), bare_x11 });
        }
    }
    shader_cache.close_frames.retain(|_, (snap, _)| ctx_matches(snap));
    shader_cache.acrylic.retain(|(_, wid), _| live_ids.contains(wid));
    shader_cache
        .overview_min_thumbs
        .retain(|wid, _| minimized_ids.contains(wid));
    shader_cache
        .overview_placeholders
        .retain(|wid, _| minimized_ids.contains(wid));

    // 3. Capture pending snapshots for active windows (Minimize/Unminimize/Geometry/Pre-close).
    let active_id = wm.active_window_id;
    let glass_level = if gles_ctx.is_some() { wm.settings.appearance.effective_window_transparency() } else { 0 };
    for win in &mut wm.windows {
        if !win.needs_snapshot {
            continue;
        }
        win.needs_snapshot = false;
        if win.minimized {
            if let Some(left) = shader_cache.left_frames.remove(&win.id) {
                let now = win.window.geometry().size;
                if ctx_matches(&left.snap) && left_frame_fits(left.at.elapsed(), left.snap.logical_size, now, left.bare_x11) {
                    shader_cache.window_snapshots.insert(win.id, left.snap);
                    if let Some(bare) = win.bare_after_snapshot.take() {
                        win.window.set_bare(bare);
                    }
                    continue;
                }
            }
        }
        let active = active_id == Some(win.id) && !win.minimized;
        let maximized = win.snap_state == WindowSnapState::Maximized;
        if let Some(snap) = capture_single_window_snapshot(
            renderer,
            shader_cache,
            &win.window,
            scale,
            active,
            maximized,
            win.snapshot_bake_rounded,
            theme,
            Some((win.location, glass_level)),
        ) {
            shader_cache.window_snapshots.insert(win.id, snap);
        }
        if let Some(bare) = win.bare_after_snapshot.take() {
            win.window.set_bare(bare);
        }
        if win.close_after_snapshot {
            win.close_after_snapshot = false;
            crate::wm::send_close_request(&win.window, win.id);
        }
    }

    // 4. Keep a recent frame of the focused window (at most every 0.4 s while frames are drawn).
    if let Some(win) = wm.windows.iter().find(|w| {
        Some(w.id) == active_id && !w.minimized && w.placed && w.anim.is_none() && w.window.alive()
    }) {
        let stale = shader_cache
            .close_frames
            .get(&win.id)
            .is_none_or(|(_, at)| at.elapsed() >= std::time::Duration::from_millis(400));
        if stale {
            let maximized = win.snap_state == WindowSnapState::Maximized;
            if let Some(snap) = capture_single_window_snapshot(
                renderer,
                shader_cache,
                &win.window,
                scale,
                true,
                maximized,
                false,
                theme,
                Some((win.location, glass_level)),
            ) {
                shader_cache.close_frames.insert(win.id, (snap, std::time::Instant::now()));
            }
        }
    }

    // 5. Recent frames of the windows pressed against the top panel (every 0.5 s).
    let touch: Vec<u64> = wm.panel_touch.iter().map(|(id, _, _)| *id).collect();
    // A window that left the panel keeps its last frame while its tint fades out.
    let fading = |wid: &u64| wm.panel_tint.iter().any(|t| t.0 == *wid);
    shader_cache
        .tint_frames
        .retain(|wid, (snap, _)| ctx_matches(snap) && (touch.contains(wid) || fading(wid)));
    shader_cache
        .tint_ids
        .retain(|wid, _| { let w = *wid & 0x0000_ffff_ffff_ffff; touch.contains(&w) || fading(&w) });
    for id in touch {
        let stale = shader_cache
            .tint_frames
            .get(&id)
            .is_none_or(|(_, at)| at.elapsed() >= std::time::Duration::from_millis(500));
        if !stale {
            continue;
        }
        let Some(win) = wm.windows.iter().find(|w| w.id == id && w.window.alive() && !w.minimized) else {
            continue;
        };
        let maximized = win.snap_state == WindowSnapState::Maximized;
        if let Some(snap) = capture_single_window_snapshot(
            renderer,
            shader_cache,
            &win.window,
            scale,
            active_id == Some(win.id),
            maximized,
            false,
            theme,
            Some((win.location, glass_level)),
        ) {
            let snap = top_colours(renderer, snap);
            shader_cache.tint_frames.insert(id, (snap, std::time::Instant::now()));
        }
    }
}

/// The colors along the top edge of a window for the panel above it: a narrow strip, halved until
/// only soft transitions are left. A sharp one would draw letters at the edge as stripes.
fn top_colours<R: FavorRenderer>(renderer: &mut R, snap: WindowSnapshot) -> WindowSnapshot {
    const SOFT: f64 = 24.0;
    let SnapshotBacking::Gles { context_id, texture } = &snap.backing else { return snap };
    let Some(gles) = renderer.as_gles_renderer_mut() else { return snap };
    let ts = texture.size().to_f64();
    let k = ts.w / f64::from(snap.logical_size.w.max(1));
    let inset = (16.0 * k).min(ts.w * 0.25);
    let mut src = Rectangle::<f64, BufferCoord>::new(
        Point::from((inset, (3.0 * k).min(ts.h - 1.0))),
        Size::from(((ts.w - 2.0 * inset).max(1.0), (2.0 * k).max(1.0))),
    );
    let mut from = texture.clone();
    loop {
        let w = (src.size.w / 2.0).ceil().max(1.0);
        match strip_of(gles, &from, src, w as i32) {
            Ok(half) => from = half,
            Err(e) => {
                warn!(?e, "the colors of the window for the panel");
                return snap;
            }
        }
        if w <= SOFT {
            break;
        }
        src = Rectangle::from_size(from.size().to_f64());
    }
    let backing = SnapshotBacking::Gles { context_id: context_id.clone(), texture: from };
    WindowSnapshot { backing, ..snap }
}

/// `src` of a texture drawn into a strip `w` wide and one pixel high.
fn strip_of(gles: &mut GlesRenderer, from: &GlesTexture, src: Rectangle<f64, BufferCoord>, w: i32) -> Result<GlesTexture, GlesError> {
    use smithay::backend::renderer::Frame as _;
    let mut to: GlesTexture = gles.create_buffer(Fourcc::Abgr8888, Size::from((w, 1)))?;
    let dst = Rectangle::<i32, Physical>::from_size(Size::from((w, 1)));
    {
        let mut fb = gles.bind(&mut to)?;
        let mut frame = gles.render(&mut fb, dst.size, Transform::Normal)?;
        frame.clear(Color32F::TRANSPARENT, &[dst])?;
        frame.render_texture_from_to(from, src, dst, &[dst], &[], Transform::Normal, 1.0, None, &[])?;
        let _ = frame.finish()?;
    }
    Ok(to)
}

#[allow(clippy::too_many_arguments)]
fn capture_single_window_snapshot<R>(
    renderer: &mut R,
    shader_cache: &mut ShaderCache,
    window: &WindowElement,
    scale: Scale<f64>,
    active: bool,
    maximized: bool,
    bake_rounded: bool,
    theme: DecorationTheme,
    glass_at: Option<(Point<i32, Logical>, u8)>,
) -> Option<WindowSnapshot>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let frame_size = window.geometry().size;
    if frame_size.w <= 0 || frame_size.h <= 0 {
        return None;
    }
    let phys_size = frame_size.to_f64().to_physical(scale).to_i32_round();
    if phys_size.w <= 0 || phys_size.h <= 0 {
        return None;
    }

    let shaders = renderer.gles_shaders(shader_cache);
    let gles_ctx = renderer.as_gles_renderer_mut().map(|g| g.context_id());
    let local_geo = Rectangle::from_size(frame_size);
    // Glass windows keep their frosted backdrop in the snapshot (it travels with the window
    // through minimize / close / maximize animations): reuse cached Acrylic if available, else
    // fall back to the output's Mica wallpaper blur.
    let glass = glass_at.filter(|(_, level)| *level > 0).and_then(|(origin, level)| {
        let sh = shaders.as_ref()?;
        let center = origin + Point::from((frame_size.w / 2, frame_size.h / 2));
        let (geo, mica_frame) = crate::blur::output_frame_at(center)?;
        let win_local = Rectangle::new((origin - geo.loc).to_f64(), frame_size.to_f64());
        let win_phys = win_local.to_physical(scale);
        if let Some((frame, src)) = gles_ctx
            .as_ref()
            .and_then(|ctx| shader_cache.cached_acrylic_for_window(window.id(), ctx, win_phys))
        {
            return Some(GlassUnderlay {
                frame,
                program: sh.mica.clone(),
                uv_offset: Point::from((0.0, 0.0)),
                output_size: geo.size.to_f64(),
                acrylic_src: Some(src),
                level,
                used: std::cell::Cell::new(false),
            });
        }
        Some(GlassUnderlay {
            frame: mica_frame,
            program: sh.mica.clone(),
            uv_offset: (origin - geo.loc).to_f64(),
            output_size: geo.size.to_f64(),
            acrylic_src: None,
            level,
            used: std::cell::Cell::new(false),
        })
    });
    let transform = WindowVisualTransform {
        rect: local_geo.to_f64(),
        alpha: 1.0,
        roundness: if bake_rounded { 1.0 } else { 0.0 },
        shadow_alpha: 0.0,
    };

    let mut elems: Vec<OutputRenderElements<R, WindowRenderElement<R>>> = Vec::new();
    push_window_elements(
        &mut elems,
        renderer,
        shaders.as_ref(),
        shader_cache,
        window,
        transform,
        local_geo,
        0.0,
        scale,
        active,
        maximized,
        false,
        window.shadow_id(),
        theme,
        WindowAnimRender::default(),
        glass.as_ref(),
    );
    if elems.is_empty() {
        return None;
    }
    let backing = renderer.render_offscreen_snapshot(phys_size, scale, &elems)?;
    Some(WindowSnapshot {
        id: Id::new(),
        backing,
        logical_size: frame_size,
        phys_size,
    })
}

/// Optional per-window animation rendering parameters passed into `push_window_elements`.
#[derive(Debug, Clone, Default)]
struct WindowAnimRender<'a> {
    genie: Option<GenieParams>,
    crossfade: Option<CrossfadeWeights>,
    has_new_buffer: bool,
    snapshot: Option<&'a WindowSnapshot>,
    snapshot_only: bool,
}

#[allow(clippy::too_many_arguments)]
fn push_window_shadow<R>(
    out: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    vis_x: f64,
    vis_y: f64,
    vis_w: f64,
    vis_h: f64,
    radius: f32,
    active: bool,
    shadow_alpha: f32,
    shadow_id: Id,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if shadow_alpha <= 0.004 {
        return;
    }
    let Some(shaders) = shaders else {
        if shader_cache.software {
            let commit = shader_cache
                .commit_for(&shadow_id, hash_f32s(&[radius, f32::from(u8::from(active)), shadow_alpha]));
            let rect = Rectangle::new(Point::from((vis_x, vis_y)), Size::from((vis_w, vis_h)));
            if let Some(elem) = shader_cache.soft_fx.shadow(shadow_id, commit, rect, radius, active, shadow_alpha) {
                out.push(OutputRenderElements::SoftPatch(elem));
            }
        }
        return;
    };
    let (sigma, opacity, key_offset, sigma2, opacity2) = if active {
        (7.0_f32, 0.26_f32, 8.0_f32, 26.0_f32, 0.30_f32)
    } else {
        (4.0_f32, 0.14_f32, 3.0_f32, 14.0_f32, 0.16_f32)
    };
    let pad = 3.0 * sigma2.max(sigma) + key_offset;

    let shadow_x = (vis_x as f32 - pad).floor() as i32;
    let shadow_y = (vis_y as f32 - pad).floor() as i32;
    let shadow_w = (vis_w as f32 + pad * 2.0).ceil().max(1.0) as i32;
    let shadow_h = (vis_h as f32 + pad * 2.0).ceil().max(1.0) as i32;
    let shadow_area = Rectangle::new((shadow_x, shadow_y).into(), (shadow_w, shadow_h).into());

    let rect_min = [
        vis_x as f32 - shadow_x as f32,
        vis_y as f32 - shadow_y as f32,
    ];
    let rect_max = [rect_min[0] + vis_w as f32, rect_min[1] + vis_h as f32];

    let state_hash = hash_f32s(&[
        rect_min[0],
        rect_min[1],
        rect_max[0],
        rect_max[1],
        radius,
        sigma,
        opacity,
        key_offset,
        sigma2,
        opacity2,
        shadow_alpha,
    ]);
    let commit = shader_cache.commit_for(&shadow_id, state_hash);

    out.push(OutputRenderElements::Shader(FavorPixelShaderElement::new(
        shaders.shadow.clone(),
        shadow_id,
        commit,
        shadow_area,
        false,
        shadow_alpha,
        vec![
            Uniform::new("u_rect_min", rect_min),
            Uniform::new("u_rect_max", rect_max),
            Uniform::new("u_radius", radius),
            Uniform::new("u_sigma", sigma),
            Uniform::new("u_opacity", opacity),
            Uniform::new("u_key_offset", key_offset),
            Uniform::new("u_sigma2", sigma2),
            Uniform::new("u_opacity2", opacity2),
        ],
    )));
}

#[allow(clippy::too_many_arguments)]
fn push_snapshot_element<R>(
    out: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    snap: &WindowSnapshot,
    vis_rect: Rectangle<f64, Logical>,
    scale: Scale<f64>,
    radius_log: f32,
    alpha: f32,
) -> bool
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if alpha <= 0.004 {
        return false;
    }
    match &snap.backing {
        SnapshotBacking::Gles {
            context_id,
            texture,
        } => {
            let ctx_ok = renderer
                .as_gles_renderer_mut()
                .is_some_and(|g| g.context_id() == *context_id);
            if !ctx_ok {
                return false;
            }
            let radii = [radius_log; 4];
            let state_hash = hash_f32s(&[
                vis_rect.loc.x as f32,
                vis_rect.loc.y as f32,
                vis_rect.size.w as f32,
                vis_rect.size.h as f32,
                radius_log,
                alpha,
            ]);
            let commit = shader_cache.commit_for(&snap.id, state_hash);
            let elem = SnapshotTextureElement::new(
                texture.clone(),
                shaders.map(|s| s.rounded_tex.clone()),
                snap.id.clone(),
                commit,
                vis_rect,
                radii,
                alpha,
            );
            out.push(OutputRenderElements::Snapshot(elem));
            true
        }
        SnapshotBacking::Software { buffer } => {
            let src = Rectangle::from_size(
                Size::from((snap.phys_size.w as f64, snap.phys_size.h as f64)),
            );
            let dst_size = Size::from((
                vis_rect.size.w.round().max(1.0) as i32,
                vis_rect.size.h.round().max(1.0) as i32,
            ));
            let loc_phys = vis_rect.loc.to_physical(scale);
            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                loc_phys,
                buffer,
                Some(alpha),
                Some(src),
                Some(dst_size),
                Kind::Unspecified,
            ) {
                let r_phys = (f64::from(radius_log) * scale.x) as f32;
                let clip = Rectangle::new(loc_phys, vis_rect.size.to_physical(scale));
                out.push(OutputRenderElements::RoundedHeader(
                    RoundedSurfaceElement::new(elem, None, clip, [r_phys; 4]).software(shader_cache.software),
                ));
                true
            } else {
                false
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// Opacity of all windows (`1` normally): the lock screen fades them out as it comes in and back
/// as it leaves. Stored as `f32` bits; set by the compositor's lock transition.
static WINDOWS_FADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);

pub fn windows_fade() -> f32 {
    f32::from_bits(WINDOWS_FADE.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn set_windows_fade(v: f32) {
    WINDOWS_FADE.store(v.clamp(0.0, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// One window's share of the lock effect at overall progress `shown` (0 hidden, 1 normal):
/// `(alpha, scale, downward offset)`. Windows further right start a little later.
fn lock_window_fx(shown: f32, rect: &Rectangle<f64, Logical>, output_geo: Rectangle<i32, Logical>) -> (f32, f64, f64) {
    const SPREAD: f32 = 0.35;
    let cx = rect.loc.x + rect.size.w / 2.0 - output_geo.loc.x as f64;
    let pos = (cx / output_geo.size.w.max(1) as f64).clamp(0.0, 1.0) as f32;
    let delay = SPREAD * pos;
    let p = ((shown * (1.0 + SPREAD) - delay) / 1.0).clamp(0.0, 1.0);
    let alpha = p.powf(1.4);
    let scale = 0.86 + 0.14 * p as f64;
    let drop = (1.0 - p as f64) * 36.0;
    (alpha, scale, drop)
}

fn push_window_elements<R>(
    out: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    window: &WindowElement,
    transform: WindowVisualTransform,
    output_geo: Rectangle<i32, Logical>,
    slide_dx: f64,
    scale: Scale<f64>,
    active: bool,
    maximized: bool,
    include_popups: bool,
    shadow_id: Id,
    theme: DecorationTheme,
    anim_render: WindowAnimRender<'_>,
    glass: Option<&GlassUnderlay>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    // Lock / unlock: the windows sink away in a wave across the screen before the lock screen
    // comes in, and rise back after it has gone.
    let mut transform = transform;
    let fade = windows_fade();
    if fade < 0.999 {
        let (alpha, scale, drop) = lock_window_fx(fade, &transform.rect, output_geo);
        let r = transform.rect;
        let (cx, cy) = (r.loc.x + r.size.w / 2.0, r.loc.y + r.size.h / 2.0);
        let (w, h) = (r.size.w * scale, r.size.h * scale);
        transform.rect = Rectangle::new(Point::from((cx - w / 2.0, cy - h / 2.0 + drop)), Size::from((w, h)));
        transform.alpha *= alpha;
        transform.shadow_alpha *= alpha * alpha;
    }
    // Path A: GLES Genie minimize/unminimize deformation (single GPU textured quad + fading shadow).
    if let (Some(mut gp), Some(snap), Some(shaders)) = (anim_render.genie, anim_render.snapshot, shaders) {
        if let SnapshotBacking::Gles {
            context_id,
            texture,
        } = &snap.backing
        {
            if renderer
                .as_gles_renderer_mut()
                .is_some_and(|g| g.context_id() == *context_id)
            {
                let dx = -(output_geo.loc.x as f64) + slide_dx;
                let dy = -(output_geo.loc.y as f64);
                gp.window_rect.loc.x += dx;
                gp.window_rect.loc.y += dy;
                gp.icon_rect.loc.x += dx;
                gp.icon_rect.loc.y += dy;

                let uniforms = genie_uniforms(&gp);
                let bbox = uniforms.bbox;
                if bbox.loc.x + bbox.size.w >= -64.0 && bbox.loc.x <= output_geo.size.w as f64 + 64.0 {
                    let content_alpha = genie_content_alpha(gp.progress);
                    if content_alpha > 0.004 {
                        let state_hash = hash_f32s(&[
                            bbox.loc.x as f32,
                            bbox.loc.y as f32,
                            bbox.size.w as f32,
                            bbox.size.h as f32,
                            uniforms.progress,
                            uniforms.edge,
                            content_alpha,
                        ]);
                        let commit = shader_cache.commit_for(&snap.id, state_hash);
                        out.push(OutputRenderElements::Genie(GenieTextureElement::new(
                            texture.clone(),
                            shaders.genie.clone(),
                            snap.id.clone(),
                            commit,
                            bbox,
                            uniforms,
                            content_alpha,
                        )));
                    }
                    let sh_alpha = genie_shadow_alpha(gp.progress) * if maximized { 0.0 } else { 1.0 };
                    if sh_alpha > 0.004 {
                        let sh_rect = genie_shadow_rect(&gp);
                        push_window_shadow(
                            out,
                            Some(shaders),
                            shader_cache,
                            sh_rect.loc.x,
                            sh_rect.loc.y,
                            sh_rect.size.w,
                            sh_rect.size.h,
                            WINDOW_CORNER_RADIUS,
                            active,
                            sh_alpha,
                            shadow_id,
                        );
                    }
                }
                return;
            }
        }
    }

    if transform.alpha <= 0.004 {
        return;
    }

    let vis_x = transform.rect.loc.x - output_geo.loc.x as f64 + slide_dx;
    let vis_y = transform.rect.loc.y - output_geo.loc.y as f64;
    let vis_w = transform.rect.size.w.max(1.0);
    let vis_h = transform.rect.size.h.max(1.0);
    let vis_rect = Rectangle::new(Point::from((vis_x, vis_y)), Size::from((vis_w, vis_h)));

    // Quick horizontal cull for offscreen workspaces during slide transitions.
    if vis_x + vis_w < -64.0 || vis_x > output_geo.size.w as f64 + 64.0 {
        return;
    }

    // Above 1 on the cards of touch mode (`tablet_nav::card_roundness`).
    let roundness = transform.roundness.clamp(0.0, 40.0);

    // Path B: Closing window backed by its captured last-frame snapshot (never blank even if
    // the client already destroyed its wl_buffer).
    if anim_render.snapshot_only {
        if let Some(snap) = anim_render.snapshot {
            let sx_snap = vis_w / snap.logical_size.w.max(1) as f64;
            let sy_snap = vis_h / snap.logical_size.h.max(1) as f64;
            let r_log = WINDOW_CORNER_RADIUS * roundness * sx_snap.min(sy_snap) as f32;
            if push_snapshot_element(
                out,
                renderer,
                shaders,
                shader_cache,
                snap,
                vis_rect,
                scale,
                r_log,
                transform.alpha,
            ) {
                push_window_shadow(
                    out,
                    shaders,
                    shader_cache,
                    vis_x,
                    vis_y,
                    vis_w,
                    vis_h,
                    r_log,
                    active,
                    transform.shadow_alpha,
                    shadow_id,
                );
                return;
            }
        }
    }

    let window_geo = SpaceElement::geometry(&window.0);
    if window_geo.size.w <= 0 || window_geo.size.h <= 0 {
        return;
    }

    let is_ssd = window.is_ssd();
    let header_h = if is_ssd { HEADER_BAR_HEIGHT } else { 0 };
    let win_dwm = crate::shell::x11::win_dwm_hints(window);
    let mut theme = theme;
    if let Some(dark) = win_dwm.and_then(|h| h.dark) {
        theme.dark = dark;
    }
    let roundness = if win_dwm.and_then(|h| h.corners) == Some(1) {
        0.0
    } else {
        roundness
    };
    let dwm_wants_glass = matches!(win_dwm.and_then(|h| h.backdrop), Some(2 | 3 | 4));
    // Frosted glass for FavorOS app windows (and Win11 Mica/Acrylic windows via DwmSetWindowAttribute).
    let glass = glass.filter(|g| {
        if dwm_wants_glass && is_ssd && shaders.is_some() {
            return true;
        }
        let (app_id, _) = window.app_id_and_title();
        window_wants_glass(&app_id, window.wants_ssd(), g.level, shaders.is_some())
    });
    let header_bg_alpha = glass.map_or(1.0, |g| crate::blur::header_bg_opacity(g.level, theme.dark));
    let base_w = window_geo.size.w.max(1) as f64;
    let base_client_h = window_geo.size.h.max(1) as f64;
    let base_h = (window_geo.size.h + header_h).max(1) as f64;

    let sx = vis_w / base_w;
    let sy = vis_h / base_h;

    // Path C: Geometry crossfade (maximize/restore/snap/unsnap).
    // Remember elements are pushed front-to-back: old snapshot goes ON TOP with `old_alpha`,
    // and the aspect-preserving new buffer goes BEHIND at full `transform.alpha` so SRC_OVER
    // yields `old * (1 - t) + new * t` with zero background bleed-through.
    let mut skip_live_content = false;
    let mut aspect_preserve_new = false;
    if let Some(cf) = anim_render.crossfade {
        let r_log = WINDOW_CORNER_RADIUS * roundness;
        if let Some(snap) = anim_render.snapshot {
            if cf.old_alpha > 0.004 {
                let pushed = push_snapshot_element(
                    out,
                    renderer,
                    shaders,
                    shader_cache,
                    snap,
                    vis_rect,
                    scale,
                    r_log,
                    cf.old_alpha * transform.alpha,
                );
                if pushed && (!anim_render.has_new_buffer || cf.new_alpha <= 0.004) {
                    skip_live_content = true;
                }
            }
        }
        aspect_preserve_new = true;
    }

    let vis_header_h = if aspect_preserve_new && is_ssd {
        (header_h as f64).min(vis_h)
    } else {
        header_h as f64 * sy
    };
    let vis_client_h = (vis_h - vis_header_h).max(1.0);
    let can_round = shaders.is_some() || shader_cache.software;
    let rounded_corners = roundness > 0.01 && can_round;
    let corner_scale = if aspect_preserve_new { 1.0 } else { sx.min(sy) };
    let r_log = if rounded_corners {
        WINDOW_CORNER_RADIUS * roundness * corner_scale as f32
    } else {
        0.0
    };
    let r_phys = (f64::from(r_log) * scale.x) as f32;

    if !skip_live_content {
        // 1. Unclipped popups (rendered above window content & headerbar).
        if include_popups {
            if let Some(wl_surface) = window.wl_surface() {
                let client_origin_log =
                    Point::from((vis_x, vis_y + vis_header_h)) - window_geo.loc.to_f64();
                let base_phys = client_origin_log.to_physical(scale).to_i32_round();
                let popups: Vec<_> = PopupManager::popups_for_surface(&wl_surface).collect();
                // Smithay renders elements front-to-back: emit child submenus/popups before parent popups.
                for (popup, popup_offset) in popups.into_iter().rev() {
                    let offset = (window_geo.loc + popup_offset - popup.geometry().loc)
                        .to_physical_precise_round(scale);
                    let popup_elems: Vec<WaylandSurfaceRenderElement<R>> =
                        render_elements_from_surface_tree(
                            renderer,
                            popup.wl_surface(),
                            base_phys + offset,
                            scale,
                            transform.alpha,
                            Kind::Unspecified,
                        );
                    out.extend(popup_elems.into_iter().map(OutputRenderElements::Surface));
                }
            }
        }

        // 2. Server-side FavorOS headerbar (if SSD).
        if is_ssd && vis_header_h >= 1.0 {
            let (_, title) = window.app_id_and_title();
            let one_size = !maximized && window.fixed_size();
            let mut state = window.decoration_state();
            // During smooth corner-radius transitions (0 < roundness < 1) on GLES, render the
            // headerbar square and clip top corners smoothly with ROUNDED_TEX_SHADER.
            let smooth_header_clip = can_round && roundness > 0.01 && (roundness < 0.99 || roundness > 1.01);
            let bake_header_rounded = rounded_corners && !smooth_header_clip;
            state.header_bar.one_size = one_size;
            state.header_bar.ensure_buffer(
                window_geo.size.w.max(0) as u32,
                scale.x,
                &title,
                active,
                maximized,
                bake_header_rounded,
                theme,
                header_bg_alpha,
            );
            let header_loc_phys = Point::from((vis_x, vis_y)).to_physical(scale);
            let header_dst_log = Size::from((
                vis_w.round().max(1.0) as i32,
                vis_header_h.round().max(1.0) as i32,
            ));
            if let Some(elem) = state.header_bar.render_element(
                renderer,
                header_loc_phys,
                header_dst_log,
                transform.alpha,
            ) {
                if smooth_header_clip {
                    let clip_rect_phys = Rectangle::new(
                        header_loc_phys,
                        Size::from((vis_w, vis_header_h)).to_physical(scale),
                    );
                    let wrapped = RoundedSurfaceElement::new(
                        elem,
                        shaders.map(|s| s.rounded_tex.clone()),
                        clip_rect_phys,
                        [r_phys, r_phys, 0.0, 0.0],
                    )
                    .software(shader_cache.software);
                    out.push(OutputRenderElements::RoundedHeader(wrapped));
                } else {
                    out.push(OutputRenderElements::Memory(elem));
                }
            }
        }

        // 3. Client toplevel surface cropped to `xdg_surface.set_window_geometry`, scaled for
        //    animations (aspect-preserving uniform cover scale during geometry transitions),
        //    and rounded via GPU shader on GLES.
        if let Some(wl_surface) = window.wl_surface() {
            let client_vis_top_left = Point::from((vis_x, vis_y + vis_header_h));
            let client_origin_phys = client_vis_top_left.to_physical(scale).to_i32_round();
            let surface_origin_phys = (client_vis_top_left - window_geo.loc.to_f64())
                .to_physical(scale)
                .to_i32_round();

            let (scale_x, scale_y, crop_size_log) = if aspect_preserve_new {
                let s = aspect_cover_scale(
                    Size::from((base_w, base_client_h)),
                    Size::from((vis_w, vis_client_h)),
                );
                let crop_w = (vis_w / s).min(base_w).max(1.0);
                let crop_h = (vis_client_h / s).min(base_client_h).max(1.0);
                (s, s, Size::from((crop_w, crop_h)))
            } else {
                (sx, sy, window_geo.size.to_f64())
            };

            let crop_rect_phys = Rectangle::new(
                client_origin_phys,
                crop_size_log.to_physical(scale).to_i32_round(),
            );
            let clip_rect_phys = Rectangle::new(
                client_vis_top_left.to_physical(scale),
                Size::from((vis_w, vis_client_h)).to_physical(scale),
            );

            let radii = if is_ssd {
                [0.0, 0.0, r_phys, r_phys]
            } else {
                [r_phys, r_phys, r_phys, r_phys]
            };
            let rounded_prog = shaders.map(|s| s.rounded_tex.clone());

            let surf_elems: Vec<WaylandSurfaceRenderElement<R>> =
                render_elements_from_surface_tree(
                    renderer,
                    &wl_surface,
                    surface_origin_phys,
                    scale,
                    transform.alpha,
                    Kind::Unspecified,
                );

            for elem in surf_elems {
                if let Some(cropped) = CropRenderElement::from_element(elem, scale, crop_rect_phys)
                {
                    let rescaled = RescaleRenderElement::from_element(
                        cropped,
                        client_origin_phys,
                        (scale_x, scale_y),
                    );
                    let wrapped = RoundedSurfaceElement::new(
                        rescaled,
                        rounded_prog.clone(),
                        clip_rect_phys,
                        radii,
                    )
                    .software(shader_cache.software);
                    out.push(OutputRenderElements::RoundedSurface(wrapped));
                }
            }

            // 3b. Under the client's top edge, a strip in the headerbar's colour: programs that
            //     round their own top corners (Firefox and other GTK apps drawing a CSD-style
            //     frame under our headerbar) would otherwise show the wallpaper there.
            if is_ssd && glass.is_none() && vis_header_h >= 1.0 && vis_client_h >= 1.0 {
                let mut deco = window.decoration_state();
                let [r, g, b, a] = deco.header_bar.base_color();
                let a = a * transform.alpha;
                if a > 0.004 {
                    let strip_h = (f64::from(WINDOW_CORNER_RADIUS) + 6.0).min(vis_client_h);
                    let strip = Rectangle::new(
                        Point::from((vis_x, vis_y + vis_header_h)),
                        Size::from((vis_w, strip_h)),
                    );
                    let buf = deco.header_bar.strip_buffer(
                        Size::from((strip.size.w.round().max(1.0) as i32, strip.size.h.round().max(1.0) as i32)),
                        [r * a, g * a, b * a, a],
                    );
                    out.push(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(
                        &buf,
                        strip.loc.to_physical_precise_round(scale),
                        scale,
                        1.0,
                        Kind::Unspecified,
                    )));
                }
            }
        }
    }

    // 3c. Frosted glass: Acrylic (blurred scene below) or Mica (blurred wallpaper) under the
    //     window, rounded like it, between the window and its shadow.
    if let Some(g) = glass.filter(|_| !skip_live_content) {
        if renderer
            .as_gles_renderer_mut()
            .is_some_and(|r| r.context_id() == g.frame.context_id)
        {
            let area = Rectangle::new(Point::from((vis_x, vis_y)), Size::from((vis_w, vis_h)));
            let src = g.acrylic_src.unwrap_or_else(|| {
                let uv_rect = Rectangle::new(area.loc + g.uv_offset, area.size);
                mica_src_rect(uv_rect, g.output_size, g.frame.texture.size())
            });
            let id = shader_cache.glass_id(window.id());
            let kind_salt: u64 = if g.acrylic_src.is_some() { 0xA5A5_5A5A_F00D_CAFE } else { 0 };
            let hash = hash_f32s(&[
                src.loc.x as f32,
                src.loc.y as f32,
                src.size.w as f32,
                src.size.h as f32,
                r_log,
                transform.alpha,
            ]) ^ g.frame.generation.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ kind_salt;
            let commit = shader_cache.commit_for(&id, hash);
            out.push(OutputRenderElements::Mica(MicaUnderlayElement::new(
                g.frame.texture.clone(),
                g.program.clone(),
                id,
                commit,
                area,
                src,
                r_log,
                transform.alpha,
            )));
            g.used.set(true);
        }
    }

    // 4. Soft GPU drop shadow behind floating / snapped windows (fades smoothly with roundness).
    push_window_shadow(
        out,
        shaders,
        shader_cache,
        vis_x,
        vis_y,
        vis_w,
        vis_h,
        r_log,
        active,
        transform.shadow_alpha,
        shadow_id,
    );
}

/// Snap layouts panel (top centre while dragging a window): frosted panel, mini screens and
/// their zones; the hovered zone glows in the accent colour. Slides down while appearing.
fn push_snap_layouts_element<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    wm: &WmState,
    output_geo: Rectangle<i32, Logical>,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let a = wm.snap_layouts.alpha.value().clamp(0.0, 1.0) as f32;
    if a <= 0.004 {
        return;
    }
    let (panel, cells) = crate::wm::snap_layouts_geometry(wm.snap_layouts.work_area);
    let slide = (1.0 - a as f64) * -18.0;
    let dark = wm.settings.appearance.dark;
    let acc = wm.settings.appearance.accent.glow_rgb();
    let accent = [((acc >> 16) & 0xFF) as f32 / 255.0, ((acc >> 8) & 0xFF) as f32 / 255.0, (acc & 0xFF) as f32 / 255.0];
    let pm = |c: [f32; 3], al: f32| [c[0] * al, c[1] * al, c[2] * al, al];
    let to_area = |r: Rectangle<f64, Logical>| {
        Rectangle::<i32, Logical>::new(
            Point::from(((r.loc.x - output_geo.loc.x as f64).round() as i32, (r.loc.y + slide - output_geo.loc.y as f64).round() as i32)),
            Size::from((r.size.w.round().max(1.0) as i32, r.size.h.round().max(1.0) as i32)),
        )
    };
    let mut k = 0usize;
    let mut push = |elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>, r: Rectangle<f64, Logical>, fill: [f32; 4], border: [f32; 4], radius: f32| {
        let Some(id) = wm.snap_layouts.ids.get(k).cloned() else { return };
        k += 1;
        let state_hash = hash_f32s(&[fill[0], fill[1], fill[2], fill[3], border[3], radius, a, slide as f32]);
        let commit = shader_cache.commit_for(&id, state_hash);
        elements.extend(rounded_fill_element(shaders, shader_cache, id, commit, to_area(r), fill, border, radius, a));
    };
    let hovered = wm.snap_layouts.hovered;
    // Front-to-back: cells first, then group frames, the panel and its soft shadow.
    for (g, z, r) in &cells {
        let is_hot = hovered == Some((*g, *z));
        let group_hot = hovered.is_some_and(|(hg, _)| hg == *g);
        let fill = if is_hot {
            pm(accent, 0.95)
        } else if dark {
            pm([1.0, 1.0, 1.0], if group_hot { 0.22 } else { 0.13 })
        } else {
            pm([0.06, 0.09, 0.16], if group_hot { 0.16 } else { 0.09 })
        };
        let border = if is_hot { pm([1.0, 1.0, 1.0], 0.55) } else { [0.0; 4] };
        push(elements, *r, fill, border, 5.0);
    }
    for g in 0..crate::wm::snap::SNAP_LAYOUT_GROUPS.len() {
        let gx = panel.loc.x + crate::wm::snap::LAYOUT_PAD + g as f64 * (crate::wm::snap::LAYOUT_GROUP_W + crate::wm::snap::LAYOUT_PAD);
        let gr = Rectangle::new(Point::from((gx - 3.0, panel.loc.y + crate::wm::snap::LAYOUT_PAD - 3.0)), Size::from((crate::wm::snap::LAYOUT_GROUP_W + 6.0, crate::wm::snap::LAYOUT_GROUP_H + 6.0)));
        let group_hot = hovered.is_some_and(|(hg, _)| hg == g);
        let fill = if dark { pm([1.0, 1.0, 1.0], if group_hot { 0.08 } else { 0.03 }) } else { pm([1.0, 1.0, 1.0], 0.7) };
        let border = if group_hot { pm(accent, 0.75) } else if dark { pm([1.0, 1.0, 1.0], 0.10) } else { pm([0.06, 0.09, 0.16], 0.10) };
        push(elements, gr, fill, border, 9.0);
    }
    let bg = if dark { pm([0.055, 0.086, 0.157], 0.94) } else { pm([0.957, 0.969, 0.992], 0.96) };
    let edge = if dark { pm([1.0, 1.0, 1.0], 0.14) } else { pm([0.06, 0.09, 0.16], 0.12) };
    push(elements, panel, bg, edge, 18.0);
    for (i, spread) in [4.0f64, 9.0, 16.0].iter().enumerate() {
        let sh = Rectangle::new(
            Point::from((panel.loc.x - spread, panel.loc.y - spread * 0.6 + 4.0)),
            Size::from((panel.size.w + 2.0 * spread, panel.size.h + 2.0 * spread)),
        );
        push(elements, sh, [0.0, 0.0, 0.0, [0.16, 0.10, 0.06][i]], [0.0; 4], 18.0 + *spread as f32);
    }
}

/// A colour as `rounded_fill_element` takes it.
fn premul(c: [f32; 4]) -> [f32; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

/// Rounded rectangle with a thin border (premultiplied colours), by shader or in software.
#[allow(clippy::too_many_arguments)]
fn rounded_fill_element<R>(
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    id: Id,
    commit: CommitCounter,
    area: Rectangle<i32, Logical>,
    fill: [f32; 4],
    border: [f32; 4],
    radius: f32,
    alpha: f32,
) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let Some(shaders) = shaders else {
        if !shader_cache.software {
            return None;
        }
        return shader_cache
            .soft_fx
            .fill(id, commit, area, fill, border, radius, alpha)
            .map(OutputRenderElements::SoftPatch);
    };
    Some(OutputRenderElements::Shader(FavorPixelShaderElement::new(
        shaders.rounded_fill.clone(),
        id,
        commit,
        area,
        false,
        alpha,
        vec![
            Uniform::new("u_fill", fill),
            Uniform::new("u_border", border),
            Uniform::new("u_radius", radius),
        ],
    )))
}

/// The shade over a window behind a dialog, or whose program does not answer.
#[allow(clippy::too_many_arguments)]
fn push_veil<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    win: &crate::wm::WmWindow,
    rect: Rectangle<f64, Logical>,
    window_alpha: f32,
    maximized: bool,
    output_geo: Rectangle<i32, Logical>,
    slide_dx: f64,
    scale: Scale<f64>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let veil = [0.0, 0.0, 0.0, win.shade.value().clamp(0.0, 1.0) as f32 * window_alpha];
    let area = Rectangle::<i32, Logical>::new(
        Point::from((
            (rect.loc.x + slide_dx).round() as i32 - output_geo.loc.x,
            rect.loc.y.round() as i32 - output_geo.loc.y,
        )),
        Size::from((rect.size.w.round().max(1.0) as i32, rect.size.h.round().max(1.0) as i32)),
    );
    if shaders.is_some() || shader_cache.software {
        let radius = if maximized { 0.0 } else { WINDOW_CORNER_RADIUS };
        let id = win.veil_id.clone();
        let commit = shader_cache.commit_for(&id, hash_f32s(&[radius, veil[3]]));
        elements.extend(rounded_fill_element(shaders, shader_cache, id, commit, area, veil, [0.0; 4], radius, 1.0));
    } else {
        let buf = SolidColorBuffer::new(area.size, veil);
        elements.push(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(
            &buf,
            area.loc.to_physical_precise_round(scale),
            scale,
            1.0,
            Kind::Unspecified,
        )));
    }
}

/// The buttons over a small picture of a window: a soft shade, "back" in the middle, "close" in
/// the corner. Pushed before the window, so above it.
#[allow(clippy::too_many_arguments)]
fn push_pip_controls<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    wm: &WmState,
    win: &crate::wm::WmWindow,
    rect: Rectangle<f64, Logical>,
    output_geo: Rectangle<i32, Logical>,
    scale: Scale<f64>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    use crate::wm::pip::{buttons, PipPart};
    let Some(pip) = win.pip.as_ref() else { return };
    let shown = pip.shown.value().clamp(0.0, 1.0);
    if shown <= 0.004 || pip.ids.len() < 3 {
        return;
    }
    let a = shown as f32;
    let origin = rect.loc - output_geo.loc.to_f64();
    let acc = wm.settings.appearance.accent.glow_rgb();
    let accent = [((acc >> 16) & 0xFF) as f32 / 255.0, ((acc >> 8) & 0xFF) as f32 / 255.0, (acc & 0xFF) as f32 / 255.0];
    for (i, (part, r)) in buttons(rect.size).into_iter().enumerate() {
        let hot = pip.over == Some(part);
        // They grow into place, and a little more under the pointer.
        let k = (0.8 + 0.2 * shown) * if hot { 1.06 } else { 1.0 };
        let d = (r.size.w * k).round();
        let c = origin + r.loc + Point::from((r.size.w / 2.0, r.size.h / 2.0));
        let area = Rectangle::<f64, Logical>::new(Point::from((c.x - d / 2.0, c.y - d / 2.0)), Size::from((d, d))).to_i32_round();
        let px = (f64::from(area.size.w) * scale.x).round().max(8.0) as i32;
        if !shader_cache.pip_glyphs.contains_key(&(part, px)) {
            if shader_cache.pip_glyphs.len() > 64 {
                shader_cache.pip_glyphs.clear();
            }
            let rgba = pip_glyph(part == PipPart::Close, px);
            let buf = MemoryRenderBuffer::from_slice(&rgba, Fourcc::Abgr8888, (px, px), 1, Transform::Normal, None);
            shader_cache.pip_glyphs.insert((part, px), buf);
        }
        if let Some(buf) = shader_cache.pip_glyphs.get(&(part, px)) {
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                area.loc.to_f64().to_physical(scale),
                buf,
                Some(a),
                Some(Rectangle::from_size(Size::from((f64::from(px), f64::from(px))))),
                Some(area.size),
                Kind::Unspecified,
            ) {
                elements.push(OutputRenderElements::Memory(e));
            }
        }
        let fill = match (hot, part) {
            (true, PipPart::Close) => [0.90, 0.24, 0.26, 0.95],
            (true, PipPart::Back) => [accent[0], accent[1], accent[2], 0.95],
            _ => [0.05, 0.06, 0.09, 0.62],
        };
        let border = premul([1.0, 1.0, 1.0, if hot { 0.40 } else { 0.22 }]);
        let radius = area.size.w as f32 / 2.0;
        let id = pip.ids[i].clone();
        let commit = shader_cache.commit_for(&id, hash_f32s(&[fill[0], fill[1], fill[2], fill[3], radius, a]));
        elements.extend(rounded_fill_element(shaders, shader_cache, id, commit, area, premul(fill), border, radius, a));
    }
    let area = Rectangle::<f64, Logical>::new(origin, rect.size).to_i32_round();
    let shade = [0.0, 0.0, 0.0, 0.34];
    let id = pip.ids[2].clone();
    let commit = shader_cache.commit_for(&id, hash_f32s(&[a, area.size.w as f32]));
    elements.extend(rounded_fill_element(shaders, shader_cache, id, commit, area, shade, [0.0; 4], WINDOW_CORNER_RADIUS, a));
}

/// The circle at the bottom that closes a picture dragged into it, over a shade
/// (`DismissView`, `DismissCircleView` of Android). Pushed after the window, so under it.
fn push_pip_circle<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    win: &crate::wm::WmWindow,
    output_geo: Rectangle<i32, Logical>,
    scale: Scale<f64>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let Some(pip) = win.pip.as_ref().filter(|p| p.ids.len() >= 5) else { return };
    push_closing_circle(elements, renderer, shaders, shader_cache, (pip.circle.value(), pip.near.value(), pip.circle_at), pip.ids[3].clone(), output_geo, scale);
}

/// `shown`, how much smaller it is and its middle.
fn push_closing_circle<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    (shown, near, middle): (f64, f64, Point<f64, Logical>),
    id: Id,
    output_geo: Rectangle<i32, Logical>,
    scale: Scale<f64>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    use crate::wm::pip::{touch::{CIRCLE, CIRCLE_SMALL}, PipPart};
    const SHADE: i32 = 548;
    let shown = shown.clamp(0.0, 1.2);
    if shown <= 0.004 || !output_geo.to_f64().contains(middle) {
        return;
    }
    // It comes up from below the edge.
    let low = f64::from(output_geo.loc.y + output_geo.size.h) - middle.y + CIRCLE;
    let c = middle - output_geo.loc.to_f64() + Point::from((0.0, low * (1.0 - shown)));
    let d = CIRCLE + (CIRCLE_SMALL - CIRCLE) * near.clamp(0.0, 1.1);
    let area = |d: f64| Rectangle::<f64, Logical>::new(Point::from((c.x - d / 2.0, c.y - d / 2.0)), Size::from((d, d))).to_i32_round::<i32>();
    // The cross takes 24 of the 96, the glyph draws it over 7 of its 24.
    let glyph = area(d * 0.85);
    let px = (CIRCLE * 0.85 * scale.x).round().max(8.0) as i32;
    let buf = shader_cache.pip_glyphs.entry((PipPart::Close, px)).or_insert_with(|| MemoryRenderBuffer::from_slice(&pip_glyph(true, px), Fourcc::Abgr8888, (px, px), 1, Transform::Normal, None));
    let whole = |w: i32, h: i32| Some(Rectangle::from_size(Size::from((f64::from(w), f64::from(h)))));
    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(renderer, glyph.loc.to_f64().to_physical(scale), buf, None, whole(px, px), Some(glyph.size), Kind::Unspecified) {
        elements.push(OutputRenderElements::Memory(e));
    }
    let disc = area(d);
    let radius = disc.size.w as f32 / 2.0;
    let commit = shader_cache.commit_for(&id, hash_f32s(&[radius]));
    elements.extend(rounded_fill_element(shaders, shader_cache, id, commit, disc, premul([0.05, 0.06, 0.09, 0.72]), premul([1.0, 1.0, 1.0, 0.35]), radius, 1.0));
    let shade = shader_cache.pip_shade.get_or_insert_with(|| {
        let rgba: Vec<u8> = (0..256u32).flat_map(|y| [[0, 0, 0, (y * 179 / 255) as u8]; 4]).flatten().collect();
        MemoryRenderBuffer::from_slice(&rgba, Fourcc::Abgr8888, (4, 256), 1, Transform::Normal, None)
    });
    let h = SHADE.min(output_geo.size.h);
    let at = Point::<f64, Logical>::from((0.0, f64::from(output_geo.size.h - h)));
    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(renderer, at.to_physical(scale), shade, Some(shown.min(1.0) as f32), whole(4, 256), Some(Size::from((output_geo.size.w, h))), Kind::Unspecified) {
        elements.push(OutputRenderElements::Memory(e));
    }
}

/// Programs in circles above the windows, those in front first, and the circle that closes them.
fn push_bubbles<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    wm: &WmState,
    output: &Output,
    output_geo: Rectangle<i32, Logical>,
    scale: Scale<f64>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let bubbles = &wm.bubbles;
    let closing = &wm.bubble_closing;
    if bubbles.output != output.name() || (bubbles.list.is_empty() && closing.shown.is_settled() && wm.bubble_hint_at.is_none()) {
        return;
    }
    let px = (crate::wm::BUBBLE_FACE * scale.x).round().max(16.0) as u32;
    let (accent, dark) = (wm.settings.appearance.accent.glow_rgb(), wm.settings.appearance.dark);
    shader_cache.bubble_faces.retain(|(key, ..), _| *key == 0 || bubbles.list.iter().any(|b| b.key == *key));
    // An empty shining one where a carried icon would become a circle.
    let hint = wm.bubble_hint_at.map(|at| (0, None, true, None, crate::wm::face_at(at), 0.85));
    let real = bubbles.list.iter().map(|b| {
        let lit = bubbles.open == Some(b.id);
        (b.key, b.icon.as_ref(), lit, (b.note && !lit).then_some(bubbles.left), b.face_rect(), b.shown.value().clamp(0.0, 1.0) as f32)
    });
    for (key, icon, lit, dot, r, alpha) in hint.into_iter().chain(real) {
        let buf = shader_cache.bubble_faces.entry((key, lit, dot, accent, dark, px)).or_insert_with(|| {
            let rgba = crate::wm::bubble_face(icon, accent, dark, lit, dot, px);
            MemoryRenderBuffer::from_slice(&rgba, Fourcc::Abgr8888, (px as i32, px as i32), 1, Transform::Normal, None)
        });
        let at = (r.loc - output_geo.loc.to_f64()).to_physical(scale);
        let src = Some(Rectangle::from_size(Size::from((f64::from(px), f64::from(px)))));
        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(renderer, at, buf, Some(alpha), src, Some(r.size.to_i32_round()), Kind::Unspecified) {
            elements.push(OutputRenderElements::Memory(e));
        }
    }
    let ids = wm.bubble_closing.id.clone();
    push_closing_circle(elements, renderer, shaders, shader_cache, (closing.shown.value(), closing.near.value(), closing.at), ids, output_geo, scale);
}

/// The mark of scrolling with the wheel held: a dark disc with an arrow to each side, those of the
/// way it goes in the accent colour.
fn push_wheel_mark<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shader_cache: &mut ShaderCache,
    wm: &WmState,
    output_geo: Rectangle<i32, Logical>,
    scale: Scale<f64>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    const SIZE: f64 = 44.0;
    let Some(w) = wm.wheel_drag.as_ref() else { return };
    let a = w.visible(wm.animations_enabled());
    if a <= 0.004 || !output_geo.to_f64().contains(w.origin) {
        return;
    }
    // It grows into place.
    let d = (SIZE * (0.72 + 0.28 * f64::from(a))).round();
    let c = w.origin - output_geo.loc.to_f64();
    let area = Rectangle::<f64, Logical>::new(Point::from((c.x - d / 2.0, c.y - d / 2.0)), Size::from((d, d))).to_i32_round::<i32>();
    let px = (SIZE * scale.x).round().max(16.0) as i32;
    let (dirs, accent) = (w.directions(), wm.settings.appearance.accent.glow_rgb());
    let key = (dirs, accent, px);
    if shader_cache.wheel_mark.as_ref().is_none_or(|(k, _)| *k != key) {
        let rgba = wheel_mark(dirs, accent, px);
        shader_cache.wheel_mark = Some((key, MemoryRenderBuffer::from_slice(&rgba, Fourcc::Abgr8888, (px, px), 1, Transform::Normal, None)));
    }
    let Some((_, buf)) = shader_cache.wheel_mark.as_ref() else { return };
    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        area.loc.to_f64().to_physical(scale),
        buf,
        Some(a),
        Some(Rectangle::from_size(Size::from((f64::from(px), f64::from(px))))),
        Some(area.size),
        Kind::Unspecified,
    ) {
        elements.push(OutputRenderElements::Memory(e));
    }
}

/// Premultiplied pixels of [`push_wheel_mark`]. `dirs`: up, right, down, left.
fn wheel_mark(dirs: [bool; 4], accent: u32, px: i32) -> Vec<u8> {
    let mut out = vec![0u8; (px * px * 4) as usize];
    let unit = 44.0 / px as f32;
    let cover = |d: f32| 1.0 - smoothstep_f32(-0.7 * unit, 0.7 * unit, d);
    let accent = [((accent >> 16) & 0xFF) as f32 / 255.0, ((accent >> 8) & 0xFF) as f32 / 255.0, (accent & 0xFF) as f32 / 255.0];
    for y in 0..px {
        for x in 0..px {
            let (fx, fy) = ((x as f32 + 0.5) * unit - 22.0, (y as f32 + 0.5) * unit - 22.0);
            let r = fx.hypot(fy);
            let mut c = [0.0f32; 4];
            let mut over = |rgb: [f32; 3], a: f32| {
                for i in 0..3 {
                    c[i] = rgb[i] * a + c[i] * (1.0 - a);
                }
                c[3] = a + c[3] * (1.0 - a);
            };
            over([0.05, 0.07, 0.11], 0.72 * cover(r - 20.5));
            over([1.0; 3], 0.24 * cover((r - 20.5).abs() - 0.6));
            let active = dirs.iter().any(|d| *d);
            over([1.0; 3], if active { 0.55 } else { 0.95 } * cover(r - 2.3));
            for (i, on) in dirs.into_iter().enumerate() {
                // The same arrow, turned.
                let (u, v) = [(fx, fy), (fy, -fx), (-fx, -fy), (-fy, fx)][i];
                let arrow = sd_segment_2d(u, v, -4.0, -9.5, 0.0, -13.5).min(sd_segment_2d(u, v, 0.0, -13.5, 4.0, -9.5)) - 1.15;
                over(if on { accent } else { [1.0; 3] }, if on { 1.0 } else if active { 0.30 } else { 0.85 } * cover(arrow));
            }
            let i = ((y * px + x) * 4) as usize;
            for (o, v) in out[i..i + 4].iter_mut().zip(c) {
                *o = (v * 255.0).round() as u8;
            }
        }
    }
    out
}

/// White signs: a cross, or two arrows apart (the window grows back).
fn pip_glyph(close: bool, px: i32) -> Vec<u8> {
    let mut out = vec![0u8; (px * px * 4) as usize];
    let unit = 24.0 / px as f32;
    let aa = (0.75 * unit).max(0.1);
    let lines: &[[f32; 4]] = if close {
        &[[8.6, 8.6, 15.4, 15.4], [15.4, 8.6, 8.6, 15.4]]
    } else {
        &[
            [13.2, 10.8, 16.8, 7.2],
            [13.6, 7.2, 16.8, 7.2],
            [16.8, 7.2, 16.8, 10.4],
            [10.8, 13.2, 7.2, 16.8],
            [10.4, 16.8, 7.2, 16.8],
            [7.2, 16.8, 7.2, 13.6],
        ]
    };
    for y in 0..px {
        for x in 0..px {
            let (fx, fy) = ((x as f32 + 0.5) * unit, (y as f32 + 0.5) * unit);
            let d = lines.iter().map(|l| sd_segment_2d(fx, fy, l[0], l[1], l[2], l[3])).fold(f32::MAX, f32::min) - 0.85;
            let m = 1.0 - smoothstep_f32(-aa, aa, d);
            let v = (m * 255.0).round() as u8;
            let i = ((y * px + x) * 4) as usize;
            out[i..i + 4].copy_from_slice(&[v, v, v, v]);
        }
    }
    out
}

fn push_snap_preview_element<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    wm: &WmState,
    output_geo: Rectangle<i32, Logical>,
    scale: Scale<f64>,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let preview_alpha = wm.snap_preview.alpha.value().clamp(0.0, 1.0) as f32;
    let r = wm.snap_preview.rect.rect_i32();
    let inset = 8;
    let area = Rectangle::new(
        Point::from((
            r.loc.x - output_geo.loc.x + inset,
            r.loc.y - output_geo.loc.y + inset,
        )),
        Size::from(((r.size.w - inset * 2).max(1), (r.size.h - inset * 2).max(1))),
    );
    let accent = wm.settings.appearance.accent.glow_rgb();
    let cr = ((accent >> 16) & 0xFF) as f32 / 255.0;
    let cg = ((accent >> 8) & 0xFF) as f32 / 255.0;
    let cb = (accent & 0xFF) as f32 / 255.0;

    if let Some(shaders) = shaders {
        let state_hash = hash_f32s(&[cr, cg, cb, preview_alpha]);
        let commit = shader_cache.commit_for(&wm.snap_preview.id, state_hash);
        elements.push(OutputRenderElements::Shader(FavorPixelShaderElement::new(
            shaders.snap_preview.clone(),
            wm.snap_preview.id.clone(),
            commit,
            area,
            false,
            preview_alpha,
            vec![
                Uniform::new("u_color", [cr, cg, cb]),
                Uniform::new("u_radius", 14.0_f32),
            ],
        )));
    } else if shader_cache.software {
        let commit = shader_cache.commit_for(&wm.snap_preview.id, hash_f32s(&[cr, cg, cb, preview_alpha]));
        elements.extend(rounded_fill_element(
            None,
            shader_cache,
            wm.snap_preview.id.clone(),
            commit,
            area,
            [cr * 0.2, cg * 0.2, cb * 0.2, 0.2],
            [cr * 0.82, cg * 0.82, cb * 0.82, 0.82],
            14.0,
            preview_alpha,
        ));
    } else {
        let a = 0.25 * preview_alpha;
        let buf = SolidColorBuffer::new(area.size, [cr * a, cg * a, cb * a, a]);
        elements.push(OutputRenderElements::Solid(
            SolidColorRenderElement::from_buffer(
                &buf,
                area.loc.to_physical_precise_round(scale),
                scale,
                1.0,
                Kind::Unspecified,
            ),
        ));
    }
}

/// The plate and the arrow on it.
pub(crate) fn back_arrow_colours(accent: [f32; 3], dark: bool) -> ([f32; 3], [f32; 3]) {
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t);
    if dark {
        (mix([0.17, 0.18, 0.21], accent, 0.34), mix([1.0; 3], accent, 0.14))
    } else {
        (mix([0.95, 0.95, 0.97], accent, 0.34), mix([0.08, 0.09, 0.12], accent, 0.18))
    }
}

/// The arrow of "back" and the line at the bottom edge (`tablet_nav`).
fn push_nav<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    output: &Output,
    output_geo: Rectangle<i32, Logical>,
    wm: &WmState,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let dark = wm.settings.appearance.dark;
    // The divider between two programs: brighter and larger while it is held.
    if let Some(d) = wm.divider.as_ref().filter(|d| d.output == output.name()) {
        let accent = wm.settings.appearance.accent.rgb();
        let accent = [16, 8, 0].map(|shift| ((accent >> shift) & 0xFF) as f32 / 255.0);
        let fill = if d.held { [accent[0], accent[1], accent[2], 1.0] } else { [0.95, 0.95, 0.97, 0.80] };
        let commit = shader_cache.commit_for(&d.id, hash_f32s(&[d.area.loc.x as f32, d.area.loc.y as f32, d.area.size.w as f32, fill[0]]));
        let radius = d.area.size.w.min(d.area.size.h) as f32 / 2.0;
        elements.extend(rounded_fill_element(shaders, shader_cache, d.id.clone(), commit, d.area, premul(fill), [0.0, 0.0, 0.0, 0.20], radius, 1.0));
    }
    // The circle under a finger that rests, before the menu opens.
    if let Some(r) = wm.finger_ring.as_ref().filter(|r| output_geo.to_f64().contains(r.at)) {
        let accent = wm.settings.appearance.accent.rgb();
        let accent = [16, 8, 0].map(|shift| ((accent >> shift) & 0xFF) as f32 / 255.0);
        let (radius, alpha) = (22.0 + 30.0 * r.grown.value(), r.alpha.value().clamp(0.0, 1.0) as f32);
        let at = r.at - output_geo.loc.to_f64();
        let area = Rectangle::<i32, Logical>::new(
            ((at.x - radius).round() as i32, (at.y - radius).round() as i32).into(),
            ((radius * 2.0).round() as i32, (radius * 2.0).round() as i32).into(),
        );
        let commit = shader_cache.commit_for(&r.id, hash_f32s(&[area.loc.x as f32, area.loc.y as f32, area.size.w as f32, alpha]));
        let (fill, border) = ([accent[0], accent[1], accent[2], 0.16 * alpha], [accent[0], accent[1], accent[2], 0.75 * alpha]);
        elements.extend(rounded_fill_element(shaders, shader_cache, r.id.clone(), commit, area, premul(fill), premul(border), radius as f32, 1.0));
    }
    // The half a carried program would take grows from the edge of the screen.
    if let Some(h) = wm.half_hint.as_ref().filter(|h| h.output == output.name()) {
        let t = h.shown.value().clamp(0.0, 1.0);
        let accent = wm.settings.appearance.accent.rgb();
        let accent = [16, 8, 0].map(|shift| ((accent >> shift) & 0xFF) as f32 / 255.0);
        let k = 0.55 + 0.45 * t;
        let mut area = h.area;
        area.loc += Point::from((10, 10));
        area.size = Size::from(((area.size.w - 20).max(1), (area.size.h - 20).max(1)));
        let (w, hh) = if h.upright {
            (area.size.w, (f64::from(area.size.h) * k).round() as i32)
        } else {
            ((f64::from(area.size.w) * k).round() as i32, area.size.h)
        };
        if !h.first {
            area.loc += Point::from((area.size.w - w, area.size.h - hh));
        }
        area.size = Size::from((w.max(1), hh.max(1)));
        let alpha = t as f32;
        let (fill, border) = ([accent[0], accent[1], accent[2], 0.26 * alpha], [accent[0], accent[1], accent[2], 0.85 * alpha]);
        let commit = shader_cache.commit_for(&h.id, hash_f32s(&[w as f32, hh as f32, area.loc.x as f32, alpha, accent[0]]));
        elements.extend(rounded_fill_element(shaders, shader_cache, h.id.clone(), commit, area, premul(fill), premul(border), 22.0, 1.0));
    }
    let Some((arrow_id, hint_id)) = wm.nav_draw.ids.as_ref() else { return };
    if let Some((_, a)) = wm.nav_draw.arrow.as_ref().filter(|(n, _)| *n == output.name()) {
        let accent = wm.settings.appearance.accent.rgb();
        let accent = [16, 8, 0].map(|shift| ((accent >> shift) & 0xFF) as f32 / 255.0);
        // The secondary container of the theme: the accent, quiet.
        let (rest, ink) = back_arrow_colours(accent, dark);
        let (plate, line) = (rest, ink);
        let left = a.left;
        let Some(shaders) = shaders else {
            // The same drop, the arrow of dots.
            let mut put = |id: &Id, c: (f64, f64), half: (f64, f64), colour: [f32; 4]| {
                let area = Rectangle::<i32, Logical>::new(
                    ((c.0 - half.0).round() as i32, (c.1 - half.1).round() as i32).into(),
                    ((half.0 * 2.0).round().max(1.0) as i32, (half.1 * 2.0).round().max(1.0) as i32).into(),
                );
                let commit = shader_cache.commit_for(id, hash_f32s(&[area.loc.x as f32, area.loc.y as f32, area.size.w as f32, colour[0], colour[3]]));
                let radius = area.size.w.min(area.size.h) as f32 / 2.0;
                elements.extend(rounded_fill_element(None, shader_cache, id.clone(), commit, area, premul(colour), [0.0; 4], radius, 1.0));
            };
            let Some((plate_id, dots)) = wm.nav_draw.dots.split_first() else { return };
            for (i, id) in dots.iter().enumerate() {
                let t = i as f64 / (dots.len() - 1).max(1) as f64 * 2.0 - 1.0;
                let (length, rise) = (f64::from(a.arrow.0), f64::from(a.arrow.1));
                let at = (a.center.0 + (t.abs() - 0.5) * length, a.center.1 + t * rise);
                put(id, at, (1.5, 1.5), [line[0], line[1], line[2], a.alpha.min(a.line)]);
            }
            put(plate_id, a.center, (f64::from(a.half.0), f64::from(a.half.1)), [plate[0], plate[1], plate[2], a.alpha]);
            push_nav_hint(elements, output, output_geo, wm, None, shader_cache, hint_id);
            return;
        };
        let (w, h) = BACK_ARROW_AREA;
        let x = if left { 0 } else { output_geo.size.w - w };
        let y = (a.center.1 - f64::from(h) / 2.0).round() as i32;
        let center = [(a.center.0 - f64::from(x)) as f32, (a.center.1 - f64::from(y)) as f32];
        let commit = shader_cache.commit_for(
            arrow_id,
            hash_f32s(&[center[0], center[1], a.half.0, a.half.1, a.corners.0, a.corners.1, a.arrow.0, a.arrow.1, a.line, a.alpha, x as f32, y as f32]),
        );
        elements.push(OutputRenderElements::Shader(FavorPixelShaderElement::new(
            shaders.back_arrow.clone(),
            arrow_id.clone(),
            commit,
            Rectangle::new((x, y).into(), (w, h).into()),
            false,
            1.0,
            vec![
                Uniform::new("u_center", center),
                Uniform::new("u_half", [a.half.0, a.half.1]),
                Uniform::new("u_plate", [plate[0], plate[1], plate[2], 1.0]),
                Uniform::new("u_line", line),
                Uniform::new("u_arrow", [a.arrow.0, a.arrow.1]),
                Uniform::new("u_corners", [a.corners.0, a.corners.1]),
                Uniform::new("u_side", if a.left { 1.0f32 } else { -1.0 }),
                Uniform::new("u_ink", a.line),
                Uniform::new("u_alpha", a.alpha),
            ],
        )));
    }
    push_nav_hint(elements, output, output_geo, wm, shaders, shader_cache, hint_id);
}

/// The line at the bottom edge.
fn push_nav_hint<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    output: &Output,
    output_geo: Rectangle<i32, Logical>,
    wm: &WmState,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    hint_id: &Id,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if let Some((_, alpha, lift)) = wm.nav_draw.hint.as_ref().filter(|(n, ..)| *n == output.name()) {
        // It grows wider while the finger lifts the windows.
        // It comes up from below the edge and unfolds, and goes the same way.
        let here = alpha.clamp(0.0, 1.0);
        let w = ((116.0 + 28.0 * lift) * (0.45 + 0.55 * here)).round() as i32;
        let area = Rectangle::new(
            ((output_geo.size.w - w) / 2, output_geo.size.h - 7 + (9.0 * (1.0 - here)).round() as i32).into(),
            (w, 4).into(),
        );
        // Light with a dark edge: seen over any picture.
        let (fill, border) = ([0.95, 0.95, 0.97, 0.85 * alpha], [0.0, 0.0, 0.0, 0.22 * alpha]);
        let commit = shader_cache.commit_for(hint_id, hash_f32s(&[w as f32, *alpha, output_geo.size.w as f32, output_geo.size.h as f32]));
        elements.extend(rounded_fill_element(shaders, shader_cache, hint_id.clone(), commit, area, premul(fill), premul(border), 2.0, 1.0));
    }
}

fn push_tablet_wave<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    output: &Output,
    output_geo: Rectangle<i32, Logical>,
    wm: &WmState,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let (Some((id, samples)), Some(shaders)) = (wm.tablet_wave.as_ref(), shaders) else { return };
    let Some((_, w)) = samples.iter().find(|(name, _)| *name == output.name()) else { return };
    let accent = wm.settings.appearance.accent.rgb();
    let color = [16, 8, 0].map(|shift| ((accent >> shift) & 0xFF) as f32 / 255.0);
    let commit = shader_cache.commit_for(id, hash_f32s(&[w.origin[0], w.origin[1], w.radius, w.alpha]));
    elements.push(OutputRenderElements::Shader(FavorPixelShaderElement::new(
        shaders.tablet_wave.clone(),
        id.clone(),
        commit,
        Rectangle::from_size(output_geo.size),
        false,
        1.0,
        vec![
            Uniform::new("u_origin", w.origin),
            Uniform::new("u_color", color),
            Uniform::new("u_radius", w.radius),
            Uniform::new("u_alpha", w.alpha),
        ],
    )));
}

/// The light of the fingerprint reader, over the lock screen and over the desktop that comes.
fn finger_light_element<R>(
    builtin_shell: &BuiltinShell,
    output: &Output,
    primary_name: Option<&str>,
    renderer: &mut R,
    shader_cache: &mut ShaderCache,
) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let phys = output.current_transform().transform_size(output.current_mode()?.size);
    let size = phys.to_f64().to_logical(output.current_scale().fractional_scale()).to_i32_round::<i32>();
    let (id, s, origin) = builtin_shell.finger_light(output, primary_name, size)?;
    let shader = renderer.gles_shaders(shader_cache)?.finger_light;
    let color = builtin_shell.current_accent_rgb().map(|c| f32::from(c) / 255.0);
    let second: [f32; 3] = std::array::from_fn(|i| color[i] * 0.3 + [0.58, 0.36, 1.0][i] * 0.7);
    let commit = shader_cache.commit_for(id, hash_f32s(&[s.charge, s.wrong, s.refused[0], s.refused[1], s.radius, s.way, s.time, origin[0], origin[1]]));
    Some(OutputRenderElements::Shader(FavorPixelShaderElement::new_with_phys_size(
        shader,
        id.clone(),
        commit,
        Rectangle::from_size(size),
        phys,
        false,
        1.0,
        vec![
            Uniform::new("u_origin", origin),
            Uniform::new("u_color", color),
            Uniform::new("u_second", second),
            Uniform::new("u_charge", s.charge),
            Uniform::new("u_wrong", s.wrong),
            Uniform::new("u_refused", s.refused),
            Uniform::new("u_radius", s.radius),
            Uniform::new("u_way", s.way),
            Uniform::new("u_time", s.time),
        ],
    )))
}

/// The wave from a pen: the layers of the shell bend, its light lies over everything.
fn pen_wave_elements<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    builtin_shell: &BuiltinShell,
    output: &Output,
    renderer: &mut R,
    shader_cache: &mut ShaderCache,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let Some(mode) = output.current_mode() else { return };
    let phys = output.current_transform().transform_size(mode.size);
    let size = phys.to_f64().to_logical(output.current_scale().fractional_scale()).to_i32_round::<i32>();
    let Some((id, s)) = builtin_shell.pen_wave_on(output, size) else { return };
    let Some(shaders) = renderer.gles_shaders(shader_cache) else { return };
    if s.way > 0.0 {
        for e in elements.iter_mut() {
            if let OutputRenderElements::ShellTexture(e) = e {
                e.bend(&shaders.pen_bend, &s, f64::from(size.h));
            }
        }
    }
    let color = builtin_shell.current_accent_rgb().map(|c| f32::from(c) / 255.0);
    let commit = shader_cache.commit_for(id, hash_f32s(&[s.radius, s.way, s.gather, s.origin[0], s.origin[1]]));
    let light = FavorPixelShaderElement::new_with_phys_size(shaders.pen_wave, id.clone(), commit, Rectangle::from_size(size), phys, false, 1.0, s.light(color));
    elements.insert(0, OutputRenderElements::Shader(light));
}

fn push_hot_corner_fx_element<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    output: &Output,
    output_geo: Rectangle<i32, Logical>,
    wm: &WmState,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let Some(shaders) = shaders else {
        return;
    };
    let Some((id, sample)) = builtin_shell.hot_corner_fx_sample(
        output,
        primary_output_name,
        output_geo.size,
        wm.animations_enabled(),
    ) else {
        return;
    };
    let acc = wm.settings.appearance.accent.glow_rgb();
    let cr = ((acc >> 16) & 0xFF) as f32 / 255.0;
    let cg = ((acc >> 8) & 0xFF) as f32 / 255.0;
    let cb = (acc & 0xFF) as f32 / 255.0;
    let state_hash = hash_f32s(&[
        sample.area.loc.x as f32,
        sample.area.loc.y as f32,
        sample.area.size.w as f32,
        sample.area.size.h as f32,
        sample.origin_in_quad[0],
        sample.origin_in_quad[1],
        cr,
        cg,
        cb,
        sample.glow_radius,
        sample.glow_alpha,
        sample.ring_radius,
        sample.ring_width,
        sample.ring_alpha,
    ]);
    let commit = shader_cache.commit_for(id, state_hash);
    elements.push(OutputRenderElements::Shader(FavorPixelShaderElement::new(
        shaders.hot_corner_fx.clone(),
        id.clone(),
        commit,
        sample.area,
        false,
        1.0,
        vec![
            Uniform::new("u_origin", sample.origin_in_quad),
            Uniform::new("u_color", [cr, cg, cb]),
            Uniform::new("u_glow_radius", sample.glow_radius),
            Uniform::new("u_glow_alpha", sample.glow_alpha),
            Uniform::new("u_ring_radius", sample.ring_radius),
            Uniform::new("u_ring_width", sample.ring_width),
            Uniform::new("u_ring_alpha", sample.ring_alpha),
        ],
    )));
}

fn hash_f32s(values: &[f32]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &v in values {
        h ^= v.to_bits() as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

struct AcrylicEval {
    underlay: Option<GlassUnderlay>,
    render_time: Duration,
}

fn window_local_vis_rect(
    transform: &WindowVisualTransform,
    output_geo: Rectangle<i32, Logical>,
    slide_dx: f64,
) -> Rectangle<f64, Logical> {
    Rectangle::new(
        Point::from((
            transform.rect.loc.x - output_geo.loc.x as f64 + slide_dx,
            transform.rect.loc.y - output_geo.loc.y as f64,
        )),
        Size::from((transform.rect.size.w.max(1.0), transform.rect.size.h.max(1.0))),
    )
}

fn vis_rect_to_phys(vis_rect: Rectangle<f64, Logical>, scale: Scale<f64>) -> Rectangle<i32, Physical> {
    let phys = vis_rect.to_physical(scale);
    Rectangle::new(
        phys.loc.to_i32_round(),
        Size::from((
            phys.size.w.round().max(1.0) as i32,
            phys.size.h.round().max(1.0) as i32,
        )),
    )
}

#[allow(clippy::too_many_arguments)]
fn window_is_acrylic_candidate(
    window: &WindowElement,
    transform: &WindowVisualTransform,
    output_geo: Rectangle<i32, Logical>,
    output_phys_size: Size<i32, Physical>,
    slide_dx: f64,
    scale: Scale<f64>,
    maximized: bool,
    in_touch_mode: bool,
    anim_render: &WindowAnimRender<'_>,
    glass_level: u8,
    has_gles: bool,
) -> bool {
    if !has_gles || glass_level == 0 || (maximized && in_touch_mode) {
        return false;
    }
    if transform.alpha * windows_fade() <= 0.004 {
        return false;
    }
    if anim_render.genie.is_some() || anim_render.snapshot_only {
        return false;
    }
    if let (Some(cf), Some(_)) = (anim_render.crossfade, anim_render.snapshot) {
        if cf.old_alpha > 0.004 && (!anim_render.has_new_buffer || cf.new_alpha <= 0.004) {
            return false;
        }
    }
    let window_geo = SpaceElement::geometry(&window.0);
    if window_geo.size.w <= 0 || window_geo.size.h <= 0 {
        return false;
    }
    let vis_rect = window_local_vis_rect(transform, output_geo, slide_dx);
    if vis_rect.loc.x + vis_rect.size.w < -64.0 || vis_rect.loc.x > output_geo.size.w as f64 + 64.0 {
        return false;
    }
    let win_phys = vis_rect_to_phys(vis_rect, scale);
    if acrylic_region(win_phys, output_phys_size).is_none() {
        return false;
    }
    let (app_id, _) = window.app_id_and_title();
    window_wants_glass(&app_id, window.wants_ssd(), glass_level, true)
}

/// Over a full-screen program nothing is blurred: a plain plate under a see-through panel, so that
/// its words can be read.
fn glass_plate<R>(
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    settings: &favor_config::Settings,
    key: u64,
    area: Rectangle<f64, Logical>,
    radius: f32,
    fade: f32,
) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if fade <= 0.004 || favor_shell::panel_glass(settings) == 0 {
        return None;
    }
    let plate: [f32; 3] = if settings.appearance.dark { [0.07, 0.08, 0.11] } else { [0.93, 0.94, 0.97] };
    let area = area.to_i32_round();
    let id = shader_cache.glass_id(key ^ (1 << 62));
    let hash = hash_f32s(&[area.loc.x as f32, area.loc.y as f32, area.size.w as f32, area.size.h as f32, plate[0], fade]);
    let commit = shader_cache.commit_for(&id, hash);
    rounded_fill_element(shaders, shader_cache, id, commit, area, premul([plate[0], plate[1], plate[2], 0.85]), [0.0; 4], radius, fade)
}

/// Lays the blurred wallpaper under the panel pushed last, and remembers it: what is really under
/// it takes its place once the windows are known.
#[allow(clippy::too_many_arguments)]
fn push_frost<R>(
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    frosts: &mut Vec<ShellFrost>,
    shader_cache: &mut ShaderCache,
    glass: Option<&GlassUnderlay>,
    output_geo: Rectangle<i32, Logical>,
    key: u64,
    area: Rectangle<f64, Logical>,
    radius: f32,
    strength: f32,
    fade: f32,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let at = elements.len();
    push_frost_at(at, elements, frosts, shader_cache, glass, output_geo, key, area, radius, strength, fade);
}

/// The same at the place `at`: before what was pushed after it, which has no frost of its own.
#[allow(clippy::too_many_arguments)]
fn push_frost_at<R>(
    at: usize,
    elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    frosts: &mut Vec<ShellFrost>,
    shader_cache: &mut ShaderCache,
    glass: Option<&GlassUnderlay>,
    output_geo: Rectangle<i32, Logical>,
    key: u64,
    area: Rectangle<f64, Logical>,
    radius: f32,
    strength: f32,
    fade: f32,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let Some(g) = glass.filter(|_| fade > 0.004) else { return };
    let src = mica_src_rect(area, output_geo.size.to_f64(), g.frame.texture.size());
    let id = shader_cache.glass_id(key);
    let alpha = strength * fade;
    let hash = hash_f32s(&[src.loc.x as f32, src.loc.y as f32, src.size.w as f32, src.size.h as f32, alpha])
        ^ g.frame.generation.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let commit = shader_cache.commit_for(&id, hash);
    frosts.push(ShellFrost { at, key, area, radius, fade, over_windows: key >= u64::MAX - 5 && radius < 24.0 });
    let frost = MicaUnderlayElement::new(g.frame.texture.clone(), g.program.clone(), id, commit, area, src, radius, alpha);
    elements.insert(at, OutputRenderElements::Mica(frost));
    g.used.set(true);
}

/// The blurred wallpaper laid under a panel of the shell at `at` in the list of elements.
struct ShellFrost {
    at: usize,
    key: u64,
    area: Rectangle<f64, Logical>,
    radius: f32,
    fade: f32,
    /// The top bar and the dock: they are always there.
    over_windows: bool,
}

/// Builds or reuses the cached downscaled Acrylic backdrop for one floating/snapped glass window
/// from `layers_bottom_to_top` (index 0 = wallpaper, indices 1.. = desktop/layers/lower windows).
#[allow(clippy::too_many_arguments)]
fn prepare_window_acrylic<R>(
    renderer: &mut R,
    shaders: &GlesShaders,
    shader_cache: &mut ShaderCache,
    gles_ctx: &ContextId<GlesTexture>,
    output_name: &str,
    output_geo: Rectangle<i32, Logical>,
    output_phys_size: Size<i32, Physical>,
    scale: Scale<f64>,
    glass_level: u8,
    window_id: u64,
    vis_rect: Rectangle<f64, Logical>,
    layers_bottom_to_top: &[&[OutputRenderElements<R, WindowRenderElement<R>>]],
    wallpaper_animating: bool,
) -> AcrylicEval
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let win_phys = vis_rect_to_phys(vis_rect, scale);
    let Some(region) = acrylic_region(win_phys, output_phys_size) else {
        return AcrylicEval {
            underlay: None,
            render_time: Duration::ZERO,
        };
    };
    let out_rect = Rectangle::from_size(output_phys_size);
    let Some(vis_clamped) = win_phys.intersection(out_rect) else {
        return AcrylicEval {
            underlay: None,
            render_time: Duration::ZERO,
        };
    };

    let wp_layer = layers_bottom_to_top.first().copied().unwrap_or(&[]);
    let non_wp_layers = layers_bottom_to_top.get(1..).unwrap_or(&[]);
    let cache_key = (output_name.to_string(), window_id);

    let has_valid_cache = shader_cache
        .acrylic
        .get(&cache_key)
        .is_some_and(|e| e.targets.context_id == *gles_ctx);
    let check_capture = if has_valid_cache {
        shader_cache
            .acrylic
            .get(&cache_key)
            .map_or(region.capture_phys, |e| e.capture_phys)
    } else {
        region.capture_phys
    };

    let mut non_wp_in_check: Vec<(&OutputRenderElements<R, WindowRenderElement<R>>, ElementStamp)> =
        Vec::new();
    for elem in non_wp_layers.iter().rev().flat_map(|layer| layer.iter()) {
        let geo = elem.geometry(scale);
        if geo.overlaps(check_capture) {
            non_wp_in_check.push((elem, ElementStamp::from_element(elem, scale)));
        }
    }
    let wp_stamps: Vec<ElementStamp> = wp_layer
        .iter()
        .map(|elem| ElementStamp::from_element(elem, scale))
        .collect();

    let mut commit_updates: Vec<(usize, CommitCounter)> = Vec::new();
    let check = if let Some(cached) = shader_cache
        .acrylic
        .get(&cache_key)
        .filter(|e| e.targets.context_id == *gles_ctx)
    {
        let mut below_damaged = non_wp_in_check.len() != cached.below_stamps.len();
        if !below_damaged {
            for (i, ((elem, cur), prev)) in
                non_wp_in_check.iter().zip(cached.below_stamps.iter()).enumerate()
            {
                if cur.id != prev.id
                    || cur.geo != prev.geo
                    || cur.src_bits != prev.src_bits
                    || cur.alpha_bits != prev.alpha_bits
                    || cur.transform != prev.transform
                {
                    below_damaged = true;
                    break;
                }
                if cur.commit != prev.commit {
                    let dmg = elem.damage_since(scale, Some(prev.commit));
                    let overlaps = dmg.iter().any(|d| {
                        Rectangle::new(cur.geo.loc + d.loc, d.size).overlaps(check_capture)
                    });
                    if overlaps {
                        below_damaged = true;
                        break;
                    }
                    commit_updates.push((i, cur.commit));
                }
            }
        }
        let wallpaper_changed = wp_stamps != cached.wp_stamps;
        let rect_changed = cached.win_phys != win_phys;
        let rect_outside_cache = !rect_contains_rect(cached.capture_phys, vis_clamped);
        AcrylicCheck {
            has_cache: true,
            since_build: cached.built_at.elapsed(),
            below_damaged,
            rect_changed,
            rect_outside_cache,
            wallpaper_changed,
            wallpaper_animating,
        }
    } else {
        AcrylicCheck {
            has_cache: false,
            since_build: Duration::MAX,
            below_damaged: true,
            rect_changed: true,
            rect_outside_cache: true,
            wallpaper_changed: true,
            wallpaper_animating,
        }
    };

    if acrylic_action(check) == MicaAction::Keep {
        if let Some(cached) = shader_cache.acrylic.get_mut(&cache_key) {
            for (i, commit) in commit_updates {
                if let Some(slot) = cached.below_stamps.get_mut(i) {
                    slot.commit = commit;
                }
            }
            let src = acrylic_src_rect(
                win_phys.to_f64(),
                cached.capture_phys,
                cached.targets.out.size(),
            );
            return AcrylicEval {
                underlay: Some(GlassUnderlay {
                    frame: MicaFrame {
                        context_id: cached.targets.context_id.clone(),
                        texture: cached.targets.out.clone(),
                        generation: cached.generation,
                    },
                    program: shaders.mica.clone(),
                    uv_offset: Point::from((0.0, 0.0)),
                    output_size: output_geo.size.to_f64(),
                    acrylic_src: Some(src),
                    level: glass_level,
                    used: std::cell::Cell::new(false),
                }),
                render_time: Duration::ZERO,
            };
        }
    }

    let rebuild_start = Instant::now();
    let prev_gen = shader_cache
        .acrylic
        .get(&cache_key)
        .map_or(0, |e| e.generation);
    let mut entry = match shader_cache.acrylic.remove(&cache_key) {
        Some(e) if e.targets.context_id == *gles_ctx && e.targets.size == region.tex_size => e,
        _ => {
            let Some(gles) = renderer.as_gles_renderer_mut() else {
                return AcrylicEval {
                    underlay: None,
                    render_time: rebuild_start.elapsed(),
                };
            };
            match MicaTargets::new(gles, region.tex_size) {
                Ok(targets) => AcrylicCacheEntry {
                    targets,
                    capture_phys: region.capture_phys,
                    win_phys,
                    below_stamps: Vec::new(),
                    wp_stamps: Vec::new(),
                    built_at: Instant::now(),
                    generation: prev_gen,
                },
                Err(err) => {
                    warn!("Failed to allocate Acrylic blur textures: {err}");
                    return AcrylicEval {
                        underlay: None,
                        render_time: rebuild_start.elapsed(),
                    };
                }
            }
        }
    };

    let origin_phys = region.capture_phys.loc.to_f64();
    let sx = f64::from(region.tex_size.w) / f64::from(region.capture_phys.size.w.max(1));
    let sy = f64::from(region.tex_size.h) / f64::from(region.capture_phys.size.h.max(1));
    let mut wrapped: Vec<RegionDownscaleElement<'_, R>> = Vec::new();
    for elem in layers_bottom_to_top.iter().rev().flat_map(|layer| layer.iter()) {
        let geo = elem.geometry(scale);
        if geo.overlaps(region.capture_phys) {
            wrapped.push(RegionDownscaleElement::new(elem, geo, origin_phys, sx, sy));
        }
    }

    let rendered = renderer.render_elements_to_gles_texture(
        &mut entry.targets.src,
        region.tex_size,
        scale,
        &wrapped,
        CLEAR_COLOR,
    );
    let blurred = rendered
        && renderer
            .as_gles_renderer_mut()
            .is_some_and(|gles| match entry.targets.blur(gles, &shaders.gaussian_blur) {
                Ok(()) => true,
                Err(err) => {
                    warn!("Failed to blur Acrylic window backdrop: {err}");
                    false
                }
            });

    if !blurred {
        return AcrylicEval {
            underlay: None,
            render_time: rebuild_start.elapsed(),
        };
    }

    let new_below_stamps = if check_capture == region.capture_phys {
        non_wp_in_check.into_iter().map(|(_, s)| s).collect()
    } else {
        non_wp_layers
            .iter()
            .rev()
            .flat_map(|layer| layer.iter())
            .filter_map(|elem| {
                let geo = elem.geometry(scale);
                geo.overlaps(region.capture_phys)
                    .then(|| ElementStamp::from_element(elem, scale))
            })
            .collect()
    };

    entry.capture_phys = region.capture_phys;
    entry.win_phys = win_phys;
    entry.below_stamps = new_below_stamps;
    entry.wp_stamps = wp_stamps;
    entry.built_at = Instant::now();
    entry.generation = entry.generation.wrapping_add(1);

    let frame = MicaFrame {
        context_id: entry.targets.context_id.clone(),
        texture: entry.targets.out.clone(),
        generation: entry.generation,
    };
    let src = acrylic_src_rect(
        win_phys.to_f64(),
        entry.capture_phys,
        entry.targets.out.size(),
    );
    shader_cache.acrylic.insert(cache_key, entry);

    AcrylicEval {
        underlay: Some(GlassUnderlay {
            frame,
            program: shaders.mica.clone(),
            uv_offset: Point::from((0.0, 0.0)),
            output_size: output_geo.size.to_f64(),
            acrylic_src: Some(src),
            level: glass_level,
            used: std::cell::Cell::new(false),
        }),
        render_time: rebuild_start.elapsed(),
    }
}

/// The call, and above it the volume the keys change: over the lock screen too.
fn call_elements<R>(
    builtin_shell: &crate::builtin_shell::BuiltinShell,
    output: &Output,
    primary: Option<&str>,
    renderer: &mut R,
) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if !builtin_shell.is_call_visible() && !builtin_shell.is_locked() {
        return Vec::new();
    }
    let osd = builtin_shell.render_osd_element(output, primary, renderer);
    osd.into_iter().chain(builtin_shell.render_call_element(output, primary, renderer)).collect()
}

#[allow(clippy::too_many_arguments)]
#[profiling::function]
pub fn output_elements<R>(
    output: &Output,
    space: &Space<WindowElement>,
    wm: &WmState,
    session_lock: &SessionLock,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    custom_elements: impl IntoIterator<Item = CustomRenderElements<R>>,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
    renderer: &mut R,
    show_window_preview: bool,
) -> (Vec<OutputRenderElements<R, WindowRenderElement<R>>>, Color32F)
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    output_elements_inner(
        output,
        space,
        wm,
        session_lock,
        builtin_shell,
        primary_output_name,
        custom_elements,
        background,
        shader_cache,
        renderer,
        show_window_preview,
        true,
    )
}

/// Like [`output_elements`], but excludes the compositor's own Screenshot/Record UI overlay and
/// capture flash so they never appear in captured screenshots or screen recordings.
#[allow(clippy::too_many_arguments)]
#[profiling::function]
pub fn output_elements_for_capture<R>(
    output: &Output,
    space: &Space<WindowElement>,
    wm: &WmState,
    session_lock: &SessionLock,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    custom_elements: impl IntoIterator<Item = CustomRenderElements<R>>,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
    renderer: &mut R,
    show_window_preview: bool,
) -> (Vec<OutputRenderElements<R, WindowRenderElement<R>>>, Color32F)
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    output_elements_inner(
        output,
        space,
        wm,
        session_lock,
        builtin_shell,
        primary_output_name,
        custom_elements,
        background,
        shader_cache,
        renderer,
        show_window_preview,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn output_elements_inner<R>(
    output: &Output,
    space: &Space<WindowElement>,
    wm: &WmState,
    session_lock: &SessionLock,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    custom_elements: impl IntoIterator<Item = CustomRenderElements<R>>,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
    renderer: &mut R,
    show_window_preview: bool,
    include_screenshot_ui: bool,
) -> (Vec<OutputRenderElements<R, WindowRenderElement<R>>>, Color32F)
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    // The screen rests: nothing but the clock on black.
    if builtin_shell.is_ambient_alone() {
        let clock = builtin_shell.render_ambient_element(output, primary_output_name, renderer);
        return (clock.into_iter().collect(), Color32F::BLACK);
    }
    let (mut elements, clear) = output_elements_base(
        output,
        space,
        wm,
        session_lock,
        builtin_shell,
        primary_output_name,
        custom_elements,
        background,
        shader_cache,
        renderer,
        show_window_preview,
        include_screenshot_ui,
    );
    // Lock / unlock effect: the lock screen over the (fading) desktop.
    if !builtin_shell.is_locked() || builtin_shell.is_lock_fx_entering() {
        if let Some(e) = builtin_shell.render_lock_fx_element(output, primary_output_name, renderer, shader_cache) {
            elements.insert(0, e);
        }
    }
    pen_wave_elements(&mut elements, builtin_shell, output, renderer, shader_cache);
    if let Some(light) = finger_light_element(builtin_shell, output, primary_output_name, renderer, shader_cache) {
        elements.insert(0, light);
    }
    // Touches that a recording shows (`pointer_spot_touch`), over everything.
    if let Some(geo) = space.output_geometry(output).filter(|_| !wm.spots.list.is_empty()) {
        let shaders = renderer.gles_shaders(shader_cache);
        let now = Instant::now();
        for s in wm.spots.list.iter().filter(|s| geo.to_f64().contains(s.at)) {
            let (at, a) = (s.at - geo.loc.to_f64(), s.alpha(now));
            let area = Rectangle::new(((at.x - 9.0).round() as i32, (at.y - 9.0).round() as i32).into(), (18, 18).into());
            let commit = shader_cache.commit_for(&s.id, hash_f32s(&[area.loc.x as f32, area.loc.y as f32, a]));
            let (fill, border) = ([1.0, 1.0, 1.0, 0.6 * a], [0.68, 0.78, 0.91, a]);
            if let Some(e) = rounded_fill_element(shaders.as_ref(), shader_cache, s.id.clone(), commit, area, premul(fill), premul(border), 9.0, 1.0) {
                elements.insert(0, e);
            }
        }
    }
    // Idle fade-out before the displays go off: black over everything, on top. On the way to the
    // resting clock the black lies under the clock.
    let fade = crate::protocols::idle::screen_fade().max(crate::user_sessions::switch_fade()).max(builtin_shell.rest_veil());
    if include_screenshot_ui && fade > 0.001 {
        if let Some(geo) = space.output_geometry(output) {
            let scale = Scale::from(output.current_scale().fractional_scale());
            let buf = SolidColorBuffer::new(geo.size, [0.0, 0.0, 0.0, fade]);
            elements.insert(
                0,
                OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(
                    &buf,
                    Point::<i32, Logical>::from((0, 0)).to_physical_precise_round(scale),
                    scale,
                    1.0,
                    Kind::Unspecified,
                )),
            );
        }
    }
    if include_screenshot_ui {
        if let Some(e) = builtin_shell.render_ambient_element(output, primary_output_name, renderer) {
            elements.insert(0, e);
        }
    }
    // The desktop opens for the first time.
    if let Some(t) = crate::first_light::time() {
        if let (Some(geo), Some(shaders)) = (space.output_geometry(output), renderer.gles_shaders(shader_cache)) {
            static LIGHT_ID: std::sync::OnceLock<Id> = std::sync::OnceLock::new();
            let id = LIGHT_ID.get_or_init(Id::new);
            let commit = shader_cache.commit_for(id, hash_f32s(&[t, geo.size.w as f32, geo.size.h as f32]));
            elements.insert(
                0,
                OutputRenderElements::Shader(FavorPixelShaderElement::new(
                    shaders.first_light.clone(),
                    id.clone(),
                    commit,
                    Rectangle::from_size(geo.size),
                    crate::first_light::covers_screen(t),
                    1.0,
                    vec![Uniform::new("u_t", t)],
                )),
            );
        } else {
            crate::first_light::cancel();
        }
    }
    // Release intro scene: above everything, the cursor included.
    if let Some(t) = crate::release_intro::time() {
        if let (Some(geo), Some(shaders)) = (space.output_geometry(output), renderer.gles_shaders(shader_cache)) {
            static INTRO_ID: std::sync::OnceLock<Id> = std::sync::OnceLock::new();
            let id = INTRO_ID.get_or_init(Id::new);
            let commit = shader_cache.commit_for(id, hash_f32s(&[t, geo.size.w as f32, geo.size.h as f32]));
            elements.insert(
                0,
                OutputRenderElements::Shader(FavorPixelShaderElement::new(
                    shaders.release_intro.clone(),
                    id.clone(),
                    commit,
                    Rectangle::from_size(geo.size),
                    // Fully dark: the desktop under it (live wallpaper, glass) is not drawn.
                    crate::release_intro::covers_screen(t),
                    1.0,
                    vec![Uniform::new("u_t", t)],
                )),
            );
        }
    }
    let zoom = wm.magnifier.factor();
    // Screenshots and recordings show the real screen, not the magnified view.
    if !include_screenshot_ui || zoom <= 1.0005 {
        return (elements, clear);
    }
    let Some(output_geo) = space.output_geometry(output) else { return (elements, clear) };
    let scale = Scale::from(output.current_scale().fractional_scale());
    let phys_size = output
        .current_mode()
        .map(|mode| output.current_transform().transform_size(mode.size))
        .unwrap_or_default();
    let center = wm.magnifier.center - output_geo.loc.to_f64();
    if !output_geo.to_f64().contains(wm.magnifier.center) && space.outputs().count() > 1 {
        return (elements, clear);
    }
    let Some(backing) = renderer.render_offscreen_snapshot(phys_size, scale, &elements) else {
        return (elements, clear);
    };
    static MAGNIFIER_ID: std::sync::OnceLock<Id> = std::sync::OnceLock::new();
    static MAGNIFIER_FRAME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let frame = MAGNIFIER_FRAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let snap = WindowSnapshot {
        id: MAGNIFIER_ID.get_or_init(Id::new).clone(),
        backing,
        logical_size: output_geo.size,
        phys_size,
    };
    let rect = crate::wm::magnified_rect(output_geo.size.to_f64(), center, zoom);
    // The texture holds new pixels every frame: alternate the tracked hash so the damage
    // tracker always redraws it.
    let _ = shader_cache.commit_for(&snap.id, u64::from(frame) | (1 << 63));
    let mut out = Vec::with_capacity(1);
    if !push_snapshot_element(&mut out, renderer, None, shader_cache, &snap, rect, scale, 0.0, 1.0) {
        return (elements, clear);
    }
    (out, clear)
}

#[allow(clippy::too_many_arguments)]
fn output_elements_base<R>(
    output: &Output,
    space: &Space<WindowElement>,
    wm: &WmState,
    session_lock: &SessionLock,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    custom_elements: impl IntoIterator<Item = CustomRenderElements<R>>,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
    renderer: &mut R,
    show_window_preview: bool,
    include_screenshot_ui: bool,
) -> (Vec<OutputRenderElements<R, WindowRenderElement<R>>>, Color32F)
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let scale = Scale::from(output.current_scale().fractional_scale());
    let output_phys_size = output
        .current_mode()
        .map(|mode| output.current_transform().transform_size(mode.size))
        .unwrap_or_default();
    let output_geo = space.output_geometry(output).unwrap_or_else(|| {
        let size = output_phys_size
            .to_f64()
            .to_logical(scale.x)
            .to_i32_round();
        Rectangle::from_size(size)
    });

    // Session lock takes absolute precedence: render ONLY the lock surface over the blurred/dimmed
    // wallpaper (never normal client windows or desktop shell).
    if session_lock.is_locked() {
        let mut elements: Vec<OutputRenderElements<R, WindowRenderElement<R>>> = custom_elements
            .into_iter()
            .map(OutputRenderElements::from)
            .collect();
        if let Some(lock_surface) = session_lock.surface_for_output(output) {
            let lock_elems: Vec<WaylandSurfaceRenderElement<R>> =
                render_elements_from_surface_tree(
                    renderer,
                    lock_surface.wl_surface(),
                    Point::from((0, 0)),
                    scale,
                    1.0,
                    Kind::Unspecified,
                );
            elements.extend(lock_elems.into_iter().map(OutputRenderElements::Surface));
        }
        background.push_output_elements(
            &mut elements,
            &output.name(),
            output_geo.size,
            output_phys_size,
            shader_cache,
            renderer,
        );
        return (elements, LOCK_FALLBACK_COLOR);
    }

    // Built-in LockScreen (task 11): rendered above everything over the blurred/dimmed live wallpaper.
    if builtin_shell.is_locked() && !builtin_shell.is_lock_fx_entering() {
        let mut elements: Vec<OutputRenderElements<R, WindowRenderElement<R>>> = custom_elements
            .into_iter()
            .map(OutputRenderElements::from)
            .collect();
        if let Some(pm_elem) =
            builtin_shell.render_power_menu_element(output, primary_output_name, renderer)
        {
            elements.push(pm_elem);
        }
        elements.extend(call_elements(builtin_shell, output, primary_output_name, renderer));
        elements.extend(builtin_shell.render_privacy_dot(output, primary_output_name, renderer));
        elements.extend(builtin_shell.render_pen_card_elements(output, primary_output_name, renderer));
        // Render the on-screen keyboard (`favor-osk`) above the LockScreen on touch devices.
        elements.extend(collect_osk_elements(renderer, output, scale));
        if let Some(lock_elem) =
            builtin_shell.render_lock_screen_element(output, primary_output_name, renderer)
        {
            elements.push(lock_elem);
        }
        background.push_output_elements(
            &mut elements,
            &output.name(),
            output_geo.size,
            output_phys_size,
            shader_cache,
            renderer,
        );
        return (elements, LOCK_FALLBACK_COLOR);
    }

    let fullscreen_elsewhere: Vec<u64> = space
        .outputs()
        .filter(|o| *o != output)
        .filter_map(|o| {
            crate::shell::active_fullscreen_on_output(o, primary_output_name, wm, builtin_shell, show_window_preview)
        })
        .map(|w| w.id())
        .collect();

    if let Some(window) = crate::shell::active_fullscreen_on_output(
        output,
        primary_output_name,
        wm,
        builtin_shell,
        show_window_preview,
    ) {
        // Risen for the on-screen keyboard.
        let at: Point<i32, Physical> = Point::<f64, Logical>::from((0.0, -wm.window_by_id(window.id()).map_or(0.0, |w| w.lift)))
            .to_physical_precise_round(scale);
        let window_render_elements: Vec<WindowRenderElement<R>> =
            AsRenderElements::<R>::render_elements(&window, renderer, at, scale, 1.0);

        let mut elements = custom_elements
            .into_iter()
            .map(OutputRenderElements::from)
            .collect::<Vec<_>>();
        if let Some(e) = builtin_shell.render_pen_calibration_element(output, renderer) {
            elements.push(e);
        }
        elements.extend(builtin_shell.render_privacy_dot(output, primary_output_name, renderer));
        if include_screenshot_ui {
            if builtin_shell.is_hot_corner_fx_visible(
                output,
                primary_output_name,
                wm.animations_enabled(),
            ) {
                let shaders = renderer.gles_shaders(shader_cache);
                push_hot_corner_fx_element(
                    &mut elements,
                    output,
                    output_geo,
                    wm,
                    builtin_shell,
                    primary_output_name,
                    shaders.as_ref(),
                    shader_cache,
                );
            }
            if let Some(flash_elem) = builtin_shell.render_screenshot_flash_element(output, scale) {
                elements.push(flash_elem);
            }
            elements.extend(builtin_shell.render_shot_card_elements(output, primary_output_name, renderer));
            elements.extend(crate::long_shot::long_shot_elements(builtin_shell.long_shot.as_ref(), output, wm.animations_enabled(), renderer));
            if let Some(shot_elem) =
                builtin_shell.render_screenshot_element(output, primary_output_name, renderer)
            {
                elements.push(shot_elem);
            }
        }
        // An ordinary part of the screen, seen on a screenshot as well.
        elements.extend(builtin_shell.render_clip_card_elements(output, primary_output_name, renderer));
        elements.extend(builtin_shell.render_record_panel_elements(output, primary_output_name, renderer));
        elements.extend(builtin_shell.render_sound_sheet_elements(output, primary_output_name, renderer));
        elements.extend(builtin_shell.render_pen_card_elements(output, primary_output_name, renderer));
        let peek_shaders = renderer.gles_shaders(shader_cache);
        if include_screenshot_ui {
            push_nav(&mut elements, output, output_geo, wm, peek_shaders.as_ref(), shader_cache);
        }
        // Volume/brightness OSD and notification banners still appear over fullscreen apps.
        if let Some(e) = builtin_shell.render_hint(output, primary_output_name, renderer) {
            elements.push(e);
            if let Some((key, area, radius, fade)) = builtin_shell.hint_glass() {
                elements.extend(glass_plate(peek_shaders.as_ref(), shader_cache, &wm.settings, key, area, radius, fade));
            }
        }
        if let Some(osd_elem) =
            builtin_shell.render_osd_element(output, primary_output_name, renderer)
        {
            elements.push(osd_elem);
            if let Some((key, area, radius, fade)) = builtin_shell.osd_glass() {
                elements.extend(glass_plate(peek_shaders.as_ref(), shader_cache, &wm.settings, key, area, radius, fade));
            }
        }
        if let Some(banner_elem) =
            builtin_shell.render_banner_element(output, primary_output_name, renderer)
        {
            elements.push(banner_elem);
            for (key, area, radius, fade) in builtin_shell.banner_glass() {
                elements.extend(glass_plate(peek_shaders.as_ref(), shader_cache, &wm.settings, key, area, radius, fade));
            }
        }
        // Tablet mode: the first swipe from an edge brings the bar and the dock out for a moment.
        if builtin_shell.is_peeking(output, primary_output_name) {
            let plate: [f32; 3] = if wm.settings.appearance.dark { [0.07, 0.08, 0.11] } else { [0.93, 0.94, 0.97] };
            let ids = wm.nav_draw.plates.clone();
            for (bar, id) in [true, false].into_iter().zip(ids.into_iter().flat_map(|(a, b)| [a, b])) {
                let (elem, area, radius) = if bar {
                    let e = builtin_shell.render_element_for_output(output, primary_output_name, renderer);
                    (e, builtin_shell.top_bar_glass_rect(output, primary_output_name), 0.0)
                } else {
                    let e = builtin_shell.render_dock_element(output, primary_output_name, renderer);
                    (e, builtin_shell.dock_glass_rect(output, primary_output_name), 22.0)
                };
                let (Some(elem), Some(area)) = (elem, area) else { continue };
                elements.push(elem);
                let area = area.to_i32_round();
                let commit = shader_cache.commit_for(&id, hash_f32s(&[area.loc.x as f32, area.loc.y as f32, area.size.w as f32, plate[0]]));
                let fill = [plate[0], plate[1], plate[2], 0.62];
                elements.extend(rounded_fill_element(peek_shaders.as_ref(), shader_cache, id, commit, area, premul(fill), [0.0; 4], radius, 1.0));
            }
        }
        // Overlay layer surfaces (the Win+G bar, its HUD) belong above a fullscreen game.
        elements.extend(collect_layer_elements(renderer, output, scale, &[WlrLayer::Overlay]));
        // Render X11 menus/dropdowns and Wayland popups above fullscreen windows too.
        for xs in wm.x11_overrides.iter().rev() {
            let Some(wl) = xs.wl_surface() else { continue };
            let loc = (xs.geometry().loc - output_geo.loc).to_physical_precise_round(scale);
            let elems: Vec<WaylandSurfaceRenderElement<R>> =
                render_elements_from_surface_tree(renderer, &wl, loc, scale, 1.0, Kind::Unspecified);
            elements.extend(elems.into_iter().map(OutputRenderElements::Surface));
        }
        if let Some(wl_surface) = window.wl_surface() {
            let popups: Vec<_> = PopupManager::popups_for_surface(&wl_surface).collect();
            for (popup, popup_offset) in popups.into_iter().rev() {
                let offset: Point<i32, Physical> = (popup_offset - popup.geometry().loc).to_physical_precise_round(scale);
                let popup_elems: Vec<WaylandSurfaceRenderElement<R>> =
                    render_elements_from_surface_tree(
                        renderer,
                        popup.wl_surface(),
                        offset + at,
                        scale,
                        1.0,
                        Kind::Unspecified,
                    );
                elements.extend(popup_elems.into_iter().map(OutputRenderElements::Surface));
            }
        }
        if wm.settings.desktop.tablet_mode {
            push_bubbles(&mut elements, renderer, peek_shaders.as_ref(), shader_cache, wm, output, output_geo, scale);
        }
        // Windows kept above the others: a small picture, a messenger, a note.
        let layer = wm.layer_of(window.id());
        let theme = DecorationTheme::from_appearance(&wm.settings.appearance);
        for win in wm.visible_windows_on_workspace(wm.workspaces.active()).collect::<Vec<_>>().into_iter().rev() {
            if win.id == window.id() || wm.layer_of(win.id) <= layer || win.not_ready() {
                continue;
            }
            let mut transform = win.visual_transform();
            if win.anim.is_none() {
                if let Some(at) = space.element_location(&win.window) {
                    transform.rect.loc = at.to_f64();
                    transform.rect.loc.y -= win.lift;
                }
            }
            if !transform.rect.overlaps(output_geo.to_f64()) {
                continue;
            }
            push_pip_controls(&mut elements, renderer, peek_shaders.as_ref(), shader_cache, wm, win, transform.rect, output_geo, scale);
            let snap = shader_cache.window_snapshot(win.id).cloned();
            push_window_elements(
                &mut elements,
                renderer,
                peek_shaders.as_ref(),
                shader_cache,
                &win.window,
                transform,
                output_geo,
                0.0,
                scale,
                wm.is_window_active(win.id),
                win.snap_state == WindowSnapState::Maximized,
                win.pip.is_none(),
                win.window.shadow_id(),
                theme,
                WindowAnimRender {
                    genie: win.anim.as_ref().and_then(WindowAnim::genie_params),
                    crossfade: win.anim.as_ref().and_then(WindowAnim::crossfade_weights),
                    has_new_buffer: win.anim.as_ref().is_none_or(WindowAnim::has_new_buffer),
                    snapshot: snap.as_ref(),
                    snapshot_only: false,
                },
                None,
            );
            push_pip_circle(&mut elements, renderer, peek_shaders.as_ref(), shader_cache, win, output_geo, scale);
        }
        elements.extend(
            window_render_elements
                .into_iter()
                .map(|e| OutputRenderElements::Window(Wrap::from(e))),
        );
        return (elements, CLEAR_COLOR_FULLSCREEN);
    }

    let shaders = renderer.gles_shaders(shader_cache);
    shader_cache.soft_fx.scale = scale.x;
    let theme = DecorationTheme::from_appearance(&wm.settings.appearance);

    // Frosted-glass windows sample this output's blurred wallpaper (Mica) or per-window
    // blurred backdrop (Acrylic, for up to 4 non-maximized glass windows on GPU).
    let glass_level = background.glass_level();
    let gles_ctx = renderer.as_gles_renderer_mut().map(|g| g.context_id());
    if glass_level == 0 || shader_cache.acrylic_fps_guard.is_fallback_active() {
        shader_cache.acrylic.clear();
    }
    let glass: Option<GlassUnderlay> = match (shaders.as_ref(), gles_ctx.as_ref()) {
        (Some(sh), Some(ctx)) if glass_level > 0 => background.mica_frame(&output.name(), ctx).map(|frame| GlassUnderlay {
            frame,
            program: sh.mica.clone(),
            uv_offset: Point::from((0.0, 0.0)),
            output_size: output_geo.size.to_f64(),
            acrylic_src: None,
            level: glass_level,
            used: std::cell::Cell::new(false),
        }),
        _ => None,
    };
    crate::blur::remember_output_frame(output_geo, glass.as_ref().map(|g| g.frame.clone()));

    let mut elements = custom_elements
        .into_iter()
        .map(OutputRenderElements::from)
        .collect::<Vec<_>>();

    // Frost under the shell glass (popovers, top bar, dock): the blurred wallpaper (Mica) at a
    // strength set by Settings → Window transparency. Once the windows are known, what really
    // lies under each of them takes its place (`ShellFrost`).
    let frost_alpha = glass.as_ref().map_or(0.0, |g| if g.level >= 2 { 0.8 } else { 0.5 });
    let mut frosts: Vec<ShellFrost> = Vec::new();
    let frost_ok = glass.as_ref().is_some_and(|g| {
        renderer
            .as_gles_renderer_mut()
            .is_some_and(|r| r.context_id() == g.frame.context_id)
    });
    let frost_glass = glass.clone().filter(|_| frost_ok);

    // Files dragged out of Files: their ghost rides just under the pointer.
    if include_screenshot_ui {
        if let Some(e) = builtin_shell.render_drag_ghost_element(output, output_geo, renderer) {
            elements.push(e);
        }
        if let Some(e) = wm.nav_draw.icon.as_ref().and_then(|i| builtin_shell.render_flying_icon(output, output_geo, i, renderer)) {
            elements.push(e);
        }
        if let Some(e) = builtin_shell.render_tour_element(output, primary_output_name, renderer) {
            elements.push(e);
        }
    }

    // Hot-corner pressure glow & trigger flash: above all windows and panels, below the cursor.
    if include_screenshot_ui {
        push_nav(&mut elements, output, output_geo, wm, shaders.as_ref(), shader_cache);
        push_tablet_wave(&mut elements, output, output_geo, wm, shaders.as_ref(), shader_cache);
        push_hot_corner_fx_element(
            &mut elements,
            output,
            output_geo,
            wm,
            builtin_shell,
            primary_output_name,
            shaders.as_ref(),
            shader_cache,
        );
    }

    // Built-in modal PowerMenu above every other layer.
    if let Some(pm_elem) =
        builtin_shell.render_power_menu_element(output, primary_output_name, renderer)
    {
        elements.push(pm_elem);
    }
    elements.extend(call_elements(builtin_shell, output, primary_output_name, renderer));

    // Calibration of a pen display covers its whole screen.
    if let Some(e) = builtin_shell.render_pen_calibration_element(output, renderer) {
        elements.push(e);
    }

    // Built-in Screenshot capture flash and GNOME-style Screenshot/Record overlay (never captured).
    if include_screenshot_ui {
        if let Some(flash_elem) = builtin_shell.render_screenshot_flash_element(output, scale) {
            elements.push(flash_elem);
        }
        elements.extend(builtin_shell.render_shot_card_elements(output, primary_output_name, renderer));
        elements.extend(crate::long_shot::long_shot_elements(builtin_shell.long_shot.as_ref(), output, wm.animations_enabled(), renderer));
        if let Some(shot_elem) =
            builtin_shell.render_screenshot_element(output, primary_output_name, renderer)
        {
            elements.push(shot_elem);
        }
    }
    elements.extend(builtin_shell.render_clip_card_elements(output, primary_output_name, renderer));
    elements.extend(builtin_shell.render_record_panel_elements(output, primary_output_name, renderer));
    let sheet = builtin_shell.render_sound_sheet_elements(output, primary_output_name, renderer);
    // Under the sheet, over the dimming it brings.
    let lies_on = elements.len() + 1;
    let there = !sheet.is_empty();
    elements.extend(sheet);
    if let Some((area, fade)) = builtin_shell.sound_sheet_glass().filter(|_| there) {
        push_frost_at(lies_on, &mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, u64::MAX - 20, area, 24.0, 1.0, fade);
    }
        elements.extend(builtin_shell.render_pen_card_elements(output, primary_output_name, renderer));

    let overview_active_here = builtin_shell.is_overview_visible_on(output, primary_output_name);
    // Another monitor during the overview: its own windows arranged on it.
    let side_overview_here = builtin_shell.is_side_overview_on(output, primary_output_name);
    let desktop_dragging_icons =
        !overview_active_here && builtin_shell.is_desktop_dragging_icons();
    let has_visible_windows = desktop_dragging_icons && {
        let active_ws = wm.workspaces.active();
        wm.visible_windows_on_workspace(active_ws)
            .any(|w| w.window.alive() && !w.not_ready())
    };
    let drag_z = drag_overlay_z_order(
        overview_active_here,
        builtin_shell.is_overview_app_dragging(),
        desktop_dragging_icons,
        has_visible_windows,
    );

    // The desktop's delete confirmation: its card above the windows, over a dim of the screen.
    if builtin_shell.is_desktop_confirm_open() {
        if let Some(card) = builtin_shell.render_desktop_confirm_card(output, primary_output_name, renderer) {
            elements.push(card);
            let scale = Scale::from(output.current_scale().fractional_scale());
            let buf = SolidColorBuffer::new(output_geo.size, [0.0, 0.0, 0.0, 0.32]);
            elements.push(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(
                &buf,
                Point::<i32, Logical>::from((0, 0)).to_physical_precise_round(scale),
                scale,
                1.0,
                Kind::Unspecified,
            )));
        }
    }

    // Dragged app/shortcut icons always render above the dock and every shell layer
    // (Wayland `dnd_icon` is already above all layers inside `custom_elements`).
    match drag_z {
        DragOverlayZOrder::OverviewFull => {
            if let Some(ov_elem) =
                builtin_shell.render_overview_element(output, primary_output_name, renderer)
            {
                elements.push(ov_elem);
            }
        }
        DragOverlayZOrder::DesktopFull => {
            if let Some(desktop_elem) =
                builtin_shell.render_desktop_element(output, primary_output_name, renderer)
            {
                elements.push(desktop_elem);
            }
        }
        DragOverlayZOrder::DesktopDockCrop => {
            if let Some(crop_elem) =
                builtin_shell.render_desktop_dock_drag_overlay(output, primary_output_name, renderer)
            {
                elements.push(crop_elem);
            }
        }
        DragOverlayZOrder::None => {}
    }

    // Layer-shell Overlay surfaces.
    elements.extend(collect_layer_elements(
        renderer,
        output,
        scale,
        &[WlrLayer::Overlay],
    ));

    // Built-in Alt+Tab WindowSwitcher (when open) above TopBar, Dock, and Overview.
    if let Some(sw_elem) =
        builtin_shell.render_switcher_element(output, primary_output_name, renderer)
    {
        elements.push(sw_elem);
        if let Some((key, area, radius, fade)) = builtin_shell.switcher_glass() {
            push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, key, area, radius, 1.0, fade);
        }
    }

    // Built-in OSD (volume/brightness indicator above dock, non-interactive).
    if !builtin_shell.is_call_visible() {
        if let Some(e) = builtin_shell.render_hint(output, primary_output_name, renderer) {
            elements.push(e);
            if let Some((key, area, radius, fade)) = builtin_shell.hint_glass() {
                push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, key, area, radius, 1.0, fade);
            }
        }
        if let Some(osd) = builtin_shell.render_osd_element(output, primary_output_name, renderer) {
            elements.push(osd);
            if let Some((key, area, radius, fade)) = builtin_shell.osd_glass() {
                push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, key, area, radius, 1.0, fade);
            }
        }
    }

    // Built-in circular Radial Pie Menu for graphics tablets (around stylus tip).
    if let Some(radial_elem) =
        builtin_shell.render_radial_menu_element(output, primary_output_name, renderer)
    {
        elements.push(radial_elem);
    }

    // Built-in notification banners (top-right) above popovers and TopBar.
    if let Some(banner_elem) =
        builtin_shell.render_banner_element(output, primary_output_name, renderer)
    {
        elements.push(banner_elem);
        for (key, area, radius, fade) in builtin_shell.banner_glass() {
            push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, key, area, radius, 1.0, fade);
        }
    }

    // Built-in Slint shell ContextMenu (when open) above TopBar and Dock.
    if let Some(menu_elem) =
        builtin_shell.render_context_menu_element(output, primary_output_name, renderer)
    {
        elements.push(menu_elem);
        for (key, area, radius, fade) in builtin_shell.menu_glass() {
            push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, key, area, radius, 1.0, fade);
        }
    }

    // Built-in ControlCenter and CalendarPopover overlays (below TopBar click strip, above windows).
    if let Some(cc_elem) =
        builtin_shell.render_control_center_element(output, primary_output_name, renderer)
    {
        elements.push(cc_elem);
    }
    if let Some(cal_elem) =
        builtin_shell.render_calendar_element(output, primary_output_name, renderer)
    {
        elements.push(cal_elem);
    }
    let (sheet_glass, popover_glass): (Vec<_>, Vec<_>) =
        builtin_shell.popover_glass_rects(output, primary_output_name).into_iter().partition(|g| g.0 == crate::builtin_shell::SHEET_GLASS);
    for (key, area, fade) in popover_glass {
        push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, key, area, 24.0, 1.0, fade);
    }

    // «Компакт» menu of programs, in tablet mode the sheet of them: over the windows, and under the
    // shade that is pulled down over it.
    if let Some(menu_elem) = builtin_shell.render_compact_menu_element(output, primary_output_name, renderer) {
        elements.push(menu_elem);
    }
    let mut panel_tint = Vec::new();
    // The panel takes the color of a window pressed against it (a bit darker, a bit wider):
    // the window's top edge stretched under the panel glass.
    if let Some(panel) = builtin_shell.top_bar_glass_rect(output, primary_output_name) {
        for (id, x0, x1, strength) in &wm.panel_tint {
            let Some((snap, _)) = shader_cache.tint_frames.get(id) else { continue };
            // Eased fade in and out.
            let strength = strength.clamp(0.0, 1.0);
            let strength = strength * strength * (3.0 - 2.0 * strength);
            if strength <= 0.0 {
                continue;
            }
            let SnapshotBacking::Gles { texture, .. } = &snap.backing else { continue };
            let texture = texture.clone();
            let src = Rectangle::<f64, BufferCoord>::from_size(texture.size().to_f64());
            let ox = output_geo.loc.x as f64;
            let full_w = output_geo.size.w as f64;
            // Solid over the window, then a soft fade a bit past its sides.
            const STEP: f64 = 4.0;
            const STEPS: usize = 7;
            let core_l = (x0 - ox).max(0.0);
            let core_r = (x1 - ox).min(full_w);
            let mut pieces: Vec<(f64, f64, f32)> = vec![(core_l, core_r, strength)];
            for k in 0..STEPS {
                let a = 1.0 - (k as f32 + 1.0) / (STEPS as f32 + 1.0);
                let a = a * a * (3.0 - 2.0 * a) * strength;
                pieces.push((core_l - STEP * (k as f64 + 1.0), core_l - STEP * k as f64, a));
                pieces.push((core_r + STEP * k as f64, core_r + STEP * (k as f64 + 1.0), a));
            }
            for (n, (l, r, a)) in pieces.into_iter().enumerate() {
                let (l, r) = (l.max(0.0), r.min(full_w));
                if r - l < 0.5 {
                    continue;
                }
                let area = Rectangle::new(Point::from((l, panel.loc.y)), Size::from((r - l, panel.size.h)));
                let key = *id ^ ((n as u64 + 1) << 48);
                let tid = shader_cache.tint_ids.entry(key).or_insert_with(Id::new).clone();
                let did = shader_cache.tint_ids.entry(key | (1 << 63)).or_insert_with(Id::new).clone();
                let hash = hash_f32s(&[l as f32, r as f32, panel.size.h as f32, a]) ^ u64::from(texture.tex_id());
                let commit = shader_cache.commit_for(&tid, hash);
                // Darker: a dim over the window color.
                panel_tint.push(OutputRenderElements::Solid(SolidColorRenderElement::new(
                    did,
                    area.to_physical_precise_round(scale),
                    commit,
                    [0.0, 0.0, 0.0, 0.22 * a],
                    Kind::Unspecified,
                )));
                panel_tint.push(OutputRenderElements::Snapshot(
                    SnapshotTextureElement::new(texture.clone(), None, tid, commit, area, [0.0; 4], a).with_src(src),
                ));
            }
        }
    }
    // The shell changing shape: copies flying to their new places above the dock and the bar,
    // the dock glass between its old and new form under them.
    let mut morph_under = Vec::new();
    {
        let dark = wm.settings.appearance.dark;
        let level = favor_shell::panel_glass(&wm.settings);
        let a = match level { 0 => 1.0, 1 => if dark { 0.58 } else { 0.64 }, _ => if dark { 0.32 } else { 0.36 } };
        let (base, border) = if dark {
            ([0.043f32, 0.071, 0.133], [1.0f32, 1.0, 1.0, 0.12])
        } else {
            ([0.973f32, 0.980, 1.0], [1.0f32, 1.0, 1.0, 0.6])
        };
        // Toned by the accent as `Theme.glass-dark` and `Theme.glass-light` are.
        let accent = theme.accent_rgb;
        let own = if dark { 0.86 } else { 0.90 };
        let base: [f32; 3] = std::array::from_fn(|i| base[i] * own + f32::from(accent[i]) / 255.0 * (1.0 - own));
        let fill = [base[0] * a, base[1] * a, base[2] * a, a];
        let border = [border[0] * border[3], border[1] * border[3], border[2] * border[3], border[3]];
        let mut glass_under = Vec::new();
        for d in builtin_shell.morph_draws(output, primary_output_name) {
            match d {
                crate::shell_morph::MorphDraw::Copy { snap, src, dst, alpha, id } => {
                    let area = Rectangle::<f64, Logical>::new(
                        Point::from((f64::from(dst.x), f64::from(dst.y))),
                        Size::from((f64::from(dst.w).max(1.0), f64::from(dst.h).max(1.0))),
                    );
                    let kx = f64::from(snap.phys.w) / f64::from(snap.rect.w.max(1.0));
                    let ky = f64::from(snap.phys.h) / f64::from(snap.rect.h.max(1.0));
                    let src_buf = Rectangle::<f64, BufferCoord>::new(
                        Point::from((f64::from(src.x) * kx, f64::from(src.y) * ky)),
                        Size::from(((f64::from(src.w) * kx).max(1.0), (f64::from(src.h) * ky).max(1.0))),
                    );
                    let hash = hash_f32s(&[dst.x, dst.y, dst.w, dst.h, alpha]);
                    let commit = shader_cache.commit_for(&id, hash);
                    match &snap.backing {
                        SnapshotBacking::Gles { context_id, texture } => {
                            if renderer.as_gles_renderer_mut().is_some_and(|g| g.context_id() == *context_id) {
                                elements.push(OutputRenderElements::Snapshot(
                                    SnapshotTextureElement::new(texture.clone(), None, id, commit, area, [0.0; 4], alpha).with_src(src_buf),
                                ));
                            }
                        }
                        SnapshotBacking::Software { buffer } => {
                            let size = Size::from((dst.w.round().max(1.0) as i32, dst.h.round().max(1.0) as i32));
                            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                                renderer,
                                area.loc.to_physical(scale),
                                buffer,
                                Some(alpha),
                                Some(Rectangle::<f64, Logical>::new(
                                    Point::from((src_buf.loc.x, src_buf.loc.y)),
                                    Size::from((src_buf.size.w, src_buf.size.h)),
                                )),
                                Some(size),
                                Kind::Unspecified,
                            ) {
                                elements.push(OutputRenderElements::Memory(elem));
                            }
                        }
                    }
                }
                crate::shell_morph::MorphDraw::Glass { rect, radius, alpha, id } => {
                    let area = Rectangle::<i32, Logical>::new(
                        Point::from((rect.x.round() as i32, rect.y.round() as i32)),
                        Size::from((rect.w.round().max(1.0) as i32, rect.h.round().max(1.0) as i32)),
                    );
                    let hash = hash_f32s(&[rect.x, rect.y, rect.w, rect.h, radius, alpha, fill[3]]);
                    let commit = shader_cache.commit_for(&id, hash);
                    let shaders = renderer.gles_shaders(shader_cache);
                    glass_under.extend(rounded_fill_element(shaders.as_ref(), shader_cache, id, commit, area, fill, border, radius, alpha));
                }
            }
        }
        morph_under = glass_under;
    }

    for (key, area, fade) in sheet_glass {
        push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, key, area, 24.0, 1.0, fade);
    }

    // The dock glass changing form and the frost of the top bar sliding away (the flying
    // copies are already above).
    elements.append(&mut morph_under);
    if let Some((area, fade)) = builtin_shell.morph_bar_frost(output, primary_output_name) {
        push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, u64::MAX - 5, area, 0.0, frost_alpha, fade);
    }

    // Built-in Slint shell TopBar above normal windows (stays visible during Overview).
    if let Some(panel_elem) =
        builtin_shell.render_element_for_output(output, primary_output_name, renderer)
    {
        elements.push(panel_elem);
    }
    elements.append(&mut panel_tint);
    if let Some(area) = builtin_shell.top_bar_glass_rect(output, primary_output_name) {
        push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, u64::MAX - 3, area, 0.0, frost_alpha, 1.0);
    }

    // Built-in Slint shell DockPreview popover above Dock and normal windows.
    if let Some(dp_elem) =
        builtin_shell.render_dock_preview_element(output, primary_output_name, renderer)
    {
        elements.push(dp_elem);
        if let Some((key, area, radius, fade)) = builtin_shell.dock_preview_glass() {
            push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, key, area, radius, 1.0, fade);
        }
    }

    // Built-in Slint shell Dock above normal windows (stays visible during Overview).
    if let Some(dock_elem) =
        builtin_shell.render_dock_element(output, primary_output_name, renderer)
    {
        elements.push(dock_elem);
    }
    if let Some(area) = builtin_shell.dock_glass_rect(output, primary_output_name) {
        push_frost(&mut elements, &mut frosts, shader_cache, frost_glass.as_ref(), output_geo, u64::MAX - 4, area, 22.0, frost_alpha, 1.0);
    }

    // Layer-shell Top surfaces.
    elements.extend(collect_layer_elements(
        renderer,
        output,
        scale,
        &[WlrLayer::Top],
    ));

    if let Some(dim) = builtin_shell.render_sheet_scrim(output, primary_output_name, scale) {
        elements.push(dim);
    }

    if overview_active_here || side_overview_here {
        // 1. Overview Slint chrome (search, workspace strip, card titles/hover/close, app grid)
        //    rendered ABOVE the real window textures (already elevated above shell layers when
        //    an app tile is being dragged).
        if drag_z != DragOverlayZOrder::OverviewFull {
            if let Some(ov_elem) =
                builtin_shell.render_overview_element(output, primary_output_name, renderer)
            {
                elements.push(ov_elem);
            }
        }

        if side_overview_here {
            elements.extend(builtin_shell.render_side_card_frame(output, output_geo, scale));
        }

        // 2. Real window textures animated between their normal positions and `arrange()`
        //    rectangles, fading smoothly into the Applications grid and sliding horizontally
        //    during 3/4-finger workspace swipes in Overview.
        let progress = f64::from(builtin_shell.overview_progress()).clamp(0.0, 1.0);
        let apps_progress = f64::from(builtin_shell.overview_apps_progress()).clamp(0.0, 1.0);
        // Windows fade into the Applications grid. Opened straight from the desktop the grid is
        // already the target (apps_progress = 1) while the overview itself animates in, so the
        // fade follows the overview's progress too: windows shrink towards their overview places
        // and dissolve, and come back the same way when the menu closes — never cut in one frame.
        let windows_alpha = (1.0 - apps_progress * progress).clamp(0.0, 1.0) as f32;
        // Minimized windows are not on screen: opening straight into the app grid must not fly
        // them out of the dock just to fade them away again.
        let minimized_alpha = windows_alpha * (1.0 - apps_progress).clamp(0.0, 1.0) as f32;
        if windows_alpha > 0.004 {
            let active_ws = wm.workspaces.active();
            // A dragged card may cross monitors: each one draws its part.
            if overview_active_here {
                builtin_shell.overview_primary_origin.set((output_geo.loc.x as f64, output_geo.loc.y as f64));
            }
            let drag_vis = builtin_shell.overview_drag_global();
            let ws_slices = if side_overview_here {
                vec![(active_ws, 0.0)]
            } else {
                wm.workspaces.visible_workspace_offsets(output_geo.size.w as f64)
            };
            let output_name = output.name();

            // Draw the dragged window card frontmost, following the pointer.
            if let Some(drag) = drag_vis {
                if let Some(win) = wm.window_by_id(drag.0) {
                    if win.window.alive() {
                        let drag_alpha = if win.minimized {
                            drag.2 * OVERVIEW_MINIMIZED_ALPHA * windows_alpha
                        } else {
                            drag.2 * windows_alpha
                        };
                        let drag_transform = WindowVisualTransform {
                            rect: drag.1,
                            alpha: drag_alpha,
                            roundness: 1.0,
                            shadow_alpha: drag_alpha,
                        };
                        if win.minimized {
                            push_minimized_overview_window(
                                &mut elements,
                                renderer,
                                shaders.as_ref(),
                                shader_cache,
                                builtin_shell,
                                wm,
                                win,
                                drag_transform,
                                drag.2 * windows_alpha,
                                output_geo,
                                0.0,
                                scale,
                                theme,
                                glass.as_ref(),
                            );
                        } else {
                            push_window_elements(
                                &mut elements,
                                renderer,
                                shaders.as_ref(),
                                shader_cache,
                                &win.window,
                                drag_transform,
                                output_geo,
                                0.0,
                                scale,
                                true,
                                false,
                                false,
                                win.window.shadow_id(),
                                theme,
                                WindowAnimRender::default(),
                                glass.as_ref(),
                            );
                        }
                    }
                }
            }

            // Windows closed from the overview shrink and fade out of their cards, above the rest.
            for closing in wm.closing.iter().filter(|c| c.workspace == active_ws) {
                let Some(snap) = shader_cache.closing_snapshot(closing.id).cloned() else {
                    continue;
                };
                let t = closing.visual_transform();
                if !t.rect.overlaps(output_geo.to_f64()) {
                    continue;
                }
                push_window_elements(
                    &mut elements,
                    renderer,
                    shaders.as_ref(),
                    shader_cache,
                    &closing.window,
                    t,
                    output_geo,
                    0.0,
                    scale,
                    false,
                    false,
                    false,
                    closing.shadow_id.clone(),
                    theme,
                    WindowAnimRender { snapshot: Some(&snap), snapshot_only: true, ..Default::default() },
                    glass.as_ref(),
                );
            }

            let overview_area =
                overview_windows_area(output_geo.size.w.max(1) as f32, output_geo.size.h.max(1) as f32);

            for (ws, slide_dx) in ws_slices {
                let ws_windows: Vec<_> = wm.overview_windows_on_workspace(ws).collect();
                // Compute arranged rects for neighbor workspaces sliding into view during a swipe.
                let neighbor_rects: Option<HashMap<u64, favor_shell::overview::Rect>> =
                    if ws != active_ws {
                        let mut sorted: Vec<(u64, (f32, f32))> = ws_windows
                            .iter()
                            .filter_map(|w| {
                                let sz =
                                    crate::wm::overview_window_card_size(w.frame_rect().size, w.minimized)?;
                                Some((w.id, sz))
                            })
                            .collect();
                        sorted.sort_by_key(|(id, _)| *id);
                        let sizes: Vec<(f32, f32)> = sorted.iter().map(|(_, s)| *s).collect();
                        let arranged = if builtin_shell.overview_is_row() {
                            let size = (output_geo.size.w.max(1) as f32, output_geo.size.h.max(1) as f32);
                            favor_shell::overview::arrange_row(&sizes, size, true).rects
                        } else {
                            arrange_overview_windows(&sizes, overview_area, OVERVIEW_WINDOW_GAP)
                        };
                        Some(
                            sorted
                                .into_iter()
                                .zip(arranged)
                                .map(|((id, _), r)| (id, r))
                                .collect(),
                        )
                    } else {
                        None
                    };

                for win in ws_windows.into_iter().rev() {
                    if ws == active_ws && drag_vis.is_some_and(|d| d.0 == win.id) {
                        continue;
                    }
                    // Each monitor shows the windows laid out on it.
                    let side_rect = builtin_shell.overview_side_rect_on(win.id, &output_name);
                    if side_overview_here {
                        if ws != active_ws || side_rect.is_none() {
                            continue;
                        }
                    } else if ws == active_ws && builtin_shell.overview_on_side(win.id) {
                        continue;
                    }
                    if !win.minimized && win.not_ready() {
                        continue;
                    }
                    // Fullscreen on another monitor: its old place may reach onto this one.
                    if fullscreen_elsewhere.contains(&win.id) {
                        continue;
                    }
                    // A minimized window just selected in Overview plays its normal unminimize
                    // animation (Genie or Scale) straight out of the dock while Overview closes.
                    if !win.minimized && matches!(win.anim, Some(WindowAnim::Unminimize { .. })) {
                        let win_snap = shader_cache.window_snapshot(win.id).cloned();
                        let anim_render = WindowAnimRender {
                            genie: win.anim.as_ref().and_then(WindowAnim::genie_params),
                            crossfade: win.anim.as_ref().and_then(WindowAnim::crossfade_weights),
                            has_new_buffer: win.anim.as_ref().is_none_or(WindowAnim::has_new_buffer),
                            snapshot: win_snap.as_ref(),
                            snapshot_only: false,
                        };
                        push_window_elements(
                            &mut elements,
                            renderer,
                            shaders.as_ref(),
                            shader_cache,
                            &win.window,
                            win.visual_transform(),
                            output_geo,
                            slide_dx,
                            scale,
                            wm.is_window_active(win.id),
                            win.snap_state == WindowSnapState::Maximized,
                            false,
                            win.window.shadow_id(),
                            theme,
                            anim_render,
                            glass.as_ref(),
                        );
                        continue;
                    }

                    let mut normal = win.visual_transform().rect;
                    if win.anim.is_none() && ws == active_ws && !win.minimized {
                        if let Some(live_loc) = space.element_location(&win.window) {
                            normal.loc = live_loc.to_f64();
                            normal.loc.y -= win.lift;
                        }
                    }
                    let target_local = if let Some(ref map) = neighbor_rects {
                        map.get(&win.id).copied()
                    } else {
                        builtin_shell.overview_window_rect(win.id)
                    };
                    let target_global = if side_overview_here { side_rect } else { target_local.map(|r| {
                        Rectangle::new(
                            Point::from((
                                output_geo.loc.x as f64 + f64::from(r.x),
                                output_geo.loc.y as f64 + f64::from(r.y),
                            )),
                            Size::from((f64::from(r.w).max(1.0), f64::from(r.h).max(1.0))),
                        )
                    }) };
                    let dock_rect = if win.minimized && side_overview_here {
                        // No dock on this monitor: the card rises from the bottom edge, below
                        // its place.
                        let t = side_rect.unwrap_or(normal);
                        let (w, h) = (t.size.w * 0.3, t.size.h * 0.3);
                        Rectangle::new(
                            Point::from((t.loc.x + (t.size.w - w) / 2.0, (output_geo.loc.y + output_geo.size.h) as f64 - h - 8.0)),
                            Size::from((w, h)),
                        )
                    } else if win.minimized {
                        let (app_id, _) = win.window.app_id_and_title();
                        builtin_shell
                            .dock_icon_rect_for_window(win.id, &app_id, output_geo, &wm.settings)
                            .0
                    } else {
                        normal
                    };
                    let card_alpha = if side_overview_here { 1.0 } else { builtin_shell.overview_card_alpha(win.id) };
                    let mut transform = overview_window_transform(
                        normal,
                        dock_rect,
                        target_global,
                        win.minimized,
                        progress,
                        if win.minimized { minimized_alpha } else { windows_alpha } * card_alpha,
                    );
                    // In the row of tablet mode all cards are alike.
                    let in_row = builtin_shell.overview_is_row();
                    if in_row {
                        transform.roundness = crate::tablet_nav::card_roundness(transform.rect.size.w / normal.size.w.max(1.0))
                            * crate::anim::smoothstep(0.0, 0.05, progress) as f32;
                    }
                    if in_row && win.minimized {
                        transform.alpha = (transform.alpha / OVERVIEW_MINIMIZED_ALPHA).min(1.0);
                        transform.shadow_alpha = transform.alpha;
                    }
                    if transform.alpha <= 0.004 {
                        continue;
                    }
                    if win.minimized {
                        let badge_alpha =
                            if in_row { 0.0 } else { overview_minimized_badge_alpha(progress, minimized_alpha) };
                        push_minimized_overview_window(
                            &mut elements,
                            renderer,
                            shaders.as_ref(),
                            shader_cache,
                            builtin_shell,
                            wm,
                            win,
                            transform,
                            badge_alpha,
                            output_geo,
                            slide_dx,
                            scale,
                            theme,
                            glass.as_ref(),
                        );
                    } else {
                        push_window_elements(
                            &mut elements,
                            renderer,
                            shaders.as_ref(),
                            shader_cache,
                            &win.window,
                            transform,
                            output_geo,
                            slide_dx,
                            scale,
                            false,
                            false,
                            false,
                            win.window.shadow_id(),
                            theme,
                            WindowAnimRender::default(),
                            glass.as_ref(),
                        );
                    }
                }
            }
        }

        // 3. Dimmed backdrop scrim underneath the real window textures and above Desktop/Wallpaper.
        let scrim = if side_overview_here {
            builtin_shell.render_side_overview_scrim(output, output_geo.size, scale)
        } else {
            builtin_shell.render_overview_scrim_element(scale)
        };
        if let Some(scrim) = scrim {
            elements.push(scrim);
        }

        // Layer-shell Bottom & Background surfaces.
        elements.extend(collect_layer_elements(
            renderer,
            output,
            scale,
            &[WlrLayer::Bottom, WlrLayer::Background],
        ));

        // Built-in Slint shell Desktop layer (greeting + desktop icons) under windows, over wallpaper.
        if let Some(desktop_elem) =
            builtin_shell.render_desktop_element(output, primary_output_name, renderer)
        {
            elements.push(desktop_elem);
        }

        if [&glass, &frost_glass].into_iter().flatten().any(|g| g.used.get()) {
            background.note_glass_demand(&output.name());
        }

        // Live shader or static image wallpaper (GPU on GLES, cached CPU buffer on Pixman).
        background.push_output_elements(
            &mut elements,
            &output.name(),
            output_geo.size,
            output_phys_size,
            shader_cache,
            renderer,
        );
    } else {
        if show_window_preview && space.elements_for_output(output).count() > 0 {
            elements.extend(space_preview_elements(renderer, space, output));
        }

        push_wheel_mark(&mut elements, renderer, shader_cache, wm, output_geo, scale);

        // Translucent region-screenshot selection box (Shift+Print).
        if let Some(sel_rect) = wm.region_select.as_ref().and_then(|s| s.rect()) {
            if let Some(overlap) = sel_rect.intersection(output_geo) {
                let local_loc = Point::from((
                    overlap.loc.x - output_geo.loc.x,
                    overlap.loc.y - output_geo.loc.y,
                ));
                let accent = wm.settings.appearance.accent.glow_rgb();
                let cr = ((accent >> 16) & 0xFF) as f32 / 255.0;
                let cg = ((accent >> 8) & 0xFF) as f32 / 255.0;
                let cb = (accent & 0xFF) as f32 / 255.0;
                let a = 0.28_f32;
                let buf = SolidColorBuffer::new(overlap.size, [cr * a, cg * a, cb * a, a]);
                elements.push(OutputRenderElements::Solid(
                    SolidColorRenderElement::from_buffer(
                        &buf,
                        local_loc.to_physical_precise_round(scale),
                        scale,
                        1.0,
                        Kind::Unspecified,
                    ),
                ));
            }
        }

        // Build the bottom layers first (wallpaper, desktop & layer-shell Bottom/Background) so
        // glass windows can capture and blur everything strictly below them bottom-to-top.
        let output_name = output.name();
        let wallpaper_animating = background.wallpaper_animating();
        let mut wallpaper_elems: Vec<OutputRenderElements<R, WindowRenderElement<R>>> = Vec::new();
        background.push_output_elements(
            &mut wallpaper_elems,
            &output_name,
            output_geo.size,
            output_phys_size,
            shader_cache,
            renderer,
        );

        if wm.tablet_zoom > 1.0 {
            for e in &mut wallpaper_elems {
                match e {
                    OutputRenderElements::CachedWallpaper(e) => e.set_zoom(wm.tablet_zoom),
                    OutputRenderElements::WallpaperImage(e) => e.set_zoom(wm.tablet_zoom),
                    _ => {}
                }
            }
        }

        let mut desktop_and_bottom = collect_layer_elements(
            renderer,
            output,
            scale,
            &[WlrLayer::Bottom, WlrLayer::Background],
        );
        if drag_z != DragOverlayZOrder::DesktopFull {
            if let Some(desktop_elem) =
                builtin_shell.render_desktop_element(output, primary_output_name, renderer)
            {
                desktop_and_bottom.push(desktop_elem);
            }
        }

        let mut layers_bottom_to_top: Vec<Vec<OutputRenderElements<R, WindowRenderElement<R>>>> =
            vec![wallpaper_elems, desktop_and_bottom];

        // Determine which workspace(s) are visible and their horizontal slide offsets.
        let active_ws = wm.workspaces.active();
        let ws_slices = wm.workspaces.visible_workspace_offsets(output_geo.size.w as f64);
        let peek_state = builtin_shell.window_peek_state();
        let has_gles = shaders.is_some() && gles_ctx.is_some();

        struct PlannedWindow<'a> {
            win: &'a crate::wm::WmWindow,
            transform: WindowVisualTransform,
            active: bool,
            maximized: bool,
            include_popups: bool,
            win_snap: Option<WindowSnapshot>,
            acrylic_candidate: bool,
            /// Shift while workspaces slide; a window on all of them stays in place.
            slide_dx: f64,
        }

        struct PlannedSlice<'a> {
            ws: u32,
            slide_dx: f64,
            windows_top_to_bottom: Vec<PlannedWindow<'a>>,
        }

        let mut planned_slices: Vec<PlannedSlice<'_>> = Vec::with_capacity(ws_slices.len());
        let mut acrylic_candidates: usize = 0;
        let mut snap_preview_matches_window = false;
        let snap_preview_visible = wm.snap_preview.is_visible();

        for (ws, slide_dx) in ws_slices {
            // Visible windows in top-to-bottom order; a window flying to or from the dock is
            // drawn above the rest, otherwise windows over it hide its (un)minimize animation.
            let mut ws_windows: Vec<_> = wm.visible_windows_on_workspace(ws).collect();
            ws_windows.reverse();
            ws_windows.sort_by_key(|w| {
                w.anim
                    .as_ref()
                    .and_then(crate::anim::WindowAnim::minimize_progress)
                    .is_none()
            });

            let mut planned_windows = Vec::with_capacity(ws_windows.len());
            for win in ws_windows {
                // Skip unplaced windows until their first real buffer commit sets valid geometry.
                if win.not_ready() {
                    continue;
                }
                // Fullscreen on another monitor: its old place may reach onto this one.
                if fullscreen_elsewhere.contains(&win.id) || wm.covered.contains(&win.id) {
                    continue;
                }
                if peek_state.is_some_and(|(peek_id, _)| peek_id == win.id) {
                    continue;
                }
                if snap_preview_visible
                    && ws == active_ws
                    && wm.snap_preview.window_id == Some(win.id)
                {
                    snap_preview_matches_window = true;
                }
                let active = wm.is_window_active(win.id) && !win.minimized;
                let maximized = win.snap_state == WindowSnapState::Maximized;
                let slide_dx = if wm.is_sticky(win.id) { 0.0 } else { slide_dx };
                let include_popups = !win.minimized && ws == active_ws && slide_dx.abs() < 0.5 && win.pip.is_none();
                let mut transform = win.visual_transform();
                if let Some((_, peek_strength)) = peek_state {
                    let dim = (1.0 - 0.80 * peek_strength).clamp(0.15, 1.0);
                    transform.alpha *= dim;
                    transform.shadow_alpha *= (1.0 - 0.85 * peek_strength).clamp(0.10, 1.0);
                }
                // Keep non-animating windows aligned with live `Space` coordinates (e.g. during drags).
                if win.anim.is_none() {
                    if let Some(live_loc) = space.element_location(&win.window) {
                        transform.rect.loc = live_loc.to_f64();
                        transform.rect.loc.y -= win.lift;
                    }
                }
                let win_snap = shader_cache.window_snapshot(win.id).cloned();
                let anim_check = WindowAnimRender {
                    genie: win.anim.as_ref().and_then(WindowAnim::genie_params),
                    crossfade: win.anim.as_ref().and_then(WindowAnim::crossfade_weights),
                    has_new_buffer: win.anim.as_ref().is_none_or(WindowAnim::has_new_buffer),
                    snapshot: win_snap.as_ref(),
                    snapshot_only: false,
                };
                // The windows on top come first: beyond the limit the lowest ones do without.
                let acrylic_candidate = acrylic_candidates < MAX_ACRYLIC_WINDOWS && window_is_acrylic_candidate(
                    &win.window,
                    &transform,
                    output_geo,
                    output_phys_size,
                    slide_dx,
                    scale,
                    maximized,
                    wm.settings.desktop.tablet_mode,
                    &anim_check,
                    glass_level,
                    has_gles,
                );
                if acrylic_candidate {
                    acrylic_candidates += 1;
                }
                planned_windows.push(PlannedWindow {
                    win,
                    transform,
                    active,
                    maximized,
                    include_popups,
                    win_snap,
                    acrylic_candidate,
                    slide_dx,
                });
            }
            planned_slices.push(PlannedSlice {
                ws,
                slide_dx,
                windows_top_to_bottom: planned_windows,
            });
        }

        // Aero Peek from dock window preview: plan the elevated peeked window as well.
        let planned_peek = peek_state.and_then(|(peek_id, peek_strength)| {
            let win = wm.window_by_id(peek_id)?;
            if !win.window.alive() || win.not_ready() {
                return None;
            }
            let on_active = win.workspace == active_ws && !win.minimized;
            let mut transform = if on_active {
                win.visual_transform()
            } else {
                WindowVisualTransform::identity(win.frame_rect())
            };
            if on_active && win.anim.is_none() {
                if let Some(live_loc) = space.element_location(&win.window) {
                    transform.rect.loc = live_loc.to_f64();
                        transform.rect.loc.y -= win.lift;
                }
            }
            if !on_active {
                transform.alpha *= peek_strength;
                transform.shadow_alpha *= peek_strength;
            }
            let maximized = win.snap_state == WindowSnapState::Maximized;
            let acrylic_candidate = window_is_acrylic_candidate(
                &win.window,
                &transform,
                output_geo,
                output_phys_size,
                0.0,
                scale,
                maximized,
                wm.settings.desktop.tablet_mode,
                &WindowAnimRender::default(),
                glass_level,
                has_gles,
            );
            Some((win, transform, maximized, acrylic_candidate))
        });

        let allow_acrylic = should_use_acrylic(
            has_gles,
            glass_level,
            shader_cache.acrylic_fps_guard.is_fallback_active(),
        );
        let mut used_acrylic_ids: Vec<u64> = Vec::new();
        let mut acrylic_render_time = Duration::ZERO;

        // If the snap-zone preview does not match any visible window, it sits below all windows
        // (above Desktop/Bottom layers).
        if snap_preview_visible && !snap_preview_matches_window {
            let mut preview_elems = Vec::new();
            push_snap_preview_element(
                &mut preview_elems,
                wm,
                output_geo,
                scale,
                shaders.as_ref(),
                shader_cache,
            );
            if !preview_elems.is_empty() {
                layers_bottom_to_top.push(preview_elems);
            }
        }

        // Render workspace slices and windows bottom-to-top so each glass window can blur
        // everything strictly underneath it (wallpaper, desktop layers, lower windows and their
        // own glass underlays).
        let mut snap_preview_placed = !snap_preview_visible || !snap_preview_matches_window;
        for slice in planned_slices.into_iter().rev() {
            for planned in slice.windows_top_to_bottom.into_iter().rev() {
                // Snap-zone preview is rendered UNDER the dragged window (so the dragged window
                // never turns blue) and ABOVE all windows below it.
                if !snap_preview_placed
                    && slice.ws == active_ws
                    && wm.snap_preview.window_id == Some(planned.win.id)
                {
                    let mut preview_elems = Vec::new();
                    push_snap_preview_element(
                        &mut preview_elems,
                        wm,
                        output_geo,
                        scale,
                        shaders.as_ref(),
                        shader_cache,
                    );
                    if !preview_elems.is_empty() {
                        layers_bottom_to_top.push(preview_elems);
                    }
                    snap_preview_placed = true;
                }

                let acrylic_underlay = if allow_acrylic && planned.acrylic_candidate {
                    if let (Some(sh), Some(ctx)) = (shaders.as_ref(), gles_ctx.as_ref()) {
                        let vis_rect =
                            window_local_vis_rect(&planned.transform, output_geo, planned.slide_dx);
                        let eval = prepare_window_acrylic(
                            renderer,
                            sh,
                            shader_cache,
                            ctx,
                            &output_name,
                            output_geo,
                            output_phys_size,
                            scale,
                            glass_level,
                            planned.win.window.id(),
                            vis_rect,
                            &layers_bottom_to_top.iter().map(Vec::as_slice).collect::<Vec<_>>(),
                            wallpaper_animating,
                        );
                        acrylic_render_time += eval.render_time;
                        if eval.underlay.is_some() {
                            used_acrylic_ids.push(planned.win.window.id());
                        }
                        eval.underlay
                    } else {
                        None
                    }
                } else {
                    None
                };

                let anim_render = WindowAnimRender {
                    genie: planned.win.anim.as_ref().and_then(WindowAnim::genie_params),
                    crossfade: planned.win.anim.as_ref().and_then(WindowAnim::crossfade_weights),
                    has_new_buffer: planned
                        .win
                        .anim
                        .as_ref()
                        .is_none_or(WindowAnim::has_new_buffer),
                    snapshot: planned.win_snap.as_ref(),
                    snapshot_only: false,
                };

                let mut win_elems = Vec::new();
                push_pip_controls(
                    &mut win_elems,
                    renderer,
                    shaders.as_ref(),
                    shader_cache,
                    wm,
                    planned.win,
                    planned.transform.rect,
                    output_geo,
                    scale,
                );
                if planned.win.shade.value() > 0.004 {
                    push_veil(
                        &mut win_elems,
                        shaders.as_ref(),
                        shader_cache,
                        planned.win,
                        planned.transform.rect,
                        planned.transform.alpha,
                        planned.maximized,
                        output_geo,
                        planned.slide_dx,
                        scale,
                    );
                }
                push_window_elements(
                    &mut win_elems,
                    renderer,
                    shaders.as_ref(),
                    shader_cache,
                    &planned.win.window,
                    planned.transform,
                    output_geo,
                    planned.slide_dx,
                    scale,
                    planned.active,
                    planned.maximized,
                    planned.include_popups,
                    planned.win.window.shadow_id(),
                    theme,
                    anim_render,
                    acrylic_underlay.as_ref().or(glass.as_ref()),
                );
                push_pip_circle(&mut win_elems, renderer, shaders.as_ref(), shader_cache, planned.win, output_geo, scale);
                if !win_elems.is_empty() {
                    layers_bottom_to_top.push(win_elems);
                }
            }

            // Closing windows animate out on top of this workspace's windows.
            for closing in wm.closing.iter().filter(|c| c.workspace == slice.ws) {
                let Some(closing_snap) = shader_cache.closing_snapshot(closing.id).cloned() else {
                    continue;
                };
                let closing_snap = Some(closing_snap);
                let mut closing_elems = Vec::new();
                push_window_elements(
                    &mut closing_elems,
                    renderer,
                    shaders.as_ref(),
                    shader_cache,
                    &closing.window,
                    closing.visual_transform(),
                    output_geo,
                    slice.slide_dx,
                    scale,
                    false,
                    false,
                    false,
                    closing.shadow_id.clone(),
                    theme,
                    WindowAnimRender {
                        snapshot: closing_snap.as_ref(),
                        snapshot_only: true,
                        ..Default::default()
                    },
                    glass.as_ref(),
                );
                if !closing_elems.is_empty() {
                    layers_bottom_to_top.push(closing_elems);
                }
            }
        }

        let mut bubble_elems = Vec::new();
        push_bubbles(&mut bubble_elems, renderer, shaders.as_ref(), shader_cache, wm, output, output_geo, scale);
        if !bubble_elems.is_empty() {
            layers_bottom_to_top.push(bubble_elems);
        }

        // Aero Peek window (above all other windows, blurs everything underneath it).
        let mut peek_elems = Vec::new();
        if let Some((win, transform, maximized, acrylic_candidate)) = planned_peek {
            let acrylic_underlay = if allow_acrylic && acrylic_candidate {
                if let (Some(sh), Some(ctx)) = (shaders.as_ref(), gles_ctx.as_ref()) {
                    let vis_rect = window_local_vis_rect(&transform, output_geo, 0.0);
                    let eval = prepare_window_acrylic(
                        renderer,
                        sh,
                        shader_cache,
                        ctx,
                        &output_name,
                        output_geo,
                        output_phys_size,
                        scale,
                        glass_level,
                        win.window.id(),
                        vis_rect,
                        &layers_bottom_to_top.iter().map(Vec::as_slice).collect::<Vec<_>>(),
                        wallpaper_animating,
                    );
                    acrylic_render_time += eval.render_time;
                    if eval.underlay.is_some() {
                        used_acrylic_ids.push(win.window.id());
                    }
                    eval.underlay
                } else {
                    None
                }
            } else {
                None
            };
            push_window_elements(
                &mut peek_elems,
                renderer,
                shaders.as_ref(),
                shader_cache,
                &win.window,
                transform,
                output_geo,
                0.0,
                scale,
                true,
                maximized,
                false,
                win.window.shadow_id(),
                theme,
                WindowAnimRender::default(),
                acrylic_underlay.as_ref().or(glass.as_ref()),
            );
        }

        // Assemble final elements in exact Smithay front-to-back order.
        elements.extend(peek_elems);

        // X11 menus / tooltips / drop-downs: on top of every window, where they asked to be.
        for xs in wm.x11_overrides.iter().rev() {
            let Some(wl) = xs.wl_surface() else { continue };
            let loc = (xs.geometry().loc - output_geo.loc).to_physical_precise_round(scale);
            let elems: Vec<WaylandSurfaceRenderElement<R>> =
                render_elements_from_surface_tree(renderer, &wl, loc, scale, 1.0, Kind::Unspecified);
            elements.extend(elems.into_iter().map(OutputRenderElements::Surface));
        }
        // Snap layouts panel above all windows (incl. the dragged one).
        push_snap_layouts_element(&mut elements, wm, output_geo, shaders.as_ref(), shader_cache);

        let wallpaper_len = layers_bottom_to_top.first().map_or(0, Vec::len);
        let desktop_len = layers_bottom_to_top.get(1).map_or(0, Vec::len);
        for layer in layers_bottom_to_top.into_iter().rev() {
            elements.extend(layer);
        }

        // The panels show what is under them, blurred: from the lowest one up, as a panel may lie
        // over another.
        if let (true, Some(sh), Some(ctx)) = (allow_acrylic, shaders.as_ref(), gles_ctx.as_ref()) {
            for f in frosts.iter().rev() {
                let (_, below) = elements.split_at(f.at + 1);
                let (scene, wallpaper) = below.split_at(below.len() - wallpaper_len);
                let on_output = vis_rect_to_phys(f.area, scale);
                // The bar and the dock over the bare desktop: the shared blur of the wallpaper is
                // the same picture and costs nothing.
                let windows = &scene[..scene.len() - desktop_len];
                if f.over_windows && !windows.iter().any(|e| e.geometry(scale).overlaps(on_output)) {
                    continue;
                }
                let eval = prepare_window_acrylic(
                    renderer,
                    sh,
                    shader_cache,
                    ctx,
                    &output_name,
                    output_geo,
                    output_phys_size,
                    scale,
                    glass_level,
                    f.key,
                    f.area,
                    &[wallpaper, scene],
                    wallpaper_animating,
                );
                acrylic_render_time += eval.render_time;
                let Some(g) = eval.underlay else { continue };
                let Some(src) = g.acrylic_src else { continue };
                used_acrylic_ids.push(f.key);
                let id = shader_cache.glass_id(f.key);
                let hash = hash_f32s(&[src.loc.x as f32, src.loc.y as f32, src.size.w as f32, src.size.h as f32, f.fade])
                    ^ g.frame.generation.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    ^ 0xA5A5_5A5A_F00D_CAFE;
                let commit = shader_cache.commit_for(&id, hash);
                elements[f.at] = OutputRenderElements::Mica(MicaUnderlayElement::new(
                    g.frame.texture,
                    g.program,
                    id,
                    commit,
                    f.area,
                    src,
                    f.radius,
                    f.fade,
                ));
            }
        }

        // Release Acrylic GPU textures for windows no longer using Acrylic on this output.
        shader_cache
            .acrylic
            .retain(|(out, wid), _| out != &output_name || used_acrylic_ids.contains(wid));

        // Update the session FPS guardrail on display frames (not duplicate screenshot passes).
        if include_screenshot_ui && !used_acrylic_ids.is_empty() {
            let refresh_mhz = output
                .current_mode()
                .map(|m| m.refresh.max(0) as u32)
                .unwrap_or(60_000);
            // Only while the shell itself moves is every frame wanted: a film of 24 frames a second
            // under the glass is no sign of a weak computer.
            let high_rate = wm.has_active_animations();
            if shader_cache.acrylic_fps_guard.record_frame(
                Instant::now(),
                high_rate,
                acrylic_render_time,
                refresh_mhz,
            ) {
                warn!("Acrylic blur-behind stayed below 50 fps for 2 s; Mica stands in for a minute");
                shader_cache.acrylic.clear();
            }
        }

        if [&glass, &frost_glass].into_iter().flatten().any(|g| g.used.get()) {
            background.note_glass_demand(&output_name);
        }
    }

    (elements, CLEAR_COLOR)
}

#[allow(clippy::too_many_arguments)]
pub fn render_output<'a, 'd, R>(
    output: &'a Output,
    space: &'a Space<WindowElement>,
    wm: &'a WmState,
    session_lock: &'a SessionLock,
    builtin_shell: &'a BuiltinShell,
    primary_output_name: Option<&'a str>,
    custom_elements: impl IntoIterator<Item = CustomRenderElements<R>>,
    background: &'a mut WallpaperManager,
    shader_cache: &'a mut ShaderCache,
    renderer: &'a mut R,
    framebuffer: &'a mut R::Framebuffer<'_>,
    damage_tracker: &'d mut OutputDamageTracker,
    age: usize,
    show_window_preview: bool,
) -> Result<RenderOutputResult<'d>, OutputDamageTrackerError<R::Error>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let (mut elements, clear_color) = output_elements(
        output,
        space,
        wm,
        session_lock,
        builtin_shell,
        primary_output_name,
        custom_elements,
        background,
        shader_cache,
        renderer,
        show_window_preview,
    );
    let hint = builtin_shell.render_one_hand(output, primary_output_name, renderer);
    let (above, down) = (usize::from(hint.is_some()), builtin_shell.one_hand_px(output, primary_output_name));
    if let Some(e) = hint {
        elements.insert(0, e);
    }
    damage_tracker.render_output(renderer, framebuffer, age, &crate::one_hand::lowered(&elements, above, down), clear_color)
}

/// Build standalone render elements for capturing a single toplevel window at `(0, 0)`.
pub fn toplevel_capture_elements<R>(
    renderer: &mut R,
    window: &WindowElement,
    scale: Scale<f64>,
) -> Vec<WindowRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let window_geo = SpaceElement::geometry(&window.0);
    let offset = Point::from((-window_geo.loc.x, -window_geo.loc.y))
        .to_physical_precise_round(scale);
    AsRenderElements::<R>::render_elements(window, renderer, offset, scale, 1.0)
}

/// Renders a downscaled thumbnail of `workspace` (wallpaper + visible windows) into RGBA8 pixels
/// for the Overview workspace strip. Must be called when no output framebuffer is bound.
#[allow(clippy::too_many_arguments)]
pub fn render_workspace_thumbnail_rgba<R>(
    renderer: &mut R,
    space: &Space<WindowElement>,
    wm: &WmState,
    output_geo: Rectangle<i32, Logical>,
    output_scale: f64,
    workspace: u32,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
) -> Option<RgbaThumb>
where
    R: FavorRenderer + ScreenshotRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if output_geo.size.w <= 0 || output_geo.size.h <= 0 {
        return None;
    }
    let out_scale = output_scale.clamp(1.0, 2.0);
    let aspect = output_geo.size.w as f64 / output_geo.size.h as f64;
    let (tw, th) = if aspect >= 152.0 / 96.0 {
        let th = (96.0 * out_scale).round().clamp(96.0, 192.0) as i32;
        let tw = ((th as f64) * aspect).round().clamp(152.0, 384.0) as i32;
        (tw, th)
    } else {
        let tw = (152.0 * out_scale).round().clamp(152.0, 304.0) as i32;
        let th = ((tw as f64) / aspect).round().clamp(96.0, 240.0) as i32;
        (tw, th)
    };
    let thumb_phys = Size::from((tw.max(1), th.max(1)));
    let thumb_scale = Scale::from(tw as f64 / output_geo.size.w as f64);
    let theme = DecorationTheme::from_appearance(&wm.settings.appearance);

    let mut elems: Vec<OutputRenderElements<R, WindowRenderElement<R>>> = Vec::new();
    let ws_windows: Vec<_> = wm
        .windows
        .iter()
        .filter(|w| w.workspace == workspace && !w.minimized && w.window.alive())
        .collect();
    for win in ws_windows.into_iter().rev() {
        if win.not_ready() {
            continue;
        }
        let mut rect = win.frame_rect();
        if let Some(live_loc) = space.element_location(&win.window) {
            if workspace == wm.workspaces.active() {
                rect.loc = live_loc;
            }
        }
        push_window_elements(
            &mut elems,
            renderer,
            None,
            shader_cache,
            &win.window,
            WindowVisualTransform::identity(rect),
            output_geo,
            0.0,
            thumb_scale,
            false,
            win.snap_state == WindowSnapState::Maximized,
            false,
            win.window.shadow_id(),
            theme,
            WindowAnimRender::default(),
            None,
        );
    }

    background.push_thumbnail_elements(
        &mut elems,
        output_geo.size,
        thumb_phys,
        shader_cache,
        renderer,
    );

    match renderer.capture_elements_rgba(thumb_phys, thumb_scale, &elems, CLEAR_COLOR) {
        Ok((width, height, rgba)) => Some(RgbaThumb { width, height, rgba }),
        Err(err) => {
            warn!(workspace, %err, "Failed to render workspace thumbnail");
            None
        }
    }
}

/// Renders a downscaled thumbnail of a single window into RGBA8 pixels for the Alt+Tab switcher.
/// Must be called when no output framebuffer is bound.
pub fn render_window_thumbnail_rgba<R>(
    renderer: &mut R,
    window: &WindowElement,
    minimized: Option<u64>,
    max_w: u32,
    max_h: u32,
    theme: DecorationTheme,
    shader_cache: &mut ShaderCache,
) -> Option<RgbaThumb>
where
    R: FavorRenderer + ScreenshotRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    // A minimized window is drawn from the frame kept of it: its own may be black by now.
    let kept = minimized.and_then(|id| shader_cache.window_snapshot(id)).cloned();
    let frame_size = kept.as_ref().map_or_else(|| window.geometry().size, |k| k.logical_size);
    if frame_size.w <= 0 || frame_size.h <= 0 {
        return None;
    }
    let scale_f = (f64::from(max_w.max(1)) / frame_size.w as f64)
        .min(f64::from(max_h.max(1)) / frame_size.h as f64)
        .clamp(0.05, 1.0);
    let tw = (frame_size.w as f64 * scale_f).round().max(1.0) as i32;
    let th = (frame_size.h as f64 * scale_f).round().max(1.0) as i32;
    let thumb_phys = Size::from((tw, th));
    let thumb_scale = Scale::from(scale_f);
    let local_geo = Rectangle::from_size(frame_size);

    let mut elems: Vec<OutputRenderElements<R, WindowRenderElement<R>>> = Vec::new();
    let drawn = kept.is_some_and(|snap| {
        push_snapshot_element(&mut elems, renderer, None, shader_cache, &snap, local_geo.to_f64(), thumb_scale, 0.0, 1.0)
    });
    if !drawn {
        push_window_elements(
            &mut elems,
            renderer,
            None,
            shader_cache,
            window,
            WindowVisualTransform::identity(local_geo),
            local_geo,
            0.0,
            thumb_scale,
            true,
            false,
            false,
            window.shadow_id(),
            theme,
            WindowAnimRender::default(),
            None,
        );
    }

    match renderer.capture_elements_rgba(thumb_phys, thumb_scale, &elems, Color32F::TRANSPARENT) {
        Ok((width, height, rgba)) => Some(RgbaThumb { width, height, rgba }),
        Err(err) => {
            warn!(window_id = window.id(), %err, "Failed to render window switcher thumbnail");
            None
        }
    }
}

/// Renders a single standalone window at native output scale onto a transparent RGBA8 canvas,
/// preserving rounded corners, server-side decorations, and drop shadow (when GLES shaders are
/// available).
pub fn capture_window_rgba<R>(
    renderer: &mut R,
    window: &WindowElement,
    scale: Scale<f64>,
    theme: DecorationTheme,
    shader_cache: &mut ShaderCache,
) -> Result<(u32, u32, Vec<u8>), String>
where
    R: FavorRenderer + ScreenshotRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let frame_size = window.geometry().size;
    if frame_size.w <= 0 || frame_size.h <= 0 {
        return Err(format!(
            "window {} has invalid size {}x{}",
            window.id(),
            frame_size.w,
            frame_size.h
        ));
    }

    let shaders = renderer.gles_shaders(shader_cache);
    shader_cache.soft_fx.scale = scale.x;
    let pad = if shaders.is_some() || shader_cache.software { 44 } else { 0 };
    let canvas_logical = Size::from((frame_size.w + pad * 2, frame_size.h + pad * 2));
    let canvas_phys = Size::from((
        (f64::from(canvas_logical.w) * scale.x).round().max(1.0) as i32,
        (f64::from(canvas_logical.h) * scale.y).round().max(1.0) as i32,
    ));
    let canvas_geo = Rectangle::from_size(canvas_logical);
    let win_rect = Rectangle::new(Point::from((pad, pad)), frame_size);

    let mut elems: Vec<OutputRenderElements<R, WindowRenderElement<R>>> = Vec::new();
    push_window_elements(
        &mut elems,
        renderer,
        shaders.as_ref(),
        shader_cache,
        window,
        WindowVisualTransform::identity(win_rect),
        canvas_geo,
        0.0,
        scale,
        true,
        false,
        true,
        window.shadow_id(),
        theme,
        WindowAnimRender::default(),
        None,
    );

    renderer.capture_elements_rgba(canvas_phys, scale, &elems, Color32F::TRANSPARENT)
}

/// Captures all queued screenshot targets for `output` (standalone windows with shadow/alpha,
/// cursor-included output/region captures, and cursor-free output/region captures), excluding
/// the compositor's own Screenshot UI overlay and flash.
#[allow(clippy::too_many_arguments)]
pub fn capture_targets_for_output<R>(
    renderer: &mut R,
    output: &Output,
    space: &Space<WindowElement>,
    wm: &WmState,
    session_lock: &SessionLock,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
    show_window_preview: bool,
    elements_with_cursor_no_ui: &[OutputRenderElements<R, WindowRenderElement<R>>],
    clear_color: Color32F,
    targets: &[CaptureTarget],
) -> Vec<CaptureResult>
where
    R: FavorRenderer + ScreenshotRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if targets.is_empty() {
        return Vec::new();
    }

    let scale = Scale::from(output.current_scale().fractional_scale());
    let theme = DecorationTheme::from_appearance(&wm.settings.appearance);

    let mut results = Vec::with_capacity(targets.len());
    let mut with_pointer = Vec::new();
    let mut without_pointer = Vec::new();

    for target in targets {
        if let Some(wid) = target.window_id {
            if let Some(win) = wm.window_by_id(wid) {
                let res = capture_window_rgba(renderer, &win.window, scale, theme, shader_cache)
                    .map(|(w, h, rgba)| Shot::new(w, h, rgba));
                results.push((target.path.clone(), res));
            } else if target.crop.is_some() {
                if target.include_pointer {
                    with_pointer.push(target.clone());
                } else {
                    without_pointer.push(target.clone());
                }
            } else {
                results.push((
                    target.path.clone(),
                    Err(format!("window {wid} is no longer open")),
                ));
            }
        } else if target.include_pointer {
            with_pointer.push(target.clone());
        } else {
            without_pointer.push(target.clone());
        }
    }

    if !with_pointer.is_empty() {
        results.extend(capture_output_to_targets(
            renderer,
            output,
            elements_with_cursor_no_ui,
            clear_color,
            &with_pointer,
        ));
    }

    if !without_pointer.is_empty() {
        let (cursorless_elems, cursorless_bg) = output_elements_for_capture(
            output,
            space,
            wm,
            session_lock,
            builtin_shell,
            primary_output_name,
            std::iter::empty(),
            background,
            shader_cache,
            renderer,
            show_window_preview,
        );
        results.extend(capture_output_to_targets(
            renderer,
            output,
            &cursorless_elems,
            cursorless_bg,
            &without_pointer,
        ));
    }

    results
}

/// Draws the pointer, with what it carries, over a picture of one window. `corner`: where the
/// picture's own corner is on the monitor.
fn draw_pointer_over<R>(
    renderer: &mut R,
    elements: &[OutputRenderElements<R, WindowRenderElement<R>>],
    scale: Scale<f64>,
    corner: Point<i32, Physical>,
    (w, h): (u32, u32),
    rgba: &mut [u8],
) where
    R: FavorRenderer + ScreenshotRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let pointer: Vec<_> = elements.iter().filter(|e| matches!(e, OutputRenderElements::Custom(_))).collect();
    let Some(area) = pointer.iter().map(|e| e.geometry(scale)).reduce(|a, b| a.merge(b)) else { return };
    let picture = Rectangle::new(corner, Size::from((w as i32, h as i32)));
    if area.is_empty() || !area.overlaps(picture) {
        return;
    }
    let moved: Vec<_> = pointer
        .into_iter()
        .map(|e| RelocateRenderElement::from_element(e, Point::from((-area.loc.x, -area.loc.y)), Relocate::Relative))
        .collect();
    match renderer.capture_elements_rgba(area.size, scale, &moved, Color32F::TRANSPARENT) {
        Ok((pw, ph, top)) => blend_over(rgba, (w, h), &top, (pw, ph), (area.loc.x - corner.x, area.loc.y - corner.y)),
        Err(err) => tracing::debug!(%err, "no pointer in the recording of a window"),
    }
}

/// Lays the picture `top` over `under`, its corner at `at`. Both as the graphics chip gives them:
/// colours already multiplied by the alpha.
fn blend_over(under: &mut [u8], (w, h): (u32, u32), top: &[u8], (tw, th): (u32, u32), at: (i32, i32)) {
    for ty in 0..th as i32 {
        for tx in 0..tw as i32 {
            let (x, y) = (at.0 + tx, at.1 + ty);
            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                continue;
            }
            let t = (ty as usize * tw as usize + tx as usize) * 4;
            let u = (y as usize * w as usize + x as usize) * 4;
            let (Some(t), Some(u)) = (top.get(t..t + 4), under.get_mut(u..u + 4)) else { continue };
            let rest = 255 - u32::from(t[3]);
            for (u, t) in u.iter_mut().zip(t) {
                *u = (u32::from(*t) + (u32::from(*u) * rest + 127) / 255).min(255) as u8;
            }
        }
    }
}

/// Captures a single video frame for an active screen recording session when due according to
/// the configured FPS cadence, returning the delay until the next scheduled capture tick.
#[allow(clippy::too_many_arguments)]
pub fn capture_recording_frame<R>(
    renderer: &mut R,
    output: &Output,
    space: &Space<WindowElement>,
    wm: &WmState,
    session_lock: &SessionLock,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
    show_window_preview: bool,
    elements_with_cursor_no_ui: &[OutputRenderElements<R, WindowRenderElement<R>>],
    clear_color: Color32F,
    recording: &mut RecordingState,
    now: Instant,
) -> Option<Duration>
where
    R: FavorRenderer + ScreenshotRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let output_name = output.name();
    match recording.plan_capture(&output_name, now) {
        RecordCapturePlan::Skip => return None,
        RecordCapturePlan::Defer(delay) => return Some(delay),
        RecordCapturePlan::CaptureNow => {}
    }

    let target = recording.active().map(|r| r.target.clone())?;
    let include_pointer = recording.include_pointer();
    let scale = output.current_scale().fractional_scale();
    let theme = DecorationTheme::from_appearance(&wm.settings.appearance);

    let captured = match target {
        RecordTarget::Window { window_id, .. } => {
            let win = wm.window_by_id(window_id)?;
            let mut shot = capture_window_rgba(renderer, &win.window, Scale::from(scale), theme, shader_cache);
            if let (true, Ok((w, h, rgba)), Some(screen)) = (include_pointer, &mut shot, space.output_geometry(output)) {
                // The picture has room for the shadow around the window.
                let size = win.window.geometry().size.to_f64().to_physical(scale);
                let room = (((f64::from(*w) - size.w) / 2.0).round() as i32, ((f64::from(*h) - size.h) / 2.0).round() as i32);
                let place = space.element_location(&win.window).unwrap_or(win.location);
                let at = (place - screen.loc).to_f64().to_physical(scale).to_i32_round::<i32>();
                let corner = Point::from((at.x - room.0, at.y - room.1));
                draw_pointer_over(renderer, elements_with_cursor_no_ui, Scale::from(scale), corner, (*w, *h), rgba);
            }
            shot
        }
        RecordTarget::Output { crop, .. } => {
            let raw = if include_pointer {
                renderer.capture_output_rgba(output, elements_with_cursor_no_ui, clear_color)
            } else {
                let (cursorless_elems, cursorless_bg) = output_elements_for_capture(
                    output,
                    space,
                    wm,
                    session_lock,
                    builtin_shell,
                    primary_output_name,
                    std::iter::empty(),
                    background,
                    shader_cache,
                    renderer,
                    show_window_preview,
                );
                renderer.capture_output_rgba(output, &cursorless_elems, cursorless_bg)
            };
            match (raw, crop) {
                (Ok((w, h, rgba)), Some(logical_crop)) => {
                    let (px, py, pw, ph) =
                        logical_rect_to_physical_crop(logical_crop, scale, w, h);
                    crop_rgba(&rgba, w, h, px, py, pw, ph)
                        .ok_or_else(|| "empty recording crop region".to_string())
                }
                (other, None) => other,
                (Err(err), Some(_)) => Err(err),
            }
        }
    };

    match captured {
        Ok((w, h, rgba)) => {
            recording.submit_rgba(w, h, rgba, now);
        }
        Err(err) => {
            warn!(output = %output_name, %err, "Failed to capture screen recording frame");
        }
    }

    Some(recording.frame_interval())
}

/// Fulfill queued `wlr-screencopy-v1` and `ext-image-copy-capture-v1` requests for an output
/// and any standalone toplevel captures.
#[allow(clippy::too_many_arguments)]
pub fn fulfill_screencopies<R>(
    renderer: &mut R,
    output: &Output,
    space: &Space<WindowElement>,
    wm: &WmState,
    session_lock: &SessionLock,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
    show_window_preview: bool,
    elements_with_cursor: &[OutputRenderElements<R, WindowRenderElement<R>>],
    clear_color: Color32F,
    output_copies: Vec<PendingScreencopy>,
    toplevel_copies: Vec<PendingScreencopy>,
    presentation_time: Duration,
) where
    R: FavorRenderer + ScreencopyRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    if !output_copies.is_empty() {
        let scale = Scale::from(output.current_scale().fractional_scale());
        let needs_cursorless = output_copies.iter().any(|c| {
            matches!(
                c.target,
                PendingCopyTarget::Output {
                    overlay_cursor: false,
                    ..
                }
            )
        });
        let cursorless = needs_cursorless.then(|| {
            output_elements(
                output,
                space,
                wm,
                session_lock,
                builtin_shell,
                primary_output_name,
                std::iter::empty(),
                background,
                shader_cache,
                renderer,
                show_window_preview,
            )
        });

        for copy in output_copies {
            let PendingCopyTarget::Output {
                region_phys,
                overlay_cursor,
                ..
            } = copy.target
            else {
                continue;
            };
            if overlay_cursor {
                fulfill_copy(
                    renderer,
                    copy,
                    region_phys.size,
                    scale,
                    region_phys.loc,
                    elements_with_cursor,
                    clear_color,
                    presentation_time,
                );
            } else if let Some((ref elems, bg)) = cursorless {
                fulfill_copy(
                    renderer,
                    copy,
                    region_phys.size,
                    scale,
                    region_phys.loc,
                    elems,
                    bg,
                    presentation_time,
                );
            }
        }
    }

    for copy in toplevel_copies {
        let PendingCopyTarget::Toplevel {
            window_id,
            expected_size,
        } = copy.target
        else {
            continue;
        };
        if session_lock.is_locked() {
            copy.fail(
                smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_frame_v1::FailureReason::Unknown,
            );
            continue;
        }
        let Some(win) = wm.window_by_id(window_id) else {
            copy.fail(
                smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_frame_v1::FailureReason::Stopped,
            );
            continue;
        };
        let scale = Scale::from(
            space
                .outputs_for_element(&win.window)
                .first()
                .map(|o| o.current_scale().fractional_scale())
                .unwrap_or(1.0),
        );
        let elems = toplevel_capture_elements(renderer, &win.window, scale);
        fulfill_copy(
            renderer,
            copy,
            expected_size,
            scale,
            Point::from((0, 0)),
            &elems,
            Color32F::TRANSPARENT,
            presentation_time,
        );
    }
}

/// Opacity of minimized window thumbnails when Overview is fully open.
pub const OVERVIEW_MINIMIZED_ALPHA: f32 = 0.75;

const OVERVIEW_MINIMIZED_BADGE_LOG: f64 = 24.0;
const OVERVIEW_MINIMIZED_BADGE_INSET: f64 = 8.0;

/// Computes the visual transform for one window in Overview at `progress` (`0.0..=1.0`).
///
/// Normal windows interpolate between their live desktop rectangle (`normal_rect`) and their
/// arranged Overview cell (`target_rect`). Minimized windows emerge from their dock icon
/// (`dock_rect`, the minimization point) into their Overview cell and return there if not chosen,
/// dimmed to [`OVERVIEW_MINIMIZED_ALPHA`] (~0.75).
pub fn overview_window_transform(
    normal_rect: Rectangle<f64, Logical>,
    dock_rect: Rectangle<f64, Logical>,
    target_rect: Option<Rectangle<f64, Logical>>,
    minimized: bool,
    progress: f64,
    windows_alpha: f32,
) -> WindowVisualTransform {
    let p = progress.clamp(0.0, 1.0);
    let wa = windows_alpha.clamp(0.0, 1.0);
    match target_rect {
        Some(target) => {
            let tw = target.size.w.max(1.0);
            let th = target.size.h.max(1.0);
            if minimized {
                let start_scale = (dock_rect.size.w.max(1.0) / tw)
                    .min(dock_rect.size.h.max(1.0) / th)
                    .clamp(0.06, 0.25);
                let sw = (tw * start_scale).max(1.0);
                let sh = (th * start_scale).max(1.0);
                let dock_cx = dock_rect.loc.x + dock_rect.size.w * 0.5;
                let dock_cy = dock_rect.loc.y + dock_rect.size.h * 0.5;
                let sx = dock_cx - sw * 0.5;
                let sy = dock_cy - sh * 0.5;

                let x = sx + (target.loc.x - sx) * p;
                let y = sy + (target.loc.y - sy) * p;
                let w = sw + (tw - sw) * p;
                let h = sh + (th - sh) * p;
                let fade = crate::anim::smoothstep(0.0, 0.35, p) as f32;
                let alpha = OVERVIEW_MINIMIZED_ALPHA * fade * wa;
                WindowVisualTransform {
                    rect: Rectangle::new(Point::from((x, y)), Size::from((w.max(1.0), h.max(1.0)))),
                    alpha,
                    roundness: 1.0,
                    shadow_alpha: alpha * 0.75,
                }
            } else {
                let x = normal_rect.loc.x + (target.loc.x - normal_rect.loc.x) * p;
                let y = normal_rect.loc.y + (target.loc.y - normal_rect.loc.y) * p;
                let w = normal_rect.size.w + (tw - normal_rect.size.w) * p;
                let h = normal_rect.size.h + (th - normal_rect.size.h) * p;
                WindowVisualTransform {
                    rect: Rectangle::new(Point::from((x, y)), Size::from((w.max(1.0), h.max(1.0)))),
                    alpha: wa,
                    roundness: 1.0,
                    shadow_alpha: wa,
                }
            }
        }
        None => {
            if minimized {
                WindowVisualTransform {
                    rect: dock_rect,
                    alpha: 0.0,
                    roundness: 1.0,
                    shadow_alpha: 0.0,
                }
            } else {
                let a = ((1.0 - p) as f32) * wa;
                WindowVisualTransform {
                    rect: normal_rect,
                    alpha: a,
                    roundness: 1.0,
                    shadow_alpha: a,
                }
            }
        }
    }
}

/// Opacity of the corner "minimized" badge on a minimized Overview thumbnail.
#[inline]
pub fn overview_minimized_badge_alpha(progress: f64, windows_alpha: f32) -> f32 {
    let fade = crate::anim::smoothstep(0.35, 0.85, progress.clamp(0.0, 1.0)) as f32;
    (fade * windows_alpha.clamp(0.0, 1.0)).clamp(0.0, 1.0)
}

#[inline]
fn sd_rounded_box_2d(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let rad = r.min(bx.min(by));
    let qx = px.abs() - bx + rad;
    let qy = py.abs() - by + rad;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad
}

#[inline]
fn sd_segment_2d(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = (bax * bax + bay * bay).max(1e-6);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

#[inline]
fn smoothstep_f32(e0: f32, e1: f32, x: f32) -> f32 {
    let d = e1 - e0;
    if d.abs() < 1e-6 {
        return if x < e0 { 0.0 } else { 1.0 };
    }
    let t = ((x - e0) / d).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn blend_premul_over(dst: &mut [u8; 4], src: [f32; 4]) {
    let sa = src[3].clamp(0.0, 1.0);
    if sa <= 1e-4 {
        return;
    }
    let inv = 1.0 - sa;
    let dr = f32::from(dst[0]) / 255.0;
    let dg = f32::from(dst[1]) / 255.0;
    let db = f32::from(dst[2]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;

    let r = (src[0] * sa + dr * inv).clamp(0.0, 1.0);
    let g = (src[1] * sa + dg * inv).clamp(0.0, 1.0);
    let b = (src[2] * sa + db * inv).clamp(0.0, 1.0);
    let a = (sa + da * inv).clamp(0.0, 1.0);

    dst[0] = (r * 255.0).round() as u8;
    dst[1] = (g * 255.0).round() as u8;
    dst[2] = (b * 255.0).round() as u8;
    dst[3] = (a * 255.0).round() as u8;
}

/// Rasterizes a crisp anti-aliased 24x24 logical px "minimized" corner badge (frosted rounded
/// tile with a minimize-to-dock arrow and dock baseline) into premultiplied RGBA8 pixels.
pub fn rasterize_minimized_badge_rgba(dark: bool, scale: f64) -> (i32, i32, Vec<u8>) {
    let s = scale.clamp(1.0, 4.0) as f32;
    let phys = (OVERVIEW_MINIMIZED_BADGE_LOG as f32 * s).round().max(16.0) as i32;
    let mut rgba = vec![0u8; (phys * phys * 4) as usize];
    let inv_s = OVERVIEW_MINIMIZED_BADGE_LOG as f32 / phys as f32;
    let aa = (0.75 * inv_s).max(0.35);

    let (bg_rgb, bg_a, border_rgb, border_a, glyph_rgb, glyph_a) = if dark {
        (
            [11.0 / 255.0, 18.0 / 255.0, 34.0 / 255.0],
            0.84_f32,
            [1.0_f32, 1.0, 1.0],
            0.28_f32,
            [248.0 / 255.0, 250.0 / 255.0, 252.0 / 255.0],
            0.96_f32,
        )
    } else {
        (
            [248.0 / 255.0, 250.0 / 255.0, 252.0 / 255.0],
            0.90_f32,
            [15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0],
            0.20_f32,
            [15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0],
            0.92_f32,
        )
    };

    for py in 0..phys {
        let y = (py as f32 + 0.5) * inv_s;
        for px in 0..phys {
            let x = (px as f32 + 0.5) * inv_s;
            let mut out = [0u8; 4];

            // Frosted rounded-square pill (22x22 inside 24x24 with 1px AA margin, radius 7px).
            let d_box = sd_rounded_box_2d(x - 12.0, y - 12.0, 10.8, 10.8, 6.8);
            let fill_mask = 1.0 - smoothstep_f32(-aa, aa, d_box);
            if fill_mask > 0.001 {
                blend_premul_over(&mut out, [bg_rgb[0], bg_rgb[1], bg_rgb[2], bg_a * fill_mask]);
                // Crisp 1px inner glass highlight border.
                let border_mask =
                    (1.0 - smoothstep_f32(-aa, aa, (d_box + 0.6).abs() - 0.55)) * fill_mask;
                if border_mask > 0.001 {
                    blend_premul_over(
                        &mut out,
                        [border_rgb[0], border_rgb[1], border_rgb[2], border_a * border_mask],
                    );
                }
            }

            // Minimize-to-dock glyph: dock bar at bottom + small downward arrow pointing to it.
            let d_bar = sd_segment_2d(x, y, 6.8, 16.6, 17.2, 16.6) - 0.95;
            let d_shaft = sd_segment_2d(x, y, 12.0, 6.4, 12.0, 12.4) - 0.88;
            let d_left = sd_segment_2d(x, y, 8.9, 9.9, 12.0, 12.9) - 0.88;
            let d_right = sd_segment_2d(x, y, 15.1, 9.9, 12.0, 12.9) - 0.88;
            let d_glyph = d_bar.min(d_shaft).min(d_left).min(d_right);
            let glyph_mask = 1.0 - smoothstep_f32(-aa, aa, d_glyph);
            if glyph_mask > 0.001 {
                blend_premul_over(
                    &mut out,
                    [glyph_rgb[0], glyph_rgb[1], glyph_rgb[2], glyph_a * glyph_mask],
                );
            }

            let idx = ((py * phys + px) * 4) as usize;
            rgba[idx..idx + 4].copy_from_slice(&out);
        }
    }
    (phys, phys, rgba)
}

fn find_app_icon_png(app_id: &str, icon_override: Option<&str>) -> Option<std::path::PathBuf> {
    if let Some(p) = icon_override {
        let path = std::path::PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    let trimmed = app_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let tail = lower.rsplit('.').next().unwrap_or(&lower);
    let mut names: Vec<&str> = vec![trimmed, &lower];
    if tail != lower && !tail.is_empty() {
        names.push(tail);
    }
    const DIRS: [&str; 6] = [
        "/usr/share/icons/hicolor/128x128/apps",
        "/usr/share/icons/hicolor/256x256/apps",
        "/usr/share/icons/hicolor/64x64/apps",
        "/usr/share/icons/hicolor/48x48/apps",
        "/usr/share/pixmaps",
        "/var/lib/flatpak/exports/share/icons/hicolor/128x128/apps",
    ];
    for name in names {
        for dir in DIRS {
            let p = std::path::Path::new(dir).join(format!("{name}.png"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn placeholder_palette_for_app(app_id: &str) -> ([f32; 3], [f32; 3]) {
    const PALETTE: [(u32, u32); 8] = [
        (0x6366F1, 0x4F46E5),
        (0x38BDF8, 0x2563EB),
        (0x34D399, 0x059669),
        (0xF59E0B, 0xD97706),
        (0xF472B6, 0xDB2777),
        (0xA78BFA, 0x7C3AED),
        (0x22D3EE, 0x0891B2),
        (0xFB7185, 0xE11D48),
    ];
    let mut hash = 2166136261u32;
    for b in app_id.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16777619);
    }
    let (a, b) = PALETTE[(hash as usize) % PALETTE.len()];
    let rgb = |hex: u32| {
        [
            ((hex >> 16) & 0xFF) as f32 / 255.0,
            ((hex >> 8) & 0xFF) as f32 / 255.0,
            (hex & 0xFF) as f32 / 255.0,
        ]
    };
    (rgb(a), rgb(b))
}

/// Rasterizes a frosted-glass fallback card (glass plaque + top titlebar with title + centered
/// app icon) for a minimized window in Overview when no frame buffer or snapshot is available.
#[allow(clippy::too_many_arguments)]
pub fn rasterize_glass_placeholder_rgba(
    app_id: &str,
    title: &str,
    dark: bool,
    accent_rgb: [u8; 3],
    icon_override: Option<&str>,
    phys_w: i32,
    phys_h: i32,
    scale: f64,
    has_mica_underlay: bool,
) -> Vec<u8> {
    let w = phys_w.max(1);
    let h = phys_h.max(1);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let wf = w as f32;
    let hf = h as f32;
    let s = scale.clamp(1.0, 3.0) as f32;
    let radius = (WINDOW_CORNER_RADIUS * s).min(wf.min(hf) * 0.25);

    let (base_top, base_bot, base_a, border_rgb, border_a) = if dark {
        (
            [22.0 / 255.0, 32.0 / 255.0, 56.0 / 255.0],
            [12.0 / 255.0, 18.0 / 255.0, 34.0 / 255.0],
            if has_mica_underlay { 0.72_f32 } else { 0.88_f32 },
            [1.0_f32, 1.0, 1.0],
            0.22_f32,
        )
    } else {
        (
            [248.0 / 255.0, 250.0 / 255.0, 1.0],
            [232.0 / 255.0, 238.0 / 255.0, 248.0 / 255.0],
            if has_mica_underlay { 0.78_f32 } else { 0.92_f32 },
            [15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0],
            0.16_f32,
        )
    };

    // 1. Rounded frosted-glass plaque with subtle vertical sheen and 1 px rim.
    for py in 0..h {
        let yf = py as f32 + 0.5;
        let t = (yf / hf).clamp(0.0, 1.0);
        let bg = [
            base_top[0] + (base_bot[0] - base_top[0]) * t,
            base_top[1] + (base_bot[1] - base_top[1]) * t,
            base_top[2] + (base_bot[2] - base_top[2]) * t,
        ];
        for px in 0..w {
            let xf = px as f32 + 0.5;
            let d = sd_rounded_box_2d(xf - wf * 0.5, yf - hf * 0.5, wf * 0.5 - 0.5, hf * 0.5 - 0.5, radius);
            let mask = 1.0 - smoothstep_f32(-0.75, 0.75, d);
            if mask <= 0.001 {
                continue;
            }
            let mut out = [0u8; 4];
            blend_premul_over(&mut out, [bg[0], bg[1], bg[2], base_a * mask]);
            let border = (1.0 - smoothstep_f32(-0.75, 0.75, (d + 0.8).abs() - 0.65)) * mask;
            if border > 0.001 {
                blend_premul_over(
                    &mut out,
                    [border_rgb[0], border_rgb[1], border_rgb[2], border_a * border],
                );
            }
            let idx = ((py * w + px) * 4) as usize;
            rgba[idx..idx + 4].copy_from_slice(&out);
        }
    }

    // 2. Top titlebar strip rendered via Slint so the card shows the localized window title.
    let display_title = if !title.trim().is_empty() {
        title
    } else if !app_id.trim().is_empty() {
        app_id
    } else {
        "Window"
    };
    let bar_log_w = ((wf / s).round() as u32).max(120);
    let bar_log_h = (HEADER_BAR_HEIGHT as u32).min(((hf / s) * 0.35).round().max(24.0) as u32);
    if let Ok((bw, bh, bar_rgba)) = favor_shell::titlebar::render_titlebar_rgba(
        &favor_shell::titlebar::TitleBarParams {
            width: bar_log_w,
            height: bar_log_h,
            scale: s,
            title: display_title,
            active: false,
            maximized: false,
            rounded: true,
            one_size: false,
            hovered: favor_shell::titlebar::TitleBarButton::None,
            pressed: favor_shell::titlebar::TitleBarButton::None,
            dark,
            accent_rgb,
        },
    ) {
        let copy_w = (bw as i32).min(w);
        let copy_h = (bh as i32).min(h);
        for py in 0..copy_h {
            for px in 0..copy_w {
                let s_idx = ((py as u32 * bw + px as u32) * 4) as usize;
                let a = f32::from(bar_rgba[s_idx + 3]) / 255.0;
                if a <= 0.002 {
                    continue;
                }
                let d_idx = ((py * w + px) * 4) as usize;
                let mut dst = [rgba[d_idx], rgba[d_idx + 1], rgba[d_idx + 2], rgba[d_idx + 3]];
                // bar_rgba is already premultiplied; unpremultiply slightly for blend_premul_over.
                let sr = (f32::from(bar_rgba[s_idx]) / 255.0 / a).clamp(0.0, 1.0);
                let sg = (f32::from(bar_rgba[s_idx + 1]) / 255.0 / a).clamp(0.0, 1.0);
                let sb = (f32::from(bar_rgba[s_idx + 2]) / 255.0 / a).clamp(0.0, 1.0);
                blend_premul_over(&mut dst, [sr, sg, sb, a * 0.90]);
                rgba[d_idx..d_idx + 4].copy_from_slice(&dst);
            }
        }
    }

    // 3. Centered app icon tile inside the lower body area.
    let body_top = (bar_log_h as f32 * s).min(hf * 0.35);
    let body_h = (hf - body_top).max(1.0);
    let tile_sz = (wf.min(body_h) * 0.42).clamp(28.0 * s, 72.0 * s);
    let cx = wf * 0.5;
    let cy = body_top + body_h * 0.5;
    let loaded_icon = find_app_icon_png(app_id, icon_override).and_then(|path| {
        let img = image::open(path).ok()?.to_rgba8();
        let target = tile_sz.round().max(16.0) as u32;
        Some(image::imageops::resize(
            &img,
            target,
            target,
            image::imageops::FilterType::Triangle,
        ))
    });

    if let Some(icon_img) = loaded_icon {
        let iw = icon_img.width() as i32;
        let ih = icon_img.height() as i32;
        let ox = (cx - iw as f32 * 0.5).round() as i32;
        let oy = (cy - ih as f32 * 0.5).round() as i32;
        for iy in 0..ih {
            let py = oy + iy;
            if py < 0 || py >= h {
                continue;
            }
            for ix in 0..iw {
                let px = ox + ix;
                if px < 0 || px >= w {
                    continue;
                }
                let p = icon_img.get_pixel(ix as u32, iy as u32);
                let a = f32::from(p[3]) / 255.0;
                if a <= 0.002 {
                    continue;
                }
                let d_idx = ((py * w + px) * 4) as usize;
                let mut dst = [rgba[d_idx], rgba[d_idx + 1], rgba[d_idx + 2], rgba[d_idx + 3]];
                blend_premul_over(
                    &mut dst,
                    [
                        f32::from(p[0]) / 255.0,
                        f32::from(p[1]) / 255.0,
                        f32::from(p[2]) / 255.0,
                        a,
                    ],
                );
                rgba[d_idx..d_idx + 4].copy_from_slice(&dst);
            }
        }
    } else {
        // Fallback: crisp FavorOS gradient squircle with a minimalist window glyph.
        let (col_a, col_b) = placeholder_palette_for_app(app_id);
        let half = tile_sz * 0.5;
        let tile_r = tile_sz * 0.26;
        let x0 = ((cx - half - 2.0).floor() as i32).max(0);
        let y0 = ((cy - half - 2.0).floor() as i32).max(0);
        let x1 = ((cx + half + 2.0).ceil() as i32).min(w);
        let y1 = ((cy + half + 2.0).ceil() as i32).min(h);
        for py in y0..y1 {
            let yf = py as f32 + 0.5;
            for px in x0..x1 {
                let xf = px as f32 + 0.5;
                let lx = xf - cx;
                let ly = yf - cy;
                let d = sd_rounded_box_2d(lx, ly, half, half, tile_r);
                let mask = 1.0 - smoothstep_f32(-0.75, 0.75, d);
                if mask <= 0.001 {
                    continue;
                }
                let g = (((lx + ly) / (tile_sz * 1.4)) + 0.5).clamp(0.0, 1.0);
                let fill = [
                    col_a[0] + (col_b[0] - col_a[0]) * g,
                    col_a[1] + (col_b[1] - col_a[1]) * g,
                    col_a[2] + (col_b[2] - col_a[2]) * g,
                    mask,
                ];
                let d_idx = ((py * w + px) * 4) as usize;
                let mut dst = [rgba[d_idx], rgba[d_idx + 1], rgba[d_idx + 2], rgba[d_idx + 3]];
                blend_premul_over(&mut dst, fill);

                // Centered crisp white window outline glyph inside the squircle.
                let gw = half * 0.52;
                let gh = half * 0.42;
                let stroke = (tile_sz * 0.045).clamp(1.2, 2.8);
                let d_win = sd_rounded_box_2d(lx, ly, gw, gh, stroke * 1.8).abs() - stroke * 0.5;
                let d_bar = sd_segment_2d(lx, ly, -gw + stroke, -gh * 0.32, gw - stroke, -gh * 0.32)
                    - stroke * 0.45;
                let g_mask = (1.0 - smoothstep_f32(-0.75, 0.75, d_win.min(d_bar))) * mask;
                if g_mask > 0.001 {
                    blend_premul_over(&mut dst, [1.0, 1.0, 1.0, 0.92 * g_mask]);
                }
                rgba[d_idx..d_idx + 4].copy_from_slice(&dst);
            }
        }
    }

    rgba
}

#[allow(clippy::too_many_arguments)]
fn push_minimized_badge_element<R>(
    out: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shader_cache: &mut ShaderCache,
    vis_rect: Rectangle<f64, Logical>,
    scale: Scale<f64>,
    dark: bool,
    alpha: f32,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.004 || vis_rect.size.w < 36.0 || vis_rect.size.h < 36.0 {
        return;
    }
    let scale_centi = (scale.x.clamp(1.0, 4.0) * 100.0).round() as u32;
    let cache_hit = shader_cache
        .overview_min_badge
        .as_ref()
        .is_some_and(|(d, sc, _)| *d == dark && *sc == scale_centi);
    if !cache_hit {
        let (pw, ph, rgba) = rasterize_minimized_badge_rgba(dark, scale.x);
        let buf = MemoryRenderBuffer::from_slice(
            &rgba,
            Fourcc::Abgr8888,
            (pw, ph),
            1,
            Transform::Normal,
            None,
        );
        shader_cache.overview_min_badge = Some((dark, scale_centi, buf));
    }
    let Some((_, _, ref buf)) = shader_cache.overview_min_badge else {
        return;
    };
    let size_scale = (vis_rect.size.w.min(vis_rect.size.h) / 96.0).clamp(0.65, 1.0);
    let badge_log = (OVERVIEW_MINIMIZED_BADGE_LOG * size_scale).round().max(14.0) as i32;
    let inset = OVERVIEW_MINIMIZED_BADGE_INSET * size_scale;
    let loc_phys = Point::from((vis_rect.loc.x + inset, vis_rect.loc.y + inset)).to_physical(scale);
    let phys_dim = (OVERVIEW_MINIMIZED_BADGE_LOG * scale.x.clamp(1.0, 4.0)).round().max(16.0);
    let src = Rectangle::from_size(Size::from((phys_dim, phys_dim)));
    if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        loc_phys,
        buf,
        Some(alpha),
        Some(src),
        Some(Size::from((badge_log, badge_log))),
        Kind::Unspecified,
    ) {
        out.push(OutputRenderElements::Memory(elem));
    }
}

/// Renders one minimized window card in Overview:
/// 1. Small "minimized" corner badge on top of the thumbnail.
/// 2. Last-frame `WindowSnapshot` if captured, else live surface if buffer present, else cached
///    minimized RGBA thumbnail, else frosted-glass placeholder card with app icon and title.
#[allow(clippy::too_many_arguments)]
fn push_minimized_overview_window<R>(
    out: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
    renderer: &mut R,
    shaders: Option<&GlesShaders>,
    shader_cache: &mut ShaderCache,
    builtin_shell: &BuiltinShell,
    wm: &WmState,
    win: &crate::wm::WmWindow,
    transform: WindowVisualTransform,
    badge_alpha: f32,
    output_geo: Rectangle<i32, Logical>,
    slide_dx: f64,
    scale: Scale<f64>,
    theme: DecorationTheme,
    glass: Option<&GlassUnderlay>,
) where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let fade = windows_fade();
    let alpha = (transform.alpha * fade).clamp(0.0, 1.0);
    let shadow_alpha = (transform.shadow_alpha * fade).clamp(0.0, 1.0);
    if alpha <= 0.004 {
        return;
    }

    let vis_x = transform.rect.loc.x - output_geo.loc.x as f64 + slide_dx;
    let vis_y = transform.rect.loc.y - output_geo.loc.y as f64;
    let vis_w = transform.rect.size.w.max(1.0);
    let vis_h = transform.rect.size.h.max(1.0);
    let vis_rect = Rectangle::new(Point::from((vis_x, vis_y)), Size::from((vis_w, vis_h)));
    if vis_x + vis_w < -64.0 || vis_x > output_geo.size.w as f64 + 64.0 {
        return;
    }

    // 1. Small "minimized" corner badge (pushed first so it renders above the thumbnail).
    push_minimized_badge_element(
        out,
        renderer,
        shader_cache,
        vis_rect,
        scale,
        theme.dark,
        badge_alpha * fade,
    );

    let corner = if transform.roundness > 1.01 { crate::tablet_nav::CARD_CORNER as f32 } else { WINDOW_CORNER_RADIUS };
    let r_log = corner.min(vis_w.min(vis_h) as f32 * 0.25);

    // 2. Priority 1: Full-resolution last-frame snapshot captured when the window minimized.
    if let Some(snap) = shader_cache.window_snapshot(win.id).cloned() {
        if push_snapshot_element(
            out,
            renderer,
            shaders,
            shader_cache,
            &snap,
            vis_rect,
            scale,
            r_log,
            alpha,
        ) {
            push_window_shadow(
                out,
                shaders,
                shader_cache,
                vis_x,
                vis_y,
                vis_w,
                vis_h,
                r_log,
                false,
                shadow_alpha,
                win.window.shadow_id(),
            );
            return;
        }
    }

    // 3. Priority 2: Live Wayland surface buffer if the client kept its last frame attached.
    let window_geo = SpaceElement::geometry(&win.window.0);
    if window_geo.size.w > 0 && window_geo.size.h > 0 {
        let mut live_elems = Vec::new();
        push_window_elements(
            &mut live_elems,
            renderer,
            shaders,
            shader_cache,
            &win.window,
            transform,
            output_geo,
            slide_dx,
            scale,
            false,
            false,
            false,
            win.window.shadow_id(),
            theme,
            WindowAnimRender::default(),
            glass,
        );
        let has_content = live_elems.iter().any(|e| {
            matches!(
                e,
                OutputRenderElements::RoundedSurface(_)
                    | OutputRenderElements::Surface(_)
                    | OutputRenderElements::Snapshot(_)
            )
        });
        if has_content {
            out.extend(live_elems);
            return;
        }
    }

    // 4. Priority 3: Cached minimized RGBA thumbnail from BuiltinShell.
    if let Some(thumb) = builtin_shell.cached_minimized_thumb(win.id) {
        if thumb.width > 0 && thumb.height > 0 && !thumb.rgba.is_empty() {
            let needs_upload = !shader_cache
                .overview_min_thumbs
                .get(&win.id)
                .is_some_and(|(w, h, len, _)| {
                    *w == thumb.width && *h == thumb.height && *len == thumb.rgba.len()
                });
            if needs_upload {
                let buf = MemoryRenderBuffer::from_slice(
                    &thumb.rgba,
                    Fourcc::Abgr8888,
                    (thumb.width as i32, thumb.height as i32),
                    1,
                    Transform::Normal,
                    None,
                );
                shader_cache.overview_min_thumbs.insert(
                    win.id,
                    (thumb.width, thumb.height, thumb.rgba.len(), buf),
                );
            }
            if let Some((_, _, _, ref buf)) = shader_cache.overview_min_thumbs.get(&win.id) {
                let src = Rectangle::from_size(Size::from((thumb.width as f64, thumb.height as f64)));
                let dst_size = Size::from((
                    vis_w.round().max(1.0) as i32,
                    vis_h.round().max(1.0) as i32,
                ));
                let loc_phys = vis_rect.loc.to_physical(scale);
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc_phys,
                    buf,
                    Some(alpha),
                    Some(src),
                    Some(dst_size),
                    Kind::Unspecified,
                ) {
                    if shaders.is_some() || shader_cache.software {
                        let r_phys = (f64::from(r_log) * scale.x) as f32;
                        let clip_phys = Rectangle::new(loc_phys, vis_rect.size.to_physical(scale));
                        out.push(OutputRenderElements::RoundedHeader(
                            RoundedSurfaceElement::new(
                                elem,
                                shaders.map(|s| s.rounded_tex.clone()),
                                clip_phys,
                                [r_phys; 4],
                            )
                            .software(shader_cache.software),
                        ));
                    } else {
                        out.push(OutputRenderElements::Memory(elem));
                    }
                    push_window_shadow(
                        out,
                        shaders,
                        shader_cache,
                        vis_x,
                        vis_y,
                        vis_w,
                        vis_h,
                        r_log,
                        false,
                        shadow_alpha,
                        win.window.shadow_id(),
                    );
                    return;
                }
            }
        }
    }

    // 5. Priority 4: Bufferless fallback — frosted glass card with app icon and window title.
    // Use a stable aspect-preserving backing size so animating from dock to cell never re-rasterizes.
    let (app_id, title) = win.window.app_id_and_title();
    let (card_w, card_h) = crate::wm::overview_window_card_size(win.frame_rect().size, true)
        .unwrap_or(crate::wm::OVERVIEW_MINIMIZED_FALLBACK_SIZE);
    let fit = (440.0_f64 / f64::from(card_w.max(1.0)))
        .min(300.0_f64 / f64::from(card_h.max(1.0)))
        .min(1.0);
    let eff_scale = scale.x.clamp(1.0, 2.0);
    let phys_w = (f64::from(card_w) * fit * eff_scale).round().clamp(160.0, 560.0) as i32;
    let phys_h = (f64::from(card_h) * fit * eff_scale).round().clamp(100.0, 400.0) as i32;
    let has_mica = glass.is_some()
        && renderer.as_gles_renderer_mut().is_some_and(|r| {
            glass.is_some_and(|g| r.context_id() == g.frame.context_id)
        });
    let key = OverviewPlaceholderKey {
        app_id: app_id.clone(),
        title: title.clone(),
        dark: theme.dark,
        accent_rgb: theme.accent_rgb,
        phys_w,
        phys_h,
    };
    let cache_ok = shader_cache
        .overview_placeholders
        .get(&win.id)
        .is_some_and(|e| e.key == key);
    if !cache_ok {
        let icon_override = wm.settings.icons.get(&app_id);
        let rgba = rasterize_glass_placeholder_rgba(
            &app_id,
            &title,
            theme.dark,
            theme.accent_rgb,
            icon_override,
            phys_w,
            phys_h,
            eff_scale,
            has_mica,
        );
        let buf = MemoryRenderBuffer::from_slice(
            &rgba,
            Fourcc::Abgr8888,
            (phys_w, phys_h),
            1,
            Transform::Normal,
            None,
        );
        shader_cache
            .overview_placeholders
            .insert(win.id, OverviewPlaceholderEntry { key, buffer: buf });
    }
    if let Some(entry) = shader_cache.overview_placeholders.get(&win.id) {
        let src = Rectangle::from_size(Size::from((phys_w as f64, phys_h as f64)));
        let dst_size = Size::from((
            vis_w.round().max(1.0) as i32,
            vis_h.round().max(1.0) as i32,
        ));
        if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            vis_rect.loc.to_physical(scale),
            &entry.buffer,
            Some(alpha),
            Some(src),
            Some(dst_size),
            Kind::Unspecified,
        ) {
            out.push(OutputRenderElements::Memory(elem));
        }
    }
    if let Some(g) = glass.filter(|_| has_mica) {
        let uv_rect = Rectangle::new(vis_rect.loc + g.uv_offset, vis_rect.size);
        let src = mica_src_rect(uv_rect, g.output_size, g.frame.texture.size());
        let id = shader_cache.glass_id(win.window.id());
        let hash = hash_f32s(&[
            src.loc.x as f32,
            src.loc.y as f32,
            src.size.w as f32,
            src.size.h as f32,
            r_log,
            alpha,
        ]) ^ g.frame.generation.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let commit = shader_cache.commit_for(&id, hash);
        out.push(OutputRenderElements::Mica(MicaUnderlayElement::new(
            g.frame.texture.clone(),
            g.program.clone(),
            id,
            commit,
            vis_rect,
            src,
            r_log,
            alpha,
        )));
        g.used.set(true);
    }
    push_window_shadow(
        out,
        shaders,
        shader_cache,
        vis_x,
        vis_y,
        vis_w,
        vis_h,
        r_log,
        false,
        shadow_alpha,
        win.window.shadow_id(),
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragOverlayZOrder {
    /// No shell drag overlay needs elevation above the dock.
    None,
    /// Overview app-grid drag: render transparent Overview chrome above all shell layers.
    OverviewFull,
    /// Desktop icon drag with no visible windows: render Desktop above all shell layers.
    DesktopFull,
    /// Desktop icon drag with open windows: render a dock-region crop of Desktop above the dock.
    DesktopDockCrop,
}

pub(crate) fn drag_overlay_z_order(
    overview_active_here: bool,
    overview_app_dragging: bool,
    desktop_dragging_icons: bool,
    has_visible_windows: bool,
) -> DragOverlayZOrder {
    if overview_active_here && overview_app_dragging {
        DragOverlayZOrder::OverviewFull
    } else if !overview_active_here && desktop_dragging_icons {
        if has_visible_windows {
            DragOverlayZOrder::DesktopDockCrop
        } else {
            DragOverlayZOrder::DesktopFull
        }
    } else {
        DragOverlayZOrder::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_is_laid_over_a_picture_of_a_window() {
        let mut under = vec![100, 100, 100, 255, 0, 0, 0, 0, 100, 100, 100, 255, 0, 0, 0, 0];
        let top = [255, 255, 255, 255, 64, 0, 0, 128];
        blend_over(&mut under, (2, 2), &top, (2, 1), (0, 0));
        assert_eq!(under[..8], [255, 255, 255, 255, 64, 0, 0, 128]);
        // Partly outside: only what is over the picture, and nothing breaks.
        blend_over(&mut under, (2, 2), &top, (2, 1), (-1, 1));
        assert_eq!(under[8..], [114, 50, 50, 255, 0, 0, 0, 0]);
        blend_over(&mut under, (2, 2), &top, (2, 1), (5, -9));
        assert_eq!(under[8..], [114, 50, 50, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn a_game_that_shrinks_before_it_minimizes_keeps_its_last_picture() {
        let ms = std::time::Duration::from_millis;
        let (full, small) = (Size::from((1920, 1080)), Size::from((1536, 864)));
        assert!(left_frame_fits(ms(200), full, small, true));
        assert!(left_frame_fits(ms(200), full, full, true), "the size may change later than the picture");
        assert!(left_frame_fits(ms(200), full, small, false));
        assert!(!left_frame_fits(ms(200), full, full, false), "an ordinary window is pictured as it is");
        assert!(!left_frame_fits(ms(3500), full, small, true), "an old frame is of no use");
    }

    #[test]
    fn drag_overlay_z_order_elevates_dragged_icon_above_dock_and_shell_layers() {
        assert_eq!(
            drag_overlay_z_order(false, false, false, false),
            DragOverlayZOrder::None
        );
        assert_eq!(
            drag_overlay_z_order(true, false, false, true),
            DragOverlayZOrder::None
        );
        assert_eq!(
            drag_overlay_z_order(true, true, false, true),
            DragOverlayZOrder::OverviewFull
        );
        assert_eq!(
            drag_overlay_z_order(false, false, true, false),
            DragOverlayZOrder::DesktopFull
        );
        assert_eq!(
            drag_overlay_z_order(false, false, true, true),
            DragOverlayZOrder::DesktopDockCrop
        );
        // Overview drag takes priority over any stale desktop flag when Overview is active.
        assert_eq!(
            drag_overlay_z_order(true, true, true, false),
            DragOverlayZOrder::OverviewFull
        );
    }

    #[test]
    fn frag_to_phys_roundtrips_normal_and_flipped180() {
        let (w, h) = (1920.0_f32, 1080.0_f32);
        // Transform::Normal projection in Smithay GLES: col0=(2/w,0,0), col1=(0,2/h,0), col2=(-1,-1,1)
        let proj_normal = [2.0 / w, 0.0, 0.0, 0.0, 2.0 / h, 0.0, -1.0, -1.0, 1.0];
        let (m, off) = frag_to_phys_transform(&proj_normal);
        let px = m[0] * 123.5 + m[1] * 456.5 + off[0];
        let py = m[2] * 123.5 + m[3] * 456.5 + off[1];
        assert!((px - 123.5).abs() < 1e-3);
        assert!((py - 456.5).abs() < 1e-3);

        // Transform::Flipped180 projection in Smithay GLES (winit): col1=(0,-2/h,0), col2=(-1,+1,1)
        let proj_flip = [2.0 / w, 0.0, 0.0, 0.0, -2.0 / h, 0.0, -1.0, 1.0, 1.0];
        let (m, off) = frag_to_phys_transform(&proj_flip);
        // For physical point (123.5, 456.5), gl_FragCoord.y = h - 456.5.
        let fx = 123.5;
        let fy = h - 456.5;
        let px = m[0] * fx + m[1] * fy + off[0];
        let py = m[2] * fx + m[3] * fy + off[1];
        assert!((px - 123.5).abs() < 1e-3);
        assert!((py - 456.5).abs() < 1e-3);
    }

    #[test]
    fn overview_minimized_transform_animates_from_dock_and_dims_to_75_percent() {
        let normal = Rectangle::new(Point::from((100.0, 80.0)), Size::from((800.0, 500.0)));
        let dock = Rectangle::new(Point::from((618.0, 740.0)), Size::from((44.0, 44.0)));
        let target = Rectangle::new(Point::from((240.0, 260.0)), Size::from((400.0, 250.0)));

        // At progress = 0.0: minimized window starts centered on the dock icon and fully transparent.
        let t0 = overview_window_transform(normal, dock, Some(target), true, 0.0, 1.0);
        let dock_cx = dock.loc.x + dock.size.w * 0.5;
        let dock_cy = dock.loc.y + dock.size.h * 0.5;
        let t0_cx = t0.rect.loc.x + t0.rect.size.w * 0.5;
        let t0_cy = t0.rect.loc.y + t0.rect.size.h * 0.5;
        assert!((t0_cx - dock_cx).abs() < 1e-3);
        assert!((t0_cy - dock_cy).abs() < 1e-3);
        assert!(t0.rect.size.w <= dock.size.w + 1.0);
        assert_eq!(t0.alpha, 0.0);

        // Mid-transition: moving smoothly toward the overview cell and fading in.
        let t_mid = overview_window_transform(normal, dock, Some(target), true, 0.5, 1.0);
        assert!(t_mid.rect.loc.y < t0.rect.loc.y && t_mid.rect.loc.y > target.loc.y);
        assert!((t_mid.alpha - OVERVIEW_MINIMIZED_ALPHA).abs() < 1e-4);

        // Fully open (progress = 1.0): exact target cell at ~0.75 opacity.
        let t1 = overview_window_transform(normal, dock, Some(target), true, 1.0, 1.0);
        assert!((t1.rect.loc.x - target.loc.x).abs() < 1e-3);
        assert!((t1.rect.loc.y - target.loc.y).abs() < 1e-3);
        assert!((t1.rect.size.w - target.size.w).abs() < 1e-3);
        assert!((t1.rect.size.h - target.size.h).abs() < 1e-3);
        assert!((t1.alpha - 0.75).abs() < 1e-4);

        // Normal (non-minimized) window interpolates from desktop rect at full 1.0 opacity.
        let n0 = overview_window_transform(normal, dock, Some(target), false, 0.0, 1.0);
        assert!((n0.rect.loc.x - normal.loc.x).abs() < 1e-3);
        assert!((n0.alpha - 1.0).abs() < 1e-4);
        let n1 = overview_window_transform(normal, dock, Some(target), false, 1.0, 1.0);
        assert!((n1.rect.loc.x - target.loc.x).abs() < 1e-3);
        assert!((n1.alpha - 1.0).abs() < 1e-4);

        // Corner badge fades in smoothly and stays hidden at progress = 0.
        assert_eq!(overview_minimized_badge_alpha(0.0, 1.0), 0.0);
        assert!(overview_minimized_badge_alpha(0.6, 1.0) > 0.4);
        assert!((overview_minimized_badge_alpha(1.0, 1.0) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn minimized_badge_and_glass_placeholder_rasterize_cleanly() {
        for dark in [true, false] {
            let (w, h, rgba) = rasterize_minimized_badge_rgba(dark, 1.5);
            assert_eq!(w, 36);
            assert_eq!(h, 36);
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            // Corner pixel is outside the rounded pill -> transparent.
            assert_eq!(rgba[3], 0);
            // Interior pixels are visible.
            let visible = rgba.chunks_exact(4).filter(|px| px[3] > 128).count();
            assert!(visible > 400, "expected visible badge pixels, got {visible}");
        }

        let card = rasterize_glass_placeholder_rgba(
            "favor-terminal",
            "Terminal",
            true,
            [0x38, 0xBD, 0xF8],
            None,
            320,
            200,
            1.0,
            false,
        );
        assert_eq!(card.len(), 320 * 200 * 4);
        let visible = card.chunks_exact(4).filter(|px| px[3] > 128).count();
        assert!(visible > 40_000, "expected filled glass placeholder card, got {visible}");
    }
}
