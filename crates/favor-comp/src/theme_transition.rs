//! Circular-reveal theme transition state machine and pure geometry/easing helpers.
//!
//! When switching between light and dark themes on GLES with animations enabled, the compositor
//! captures an offscreen GPU snapshot of each output in the *old* theme before applying the new
//! theme, then composites that snapshot over the new frame while cutting out an expanding,
//! soft-feathered circle edged with a luminous accent rim.

use std::{collections::HashMap, time::Duration};

use favor_config::Accent;
use favor_shell::desktop::RectF;
use smithay::{
    backend::renderer::{element::Id, gles::GlesTexture, ContextId},
    utils::{Logical, Physical, Point, Rectangle, Size},
};

use crate::anim::{smoothstep, Easing};

/// Longest wait for the old-theme snapshots before the theme is applied without the reveal.
pub const CAPTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1000);
/// Total duration of the circular reveal (~900 ms, cubic ease-in-out).
pub const THEME_REVEAL_DURATION: Duration = Duration::from_millis(900);
/// Soft feather width along the expanding circle boundary (logical pixels).
pub const THEME_REVEAL_FEATHER_LOGICAL_PX: f32 = 48.0;
/// Fallback normalized origin when toggled from Control Center (top-right).
pub const CONTROL_REVEAL_CENTER: [f32; 2] = [0.88, 0.06];
/// Normalized "sun" origin used for automatic sun-schedule and external `favor.toml` switches.
pub const SUN_REVEAL_CENTER: [f32; 2] = [0.82, 0.12];

/// Captured offscreen GPU snapshot of one output rendered in the previous theme.
#[derive(Debug, Clone)]
pub struct OutputThemeSnapshot {
    pub id: Id,
    pub context_id: ContextId<GlesTexture>,
    pub texture: GlesTexture,
    pub phys_size: Size<i32, Physical>,
}

/// Per-frame logical-pixel shader uniforms for one output's circular reveal overlay.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeRevealUniforms {
    pub size_log: [f32; 2],
    pub center_log: [f32; 2],
    pub radius_log: f32,
    pub feather_log: f32,
    pub ring_color: [f32; 4],
    pub ring_alpha: f32,
}

/// Compositor-level state machine for the circular-reveal theme transition.
#[derive(Debug, Default)]
pub enum ThemeTransition {
    #[default]
    Idle,
    /// Theme change requested: wait for the next render pass to capture every mapped output in
    /// the old theme before committing `dark`.
    CaptureRequested {
        dark: bool,
        center: [f32; 2],
        save_settings: bool,
        pending_outputs: Vec<String>,
        captured: HashMap<String, OutputThemeSnapshot>,
        /// When the capture was requested: an output that never renders (off, stalled GPU)
        /// must not hold the theme change back (see [`CAPTURE_TIMEOUT`]).
        requested_at: std::time::Instant,
    },
    /// Old-theme snapshots captured and new theme applied: composite the expanding cutout over
    /// the new frame until `start + duration`.
    Running {
        snapshots: HashMap<String, OutputThemeSnapshot>,
        start: Duration,
        duration: Duration,
        center: [f32; 2],
    },
}

impl ThemeTransition {
    /// True while waiting for an old-theme capture or actively running the reveal animation.
    #[inline]
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    #[inline]
    pub fn is_capture_requested(&self) -> bool {
        matches!(self, Self::CaptureRequested { .. })
    }

    #[inline]
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    /// Pending `appearance.dark` target while awaiting old-theme capture.
    pub fn pending_dark(&self) -> Option<bool> {
        match self {
            Self::CaptureRequested { dark, .. } => Some(*dark),
            _ => None,
        }
    }

    /// Begin a new transition by requesting old-theme GPU captures for `output_names`.
    ///
    /// If a previous transition is currently `Running`, its textures are dropped immediately so
    /// the next frame captures the current (already-applied) theme cleanly.
    pub fn request_capture(
        &mut self,
        dark: bool,
        center: [f32; 2],
        save_settings: bool,
        output_names: Vec<String>,
    ) {
        let clamped_center = [center[0].clamp(0.0, 1.0), center[1].clamp(0.0, 1.0)];
        let preserve_save = match self {
            Self::CaptureRequested {
                save_settings: prev_save,
                ..
            } => *prev_save || save_settings,
            _ => save_settings,
        };
        *self = Self::CaptureRequested {
            dark,
            center: clamped_center,
            save_settings: preserve_save,
            pending_outputs: output_names,
            captured: HashMap::new(),
            requested_at: std::time::Instant::now(),
        };
    }

    /// True if `output_name` still needs its old-theme snapshot captured.
    pub fn needs_capture_for(&self, output_name: &str) -> bool {
        matches!(
            self,
            Self::CaptureRequested { pending_outputs, .. }
                if pending_outputs.iter().any(|n| n == output_name)
        )
    }

    /// Drop any pending output names that are no longer mapped (e.g. disabled mid-capture).
    pub fn prune_pending_outputs(&mut self, active_outputs: &[String]) {
        if let Self::CaptureRequested {
            pending_outputs,
            captured,
            ..
        } = self
        {
            pending_outputs.retain(|name| active_outputs.iter().any(|a| a == name));
            captured.retain(|name, _| active_outputs.iter().any(|a| a == name));
        }
    }

    /// Store the captured old-theme GPU texture for `output_name`.
    pub fn record_capture(
        &mut self,
        output_name: &str,
        context_id: ContextId<GlesTexture>,
        texture: GlesTexture,
        phys_size: Size<i32, Physical>,
    ) {
        if let Self::CaptureRequested {
            pending_outputs,
            captured,
            ..
        } = self
        {
            pending_outputs.retain(|n| n != output_name);
            captured.insert(
                output_name.to_string(),
                OutputThemeSnapshot {
                    id: Id::new(),
                    context_id,
                    texture,
                    phys_size,
                },
            );
        }
    }

    /// If all pending outputs have been captured, transition into `Running` and return
    /// `Some((dark, save_settings))` so the caller immediately applies the new theme.
    pub fn try_begin_running(&mut self, start: Duration) -> Option<(bool, bool)> {
        let ready = matches!(
            self,
            Self::CaptureRequested { pending_outputs, .. } if pending_outputs.is_empty()
        );
        if !ready {
            return None;
        }
        let prev = std::mem::take(self);
        let Self::CaptureRequested {
            dark,
            center,
            save_settings,
            captured,
            ..
        } = prev
        else {
            return None;
        };
        if !captured.is_empty() {
            *self = Self::Running {
                snapshots: captured,
                start,
                duration: THEME_REVEAL_DURATION,
                center,
            };
        }
        Some((dark, save_settings))
    }

    /// Abort a pending capture (e.g. on GLES allocation failure), returning `(dark, save_settings)`
    /// so the caller can fall back to applying the theme immediately without an effect.
    pub fn abort_capture(&mut self) -> Option<(bool, bool)> {
        if !matches!(self, Self::CaptureRequested { .. }) {
            return None;
        }
        match std::mem::take(self) {
            Self::CaptureRequested {
                dark,
                save_settings,
                ..
            } => Some((dark, save_settings)),
            _ => None,
        }
    }

    /// Cancel any active capture or running animation and release all GPU snapshots.
    ///
    /// Returns `Some((dark, save_settings))` if a `CaptureRequested` had not yet applied its
    /// theme change.
    pub fn cancel(&mut self) -> Option<(bool, bool)> {
        match std::mem::take(self) {
            Self::CaptureRequested {
                dark,
                save_settings,
                ..
            } => Some((dark, save_settings)),
            Self::Idle | Self::Running { .. } => None,
        }
    }

    /// Clean up state for a disconnected output. Returns `Some((dark, save_settings))` if
    /// removing the output completed a pending capture round.
    pub fn remove_output(&mut self, output_name: &str, now: Duration) -> Option<(bool, bool)> {
        match self {
            Self::Idle => None,
            Self::Running { snapshots, .. } => {
                snapshots.remove(output_name);
                if snapshots.is_empty() {
                    *self = Self::Idle;
                }
                None
            }
            Self::CaptureRequested {
                pending_outputs,
                captured,
                ..
            } => {
                pending_outputs.retain(|n| n != output_name);
                captured.remove(output_name);
                if pending_outputs.is_empty() {
                    self.try_begin_running(now)
                } else {
                    None
                }
            }
        }
    }

    /// Advance the transition at presentation timestamp `now`.
    ///
    /// Returns `(progressed, pending_theme_to_apply)`. When the reveal finishes or animations
    /// are turned off, GPU textures are released immediately and state returns to `Idle`.
    pub fn advance(&mut self, now: Duration, animations_enabled: bool) -> (bool, Option<(bool, bool)>) {
        if !animations_enabled {
            return match self {
                Self::Idle => (false, None),
                Self::CaptureRequested { .. } => (true, self.cancel()),
                Self::Running { .. } => {
                    *self = Self::Idle;
                    (true, None)
                }
            };
        }
        match self {
            // Waited too long for old-theme snapshots: apply the theme without the reveal.
            Self::CaptureRequested { requested_at, .. } if requested_at.elapsed() >= CAPTURE_TIMEOUT => {
                (true, self.cancel())
            }
            Self::Idle | Self::CaptureRequested { .. } => (false, None),
            Self::Running {
                start, duration, ..
            } => {
                if now.saturating_sub(*start) >= *duration {
                    *self = Self::Idle;
                }
                (true, None)
            }
        }
    }

    /// Sample the snapshot and shader uniforms for `output_name` at timestamp `now`.
    pub fn sample_for_output(
        &self,
        output_name: &str,
        now: Duration,
        logical_size: Size<f64, Logical>,
        accent: Accent,
    ) -> Option<(&OutputThemeSnapshot, ThemeRevealUniforms)> {
        let Self::Running {
            snapshots,
            start,
            duration,
            center,
        } = self
        else {
            return None;
        };
        let snap = snapshots.get(output_name)?;
        let elapsed = now.saturating_sub(*start);
        let raw_t = if duration.is_zero() {
            1.0
        } else {
            (elapsed.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0) as f32
        };
        let eased = reveal_progress(elapsed, *duration);
        let w = logical_size.w.max(1.0) as f32;
        let h = logical_size.h.max(1.0) as f32;
        let center_log = resolve_center_px(w, h, *center);
        let max_dist = max_corner_distance(w, h, center_log);
        let feather_log = THEME_REVEAL_FEATHER_LOGICAL_PX;
        let radius_log = reveal_radius(eased, max_dist, feather_log);
        let ring_color = accent_ring_rgba(accent);
        let ring_alpha = reveal_ring_alpha(raw_t);
        Some((
            snap,
            ThemeRevealUniforms {
                size_log: [w, h],
                center_log,
                radius_log,
                feather_log,
                ring_color,
                ring_alpha,
            },
        ))
    }
}

/// Cubic ease-in-out progress in `0.0..=1.0` for `elapsed` over `duration`.
pub fn reveal_progress(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() {
        return 1.0;
    }
    let t = (elapsed.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0);
    Easing::EaseInOutCubic.apply(t) as f32
}

/// Resolve a normalized origin `[0..1, 0..1]` into logical output coordinates `(x, y)`.
pub fn resolve_center_px(width: f32, height: f32, normalized_center: [f32; 2]) -> [f32; 2] {
    [
        normalized_center[0].clamp(0.0, 1.0) * width.max(0.0),
        normalized_center[1].clamp(0.0, 1.0) * height.max(0.0),
    ]
}

/// Euclidean distance from `center_px` to the farthest corner of a `width x height` rectangle.
pub fn max_corner_distance(width: f32, height: f32, center_px: [f32; 2]) -> f32 {
    let w = width.max(0.0);
    let h = height.max(0.0);
    let corners = [[0.0_f32, 0.0_f32], [w, 0.0_f32], [0.0_f32, h], [w, h]];
    corners
        .iter()
        .map(|&[x, y]| {
            let dx = x - center_px[0];
            let dy = y - center_px[1];
            (dx * dx + dy * dy).sqrt()
        })
        .fold(0.0_f32, f32::max)
}

/// Leading reveal radius (logical pixels) for `eased_progress` in `0.0..=1.0`.
///
/// Reaches `max_dist + feather` at `eased_progress = 1.0` so the trailing soft feather clears
/// even the farthest screen corner completely before the overlay is removed.
pub fn reveal_radius(eased_progress: f32, max_dist: f32, feather: f32) -> f32 {
    let p = eased_progress.clamp(0.0, 1.0);
    if p <= 0.0 {
        return 0.0;
    }
    p * (max_dist.max(0.0) + feather.max(0.0))
}

/// Opacity of the luminous accent rim over linear raw progress `t` in `0.0..=1.0`:
/// blooms smoothly out of the origin and fades down to `0.0` at completion.
pub fn reveal_ring_alpha(raw_progress: f32) -> f32 {
    let t = raw_progress.clamp(0.0, 1.0);
    if t <= 0.0 || t >= 1.0 {
        return 0.0;
    }
    let fade_in = smoothstep(0.0, 0.08, f64::from(t)) as f32;
    let fade_out = (1.0 - t).powf(1.4);
    (fade_in * fade_out * 0.90).clamp(0.0, 1.0)
}

/// Convert a FavorOS `Accent` into linear normalized RGBA `[r, g, b, 1.0]`.
pub fn accent_ring_rgba(accent: Accent) -> [f32; 4] {
    let rgb = accent.glow_rgb();
    [
        ((rgb >> 16) & 0xFF) as f32 / 255.0,
        ((rgb >> 8) & 0xFF) as f32 / 255.0,
        (rgb & 0xFF) as f32 / 255.0,
        1.0,
    ]
}

/// Resolve the normalized reveal origin for a Control Center toggle: uses the live pointer
/// position when inside the open panel (exact button click location), otherwise falls back to
/// `CONTROL_REVEAL_CENTER` (`(0.88, 0.06)`).
/// Where the next reveal starts when the theme change goes through favor.toml (quick settings
/// write the file; the config watcher starts the transition): a normalized point, kept until
/// taken.
static NEXT_REVEAL_CENTER: std::sync::Mutex<Option<[f32; 2]>> = std::sync::Mutex::new(None);

pub fn set_next_reveal_center(center: [f32; 2]) {
    if let Ok(mut c) = NEXT_REVEAL_CENTER.lock() {
        *c = Some(center);
    }
}

pub fn take_next_reveal_center() -> Option<[f32; 2]> {
    NEXT_REVEAL_CENTER.lock().ok().and_then(|mut c| c.take())
}

pub fn control_center_reveal_center(
    output_geo: Rectangle<i32, Logical>,
    panel_rect: Option<RectF>,
    pointer_global: Point<f64, Logical>,
) -> [f32; 2] {
    let w = output_geo.size.w as f32;
    let h = output_geo.size.h as f32;
    if w > 1.0 && h > 1.0 {
        let lx = (pointer_global.x - f64::from(output_geo.loc.x)) as f32;
        let ly = (pointer_global.y - f64::from(output_geo.loc.y)) as f32;
        if panel_rect.is_some_and(|r| r.contains(lx, ly)) {
            return [(lx / w).clamp(0.0, 1.0), (ly / h).clamp(0.0, 1.0)];
        }
    }
    CONTROL_REVEAL_CENTER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_starts_at_zero_symmetric_at_half_ends_at_one() {
        let dur = THEME_REVEAL_DURATION;
        assert_eq!(reveal_progress(Duration::ZERO, dur), 0.0);
        assert!((reveal_progress(dur / 2, dur) - 0.5).abs() < 1e-5);
        assert_eq!(reveal_progress(dur, dur), 1.0);
        assert_eq!(reveal_progress(dur + Duration::from_secs(5), dur), 1.0);
        assert_eq!(reveal_progress(Duration::ZERO, Duration::ZERO), 1.0);

        // Ease-in-out starts slowly (< linear), passes 0.5 at midpoint, slows down at end (> linear).
        let q1 = reveal_progress(dur / 4, dur);
        let q3 = reveal_progress((dur * 3) / 4, dur);
        assert!(q1 < 0.25, "expected slow ease-in at t=0.25, got {q1}");
        assert!(q3 > 0.75, "expected slow ease-out at t=0.75, got {q3}");
        assert!((q1 + q3 - 1.0).abs() < 1e-4, "expected symmetric cubic curve: {q1} + {q3}");
    }

    #[test]
    fn progress_is_strictly_monotonic() {
        let dur = THEME_REVEAL_DURATION;
        let mut prev = -1.0_f32;
        for ms in (0..=900).step_by(15) {
            let p = reveal_progress(Duration::from_millis(ms), dur);
            assert!(p >= prev, "progress regressed at {ms}ms: {p} < {prev}");
            assert!((0.0..=1.0).contains(&p));
            prev = p;
        }
    }

    #[test]
    fn max_corner_distance_and_radius_cover_farthest_corner() {
        let (w, h) = (1920.0_f32, 1080.0_f32);
        let center = resolve_center_px(w, h, CONTROL_REVEAL_CENTER);
        let max_d = max_corner_distance(w, h, center);
        // Top-right origin: farthest corner is bottom-left (0, 1080).
        let expected = (center[0].powi(2) + (h - center[1]).powi(2)).sqrt();
        assert!((max_d - expected).abs() < 1e-3);

        // Radius starts at 0 and reaches max_dist + feather at progress=1 so feather clears all corners.
        let feather = THEME_REVEAL_FEATHER_LOGICAL_PX;
        assert_eq!(reveal_radius(0.0, max_d, feather), 0.0);
        let r_end = reveal_radius(1.0, max_d, feather);
        assert!((r_end - (max_d + feather)).abs() < 1e-3);
        assert!(r_end - feather >= max_d - 1e-3);

        // Centered origin has equal distance to all four corners (half-diagonal).
        let mid = resolve_center_px(w, h, [0.5, 0.5]);
        let half_diag = ((w * 0.5).powi(2) + (h * 0.5).powi(2)).sqrt();
        assert!((max_corner_distance(w, h, mid) - half_diag).abs() < 1e-3);
    }

    #[test]
    fn ring_alpha_blooms_then_fades_to_zero() {
        assert_eq!(reveal_ring_alpha(0.0), 0.0);
        assert_eq!(reveal_ring_alpha(1.0), 0.0);
        let early = reveal_ring_alpha(0.10);
        let mid = reveal_ring_alpha(0.50);
        let late = reveal_ring_alpha(0.85);
        assert!(early > 0.5, "expected bright rim early in reveal, got {early}");
        assert!(early > mid && mid > late && late > 0.0);
    }

    #[test]
    fn control_center_origin_uses_pointer_inside_panel_else_fallback() {
        let geo = Rectangle::from_size((1920, 1080).into());
        let panel = RectF::new(1500.0, 40.0, 392.0, 420.0);

        // Pointer inside panel -> exact normalized click coordinates.
        let inside = control_center_reveal_center(geo, Some(panel), Point::from((1728.0, 216.0)));
        assert!((inside[0] - 0.90).abs() < 1e-4);
        assert!((inside[1] - 0.20).abs() < 1e-4);

        // Pointer outside panel -> fallback top-right constant.
        let outside = control_center_reveal_center(geo, Some(panel), Point::from((200.0, 500.0)));
        assert_eq!(outside, CONTROL_REVEAL_CENTER);

        // Closed panel -> fallback top-right constant.
        let closed = control_center_reveal_center(geo, None, Point::from((1728.0, 216.0)));
        assert_eq!(closed, CONTROL_REVEAL_CENTER);
    }

    #[test]
    fn state_machine_capture_abort_cancel_and_disconnect() {
        let mut tr = ThemeTransition::default();
        assert!(!tr.is_active());

        // Request capture across two outputs.
        tr.request_capture(
            false,
            SUN_REVEAL_CENTER,
            true,
            vec!["DP-1".to_string(), "HDMI-A-1".to_string()],
        );
        assert!(tr.is_active());
        assert!(tr.is_capture_requested());
        assert_eq!(tr.pending_dark(), Some(false));
        assert!(tr.needs_capture_for("DP-1"));
        assert!(tr.needs_capture_for("HDMI-A-1"));
        assert!(tr.try_begin_running(Duration::from_secs(1)).is_none());

        // Disconnecting one output leaves the other pending.
        assert!(tr.remove_output("HDMI-A-1", Duration::from_secs(1)).is_none());
        assert!(!tr.needs_capture_for("HDMI-A-1"));
        assert!(tr.needs_capture_for("DP-1"));

        // Abort capture returns the pending theme so caller applies immediately.
        assert_eq!(tr.abort_capture(), Some((false, true)));
        assert!(!tr.is_active());
        assert_eq!(tr.pending_dark(), None);

        // Disabling animations during CaptureRequested cancels and returns pending theme.
        tr.request_capture(true, CONTROL_REVEAL_CENTER, false, vec!["DP-1".to_string()]);
        let (prog, pending) = tr.advance(Duration::from_secs(2), false);
        assert!(prog);
        assert_eq!(pending, Some((true, false)));
        assert!(!tr.is_active());
    }
}
