use std::time::Duration;

use crate::anim::{Spring1D, SpringParams};

/// Maximum rubber-band excursion beyond the first or last workspace (fraction of output width).
pub const WORKSPACE_RUBBER_BAND_LIMIT: f64 = 0.25;
/// Initial resistance slope for rubber-band excursion beyond workspace strip edges.
const WORKSPACE_RUBBER_BAND_STIFFNESS: f64 = 0.40;

/// Applies asymptotic rubber-band resistance when `raw_pos` goes outside `0.0..=(count - 1)`.
pub fn apply_workspace_rubber_band(raw_pos: f64, count: u32) -> f64 {
    let max_pos = count.saturating_sub(1) as f64;
    if raw_pos < 0.0 {
        let d = -raw_pos;
        -rubber_band_curve(d)
    } else if raw_pos > max_pos {
        let d = raw_pos - max_pos;
        max_pos + rubber_band_curve(d)
    } else {
        raw_pos
    }
}

fn rubber_band_curve(overshoot: f64) -> f64 {
    let scaled = WORKSPACE_RUBBER_BAND_STIFFNESS * overshoot.max(0.0);
    WORKSPACE_RUBBER_BAND_LIMIT * scaled / (WORKSPACE_RUBBER_BAND_LIMIT + scaled)
}

/// Manages the configured set of virtual workspaces (1-based externally), continuous strip
/// gesture tracking, and spring slide animations.
#[derive(Debug)]
pub struct WorkspaceManager {
    count: u32,
    active: u32,
    last_from: u32,
    position: Spring1D,
    gesture_active: bool,
    cascade_counters: Vec<u32>,
}

impl WorkspaceManager {
    pub fn new(count: u32) -> Self {
        let count = count.max(1);
        Self {
            count,
            active: 1,
            last_from: 1,
            position: Spring1D::settled(0.0, SpringParams::workspace()),
            gesture_active: false,
            cascade_counters: vec![0; count as usize],
        }
    }

    #[inline]
    pub fn count(&self) -> u32 {
        self.count
    }

    #[inline]
    pub fn active(&self) -> u32 {
        self.active
    }

    /// Continuous 0-based workspace strip position (`0.0` = workspace 1, `1.0` = workspace 2, ...).
    /// May extend slightly outside `0.0..=(count - 1)` during edge rubber-band drags.
    #[inline]
    pub fn position(&self) -> f64 {
        self.position.value()
    }

    #[inline]
    pub fn is_gesture_active(&self) -> bool {
        self.gesture_active
    }

    pub fn set_count(&mut self, new_count: u32) {
        let new_count = new_count.max(1);
        self.count = new_count;
        self.cascade_counters.resize(new_count as usize, 0);
        if self.active > new_count {
            self.active = new_count;
            self.last_from = new_count;
            self.gesture_active = false;
            self.position.set_immediate((new_count - 1) as f64);
        }
    }

    /// Removes workspace `ws` (never the active or the only one); later workspaces shift down
    /// by one. Returns true when removed.
    pub fn remove(&mut self, ws: u32) -> bool {
        if self.count <= 1 || ws < 1 || ws > self.count || ws == self.active || self.is_transitioning() {
            return false;
        }
        self.cascade_counters.remove((ws - 1) as usize);
        self.count -= 1;
        if self.active > ws {
            self.active -= 1;
            self.position.set_immediate((self.active - 1) as f64);
        }
        if self.last_from == ws {
            self.last_from = self.active;
        } else if self.last_from > ws {
            self.last_from -= 1;
        }
        self.last_from = self.last_from.clamp(1, self.count);
        true
    }

    pub fn next_cascade_index(&mut self, workspace: u32) -> u32 {
        let idx = workspace.saturating_sub(1).min(self.count - 1) as usize;
        let current = self.cascade_counters[idx];
        self.cascade_counters[idx] = current.wrapping_add(1);
        current
    }

    /// Switch active workspace to `target` (`1..=count`). Returns `Some((old, new))` if changed.
    pub fn switch_to(&mut self, target: u32, animate: bool) -> Option<(u32, u32)> {
        if target < 1 || target > self.count || target == self.active {
            return None;
        }
        let from = self.active;
        self.last_from = from;
        self.active = target;
        self.gesture_active = false;
        self.position.set_target((target - 1) as f64, animate);
        Some((from, target))
    }

    /// Starts an interactive 1:1 horizontal workspace swipe from the current strip position.
    pub fn begin_gesture(&mut self) -> f64 {
        let cur = self.position.value();
        self.gesture_active = true;
        self.last_from = self.active;
        self.position.set_immediate(cur);
        cur
    }

    /// Updates the continuous workspace strip position during an interactive swipe, applying
    /// rubber-band resistance past the first and last workspaces.
    pub fn update_gesture(&mut self, raw_pos: f64) -> f64 {
        let banded = apply_workspace_rubber_band(raw_pos, self.count);
        self.gesture_active = true;
        self.position.set_immediate(banded);
        banded
    }

    /// Ends an interactive workspace swipe, snapping with a spring to `target` (`1..=count`).
    /// Returns `Some((old, new))` if the active workspace changed.
    pub fn finish_gesture(
        &mut self,
        target: u32,
        velocity: f64,
        animate: bool,
    ) -> Option<(u32, u32)> {
        self.gesture_active = false;
        let target = target.clamp(1, self.count);
        let old = self.active;
        self.last_from = old;
        self.active = target;
        self.position
            .set_target_with_velocity((target - 1) as f64, velocity, animate);
        (old != target).then_some((old, target))
    }

    pub fn is_animating(&self) -> bool {
        !self.gesture_active && !self.position.is_settled()
    }

    pub fn is_transitioning(&self) -> bool {
        self.gesture_active || !self.position.is_settled()
    }

    pub fn advance(&mut self, dt: Duration) -> bool {
        if self.gesture_active || self.position.is_settled() {
            return false;
        }
        self.position.advance(dt)
    }

    pub fn cancel_animation(&mut self) {
        self.gesture_active = false;
        self.position.set_immediate((self.active - 1) as f64);
    }

    /// Horizontal logical pixel offset of the active workspace (0.0 when at rest).
    pub fn active_slide_dx(&self, output_width: f64) -> f64 {
        if !self.is_transitioning() {
            return 0.0;
        }
        ((self.active - 1) as f64 - self.position.value()) * output_width
    }

    /// Returns `(workspace_id, dx_logical)` for every workspace currently visible on an output of
    /// width `output_width`, with the active workspace ordered first.
    pub fn visible_workspace_offsets(&self, output_width: f64) -> Vec<(u32, f64)> {
        if !self.is_transitioning() {
            return vec![(self.active, 0.0)];
        }
        let pos = self.position.value();
        let mut slices = Vec::with_capacity(3);
        let active_dx = ((self.active - 1) as f64 - pos) * output_width;
        if active_dx.abs() < output_width + 1.0 {
            slices.push((self.active, active_dx));
        }
        for ws in 1..=self.count {
            if ws == self.active {
                continue;
            }
            let dx = ((ws - 1) as f64 - pos) * output_width;
            if dx.abs() < output_width + 1.0 {
                slices.push((ws, dx));
            }
        }
        if slices.is_empty() {
            slices.push((self.active, active_dx));
        }
        slices
    }

    /// During a slide animation or swipe, returns `(from_ws, from_dx, to_ws, to_dx)` in logical pixels.
    pub fn slide_offsets(&self, output_width: f64) -> Option<(u32, f64, u32, f64)> {
        if !self.is_transitioning() {
            return None;
        }
        let pos = self.position.value();
        let to_ws = self.active;
        let to_dx = ((to_ws - 1) as f64 - pos) * output_width;
        let from_ws = if self.last_from != to_ws && self.last_from >= 1 && self.last_from <= self.count
        {
            self.last_from
        } else if pos > (to_ws - 1) as f64 && to_ws < self.count {
            to_ws + 1
        } else if pos < (to_ws - 1) as f64 && to_ws > 1 {
            to_ws - 1
        } else {
            to_ws
        };
        let from_dx = ((from_ws - 1) as f64 - pos) * output_width;
        Some((from_ws, from_dx, to_ws, to_dx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_workspaces_keeps_the_active_one() {
        let mut ws = WorkspaceManager::new(4);
        ws.switch_to(3, false);
        assert!(!ws.remove(3), "active stays");
        assert!(ws.remove(1));
        assert_eq!((ws.count(), ws.active()), (3, 2));
        assert!((ws.position() - 1.0).abs() < 1e-9);
        assert!(ws.remove(3));
        assert!(ws.remove(1));
        assert_eq!((ws.count(), ws.active()), (1, 1));
        assert!(!ws.remove(1), "the last workspace stays");
    }

    #[test]
    fn workspace_slide_direction_and_settling() {
        let mut ws = WorkspaceManager::new(4);
        assert_eq!(ws.active(), 1);
        assert_eq!(ws.switch_to(1, true), None);
        assert_eq!(ws.switch_to(5, true), None);

        assert_eq!(ws.switch_to(2, true), Some((1, 2)));
        assert_eq!(ws.active(), 2);
        assert!(ws.is_animating());

        let (from, from_dx, to, to_dx) = ws.slide_offsets(1920.0).expect("transition active");
        assert_eq!((from, to), (1, 2));
        assert!((from_dx - 0.0).abs() < 1e-6);
        assert!((to_dx - 1920.0).abs() < 1e-6);

        for _ in 0..30 {
            ws.advance(Duration::from_millis(16));
        }
        assert!(!ws.is_animating());
        assert!(ws.slide_offsets(1920.0).is_none());
    }

    #[test]
    fn workspace_rubber_band_resists_edges_and_stays_bounded() {
        // Interior passes through 1:1.
        assert!((apply_workspace_rubber_band(0.5, 4) - 0.5).abs() < 1e-9);
        assert!((apply_workspace_rubber_band(2.25, 4) - 2.25).abs() < 1e-9);

        // Left edge resists and stays strictly within (-WORKSPACE_RUBBER_BAND_LIMIT, 0).
        let left_small = apply_workspace_rubber_band(-0.5, 4);
        let left_large = apply_workspace_rubber_band(-5.0, 4);
        assert!(left_small < 0.0 && left_small > -0.5);
        assert!(left_large < left_small && left_large > -WORKSPACE_RUBBER_BAND_LIMIT);

        // Right edge resists and stays strictly within (3.0, 3.0 + WORKSPACE_RUBBER_BAND_LIMIT).
        let right_small = apply_workspace_rubber_band(3.5, 4);
        let right_large = apply_workspace_rubber_band(10.0, 4);
        assert!(right_small > 3.0 && right_small < 3.5);
        assert!(right_large > right_small && right_large < 3.0 + WORKSPACE_RUBBER_BAND_LIMIT);
    }
}
