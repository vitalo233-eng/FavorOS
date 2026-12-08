//! Animated terminal cursor: critically-damped 4-corner spring flight with Neovide/kitty-style
//! `cursor_trail`, instant snap on large jumps, and smooth ease-in-out blink.

use alacritty_terminal::vte::ansi::CursorShape;

/// Vertical jump larger than this many rows snaps immediately (screen clear, tab switch).
pub const JUMP_ROW_THRESHOLD: usize = 8;

/// Natural angular frequency (rad/s) for leading corners (~95 ms settle).
const OMEGA_LEAD: f32 = 56.0;
/// Natural angular frequency (rad/s) for trailing corners (~155 ms settle, creates the trail).
const OMEGA_TRAIL: f32 = 34.0;
/// Position epsilon (px) below which a corner spring is considered settled.
const SETTLE_POS_EPS: f32 = 0.2;
/// Velocity epsilon (px/s) below which a corner spring is considered settled.
const SETTLE_VEL_EPS: f32 = 1.5;

/// Seconds of idle time after typing/cursor movement before smooth blinking begins.
const BLINK_IDLE_DELAY_S: f32 = 0.55;
/// Full smooth-blink cycle duration in seconds.
const BLINK_CYCLE_S: f32 = 1.15;

/// Exact analytical critically-damped 1D spring.
///
/// Starting from rest (`vel == 0`), `pos(t)` approaches `target` strictly monotonically
/// with zero overshoot for any positive `dt` and `omega`.
#[derive(Debug, Clone, Copy, Default)]
struct Spring1D {
    pos: f32,
    vel: f32,
    target: f32,
    omega: f32,
}

impl Spring1D {
    fn snapped(value: f32) -> Self {
        Self {
            pos: value,
            vel: 0.0,
            target: value,
            omega: OMEGA_LEAD,
        }
    }

    fn snap(&mut self, value: f32) {
        self.pos = value;
        self.vel = 0.0;
        self.target = value;
    }

    fn set_target(&mut self, target: f32, omega: f32) {
        self.target = target;
        self.omega = omega;
    }

    /// Advances the spring analytically by `dt` seconds. Returns true if still moving.
    fn step(&mut self, dt: f32) -> bool {
        let d = self.pos - self.target;
        if d.abs() <= SETTLE_POS_EPS && self.vel.abs() <= SETTLE_VEL_EPS {
            self.pos = self.target;
            self.vel = 0.0;
            return false;
        }
        let dt = dt.clamp(0.0, 0.05);
        let w = self.omega.max(1.0);
        let e = (-w * dt).exp();
        let c2 = self.vel + w * d;
        let new_d = (d + c2 * dt) * e;
        let new_v = (self.vel - w * c2 * dt) * e;
        self.pos = self.target + new_d;
        self.vel = new_v;

        if new_d.abs() <= SETTLE_POS_EPS && new_v.abs() <= SETTLE_VEL_EPS {
            self.pos = self.target;
            self.vel = 0.0;
            false
        } else {
            true
        }
    }

    fn is_moving(&self) -> bool {
        (self.pos - self.target).abs() > SETTLE_POS_EPS || self.vel.abs() > SETTLE_VEL_EPS
    }
}

/// 2D point in viewport pixel coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point2 {
    pub x: f32,
    pub y: f32,
}

/// Rendered cursor geometry for one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorFrame {
    /// Four quad corners in clockwise order: `[top_left, top_right, bottom_right, bottom_left]`.
    pub corners: [Point2; 4],
    /// Target (snapped) cell-aligned rectangle `[x, y, w, h]`.
    pub target_rect: [f32; 4],
    /// Effective opacity `0.0..=1.0` (incorporating smooth blink).
    pub alpha: f32,
    /// Shape to draw (`HollowBlock` when unfocused).
    pub shape: CursorShape,
    /// Whether the cursor is currently visible at all.
    pub visible: bool,
    /// True when the quad is stretched in flight (trail active).
    pub trailing: bool,
}

/// Manages cursor flight, Neovide/kitty corner-trail deformation, and smooth ease-in-out blinking.
#[derive(Debug, Clone)]
pub struct CursorAnimator {
    /// Corner order: 0 = TL, 1 = TR, 2 = BR, 3 = BL.
    corners_x: [Spring1D; 4],
    corners_y: [Spring1D; 4],
    initialized: bool,
    last_cell: (usize, usize),
    target_rect: [f32; 4],
    shape: CursorShape,
    focused: bool,
    visible: bool,
    animations_enabled: bool,
    blink_enabled: bool,
    /// Elapsed idle time since last cursor motion or keystroke (seconds).
    idle_s: f32,
}

impl Default for CursorAnimator {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorAnimator {
    pub fn new() -> Self {
        Self {
            corners_x: [Spring1D::snapped(0.0); 4],
            corners_y: [Spring1D::snapped(0.0); 4],
            initialized: false,
            last_cell: (0, 0),
            target_rect: [0.0; 4],
            shape: CursorShape::Block,
            focused: true,
            visible: true,
            animations_enabled: true,
            blink_enabled: true,
            idle_s: 0.0,
        }
    }

    /// Configures animation and blinking preferences.
    pub fn configure(&mut self, animations_enabled: bool, blink_enabled: bool) {
        self.animations_enabled = animations_enabled;
        self.blink_enabled = blink_enabled;
        if !animations_enabled {
            self.snap_to_target();
        }
    }

    /// Updates focus state (unfocused renders as hollow block and does not blink).
    pub fn set_focused(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            self.idle_s = 0.0;
        }
    }

    /// Returns whether the cursor currently tracks a focused terminal.
    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// Marks user typing activity so the cursor pauses blinking immediately.
    pub fn notify_typing(&mut self) {
        self.idle_s = 0.0;
    }

    /// Forces the cursor to snap without flight on the next update (tab switch, clear, resize).
    pub fn reset_snap(&mut self) {
        self.initialized = false;
    }

    /// Updates target cursor cell and shape.
    ///
    /// `cell_x`, `cell_y` are the pixel top-left of the cursor's cell in viewport coordinates;
    /// `cell_w`, `cell_h` are the cell pixel dimensions (2 * cell_w for wide chars).
    #[allow(clippy::too_many_arguments)]
    pub fn set_target(
        &mut self,
        col: usize,
        row: usize,
        cell_x: f32,
        cell_y: f32,
        cell_w: f32,
        cell_h: f32,
        shape: CursorShape,
        visible: bool,
    ) {
        self.visible = visible;
        let effective_shape = if !self.focused && shape != CursorShape::Hidden {
            CursorShape::HollowBlock
        } else {
            shape
        };
        self.shape = effective_shape;

        let rect = shape_rect(cell_x, cell_y, cell_w, cell_h, effective_shape);
        let new_corners = rect_corners(rect);
        let rect_changed = (rect[0] - self.target_rect[0]).abs() > 0.01
            || (rect[1] - self.target_rect[1]).abs() > 0.01
            || (rect[2] - self.target_rect[2]).abs() > 0.01
            || (rect[3] - self.target_rect[3]).abs() > 0.01;

        let row_delta = row.abs_diff(self.last_cell.1);
        let should_snap = !self.initialized
            || !self.animations_enabled
            || !visible
            || row_delta > JUMP_ROW_THRESHOLD;

        self.target_rect = rect;
        self.last_cell = (col, row);

        if should_snap {
            for i in 0..4 {
                self.corners_x[i].snap(new_corners[i].x);
                self.corners_y[i].snap(new_corners[i].y);
            }
            self.initialized = true;
            if rect_changed {
                self.idle_s = 0.0;
            }
            return;
        }

        if !rect_changed {
            return;
        }

        self.idle_s = 0.0;

        // Compute motion vector from current centroid to new target centroid so leading corners
        // move with OMEGA_LEAD and trailing corners follow with OMEGA_TRAIL (creating the trail).
        let cur_cx = 0.25 * self.corners_x.iter().map(|s| s.pos).sum::<f32>();
        let cur_cy = 0.25 * self.corners_y.iter().map(|s| s.pos).sum::<f32>();
        let new_cx = rect[0] + rect[2] * 0.5;
        let new_cy = rect[1] + rect[3] * 0.5;
        let dx = new_cx - cur_cx;
        let dy = new_cy - cur_cy;
        let dist = (dx * dx + dy * dy).sqrt();

        if dist < 0.5 {
            for i in 0..4 {
                self.corners_x[i].set_target(new_corners[i].x, OMEGA_LEAD);
                self.corners_y[i].set_target(new_corners[i].y, OMEGA_LEAD);
            }
            return;
        }

        let nx = dx / dist;
        let ny = dy / dist;

        // Project each corner's offset from the target center onto the travel direction.
        let mut dots = [0.0f32; 4];
        let mut min_dot = f32::INFINITY;
        let mut max_dot = f32::NEG_INFINITY;
        for i in 0..4 {
            let ox = new_corners[i].x - new_cx;
            let oy = new_corners[i].y - new_cy;
            let dot = ox * nx + oy * ny;
            dots[i] = dot;
            min_dot = min_dot.min(dot);
            max_dot = max_dot.max(dot);
        }
        let span = (max_dot - min_dot).max(1e-4);

        for i in 0..4 {
            // t = 1.0 for leading edge corners, 0.0 for trailing edge corners.
            let t = ((dots[i] - min_dot) / span).clamp(0.0, 1.0);
            let omega = OMEGA_TRAIL + (OMEGA_LEAD - OMEGA_TRAIL) * t;
            self.corners_x[i].set_target(new_corners[i].x, omega);
            self.corners_y[i].set_target(new_corners[i].y, omega);
        }
    }

    fn snap_to_target(&mut self) {
        let c = rect_corners(self.target_rect);
        for i in 0..4 {
            self.corners_x[i].snap(c[i].x);
            self.corners_y[i].snap(c[i].y);
        }
    }

    /// Advances spring physics and blink timer by `dt` seconds.
    /// Returns true if the visual representation changed and needs a redraw.
    pub fn tick(&mut self, dt: f32) -> bool {
        let prev_alpha = self.blink_alpha();
        let mut moved = false;
        for i in 0..4 {
            moved |= self.corners_x[i].step(dt);
            moved |= self.corners_y[i].step(dt);
        }
        if self.focused && self.visible && self.blink_enabled && !moved {
            self.idle_s += dt.max(0.0);
        } else if moved {
            self.idle_s = 0.0;
        }
        let new_alpha = self.blink_alpha();
        moved || (new_alpha - prev_alpha).abs() > 0.004
    }

    /// True while springs are still in motion.
    pub fn is_moving(&self) -> bool {
        self.corners_x.iter().any(Spring1D::is_moving)
            || self.corners_y.iter().any(Spring1D::is_moving)
    }

    /// Returns whether high-frequency animation frames (60fps) are needed right now.
    ///
    /// When springs are settled and blink is either disabled, unfocused, or in a steady hold
    /// phase, returns `false` so CPU usage drops to 0%.
    pub fn needs_animation_frame(&self) -> bool {
        if self.is_moving() {
            return true;
        }
        if !self.visible || !self.focused || !self.blink_enabled {
            return false;
        }
        if !self.animations_enabled {
            return false;
        }
        if self.idle_s < BLINK_IDLE_DELAY_S {
            return false;
        }
        let phase = (self.idle_s - BLINK_IDLE_DELAY_S) % BLINK_CYCLE_S;
        // Smooth ease-in-out fade windows: 0.45..0.67 (fade out) and 0.88..1.10 (fade in).
        (0.45..=0.67).contains(&phase) || (0.88..=1.10).contains(&phase)
    }

    /// Returns the delay in milliseconds until the next blink phase transition when idle,
    /// or `None` if no blink timer is needed (unfocused / hidden / blink disabled).
    pub fn next_blink_wakeup_ms(&self) -> Option<u64> {
        if !self.visible || !self.focused || !self.blink_enabled {
            return None;
        }
        if self.is_moving() {
            return Some(16);
        }
        if self.idle_s < BLINK_IDLE_DELAY_S {
            let rem = (BLINK_IDLE_DELAY_S - self.idle_s).max(0.01);
            return Some((rem * 1000.0).ceil() as u64);
        }
        let phase = (self.idle_s - BLINK_IDLE_DELAY_S) % BLINK_CYCLE_S;
        if !self.animations_enabled {
            // Hard step blink (toggle at 0.55s and 1.15s).
            let rem = if phase < 0.575 {
                0.575 - phase
            } else {
                BLINK_CYCLE_S - phase
            };
            return Some((rem.max(0.016) * 1000.0).ceil() as u64);
        }
        if phase < 0.45 {
            Some(((0.45 - phase).max(0.016) * 1000.0).ceil() as u64)
        } else if phase <= 0.67 {
            Some(16)
        } else if phase < 0.88 {
            Some(((0.88 - phase).max(0.016) * 1000.0).ceil() as u64)
        } else if phase <= 1.10 {
            Some(16)
        } else {
            Some(((BLINK_CYCLE_S - phase + 0.45).max(0.016) * 1000.0).ceil() as u64)
        }
    }

    /// Current cursor opacity from smooth ease-in-out blink (1.0 while typing or moving).
    pub fn blink_alpha(&self) -> f32 {
        if !self.visible || self.shape == CursorShape::Hidden {
            return 0.0;
        }
        if !self.focused || !self.blink_enabled || self.is_moving() || self.idle_s < BLINK_IDLE_DELAY_S {
            return 1.0;
        }
        let phase = (self.idle_s - BLINK_IDLE_DELAY_S) % BLINK_CYCLE_S;
        if !self.animations_enabled {
            // Instant step blink when animations are disabled in Settings.
            return if phase < 0.575 { 1.0 } else { 0.0 };
        }
        if phase < 0.45 {
            1.0
        } else if phase < 0.67 {
            let t = (phase - 0.45) / 0.22;
            1.0 - ease_in_out(t) * 0.92
        } else if phase < 0.88 {
            0.08
        } else if phase < 1.10 {
            let t = (phase - 0.88) / 0.22;
            0.08 + ease_in_out(t) * 0.92
        } else {
            1.0
        }
    }

    /// Returns the renderable cursor quad for the current instant.
    pub fn frame(&self) -> CursorFrame {
        let corners = [
            Point2 { x: self.corners_x[0].pos, y: self.corners_y[0].pos },
            Point2 { x: self.corners_x[1].pos, y: self.corners_y[1].pos },
            Point2 { x: self.corners_x[2].pos, y: self.corners_y[2].pos },
            Point2 { x: self.corners_x[3].pos, y: self.corners_y[3].pos },
        ];
        CursorFrame {
            corners,
            target_rect: self.target_rect,
            alpha: self.blink_alpha(),
            shape: self.shape,
            visible: self.visible && self.shape != CursorShape::Hidden,
            trailing: self.is_moving(),
        }
    }
}

fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    0.5 - 0.5 * (t * std::f32::consts::PI).cos()
}

fn shape_rect(x: f32, y: f32, w: f32, h: f32, shape: CursorShape) -> [f32; 4] {
    match shape {
        CursorShape::Beam => {
            let bw = (w * 0.22).clamp(2.0, 3.0);
            [x, y, bw, h]
        }
        CursorShape::Underline => {
            let uh = (h * 0.14).clamp(2.0, 3.5);
            [x, y + h - uh, w, uh]
        }
        CursorShape::Block | CursorShape::HollowBlock | CursorShape::Hidden => [x, y, w, h],
    }
}

fn rect_corners(r: [f32; 4]) -> [Point2; 4] {
    let [x, y, w, h] = r;
    [
        Point2 { x, y },
        Point2 { x: x + w, y },
        Point2 { x: x + w, y: y + h },
        Point2 { x, y: y + h },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_is_monotonic_without_overshoot_and_settles_fast() {
        let mut cur = CursorAnimator::new();
        cur.set_target(0, 0, 0.0, 0.0, 10.0, 20.0, CursorShape::Block, true);
        cur.set_target(10, 0, 100.0, 0.0, 10.0, 20.0, CursorShape::Block, true);

        let mut prev_tl_x = 0.0f32;
        let mut prev_tr_x = 10.0f32;
        let mut saw_trail = false;

        for step in 0..20 {
            cur.tick(0.010); // 10ms per step (200ms total)
            let f = cur.frame();
            let tl_x = f.corners[0].x;
            let tr_x = f.corners[1].x;
            // Strictly monotonic approach without overshoot.
            assert!(tl_x >= prev_tl_x - 1e-4, "step {step}: tl went backward {tl_x} < {prev_tl_x}");
            assert!(tr_x >= prev_tr_x - 1e-4, "step {step}: tr went backward {tr_x} < {prev_tr_x}");
            assert!(tl_x <= 100.0 + 1e-3, "tl overshot: {tl_x}");
            assert!(tr_x <= 110.0 + 1e-3, "tr overshot: {tr_x}");
            // Trail width exceeds normal cell width (10px) mid-flight.
            if (tr_x - tl_x) > 15.0 {
                saw_trail = true;
            }
            prev_tl_x = tl_x;
            prev_tr_x = tr_x;
        }
        assert!(saw_trail, "expected trailing edge to lag behind leading edge");
        // Settled within ~200ms (lead settles ~95ms, trail ~155ms).
        assert!((cur.frame().corners[0].x - 100.0).abs() < 1.0);
        assert!((cur.frame().corners[1].x - 110.0).abs() < 1.0);
    }

    #[test]
    fn large_vertical_jump_snaps_instantly() {
        let mut cur = CursorAnimator::new();
        cur.set_target(0, 0, 0.0, 0.0, 10.0, 20.0, CursorShape::Block, true);
        cur.set_target(0, 20, 0.0, 400.0, 10.0, 20.0, CursorShape::Block, true);
        assert!(!cur.is_moving());
        assert_eq!(cur.frame().corners[0].y, 400.0);
    }

    #[test]
    fn disabled_animations_snap_and_step_blink() {
        let mut cur = CursorAnimator::new();
        cur.configure(false, true);
        cur.set_target(0, 0, 0.0, 0.0, 10.0, 20.0, CursorShape::Block, true);
        cur.set_target(3, 0, 30.0, 0.0, 10.0, 20.0, CursorShape::Block, true);
        assert!(!cur.is_moving());
        assert_eq!(cur.frame().corners[0].x, 30.0);

        // Idle past delay + half-cycle -> hard 0.0 alpha (no smooth fade).
        cur.tick(BLINK_IDLE_DELAY_S + 0.7);
        assert_eq!(cur.blink_alpha(), 0.0);
    }

    #[test]
    fn smooth_blink_pauses_on_typing_and_eases_when_idle() {
        let mut cur = CursorAnimator::new();
        cur.set_target(0, 0, 0.0, 0.0, 10.0, 20.0, CursorShape::Block, true);
        cur.tick(0.3);
        assert_eq!(cur.blink_alpha(), 1.0);
        // Enter fade-out window (idle > 0.55 + 0.45 = 1.0s).
        cur.tick(0.81); // total 1.11s -> phase 0.56s (mid fade-out)
        let mid = cur.blink_alpha();
        assert!(mid > 0.1 && mid < 0.9, "expected smooth mid fade, got {mid}");
        // Typing resets blink immediately to 1.0.
        cur.notify_typing();
        assert_eq!(cur.blink_alpha(), 1.0);
    }
}
