use std::time::Duration;

use smithay::utils::{Logical, Point, Rectangle, Size};

/// Duration of the window open/close animation (220 ms).
pub const WINDOW_OPEN_CLOSE_DURATION: Duration = Duration::from_millis(220);
/// Duration of the window minimize/unminimize animation (240 ms).
pub const WINDOW_MINIMIZE_DURATION: Duration = Duration::from_millis(240);
/// Starting scale for window open (and ending scale for close).
pub const WINDOW_OPEN_START_SCALE: f64 = 0.92;
/// Ending scale for window minimize toward the dock.
pub const WINDOW_MINIMIZE_END_SCALE: f64 = 0.16;

/// Maximum timestep fed into spring integration per frame to remain stable after hiccups.
const MAX_DT_SECS: f64 = 0.05;
/// Substep size for RK4 spring integration.
const MAX_SUBSTEP_SECS: f64 = 0.008;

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
        let finished = duration.is_zero();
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

    /// Snappy critically damped spring settling in ~240 ms for window geometry transitions.
    pub const fn geometry() -> Self {
        Self {
            stiffness: 720.0,
            damping: 53.67,
            epsilon_pos: 0.5,
            epsilon_vel: 1.0,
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
        if !animate || ((self.target - self.value).abs() <= self.params.epsilon_pos && self.velocity.abs() <= self.params.epsilon_vel) {
            self.value = target;
            self.velocity = 0.0;
            self.settled = true;
        } else {
            self.settled = false;
        }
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
    // Only carry momentum moving toward the target; discard outward momentum (e.g. rubber-band).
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
        Self {
            x: Spring1D::new(from.loc.x as f64, to.loc.x as f64, params),
            y: Spring1D::new(from.loc.y as f64, to.loc.y as f64, params),
            w: Spring1D::new(from.size.w as f64, to.size.w as f64, params),
            h: Spring1D::new(from.size.h as f64, to.size.h as f64, params),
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
        self.w.set_target(target.size.w as f64, animate);
        self.h.set_target(target.size.h as f64, animate);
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

/// Visual transform evaluated for a window on a given frame.
#[derive(Debug, Clone, Copy)]
pub struct WindowVisualTransform {
    /// Target visual rectangle in logical compositor coordinates.
    pub rect: Rectangle<f64, Logical>,
    /// Opacity multiplier in `0.0..=1.0`.
    pub alpha: f32,
}

impl WindowVisualTransform {
    pub fn identity(rect: Rectangle<i32, Logical>) -> Self {
        Self {
            rect: rect.to_f64(),
            alpha: 1.0,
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
    Open(Tween),
    Minimize {
        tween: Tween,
        from_rect: Rectangle<i32, Logical>,
        dock_point: Point<f64, Logical>,
    },
    Unminimize {
        tween: Tween,
        dock_point: Point<f64, Logical>,
        to_rect: Rectangle<i32, Logical>,
    },
    Geometry(SpringRect),
}

impl WindowAnim {
    pub fn open(now: Duration) -> Self {
        Self::Open(Tween::new(
            now,
            WINDOW_OPEN_CLOSE_DURATION,
            0.0,
            1.0,
            Easing::EaseOutCubic,
        ))
    }

    pub fn minimize(now: Duration, from_rect: Rectangle<i32, Logical>, dock_point: Point<f64, Logical>) -> Self {
        Self::Minimize {
            tween: Tween::new(now, WINDOW_MINIMIZE_DURATION, 0.0, 1.0, Easing::EaseInCubic),
            from_rect,
            dock_point,
        }
    }

    pub fn unminimize(now: Duration, dock_point: Point<f64, Logical>, to_rect: Rectangle<i32, Logical>) -> Self {
        Self::Unminimize {
            tween: Tween::new(now, WINDOW_MINIMIZE_DURATION, 0.0, 1.0, Easing::EaseOutCubic),
            dock_point,
            to_rect,
        }
    }

    pub fn geometry(from: Rectangle<i32, Logical>, to: Rectangle<i32, Logical>) -> Self {
        Self::Geometry(SpringRect::new(from, to, SpringParams::geometry()))
    }

    pub fn advance(&mut self, now: Duration, dt: Duration) -> bool {
        match self {
            WindowAnim::Open(tween) => tween.advance(now),
            WindowAnim::Minimize { tween, .. } => tween.advance(now),
            WindowAnim::Unminimize { tween, .. } => tween.advance(now),
            WindowAnim::Geometry(spring) => spring.advance(dt),
        }
    }

    pub fn is_finished(&self) -> bool {
        match self {
            WindowAnim::Open(tween) => tween.is_finished(),
            WindowAnim::Minimize { tween, .. } => tween.is_finished(),
            WindowAnim::Unminimize { tween, .. } => tween.is_finished(),
            WindowAnim::Geometry(spring) => spring.is_settled(),
        }
    }

    /// Evaluate the current visual rect and alpha relative to the window's logical frame rect.
    pub fn evaluate(&self, current_rect: Rectangle<i32, Logical>) -> WindowVisualTransform {
        match self {
            WindowAnim::Open(tween) => {
                let p = tween.value();
                let scale = WINDOW_OPEN_START_SCALE + (1.0 - WINDOW_OPEN_START_SCALE) * p;
                scaled_centered_transform(current_rect, scale, p as f32)
            }
            WindowAnim::Minimize {
                tween,
                from_rect,
                dock_point,
            } => {
                let p = tween.value();
                dock_transform(*from_rect, *dock_point, p)
            }
            WindowAnim::Unminimize {
                tween,
                dock_point,
                to_rect,
            } => {
                let p = tween.value();
                dock_transform(*to_rect, *dock_point, 1.0 - p)
            }
            WindowAnim::Geometry(spring) => WindowVisualTransform {
                rect: spring.rect_f64(),
                alpha: 1.0,
            },
        }
    }
}

/// Evaluate scale + alpha for a closing window (`progress`: 0.0 -> 1.0).
pub fn evaluate_close_transform(rect: Rectangle<i32, Logical>, progress: f64) -> WindowVisualTransform {
    let inv = (1.0 - progress).clamp(0.0, 1.0);
    let scale = WINDOW_OPEN_START_SCALE + (1.0 - WINDOW_OPEN_START_SCALE) * inv;
    scaled_centered_transform(rect, scale, inv as f32)
}

fn scaled_centered_transform(rect: Rectangle<i32, Logical>, scale: f64, alpha: f32) -> WindowVisualTransform {
    let w = (rect.size.w as f64 * scale).max(1.0);
    let h = (rect.size.h as f64 * scale).max(1.0);
    let cx = rect.loc.x as f64 + rect.size.w as f64 * 0.5;
    let cy = rect.loc.y as f64 + rect.size.h as f64 * 0.5;
    WindowVisualTransform {
        rect: Rectangle::new(Point::from((cx - w * 0.5, cy - h * 0.5)), Size::from((w, h))),
        alpha: alpha.clamp(0.0, 1.0),
    }
}

fn dock_transform(
    window_rect: Rectangle<i32, Logical>,
    dock_point: Point<f64, Logical>,
    t: f64,
) -> WindowVisualTransform {
    let t = t.clamp(0.0, 1.0);
    let scale = 1.0 + (WINDOW_MINIMIZE_END_SCALE - 1.0) * t;
    let w = (window_rect.size.w as f64 * scale).max(1.0);
    let h = (window_rect.size.h as f64 * scale).max(1.0);

    let from_cx = window_rect.loc.x as f64 + window_rect.size.w as f64 * 0.5;
    let from_cy = window_rect.loc.y as f64 + window_rect.size.h as f64 * 0.5;
    let cx = from_cx + (dock_point.x - from_cx) * t;
    let cy = from_cy + (dock_point.y - from_cy) * t;

    let alpha = (1.0 - t).clamp(0.0, 1.0) as f32;

    WindowVisualTransform {
        rect: Rectangle::new(Point::from((cx - w * 0.5, cy - h * 0.5)), Size::from((w, h))),
        alpha,
    }
}

#[cfg(test)]
mod tests {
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
    fn tween_open_and_close_bounds() {
        let start = Duration::from_millis(1000);
        let mut tween = Tween::new(start, WINDOW_OPEN_CLOSE_DURATION, 0.0, 1.0, Easing::EaseOutCubic);
        assert!(!tween.is_finished());
        assert!((tween.value() - 0.0).abs() < 1e-6);

        tween.advance(start + Duration::from_millis(110));
        assert!(tween.value() > 0.5 && tween.value() < 1.0);

        tween.advance(start + WINDOW_OPEN_CLOSE_DURATION);
        assert!(tween.is_finished());
        assert!((tween.value() - 1.0).abs() < 1e-6);

        let rect = Rectangle::new((100, 100).into(), (800, 600).into());
        let close_start = evaluate_close_transform(rect, 0.0);
        assert!((close_start.alpha - 1.0).abs() < 1e-6);
        assert!((close_start.rect.size.w - 800.0).abs() < 1e-3);

        let close_end = evaluate_close_transform(rect, 1.0);
        assert!((close_end.alpha - 0.0).abs() < 1e-6);
        assert!((close_end.rect.size.w - 800.0 * WINDOW_OPEN_START_SCALE).abs() < 1e-2);
    }
}
