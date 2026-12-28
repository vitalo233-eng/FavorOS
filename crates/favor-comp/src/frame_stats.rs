use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use smithay::reexports::calloop::RegistrationToken;
use tracing::info;

const STATS_WINDOW: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Gles,
    Pixman,
    Winit,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendKind::Gles => "gles",
            BackendKind::Pixman => "pixman",
            BackendKind::Winit => "winit",
        }
    }
}

/// Point-in-time frame statistics over the rolling 10-second window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameStatsSnapshot {
    /// Since the start of the desktop: the difference of two readings is the rate between them.
    pub drawn: u64,
    pub frames: u64,
    pub avg_ms: f64,
    pub max_ms: f64,
    pub backend: BackendKind,
    /// Frames that followed another frame within 100 ms (i.e. inside an animation or drag).
    pub streak_frames: u64,
    /// Of those, frames that came more than 1.5 refresh intervals (at 60 Hz: 25 ms) after the
    /// previous one — a missed vblank, visible as stutter.
    pub late_frames: u64,
    /// Frames that reached the screen after the refresh they were made for.
    pub missed: u64,
}

/// Aggregates frame render times and logs a summary every 10 seconds when active.
/// When no frames are rendered, no timer is kept active and nothing is logged.
#[derive(Debug)]
pub struct FrameStats {
    backend: BackendKind,
    drawn: u64,
    frames: u64,
    total_render: Duration,
    max_render: Duration,
    timer_token: Option<RegistrationToken>,
    recent_frames: VecDeque<(Instant, Duration)>,
    missed: VecDeque<Instant>,
}

impl FrameStats {
    pub fn new(backend: BackendKind) -> Self {
        Self {
            backend,
            drawn: 0,
            frames: 0,
            total_render: Duration::ZERO,
            max_render: Duration::ZERO,
            timer_token: None,
            recent_frames: VecDeque::new(),
            missed: VecDeque::new(),
        }
    }

    pub fn set_backend(&mut self, backend: BackendKind) {
        self.backend = backend;
    }

    #[inline]
    pub fn backend(&self) -> BackendKind {
        self.backend
    }

    /// Record a rendered frame. Returns `true` when the caller should arm the 10-second flush timer.
    pub fn record_frame(&mut self, render_time: Duration) -> bool {
        self.record_frame_at(Instant::now(), render_time)
    }

    fn record_frame_at(&mut self, now: Instant, render_time: Duration) -> bool {
        self.prune_recent(now);
        self.recent_frames.push_back((now, render_time));
        self.drawn += 1;
        self.frames += 1;
        self.total_render += render_time;
        if render_time > self.max_render {
            self.max_render = render_time;
        }
        self.timer_token.is_none()
    }

    /// A frame was shown a refresh later than it was made for.
    pub fn missed_refresh(&mut self) {
        self.missed.push_back(Instant::now());
    }

    pub fn set_timer_token(&mut self, token: RegistrationToken) {
        self.timer_token = Some(token);
    }

    /// Return rolling 10-second frame statistics as of now.
    pub fn snapshot(&mut self) -> FrameStatsSnapshot {
        self.snapshot_at(Instant::now())
    }

    fn snapshot_at(&mut self, now: Instant) -> FrameStatsSnapshot {
        self.prune_recent(now);
        let frames = self.recent_frames.len() as u64;
        if frames == 0 {
            return FrameStatsSnapshot {
                drawn: self.drawn,
                frames: 0,
                avg_ms: 0.0,
                max_ms: 0.0,
                backend: self.backend,
                streak_frames: 0,
                late_frames: 0,
                missed: 0,
            };
        }

        let mut total = Duration::ZERO;
        let mut max = Duration::ZERO;
        for &(_, dur) in &self.recent_frames {
            total += dur;
            if dur > max {
                max = dur;
            }
        }
        let (mut streak, mut late) = (0u64, 0u64);
        for w in self.recent_frames.iter().collect::<Vec<_>>().windows(2) {
            let gap = w[1].0.saturating_duration_since(w[0].0);
            if gap < Duration::from_millis(100) {
                streak += 1;
                if gap > Duration::from_millis(25) {
                    late += 1;
                }
            }
        }
        FrameStatsSnapshot {
            drawn: self.drawn,
            frames,
            avg_ms: (total.as_secs_f64() * 1000.0) / (frames as f64),
            max_ms: max.as_secs_f64() * 1000.0,
            backend: self.backend,
            streak_frames: streak,
            late_frames: late,
            missed: self.missed.len() as u64,
        }
    }

    fn prune_recent(&mut self, now: Instant) {
        while self.missed.front().is_some_and(|t| now.saturating_duration_since(*t) > STATS_WINDOW) {
            self.missed.pop_front();
        }
        while let Some(&(ts, _)) = self.recent_frames.front() {
            if now.saturating_duration_since(ts) > STATS_WINDOW {
                self.recent_frames.pop_front();
            } else {
                break;
            }
        }
    }

    /// Flush the current 10-second window. Silent when zero frames were rendered.
    pub fn flush_window(&mut self) {
        self.timer_token = None;
        self.prune_recent(Instant::now());
        if self.frames == 0 {
            return;
        }
        let avg_ms = (self.total_render.as_secs_f64() * 1000.0) / (self.frames as f64);
        let max_ms = self.max_render.as_secs_f64() * 1000.0;
        info!(
            "[favor-comp] frames/10s: {}, render avg {:.2} ms, max {:.2} ms, backend {}",
            self.frames,
            avg_ms,
            max_ms,
            self.backend.as_str()
        );
        self.frames = 0;
        self.total_render = Duration::ZERO;
        self.max_render = Duration::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawn_never_goes_back() {
        let mut stats = FrameStats::new(BackendKind::Gles);
        let t0 = Instant::now();
        for i in 0..3 {
            stats.record_frame_at(t0 + Duration::from_millis(16 * i), Duration::from_millis(1));
        }
        assert_eq!(stats.snapshot_at(t0 + Duration::from_secs(1)).drawn, 3);
        stats.flush_window();
        let later = stats.snapshot_at(t0 + Duration::from_secs(60));
        assert_eq!((later.frames, later.drawn), (0, 3));
    }

    #[test]
    fn snapshot_idle_is_zero() {
        let mut stats = FrameStats::new(BackendKind::Gles);
        let snap = stats.snapshot();
        assert_eq!(snap.frames, 0);
        assert_eq!(snap.avg_ms, 0.0);
        assert_eq!(snap.max_ms, 0.0);
        assert_eq!(snap.backend, BackendKind::Gles);
    }

    #[test]
    fn snapshot_tracks_rolling_10s_window() {
        let mut stats = FrameStats::new(BackendKind::Pixman);
        let t0 = Instant::now();
        assert!(stats.record_frame_at(t0, Duration::from_millis(2)));
        assert!(stats.record_frame_at(t0 + Duration::from_secs(4), Duration::from_millis(6)));

        let snap_active = stats.snapshot_at(t0 + Duration::from_secs(5));
        assert_eq!(snap_active.frames, 2);
        assert!((snap_active.avg_ms - 4.0).abs() < 0.001);
        assert!((snap_active.max_ms - 6.0).abs() < 0.001);

        // First frame expires after 10s, second frame remains.
        let snap_partial = stats.snapshot_at(t0 + Duration::from_secs(11));
        assert_eq!(snap_partial.frames, 1);
        assert!((snap_partial.avg_ms - 6.0).abs() < 0.001);
        assert!((snap_partial.max_ms - 6.0).abs() < 0.001);

        // All frames expire after 10s of idle.
        let snap_idle = stats.snapshot_at(t0 + Duration::from_secs(15));
        assert_eq!(snap_idle.frames, 0);
        assert_eq!(snap_idle.avg_ms, 0.0);
        assert_eq!(snap_idle.max_ms, 0.0);
    }
}
