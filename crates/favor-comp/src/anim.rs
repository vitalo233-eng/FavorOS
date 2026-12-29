use std::time::Duration;

use smithay::utils::{Logical, Point, Rectangle, Size};
use favor_config::{DockPosition, MinimizeStyle};

/// Duration of the window close animation (240 ms, ease-out): shrink and dissolve.
pub const WINDOW_CLOSE_DURATION: Duration = Duration::from_millis(240);
/// Legacy alias kept for callers referencing the open/close duration constant.
pub const WINDOW_OPEN_CLOSE_DURATION: Duration = WINDOW_CLOSE_DURATION;
/// Duration of the opacity fade-in when opening a window (140 ms).
pub const WINDOW_OPEN_FADE_DURATION: Duration = Duration::from_millis(140);
/// A covered window coming up (short: it only says "this one came forward").
pub const WINDOW_RAISE_DURATION: Duration = Duration::from_millis(260);

/// Scale, opacity and shadow strength of a window coming up from under others at `t` (0..1):
/// a quick dip back (0.965, a little dimmer) then forward with a soft overshoot, the shadow
/// growing as it lifts.
pub fn raise_curve(t: f64) -> (f64, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let scale = if t < 0.3 {
        let k = t / 0.3;
        1.0 - 0.035 * (k * (2.0 - k))
    } else {
        let k = (t - 0.3) / 0.7;
        // ease-out-back from 0.965 to 1.0
        let c1 = 1.6;
        let c3 = c1 + 1.0;
        let e = 1.0 + c3 * (k - 1.0).powi(3) + c1 * (k - 1.0).powi(2);
        0.965 + 0.035 * e
    };
    let alpha = if t < 0.3 { 1.0 - 0.12 * (t / 0.3) } else { 0.88 + 0.12 * ((t - 0.3) / 0.7).min(1.0) };
    let shadow = (0.55 + 0.45 * t) as f32;
    (scale, alpha as f32, shadow)
}
/// Duration of the macOS-style Genie minimize/unminimize animation (460 ms).
pub const WINDOW_GENIE_DURATION: Duration = Duration::from_millis(460);
/// Duration of the fallback scale minimize/unminimize animation (360 ms).
pub const WINDOW_SCALE_MINIMIZE_DURATION: Duration = Duration::from_millis(360);
/// Duration of the old-to-new frame crossfade once the client commits its resized buffer.
pub const WINDOW_CROSSFADE_DURATION: Duration = Duration::from_millis(160);
/// Maximum time to wait for a client buffer resize before starting crossfade anyway.
pub const WINDOW_CROSSFADE_MAX_WAIT: Duration = Duration::from_millis(320);

/// Starting scale for a standard window open animation.
pub const WINDOW_OPEN_START_SCALE: f64 = 0.94;
/// Starting scale for a window launched directly from a dock icon.
pub const WINDOW_DOCK_OPEN_START_SCALE: f64 = 0.42;
/// Ending scale for the fallback scale minimize animation.
pub const WINDOW_MINIMIZE_END_SCALE: f64 = 0.16;

/// Maximum timestep fed into spring integration per frame to remain stable after hiccups.
const MAX_DT_SECS: f64 = 0.05;
/// Substep size for RK4 spring integration.
const MAX_SUBSTEP_SECS: f64 = 0.008;

/// Standard GLSL-matching cubic Hermite smoothstep in `0.0..=1.0`.
#[inline]
pub fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    if (edge1 - edge0).abs() < 1e-9 {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Easing curves for fixed-duration tweens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Easing {
    Linear,
    EaseOutCubic,
    EaseInCubic,
    EaseInOutCubic,
}

impl Easing {
    pub fn apply(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Easing::Linear => t,
            Easing::EaseOutCubic => 1.0 - (1.0 - t).powi(3),
            Easing::EaseInCubic => t * t * t,
            Easing::EaseInOutCubic => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
        }
    }
}

/// Fixed-duration time-based interpolation driven by presentation timestamps.
#[derive(Debug, Clone, Copy)]
pub struct Tween {
    start_time: Duration,
    duration: Duration,
    from: f64,
    to: f64,
    easing: Easing,
    value: f64,
    finished: bool,
}

impl Tween {
    pub fn new(start_time: Duration, duration: Duration, from: f64, to: f64, easing: Easing) -> Self {
        let finished = duration.is_zero() || (to - from).abs() < 1e-9;
        Self {
            start_time,
            duration,
            from,
            to,
            easing,
            value: if finished { to } else { from },
            finished,
        }
    }

    pub fn advance(&mut self, now: Duration) -> bool {
        if self.finished {
            return false;
        }
        let elapsed = now.saturating_sub(self.start_time);
        if elapsed >= self.duration {
            self.value = self.to;
            self.finished = true;
            return true;
        }
        let t = elapsed.as_secs_f64() / self.duration.as_secs_f64();
        let eased = self.easing.apply(t);
        self.value = self.from + (self.to - self.from) * eased;
        true
    }

    #[inline]
    pub fn value(&self) -> f64 {
        self.value
    }

    #[inline]
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

/// Physical parameters for a 1D damped harmonic oscillator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    pub stiffness: f64,
    pub damping: f64,
    pub epsilon_pos: f64,
    pub epsilon_vel: f64,
}

impl SpringParams {
    /// Critically damped spring settling in ~300 ms for workspace horizontal slide.
    pub const fn workspace() -> Self {
        Self {
            stiffness: 784.0,
            damping: 56.0,
            epsilon_pos: 0.003,
            epsilon_vel: 0.015,
        }
    }

    /// Critically damped spring for window geometry transitions (maximize, restore, snap):
    /// unhurried, settling visibly in ~350 ms (720 felt abrupt on real screens).
    pub const fn geometry() -> Self {
        Self {
            stiffness: 300.0,
            damping: 34.64,
            epsilon_pos: 0.5,
            epsilon_vel: 1.0,
        }
    }

    /// Slightly lively spring for window open (0.94 -> 1.0, settle ~215 ms, overshoot ~0.23% < 1%).
    pub const fn open() -> Self {
        Self {
            stiffness: 676.0,
            damping: 37.44,
            epsilon_pos: 0.001,
            epsilon_vel: 0.005,
        }
    }

    /// Critically damped spring for corner roundness and shadow transitions matching `geometry()`.
    pub const fn roundness() -> Self {
        Self {
            stiffness: 300.0,
            damping: 34.64,
            epsilon_pos: 0.002,
            epsilon_vel: 0.01,
        }
    }

    /// Fast critically damped spring settling in ~160 ms for UI overlays (snap preview).
    pub const fn ui() -> Self {
        Self {
            stiffness: 1200.0,
            damping: 69.28,
            epsilon_pos: 0.003,
            epsilon_vel: 0.01,
        }
    }
}

/// 1D spring integrated with RK4 for smooth, framerate-independent motion.
#[derive(Debug, Clone, Copy)]
pub struct Spring1D {
    value: f64,
    velocity: f64,
    target: f64,
    params: SpringParams,
    settled: bool,
}

impl Spring1D {
    /// Another spring from now on; the speed stays.
    pub fn set_params(&mut self, params: SpringParams) {
        self.params = params;
    }

    pub fn new(initial: f64, target: f64, params: SpringParams) -> Self {
        let settled = (target - initial).abs() <= params.epsilon_pos;
        Self {
            value: if settled { target } else { initial },
            velocity: 0.0,
            target,
            params,
            settled,
        }
    }

    pub fn settled(value: f64, params: SpringParams) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
            params,
            settled: true,
        }
    }

    pub fn set_target(&mut self, target: f64, animate: bool) {
        self.target = target;
        if !animate
            || ((self.target - self.value).abs() <= self.params.epsilon_pos
                && self.velocity.abs() <= self.params.epsilon_vel)
        {
            self.value = target;
            self.velocity = 0.0;
            self.settled = true;
        } else {
            self.settled = false;
        }
    }

    /// Moves the target and the current value by the same amount: what the spring still has to
    /// travel (and its speed) stays, the whole motion is carried along 1:1.
    pub fn shift(&mut self, delta: f64) {
        self.value += delta;
        self.target += delta;
    }

    /// Directly sets the current value (for 1:1 gesture tracking) and pauses spring integration.
    pub fn set_immediate(&mut self, value: f64) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
        self.settled = true;
    }

    /// Launches the spring from the current value to `target` with an overshoot-clamped initial
    /// velocity (in units per second).
    pub fn set_target_with_velocity(&mut self, target: f64, velocity: f64, animate: bool) {
        self.target = target;
        let clamped_vel = clamp_release_velocity(self.value, target, velocity, self.params);
        if !animate
            || ((self.target - self.value).abs() <= self.params.epsilon_pos
                && clamped_vel.abs() <= self.params.epsilon_vel)
        {
            self.value = target;
            self.velocity = 0.0;
            self.settled = true;
        } else {
            self.velocity = clamped_vel;
            self.settled = false;
        }
    }

    pub fn snap_to_target(&mut self) {
        self.value = self.target;
        self.velocity = 0.0;
        self.settled = true;
    }

    #[inline]
    pub fn value(&self) -> f64 {
        self.value
    }

    #[inline]
    pub fn velocity(&self) -> f64 {
        self.velocity
    }

    #[inline]
    pub fn target(&self) -> f64 {
        self.target
    }

    #[inline]
    pub fn is_settled(&self) -> bool {
        self.settled
    }

    /// Advance the spring by `dt` seconds. Returns `true` if the value changed.
    pub fn advance(&mut self, dt: Duration) -> bool {
        if self.settled {
            return false;
        }

        let total_dt = dt.as_secs_f64().min(MAX_DT_SECS);
        if total_dt <= 0.0 {
            return false;
        }

        let steps = ((total_dt / MAX_SUBSTEP_SECS).ceil() as usize).max(1);
        let h = total_dt / steps as f64;
        let k = self.params.stiffness;
        let c = self.params.damping;
        let target = self.target;

        for _ in 0..steps {
            let x = self.value;
            let v = self.velocity;

            let a1 = k * (target - x) - c * v;
            let x2 = x + 0.5 * h * v;
            let v2 = v + 0.5 * h * a1;

            let a2 = k * (target - x2) - c * v2;
            let x3 = x + 0.5 * h * v2;
            let v3 = v + 0.5 * h * a2;

            let a3 = k * (target - x3) - c * v3;
            let x4 = x + h * v3;
            let v4 = v + h * a3;

            let a4 = k * (target - x4) - c * v4;

            self.value = x + (h / 6.0) * (v + 2.0 * v2 + 2.0 * v3 + v4);
            self.velocity = v + (h / 6.0) * (a1 + 2.0 * a2 + 2.0 * a3 + a4);
        }

        if (self.target - self.value).abs() <= self.params.epsilon_pos
            && self.velocity.abs() <= self.params.epsilon_vel
        {
            self.value = self.target;
            self.velocity = 0.0;
            self.settled = true;
        }

        true
    }
}

/// Bounds a gesture release velocity so a critically damped spring stays snappy without
/// overshooting `target` (critically damped overshoot occurs when `v > omega * |target - value|`).
fn clamp_release_velocity(value: f64, target: f64, velocity: f64, params: SpringParams) -> f64 {
    if !velocity.is_finite() {
        return 0.0;
    }
    let delta = target - value;
    if delta.abs() <= params.epsilon_pos {
        return 0.0;
    }
    if velocity * delta <= 0.0 {
        return 0.0;
    }
    let omega = params.stiffness.sqrt();
    let max_no_overshoot = (0.85 * omega * delta.abs()).min(8.0);
    velocity.clamp(-max_no_overshoot, max_no_overshoot)
}

/// Spring-animated logical rectangle (x, y, w, h).
#[derive(Debug, Clone, Copy)]
pub struct SpringRect {
    x: Spring1D,
    y: Spring1D,
    w: Spring1D,
    h: Spring1D,
}

impl SpringRect {
    pub fn new(from: Rectangle<i32, Logical>, to: Rectangle<i32, Logical>, params: SpringParams) -> Self {
        Self::new_from_f64(from.to_f64(), to, params)
    }

    pub fn new_from_f64(
        from: Rectangle<f64, Logical>,
        to: Rectangle<i32, Logical>,
        params: SpringParams,
    ) -> Self {
        Self {
            x: Spring1D::new(from.loc.x, to.loc.x as f64, params),
            y: Spring1D::new(from.loc.y, to.loc.y as f64, params),
            w: Spring1D::new(from.size.w.max(1.0), to.size.w.max(1) as f64, params),
            h: Spring1D::new(from.size.h.max(1.0), to.size.h.max(1) as f64, params),
        }
    }

    pub fn settled(rect: Rectangle<i32, Logical>, params: SpringParams) -> Self {
        Self {
            x: Spring1D::settled(rect.loc.x as f64, params),
            y: Spring1D::settled(rect.loc.y as f64, params),
            w: Spring1D::settled(rect.size.w as f64, params),
            h: Spring1D::settled(rect.size.h as f64, params),
        }
    }

    pub fn set_target(&mut self, target: Rectangle<i32, Logical>, animate: bool) {
        self.x.set_target(target.loc.x as f64, animate);
        self.y.set_target(target.loc.y as f64, animate);
        self.w.set_target(target.size.w.max(1) as f64, animate);
        self.h.set_target(target.size.h.max(1) as f64, animate);
    }

    /// Carries the rectangle along with a drag: the pointer's movement is applied at once,
    /// while whatever the spring was still settling (the glide after unsnapping, the size)
    /// goes on. Chasing the pointer with the spring instead makes the window trail behind it.
    pub fn carry_to_loc(&mut self, loc: Point<i32, Logical>) {
        self.x.shift(loc.x as f64 - self.x.target());
        self.y.shift(loc.y as f64 - self.y.target());
    }

    /// Updates only the position target while keeping size spring animation running (used when
    /// dragging a freshly unsnapped window).
    pub fn set_target_loc(&mut self, loc: Point<i32, Logical>, animate: bool) {
        self.x.set_target(loc.x as f64, animate);
        self.y.set_target(loc.y as f64, animate);
    }

    pub fn advance(&mut self, dt: Duration) -> bool {
        let a = self.x.advance(dt);
        let b = self.y.advance(dt);
        let c = self.w.advance(dt);
        let d = self.h.advance(dt);
        a || b || c || d
    }

    pub fn is_settled(&self) -> bool {
        self.x.is_settled() && self.y.is_settled() && self.w.is_settled() && self.h.is_settled()
    }

    pub fn rect_f64(&self) -> Rectangle<f64, Logical> {
        Rectangle::new(
            Point::from((self.x.value(), self.y.value())),
            Size::from((self.w.value().max(1.0), self.h.value().max(1.0))),
        )
    }

    pub fn rect_i32(&self) -> Rectangle<i32, Logical> {
        Rectangle::new(
            Point::from((self.x.value().round() as i32, self.y.value().round() as i32)),
            Size::from((
                self.w.value().round().max(1.0) as i32,
                self.h.value().round().max(1.0) as i32,
            )),
        )
    }

    pub fn target_rect(&self) -> Rectangle<i32, Logical> {
        Rectangle::new(
            Point::from((self.x.target().round() as i32, self.y.target().round() as i32)),
            Size::from((
                self.w.target().round().max(1.0) as i32,
                self.h.target().round().max(1.0) as i32,
            )),
        )
    }
}

/// Parameters for the macOS-style Genie deformation along any dock edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GenieParams {
    /// Original logical window frame rectangle.
    pub window_rect: Rectangle<f64, Logical>,
    /// Target dock icon logical rectangle.
    pub icon_rect: Rectangle<f64, Logical>,
    /// Dock screen edge (`Bottom`, `Left`, `Right`).
    pub dock_edge: DockPosition,
    /// Animation progress in `0.0..=1.0` (`0.0` = full window, `1.0` = tucked into icon).
    pub progress: f64,
}

/// Evaluated cross-axis bounds and texture coordinate at a single pull-axis coordinate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GenieSlice {
    pub c_min: f64,
    pub c_max: f64,
    pub v: f64,
    pub pinch_k: f64,
}

/// Normalized `[0, 1]` uniform parameters relative to the Genie bounding box for `GENIE_TEX_SHADER`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GenieUniforms {
    pub bbox: Rectangle<f64, Logical>,
    pub win_pull: [f32; 2],
    pub icon_pull: [f32; 2],
    pub win_cross: [f32; 2],
    pub icon_cross: [f32; 2],
    pub progress: f32,
    pub edge: f32,
}

/// Bounding box enclosing the entire Genie deformation (`union(window_rect, icon_rect)` + AA pad).
pub fn genie_bbox(
    window_rect: Rectangle<f64, Logical>,
    icon_rect: Rectangle<f64, Logical>,
) -> Rectangle<f64, Logical> {
    let min_x = window_rect.loc.x.min(icon_rect.loc.x) - 2.0;
    let min_y = window_rect.loc.y.min(icon_rect.loc.y) - 2.0;
    let max_x = (window_rect.loc.x + window_rect.size.w).max(icon_rect.loc.x + icon_rect.size.w) + 2.0;
    let max_y = (window_rect.loc.y + window_rect.size.h).max(icon_rect.loc.y + icon_rect.size.h) + 2.0;
    Rectangle::new(
        Point::from((min_x, min_y)),
        Size::from(((max_x - min_x).max(1.0), (max_y - min_y).max(1.0))),
    )
}

/// Returns oriented pull-axis and cross-axis intervals in logical coordinates:
/// `(win_far, win_near, icon_far, icon_near, win_c_min, win_c_max, icon_c_min, icon_c_max)`
/// where the pull axis increases from the far edge toward the dock edge.
fn genie_oriented_axes(params: &GenieParams) -> (f64, f64, f64, f64, f64, f64, f64, f64) {
    let w = params.window_rect;
    let i = params.icon_rect;
    match params.dock_edge {
        DockPosition::Bottom => (
            w.loc.y,
            w.loc.y + w.size.h,
            i.loc.y,
            i.loc.y + i.size.h,
            w.loc.x,
            w.loc.x + w.size.w,
            i.loc.x,
            i.loc.x + i.size.w,
        ),
        DockPosition::Right => (
            w.loc.x,
            w.loc.x + w.size.w,
            i.loc.x,
            i.loc.x + i.size.w,
            w.loc.y,
            w.loc.y + w.size.h,
            i.loc.y,
            i.loc.y + i.size.h,
        ),
        DockPosition::Left => (
            -(w.loc.x + w.size.w),
            -w.loc.x,
            -(i.loc.x + i.size.w),
            -i.loc.x,
            w.loc.y,
            w.loc.y + w.size.h,
            i.loc.y,
            i.loc.y + i.size.h,
        ),
    }
}

/// Returns `(s_far, s_near)` along the oriented pull axis at `params.progress`.
pub fn genie_pull_bounds(params: &GenieParams) -> (f64, f64) {
    let p = params.progress.clamp(0.0, 1.0);
    let (win_far, win_near, icon_far, icon_near, _, _, _, _) = genie_oriented_axes(params);
    let pinch_phase = smoothstep(0.0, 0.55, p);
    let slide_phase = smoothstep(0.18, 1.0, p);
    let s_far = win_far + (icon_far - win_far) * slide_phase;
    let s_near = win_near + (icon_near - win_near) * pinch_phase;
    (s_far, s_near)
}

/// Evaluates the Genie cross-axis span and pull-axis texture coord `v` at oriented coordinate `s`.
/// Returns `None` if `s` lies outside `[s_far, s_near]`.
pub fn genie_slice_at(params: &GenieParams, s: f64) -> Option<GenieSlice> {
    let p = params.progress.clamp(0.0, 1.0);
    let (win_far, win_near, icon_far, icon_near, win_c_min, win_c_max, icon_c_min, icon_c_max) =
        genie_oriented_axes(params);
    let pinch_phase = smoothstep(0.0, 0.55, p);
    let slide_phase = smoothstep(0.18, 1.0, p);
    let s_far = win_far + (icon_far - win_far) * slide_phase;
    let s_near = win_near + (icon_near - win_near) * pinch_phase;

    if s < s_far || s > s_near {
        return None;
    }

    let s_span = (s_near - s_far).max(1e-4);
    let v = ((s - s_far) / s_span).clamp(0.0, 1.0);

    let funnel_span = (icon_near - win_far).max(1e-4);
    let q = ((s - win_far) / funnel_span).clamp(0.0, 1.0);
    let curve = smoothstep(0.0, 1.0, q);
    let k = (slide_phase + (1.0 - slide_phase) * curve) * pinch_phase;

    let c_min = win_c_min + (icon_c_min - win_c_min) * k;
    let c_max = win_c_max + (icon_c_max - win_c_max) * k;
    Some(GenieSlice {
        c_min,
        c_max,
        v,
        pinch_k: k,
    })
}

/// Samples the Genie deformation at logical point `(x, y)` (matching `GENIE_TEX_SHADER` 1-for-1).
/// Returns `Some((tex_u, tex_v, edge_aa_alpha))` inside the anti-aliased silhouette, or `None`.
pub fn sample_genie_uv(params: &GenieParams, x: f64, y: f64, scale: f64) -> Option<(f64, f64, f32)> {
    let p = params.progress.clamp(0.0, 1.0);
    let (win_far, win_near, icon_far, icon_near, win_c_min, win_c_max, icon_c_min, icon_c_max) =
        genie_oriented_axes(params);
    let (s, c) = match params.dock_edge {
        DockPosition::Bottom => (y, x),
        DockPosition::Right => (x, y),
        DockPosition::Left => (-x, y),
    };

    let pinch_phase = smoothstep(0.0, 0.55, p);
    let slide_phase = smoothstep(0.18, 1.0, p);
    let s_far = win_far + (icon_far - win_far) * slide_phase;
    let s_near = win_near + (icon_near - win_near) * pinch_phase;
    let s_span = (s_near - s_far).max(1e-4);
    let v = (s - s_far) / s_span;

    let funnel_span = (icon_near - win_far).max(1e-4);
    let q = ((s - win_far) / funnel_span).clamp(0.0, 1.0);
    let curve = smoothstep(0.0, 1.0, q);
    let k = (slide_phase + (1.0 - slide_phase) * curve) * pinch_phase;

    let c_min = win_c_min + (icon_c_min - win_c_min) * k;
    let c_max = win_c_max + (icon_c_max - win_c_max) * k;
    let c_span = (c_max - c_min).max(1e-4);
    let u = (c - c_min) / c_span;

    let px_scale = scale.max(0.5);
    let ds_min = (s - s_far) * px_scale;
    let ds_max = (s_near - s) * px_scale;
    let dc_min = (c - c_min) * px_scale;
    let dc_max = (c_max - c) * px_scale;
    let edge_px = ds_min.min(ds_max).min(dc_min.min(dc_max));
    let mask = smoothstep(-0.75, 0.75, edge_px) as f32;
    if mask <= 0.001 {
        return None;
    }

    let (tex_u, tex_v) = match params.dock_edge {
        DockPosition::Bottom => (u, v),
        DockPosition::Left => (1.0 - v, u),
        DockPosition::Right => (v, u),
    };
    Some((tex_u.clamp(0.0, 1.0), tex_v.clamp(0.0, 1.0), mask))
}

/// Converts `GenieParams` into normalized `[0, 1]` shader uniforms relative to `genie_bbox`.
pub fn genie_uniforms(params: &GenieParams) -> GenieUniforms {
    let bbox = genie_bbox(params.window_rect, params.icon_rect);
    let w = params.window_rect;
    let i = params.icon_rect;
    let bw = bbox.size.w.max(1.0);
    let bh = bbox.size.h.max(1.0);

    let (win_pull, icon_pull, win_cross, icon_cross, edge) = match params.dock_edge {
        DockPosition::Bottom => (
            [((w.loc.y - bbox.loc.y) / bh) as f32, ((w.loc.y + w.size.h - bbox.loc.y) / bh) as f32],
            [((i.loc.y - bbox.loc.y) / bh) as f32, ((i.loc.y + i.size.h - bbox.loc.y) / bh) as f32],
            [((w.loc.x - bbox.loc.x) / bw) as f32, ((w.loc.x + w.size.w - bbox.loc.x) / bw) as f32],
            [((i.loc.x - bbox.loc.x) / bw) as f32, ((i.loc.x + i.size.w - bbox.loc.x) / bw) as f32],
            0.0_f32,
        ),
        DockPosition::Left => (
            [
                (1.0 - (w.loc.x + w.size.w - bbox.loc.x) / bw) as f32,
                (1.0 - (w.loc.x - bbox.loc.x) / bw) as f32,
            ],
            [
                (1.0 - (i.loc.x + i.size.w - bbox.loc.x) / bw) as f32,
                (1.0 - (i.loc.x - bbox.loc.x) / bw) as f32,
            ],
            [((w.loc.y - bbox.loc.y) / bh) as f32, ((w.loc.y + w.size.h - bbox.loc.y) / bh) as f32],
            [((i.loc.y - bbox.loc.y) / bh) as f32, ((i.loc.y + i.size.h - bbox.loc.y) / bh) as f32],
            1.0_f32,
        ),
        DockPosition::Right => (
            [((w.loc.x - bbox.loc.x) / bw) as f32, ((w.loc.x + w.size.w - bbox.loc.x) / bw) as f32],
            [((i.loc.x - bbox.loc.x) / bw) as f32, ((i.loc.x + i.size.w - bbox.loc.x) / bw) as f32],
            [((w.loc.y - bbox.loc.y) / bh) as f32, ((w.loc.y + w.size.h - bbox.loc.y) / bh) as f32],
            [((i.loc.y - bbox.loc.y) / bh) as f32, ((i.loc.y + i.size.h - bbox.loc.y) / bh) as f32],
            2.0_f32,
        ),
    };

    GenieUniforms {
        bbox,
        win_pull,
        icon_pull,
        win_cross,
        icon_cross,
        progress: params.progress.clamp(0.0, 1.0) as f32,
        edge,
    }
}

/// Shadow opacity during Genie minimize: smoothly fades out during the first third.
#[inline]
pub fn genie_shadow_alpha(progress: f64) -> f32 {
    (1.0 - smoothstep(0.0, 0.35, progress.clamp(0.0, 1.0))) as f32
}

/// Content opacity during Genie minimize: opaque during funneling, dissolves into icon at the end.
#[inline]
pub fn genie_content_alpha(progress: f64) -> f32 {
    (1.0 - smoothstep(0.85, 1.0, progress.clamp(0.0, 1.0))) as f32
}

/// Approximate logical rectangle for the drop shadow during the first third of Genie.
pub fn genie_shadow_rect(params: &GenieParams) -> Rectangle<f64, Logical> {
    let (s_far, s_near) = genie_pull_bounds(params);
    let mid_s = 0.5 * (s_far + s_near);
    let slice = genie_slice_at(params, mid_s);
    match params.dock_edge {
        DockPosition::Bottom => {
            let (c0, c1) = slice
                .map(|sl| (sl.c_min, sl.c_max))
                .unwrap_or((params.window_rect.loc.x, params.window_rect.loc.x + params.window_rect.size.w));
            Rectangle::new(
                Point::from((c0, s_far)),
                Size::from(((c1 - c0).max(1.0), (s_near - s_far).max(1.0))),
            )
        }
        DockPosition::Right => {
            let (c0, c1) = slice
                .map(|sl| (sl.c_min, sl.c_max))
                .unwrap_or((params.window_rect.loc.y, params.window_rect.loc.y + params.window_rect.size.h));
            Rectangle::new(
                Point::from((s_far, c0)),
                Size::from(((s_near - s_far).max(1.0), (c1 - c0).max(1.0))),
            )
        }
        DockPosition::Left => {
            let (c0, c1) = slice
                .map(|sl| (sl.c_min, sl.c_max))
                .unwrap_or((params.window_rect.loc.y, params.window_rect.loc.y + params.window_rect.size.h));
            let x0 = -s_near;
            let x1 = -s_far;
            Rectangle::new(
                Point::from((x0, c0)),
                Size::from(((x1 - x0).max(1.0), (c1 - c0).max(1.0))),
            )
        }
    }
}

/// Crossfade alpha weights for geometry transitions (old snapshot dissolving into new buffer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossfadeWeights {
    pub old_alpha: f32,
    pub new_alpha: f32,
}

/// Evaluate crossfade weights for progress `t` in `0.0..=1.0`.
/// Invariant: `old_alpha + new_alpha == 1.0`.
#[inline]
pub fn evaluate_crossfade(t: f64) -> CrossfadeWeights {
    // The old frame dissolves within the first 40 % (smoothstep): a long 50/50 overlap of two
    // different layouts reads as ghosting; after that only the live, correctly scaled content
    // is visible while the geometry spring settles.
    let u = (t.clamp(0.0, 1.0) / 0.4).min(1.0);
    let eased = (u * u * (3.0 - 2.0 * u)) as f32;
    CrossfadeWeights {
        old_alpha: (1.0 - eased).clamp(0.0, 1.0),
        new_alpha: eased.clamp(0.0, 1.0),
    }
}

/// Uniform aspect-preserving cover scale so a newly resized client buffer fills `dst` without
/// non-uniform stretching or empty letterbox bars.
#[inline]
pub fn aspect_cover_scale(src: Size<f64, Logical>, dst: Size<f64, Logical>) -> f64 {
    let sx = dst.w.max(1.0) / src.w.max(1.0);
    let sy = dst.h.max(1.0) / src.h.max(1.0);
    sx.max(sy)
}

/// Visual transform evaluated for a window on a given frame.
#[derive(Debug, Clone, Copy)]
pub struct WindowVisualTransform {
    /// Target visual rectangle in logical compositor coordinates.
    pub rect: Rectangle<f64, Logical>,
    /// Opacity multiplier in `0.0..=1.0`.
    pub alpha: f32,
    /// Corner roundness multiplier in `0.0..=1.0` (`0.0` = sharp maximized, `1.0` = rounded).
    pub roundness: f32,
    /// Drop shadow opacity multiplier in `0.0..=1.0`.
    pub shadow_alpha: f32,
}

impl WindowVisualTransform {
    pub fn identity(rect: Rectangle<i32, Logical>) -> Self {
        Self::identity_for_state(rect, false)
    }

    pub fn identity_for_state(rect: Rectangle<i32, Logical>, maximized: bool) -> Self {
        let r = if maximized { 0.0 } else { 1.0 };
        Self {
            rect: rect.to_f64(),
            alpha: 1.0,
            roundness: r,
            shadow_alpha: r,
        }
    }

    pub fn is_identity(&self, base: Rectangle<i32, Logical>) -> bool {
        let b = base.to_f64();
        (self.alpha - 1.0).abs() < 0.001
            && (self.rect.loc.x - b.loc.x).abs() < 0.5
            && (self.rect.loc.y - b.loc.y).abs() < 0.5
            && (self.rect.size.w - b.size.w).abs() < 0.5
            && (self.rect.size.h - b.size.h).abs() < 0.5
    }
}

/// Per-window active animation state.
#[derive(Debug, Clone)]
pub enum WindowAnim {
    Open {
        scale_spring: Spring1D,
        alpha_tween: Tween,
        from_dock: Option<Point<f64, Logical>>,
    },
    Minimize {
        tween: Tween,
        from_rect: Rectangle<f64, Logical>,
        icon_rect: Rectangle<f64, Logical>,
        dock_edge: DockPosition,
        style: MinimizeStyle,
    },
    Unminimize {
        tween: Tween,
        icon_rect: Rectangle<f64, Logical>,
        to_rect: Rectangle<f64, Logical>,
        dock_edge: DockPosition,
        style: MinimizeStyle,
    },
    Geometry {
        spring: Box<SpringRect>,
        roundness: Spring1D,
        old_frame_size: Size<i32, Logical>,
        started_at: Duration,
        crossfade_started: Option<Duration>,
        crossfade_t: f64,
    },
    /// A window that was under others comes up: it steps out of the stack towards the viewer
    /// (a little smaller and dimmer first, then settles with a soft overshoot).
    Raise {
        tween: Tween,
    },
    /// Carried by a gesture (`tablet_nav`): it is where the gesture puts it.
    Held {
        transform: WindowVisualTransform,
    },
}

impl WindowAnim {
    pub fn open(now: Duration) -> Self {
        Self::Open {
            scale_spring: Spring1D::new(0.0, 1.0, SpringParams::open()),
            alpha_tween: Tween::new(now, WINDOW_OPEN_FADE_DURATION, 0.0, 1.0, Easing::EaseOutCubic),
            from_dock: None,
        }
    }

    pub fn open_from_dock(now: Duration, dock_icon_center: Point<f64, Logical>) -> Self {
        Self::Open {
            scale_spring: Spring1D::new(0.0, 1.0, SpringParams::open()),
            alpha_tween: Tween::new(now, WINDOW_OPEN_FADE_DURATION, 0.0, 1.0, Easing::EaseOutCubic),
            from_dock: Some(dock_icon_center),
        }
    }

    pub fn minimize(
        now: Duration,
        from_rect: Rectangle<f64, Logical>,
        icon_rect: Rectangle<f64, Logical>,
        dock_edge: DockPosition,
        style: MinimizeStyle,
    ) -> Self {
        Self::minimize_from(now, from_rect, icon_rect, dock_edge, style, 0.0)
    }

    pub fn minimize_from(
        now: Duration,
        from_rect: Rectangle<f64, Logical>,
        icon_rect: Rectangle<f64, Logical>,
        dock_edge: DockPosition,
        style: MinimizeStyle,
        start_progress: f64,
    ) -> Self {
        let start = start_progress.clamp(0.0, 1.0);
        let base_dur = match style {
            MinimizeStyle::Genie => WINDOW_GENIE_DURATION,
            MinimizeStyle::Scale => WINDOW_SCALE_MINIMIZE_DURATION,
        };
        let remaining = (1.0 - start).clamp(0.15, 1.0);
        let dur = Duration::from_secs_f64(base_dur.as_secs_f64() * remaining);
        Self::Minimize {
            tween: Tween::new(now, dur, start, 1.0, Easing::EaseInOutCubic),
            from_rect,
            icon_rect,
            dock_edge,
            style,
        }
    }

    pub fn unminimize(
        now: Duration,
        icon_rect: Rectangle<f64, Logical>,
        to_rect: Rectangle<f64, Logical>,
        dock_edge: DockPosition,
        style: MinimizeStyle,
    ) -> Self {
        Self::unminimize_from(now, icon_rect, to_rect, dock_edge, style, 1.0)
    }

    pub fn unminimize_from(
        now: Duration,
        icon_rect: Rectangle<f64, Logical>,
        to_rect: Rectangle<f64, Logical>,
        dock_edge: DockPosition,
        style: MinimizeStyle,
        start_progress: f64,
    ) -> Self {
        let start = start_progress.clamp(0.0, 1.0);
        let base_dur = match style {
            MinimizeStyle::Genie => WINDOW_GENIE_DURATION,
            MinimizeStyle::Scale => WINDOW_SCALE_MINIMIZE_DURATION,
        };
        let remaining = start.clamp(0.15, 1.0);
        let dur = Duration::from_secs_f64(base_dur.as_secs_f64() * remaining);
        Self::Unminimize {
            tween: Tween::new(now, dur, start, 0.0, Easing::EaseInOutCubic),
            icon_rect,
            to_rect,
            dock_edge,
            style,
        }
    }

    pub fn raise(now: Duration) -> Self {
        Self::Raise { tween: Tween::new(now, WINDOW_RAISE_DURATION, 0.0, 1.0, Easing::Linear) }
    }

    pub fn geometry_transition(
        now: Duration,
        from_rect: Rectangle<f64, Logical>,
        to_rect: Rectangle<i32, Logical>,
        from_roundness: f64,
        to_roundness: f64,
        old_frame_size: Size<i32, Logical>,
    ) -> Self {
        let same_size = old_frame_size == to_rect.size;
        Self::Geometry {
            spring: Box::new(SpringRect::new_from_f64(from_rect, to_rect, SpringParams::geometry())),
            roundness: Spring1D::new(from_roundness, to_roundness, SpringParams::roundness()),
            old_frame_size,
            started_at: now,
            crossfade_started: same_size.then_some(now),
            crossfade_t: if same_size { 1.0 } else { 0.0 },
        }
    }

    /// Retargets an active geometry spring in place, preserving position, roundness, and velocity.
    pub fn retarget_geometry(
        &mut self,
        now: Duration,
        to_rect: Rectangle<i32, Logical>,
        to_roundness: f64,
        old_frame_size: Size<i32, Logical>,
    ) -> bool {
        if let WindowAnim::Geometry {
            spring,
            roundness,
            old_frame_size: prev_size,
            started_at,
            crossfade_started,
            crossfade_t,
        } = self
        {
            spring.set_target(to_rect, true);
            roundness.set_target(to_roundness, true);
            *prev_size = old_frame_size;
            *started_at = now;
            if old_frame_size == to_rect.size {
                *crossfade_started = Some(now);
                *crossfade_t = 1.0;
            } else {
                *crossfade_started = None;
                *crossfade_t = 0.0;
            }
            true
        } else {
            false
        }
    }

    /// Another place to go to, everything else as it was.
    pub fn redirect(&mut self, to_rect: Rectangle<i32, Logical>) {
        if let WindowAnim::Geometry { spring, .. } = self {
            spring.set_target(to_rect, true);
        }
    }

    /// Updates the logical target position of an active geometry spring (used while dragging a
    /// freshly unsnapped window so it glides smoothly under the cursor).
    pub fn update_drag_target_loc(&mut self, loc: Point<i32, Logical>) {
        if let WindowAnim::Geometry { spring, .. } = self {
            spring.carry_to_loc(loc);
        }
    }

    /// Starts the crossfade timer once the client commits a buffer with a new size.
    pub fn notify_buffer_size(&mut self, now: Duration, current_frame_size: Size<i32, Logical>) {
        if let WindowAnim::Geometry {
            old_frame_size,
            crossfade_started,
            ..
        } = self
        {
            if crossfade_started.is_none() && current_frame_size != *old_frame_size {
                *crossfade_started = Some(now);
            }
        }
    }

    /// Current minimize/unminimize progress in `0.0..=1.0` (`0` = open, `1` = minimized).
    pub fn minimize_progress(&self) -> Option<f64> {
        match self {
            WindowAnim::Minimize { tween, .. } | WindowAnim::Unminimize { tween, .. } => {
                Some(tween.value().clamp(0.0, 1.0))
            }
            _ => None,
        }
    }

    /// Returns Genie deformation parameters when actively running a Genie minimize/unminimize.
    pub fn genie_params(&self) -> Option<GenieParams> {
        match self {
            WindowAnim::Minimize {
                tween,
                from_rect,
                icon_rect,
                dock_edge,
                style: MinimizeStyle::Genie,
            } => Some(GenieParams {
                window_rect: *from_rect,
                icon_rect: *icon_rect,
                dock_edge: *dock_edge,
                progress: tween.value().clamp(0.0, 1.0),
            }),
            WindowAnim::Unminimize {
                tween,
                icon_rect,
                to_rect,
                dock_edge,
                style: MinimizeStyle::Genie,
            } => Some(GenieParams {
                window_rect: *to_rect,
                icon_rect: *icon_rect,
                dock_edge: *dock_edge,
                progress: tween.value().clamp(0.0, 1.0),
            }),
            _ => None,
        }
    }

    /// Current crossfade weights during a geometry transition (maximize/restore/snap).
    pub fn crossfade_weights(&self) -> Option<CrossfadeWeights> {
        match self {
            WindowAnim::Geometry {
                crossfade_started,
                crossfade_t,
                ..
            } => {
                if crossfade_started.is_none() {
                    Some(CrossfadeWeights {
                        old_alpha: 1.0,
                        new_alpha: 0.0,
                    })
                } else {
                    Some(evaluate_crossfade(*crossfade_t))
                }
            }
            _ => None,
        }
    }

    /// True if a geometry transition has already received the client's resized buffer (or timed out).
    pub fn has_new_buffer(&self) -> bool {
        match self {
            WindowAnim::Geometry {
                crossfade_started, ..
            } => crossfade_started.is_some(),
            _ => true,
        }
    }

    pub fn advance(&mut self, now: Duration, dt: Duration) -> bool {
        match self {
            WindowAnim::Open {
                scale_spring,
                alpha_tween,
                ..
            } => {
                let a = scale_spring.advance(dt);
                let b = alpha_tween.advance(now);
                a || b
            }
            WindowAnim::Minimize { tween, .. } => tween.advance(now),
            WindowAnim::Unminimize { tween, .. } => tween.advance(now),
            WindowAnim::Raise { tween } => tween.advance(now),
            WindowAnim::Held { .. } => false,
            WindowAnim::Geometry {
                spring,
                roundness,
                started_at,
                crossfade_started,
                crossfade_t,
                ..
            } => {
                let a = spring.advance(dt);
                let b = roundness.advance(dt);
                if crossfade_started.is_none()
                    && now.saturating_sub(*started_at) >= WINDOW_CROSSFADE_MAX_WAIT
                {
                    *crossfade_started = Some(now);
                }
                let mut c = false;
                if let Some(cf_start) = *crossfade_started {
                    let prev = *crossfade_t;
                    let elapsed = now.saturating_sub(cf_start);
                    *crossfade_t = (elapsed.as_secs_f64() / WINDOW_CROSSFADE_DURATION.as_secs_f64())
                        .clamp(0.0, 1.0);
                    if (*crossfade_t - prev).abs() > 1e-6 {
                        c = true;
                    }
                }
                a || b || c
            }
        }
    }

    pub fn is_finished(&self) -> bool {
        match self {
            WindowAnim::Open {
                scale_spring,
                alpha_tween,
                ..
            } => scale_spring.is_settled() && alpha_tween.is_finished(),
            WindowAnim::Minimize { tween, .. } => tween.is_finished(),
            WindowAnim::Unminimize { tween, .. } => tween.is_finished(),
            WindowAnim::Raise { tween } => tween.is_finished(),
            WindowAnim::Held { .. } => false,
            WindowAnim::Geometry {
                spring,
                roundness,
                crossfade_started,
                crossfade_t,
                ..
            } => {
                spring.is_settled()
                    && roundness.is_settled()
                    && (crossfade_started.is_some() && *crossfade_t >= 1.0 - 1e-5)
            }
        }
    }

    /// Evaluate the current visual rect, alpha, corner roundness, and shadow opacity.
    pub fn evaluate(&self, current_rect: Rectangle<i32, Logical>, maximized: bool) -> WindowVisualTransform {
        let base_roundness = if maximized { 0.0_f32 } else { 1.0_f32 };
        match self {
            WindowAnim::Open {
                scale_spring,
                alpha_tween,
                from_dock,
            } => {
                let s_t = scale_spring.value();
                let alpha = alpha_tween.value().clamp(0.0, 1.0) as f32;
                if let Some(dock_pt) = *from_dock {
                    // Short flight from dock icon: start 55% toward icon at 0.42 scale.
                    let start_scale = WINDOW_DOCK_OPEN_START_SCALE;
                    let scale = (start_scale + (1.0 - start_scale) * s_t).max(0.05);
                    let w = (current_rect.size.w as f64 * scale).max(1.0);
                    let h = (current_rect.size.h as f64 * scale).max(1.0);
                    let dst_cx = current_rect.loc.x as f64 + current_rect.size.w as f64 * 0.5;
                    let dst_cy = current_rect.loc.y as f64 + current_rect.size.h as f64 * 0.5;
                    let start_cx = dst_cx + (dock_pt.x - dst_cx) * 0.55;
                    let start_cy = dst_cy + (dock_pt.y - dst_cy) * 0.55;
                    let cx = start_cx + (dst_cx - start_cx) * s_t;
                    let cy = start_cy + (dst_cy - start_cy) * s_t;
                    WindowVisualTransform {
                        rect: Rectangle::new(
                            Point::from((cx - w * 0.5, cy - h * 0.5)),
                            Size::from((w, h)),
                        ),
                        alpha,
                        roundness: base_roundness,
                        shadow_alpha: alpha * base_roundness,
                    }
                } else {
                    let scale = (WINDOW_OPEN_START_SCALE + (1.0 - WINDOW_OPEN_START_SCALE) * s_t)
                        .max(0.05);
                    let mut tr = scaled_centered_transform(current_rect.to_f64(), scale, alpha);
                    tr.roundness = base_roundness;
                    tr.shadow_alpha = alpha * base_roundness;
                    tr
                }
            }
            WindowAnim::Minimize {
                tween,
                from_rect,
                icon_rect,
                dock_edge,
                ..
            } => {
                let p = tween.value().clamp(0.0, 1.0);
                dock_scale_transform(*from_rect, *icon_rect, *dock_edge, p)
            }
            WindowAnim::Unminimize {
                tween,
                icon_rect,
                to_rect,
                dock_edge,
                ..
            } => {
                let p = tween.value().clamp(0.0, 1.0);
                dock_scale_transform(*to_rect, *icon_rect, *dock_edge, p)
            }
            WindowAnim::Held { transform } => *transform,
            WindowAnim::Raise { tween } => {
                let (scale, alpha, shadow) = raise_curve(tween.value());
                let mut tr = scaled_centered_transform(current_rect.to_f64(), scale, alpha);
                tr.roundness = base_roundness;
                tr.shadow_alpha = shadow * base_roundness;
                tr
            }
            WindowAnim::Geometry {
                spring, roundness, ..
            } => {
                let r = roundness.value().clamp(0.0, 1.0) as f32;
                WindowVisualTransform {
                    rect: spring.rect_f64(),
                    alpha: 1.0,
                    roundness: r,
                    shadow_alpha: r,
                }
            }
        }
    }
}

/// Closing window: shrinks towards its centre (1.0 -> 0.86) and dissolves. The alpha lags the
/// scale a little (1 - p^1.3), so the shrink reads before the window is gone.
pub fn evaluate_close_transform(
    start_rect: Rectangle<f64, Logical>,
    start_alpha: f32,
    start_roundness: f32,
    progress: f64,
) -> WindowVisualTransform {
    let p = progress.clamp(0.0, 1.0);
    let scale = 1.0 - 0.14 * p;
    let alpha = (start_alpha * (1.0 - p.powf(1.3)) as f32).clamp(0.0, 1.0);
    let mut tr = scaled_centered_transform(start_rect, scale, alpha);
    tr.roundness = start_roundness;
    tr.shadow_alpha = alpha * start_roundness;
    tr
}

fn scaled_centered_transform(
    rect: Rectangle<f64, Logical>,
    scale: f64,
    alpha: f32,
) -> WindowVisualTransform {
    let w = (rect.size.w * scale).max(1.0);
    let h = (rect.size.h * scale).max(1.0);
    let cx = rect.loc.x + rect.size.w * 0.5;
    let cy = rect.loc.y + rect.size.h * 0.5;
    let a = alpha.clamp(0.0, 1.0);
    WindowVisualTransform {
        rect: Rectangle::new(Point::from((cx - w * 0.5, cy - h * 0.5)), Size::from((w, h))),
        alpha: a,
        roundness: 1.0,
        shadow_alpha: a,
    }
}

/// Fallback scale + fade + gentle drift minimize transform (Pixman and `MinimizeStyle::Scale`).
pub fn dock_scale_transform(
    window_rect: Rectangle<f64, Logical>,
    icon_rect: Rectangle<f64, Logical>,
    dock_edge: DockPosition,
    p: f64,
) -> WindowVisualTransform {
    let p = p.clamp(0.0, 1.0);
    let scale = 1.0 + (WINDOW_MINIMIZE_END_SCALE - 1.0) * p;
    let w = (window_rect.size.w * scale).max(1.0);
    let h = (window_rect.size.h * scale).max(1.0);

    let from_cx = window_rect.loc.x + window_rect.size.w * 0.5;
    let from_cy = window_rect.loc.y + window_rect.size.h * 0.5;
    let icon_cx = icon_rect.loc.x + icon_rect.size.w * 0.5;
    let icon_cy = icon_rect.loc.y + icon_rect.size.h * 0.5;

    // Slight subtle pull offset toward the dock edge before full convergence.
    let pull_bump = (p * std::f64::consts::PI).sin() * 14.0;
    let (bx, by) = match dock_edge {
        DockPosition::Bottom => (0.0, pull_bump),
        DockPosition::Left => (-pull_bump, 0.0),
        DockPosition::Right => (pull_bump, 0.0),
    };

    let cx = from_cx + (icon_cx - from_cx) * p + bx;
    let cy = from_cy + (icon_cy - from_cy) * p + by;
    let alpha = (1.0 - smoothstep(0.15, 1.0, p)) as f32;
    let shadow_alpha = genie_shadow_alpha(p);

    WindowVisualTransform {
        rect: Rectangle::new(Point::from((cx - w * 0.5, cy - h * 0.5)), Size::from((w, h))),
        alpha: alpha.clamp(0.0, 1.0),
        roundness: 1.0,
        shadow_alpha,
    }
}

#[cfg(test)]
mod tests {
    use super::raise_curve;

    #[test]
    fn raise_dips_then_settles_at_full_size() {
        let (s0, a0, _) = raise_curve(0.0);
        assert!((s0 - 1.0).abs() < 1e-9 && (a0 - 1.0).abs() < 1e-6);
        let (sd, ad, _) = raise_curve(0.3);
        assert!(sd < 0.97 && ad < 0.9);
        let (s1, a1, sh) = raise_curve(1.0);
        assert!((s1 - 1.0).abs() < 1e-9 && (a1 - 1.0).abs() < 1e-6 && (sh - 1.0).abs() < 1e-6);
        // A soft overshoot on the way.
        assert!((0..100).map(|i| raise_curve(0.3 + 0.7 * i as f64 / 100.0).0).any(|s| s > 1.0));
    }

    use super::*;

    #[test]
    fn workspace_spring_settles_around_300ms_without_overshoot() {
        let mut spring = Spring1D::new(0.0, 1.0, SpringParams::workspace());
        let step = Duration::from_micros(16_667); // 60 Hz
        let mut elapsed = Duration::ZERO;
        let mut max_val = 0.0_f64;

        while !spring.is_settled() && elapsed < Duration::from_secs(2) {
            spring.advance(step);
            elapsed += step;
            max_val = max_val.max(spring.value());
        }

        assert!(spring.is_settled(), "workspace spring did not settle");
        assert!((spring.value() - 1.0).abs() < 1e-6);
        assert!(max_val <= 1.001, "critically damped spring overshot: {max_val}");
        assert!(
            elapsed >= Duration::from_millis(200) && elapsed <= Duration::from_millis(420),
            "expected ~300 ms settle time, got {elapsed:?}"
        );
    }

    #[test]
    fn open_spring_starts_at_094_and_overshoots_under_1_percent() {
        let start = Duration::from_millis(100);
        let mut anim = WindowAnim::open(start);
        let rect = Rectangle::new((200, 150).into(), (800, 600).into());
        let init = anim.evaluate(rect, false);
        assert!((init.rect.size.w - 800.0 * WINDOW_OPEN_START_SCALE).abs() < 0.5);
        assert!(init.alpha.abs() < 1e-5);

        let step = Duration::from_micros(16_667);
        let mut now = start;
        let mut max_scale = 0.0_f64;
        while !anim.is_finished() && now - start < Duration::from_secs(2) {
            now += step;
            anim.advance(now, step);
            let tr = anim.evaluate(rect, false);
            max_scale = max_scale.max(tr.rect.size.w / 800.0);
        }

        assert!(anim.is_finished(), "open animation did not finish");
        assert!(
            max_scale <= 1.01,
            "open spring exceeded 1% overshoot limit: max_scale={max_scale}"
        );
        let end = anim.evaluate(rect, false);
        assert!((end.rect.size.w - 800.0).abs() < 0.5);
        assert!((end.alpha - 1.0).abs() < 1e-5);
    }

    #[test]
    fn geometry_spring_interpolates_and_settles() {
        let from = Rectangle::new((100, 100).into(), (600, 400).into());
        let to = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let mut rect = SpringRect::new(from, to, SpringParams::geometry());

        let step = Duration::from_millis(16);
        let mut elapsed = Duration::ZERO;
        rect.advance(step);
        elapsed += step;
        let mid = rect.rect_i32();
        assert!(mid.size.w > from.size.w && mid.size.w < to.size.w);
        assert!(mid.size.h > from.size.h && mid.size.h < to.size.h);

        while !rect.is_settled() && elapsed < Duration::from_secs(2) {
            rect.advance(step);
            elapsed += step;
        }

        assert!(rect.is_settled());
        assert_eq!(rect.rect_i32(), to);
    }

    #[test]
    fn spring_instant_when_animations_disabled() {
        let mut spring = Spring1D::settled(0.0, SpringParams::workspace());
        spring.set_target(100.0, false);
        assert!(spring.is_settled());
        assert!((spring.value() - 100.0).abs() < 1e-6);
    }

    #[test]
    fn close_transform_shrinks_to_centre_and_fades() {
        let rect = Rectangle::new((100.0, 100.0).into(), (800.0, 600.0).into());
        let start = evaluate_close_transform(rect, 1.0, 1.0, 0.0);
        assert!((start.alpha - 1.0).abs() < 1e-6);
        assert!((start.rect.size.w - 800.0).abs() < 1e-3);
        let end = evaluate_close_transform(rect, 1.0, 1.0, 1.0);
        assert!(end.alpha.abs() < 1e-6);
        assert!((end.rect.size.w - 800.0 * 0.86).abs() < 1e-2);
        let cy = |t: &WindowVisualTransform| t.rect.loc.y + t.rect.size.h * 0.5;
        assert!((cy(&end) - cy(&start)).abs() < 1e-3);
    }

    #[test]
    fn genie_edges_match_window_at_0_icon_at_1_and_move_monotonically() {
        let window_rect = Rectangle::new((260.0, 140.0).into(), (960.0, 640.0).into());
        let cases = [
            (DockPosition::Bottom, Rectangle::new((900.0, 1126.0).into(), (48.0, 48.0).into())),
            (DockPosition::Left, Rectangle::new((26.0, 560.0).into(), (48.0, 48.0).into())),
            (DockPosition::Right, Rectangle::new((1846.0, 560.0).into(), (48.0, 48.0).into())),
        ];

        for (edge, icon_rect) in cases {
            // t = 0: pull bounds and cross-axis edges match window_rect exactly.
            let p0 = GenieParams {
                window_rect,
                icon_rect,
                dock_edge: edge,
                progress: 0.0,
            };
            let (s_far0, s_near0) = genie_pull_bounds(&p0);
            let sl0_top = genie_slice_at(&p0, s_far0).expect("t=0 far slice");
            let sl0_bot = genie_slice_at(&p0, s_near0).expect("t=0 near slice");
            match edge {
                DockPosition::Bottom => {
                    assert!((s_far0 - window_rect.loc.y).abs() < 1e-6);
                    assert!((s_near0 - (window_rect.loc.y + window_rect.size.h)).abs() < 1e-6);
                    assert!((sl0_top.c_min - window_rect.loc.x).abs() < 1e-6);
                    assert!((sl0_top.c_max - (window_rect.loc.x + window_rect.size.w)).abs() < 1e-6);
                    assert!((sl0_bot.c_min - window_rect.loc.x).abs() < 1e-6);
                    assert!((sl0_bot.c_max - (window_rect.loc.x + window_rect.size.w)).abs() < 1e-6);
                }
                DockPosition::Right => {
                    assert!((s_far0 - window_rect.loc.x).abs() < 1e-6);
                    assert!((s_near0 - (window_rect.loc.x + window_rect.size.w)).abs() < 1e-6);
                    assert!((sl0_top.c_min - window_rect.loc.y).abs() < 1e-6);
                    assert!((sl0_top.c_max - (window_rect.loc.y + window_rect.size.h)).abs() < 1e-6);
                }
                DockPosition::Left => {
                    assert!((-s_far0 - (window_rect.loc.x + window_rect.size.w)).abs() < 1e-6);
                    assert!((-s_near0 - window_rect.loc.x).abs() < 1e-6);
                    assert!((sl0_top.c_min - window_rect.loc.y).abs() < 1e-6);
                    assert!((sl0_top.c_max - (window_rect.loc.y + window_rect.size.h)).abs() < 1e-6);
                }
            }

            // t = 1: pull bounds and cross-axis edges match icon_rect exactly.
            let p1 = GenieParams {
                window_rect,
                icon_rect,
                dock_edge: edge,
                progress: 1.0,
            };
            let (s_far1, s_near1) = genie_pull_bounds(&p1);
            let sl1_top = genie_slice_at(&p1, s_far1).expect("t=1 far slice");
            let sl1_bot = genie_slice_at(&p1, s_near1).expect("t=1 near slice");
            match edge {
                DockPosition::Bottom => {
                    assert!((s_far1 - icon_rect.loc.y).abs() < 1e-6);
                    assert!((s_near1 - (icon_rect.loc.y + icon_rect.size.h)).abs() < 1e-6);
                    assert!((sl1_top.c_min - icon_rect.loc.x).abs() < 1e-6);
                    assert!((sl1_top.c_max - (icon_rect.loc.x + icon_rect.size.w)).abs() < 1e-6);
                    assert!((sl1_bot.c_min - icon_rect.loc.x).abs() < 1e-6);
                    assert!((sl1_bot.c_max - (icon_rect.loc.x + icon_rect.size.w)).abs() < 1e-6);
                }
                DockPosition::Right => {
                    assert!((s_far1 - icon_rect.loc.x).abs() < 1e-6);
                    assert!((s_near1 - (icon_rect.loc.x + icon_rect.size.w)).abs() < 1e-6);
                    assert!((sl1_top.c_min - icon_rect.loc.y).abs() < 1e-6);
                    assert!((sl1_top.c_max - (icon_rect.loc.y + icon_rect.size.h)).abs() < 1e-6);
                }
                DockPosition::Left => {
                    assert!((-s_far1 - (icon_rect.loc.x + icon_rect.size.w)).abs() < 1e-6);
                    assert!((-s_near1 - icon_rect.loc.x).abs() < 1e-6);
                    assert!((sl1_top.c_min - icon_rect.loc.y).abs() < 1e-6);
                    assert!((sl1_top.c_max - (icon_rect.loc.y + icon_rect.size.h)).abs() < 1e-6);
                }
            }

            // Monotonicity across 20 steps: s_far, s_near, and midpoint pinch factor never go backward.
            let mut prev_far = f64::NEG_INFINITY;
            let mut prev_near = f64::NEG_INFINITY;
            let mut prev_mid_width = f64::INFINITY;
            for step in 0..=20 {
                let prog = step as f64 / 20.0;
                let gp = GenieParams {
                    window_rect,
                    icon_rect,
                    dock_edge: edge,
                    progress: prog,
                };
                let (sf, sn) = genie_pull_bounds(&gp);
                assert!(sf >= prev_far - 1e-9, "{edge:?} s_far went backward at t={prog}");
                assert!(sn >= prev_near - 1e-9, "{edge:?} s_near went backward at t={prog}");
                assert!(sn > sf, "{edge:?} inverted bounds at t={prog}");
                let mid = genie_slice_at(&gp, 0.5 * (sf + sn)).expect("mid slice");
                let width = mid.c_max - mid.c_min;
                assert!(
                    width <= prev_mid_width + 1e-6,
                    "{edge:?} mid width grew at t={prog}: {width} > {prev_mid_width}"
                );
                prev_far = sf;
                prev_near = sn;
                prev_mid_width = width;
            }
        }
    }

    #[test]
    fn crossfade_alphas_always_sum_to_one() {
        for i in 0..=100 {
            let t = i as f64 / 100.0;
            let w = evaluate_crossfade(t);
            assert!(
                (w.old_alpha + w.new_alpha - 1.0).abs() < 1e-6,
                "alpha sum mismatch at t={t}: {} + {}",
                w.old_alpha,
                w.new_alpha
            );
        }
        assert!(evaluate_crossfade(0.4).old_alpha.abs() < 1e-6, "old frame gone by 40 %");
        assert!(evaluate_crossfade(0.2).old_alpha > 0.4 && evaluate_crossfade(0.2).old_alpha < 0.6);
        let w0 = evaluate_crossfade(0.0);
        assert!((w0.old_alpha - 1.0).abs() < 1e-6);
        assert!(w0.new_alpha.abs() < 1e-6);
        let w1 = evaluate_crossfade(1.0);
        assert!(w1.old_alpha.abs() < 1e-6);
        assert!((w1.new_alpha - 1.0).abs() < 1e-6);
    }

    #[test]
    fn interruptible_minimize_and_geometry_have_no_discontinuity() {
        // 1. Minimize interrupted halfway by Unminimize: progress is continuous.
        let t0 = Duration::from_millis(1000);
        let win_rect = Rectangle::new((200.0, 120.0).into(), (800.0, 560.0).into());
        let icon_rect = Rectangle::new((860.0, 1126.0).into(), (48.0, 48.0).into());
        let mut min_anim = WindowAnim::minimize(
            t0,
            win_rect,
            icon_rect,
            DockPosition::Bottom,
            MinimizeStyle::Genie,
        );
        let t_mid = t0 + WINDOW_GENIE_DURATION / 2;
        min_anim.advance(t_mid, Duration::from_millis(16));
        let p_before = min_anim.minimize_progress().expect("minimize progress");
        assert!(p_before > 0.2 && p_before < 0.8);

        let mut unmin_anim = WindowAnim::unminimize_from(
            t_mid,
            icon_rect,
            win_rect,
            DockPosition::Bottom,
            MinimizeStyle::Genie,
            p_before,
        );
        let p_after = unmin_anim.minimize_progress().expect("unminimize progress");
        assert!(
            (p_after - p_before).abs() < 1e-6,
            "minimize->unminimize discontinuity: {p_before} vs {p_after}"
        );
        unmin_anim.advance(t_mid + Duration::from_millis(400), Duration::from_millis(16));
        assert!(unmin_anim.is_finished());
        assert!(unmin_anim.minimize_progress().unwrap_or(1.0) < 1e-6);

        // 2. Geometry Maximize interrupted mid-flight by Restore: rect & roundness are continuous.
        let float_rect = Rectangle::new((200, 150).into(), (800, 500).into());
        let max_rect = Rectangle::new((0, 32).into(), (1920, 1080).into());
        let mut geo = WindowAnim::geometry_transition(
            t0,
            float_rect.to_f64(),
            max_rect,
            1.0,
            0.0,
            float_rect.size,
        );
        for step in 1..=6 {
            let now = t0 + Duration::from_millis(step * 16);
            geo.advance(now, Duration::from_millis(16));
        }
        let vis_before = geo.evaluate(max_rect, true);
        assert!(vis_before.rect.size.w > 900.0 && vis_before.rect.size.w < 1850.0);
        assert!(vis_before.roundness > 0.05 && vis_before.roundness < 0.95);

        let t_switch = t0 + Duration::from_millis(96);
        assert!(geo.retarget_geometry(t_switch, float_rect, 1.0, max_rect.size));
        let vis_after = geo.evaluate(float_rect, false);
        assert!((vis_after.rect.loc.x - vis_before.rect.loc.x).abs() < 1e-4);
        assert!((vis_after.rect.loc.y - vis_before.rect.loc.y).abs() < 1e-4);
        assert!((vis_after.rect.size.w - vis_before.rect.size.w).abs() < 1e-4);
        assert!((vis_after.rect.size.h - vis_before.rect.size.h).abs() < 1e-4);
        assert!((vis_after.roundness - vis_before.roundness).abs() < 1e-4);

        // Settles cleanly back to float_rect with roundness = 1.0.
        let mut now = t_switch;
        geo.notify_buffer_size(now, float_rect.size);
        while !geo.is_finished() && now - t_switch < Duration::from_secs(2) {
            now += Duration::from_millis(16);
            geo.advance(now, Duration::from_millis(16));
        }
        assert!(geo.is_finished());
        let settled = geo.evaluate(float_rect, false);
        assert!((settled.rect.size.w - float_rect.size.w as f64).abs() < 0.5);
        assert!((settled.roundness - 1.0).abs() < 1e-3);
    }
}
