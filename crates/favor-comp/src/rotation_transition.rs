//! Smooth GPU-accelerated screen rotation transition state machine and physics/geometry helpers.
//!
//! When an output changes transform (e.g. tablet accelerometer auto-rotation or Display Settings):
//! 1. Before committing the new transform, the compositor captures an offscreen GPU snapshot of
//!    the output in its *old* orientation.
//! 2. Immediately commits the new transform & relayout so shell surfaces and apps reflow into the
//!    new geometry right away.
//! 3. For ~480 ms (580 ms for 180° flips) at the display's native refresh rate (up to 120 Hz),
//!    composites both the captured *old* snapshot and the live *new* orientation frame through a
//!    custom GLES shader (`ROTATION_STAGE_TEX_SHADER`) with:
//!    - Pixel-exact angular continuity from the previous physical orientation (`+delta_rad -> 0`),
//!    - Fluid cubic-bezier deceleration (iPadOS/macOS motion curve),
//!    - Gentle depth zoom-dip (`1.0 -> 0.89 -> 1.0`) and smooth aspect-ratio card morphing,
//!    - Dynamic rounded corners (`0 -> 28 lp -> 0`) with a subtle accent-tinted glass rim,
//!    - Velocity-coupled tangential rotational motion blur that clears as the screen locks in,
//!    - Soft dark frosted vignette backdrop + drop shadow behind the turning card,
//!    - Smooth crossfade from the old orientation into the live newly laid-out frame.

use std::time::Duration;

use favor_config::Accent;
use smithay::{
    backend::renderer::{element::Id, gles::GlesTexture, ContextId},
    utils::{Physical, Size},
};

use crate::{anim::smoothstep, theme_transition::accent_ring_rgba};

/// Longest wait for the old-orientation snapshot before applying the transform without animation.
pub const ROTATION_CAPTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(750);
/// Duration for a 90° rotation (fluid, crisp, 120 Hz friendly).
pub const ROTATION_DURATION_90: Duration = Duration::from_millis(480);
/// Duration for a 180° flip.
pub const ROTATION_DURATION_180: Duration = Duration::from_millis(580);

/// Captured offscreen GPU snapshot of one output rendered in its previous orientation.
#[derive(Debug, Clone)]
pub struct OutputRotationSnapshot {
    pub id: Id,
    pub context_id: ContextId<GlesTexture>,
    pub texture: GlesTexture,
    pub phys_size: Size<i32, Physical>,
}

/// Per-frame GPU shader uniforms for one layer (either old-orientation card or new-orientation card).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RotationStageUniforms {
    pub dst_size_px: [f32; 2],
    pub tex_size_px: [f32; 2],
    pub card_size_px: [f32; 2],
    pub angle_rad: f32,
    pub scale: f32,
    pub corner_radius_px: f32,
    pub blur_angle_rad: f32,
    pub layer_alpha: f32,
    pub draw_backdrop: f32,
    pub rim_color: [f32; 4],
    pub rim_alpha: f32,
}

/// Both layers sampled for one animation frame of a running screen rotation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RotationFrameSample {
    pub old_uniforms: RotationStageUniforms,
    pub new_uniforms: RotationStageUniforms,
}

/// Compositor-level state machine for smooth screen rotation transitions.
#[derive(Debug, Default)]
pub enum RotationTransition {
    #[default]
    Idle,
    /// Transform change requested: wait for the next render pass to capture the old orientation
    /// into an offscreen GPU texture before committing `to_transform`.
    CaptureRequested {
        output_name: String,
        from_transform: String,
        to_transform: String,
        delta_rad: f32,
        requested_at: std::time::Instant,
    },
    /// Old-orientation snapshot captured and new transform applied: animate smoothly until
    /// `start + duration`.
    Running {
        output_name: String,
        to_transform: String,
        old_snapshot: OutputRotationSnapshot,
        new_layer_id: Id,
        delta_rad: f32,
        start: Duration,
        duration: Duration,
    },
}

/// Converts canonical transform names (`"normal"`, `"90"`, `"180"`, `"270"`) to CCW degrees.
pub fn transform_to_deg(t: &str) -> i32 {
    match t.trim().to_ascii_lowercase().as_str() {
        "90" => 90,
        "180" => 180,
        "270" => 270,
        _ => 0,
    }
}

/// Maps an `iio-sensor-proxy` accelerometer orientation (`"normal"`, `"left-up"`, `"bottom-up"`,
/// `"right-up"`) into the compositor's canonical DRM/Smithay transform string.
///
/// On Lenovo Legion Y700 Gen 5 (`TB323FU`), `81-tb323fu-sensors.rules` applies a 180° mount
/// matrix (`-1, 0, 0; 0, -1, 0; 0, 0, 1`) relative to standard Smithay CCW transforms:
/// - `"normal"` -> `"180"`, `"bottom-up"` -> `"normal"` (portrait upright / upside-down),
/// - `"left-up"` -> `"270"`, `"right-up"` -> `"90"` (landscape), half a turn like the other two.
pub fn map_sensor_orientation(raw: &str, is_tb323fu: bool) -> Option<&'static str> {
    if is_tb323fu {
        match raw.trim() {
            "normal" => Some("180"),
            "left-up" => Some("270"),
            "bottom-up" => Some("normal"),
            "right-up" => Some("90"),
            _ => None,
        }
    } else {
        match raw.trim() {
            "normal" => Some("normal"),
            "left-up" => Some("90"),
            "bottom-up" => Some("180"),
            "right-up" => Some("270"),
            _ => None,
        }
    }
}

/// Shortest signed rotation delta in radians from `from_transform` to `to_transform` in `(-π, π]`.
///
/// Positive values represent CCW output transforms (which correspond to clockwise starting offset
/// of the old content in `+y`-down framebuffer coordinates).
pub fn signed_rotation_delta_rad(from_transform: &str, to_transform: &str) -> f32 {
    let from = transform_to_deg(from_transform);
    let to = transform_to_deg(to_transform);
    let mut diff = (to - from).rem_euclid(360);
    if diff > 180 {
        diff -= 360;
    }
    (diff as f32).to_radians()
}

/// Fluid ease-out curve (`cubic-bezier(0.22, 1.0, 0.36, 1.0)`-like): snappy launch, silky glide.
#[inline]
pub fn fluid_rotation_ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    // Smooth blend of quintic ease-out and cubic ease-in-out so the very first frame accelerates
    // gracefully without a harsh jerk while the landing glides asymptotically to rest.
    let inv = 1.0 - t;
    let out_quint = 1.0 - inv * inv * inv * inv * inv;
    let in_out_cubic = if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    };
    (out_quint * 0.68 + in_out_cubic * 0.32).clamp(0.0, 1.0)
}

/// Normalized angular velocity envelope `0.0..=1.0` used for subtle tangential motion blur.
#[inline]
pub fn rotation_blur_envelope(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    // Analytical derivative proxy of `fluid_rotation_ease`, smoothly zeroed at both endpoints.
    let fade_in = smoothstep(0.0, 0.14, f64::from(t)) as f32;
    let fade_out = (1.0 - smoothstep(0.32, 0.86, f64::from(t))) as f32;
    (fade_in * fade_out).clamp(0.0, 1.0)
}

impl RotationTransition {
    #[inline]
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    #[inline]
    pub fn is_capture_requested(&self) -> bool {
        matches!(self, Self::CaptureRequested { .. })
    }

    pub fn is_running_for(&self, output_name: &str) -> bool {
        matches!(self, Self::Running { output_name: n, .. } if n == output_name)
    }

    pub fn needs_capture_for(&self, output_name: &str) -> bool {
        matches!(self, Self::CaptureRequested { output_name: n, .. } if n == output_name)
    }

    /// Pending target transform if a capture is already queued for `output_name`.
    pub fn target_transform_for(&self, output_name: &str) -> Option<&str> {
        match self {
            Self::CaptureRequested {
                output_name: n,
                to_transform,
                ..
            }
            | Self::Running {
                output_name: n,
                to_transform,
                ..
            } if n == output_name => Some(to_transform.as_str()),
            _ => None,
        }
    }

    /// Start a smooth rotation transition for `output_name`.
    /// Returns `false` if the angle delta is zero (caller can skip).
    pub fn request_capture(
        &mut self,
        output_name: String,
        from_transform: String,
        to_transform: String,
    ) -> bool {
        let delta_rad = signed_rotation_delta_rad(&from_transform, &to_transform);
        if delta_rad.abs() < 1e-4 {
            return false;
        }
        *self = Self::CaptureRequested {
            output_name,
            from_transform,
            to_transform,
            delta_rad,
            requested_at: std::time::Instant::now(),
        };
        true
    }

    /// Record the captured old-orientation snapshot and transition into `Running`.
    /// Returns `Some((output_name, to_transform))` so the caller immediately applies the transform.
    pub fn begin_running(
        &mut self,
        context_id: ContextId<GlesTexture>,
        texture: GlesTexture,
        old_phys_size: Size<i32, Physical>,
        start: Duration,
    ) -> Option<(String, String)> {
        let prev = std::mem::take(self);
        let Self::CaptureRequested {
            output_name,
            to_transform,
            delta_rad,
            ..
        } = prev
        else {
            *self = prev;
            return None;
        };
        let duration = if delta_rad.abs() > 2.4 {
            ROTATION_DURATION_180
        } else {
            ROTATION_DURATION_90
        };
        let out_ret = output_name.clone();
        let to_ret = to_transform.clone();
        *self = Self::Running {
            output_name,
            to_transform,
            old_snapshot: OutputRotationSnapshot {
                id: Id::new(),
                context_id,
                texture,
                phys_size: old_phys_size,
            },
            new_layer_id: Id::new(),
            delta_rad,
            start,
            duration,
        };
        Some((out_ret, to_ret))
    }

    /// Abort a pending capture (e.g. on GLES allocation failure or timeout), returning
    /// `(output_name, to_transform)` so the caller applies the transform immediately.
    pub fn abort_capture(&mut self) -> Option<(String, String)> {
        if !matches!(self, Self::CaptureRequested { .. }) {
            return None;
        }
        match std::mem::take(self) {
            Self::CaptureRequested {
                output_name,
                to_transform,
                ..
            } => Some((output_name, to_transform)),
            _ => None,
        }
    }

    pub fn cancel(&mut self) -> Option<(String, String)> {
        match std::mem::take(self) {
            Self::CaptureRequested {
                output_name,
                to_transform,
                ..
            } => Some((output_name, to_transform)),
            Self::Idle | Self::Running { .. } => None,
        }
    }

    pub fn remove_output(&mut self, output_name: &str) {
        let matches = match self {
            Self::Idle => false,
            Self::CaptureRequested { output_name: n, .. }
            | Self::Running { output_name: n, .. } => n == output_name,
        };
        if matches {
            *self = Self::Idle;
        }
    }

    /// Advance the rotation animation at timestamp `now`.
    /// Returns `(progressed, fallback_transform_to_apply)`.
    pub fn advance(
        &mut self,
        now: Duration,
        animations_enabled: bool,
    ) -> (bool, Option<(String, String)>) {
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
            Self::CaptureRequested { requested_at, .. }
                if requested_at.elapsed() >= ROTATION_CAPTURE_TIMEOUT =>
            {
                (true, self.abort_capture())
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

    /// Sample the old-layer and new-layer shader uniforms for `output_name` at `now`.
    pub fn sample_for_output(
        &self,
        output_name: &str,
        now: Duration,
        new_phys_size: Size<i32, Physical>,
        output_scale: f32,
        accent: Accent,
    ) -> Option<(&OutputRotationSnapshot, &Id, RotationFrameSample)> {
        let Self::Running {
            output_name: n,
            old_snapshot,
            new_layer_id,
            delta_rad,
            start,
            duration,
            ..
        } = self
        else {
            return None;
        };
        if n != output_name {
            return None;
        }
        let elapsed = now.saturating_sub(*start);
        let raw_t = if duration.is_zero() {
            1.0
        } else {
            (elapsed.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0) as f32
        };
        let eased = fluid_rotation_ease(raw_t);

        let old_w = old_snapshot.phys_size.w.max(1) as f32;
        let old_h = old_snapshot.phys_size.h.max(1) as f32;
        let new_w = new_phys_size.w.max(1) as f32;
        let new_h = new_phys_size.h.max(1) as f32;

        // Current rotation angle: starts at +delta_rad (exact physical match with pre-rotation
        // frame) and glides smoothly to 0.0 (upright in the new framebuffer).
        let angle_rad = *delta_rad * (1.0 - eased);

        // Gentle depth zoom-dip in the middle of the turn so the display turns like a physical
        // glass pane without harshly clipping its corners.
        let arc = (std::f32::consts::PI * raw_t).sin().max(0.0);
        let depth_dip = if delta_rad.abs() > 2.4 { 0.15 } else { 0.11 };
        let scale = 1.0 - depth_dip * arc.powf(1.25);

        // Smoothly morph the rotating glass card between old and new aspect ratios.
        let card_w = old_w + (new_w - old_w) * eased;
        let card_h = old_h + (new_h - old_h) * eased;

        // Dynamic rounded corners (28 logical px at peak turn, crisp 0 at endpoints).
        let corner_radius_px = 28.0 * output_scale.max(1.0) * arc.powf(0.85);

        // Subtle tangential motion blur coupled to angular speed (clears cleanly before landing).
        let blur_strength = if delta_rad.abs() > 2.4 { 0.018 } else { 0.012 };
        let blur_angle_rad = blur_strength * rotation_blur_envelope(raw_t) * delta_rad.signum();

        // Crossfade: old orientation holds at frame 0 then smoothly dissolves into live new frame.
        let old_alpha = (1.0 - smoothstep(0.06, 0.56, f64::from(raw_t))) as f32;

        // Accent-tinted luminous rim along the rounded card border during the turn.
        let rim_color = accent_ring_rgba(accent);
        let rim_alpha = arc.powf(1.15) * 0.68;

        let old_uniforms = RotationStageUniforms {
            dst_size_px: [new_w, new_h],
            tex_size_px: [old_w, old_h],
            card_size_px: [card_w, card_h],
            angle_rad,
            scale,
            corner_radius_px,
            blur_angle_rad,
            layer_alpha: old_alpha,
            draw_backdrop: 0.0,
            rim_color,
            rim_alpha: 0.0,
        };
        let new_uniforms = RotationStageUniforms {
            dst_size_px: [new_w, new_h],
            tex_size_px: [new_w, new_h],
            card_size_px: [card_w, card_h],
            angle_rad,
            scale,
            corner_radius_px,
            blur_angle_rad,
            layer_alpha: 1.0,
            draw_backdrop: 1.0,
            rim_color,
            rim_alpha,
        };

        Some((
            old_snapshot,
            new_layer_id,
            RotationFrameSample {
                old_uniforms,
                new_uniforms,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tb323fu_sensor_is_built_in_upside_down() {
        assert_eq!(map_sensor_orientation("normal", true), Some("180"));
        assert_eq!(map_sensor_orientation("bottom-up", true), Some("normal"));
        assert_eq!(map_sensor_orientation("left-up", true), Some("270"));
        assert_eq!(map_sensor_orientation("right-up", true), Some("90"));
        assert_eq!(map_sensor_orientation("undefined", true), None);

        // Standard (non-TB323FU) CCW mapping
        assert_eq!(map_sensor_orientation("normal", false), Some("normal"));
        assert_eq!(map_sensor_orientation("bottom-up", false), Some("180"));
        assert_eq!(map_sensor_orientation("left-up", false), Some("90"));
        assert_eq!(map_sensor_orientation("right-up", false), Some("270"));
    }

    /// However a sensor is built in, a quarter turn of the device is a quarter turn of the picture,
    /// the same way round.
    #[test]
    fn every_quarter_turn_goes_the_same_way() {
        for turned in [false, true] {
            let at = ["normal", "left-up", "bottom-up", "right-up"].map(|up| match map_sensor_orientation(up, turned).unwrap() {
                "90" => 1,
                "180" => 2,
                "270" => 3,
                _ => 0,
            });
            assert!((0..4).all(|i| (at[i] + 1) % 4 == at[(i + 1) % 4]), "{turned}: {at:?}");
        }
    }

    /// The corner of the panel that is the upper left one in the hand is where the picture begins.
    #[test]
    fn the_picture_begins_in_the_corner_that_is_up() {
        use smithay::utils::{Logical, Point, Size, Transform};
        let panel = Size::<f64, Logical>::from((1080.0, 2400.0));
        for (up, corner) in [("normal", (0.0, 0.0)), ("left-up", (0.0, 2400.0)), ("bottom-up", (1080.0, 2400.0)), ("right-up", (1080.0, 0.0))] {
            let t = match map_sensor_orientation(up, false).unwrap() {
                "90" => Transform::_90,
                "180" => Transform::_180,
                "270" => Transform::_270,
                _ => Transform::Normal,
            };
            assert_eq!(t.transform_point_in(Point::<f64, Logical>::from(corner), &panel), Point::from((0.0, 0.0)), "{up}");
        }
    }

    #[test]
    fn signed_rotation_deltas_always_take_shortest_arc() {
        let eps = 1e-4;
        assert!((signed_rotation_delta_rad("270", "180") - (-90.0f32).to_radians()).abs() < eps);
        assert!((signed_rotation_delta_rad("180", "270") - 90.0f32.to_radians()).abs() < eps);
        assert!((signed_rotation_delta_rad("270", "normal") - 90.0f32.to_radians()).abs() < eps);
        assert!((signed_rotation_delta_rad("normal", "270") - (-90.0f32).to_radians()).abs() < eps);
        assert!((signed_rotation_delta_rad("normal", "180") - 180.0f32.to_radians()).abs() < eps);
        assert!(signed_rotation_delta_rad("90", "90").abs() < eps);
    }

    #[test]
    fn fluid_ease_and_blur_endpoints_are_exact() {
        assert_eq!(fluid_rotation_ease(0.0), 0.0);
        assert_eq!(fluid_rotation_ease(1.0), 1.0);
        assert!(fluid_rotation_ease(0.5) > 0.5);
        assert_eq!(rotation_blur_envelope(0.0), 0.0);
        assert_eq!(rotation_blur_envelope(1.0), 0.0);
        assert!(rotation_blur_envelope(0.22) > 0.5);
    }
}
