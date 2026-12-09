//! GNOME-style multi-finger touchpad swipe gesture recognition and 1:1 progress tracking.
//!
//! - Vertical 3/4-finger swipes drive `Desktop <-> Overview <-> AppGrid` directly 1:1 with finger
//!   motion and settle with a critically damped spring on release (threshold >= 30% or velocity).
//! - Horizontal 3/4-finger swipes slide the workspace strip 1:1 with rubber-band edge resistance
//!   and settle to the nearest/flicked workspace on release. Works both on desktop and in Overview.

/// Minimum accumulated motion (in libinput normalized units) before locking gesture axis.
pub const AXIS_LOCK_THRESHOLD: f64 = 4.0;
/// Full swipe distance (libinput units) for 0 -> 1 Overview or App Grid transition.
pub const OVERVIEW_SWIPE_DISTANCE: f64 = 250.0;
/// Full swipe distance (libinput units) for a 1-workspace horizontal shift.
pub const WORKSPACE_SWIPE_DISTANCE: f64 = 320.0;
/// Progress fraction (0.0..=1.0) past which releasing fingers commits to the next stage/workspace.
pub const GESTURE_COMMIT_THRESHOLD: f64 = 0.30;
/// Normalized release velocity (full transitions/sec) that commits a quick flick even below 30%.
pub const GESTURE_VELOCITY_THRESHOLD: f64 = 1.2;
/// If no update arrived for more than this duration before release, treat release velocity as zero.
const VELOCITY_STALE_MS: u32 = 80;
/// Exponential moving average smoothing factor for instantaneous swipe velocity.
const VELOCITY_EMA_ALPHA: f64 = 0.65;

/// Discrete vertical overview stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewStage {
    /// Normal desktop (overview closed).
    Desktop,
    /// Overview open showing arranged windows and workspace strip (`mode == 0`).
    Overview,
    /// Overview open showing the application grid (`mode == 1`).
    AppGrid,
}

#[derive(Debug, Clone, Copy)]
enum SwipeAxis {
    Pending,
    Vertical {
        start_stage: OverviewStage,
        start_progress: f64,
        start_apps_progress: f64,
        last_progress: f64,
        last_apps_progress: f64,
    },
    Horizontal {
        start_ws: u32,
        start_pos: f64,
        last_raw_pos: f64,
    },
}

/// Active multi-finger touchpad swipe gesture state tracked by the compositor.
#[derive(Debug, Clone, Copy)]
pub struct ActiveSwipe {
    pub fingers: u32,
    axis: SwipeAxis,
    accum_dx: f64,
    accum_dy: f64,
    vel_x: f64,
    vel_y: f64,
    last_time_ms: u32,
}

/// Gesture tracking container owned by `FavorState`.
#[derive(Debug, Default)]
pub struct SwipeGestureState {
    active: Option<ActiveSwipe>,
}

/// Action produced when a swipe gesture updates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SwipeUpdateOutcome {
    /// Axis not yet locked (motion below `AXIS_LOCK_THRESHOLD`).
    Pending,
    /// Just locked onto the vertical axis; caller should initialize overview gesture tracking.
    LockVertical,
    /// Just locked onto the horizontal axis; caller should initialize workspace gesture tracking.
    LockHorizontal,
    /// Apply direct 1:1 vertical overview progress (`0.0..=1.0`) and app-grid progress (`0.0..=1.0`).
    OverviewProgress { progress: f64, apps_progress: f64 },
    /// Apply direct 1:1 raw horizontal workspace strip position (before rubber-band).
    WorkspaceRawPos(f64),
}

/// Action produced when a swipe gesture ends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SwipeEndOutcome {
    /// Gesture ended before locking onto an axis.
    Ignored,
    /// Settle vertical overview springs toward `target` with normalized initial velocities.
    OverviewCommit {
        target: OverviewStage,
        progress_vel: f64,
        apps_vel: f64,
    },
    /// Settle workspace strip spring toward `target_ws` (`1..=count`) with normalized initial velocity.
    WorkspaceCommit { target_ws: u32, velocity: f64 },
}

impl SwipeGestureState {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn begin(&mut self, fingers: u32, time_ms: u32) {
        self.active = Some(ActiveSwipe {
            fingers,
            axis: SwipeAxis::Pending,
            accum_dx: 0.0,
            accum_dy: 0.0,
            vel_x: 0.0,
            vel_y: 0.0,
            last_time_ms: time_ms,
        });
    }

    /// Cancels and drops any active gesture state (e.g., on VT switch or session lock).
    pub fn clear(&mut self) {
        self.active = None;
    }

    /// Feeds a `GestureSwipeUpdate` delta `(dx, dy)` in libinput units.
    pub fn update(&mut self, dx: f64, dy: f64, time_ms: u32) -> Option<SwipeUpdateOutcome> {
        let swipe = self.active.as_mut()?;
        let dt_ms = time_ms.saturating_sub(swipe.last_time_ms);
        if (1..=250).contains(&dt_ms) {
            let dt = dt_ms as f64 / 1000.0;
            let inst_vx = dx / dt;
            let inst_vy = dy / dt;
            swipe.vel_x = VELOCITY_EMA_ALPHA * inst_vx + (1.0 - VELOCITY_EMA_ALPHA) * swipe.vel_x;
            swipe.vel_y = VELOCITY_EMA_ALPHA * inst_vy + (1.0 - VELOCITY_EMA_ALPHA) * swipe.vel_y;
        } else if dt_ms > 250 {
            swipe.vel_x = 0.0;
            swipe.vel_y = 0.0;
        }
        swipe.last_time_ms = time_ms;
        swipe.accum_dx += dx;
        swipe.accum_dy += dy;

        match swipe.axis {
            SwipeAxis::Pending => {
                if swipe.accum_dx.abs() >= AXIS_LOCK_THRESHOLD
                    || swipe.accum_dy.abs() >= AXIS_LOCK_THRESHOLD
                {
                    if swipe.accum_dy.abs() > swipe.accum_dx.abs() {
                        Some(SwipeUpdateOutcome::LockVertical)
                    } else {
                        Some(SwipeUpdateOutcome::LockHorizontal)
                    }
                } else {
                    Some(SwipeUpdateOutcome::Pending)
                }
            }
            SwipeAxis::Vertical { .. } => Some(Self::eval_vertical(swipe)),
            SwipeAxis::Horizontal { .. } => Some(Self::eval_horizontal(swipe)),
        }
    }

    /// Completes locking onto the vertical axis and immediately evaluates the current progress.
    pub fn lock_vertical(
        &mut self,
        start_stage: OverviewStage,
        start_progress: f64,
        start_apps_progress: f64,
    ) -> Option<SwipeUpdateOutcome> {
        let swipe = self.active.as_mut()?;
        swipe.axis = SwipeAxis::Vertical {
            start_stage,
            start_progress,
            start_apps_progress,
            last_progress: start_progress,
            last_apps_progress: start_apps_progress,
        };
        Some(Self::eval_vertical(swipe))
    }

    /// Completes locking onto the horizontal axis and immediately evaluates the current strip position.
    pub fn lock_horizontal(&mut self, start_ws: u32, start_pos: f64) -> Option<SwipeUpdateOutcome> {
        let swipe = self.active.as_mut()?;
        swipe.axis = SwipeAxis::Horizontal {
            start_ws,
            start_pos,
            last_raw_pos: start_pos,
        };
        Some(Self::eval_horizontal(swipe))
    }

    fn eval_vertical(swipe: &mut ActiveSwipe) -> SwipeUpdateOutcome {
        let SwipeAxis::Vertical {
            start_stage,
            start_progress,
            start_apps_progress,
            last_progress,
            last_apps_progress,
        } = &mut swipe.axis
        else {
            return SwipeUpdateOutcome::Pending;
        };

        // Swiping up has negative dy in libinput -> positive upward progress.
        let delta = -swipe.accum_dy / OVERVIEW_SWIPE_DISTANCE;
        let (progress, apps_progress) = match *start_stage {
            OverviewStage::Desktop => ((*start_progress + delta).clamp(0.0, 1.0), 0.0),
            OverviewStage::Overview => {
                let s = (*start_progress + *start_apps_progress + delta).clamp(0.0, 2.0);
                (s.clamp(0.0, 1.0), (s - 1.0).clamp(0.0, 1.0))
            }
            OverviewStage::AppGrid => (1.0, (*start_apps_progress + delta).clamp(0.0, 1.0)),
        };
        *last_progress = progress;
        *last_apps_progress = apps_progress;
        SwipeUpdateOutcome::OverviewProgress {
            progress,
            apps_progress,
        }
    }

    fn eval_horizontal(swipe: &mut ActiveSwipe) -> SwipeUpdateOutcome {
        let SwipeAxis::Horizontal {
            start_pos,
            last_raw_pos,
            ..
        } = &mut swipe.axis
        else {
            return SwipeUpdateOutcome::Pending;
        };

        // Swiping left (dx < 0) pulls the strip left, increasing workspace index.
        let raw_pos = *start_pos - swipe.accum_dx / WORKSPACE_SWIPE_DISTANCE;
        *last_raw_pos = raw_pos;
        SwipeUpdateOutcome::WorkspaceRawPos(raw_pos)
    }

    /// The horizontal swipe started on the last workspace and was pulled (or flicked) towards
    /// a next one that does not exist yet.
    pub fn pulls_past_last(&self, time_ms: u32, ws_count: u32) -> bool {
        let Some(swipe) = self.active.as_ref() else { return false };
        let SwipeAxis::Horizontal { start_ws, start_pos, last_raw_pos } = swipe.axis else { return false };
        let stale = time_ms.saturating_sub(swipe.last_time_ms) > VELOCITY_STALE_MS;
        let ws_vel = if stale { 0.0 } else { -swipe.vel_x / WORKSPACE_SWIPE_DISTANCE };
        start_ws >= ws_count
            && (last_raw_pos - start_pos >= GESTURE_COMMIT_THRESHOLD || ws_vel >= GESTURE_VELOCITY_THRESHOLD)
    }

    /// Finishes the active swipe gesture and decides the discrete target stage or workspace.
    pub fn end(&mut self, cancelled: bool, time_ms: u32, ws_count: u32) -> Option<SwipeEndOutcome> {
        let swipe = self.active.take()?;
        let stale = time_ms.saturating_sub(swipe.last_time_ms) > VELOCITY_STALE_MS;
        let vx = if stale { 0.0 } else { swipe.vel_x };
        let vy = if stale { 0.0 } else { swipe.vel_y };

        match swipe.axis {
            SwipeAxis::Pending => Some(SwipeEndOutcome::Ignored),
            SwipeAxis::Vertical {
                start_stage,
                last_progress,
                last_apps_progress,
                ..
            } => {
                // Upward velocity (vy < 0) is positive in progress space.
                let up_vel = -vy / OVERVIEW_SWIPE_DISTANCE;
                let target = if cancelled {
                    start_stage
                } else {
                    decide_overview_target(start_stage, last_progress, last_apps_progress, up_vel)
                };
                let (progress_vel, apps_vel) = match (start_stage, target) {
                    (OverviewStage::Desktop, _) => (up_vel, 0.0),
                    (OverviewStage::AppGrid, _) => (0.0, up_vel),
                    (OverviewStage::Overview, OverviewStage::Desktop) => (up_vel, 0.0),
                    (OverviewStage::Overview, OverviewStage::AppGrid) => (0.0, up_vel),
                    (OverviewStage::Overview, OverviewStage::Overview) => {
                        if last_apps_progress > 0.0 {
                            (0.0, up_vel)
                        } else {
                            (up_vel, 0.0)
                        }
                    }
                };
                Some(SwipeEndOutcome::OverviewCommit {
                    target,
                    progress_vel,
                    apps_vel,
                })
            }
            SwipeAxis::Horizontal {
                start_ws,
                start_pos,
                last_raw_pos,
            } => {
                let ws_vel = -vx / WORKSPACE_SWIPE_DISTANCE;
                let target_ws = if cancelled {
                    start_ws.clamp(1, ws_count.max(1))
                } else {
                    decide_workspace_target(start_ws, start_pos, last_raw_pos, ws_vel, ws_count)
                };
                Some(SwipeEndOutcome::WorkspaceCommit {
                    target_ws,
                    velocity: ws_vel,
                })
            }
        }
    }
}

fn decide_overview_target(
    start_stage: OverviewStage,
    progress: f64,
    apps_progress: f64,
    up_vel: f64,
) -> OverviewStage {
    match start_stage {
        OverviewStage::Desktop => {
            if progress >= GESTURE_COMMIT_THRESHOLD || up_vel >= GESTURE_VELOCITY_THRESHOLD {
                OverviewStage::Overview
            } else {
                OverviewStage::Desktop
            }
        }
        OverviewStage::Overview => {
            if apps_progress > 0.0 {
                if apps_progress >= GESTURE_COMMIT_THRESHOLD
                    || up_vel >= GESTURE_VELOCITY_THRESHOLD
                {
                    OverviewStage::AppGrid
                } else {
                    OverviewStage::Overview
                }
            } else {
                let close_progress = 1.0 - progress;
                let down_vel = -up_vel;
                if close_progress >= GESTURE_COMMIT_THRESHOLD
                    || down_vel >= GESTURE_VELOCITY_THRESHOLD
                {
                    OverviewStage::Desktop
                } else {
                    OverviewStage::Overview
                }
            }
        }
        OverviewStage::AppGrid => {
            let down_progress = 1.0 - apps_progress;
            let down_vel = -up_vel;
            if down_progress >= GESTURE_COMMIT_THRESHOLD || down_vel >= GESTURE_VELOCITY_THRESHOLD
            {
                OverviewStage::Overview
            } else {
                OverviewStage::AppGrid
            }
        }
    }
}

fn decide_workspace_target(
    start_ws: u32,
    start_pos: f64,
    raw_pos: f64,
    ws_vel: f64,
    ws_count: u32,
) -> u32 {
    let count = ws_count.max(1);
    let max_idx = (count - 1) as i32;
    let start_idx = (start_ws.clamp(1, count) - 1) as i32;
    let delta = raw_pos - start_pos;

    let target_idx = if delta.abs() >= 1.0 {
        (raw_pos.round() as i32).clamp(0, max_idx)
    } else if delta >= GESTURE_COMMIT_THRESHOLD || ws_vel >= GESTURE_VELOCITY_THRESHOLD {
        (start_idx + 1).min(max_idx)
    } else if delta <= -GESTURE_COMMIT_THRESHOLD || ws_vel <= -GESTURE_VELOCITY_THRESHOLD {
        (start_idx - 1).max(0)
    } else {
        start_idx
    };

    (target_idx + 1) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_swipe_commit_cancel_and_three_stage_chain() {
        let mut g = SwipeGestureState::default();

        // Desktop -> 50% up -> commits to Overview.
        g.begin(3, 0);
        assert_eq!(g.update(0.0, -20.0, 10), Some(SwipeUpdateOutcome::LockVertical));
        let half = -OVERVIEW_SWIPE_DISTANCE * 0.5 + 20.0;
        let _ = g.lock_vertical(OverviewStage::Desktop, 0.0, 0.0);
        assert_eq!(
            g.update(0.0, half, 120),
            Some(SwipeUpdateOutcome::OverviewProgress {
                progress: 0.5,
                apps_progress: 0.0,
            })
        );
        match g.end(false, 130, 4) {
            Some(SwipeEndOutcome::OverviewCommit { target, .. }) => {
                assert_eq!(target, OverviewStage::Overview);
            }
            other => panic!("expected OverviewCommit, got {other:?}"),
        }

        // Desktop -> 20% slow -> reverts to Desktop.
        g.begin(3, 1000);
        assert_eq!(g.update(0.0, -10.0, 1100), Some(SwipeUpdateOutcome::LockVertical));
        let _ = g.lock_vertical(OverviewStage::Desktop, 0.0, 0.0);
        let _ = g.update(0.0, -OVERVIEW_SWIPE_DISTANCE * 0.20 + 10.0, 1300);
        match g.end(false, 1500, 4) {
            Some(SwipeEndOutcome::OverviewCommit { target, .. }) => {
                assert_eq!(target, OverviewStage::Desktop);
            }
            other => panic!("expected Desktop revert, got {other:?}"),
        }

        // Overview -> up >= 30% -> AppGrid.
        g.begin(3, 2000);
        assert_eq!(g.update(0.0, -15.0, 2010), Some(SwipeUpdateOutcome::LockVertical));
        let _ = g.lock_vertical(OverviewStage::Overview, 1.0, 0.0);
        let _ = g.update(0.0, -OVERVIEW_SWIPE_DISTANCE * 0.4 + 15.0, 2060);
        match g.end(false, 2070, 4) {
            Some(SwipeEndOutcome::OverviewCommit { target, .. }) => {
                assert_eq!(target, OverviewStage::AppGrid);
            }
            other => panic!("expected AppGrid commit, got {other:?}"),
        }

        // AppGrid -> down >= 30% -> Overview (not straight to Desktop).
        g.begin(3, 3000);
        assert_eq!(g.update(0.0, 15.0, 3010), Some(SwipeUpdateOutcome::LockVertical));
        let _ = g.lock_vertical(OverviewStage::AppGrid, 1.0, 1.0);
        let _ = g.update(0.0, OVERVIEW_SWIPE_DISTANCE * 1.5 - 15.0, 3080);
        match g.end(false, 3090, 4) {
            Some(SwipeEndOutcome::OverviewCommit { target, .. }) => {
                assert_eq!(target, OverviewStage::Overview);
            }
            other => panic!("expected Overview return from AppGrid, got {other:?}"),
        }
    }

    #[test]
    fn horizontal_swipe_direction_flick_and_edge_clamping() {
        let mut g = SwipeGestureState::default();

        // Fast short flick left from ws 1 -> commits to ws 2.
        g.begin(3, 0);
        assert_eq!(g.update(-10.0, 0.0, 10), Some(SwipeUpdateOutcome::LockHorizontal));
        let _ = g.lock_horizontal(1, 0.0);
        let _ = g.update(-50.0, 0.0, 25); // ~3333 u/s -> >10 ws/s
        match g.end(false, 30, 4) {
            Some(SwipeEndOutcome::WorkspaceCommit { target_ws, .. }) => {
                assert_eq!(target_ws, 2);
            }
            other => panic!("expected ws 2 flick, got {other:?}"),
        }

        // Swipe right past left edge at ws 1 -> stays at ws 1.
        g.begin(3, 1000);
        assert_eq!(g.update(10.0, 0.0, 1010), Some(SwipeUpdateOutcome::LockHorizontal));
        let _ = g.lock_horizontal(1, 0.0);
        let _ = g.update(200.0, 0.0, 1080);
        match g.end(false, 1090, 4) {
            Some(SwipeEndOutcome::WorkspaceCommit { target_ws, .. }) => {
                assert_eq!(target_ws, 1);
            }
            other => panic!("expected edge clamp ws 1, got {other:?}"),
        }
    }

    #[test]
    fn swipe_past_last_workspace_asks_for_a_new_one() {
        let mut g = SwipeGestureState::default();
        // On the last of 2 workspaces, a flick left wants a third one.
        g.begin(3, 0);
        let _ = g.update(-10.0, 0.0, 10);
        let _ = g.lock_horizontal(2, 1.0);
        let _ = g.update(-50.0, 0.0, 25);
        assert!(g.pulls_past_last(30, 2));
        match g.end(false, 30, 3) {
            Some(SwipeEndOutcome::WorkspaceCommit { target_ws, .. }) => assert_eq!(target_ws, 3),
            other => panic!("expected ws 3, got {other:?}"),
        }
        // Not on the last one: no new workspace.
        g.begin(3, 1000);
        let _ = g.update(-10.0, 0.0, 1010);
        let _ = g.lock_horizontal(1, 0.0);
        let _ = g.update(-50.0, 0.0, 1025);
        assert!(!g.pulls_past_last(1030, 2));
    }
}
