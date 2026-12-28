//! Hot-corner pressure accumulation, absolute-pointer dwell fallback, and visual glow/flash FX.
//!
//! Relative pointing devices (mice, touchpads) accumulate unaccelerated outward motion while the
//! pointer is inside a 1 px screen corner over a 1 s sliding window. Absolute devices (tablets,
//! VM absolute pointers) fall back to a strength-proportional dwell timer. While pressure or dwell
//! builds up, a soft accent-tinted quarter-circle radial glow grows smoothly out of the corner;
//! cancelling fades it out over ~150 ms, and triggering launches a ~350 ms ease-out bloom and
//! light-wave ring.

use std::{collections::VecDeque, time::Duration};

use favor_config::{hot_corner_thresholds, HotAction, HotCorners};
use smithay::{
    backend::renderer::element::Id,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::anim::{Easing, Tween};

/// Corner activation zone thickness in logical pixels.
pub const HOT_CORNER_PX: f32 = 1.0;
/// Distance from every screen corner required to re-arm hot corners after activation.
pub const HOT_CORNER_REARM_PX: f32 = 16.0;
/// Sliding time window for accumulating outward pointer pressure.
pub const PRESSURE_WINDOW: Duration = Duration::from_secs(1);
/// Smooth fade-out duration when corner pressure is reset or expires.
pub const GLOW_FADE_DURATION: Duration = Duration::from_millis(150);
/// Duration of the activation flash & expanding light-wave ring.
pub const BURST_DURATION: Duration = Duration::from_millis(350);
/// Logical square bounding box (clipped to output size) for the corner shader quad.
pub const FX_QUAD_SIZE: i32 = 240;

const GLOW_MIN_RADIUS: f32 = 24.0;
const GLOW_MAX_RADIUS: f32 = 116.0;
const GLOW_PEAK_ALPHA: f32 = 0.36;
const BURST_MAX_GLOW_RADIUS: f32 = 205.0;
const BURST_MAX_RING_RADIUS: f32 = 215.0;
/// Exponential smoothing time constant (seconds) for jitter-free charge tracking.
const GLOW_SMOOTH_TAU_SECS: f32 = 0.045;
const EPSILON: f32 = 0.002;

/// One of the four corners of the primary output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl HotCorner {
    /// Returns the configured action for this corner.
    pub fn action(self, cfg: HotCorners) -> HotAction {
        match self {
            Self::TopLeft => cfg.top_left,
            Self::TopRight => cfg.top_right,
            Self::BottomLeft => cfg.bottom_left,
            Self::BottomRight => cfg.bottom_right,
        }
    }

    /// Detects whether `(local_x, local_y)` lies inside one of the four corner zones of an
    /// output of size `(width, height)`.
    pub fn detect(local_x: f32, local_y: f32, width: f32, height: f32, zone_px: f32) -> Option<Self> {
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        if local_x < 0.0 || local_x > width || local_y < 0.0 || local_y > height {
            return None;
        }
        let left = local_x < zone_px;
        let right = local_x >= width - zone_px;
        let top = local_y < zone_px;
        let bottom = local_y >= height - zone_px;
        match (left, right, top, bottom) {
            (true, _, true, _) => Some(Self::TopLeft),
            (_, true, true, _) => Some(Self::TopRight),
            (true, _, _, true) => Some(Self::BottomLeft),
            (_, true, _, true) => Some(Self::BottomRight),
            _ => None,
        }
    }

    /// Outward component magnitude of an unaccelerated pointer delta `(dx, dy)` pushed into
    /// this corner. Inward components are ignored (clamped to `0.0`).
    pub fn outward_delta(self, dx: f64, dy: f64) -> f32 {
        if !dx.is_finite() || !dy.is_finite() {
            return 0.0;
        }
        let (ox, oy) = match self {
            Self::TopLeft => ((-dx).max(0.0), (-dy).max(0.0)),
            Self::TopRight => (dx.max(0.0), (-dy).max(0.0)),
            Self::BottomLeft => ((-dx).max(0.0), dy.max(0.0)),
            Self::BottomRight => (dx.max(0.0), dy.max(0.0)),
        };
        ox.hypot(oy) as f32
    }

    /// Output-local logical bounding rectangle for the corner overlay quad.
    pub fn quad_area(self, output_size: Size<i32, Logical>, quad_size: i32) -> Rectangle<i32, Logical> {
        let ow = output_size.w.max(1);
        let oh = output_size.h.max(1);
        let w = quad_size.max(1).min(ow);
        let h = quad_size.max(1).min(oh);
        let loc = match self {
            Self::TopLeft => Point::from((0, 0)),
            Self::TopRight => Point::from((ow - w, 0)),
            Self::BottomLeft => Point::from((0, oh - h)),
            Self::BottomRight => Point::from((ow - w, oh - h)),
        };
        Rectangle::new(loc, Size::from((w, h)))
    }

    /// Position of the exact screen corner vertex in quad-local logical coordinates.
    pub fn origin_in_quad(self, quad_size: Size<i32, Logical>) -> [f32; 2] {
        let w = quad_size.w.max(1) as f32;
        let h = quad_size.h.max(1) as f32;
        match self {
            Self::TopLeft => [0.0, 0.0],
            Self::TopRight => [w, 0.0],
            Self::BottomLeft => [0.0, h],
            Self::BottomRight => [w, h],
        }
    }
}

/// Outcome returned from [`HotCornerController::on_motion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotCornerMotionResult {
    None,
    /// Corner activated immediately (pressure threshold met or zero-strength touch).
    Triggered {
        corner: HotCorner,
        action: HotAction,
    },
    /// Absolute pointer entered a corner; caller should arm a one-shot dwell timer.
    ArmDwell {
        corner: HotCorner,
        action: HotAction,
        delay: Duration,
    },
    /// Cancel any previously armed absolute dwell timer.
    CancelDwell,
}

/// Per-frame uniforms and geometry for rendering the hot-corner GLES shader.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HotCornerFxSample {
    pub corner: HotCorner,
    pub area: Rectangle<i32, Logical>,
    pub origin_in_quad: [f32; 2],
    pub glow_radius: f32,
    pub glow_alpha: f32,
    pub ring_radius: f32,
    pub ring_width: f32,
    pub ring_alpha: f32,
}

#[derive(Debug, Clone, Copy)]
struct DwellState {
    corner: HotCorner,
    action: HotAction,
    started: Duration,
    duration: Duration,
}

#[derive(Debug, Clone, Copy)]
struct BurstState {
    corner: HotCorner,
    start: Duration,
    start_radius: f32,
    start_alpha: f32,
    progress: f32,
}

/// State machine for hot-corner pressure/dwell detection and corner glow/flash animation.
#[derive(Debug)]
pub struct HotCornerController {
    element_id: Id,
    armed: bool,
    active_corner: Option<HotCorner>,
    samples: VecDeque<(Duration, f32)>,
    pressure_sum: f32,
    last_threshold_px: f32,
    dwell: Option<DwellState>,

    visual_corner: Option<HotCorner>,
    glow_level: f32,
    glow_target: f32,
    glow_fade: Option<Tween>,
    burst: Option<BurstState>,
    last_tick: Option<Duration>,
}

impl Default for HotCornerController {
    fn default() -> Self {
        Self::new()
    }
}

impl HotCornerController {
    pub fn new() -> Self {
        Self {
            element_id: Id::new(),
            armed: true,
            active_corner: None,
            samples: VecDeque::new(),
            pressure_sum: 0.0,
            last_threshold_px: 120.0,
            dwell: None,
            visual_corner: None,
            glow_level: 0.0,
            glow_target: 0.0,
            glow_fade: None,
            burst: None,
            last_tick: None,
        }
    }

    pub fn element_id(&self) -> &Id {
        &self.element_id
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    pub fn accumulated_pressure(&self) -> f32 {
        self.pressure_sum
    }

    pub fn glow_level(&self) -> f32 {
        self.glow_level
    }

    pub fn is_burst_active(&self) -> bool {
        self.burst.is_some()
    }

    /// True if any corner glow or activation burst is currently visible on screen.
    pub fn is_visible(&self, animations_enabled: bool) -> bool {
        if !animations_enabled {
            return false;
        }
        self.burst.is_some() || (self.visual_corner.is_some() && self.glow_level > EPSILON)
    }

    /// True while visual animation frames must keep advancing (zero redraws at rest).
    pub fn is_animating(&self, animations_enabled: bool) -> bool {
        if !animations_enabled {
            return false;
        }
        self.burst.is_some()
            || self.dwell.is_some()
            || self.glow_fade.is_some_and(|t| !t.is_finished())
            || (self.glow_target - self.glow_level).abs() > EPSILON
    }

    /// Time until the oldest pressure sample leaves the 1 s sliding window, if any.
    pub fn next_decay_delay(&self, now: Duration) -> Option<Duration> {
        let &(oldest, _) = self.samples.front()?;
        let expires_at = oldest.saturating_add(PRESSURE_WINDOW);
        Some(expires_at.saturating_sub(now))
    }

    /// Handles a pointer motion event in primary-output-local coordinates.
    ///
    /// Pass `delta_unaccel = Some((dx, dy))` for relative devices (mice/touchpads) and `None` for
    /// absolute devices (tablets, VM absolute pointers).
    #[allow(clippy::too_many_arguments)]
    pub fn on_motion(
        &mut self,
        local_x: f32,
        local_y: f32,
        output_w: f32,
        output_h: f32,
        delta_unaccel: Option<(f64, f64)>,
        enabled: bool,
        corners: HotCorners,
        strength: u32,
        suppressed: bool,
        animations_enabled: bool,
        now: Duration,
    ) -> HotCornerMotionResult {
        if !enabled {
            return self.reset_charge(now, animations_enabled);
        }

        let detected = HotCorner::detect(local_x, local_y, output_w, output_h, HOT_CORNER_PX);
        let active_target = detected.and_then(|c| {
            let act = c.action(corners);
            (act != HotAction::None).then_some((c, act))
        });

        let Some((corner, action)) = active_target else {
            let res = self.reset_charge(now, animations_enabled);
            let outside_output =
                local_x < 0.0 || local_x > output_w || local_y < 0.0 || local_y > output_h;
            let dx = local_x.min(output_w - local_x);
            let dy = local_y.min(output_h - local_y);
            if outside_output || dx > HOT_CORNER_REARM_PX || dy > HOT_CORNER_REARM_PX {
                self.armed = true;
            }
            return res;
        };

        if !self.armed || suppressed {
            return self.reset_charge(now, animations_enabled);
        }

        // Switching directly between different corners resets the previous corner's charge.
        if self.active_corner.is_some_and(|prev| prev != corner) {
            self.clear_samples();
            self.dwell = None;
            self.glow_level = 0.0;
            self.glow_target = 0.0;
            self.glow_fade = None;
        }
        self.active_corner = Some(corner);

        let thresholds = hot_corner_thresholds(strength);
        self.last_threshold_px = thresholds.pressure_px;

        // Strength 0: trigger immediately on touching the corner for both relative and absolute.
        if thresholds.pressure_px <= 0.0 || (delta_unaccel.is_none() && thresholds.dwell_delay.is_zero()) {
            self.trigger_now(corner, now, animations_enabled);
            return HotCornerMotionResult::Triggered { corner, action };
        }

        if let Some((dx, dy)) = delta_unaccel {
            let had_dwell = self.dwell.take().is_some();
            let evicted = self.evict_expired_samples(now);
            let outward = corner.outward_delta(dx, dy);
            if outward > 0.0 {
                self.samples.push_back((now, outward));
                self.pressure_sum += outward;
            }

            if self.pressure_sum >= thresholds.pressure_px {
                self.trigger_now(corner, now, animations_enabled);
                return HotCornerMotionResult::Triggered { corner, action };
            }

            if animations_enabled {
                if self.samples.is_empty() {
                    if evicted {
                        self.start_fade_out(now, true);
                    }
                } else {
                    let frac = (self.pressure_sum / thresholds.pressure_px).clamp(0.0, 1.0);
                    self.visual_corner = Some(corner);
                    self.glow_fade = None;
                    self.glow_target = frac;
                }
            } else {
                self.clear_visuals();
            }

            if had_dwell {
                HotCornerMotionResult::CancelDwell
            } else {
                HotCornerMotionResult::None
            }
        } else {
            // Absolute device fallback: arm a strength-proportional dwell timer once per entry.
            self.clear_samples();
            if self.dwell.is_some_and(|d| d.corner == corner) {
                return HotCornerMotionResult::None;
            }
            let delay = thresholds.dwell_delay;
            self.dwell = Some(DwellState {
                corner,
                action,
                started: now,
                duration: delay,
            });
            if animations_enabled {
                self.visual_corner = Some(corner);
                self.glow_fade = None;
                self.glow_target = 0.0;
            } else {
                self.clear_visuals();
            }
            HotCornerMotionResult::ArmDwell {
                corner,
                action,
                delay,
            }
        }
    }

    /// Called when the compositor's absolute-device dwell timer fires.
    /// Returns the action to run if the dwell is still valid and not suppressed.
    pub fn on_dwell_timeout(
        &mut self,
        suppressed: bool,
        animations_enabled: bool,
        now: Duration,
    ) -> Option<(HotCorner, HotAction)> {
        let dwell = self.dwell.take()?;
        if suppressed || !self.armed || self.active_corner != Some(dwell.corner) {
            self.start_fade_out(now, animations_enabled);
            return None;
        }
        if animations_enabled {
            self.glow_level = self.glow_level.max(0.85);
        }
        self.trigger_now(dwell.corner, now, animations_enabled);
        Some((dwell.corner, dwell.action))
    }

    /// Cancels in-progress pressure/dwell (e.g. when entering lock screen, power menu, or
    /// screenshot UI). Preserves an already-running activation burst unless `clear_burst` is true.
    pub fn cancel(&mut self, now: Duration, animations_enabled: bool, clear_burst: bool) {
        self.reset_charge(now, animations_enabled);
        if clear_burst || !animations_enabled {
            self.burst = None;
        }
        if !animations_enabled {
            self.clear_visuals();
        }
    }

    /// Advances pressure expiry, smooth glow tracking/fade, and burst animation at timestamp `now`.
    /// Returns `true` if visual state changed and a repaint is needed.
    pub fn tick(&mut self, now: Duration, animations_enabled: bool) -> bool {
        let mut changed = false;

        if self.evict_expired_samples(now) {
            if self.samples.is_empty() {
                if self.glow_level > EPSILON && animations_enabled {
                    self.start_fade_out(now, true);
                    changed = true;
                } else {
                    self.glow_target = 0.0;
                    self.glow_level = 0.0;
                    if self.burst.is_none() {
                        self.visual_corner = None;
                    }
                }
            } else if self.last_threshold_px > 0.0 {
                self.glow_target = (self.pressure_sum / self.last_threshold_px).clamp(0.0, 1.0);
                changed = true;
            }
        }

        if !animations_enabled {
            if self.glow_level > 0.0
                || self.glow_fade.is_some()
                || self.burst.is_some()
                || self.visual_corner.is_some()
            {
                self.clear_visuals();
                return true;
            }
            return false;
        }

        if let Some(dwell) = self.dwell {
            let frac = if dwell.duration.is_zero() {
                1.0
            } else {
                (now.saturating_sub(dwell.started).as_secs_f32() / dwell.duration.as_secs_f32())
                    .clamp(0.0, 1.0)
            };
            if (frac - self.glow_target).abs() > EPSILON {
                self.glow_target = frac;
                changed = true;
            }
        }

        if let Some(ref mut fade) = self.glow_fade {
            if fade.advance(now) {
                changed = true;
            }
            self.glow_level = fade.value().clamp(0.0, 1.0) as f32;
            if fade.is_finished() {
                self.glow_fade = None;
                self.glow_level = 0.0;
                if self.burst.is_none() {
                    self.visual_corner = None;
                }
                changed = true;
            }
        } else if (self.glow_target - self.glow_level).abs() > EPSILON {
            let dt = self
                .last_tick
                .map(|prev| now.saturating_sub(prev).as_secs_f32().min(0.05))
                .unwrap_or(1.0 / 60.0);
            let k = 1.0 - (-dt / GLOW_SMOOTH_TAU_SECS).exp();
            self.glow_level += (self.glow_target - self.glow_level) * k;
            if (self.glow_target - self.glow_level).abs() <= EPSILON {
                self.glow_level = self.glow_target;
                if self.glow_level <= EPSILON && self.dwell.is_none() && self.samples.is_empty() {
                    self.glow_level = 0.0;
                    if self.burst.is_none() {
                        self.visual_corner = None;
                    }
                }
            }
            changed = true;
        }

        if let Some(ref mut burst) = self.burst {
            let elapsed = now.saturating_sub(burst.start);
            if elapsed >= BURST_DURATION {
                self.burst = None;
                if self.glow_level <= EPSILON {
                    self.visual_corner = None;
                }
                changed = true;
            } else {
                let p = (elapsed.as_secs_f32() / BURST_DURATION.as_secs_f32()).clamp(0.0, 1.0);
                if (p - burst.progress).abs() > 1e-4 {
                    burst.progress = p;
                    changed = true;
                }
            }
        }

        if self.is_animating(true) {
            self.last_tick = Some(now);
        } else {
            self.last_tick = None;
        }

        changed
    }

    /// Samples shader parameters for the primary output when the effect is visible.
    pub fn sample(
        &self,
        output_size: Size<i32, Logical>,
        animations_enabled: bool,
    ) -> Option<HotCornerFxSample> {
        if !animations_enabled {
            return None;
        }
        if let Some(burst) = self.burst {
            let t = burst.progress.clamp(0.0, 1.0);
            let ease = Easing::EaseOutCubic.apply(f64::from(t)) as f32;
            let glow_radius =
                burst.start_radius + (BURST_MAX_GLOW_RADIUS - burst.start_radius) * ease;
            let peak_alpha = (burst.start_alpha.max(0.32) * 1.18).min(0.44);
            let glow_alpha = peak_alpha * (1.0 - t).powf(1.85);

            let ring_start = burst.start_radius * 0.40;
            let ring_ease = 1.0 - (1.0 - t).powf(2.6);
            let ring_radius = ring_start + (BURST_MAX_RING_RADIUS - ring_start) * ring_ease;
            let ring_width = 9.0 + 13.0 * t;
            let ring_env = smoothstep_f32(0.0, 0.10, t) * (1.0 - t).powf(1.7);
            let ring_alpha = 0.40 * ring_env;

            if glow_alpha <= 0.002 && ring_alpha <= 0.002 {
                return None;
            }
            let area = burst.corner.quad_area(output_size, FX_QUAD_SIZE);
            let origin_in_quad = burst.corner.origin_in_quad(area.size);
            return Some(HotCornerFxSample {
                corner: burst.corner,
                area,
                origin_in_quad,
                glow_radius,
                glow_alpha,
                ring_radius,
                ring_width,
                ring_alpha,
            });
        }

        let corner = self.visual_corner?;
        let p = self.glow_level.clamp(0.0, 1.0);
        if p <= EPSILON {
            return None;
        }
        let (glow_radius, glow_alpha) = charge_glow_params(p);
        let area = corner.quad_area(output_size, FX_QUAD_SIZE);
        let origin_in_quad = corner.origin_in_quad(area.size);
        Some(HotCornerFxSample {
            corner,
            area,
            origin_in_quad,
            glow_radius,
            glow_alpha,
            ring_radius: 0.0,
            ring_width: 1.0,
            ring_alpha: 0.0,
        })
    }

    fn trigger_now(&mut self, corner: HotCorner, now: Duration, animations_enabled: bool) {
        let (start_radius, start_alpha) = if self.glow_level > EPSILON {
            let (r, a) = charge_glow_params(self.glow_level.clamp(0.0, 1.0));
            (r.max(52.0), a)
        } else {
            (52.0, 0.34)
        };
        self.armed = false;
        self.active_corner = None;
        self.clear_samples();
        self.dwell = None;
        self.glow_level = 0.0;
        self.glow_target = 0.0;
        self.glow_fade = None;
        if animations_enabled {
            self.visual_corner = Some(corner);
            self.burst = Some(BurstState {
                corner,
                start: now,
                start_radius,
                start_alpha,
                progress: 0.0,
            });
            self.last_tick = Some(now);
        } else {
            self.clear_visuals();
        }
    }

    fn reset_charge(&mut self, now: Duration, animations_enabled: bool) -> HotCornerMotionResult {
        let had_dwell = self.dwell.take().is_some();
        self.active_corner = None;
        self.clear_samples();
        self.start_fade_out(now, animations_enabled);
        if had_dwell {
            HotCornerMotionResult::CancelDwell
        } else {
            HotCornerMotionResult::None
        }
    }

    fn start_fade_out(&mut self, now: Duration, animations_enabled: bool) {
        self.glow_target = 0.0;
        if !animations_enabled {
            self.glow_level = 0.0;
            self.glow_fade = None;
            if self.burst.is_none() {
                self.visual_corner = None;
            }
            return;
        }
        if self.glow_level > EPSILON && self.glow_fade.is_none() {
            self.glow_fade = Some(Tween::new(
                now,
                GLOW_FADE_DURATION,
                f64::from(self.glow_level),
                0.0,
                Easing::EaseOutCubic,
            ));
        } else if self.glow_level <= EPSILON {
            self.glow_level = 0.0;
            self.glow_fade = None;
            if self.burst.is_none() {
                self.visual_corner = None;
            }
        }
    }

    fn clear_samples(&mut self) {
        self.samples.clear();
        self.pressure_sum = 0.0;
    }

    fn clear_visuals(&mut self) {
        self.visual_corner = None;
        self.glow_level = 0.0;
        self.glow_target = 0.0;
        self.glow_fade = None;
        self.burst = None;
        self.last_tick = None;
    }

    fn evict_expired_samples(&mut self, now: Duration) -> bool {
        let mut evicted = false;
        while let Some(&(ts, _)) = self.samples.front() {
            if now.saturating_sub(ts) >= PRESSURE_WINDOW {
                self.samples.pop_front();
                evicted = true;
            } else {
                break;
            }
        }
        if evicted {
            self.pressure_sum = self.samples.iter().map(|&(_, d)| d).sum();
        }
        evicted
    }
}

fn charge_glow_params(p: f32) -> (f32, f32) {
    let p = p.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - p) * (1.0 - p);
    let radius = GLOW_MIN_RADIUS + (GLOW_MAX_RADIUS - GLOW_MIN_RADIUS) * eased;
    let alpha = GLOW_PEAK_ALPHA * p.powf(0.85);
    (radius, alpha)
}

#[inline]
fn smoothstep_f32(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() < 1e-6 {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_corners() -> HotCorners {
        HotCorners {
            top_left: HotAction::Overview,
            top_right: HotAction::QuickSettings,
            bottom_left: HotAction::Apps,
            bottom_right: HotAction::ShowDesktop,
        }
    }

    #[test]
    fn accumulates_outward_pressure_and_triggers_once_until_rearmed() {
        let mut hc = HotCornerController::new();
        let corners = default_corners();
        let (w, h) = (1920.0, 1080.0);

        // Default strength 40 -> 120 px threshold.
        let r1 = hc.on_motion(0.0, 0.0, w, h, Some((-50.0, 0.0)), true, corners, 40, false, true, Duration::from_millis(100));
        assert_eq!(r1, HotCornerMotionResult::None);
        assert!((hc.accumulated_pressure() - 50.0).abs() < 1e-3);

        let r2 = hc.on_motion(0.0, 0.0, w, h, Some((0.0, -40.0)), true, corners, 40, false, true, Duration::from_millis(200));
        assert_eq!(r2, HotCornerMotionResult::None);
        assert!((hc.accumulated_pressure() - 90.0).abs() < 1e-3);

        // Diagonal push: hypot(30, 40) = 50 -> total 140 >= 120 -> triggers!
        let r3 = hc.on_motion(0.0, 0.0, w, h, Some((-30.0, -40.0)), true, corners, 40, false, true, Duration::from_millis(300));
        assert_eq!(
            r3,
            HotCornerMotionResult::Triggered {
                corner: HotCorner::TopLeft,
                action: HotAction::Overview,
            }
        );
        assert!(!hc.is_armed());
        assert!(hc.is_burst_active());

        // Further pushing while disarmed does not re-trigger.
        let r4 = hc.on_motion(0.0, 0.0, w, h, Some((-200.0, -200.0)), true, corners, 40, false, true, Duration::from_millis(350));
        assert_eq!(r4, HotCornerMotionResult::None);

        // Moving 10 px away is within HOT_CORNER_REARM_PX (16) -> still disarmed.
        hc.on_motion(10.0, 10.0, w, h, Some((10.0, 10.0)), true, corners, 40, false, true, Duration::from_millis(400));
        assert!(!hc.is_armed());

        // Moving past HOT_CORNER_REARM_PX re-arms.
        hc.on_motion(25.0, 10.0, w, h, Some((15.0, 0.0)), true, corners, 40, false, true, Duration::from_millis(450));
        assert!(hc.is_armed());
    }

    #[test]
    fn ignores_inward_movement_for_all_four_corners() {
        assert_eq!(HotCorner::TopLeft.outward_delta(20.0, 30.0), 0.0);
        assert!((HotCorner::TopLeft.outward_delta(-30.0, 15.0) - 30.0).abs() < 1e-4);

        assert_eq!(HotCorner::TopRight.outward_delta(-20.0, 30.0), 0.0);
        assert!((HotCorner::TopRight.outward_delta(30.0, -40.0) - 50.0).abs() < 1e-4);

        assert_eq!(HotCorner::BottomLeft.outward_delta(20.0, -30.0), 0.0);
        assert!((HotCorner::BottomLeft.outward_delta(-15.0, 20.0) - 25.0).abs() < 1e-4);

        assert_eq!(HotCorner::BottomRight.outward_delta(-10.0, -10.0), 0.0);
        assert!((HotCorner::BottomRight.outward_delta(6.0, 8.0) - 10.0).abs() < 1e-4);

        // Inward delta while staying in top-left corner does not accumulate pressure.
        let mut hc = HotCornerController::new();
        let corners = default_corners();
        let res = hc.on_motion(0.5, 0.5, 1920.0, 1080.0, Some((25.0, 25.0)), true, corners, 40, false, true, Duration::from_millis(100));
        assert_eq!(res, HotCornerMotionResult::None);
        assert_eq!(hc.accumulated_pressure(), 0.0);
    }

    #[test]
    fn pressure_decays_after_one_second_and_resets_on_leave() {
        let mut hc = HotCornerController::new();
        let corners = default_corners();
        let (w, h) = (1920.0, 1080.0);

        // Accumulate 80 px at t = 1000 ms (below 120 px threshold).
        hc.on_motion(0.0, 0.0, w, h, Some((-80.0, 0.0)), true, corners, 40, false, true, Duration::from_millis(1000));
        assert!((hc.accumulated_pressure() - 80.0).abs() < 1e-3);
        hc.tick(Duration::from_millis(1150), true);
        assert!(hc.glow_level() > 0.1);

        // At t = 2000 ms (1 s elapsed), the sample expires and glow starts fading out.
        assert!(hc.tick(Duration::from_millis(2000), true));
        assert_eq!(hc.accumulated_pressure(), 0.0);

        // Another 80 px push after expiry starts fresh (80 < 120 -> does not trigger).
        let r = hc.on_motion(0.0, 0.0, w, h, Some((-80.0, 0.0)), true, corners, 40, false, true, Duration::from_millis(2050));
        assert_eq!(r, HotCornerMotionResult::None);
        assert!((hc.accumulated_pressure() - 80.0).abs() < 1e-3);

        // Leaving the corner resets accumulated pressure immediately and fades glow over ~150 ms.
        hc.tick(Duration::from_millis(2150), true);
        assert!(hc.glow_level() > 0.1);
        hc.on_motion(40.0, 40.0, w, h, Some((40.0, 40.0)), true, corners, 40, false, true, Duration::from_millis(2200));
        assert_eq!(hc.accumulated_pressure(), 0.0);
        assert!(hc.is_visible(true));

        // After 150 ms fade completes, effect is invisible and idle (zero redraws).
        hc.tick(Duration::from_millis(2360), true);
        assert!(!hc.is_visible(true));
        assert!(!hc.is_animating(true));
    }

    #[test]
    fn absolute_pointer_uses_strength_proportional_dwell_fallback() {
        let mut hc = HotCornerController::new();
        let corners = default_corners();
        let (w, h) = (1920.0, 1080.0);

        // Strength 40 -> 200 ms dwell.
        let r = hc.on_motion(1919.5, 0.2, w, h, None, true, corners, 40, false, true, Duration::from_millis(500));
        assert_eq!(
            r,
            HotCornerMotionResult::ArmDwell {
                corner: HotCorner::TopRight,
                action: HotAction::QuickSettings,
                delay: Duration::from_millis(200),
            }
        );
        // Repeated absolute event in the same corner keeps existing dwell armed.
        let r_dup = hc.on_motion(1919.8, 0.1, w, h, None, true, corners, 40, false, true, Duration::from_millis(550));
        assert_eq!(r_dup, HotCornerMotionResult::None);

        // Leaving before timeout cancels dwell.
        let r_leave = hc.on_motion(1800.0, 50.0, w, h, None, true, corners, 40, false, true, Duration::from_millis(600));
        assert_eq!(r_leave, HotCornerMotionResult::CancelDwell);
        assert_eq!(hc.on_dwell_timeout(false, true, Duration::from_millis(700)), None);

        // Re-enter and let dwell timer fire.
        let r2 = hc.on_motion(1919.5, 0.2, w, h, None, true, corners, 100, false, true, Duration::from_millis(1000));
        assert_eq!(
            r2,
            HotCornerMotionResult::ArmDwell {
                corner: HotCorner::TopRight,
                action: HotAction::QuickSettings,
                delay: Duration::from_millis(600),
            }
        );
        let fired = hc.on_dwell_timeout(false, true, Duration::from_millis(1600));
        assert_eq!(fired, Some((HotCorner::TopRight, HotAction::QuickSettings)));
        assert!(!hc.is_armed());
        assert!(hc.is_burst_active());
    }

    #[test]
    fn zero_strength_triggers_immediately_and_animations_off_hides_fx() {
        let mut hc = HotCornerController::new();
        let corners = default_corners();
        let (w, h) = (1920.0, 1080.0);

        // Strength 0 with animations disabled -> triggers immediately, zero visuals.
        let r = hc.on_motion(0.0, 0.0, w, h, None, true, corners, 0, false, false, Duration::from_millis(100));
        assert_eq!(
            r,
            HotCornerMotionResult::Triggered {
                corner: HotCorner::TopLeft,
                action: HotAction::Overview,
            }
        );
        assert!(!hc.is_visible(false));
        assert!(!hc.is_animating(false));
        assert!(hc.sample(Size::from((1920, 1080)), false).is_none());

        // Re-arm and test burst lifecycle with animations enabled.
        hc.on_motion(100.0, 100.0, w, h, Some((100.0, 100.0)), true, corners, 0, false, true, Duration::from_millis(200));
        let r2 = hc.on_motion(0.0, 0.0, w, h, Some((0.0, 0.0)), true, corners, 0, false, true, Duration::from_millis(300));
        assert_eq!(
            r2,
            HotCornerMotionResult::Triggered {
                corner: HotCorner::TopLeft,
                action: HotAction::Overview,
            }
        );
        assert!(hc.tick(Duration::from_millis(450), true));
        let sample = hc.sample(Size::from((1920, 1080)), true).expect("burst visible");
        assert!(sample.glow_alpha > 0.0);
        assert!(sample.ring_alpha > 0.0);

        // After 350 ms, burst completes and returns to idle.
        assert!(hc.tick(Duration::from_millis(700), true));
        assert!(!hc.is_visible(true));
        assert!(!hc.is_animating(true));
        assert!(hc.sample(Size::from((1920, 1080)), true).is_none());
    }
}
