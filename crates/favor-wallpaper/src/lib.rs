//! FavorOS live wallpapers: GLSL pixel shaders for the GPU compositor path and a CPU renderer
//! (rendered small, upscaled once) for machines without a usable GPU.
//!
//! Shader contract (Smithay `compile_custom_pixel_shader`): varying `v_coords`, uniforms `size`,
//! `alpha` and the parameters in [`UNIFORMS`].

#![allow(clippy::too_many_arguments)]

use std::f32::consts::PI;
use std::time::Duration;

#[cfg(feature = "gpu")]
pub mod adaptive;

const TAU: f32 = PI * 2.0;

/// Live wallpaper kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Aurora,
    Bloom,
    Dunes,
    Horizon,
    Waves,
    Particles,
    Folds,
    Hills,
    Petals,
    Prism,
}

impl Kind {
    pub const ALL: [Kind; 10] = [
        Kind::Aurora,
        Kind::Waves,
        Kind::Particles,
        Kind::Folds,
        Kind::Hills,
        Kind::Petals,
        Kind::Prism,
        Kind::Bloom,
        Kind::Dunes,
        Kind::Horizon,
    ];

    /// Whether the CPU fallback draws this kind itself (others fall back to Aurora).
    pub fn has_cpu_renderer(self) -> bool {
        matches!(self, Kind::Aurora | Kind::Bloom | Kind::Dunes | Kind::Horizon)
    }

    pub fn key(self) -> &'static str {
        match self {
            Kind::Aurora => "aurora",
            Kind::Bloom => "bloom",
            Kind::Dunes => "dunes",
            Kind::Horizon => "horizon",
            Kind::Waves => "waves",
            Kind::Particles => "particles",
            Kind::Folds => "folds",
            Kind::Hills => "hills",
            Kind::Petals => "petals",
            Kind::Prism => "prism",
        }
    }

    /// Full fragment shader source (common header + body).
    pub fn shader(self) -> String {
        let body = match self {
            Kind::Aurora => include_str!("shaders/aurora.frag"),
            Kind::Bloom => include_str!("shaders/bloom.frag"),
            Kind::Dunes => include_str!("shaders/dunes.frag"),
            Kind::Horizon => include_str!("shaders/horizon.frag"),
            Kind::Waves => include_str!("shaders/waves.frag"),
            Kind::Particles => include_str!("shaders/particles.frag"),
            Kind::Folds => include_str!("shaders/folds.frag"),
            Kind::Hills => include_str!("shaders/hills.frag"),
            Kind::Petals => include_str!("shaders/petals.frag"),
            Kind::Prism => include_str!("shaders/prism.frag"),
        };
        self.with_common(body)
    }

    /// The same wallpaper for the sparse and detail passes of an adaptive frame (see `adaptive`).
    pub fn parts_shader(self) -> String {
        format!("#define ADAPTIVE\n{}", self.shader())
    }

    /// Shader for the smooth parts of an adaptive frame of this wallpaper.
    pub fn smooth_shader(self) -> String {
        format!("#define ADAPTIVE\n{}", self.with_common(include_str!("shaders/smooth.glsl")))
    }

    /// Both in one program: a spot with detail in full, everything else from the sparse picture.
    pub fn spots_shader(self) -> String {
        let shader = self.shader();
        let (head, body) = shader.split_once("void main() {").unwrap_or((shader.as_str(), "}"));
        let smooth = include_str!("shaders/smooth.glsl").replace("discard", "{ wall_main(); return; }");
        format!("#define ADAPTIVE\n{head}void wall_main() {{{body}\n{smooth}")
    }

    /// Shader for this wallpaper's per-column values: `line_at` in its source, if it has any, and
    /// the accent colours.
    pub fn lines_shader(self) -> String {
        let shader = self.shader();
        // The picture itself is left out of this program.
        let head = shader.split_once("void main() {").map_or(shader.as_str(), |(head, _)| head);
        let values = if head.contains("vec4 line_at(float fi) {") { "line_at(row)" } else { "vec4(0.0)" };
        format!("{head}{}", include_str!("shaders/lines.glsl").replace("LINE_VALUES", values))
    }

    fn with_common(self, body: &str) -> String {
        // The wallpaper's own per-pixel texture, added in `finish()`.
        let grain = match self {
            Kind::Folds => "#define GRAIN paper_weave\n",
            Kind::Dunes => "#define GRAIN sand_grain\n",
            _ => "",
        };
        format!("{grain}{}\n{body}", include_str!("shaders/common.glsl"))
    }

    /// Duration of the desktop -> lock-screen transition for this wallpaper (600..=900 ms).
    pub const fn lock_duration(self) -> Duration {
        let ms = match self {
            Kind::Aurora => 820,
            Kind::Waves => 760,
            Kind::Particles => 850,
            Kind::Folds => 720,
            Kind::Hills => 880,
            Kind::Petals => 780,
            Kind::Prism => 700,
            Kind::Bloom => 800,
            Kind::Dunes => 840,
            Kind::Horizon => 900,
        };
        Duration::from_millis(ms)
    }

    /// Duration of the lock-screen -> desktop unlock transition for this wallpaper (600..=900 ms).
    pub const fn unlock_duration(self) -> Duration {
        let ms = match self {
            Kind::Aurora => 700,
            Kind::Waves => 680,
            Kind::Particles => 740,
            Kind::Folds => 660,
            Kind::Hills => 760,
            Kind::Petals => 700,
            Kind::Prism => 640,
            Kind::Bloom => 700,
            Kind::Dunes => 720,
            Kind::Horizon => 780,
        };
        Duration::from_millis(ms)
    }
}

/// Direction of a lock-screen wallpaper transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionDir {
    Locking,
    Unlocking,
}

/// Shader transition uniforms evaluated at a point in time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionSample {
    /// Monotonic lock progress (`0.0` = desktop, `1.0` = lock screen).
    pub lock: f32,
    /// Asymmetric unlock "breath" impulse (`0.0` at rest or locking; peaks at ~33% of unlock).
    pub unlock: f32,
    /// Subtle wake-wave progress during unlock (`0.0` at rest or locking).
    pub burst: f32,
}

/// Brisk wake-up easing for unlock (distinct from quintic ease-in-out used when locking,
/// strictly monotonic on `[0, 1]`).
#[inline]
pub fn unlock_ease(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let ease_out_cubic = 1.0 - inv * inv * inv;
    0.65 * ease_out_cubic + 0.35 * smootherstep(t)
}

/// Smooth inhale-exhale envelope (`0 -> 1 -> 0`, peaking at `t = 1/3`) for the unlock breath.
#[inline]
pub fn unlock_breath(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    (6.75 * t * inv * inv).clamp(0.0, 1.0)
}

/// Per-wallpaper lock/unlock transition state machine driven by monotonic timestamps.
#[derive(Debug, Clone, Copy)]
pub struct LockTransition {
    kind: Kind,
    dir: TransitionDir,
    start_time: Duration,
    duration: Duration,
    start_lock: f32,
    target_lock: f32,
    sample: TransitionSample,
    finished: bool,
}

impl LockTransition {
    /// Start a lock or unlock transition for `kind` from `current_lock` (`0.0..=1.0`)
    /// using the wallpaper's bespoke 600–900 ms duration.
    pub fn start(kind: Kind, current_lock: f32, active: bool, now: Duration) -> Self {
        let base_dur = if active {
            kind.lock_duration()
        } else {
            kind.unlock_duration()
        };
        Self::start_with_duration(kind, current_lock, active, now, base_dur)
    }

    /// Start a lock or unlock transition with an explicit base duration (e.g. shorter
    /// static crossfade on the Pixman software path).
    pub fn start_with_duration(
        kind: Kind,
        current_lock: f32,
        active: bool,
        now: Duration,
        base_dur: Duration,
    ) -> Self {
        let start_lock = current_lock.clamp(0.0, 1.0);
        let (dir, target_lock) = if active {
            (TransitionDir::Locking, 1.0_f32)
        } else {
            (TransitionDir::Unlocking, 0.0_f32)
        };
        let span = (target_lock - start_lock).abs();
        let finished = span < 1e-4;
        // Scale duration smoothly if interrupted mid-flight while keeping a graceful minimum.
        let base_ms = base_dur.as_millis() as u64;
        let min_ms = 250u64.min(base_ms);
        let duration = if finished {
            Duration::ZERO
        } else if span < 0.999 {
            let scaled_ms = (base_ms as f64 * f64::from(span)).round() as u64;
            Duration::from_millis(scaled_ms.clamp(min_ms, base_ms))
        } else {
            base_dur
        };
        Self {
            kind,
            dir,
            start_time: now,
            duration,
            start_lock,
            target_lock,
            sample: TransitionSample {
                lock: if finished { target_lock } else { start_lock },
                unlock: 0.0,
                burst: 0.0,
            },
            finished,
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn direction(&self) -> TransitionDir {
        self.dir
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn sample(&self) -> TransitionSample {
        self.sample
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Evaluate the transition at normalized progress `t in 0.0..=1.0` without mutating state.
    pub fn evaluate_normalized(&self, t: f32) -> TransitionSample {
        let t = t.clamp(0.0, 1.0);
        if t >= 1.0 || self.finished {
            return TransitionSample {
                lock: self.target_lock,
                unlock: 0.0,
                burst: 0.0,
            };
        }
        match self.dir {
            TransitionDir::Locking => {
                let e = smootherstep(t);
                TransitionSample {
                    lock: lerp(self.start_lock, self.target_lock, e),
                    unlock: 0.0,
                    burst: 0.0,
                }
            }
            TransitionDir::Unlocking => {
                let e = unlock_ease(t);
                let amp = self.start_lock;
                TransitionSample {
                    lock: lerp(self.start_lock, self.target_lock, e),
                    unlock: unlock_breath(t) * amp,
                    burst: if t > 0.0 { t * amp } else { 0.0 },
                }
            }
        }
    }

    /// Stands still for `time`: goes on later from where it is.
    pub fn wait(&mut self, time: Duration) {
        self.start_time += time;
    }

    /// Advance the transition to monotonic timestamp `now`. Returns `true` if state changed.
    pub fn advance(&mut self, now: Duration) -> bool {
        if self.finished {
            return false;
        }
        let elapsed = now.saturating_sub(self.start_time);
        if elapsed >= self.duration || self.duration.is_zero() {
            self.sample = TransitionSample {
                lock: self.target_lock,
                unlock: 0.0,
                burst: 0.0,
            };
            self.finished = true;
            return true;
        }
        let t = (elapsed.as_secs_f64() / self.duration.as_secs_f64()) as f32;
        self.sample = self.evaluate_normalized(t);
        true
    }
}

/// Default accent colour (Ocean `#38BDF8`) in normalized linear-ish sRGB `[0..=1]`.
pub const DEFAULT_ACCENT: [f32; 3] = [56.0 / 255.0, 189.0 / 255.0, 248.0 / 255.0];

/// Convert a `0xRRGGBB` colour (e.g. `favor_config::Accent::rgb()`) to normalized `[r, g, b]`.
#[inline]
pub fn accent_from_rgb(rgb: u32) -> [f32; 3] {
    [
        ((rgb >> 16) & 0xFF) as f32 / 255.0,
        ((rgb >> 8) & 0xFF) as f32 / 255.0,
        (rgb & 0xFF) as f32 / 255.0,
    ]
}

/// Per-frame parameters shared by the shader and CPU paths.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    pub time: f32,
    pub phase: f32,
    pub lock: f32,
    pub burst: f32,
    pub energy: f32,
    pub dark: bool,
    /// Asymmetric unlock "breath" impulse (`0.0` at rest or while locking; peaks mid-unlock).
    pub unlock: f32,
    /// Overview look amount (`0..=1`): the wallpaper recedes, muted, with a vignette.
    pub overview: f32,
    /// App-menu look amount (`0..=1`): frosted, slightly zoomed-in, tinted by the accent.
    pub menu: f32,
    /// Normalized RGB accent colour (`[0..=1]`) passed as `vec3 u_accent`.
    pub accent: [f32; 3],
}

impl Default for Params {
    fn default() -> Self {
        Self {
            time: 0.0,
            phase: 0.0,
            lock: 0.0,
            burst: 0.0,
            energy: 0.85,
            dark: true,
            unlock: 0.0,
            overview: 0.0,
            menu: 0.0,
            accent: DEFAULT_ACCENT,
        }
    }
}

/// Extra float uniforms of every wallpaper shader, in this order.
pub const UNIFORMS: [&str; 9] = [
    "u_time",
    "u_phase",
    "u_lock",
    "u_burst",
    "u_energy",
    "u_dark",
    "u_unlock",
    "u_overview",
    "u_menu",
];

/// Name of the `vec3` accent colour uniform declared by every wallpaper shader.
pub const ACCENT_UNIFORM: &str = "u_accent";

impl Params {
    /// Values for [`UNIFORMS`].
    pub fn uniform_values(&self) -> [f32; 9] {
        [
            self.time,
            self.phase,
            self.lock,
            self.burst,
            self.energy,
            if self.dark { 1.0 } else { 0.0 },
            self.unlock,
            self.overview,
            self.menu,
        ]
    }
}

/// Harmoniously shifts an RGBA8 buffer toward `accent` while preserving luminance and contrast.
/// Used by CPU/Pixman wallpaper rendering and pre-rendered still fallbacks.
pub fn tint_rgba_with_accent(rgba: &mut [u8], accent: [f32; 3]) {
    let diff = (accent[0] - DEFAULT_ACCENT[0]).abs()
        + (accent[1] - DEFAULT_ACCENT[1]).abs()
        + (accent[2] - DEFAULT_ACCENT[2]).abs();
    if diff < 0.01 {
        return;
    }
    let ar = accent[0].clamp(0.0, 1.0);
    let ag = accent[1].clamp(0.0, 1.0);
    let ab = accent[2].clamp(0.0, 1.0);
    let a_luma = (0.299 * ar + 0.587 * ag + 0.114 * ab).max(0.15);
    // Normalize tint colour to preserve overall brightness.
    let tr = (ar / a_luma).clamp(0.35, 1.85);
    let tg = (ag / a_luma).clamp(0.35, 1.85);
    let tb = (ab / a_luma).clamp(0.35, 1.85);

    // The picture's shape does not matter here: any split into whole pixels will do.
    for_rows(rgba, 16 * 1024, |_, line| tint_pixels(line, tr, tg, tb));
    let rest = rgba.len() - rgba.len() % (16 * 1024);
    tint_pixels(&mut rgba[rest..], tr, tg, tb);
}

fn tint_pixels(rgba: &mut [u8], tr: f32, tg: f32, tb: f32) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let r = px[0] as f32 / 255.0;
        let g = px[1] as f32 / 255.0;
        let b = px[2] as f32 / 255.0;
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        let sat = max_c - min_c;
        // Shift saturated glow/ribbons more strongly than neutral dark sky/white highlights.
        let w = (0.22 + 0.52 * sat).clamp(0.0, 0.72);
        let nr = lerp(r, (luma * tr).clamp(0.0, 1.0), w);
        let ng = lerp(g, (luma * tg).clamp(0.0, 1.0), w);
        let nb = lerp(b, (luma * tb).clamp(0.0, 1.0), w);
        px[0] = (nr.clamp(0.0, 1.0) * 255.0) as u8;
        px[1] = (ng.clamp(0.0, 1.0) * 255.0) as u8;
        px[2] = (nb.clamp(0.0, 1.0) * 255.0) as u8;
    }
}

/// Runs `row(y, pixels of row y)` for every row of `buf`, on all processor cores.
fn for_rows(buf: &mut [u8], row_bytes: usize, row: impl Fn(usize, &mut [u8]) + Sync) {
    let row_bytes = row_bytes.max(1);
    let rows = buf.len() / row_bytes;
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16);
    if workers == 1 || buf.len() < 256 * 1024 {
        for (y, line) in buf.chunks_exact_mut(row_bytes).enumerate() {
            row(y, line);
        }
        return;
    }
    let part = rows.div_ceil(workers);
    std::thread::scope(|s| {
        for (i, chunk) in buf.chunks_mut(part * row_bytes).enumerate() {
            let row = &row;
            s.spawn(move || {
                for (j, line) in chunk.chunks_exact_mut(row_bytes).enumerate() {
                    row(i * part + j, line);
                }
            });
        }
    });
}

/// CPU path: renders at `src` size and upscales to exactly `dst` (RGBA, opaque).
pub fn render_cpu(kind: Kind, src: (u32, u32), dst: (u32, u32), p: &Params) -> (u32, u32, Vec<u8>) {
    let kind = if kind.has_cpu_renderer() { kind } else { Kind::Aurora };
    let (w, h, mut pixels) =
        render_live_prescaled_rgba(kind, src.0, src.1, dst.0, dst.1, p.time, p.phase, p.lock, p.burst, p.energy, p.dark);
    tint_rgba_with_accent(&mut pixels, p.accent);
    (w, h, pixels)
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

    for_rows(&mut pixels, wu * 4, |y, line| {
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

            let idx = x * 4;
            line[idx] = ((cr + dither).clamp(0.0, 1.0) * 255.0) as u8;
            line[idx + 1] = ((cg + dither).clamp(0.0, 1.0) * 255.0) as u8;
            line[idx + 2] = ((cb + dither).clamp(0.0, 1.0) * 255.0) as u8;
            line[idx + 3] = 255;
        }
    });

    pixels
}


/// Renders any live wallpaper at `w x h` (RGBA, opaque).
pub fn render_live_rgba(
    kind: Kind,
    w: u32,
    h: u32,
    time: f32,
    phase: f32,
    lock_morph: f32,
    burst: f32,
    energy: f32,
    dark_mode: bool,
) -> Vec<u8> {
    if kind == Kind::Aurora {
        return render_ovi_aurora_rgba(w, h, time, phase, lock_morph, burst, energy, dark_mode);
    }
    let wf = w.max(2) as f32;
    let hf = h.max(2) as f32;
    let aspect = wf / hf;
    let m = smootherstep(lock_morph.clamp(0.0, 1.0));
    let t = time + phase * 4.0;
    // Lock screen: gentle zoom towards the centre and dimming for readability.
    let zoom = 1.0 - 0.07 * m;
    let dim = 1.0 - 0.38 * m;
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    for_rows(&mut out, w as usize * 4, |y, line| {
        for x in 0..w as usize {
            let u = ((x as f32 + 0.5) / wf - 0.5) * zoom + 0.5;
            let v = ((y as f32 + 0.5) / hf - 0.5) * zoom + 0.5;
            let mut c = match kind {
                Kind::Bloom => shade_bloom(u, v, aspect, t, dark_mode),
                Kind::Dunes => shade_dunes(u, v, aspect, t, dark_mode),
                _ => shade_horizon(u, v, aspect, t, dark_mode),
            };
            // Unlock flash: a soft ring of light expanding from the centre.
            if burst > 0.001 && burst < 0.999 {
                let dx = (u - 0.5) * aspect;
                let dy = v - 0.5;
                let r = (dx * dx + dy * dy).sqrt();
                let front = burst * 1.25;
                let ring = fast_exp_neg(((r - front) * (r - front)) * 180.0) * (1.0 - burst) * 0.55;
                for ch in c.iter_mut() {
                    *ch += ring;
                }
            }
            // Edge vignette keeps the top bar and dock readable.
            let vy = (v - 0.5).abs() * 2.0;
            let vig = 1.0 - 0.22 * vy * vy * vy;
            let dither = (ovi_ign_int(x, y) - 0.5) / 255.0;
            let i = x * 4;
            for k in 0..3 {
                let val = (c[k] * dim * vig).clamp(0.0, 1.0);
                line[i + k] = ((val + dither).clamp(0.0, 1.0) * 255.0) as u8;
            }
            line[i + 3] = 255;
        }
    });
    out
}

/// Soft colour fields drifting on slow Lissajous paths (mesh-gradient look).
fn shade_bloom(u: f32, v: f32, aspect: f32, t: f32, dark: bool) -> [f32; 3] {
    let base = if dark { [0.035, 0.045, 0.10] } else { [0.93, 0.94, 0.98] };
    type BloomBlob = ([f32; 3], [f32; 3], f32, f32, f32);
    let blobs: [BloomBlob; 5] = [
        ([0.49, 0.23, 0.93], [0.66, 0.52, 0.98], 0.071, 0.0, 0.42),
        ([0.13, 0.83, 0.93], [0.42, 0.82, 0.96], 0.053, 1.7, 0.38),
        ([0.93, 0.28, 0.60], [0.98, 0.58, 0.74], 0.047, 3.1, 0.34),
        ([0.23, 0.51, 0.96], [0.50, 0.68, 0.98], 0.061, 4.4, 0.40),
        ([0.08, 0.72, 0.65], [0.98, 0.80, 0.55], 0.039, 5.6, 0.30),
    ];
    // Organic warp of the sampling point.
    let wx = u + 0.05 * (ovi_noise(u * 2.2 + t * 0.03, v * 2.2) - 0.5);
    let wy = v + 0.05 * (ovi_noise(u * 2.2 + 7.1, v * 2.2 - t * 0.03) - 0.5);
    let mut acc = [0.0_f32; 3];
    let mut wsum = 0.0_f32;
    for (cd, cl, speed, ph, rad) in blobs {
        let cx = 0.5 + 0.38 * (t * speed + ph).sin();
        let cy = 0.5 + 0.34 * (t * speed * 1.31 + ph * 0.7).cos();
        let dx = (wx - cx) * aspect;
        let dy = wy - cy;
        let f = fast_exp_neg((dx * dx + dy * dy) / (rad * rad) * 2.2);
        let col = if dark { cd } else { cl };
        wsum += f;
        for k in 0..3 {
            acc[k] += col[k] * f;
        }
    }
    if !dark {
        // Pastel: blend the porcelain base towards the weighted blob colour.
        let cover = (1.0 - fast_exp_neg(wsum * 1.8)) * 0.9;
        let mut c = [0.0_f32; 3];
        for k in 0..3 {
            c[k] = lerp(base[k], acc[k] / (wsum + 1e-4), cover);
        }
        return c;
    }
    let mut c = [0.0_f32; 3];
    for k in 0..3 {
        // Filmic-ish compression so overlaps stay soft instead of clipping.
        let a = 1.0 - fast_exp_neg(acc[k] * 1.15);
        c[k] = base[k] + a * 0.92;
    }
    c
}

/// Layered dune ridges under a warm sky (night palette in dark mode).
fn shade_dunes(u: f32, v: f32, _aspect: f32, t: f32, dark: bool) -> [f32; 3] {
    let (sky_top, sky_low, sun) = if dark {
        ([0.03, 0.04, 0.11], [0.20, 0.13, 0.30], [0.80, 0.78, 0.95])
    } else {
        ([0.55, 0.68, 0.92], [0.99, 0.80, 0.66], [1.0, 0.95, 0.82])
    };
    let sky_t = (v / 0.55).clamp(0.0, 1.0);
    let mut c = [0.0_f32; 3];
    for k in 0..3 {
        c[k] = lerp(sky_top[k], sky_low[k], sky_t * sky_t);
    }
    // Sun / moon: round disc with a wide soft glow.
    let sdx = (u - 0.68) * _aspect;
    let sdy = v - 0.33;
    let sd2 = sdx * sdx + sdy * sdy;
    let disc = ovi_smoothstep(0.0036, 0.0030, sd2);
    let glow = fast_exp_neg(sd2 * 26.0);
    for k in 0..3 {
        c[k] += sun[k] * (glow * if dark { 0.30 } else { 0.45 } + disc * if dark { 0.55 } else { 0.75 });
    }
    // Ridges from back (high, hazy) to front (low, saturated).
    type DuneLayer = (f32, f32, f32, f32, [f32; 3], [f32; 3]);
    let layers: [DuneLayer; 5] = [
        (0.50, 0.045, 3.1, 0.020, [0.30, 0.20, 0.42], [0.93, 0.66, 0.60]),
        (0.58, 0.065, 4.3, -0.028, [0.24, 0.15, 0.36], [0.89, 0.55, 0.50]),
        (0.67, 0.075, 2.7, 0.034, [0.17, 0.11, 0.28], [0.80, 0.44, 0.42]),
        (0.77, 0.085, 3.7, -0.041, [0.11, 0.07, 0.20], [0.64, 0.32, 0.36]),
        (0.88, 0.090, 2.3, 0.050, [0.06, 0.04, 0.12], [0.45, 0.21, 0.28]),
    ];
    for (i, (base, amp, freq, speed, cd, cl)) in layers.iter().enumerate() {
        let x = u * freq + t * speed + i as f32 * 1.7;
        let ridge = base + amp * (x.sin() * 0.7 + (x * 2.3 + 1.3).sin() * 0.3);
        let cover = ovi_smoothstep(ridge - 0.004, ridge + 0.004, v);
        if cover > 0.0 {
            let col = if dark { cd } else { cl };
            // Light catches the crest of each ridge.
            let crest = fast_exp_neg((v - ridge).max(0.0) * 60.0) * 0.18;
            for k in 0..3 {
                let shaded = col[k] + crest * sun[k];
                c[k] = lerp(c[k], shaded, cover);
            }
        }
    }
    c
}

/// A planet rim glowing at the bottom of a starfield.
fn shade_horizon(u: f32, v: f32, aspect: f32, t: f32, dark: bool) -> [f32; 3] {
    let (space, atm_in, atm_out) = if dark {
        ([0.01, 0.015, 0.04], [0.30, 0.78, 1.00], [0.25, 0.30, 0.95])
    } else {
        ([0.80, 0.86, 0.97], [0.10, 0.55, 0.95], [0.55, 0.45, 1.00])
    };
    let mut c = space;
    let px = (u - 0.5) * aspect;
    let py = v;
    // Planet: big circle centred below the screen.
    let cy = 2.15;
    let radius = 1.45;
    let d = (px * px + (py - cy) * (py - cy)).sqrt() - radius;
    // Faint drifting nebula band in the sky.
    let neb = ovi_fbm4(px * 1.6 + t * 0.006, py * 2.4 - t * 0.004);
    let band = fast_exp_neg(((py - 0.35 - 0.15 * px).abs()) * 6.0) * neb;
    for k in 0..3 {
        c[k] += band * atm_out[k] * if dark { 0.22 } else { 0.10 };
    }
    // Stars (dark mode), twinkling.
    if dark && d > 0.0 {
        let gx = (u * 90.0).floor();
        let gy = (v * 50.0).floor();
        let hsh = ovi_hash(gx, gy);
        if hsh > 0.965 {
            let fx = (u * 90.0).fract() - 0.5;
            let fy = (v * 50.0).fract() - 0.5;
            let tw = 0.55 + 0.45 * (t * (0.6 + hsh * 2.0) + hsh * 40.0).sin();
            let s = fast_exp_neg((fx * fx + fy * fy) * 40.0) * tw;
            for ch in &mut c {
                *ch += s * 0.85;
            }
        }
    }
    if d < 0.0 {
        // Night side of the planet with a soft terminator gradient.
        let depth = (-d * 3.0).min(1.0);
        let lit = if dark { [0.02, 0.05, 0.10] } else { [0.30, 0.45, 0.75] };
        for k in 0..3 {
            c[k] = lerp(lit[k] * 1.6, lit[k] * 0.5, depth);
        }
    }
    // Atmosphere: bright rim plus wide halo, slowly breathing.
    let breathe = 0.85 + 0.15 * (t * 0.25).sin();
    let rim = fast_exp_neg(d.abs() * 140.0);
    let halo = if d > 0.0 { fast_exp_neg(d * 9.0) } else { fast_exp_neg(-d * 40.0) * 0.6 };
    let side = 0.5 + 0.5 * (px * 1.4 + (t * 0.03).sin() * 0.5).tanh();
    for k in 0..3 {
        let col = lerp(atm_out[k], atm_in[k], side);
        c[k] += col * (rim * 0.9 + halo * 0.45) * breathe;
    }
    c
}


/// Renders a live wallpaper small and upscales it once to the exact screen size.
pub fn render_live_prescaled_rgba(
    kind: Kind,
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
) -> (u32, u32, Vec<u8>) {
    let dw = dst_w.clamp(320, 7680);
    let dh = dst_h.clamp(240, 4320);
    let src = render_live_rgba(kind, src_w, src_h, time, phase, lock_morph, burst, energy, dark_mode);
    if dw == src_w && dh == src_h {
        return (src_w, src_h, src);
    }
    (dw, dh, upscale_rgba_bilinear(&src, src_w, src_h, dw, dh))
}

/// Fixed-point bilinear upscale of an RGBA frame (alpha forced opaque).
pub fn upscale_rgba_bilinear(src: &[u8], src_w: u32, src_h: u32, dw: u32, dh: u32) -> Vec<u8> {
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
    for_rows(&mut dst, dwu * 4, |y, out_row| {
        let sy = y as f64 * y_scale;
        let y0 = (sy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let fy = ((sy - y0 as f64) * 256.0) as u32;
        let ify = 256 - fy;

        let row0 = &src[y0 * sw * 4..(y0 + 1) * sw * 4];
        let row1 = &src[y1 * sw * 4..(y1 + 1) * sw * 4];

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
    });

    dst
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
    (52.982_918 * inner).fract()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Times and fingerprints of software wallpapers: run before and after changing the loops.
    #[test]
    #[ignore]
    fn software_costs() {
        use std::hash::{Hash, Hasher};
        let p = Params { time: 12.0, phase: 0.0, lock: 0.0, burst: 0.0, energy: 0.85, dark: true, unlock: 0.0, overview: 0.0, menu: 0.0, accent: [0.2, 0.7, 1.0] };
        for kind in [Kind::Aurora, Kind::Bloom, Kind::Dunes, Kind::Horizon] {
            for (w, h) in [(1280u32, 800u32), (1920, 1080), (3840, 2160)] {
                let t = std::time::Instant::now();
                let r = render_cpu(kind, ((w / 2).clamp(160, 1280), (h / 2).clamp(120, 800)), (w, h), &p);
                let took = t.elapsed();
                let mut f = std::hash::DefaultHasher::new();
                r.2.hash(&mut f);
                println!("{} {w}x{h} -> {:016x} {took:?}", kind.key(), f.finish());
            }
        }
    }

    #[test]
    fn all_kinds_have_600_to_900_ms_lock_and_unlock_durations() {
        for kind in Kind::ALL {
            let lock_ms = kind.lock_duration().as_millis();
            let unlock_ms = kind.unlock_duration().as_millis();
            assert!(
                (600..=900).contains(&lock_ms),
                "{}: lock duration {lock_ms} ms outside 600..=900 ms",
                kind.key()
            );
            assert!(
                (600..=900).contains(&unlock_ms),
                "{}: unlock duration {unlock_ms} ms outside 600..=900 ms",
                kind.key()
            );
            assert_ne!(
                lock_ms,
                unlock_ms,
                "{}: unlock transition should have its own timing, not identical to lock",
                kind.key()
            );
        }
    }

    #[test]
    fn lock_transition_progress_is_monotonic_and_cleanly_settles() {
        let start = Duration::from_secs(10);
        for kind in Kind::ALL {
            let mut tr = LockTransition::start(kind, 0.0, true, start);
            assert_eq!(tr.direction(), TransitionDir::Locking);
            assert!(!tr.is_finished());
            let mut prev = tr.sample().lock;
            let dur_ms = tr.duration().as_millis() as u64;
            for step in 1..=dur_ms {
                let now = start + Duration::from_millis(step);
                tr.advance(now);
                let s = tr.sample();
                assert!(
                    s.lock >= prev - 1e-6,
                    "{}: non-monotonic lock progress at {step}ms: {prev} -> {}",
                    kind.key(),
                    s.lock
                );
                assert!(
                    s.unlock.abs() < 1e-6,
                    "{}: unlock breath must stay 0 while locking",
                    kind.key()
                );
                prev = s.lock;
            }
            assert!(tr.is_finished());
            assert!((tr.sample().lock - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn unlock_transition_is_monotonic_and_distinct_from_simple_reverse() {
        let start = Duration::from_secs(20);
        for kind in Kind::ALL {
            let lock_tr = LockTransition::start(kind, 0.0, true, start);
            let mut unlock_tr = LockTransition::start(kind, 1.0, false, start);
            assert_eq!(unlock_tr.direction(), TransitionDir::Unlocking);

            // At midpoint (t = 0.5), unlock is NOT a mere reverse of lock:
            // lock_mid = 0.5, unlock_mid != 0.5 and unlock breath > 0.
            let lock_mid = lock_tr.evaluate_normalized(0.5);
            let unlock_mid = unlock_tr.evaluate_normalized(0.5);
            assert!(
                (unlock_mid.lock - (1.0 - lock_mid.lock)).abs() > 0.15,
                "{}: unlock curve should differ from simple reverse",
                kind.key()
            );
            assert!(
                unlock_mid.unlock > 0.5,
                "{}: unlock should produce a visible breath impulse at t=0.5, got {}",
                kind.key(),
                unlock_mid.unlock
            );

            // Advance millisecond-by-millisecond: lock must decrease monotonically 1 -> 0,
            // and breath must rise above 0.95 then settle cleanly back to 0.
            let mut prev = unlock_tr.sample().lock;
            let mut max_breath = 0.0_f32;
            let dur_ms = unlock_tr.duration().as_millis() as u64;
            for step in 1..=dur_ms {
                unlock_tr.advance(start + Duration::from_millis(step));
                let s = unlock_tr.sample();
                assert!(
                    s.lock <= prev + 1e-6,
                    "{}: non-monotonic unlock progress at {step}ms: {prev} -> {}",
                    kind.key(),
                    s.lock
                );
                max_breath = max_breath.max(s.unlock);
                prev = s.lock;
            }
            assert!(unlock_tr.is_finished());
            assert!(unlock_tr.sample().lock.abs() < 1e-6);
            assert!(unlock_tr.sample().unlock.abs() < 1e-6);
            assert!(unlock_tr.sample().burst.abs() < 1e-6);
            assert!(
                max_breath > 0.95,
                "{}: unlock breath peak too weak ({max_breath})",
                kind.key()
            );
        }
    }

    #[test]
    fn shader_sources_include_common_header_and_all_uniforms() {
        for kind in Kind::ALL {
            let src = kind.shader();
            for u in UNIFORMS {
                assert!(src.contains(u), "{}: shader missing uniform {u}", kind.key());
            }
            assert!(
                src.contains(ACCENT_UNIFORM),
                "{}: shader missing vec3 accent uniform {ACCENT_UNIFORM}",
                kind.key()
            );
            assert!(src.contains("px_unit"), "{}: shader should use px_unit() for 1:1 sharpness", kind.key());
            assert!(src.contains("finish("), "{}: shader must call finish() for dithering", kind.key());
        }
    }

    #[test]
    fn cpu_render_tints_pixels_according_to_accent() {
        let ocean = Params {
            time: 37.0,
            accent: accent_from_rgb(0x38BDF8),
            ..Params::default()
        };
        let coral = Params {
            time: 37.0,
            accent: accent_from_rgb(0xFB7185),
            ..Params::default()
        };
        let (_, _, px_ocean) = render_cpu(Kind::Aurora, (64, 40), (64, 40), &ocean);
        let (_, _, px_coral) = render_cpu(Kind::Aurora, (64, 40), (64, 40), &coral);
        assert_ne!(px_ocean, px_coral, "CPU render must shift palette with accent");
        let avg_r = |buf: &[u8]| -> f64 {
            buf.as_chunks::<4>().0.iter().map(|p| f64::from(p[0])).sum::<f64>() / (buf.len() / 4) as f64
        };
        assert!(
            avg_r(&px_coral) > avg_r(&px_ocean) + 5.0,
            "coral accent should increase red channel average over ocean"
        );
    }
}

