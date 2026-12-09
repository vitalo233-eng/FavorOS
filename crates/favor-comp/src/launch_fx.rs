//! Cursor-adjacent application launch feedback ("droplet-to-ring").
//!
//! When an application is launched from the dock, overview/app menu, desktop icons, shell commands,
//! IPC `exec`, or external launchers (`favor-ctl launch-feedback <id>`), an accent-colored liquid
//! droplet flows diagonally out of the cursor tip (~350 ms), detaches via an SDF smooth-union neck,
//! and opens into a spinning ~16 logical px 270° arc (~0.9 s/rev). Once the first matching (or new
//! top-level) window maps or `launch-feedback-done` arrives, the ring contracts back into a droplet
//! and retracts into the cursor tip (~250 ms). If no window appears within 20 s, the ring dissolves
//! gently in place. With animations disabled, a static ring is shown with zero continuous redraws.

use std::{
    f32::consts::{FRAC_PI_4, PI, TAU},
    path::Path,
    time::Duration,
};

use smithay::{
    backend::renderer::element::Id,
    utils::{Logical, Point, Rectangle, Size},
};

/// Maximum duration a pending launch stays active before timing out and dissolving.
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Duration of the droplet emergence and opening into a ring.
pub const ENTER_DURATION: Duration = Duration::from_millis(350);
/// Duration of the ring contraction and retraction back into the cursor tip.
pub const RETRACT_DURATION: Duration = Duration::from_millis(250);
/// Duration of the in-place dissolve after a 20 s timeout.
pub const DISSOLVE_DURATION: Duration = Duration::from_millis(300);
/// Seconds per full 360° revolution while spinning.
pub const SPIN_PERIOD_SECS: f32 = 0.9;

/// Logical offset of the resting ring center from the cursor tip (hotspot).
pub const RING_OFFSET_LOGICAL: [f32; 2] = [18.0, 18.0];
/// Resting outer radius of the ~16 logical px ring.
pub const RING_OUTER_RADIUS: f32 = 8.0;
/// Resting inner cutout radius of the ring (stroke width = 2.3 logical px).
pub const RING_INNER_RADIUS: f32 = 5.7;
/// Resting droplet radius right before hollowing into a ring.
pub const DROPLET_RADIUS: f32 = 4.3;
/// Half-angle of the spinning 270° arc (3π/4 rad).
pub const ARC_HALF_SPAN_SPIN: f32 = 0.75 * PI;

/// Logical padding behind/above the cursor tip inside the shader quad.
pub const QUAD_PAD_NEG: i32 = 8;
/// Square logical quad size covering both the cursor tip anchor and the offset ring + shadow.
pub const QUAD_SIZE: i32 = 44;

/// GLES fragment shader rendering the SDF liquid droplet / metaball neck / glowing 270° arc ring.
pub const LAUNCH_FX_SHADER: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec2 u_tip;
uniform vec2 u_center;
uniform vec3 u_color;
// x = anchor_r, y = outer_r, z = inner_r, w = smooth_k
uniform vec4 u_radii;
// x = arc_half_span, y = angle, z = arc_gradient, w = shimmer_phase
uniform vec4 u_arc;
// x = dark_flag (0 light / 1 dark), y = aa_width_logical
uniform vec2 u_style;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float smin(float a, float b, float k) {
    if (k <= 0.001) {
        return min(a, b);
    }
    float h = max(k - abs(a - b), 0.0) / k;
    return min(a, b) - h * h * k * 0.25;
}

float sd_ring_or_arc(vec2 q, float outer_r, float inner_r, float arc_half, float angle) {
    float len = length(q);
    float d_outer = len - outer_r;
    float d_base = max(d_outer, inner_r - len);
    if (arc_half >= 3.135 || inner_r <= 0.01) {
        return d_base;
    }
    float ca = cos(angle);
    float sa = sin(angle);
    vec2 r = vec2(q.x * ca + q.y * sa, -q.x * sa + q.y * ca);
    vec2 ap = vec2(r.x, abs(r.y));
    float ang = (len > 0.0001) ? atan(ap.y, ap.x) : 3.14159265;
    if (ang <= arc_half) {
        return d_base;
    }
    float r_mid = 0.5 * (outer_r + inner_r);
    float half_w = 0.5 * (outer_r - inner_r);
    vec2 end_pt = r_mid * vec2(cos(arc_half), sin(arc_half));
    return length(ap - end_pt) - half_w;
}

float shape_sdf(vec2 p) {
    float anchor_r = u_radii.x;
    float outer_r = u_radii.y;
    float inner_r = u_radii.z;
    float smooth_k = u_radii.w;

    float d_drop = sd_ring_or_arc(p - u_center, outer_r, inner_r, u_arc.x, u_arc.y);
    if (anchor_r <= 0.01) {
        return d_drop;
    }
    float d_anchor = length(p - u_tip) - anchor_r;
    return smin(d_anchor, d_drop, smooth_k);
}

void main() {
    vec2 p = v_coords * size;
    float aa = max(u_style.y, 0.35);
    float dark = u_style.x;

    float d = shape_sdf(p);
    float cov = 1.0 - smoothstep(-aa, aa, d);

    // Subtle directional drop shadow following the exact droplet/arc silhouette.
    float d_sh = shape_sdf(p - vec2(0.0, 1.15));
    float sh_soft = 1.0 - smoothstep(-0.4, 3.0, d_sh);
    float sh_strength = mix(0.24, 0.36, dark);

    // Arc tail-to-head luminance & opacity shimmer once opened into an arc.
    vec2 q = p - u_center;
    float ca = cos(u_arc.y);
    float sa = sin(u_arc.y);
    vec2 r = vec2(q.x * ca + q.y * sa, -q.x * sa + q.y * ca);
    float signed_ang = (length(r) > 0.0001) ? atan(r.y, r.x) : 0.0;
    float arc_half = max(u_arc.x, 0.001);
    float arc_u = clamp((signed_ang + arc_half) / (2.0 * arc_half), 0.0, 1.0);
    float grad = u_arc.z;

    float wave = 0.5 + 0.5 * sin(arc_u * 6.2831853 - u_arc.w);
    float head_glow = pow(arc_u, 2.1);
    float tail_fade = mix(1.0, 0.38 + 0.62 * pow(arc_u, 0.75), grad);

    vec3 base_col = mix(u_color * 0.90, mix(u_color, vec3(1.0), 0.12), dark);
    vec3 hi_col = mix(mix(u_color, vec3(1.0), 0.52), mix(u_color, vec3(1.0), 0.68), dark);
    float drop_spec = (1.0 - grad) * clamp(1.0 - length(q - vec2(-1.4, -1.4)) / max(u_radii.y, 1.0), 0.0, 1.0);
    float lift = grad * (head_glow * 0.45 + wave * 0.14) + drop_spec * drop_spec * 0.38;
    vec3 fg_rgb = mix(base_col, hi_col, clamp(lift, 0.0, 0.85));

    float fg_a = cov * tail_fade * alpha;
    float sh_a = sh_soft * sh_strength * mix(1.0, 0.50 + 0.50 * arc_u, grad) * alpha;
    float glow_a = dark * grad * (1.0 - smoothstep(0.0, 3.6, d)) * head_glow * 0.22 * alpha;

    vec3 under_rgb = fg_rgb * glow_a;
    float under_a = glow_a + sh_a * (1.0 - glow_a);

    vec3 out_rgb = fg_rgb * fg_a + under_rgb * (1.0 - fg_a);
    float out_a = fg_a + under_a * (1.0 - fg_a);
    vec4 out_col = vec4(out_rgb, clamp(out_a, 0.0, 1.0));

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        out_col = vec4(0.0, 0.2, 0.0, 0.2) + out_col * 0.8;
    }
#endif
    gl_FragColor = out_col;
}
"#;

/// Pending application launch tracked for cursor feedback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLaunch {
    pub app_id: String,
    pub exec_name: String,
    pub launched_at: Duration,
}

/// Visual parameters evaluated from the animation curves (in cursor-tip-relative logical coordinates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaunchCurveState {
    /// Progress along `(0, 0) -> RING_OFFSET_LOGICAL` in `0.0..=1.0`.
    pub drop_travel: f32,
    /// Anchor circle radius at the cursor tip (logical px; `0.0` once detached).
    pub anchor_radius: f32,
    /// Outer radius of the droplet / ring (logical px).
    pub outer_radius: f32,
    /// Inner cutout radius (`<= 0.0` for solid droplet, `RING_INNER_RADIUS` for open ring).
    pub inner_radius: f32,
    /// SDF smooth-union blending radius for the metaball neck (logical px).
    pub smooth_k: f32,
    /// Half-angle of the arc in radians (`PI` = closed circle, `0.75 * PI` = 270° arc).
    pub arc_half_span: f32,
    /// Blend weight `0.0..=1.0` for the arc tail-to-head luminance gradient.
    pub arc_gradient: f32,
    /// Overall opacity `0.0..=1.0`.
    pub alpha: f32,
}

/// Per-frame geometry and shader parameters for rendering the launch indicator beside the cursor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaunchFxSample {
    /// Output-local logical rectangle of the indicator quad.
    pub area: Rectangle<i32, Logical>,
    /// Cursor tip position in quad-local logical coordinates.
    pub tip_in_quad: [f32; 2],
    /// Droplet/ring center position in quad-local logical coordinates.
    pub center_in_quad: [f32; 2],
    /// `(anchor_r, outer_r, inner_r, smooth_k)`.
    pub radii: [f32; 4],
    /// `(arc_half_span, angle, arc_gradient, shimmer_phase)`.
    pub arc: [f32; 4],
    /// Overall alpha in `0.0..=1.0`.
    pub alpha: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    /// Static 270° ring used when Settings -> Appearance -> Animations is off.
    Static,
    /// Droplet emerging from cursor tip and opening into the 270° arc.
    Entering {
        start: Duration,
        initial_progress: f32,
        progress: f32,
        spin_origin: Duration,
        spin_angle: f32,
        shimmer_phase: f32,
    },
    /// Continuous 270° arc rotation while waiting for the window to appear.
    Spinning {
        spin_origin: Duration,
        spin_angle: f32,
        shimmer_phase: f32,
    },
    /// Ring contracting back into a droplet and retracting into the cursor tip.
    Retracting {
        start: Duration,
        initial_progress: f32,
        progress: f32,
        spin_origin: Duration,
        spin_angle: f32,
        shimmer_phase: f32,
    },
    /// Ring dissolving in place after the 20 s launch timeout expires.
    Dissolving {
        start: Duration,
        progress: f32,
        spin_angle: f32,
        shimmer_phase: f32,
    },
}

/// Compositor-wide state machine tracking active launches and driving cursor launch feedback.
#[derive(Debug)]
pub struct LaunchFeedback {
    element_id: Id,
    pending: Vec<PendingLaunch>,
    phase: Phase,
}

impl Default for LaunchFeedback {
    fn default() -> Self {
        Self::new()
    }
}

impl LaunchFeedback {
    pub fn new() -> Self {
        Self {
            element_id: Id::new(),
            pending: Vec::new(),
            phase: Phase::Idle,
        }
    }

    pub fn element_id(&self) -> &Id {
        &self.element_id
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// True if anything should be drawn beside the cursor in the current frame.
    pub fn is_visible(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    /// True while continuous animation frames must keep advancing (zero redraws at rest or
    /// when animations are disabled).
    pub fn is_animating(&self, animations_enabled: bool) -> bool {
        animations_enabled && !matches!(self.phase, Phase::Idle | Phase::Static)
    }

    /// True while in the timeout-dissolve phase (used by tests to verify timeout vs window exit).
    pub fn is_dissolving(&self) -> bool {
        matches!(self.phase, Phase::Dissolving { .. })
    }

    /// True while retracting into the cursor tip.
    pub fn is_retracting(&self) -> bool {
        matches!(self.phase, Phase::Retracting { .. })
    }

    /// True while showing the non-animated static ring.
    pub fn is_static(&self) -> bool {
        matches!(self.phase, Phase::Static)
    }

    /// Shortest remaining duration until the oldest pending launch hits the 20 s timeout.
    pub fn next_timeout_delay(&self, now: Duration) -> Option<Duration> {
        let oldest = self.pending.iter().map(|l| l.launched_at).min()?;
        let expires_at = oldest.saturating_add(LAUNCH_TIMEOUT);
        Some(expires_at.saturating_sub(now))
    }

    /// Snap immediately out of running animations when the user toggles Animations off.
    pub fn set_animations_disabled(&mut self) {
        self.phase = if self.pending.is_empty() {
            Phase::Idle
        } else {
            Phase::Static
        };
    }

    /// Records a new application launch and enters (or continues) the launch feedback animation.
    pub fn start_launch(
        &mut self,
        app_id: String,
        exec_name: String,
        now: Duration,
        animations_enabled: bool,
    ) {
        self.prune_expired(now);
        self.pending.push(PendingLaunch {
            app_id,
            exec_name,
            launched_at: now,
        });

        if !animations_enabled {
            self.phase = Phase::Static;
            return;
        }

        match self.phase {
            Phase::Idle | Phase::Dissolving { .. } => {
                self.phase = Phase::Entering {
                    start: now,
                    initial_progress: 0.0,
                    progress: 0.0,
                    spin_origin: now,
                    spin_angle: -FRAC_PI_4,
                    shimmer_phase: 0.0,
                };
            }
            Phase::Static => {
                self.phase = Phase::Spinning {
                    spin_origin: now,
                    spin_angle: -FRAC_PI_4,
                    shimmer_phase: 0.0,
                };
            }
            Phase::Entering { .. } | Phase::Spinning { .. } => {
                // Keep the single active indicator running smoothly without restarting.
            }
            Phase::Retracting {
                progress,
                spin_origin,
                spin_angle,
                shimmer_phase,
                ..
            } => {
                // Seamlessly reverse retraction back into entering from the matching curve point.
                let resumed = (1.0 - progress).clamp(0.0, 1.0);
                if resumed >= 0.999 {
                    self.phase = Phase::Spinning {
                        spin_origin,
                        spin_angle,
                        shimmer_phase,
                    };
                } else {
                    self.phase = Phase::Entering {
                        start: now,
                        initial_progress: resumed,
                        progress: resumed,
                        spin_origin,
                        spin_angle,
                        shimmer_phase,
                    };
                }
            }
        }
    }

    /// Consumes a pending launch when a new top-level window maps.
    ///
    /// Matches `win_app_id` against pending launches first (same rules as `take_pending_dock_launch`);
    /// if none match, consumes the oldest pending launch started at or before `now`.
    /// Returns `true` if visual state changed and a repaint should be scheduled.
    pub fn on_window_mapped(
        &mut self,
        win_app_id: &str,
        now: Duration,
        animations_enabled: bool,
    ) -> bool {
        let expired_emptied = self.prune_expired_and_handle_timeout(now, animations_enabled);
        if self.pending.is_empty() {
            return expired_emptied;
        }

        let matched_idx = self
            .pending
            .iter()
            .position(|l| matches_launch(l, win_app_id))
            .or_else(|| {
                // Fallback: any newly mapped top-level window after a launch completes the oldest one.
                self.pending.iter().position(|l| l.launched_at <= now)
            });

        let Some(idx) = matched_idx else {
            return expired_emptied;
        };
        self.pending.remove(idx);

        if self.pending.is_empty() {
            self.begin_retract(now, animations_enabled);
            return true;
        }
        expired_emptied
    }

    /// Completes a pending launch identified by `id` (used by IPC `launch-feedback-done <id>`).
    /// Returns `true` if visual state changed.
    pub fn finish_launch_id(
        &mut self,
        id: &str,
        now: Duration,
        animations_enabled: bool,
    ) -> bool {
        let expired_emptied = self.prune_expired_and_handle_timeout(now, animations_enabled);
        if self.pending.is_empty() {
            return expired_emptied;
        }

        let Some(idx) = self.pending.iter().position(|l| matches_launch(l, id)) else {
            return expired_emptied;
        };
        self.pending.remove(idx);

        if self.pending.is_empty() {
            self.begin_retract(now, animations_enabled);
            return true;
        }
        expired_emptied
    }

    /// Advances timeouts and animation phases at presentation timestamp `now`.
    /// Returns `true` if the visual state changed and requires a redraw.
    pub fn tick(&mut self, now: Duration, animations_enabled: bool) -> bool {
        let mut changed = self.prune_expired_and_handle_timeout(now, animations_enabled);

        if !animations_enabled {
            let target_static = !self.pending.is_empty();
            let next = if target_static {
                Phase::Static
            } else {
                Phase::Idle
            };
            if self.phase != next {
                self.phase = next;
                return true;
            }
            return changed;
        }

        match self.phase {
            Phase::Idle => {}
            Phase::Static => {
                if self.pending.is_empty() {
                    self.phase = Phase::Idle;
                } else {
                    self.phase = Phase::Spinning {
                        spin_origin: now,
                        spin_angle: -FRAC_PI_4,
                        shimmer_phase: 0.0,
                    };
                }
                changed = true;
            }
            Phase::Entering {
                start,
                initial_progress,
                spin_origin,
                ..
            } => {
                let (angle, shimmer) = spin_angles(spin_origin, now);
                let elapsed = now.saturating_sub(start).as_secs_f32();
                let p = (initial_progress + elapsed / ENTER_DURATION.as_secs_f32()).clamp(0.0, 1.0);
                if p >= 1.0 {
                    self.phase = Phase::Spinning {
                        spin_origin,
                        spin_angle: angle,
                        shimmer_phase: shimmer,
                    };
                } else {
                    self.phase = Phase::Entering {
                        start,
                        initial_progress,
                        progress: p,
                        spin_origin,
                        spin_angle: angle,
                        shimmer_phase: shimmer,
                    };
                }
                changed = true;
            }
            Phase::Spinning { spin_origin, .. } => {
                let (angle, shimmer) = spin_angles(spin_origin, now);
                self.phase = Phase::Spinning {
                    spin_origin,
                    spin_angle: angle,
                    shimmer_phase: shimmer,
                };
                changed = true;
            }
            Phase::Retracting {
                start,
                initial_progress,
                spin_origin,
                ..
            } => {
                let (angle, shimmer) = spin_angles(spin_origin, now);
                let elapsed = now.saturating_sub(start).as_secs_f32();
                let p =
                    (initial_progress + elapsed / RETRACT_DURATION.as_secs_f32()).clamp(0.0, 1.0);
                if p >= 1.0 {
                    self.phase = Phase::Idle;
                } else {
                    self.phase = Phase::Retracting {
                        start,
                        initial_progress,
                        progress: p,
                        spin_origin,
                        spin_angle: angle,
                        shimmer_phase: shimmer,
                    };
                }
                changed = true;
            }
            Phase::Dissolving {
                start,
                spin_angle,
                shimmer_phase,
                ..
            } => {
                let elapsed = now.saturating_sub(start).as_secs_f32();
                let p = (elapsed / DISSOLVE_DURATION.as_secs_f32()).clamp(0.0, 1.0);
                if p >= 1.0 {
                    self.phase = Phase::Idle;
                } else {
                    self.phase = Phase::Dissolving {
                        start,
                        progress: p,
                        spin_angle,
                        shimmer_phase,
                    };
                }
                changed = true;
            }
        }

        changed
    }

    /// Samples shader geometry and uniforms for the current frame around output-local cursor tip
    /// `cursor_pos`. Returns `None` when completely idle or transparent.
    pub fn sample(
        &self,
        cursor_pos: Point<f64, Logical>,
        animations_enabled: bool,
    ) -> Option<LaunchFxSample> {
        let (curve, angle, shimmer) = match self.phase {
            Phase::Idle => return None,
            Phase::Static => (eval_static_curve(), -FRAC_PI_4, 0.0),
            Phase::Entering {
                progress,
                spin_angle,
                shimmer_phase,
                ..
            } => {
                if !animations_enabled {
                    (eval_static_curve(), -FRAC_PI_4, 0.0)
                } else {
                    (eval_enter_curve(progress), spin_angle, shimmer_phase)
                }
            }
            Phase::Spinning {
                spin_angle,
                shimmer_phase,
                ..
            } => {
                if !animations_enabled {
                    (eval_static_curve(), -FRAC_PI_4, 0.0)
                } else {
                    (eval_spin_curve(), spin_angle, shimmer_phase)
                }
            }
            Phase::Retracting {
                progress,
                spin_angle,
                shimmer_phase,
                ..
            } => {
                if !animations_enabled {
                    return None;
                }
                (eval_retract_curve(progress), spin_angle, shimmer_phase)
            }
            Phase::Dissolving {
                progress,
                spin_angle,
                shimmer_phase,
                ..
            } => {
                if !animations_enabled {
                    return None;
                }
                (eval_dissolve_curve(progress), spin_angle, shimmer_phase)
            }
        };

        if curve.alpha <= 0.002 || (curve.outer_radius <= 0.05 && curve.anchor_radius <= 0.05) {
            return None;
        }

        let quad_x = cursor_pos.x.floor() as i32 - QUAD_PAD_NEG;
        let quad_y = cursor_pos.y.floor() as i32 - QUAD_PAD_NEG;
        let area = Rectangle::new(Point::from((quad_x, quad_y)), Size::from((QUAD_SIZE, QUAD_SIZE)));

        let tip_x = (cursor_pos.x - quad_x as f64) as f32;
        let tip_y = (cursor_pos.y - quad_y as f64) as f32;
        let center_x = tip_x + RING_OFFSET_LOGICAL[0] * curve.drop_travel;
        let center_y = tip_y + RING_OFFSET_LOGICAL[1] * curve.drop_travel;

        Some(LaunchFxSample {
            area,
            tip_in_quad: [tip_x, tip_y],
            center_in_quad: [center_x, center_y],
            radii: [
                curve.anchor_radius,
                curve.outer_radius,
                curve.inner_radius,
                curve.smooth_k,
            ],
            arc: [curve.arc_half_span, angle, curve.arc_gradient, shimmer],
            alpha: curve.alpha,
        })
    }

    fn prune_expired(&mut self, now: Duration) -> bool {
        let prev = self.pending.len();
        self.pending
            .retain(|l| now.saturating_sub(l.launched_at) < LAUNCH_TIMEOUT);
        self.pending.len() != prev
    }

    fn prune_expired_and_handle_timeout(
        &mut self,
        now: Duration,
        animations_enabled: bool,
    ) -> bool {
        let had_pending = !self.pending.is_empty();
        let pruned = self.prune_expired(now);
        if had_pending && self.pending.is_empty() {
            if animations_enabled {
                let (angle, shimmer) = self.current_spin_state();
                self.phase = Phase::Dissolving {
                    start: now,
                    progress: 0.0,
                    spin_angle: angle,
                    shimmer_phase: shimmer,
                };
            } else {
                self.phase = Phase::Idle;
            }
            return true;
        }
        pruned
    }

    fn begin_retract(&mut self, now: Duration, animations_enabled: bool) {
        if !animations_enabled {
            self.phase = Phase::Idle;
            return;
        }
        match self.phase {
            Phase::Idle => {}
            Phase::Entering {
                progress,
                spin_origin,
                spin_angle,
                shimmer_phase,
                ..
            } => {
                let start_p = (1.0 - progress).clamp(0.0, 1.0);
                if start_p >= 0.999 {
                    self.phase = Phase::Idle;
                } else {
                    self.phase = Phase::Retracting {
                        start: now,
                        initial_progress: start_p,
                        progress: start_p,
                        spin_origin,
                        spin_angle,
                        shimmer_phase,
                    };
                }
            }
            Phase::Spinning {
                spin_origin,
                spin_angle,
                shimmer_phase,
            } => {
                self.phase = Phase::Retracting {
                    start: now,
                    initial_progress: 0.0,
                    progress: 0.0,
                    spin_origin,
                    spin_angle,
                    shimmer_phase,
                };
            }
            Phase::Static => {
                self.phase = Phase::Retracting {
                    start: now,
                    initial_progress: 0.0,
                    progress: 0.0,
                    spin_origin: now,
                    spin_angle: -FRAC_PI_4,
                    shimmer_phase: 0.0,
                };
            }
            Phase::Retracting { .. } | Phase::Dissolving { .. } => {}
        }
    }

    fn current_spin_state(&self) -> (f32, f32) {
        match self.phase {
            Phase::Entering {
                spin_angle,
                shimmer_phase,
                ..
            }
            | Phase::Spinning {
                spin_angle,
                shimmer_phase,
                ..
            }
            | Phase::Retracting {
                spin_angle,
                shimmer_phase,
                ..
            }
            | Phase::Dissolving {
                spin_angle,
                shimmer_phase,
                ..
            } => (spin_angle, shimmer_phase),
            Phase::Idle | Phase::Static => (-FRAC_PI_4, 0.0),
        }
    }
}

/// Evaluates the droplet-emergence-to-ring curve at normalized progress `t` in `0.0..=1.0`.
pub fn eval_enter_curve(t: f32) -> LaunchCurveState {
    let t = t.clamp(0.0, 1.0);
    let alpha = smoothstep_f32(0.0, 0.14, t);

    // Anchor droplet swells right at the cursor tip, then pinches off cleanly before t = 0.52.
    let anchor_swell = smoothstep_f32(0.0, 0.16, t);
    let anchor_pinch = 1.0 - smoothstep_f32(0.20, 0.52, t);
    let anchor_radius = 2.8 * anchor_swell * anchor_pinch;

    // Traveling droplet glides along (+18, +18) and lands by t = 0.68.
    let drop_travel = ease_in_out_cubic((t / 0.68).clamp(0.0, 1.0));

    // Smooth-union metaball neck between tip and droplet while pulling away.
    let smooth_k = 6.2 * smoothstep_f32(0.02, 0.16, t) * (1.0 - smoothstep_f32(0.32, 0.52, t));

    // Once detached, droplet blooms into the 16 px 270° arc ring.
    let open = smoothstep_f32(0.45, 1.0, t);
    let drop_grow = smoothstep_f32(0.0, 0.28, t);
    let outer_radius =
        DROPLET_RADIUS * drop_grow + (RING_OUTER_RADIUS - DROPLET_RADIUS) * ease_out_cubic(open);

    let hole_t = smoothstep_f32(0.06, 0.92, open);
    let inner_radius = -2.0 + (RING_INNER_RADIUS + 2.0) * hole_t;

    let gap_t = smoothstep_f32(0.32, 1.0, open);
    let arc_half_span = PI + (ARC_HALF_SPAN_SPIN - PI) * gap_t;
    let arc_gradient = smoothstep_f32(0.45, 1.0, open);

    LaunchCurveState {
        drop_travel,
        anchor_radius,
        outer_radius,
        inner_radius,
        smooth_k,
        arc_half_span,
        arc_gradient,
        alpha,
    }
}

/// Evaluates the resting spinning-ring curve parameters.
pub fn eval_spin_curve() -> LaunchCurveState {
    LaunchCurveState {
        drop_travel: 1.0,
        anchor_radius: 0.0,
        outer_radius: RING_OUTER_RADIUS,
        inner_radius: RING_INNER_RADIUS,
        smooth_k: 0.0,
        arc_half_span: ARC_HALF_SPAN_SPIN,
        arc_gradient: 1.0,
        alpha: 1.0,
    }
}

/// Evaluates the non-animated static ring (when Animations are disabled in Settings).
pub fn eval_static_curve() -> LaunchCurveState {
    eval_spin_curve()
}

/// Evaluates the retraction curve (ring -> droplet -> absorbed into cursor tip) for `t` in `0.0..=1.0`.
pub fn eval_retract_curve(t: f32) -> LaunchCurveState {
    eval_enter_curve(1.0 - t.clamp(0.0, 1.0))
}

/// Evaluates the in-place dissolve curve (after 20 s timeout) for `t` in `0.0..=1.0`.
pub fn eval_dissolve_curve(t: f32) -> LaunchCurveState {
    let t = t.clamp(0.0, 1.0);
    let eased = ease_out_cubic(t);
    let scale = 1.0 - 0.14 * eased;
    LaunchCurveState {
        drop_travel: 1.0,
        anchor_radius: 0.0,
        outer_radius: RING_OUTER_RADIUS * scale,
        inner_radius: RING_INNER_RADIUS * scale,
        smooth_k: 0.0,
        arc_half_span: ARC_HALF_SPAN_SPIN,
        arc_gradient: 1.0,
        alpha: (1.0 - eased).clamp(0.0, 1.0),
    }
}

/// Extracts a clean executable/application identifier from a shell command argv (before wrappers
/// such as `favor-box as-user`).
pub fn exec_name_from_argv(argv: &[String]) -> String {
    let Some(first) = argv.first() else {
        return String::new();
    };
    exec_name_from_command(first, &argv[1..])
}

/// Extracts a clean executable/application identifier from `(program, args)`.
pub fn exec_name_from_command(program: &str, args: &[String]) -> String {
    let base = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .trim();

    // Unwrap `flatpak run <app_id>` so the tracked id matches the Flatpak app_id.
    if base.eq_ignore_ascii_case("flatpak") {
        if let Some(run_pos) = args.iter().position(|a| a == "run") {
            if let Some(app) = args[run_pos + 1..].iter().find(|a| !a.starts_with('-')) {
                return app.trim().to_string();
            }
        }
    }

    // Unwrap `favor-exec <path/to/app.exe>` to the target file stem when available.
    if base.eq_ignore_ascii_case("favor-exec") {
        if let Some(target) = args.iter().find(|a| !a.starts_with('-')) {
            if let Some(name) = Path::new(target).file_name().and_then(|s| s.to_str()) {
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }

    base.to_string()
}

/// Matches a window `app_id` (or explicit `launch-feedback-done <id>`) against a `PendingLaunch`,
/// mirroring `WmState::take_pending_dock_launch` and normalizing `.desktop`/`.exe` suffixes.
pub fn matches_launch(launch: &PendingLaunch, candidate: &str) -> bool {
    let needle = candidate.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    let needle_stem = strip_app_suffix(&needle);
    let needle_tail = needle_stem.rsplit('.').next().unwrap_or("");

    let id_lc = launch.app_id.trim().to_ascii_lowercase();
    let exec_lc = launch.exec_name.trim().to_ascii_lowercase();
    let id_stem = strip_app_suffix(&id_lc);
    let exec_stem = strip_app_suffix(&exec_lc);
    let id_tail = id_stem.rsplit('.').next().unwrap_or("");

    id_lc == needle
        || exec_lc == needle
        || (!needle_stem.is_empty() && (id_stem == needle_stem || exec_stem == needle_stem))
        || (!needle_tail.is_empty()
            && (id_tail == needle_tail || exec_lc == needle_tail || exec_stem == needle_tail))
        || ((needle.contains("wezterm") || needle == "favor-terminal")
            && (id_lc == "favor-terminal"
                || exec_lc.contains("terminal")
                || exec_lc.contains("wezterm")))
}

fn strip_app_suffix(s: &str) -> &str {
    s.strip_suffix(".desktop")
        .or_else(|| s.strip_suffix(".exe"))
        .unwrap_or(s)
}

fn spin_angles(origin: Duration, now: Duration) -> (f32, f32) {
    let elapsed = now.saturating_sub(origin).as_secs_f32();
    let angle = (-FRAC_PI_4 + (elapsed / SPIN_PERIOD_SECS) * TAU).rem_euclid(TAU);
    let shimmer = ((elapsed / 1.35) * TAU).rem_euclid(TAU);
    (angle, shimmer)
}

/// Software RGBA8 (premultiplied) rasterizer matching `LAUNCH_FX_SHADER` for Pixman fallback.
pub fn rasterize_sample_rgba(
    sample: &LaunchFxSample,
    accent_rgb: [f32; 3],
    dark: bool,
    scale: f64,
) -> (i32, i32, Vec<u8>) {
    let scale_f = scale.clamp(1.0, 4.0) as f32;
    let w = ((sample.area.size.w as f32) * scale_f).round().max(1.0) as i32;
    let h = ((sample.area.size.h as f32) * scale_f).round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w as usize) * (h as usize) * 4];
    if sample.alpha <= 0.002 {
        return (w, h, pixels);
    }

    let inv_w = sample.area.size.w as f32 / w as f32;
    let inv_h = sample.area.size.h as f32 / h as f32;
    let aa = (0.65 / scale_f).max(0.35);
    let dark_f = if dark { 1.0_f32 } else { 0.0_f32 };
    let sh_strength = 0.24 + (0.36 - 0.24) * dark_f;

    let [anchor_r, outer_r, inner_r, smooth_k] = sample.radii;
    let [arc_half, angle, grad, shimmer] = sample.arc;
    let ca = angle.cos();
    let sa = angle.sin();
    let base_col = [
        lerp(accent_rgb[0] * 0.90, lerp(accent_rgb[0], 1.0, 0.12), dark_f),
        lerp(accent_rgb[1] * 0.90, lerp(accent_rgb[1], 1.0, 0.12), dark_f),
        lerp(accent_rgb[2] * 0.90, lerp(accent_rgb[2], 1.0, 0.12), dark_f),
    ];
    let hi_col = [
        lerp(lerp(accent_rgb[0], 1.0, 0.52), lerp(accent_rgb[0], 1.0, 0.68), dark_f),
        lerp(lerp(accent_rgb[1], 1.0, 0.52), lerp(accent_rgb[1], 1.0, 0.68), dark_f),
        lerp(lerp(accent_rgb[2], 1.0, 0.52), lerp(accent_rgb[2], 1.0, 0.68), dark_f),
    ];

    let eval_sdf = |px: f32, py: f32| -> f32 {
        let qx = px - sample.center_in_quad[0];
        let qy = py - sample.center_in_quad[1];
        let len = qx.hypot(qy);
        let d_base = (len - outer_r).max(inner_r - len);
        let d_drop = if arc_half >= 3.135 || inner_r <= 0.01 {
            d_base
        } else {
            let rx = qx * ca + qy * sa;
            let ry = (-qx * sa + qy * ca).abs();
            let ang = if len > 0.0001 { ry.atan2(rx) } else { PI };
            if ang <= arc_half {
                d_base
            } else {
                let r_mid = 0.5 * (outer_r + inner_r);
                let half_w = 0.5 * (outer_r - inner_r);
                let ex = r_mid * arc_half.cos();
                let ey = r_mid * arc_half.sin();
                (rx - ex).hypot(ry - ey) - half_w
            }
        };
        if anchor_r <= 0.01 {
            d_drop
        } else {
            let d_anchor = (px - sample.tip_in_quad[0]).hypot(py - sample.tip_in_quad[1]) - anchor_r;
            if smooth_k <= 0.001 {
                d_anchor.min(d_drop)
            } else {
                let h_s = (smooth_k - (d_anchor - d_drop).abs()).max(0.0) / smooth_k;
                d_anchor.min(d_drop) - h_s * h_s * smooth_k * 0.25
            }
        }
    };

    for y in 0..h {
        let py = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let px = (x as f32 + 0.5) * inv_w;
            let d = eval_sdf(px, py);
            let d_sh = eval_sdf(px, py - 1.15);
            if d > 4.0 && d_sh > 3.5 {
                continue;
            }
            let cov = 1.0 - smoothstep_f32(-aa, aa, d);
            let sh_soft = 1.0 - smoothstep_f32(-0.4, 3.0, d_sh);

            let qx = px - sample.center_in_quad[0];
            let qy = py - sample.center_in_quad[1];
            let rx = qx * ca + qy * sa;
            let ry = -qx * sa + qy * ca;
            let signed_ang = if rx.hypot(ry) > 0.0001 {
                ry.atan2(rx)
            } else {
                0.0
            };
            let arc_u = ((signed_ang + arc_half) / (2.0 * arc_half.max(0.001))).clamp(0.0, 1.0);
            let wave = 0.5 + 0.5 * (arc_u * TAU - shimmer).sin();
            let head_glow = arc_u.powf(2.1);
            let tail_fade = lerp(1.0, 0.38 + 0.62 * arc_u.powf(0.75), grad);
            let drop_spec = (1.0 - grad)
                * (1.0 - (qx + 1.4).hypot(qy + 1.4) / outer_r.max(1.0)).clamp(0.0, 1.0);
            let lift = (grad * (head_glow * 0.45 + wave * 0.14) + drop_spec * drop_spec * 0.38)
                .clamp(0.0, 0.85);
            let fg_rgb = [
                lerp(base_col[0], hi_col[0], lift),
                lerp(base_col[1], hi_col[1], lift),
                lerp(base_col[2], hi_col[2], lift),
            ];

            let fg_a = cov * tail_fade * sample.alpha;
            let sh_a = sh_soft * sh_strength * lerp(1.0, 0.50 + 0.50 * arc_u, grad) * sample.alpha;
            let glow_a = dark_f * grad * (1.0 - smoothstep_f32(0.0, 3.6, d)) * head_glow * 0.22 * sample.alpha;

            let under_a = glow_a + sh_a * (1.0 - glow_a);
            let out_r = fg_rgb[0] * fg_a + fg_rgb[0] * glow_a * (1.0 - fg_a);
            let out_g = fg_rgb[1] * fg_a + fg_rgb[1] * glow_a * (1.0 - fg_a);
            let out_b = fg_rgb[2] * fg_a + fg_rgb[2] * glow_a * (1.0 - fg_a);
            let out_a = (fg_a + under_a * (1.0 - fg_a)).clamp(0.0, 1.0);

            let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
            pixels[idx] = (out_r.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[idx + 1] = (out_g.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[idx + 2] = (out_b.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[idx + 3] = (out_a * 255.0).round() as u8;
        }
    }

    (w, h, pixels)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn smoothstep_f32(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() < 1e-6 {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_and_finish_by_matching_window() {
        let mut fx = LaunchFeedback::new();
        assert!(!fx.is_visible());
        assert!(!fx.is_animating(true));

        let t0 = Duration::from_secs(10);
        fx.start_launch("org.mozilla.firefox".into(), "firefox".into(), t0, true);
        assert!(fx.is_visible());
        assert!(fx.is_animating(true));
        assert_eq!(fx.pending_count(), 1);

        // Advance through full enter duration into spinning.
        assert!(fx.tick(t0 + ENTER_DURATION, true));
        assert!(fx.is_visible());
        assert!(fx.is_animating(true));

        // Matching window maps -> enters retracting phase, then settles to Idle.
        let t_map = t0 + Duration::from_millis(600);
        assert!(fx.on_window_mapped("firefox", t_map, true));
        assert_eq!(fx.pending_count(), 0);
        assert!(fx.is_retracting());
        assert!(fx.is_visible());

        // Mid-retract still visible and animating.
        assert!(fx.tick(t_map + Duration::from_millis(120), true));
        assert!(fx.is_visible());

        // After RETRACT_DURATION -> completely idle with zero redraws.
        assert!(fx.tick(t_map + RETRACT_DURATION, true));
        assert!(!fx.is_visible());
        assert!(!fx.is_animating(true));
        assert!(fx.sample(Point::from((100.0, 100.0)), true).is_none());
    }

    #[test]
    fn unmatched_toplevel_window_finishes_pending_launch() {
        let mut fx = LaunchFeedback::new();
        let t0 = Duration::from_secs(5);
        fx.start_launch("my-app".into(), "my-launcher-script".into(), t0, true);
        fx.tick(t0 + Duration::from_millis(500), true);

        // A top-level window with an unrelated app_id still completes the launch.
        assert!(fx.on_window_mapped("completely-different-id", t0 + Duration::from_secs(1), true));
        assert_eq!(fx.pending_count(), 0);
        assert!(fx.is_retracting());
    }

    #[test]
    fn finish_by_explicit_done_command() {
        let mut fx = LaunchFeedback::new();
        let t0 = Duration::from_secs(2);
        fx.start_launch("setup.exe".into(), "setup.exe".into(), t0, true);
        fx.tick(t0 + Duration::from_millis(400), true);

        // Unknown id does not stop the active launch.
        assert!(!fx.finish_launch_id("other.exe", t0 + Duration::from_millis(500), true));
        assert_eq!(fx.pending_count(), 1);
        assert!(!fx.is_retracting());

        // Matching id stops it cleanly.
        assert!(fx.finish_launch_id("setup.exe", t0 + Duration::from_millis(600), true));
        assert_eq!(fx.pending_count(), 0);
        assert!(fx.is_retracting());
    }

    #[test]
    fn timeout_dissolves_after_twenty_seconds() {
        let mut fx = LaunchFeedback::new();
        let t0 = Duration::from_secs(1);
        fx.start_launch("slow-app".into(), "slow-app".into(), t0, true);

        // At 19.5 s still pending and spinning.
        fx.tick(t0 + Duration::from_millis(19_500), true);
        assert_eq!(fx.pending_count(), 1);
        assert!(!fx.is_dissolving());
        assert_eq!(
            fx.next_timeout_delay(t0 + Duration::from_millis(19_500)),
            Some(Duration::from_millis(500))
        );

        // At 20.0 s timeout expires -> dissolves in place (not retracting).
        assert!(fx.tick(t0 + LAUNCH_TIMEOUT, true));
        assert_eq!(fx.pending_count(), 0);
        assert!(fx.is_dissolving());
        assert!(!fx.is_retracting());
        assert!(fx.is_visible());

        // After DISSOLVE_DURATION -> fully idle.
        assert!(fx.tick(t0 + LAUNCH_TIMEOUT + DISSOLVE_DURATION, true));
        assert!(!fx.is_visible());
        assert!(!fx.is_animating(true));
    }

    #[test]
    fn multiple_concurrent_launches_share_one_indicator_until_all_complete() {
        let mut fx = LaunchFeedback::new();
        let t0 = Duration::from_secs(10);
        fx.start_launch("favor-files".into(), "favor-files".into(), t0, true);
        fx.tick(t0 + Duration::from_millis(400), true);

        // Launch a second app while first is still spinning.
        fx.start_launch(
            "favor-settings".into(),
            "favor-settings".into(),
            t0 + Duration::from_millis(500),
            true,
        );
        assert_eq!(fx.pending_count(), 2);

        // Second app opens first -> indicator MUST remain active for the first app.
        fx.on_window_mapped("favor-settings", t0 + Duration::from_millis(900), true);
        assert_eq!(fx.pending_count(), 1);
        assert!(fx.is_visible());
        assert!(!fx.is_retracting());

        // First app opens -> now all launches are done -> retracts cleanly.
        assert!(fx.on_window_mapped("favor-files", t0 + Duration::from_millis(1400), true));
        assert_eq!(fx.pending_count(), 0);
        assert!(fx.is_retracting());
    }

    #[test]
    fn disabled_animations_show_static_ring_with_no_continuous_redraws() {
        let mut fx = LaunchFeedback::new();
        let t0 = Duration::from_secs(3);
        fx.start_launch("favor-files".into(), "favor-files".into(), t0, false);

        assert!(fx.is_visible());
        assert!(fx.is_static());
        assert!(!fx.is_animating(false));

        let sample = fx
            .sample(Point::from((200.0, 150.0)), false)
            .expect("static sample visible");
        assert!((sample.alpha - 1.0).abs() < 1e-5);
        assert!((sample.radii[1] - RING_OUTER_RADIUS).abs() < 1e-5);
        assert!((sample.radii[2] - RING_INNER_RADIUS).abs() < 1e-5);

        // Ticking before timeout causes zero redraws.
        assert!(!fx.tick(t0 + Duration::from_secs(5), false));
        assert!(fx.is_visible());

        // Timeout clears immediately without dissolve animation.
        assert!(fx.tick(t0 + LAUNCH_TIMEOUT, false));
        assert!(!fx.is_visible());
        assert!(!fx.is_animating(false));
    }

    #[test]
    fn animation_curves_match_exact_boundary_values_at_zero_and_one() {
        // Enter curve at t = 0: invisible, at cursor tip, no anchor or ring.
        let e0 = eval_enter_curve(0.0);
        assert_eq!(e0.alpha, 0.0);
        assert_eq!(e0.drop_travel, 0.0);
        assert_eq!(e0.anchor_radius, 0.0);
        assert_eq!(e0.outer_radius, 0.0);
        assert_eq!(e0.smooth_k, 0.0);
        assert!((e0.arc_half_span - PI).abs() < 1e-5);
        assert_eq!(e0.arc_gradient, 0.0);

        // Mid-enter has active metaball neck and traveling droplet.
        let emid = eval_enter_curve(0.28);
        assert!(emid.anchor_radius > 0.5);
        assert!(emid.smooth_k > 1.0);
        assert!(emid.drop_travel > 0.0 && emid.drop_travel < 1.0);
        assert!(emid.inner_radius < 0.0);

        // Enter curve at t = 1 matches spinning ring identically.
        let e1 = eval_enter_curve(1.0);
        let spin = eval_spin_curve();
        assert_eq!(e1, spin);
        assert_eq!(e1.alpha, 1.0);
        assert_eq!(e1.drop_travel, 1.0);
        assert_eq!(e1.anchor_radius, 0.0);
        assert!((e1.outer_radius - RING_OUTER_RADIUS).abs() < 1e-5);
        assert!((e1.inner_radius - RING_INNER_RADIUS).abs() < 1e-5);
        assert!((e1.arc_half_span - ARC_HALF_SPAN_SPIN).abs() < 1e-5);

        // Retract curve at t = 0 matches spinning ring; at t = 1 vanishes into cursor tip.
        let r0 = eval_retract_curve(0.0);
        let r1 = eval_retract_curve(1.0);
        assert_eq!(r0, spin);
        assert_eq!(r1, e0);

        // Dissolve curve at t = 0 matches spinning ring; at t = 1 has alpha = 0 in place.
        let d0 = eval_dissolve_curve(0.0);
        let d1 = eval_dissolve_curve(1.0);
        assert_eq!(d0, spin);
        assert_eq!(d1.alpha, 0.0);
        assert_eq!(d1.drop_travel, 1.0);
        assert!(d1.outer_radius < RING_OUTER_RADIUS);

        // Clamping out-of-range inputs stays well-defined.
        assert_eq!(eval_enter_curve(-0.5), e0);
        assert_eq!(eval_enter_curve(1.5), e1);
        assert_eq!(eval_retract_curve(-0.5), r0);
        assert_eq!(eval_retract_curve(1.5), r1);
        assert_eq!(eval_dissolve_curve(-0.5), d0);
        assert_eq!(eval_dissolve_curve(1.5), d1);
    }

    #[test]
    fn exec_name_extraction_handles_paths_flatpak_and_favor_exec() {
        assert_eq!(
            exec_name_from_argv(&["/usr/bin/favor-files".into(), "/home".into()]),
            "favor-files"
        );
        assert_eq!(
            exec_name_from_argv(&[
                "flatpak".into(),
                "run".into(),
                "--branch=stable".into(),
                "org.gimp.GIMP".into()
            ]),
            "org.gimp.GIMP"
        );
        assert_eq!(
            exec_name_from_argv(&["favor-exec".into(), "/tmp/notepad.exe".into()]),
            "notepad.exe"
        );
    }

    #[test]
    fn software_rasterizer_renders_visible_ring_pixels() {
        let mut fx = LaunchFeedback::new();
        fx.start_launch("app".into(), "app".into(), Duration::from_secs(1), false);
        let sample = fx
            .sample(Point::from((50.5, 60.25)), false)
            .expect("sample present");
        let (w, h, rgba) = rasterize_sample_rgba(&sample, [0.23, 0.51, 0.96], true, 1.0);
        assert_eq!(w, QUAD_SIZE);
        assert_eq!(h, QUAD_SIZE);
        let non_zero = rgba.chunks_exact(4).filter(|px| px[3] > 20).count();
        assert!(non_zero > 40, "expected visible ring pixels, got {non_zero}");
    }
}
