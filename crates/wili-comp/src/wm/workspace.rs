use std::time::Duration;

use crate::anim::{Spring1D, SpringParams};

/// Active horizontal spring transition between two workspaces.
#[derive(Debug, Clone)]
pub struct WorkspaceTransition {
    pub from: u32,
    pub to: u32,
    /// `+1.0` when moving to a higher workspace index (slides left), `-1.0` for lower.
    pub direction: f64,
    pub spring: Spring1D,
}

/// Manages the configured set of virtual workspaces (1-based externally) and slide animations.
#[derive(Debug)]
pub struct WorkspaceManager {
    count: u32,
    active: u32,
    transition: Option<WorkspaceTransition>,
    cascade_counters: Vec<u32>,
}

impl WorkspaceManager {
    pub fn new(count: u32) -> Self {
        let count = count.max(1);
        Self {
            count,
            active: 1,
            transition: None,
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

    pub fn set_count(&mut self, new_count: u32) {
        let new_count = new_count.max(1);
        self.count = new_count;
        self.cascade_counters.resize(new_count as usize, 0);
        if self.active > new_count {
            self.active = new_count;
            self.transition = None;
        }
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
        self.active = target;

        if animate {
            let direction = if target > from { 1.0 } else { -1.0 };
            self.transition = Some(WorkspaceTransition {
                from,
                to: target,
                direction,
                spring: Spring1D::new(0.0, 1.0, SpringParams::workspace()),
            });
        } else {
            self.transition = None;
        }

        Some((from, target))
    }

    pub fn is_animating(&self) -> bool {
        self.transition
            .as_ref()
            .is_some_and(|t| !t.spring.is_settled())
    }

    pub fn advance(&mut self, dt: Duration) -> bool {
        let Some(transition) = self.transition.as_mut() else {
            return false;
        };
        let changed = transition.spring.advance(dt);
        if transition.spring.is_settled() {
            self.transition = None;
        }
        changed
    }

    pub fn cancel_animation(&mut self) {
        self.transition = None;
    }

    /// During a slide animation, returns `(from_ws, from_dx, to_ws, to_dx)` in logical pixels.
    pub fn slide_offsets(&self, output_width: f64) -> Option<(u32, f64, u32, f64)> {
        let t = self.transition.as_ref()?;
        let progress = t.spring.value();
        let from_dx = -t.direction * progress * output_width;
        let to_dx = t.direction * (1.0 - progress) * output_width;
        Some((t.from, from_dx, t.to, to_dx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
