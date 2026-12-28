//! The shell changing shape: the dock switching style or side, the top bar going away or coming
//! back. The old look is captured once; each dock icon and each status group (tray, indicators,
//! clock, power) then flies from its old place to its new one along a soft arc, the dock glass
//! stretches into its new form, the top bar slides away (or in), and the real layers fade in
//! under the copies as they land.

use std::time::{Duration, Instant};

use favor_shell::desktop::RectF;
use smithay::backend::renderer::element::Id;
use smithay::utils::{Physical, Size};

use crate::render::SnapshotBacking;

/// Whole change, first flight start to the last landing.
pub const MORPH_DURATION: Duration = Duration::from_millis(640);
/// One flight (the rest of the time staggers the starts).
const FLIGHT: f32 = 0.78;
/// Latest start of a flight (fraction of the whole change).
const MAX_DELAY: f32 = 1.0 - FLIGHT;
/// The real layers come in under the copies over the end of the change.
const REVEAL_FROM: f32 = 0.8;
/// The top bar leaves (or arrives) over this part of the change.
const BAR_PART: f32 = 0.5;

/// What the shell looked like just before the change (output-local logical coordinates).
#[derive(Debug, Clone)]
pub struct MorphOld {
    pub icons: Vec<(String, RectF)>,
    pub glass: RectF,
    pub glass_radius: f32,
    pub dock_win: RectF,
    pub bar_rect: RectF,
    /// Status groups (tray and badges, indicators, clock, power), where they were.
    pub status: Vec<RectF>,
    /// The groups were in the top bar (else in the dock).
    pub status_in_bar: bool,
    pub bar_leaving: bool,
    pub bar_arriving: bool,
    /// The dock changed style or side (its glass changes form).
    pub shape: bool,
}

/// A captured layer: its texture and where it was.
#[derive(Debug, Clone)]
pub struct Snap {
    pub backing: SnapshotBacking,
    pub phys: Size<i32, Physical>,
    pub rect: RectF,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FlightKey {
    Icon(String),
    Status(usize),
}

#[derive(Debug, Clone)]
pub struct Flight {
    pub key: FlightKey,
    /// Copied from the top bar's capture (else from the dock's).
    pub from_bar: bool,
    pub from: RectF,
    pub delay: f32,
    pub id: Id,
}

/// One thing to draw this frame.
pub enum MorphDraw<'a> {
    /// Part `src` (layer-local logical) of a capture, drawn over `dst`.
    Copy { snap: &'a Snap, src: RectF, dst: RectF, alpha: f32, id: Id },
    /// The dock glass between its old and new form.
    Glass { rect: RectF, radius: f32, alpha: f32, id: Id },
}

pub struct Morph {
    pub old: MorphOld,
    pub started: Option<Instant>,
    pub dock_snap: Option<Snap>,
    pub bar_snap: Option<Snap>,
    pub bar_bare: Option<Snap>,
    pub flights: Vec<Flight>,
    pub glass_id: Id,
    pub bar_id: Id,
}

impl Morph {
    pub fn new(old: MorphOld) -> Self {
        let mut flights = Vec::new();
        let n_icons = old.icons.len().max(1) as f32;
        for (i, (id, r)) in old.icons.iter().enumerate() {
            // A wave along the dock.
            let delay = MAX_DELAY * 0.7 * i as f32 / n_icons;
            flights.push(Flight { key: FlightKey::Icon(id.clone()), from_bar: false, from: *r, delay, id: Id::new() });
        }
        for (i, r) in old.status.iter().enumerate() {
            if r.w < 2.0 || r.h < 2.0 {
                continue;
            }
            let delay = MAX_DELAY * (0.15 + 0.25 * i as f32 / 4.0);
            flights.push(Flight { key: FlightKey::Status(i), from_bar: old.status_in_bar, from: *r, delay, id: Id::new() });
        }
        Self {
            old,
            started: None,
            dock_snap: None,
            bar_snap: None,
            bar_bare: None,
            flights,
            glass_id: Id::new(),
            bar_id: Id::new(),
        }
    }

    /// 0..1 through the change (0 until the old look is captured).
    pub fn progress(&self, now: Instant) -> f32 {
        match self.started {
            Some(s) => (now.saturating_duration_since(s).as_secs_f32() / MORPH_DURATION.as_secs_f32()).clamp(0.0, 1.0),
            None => 0.0,
        }
    }

    pub fn finished(&self, now: Instant) -> bool {
        self.started.is_some() && self.progress(now) >= 1.0
    }

    /// How much the real icons / status groups show (they come in as the copies land).
    pub fn reveal(&self, t: f32) -> f32 {
        smooth(((t - REVEAL_FROM) / (1.0 - REVEAL_FROM)).clamp(0.0, 1.0))
    }

    /// Opacity of the real dock while its glass changes form.
    pub fn dock_alpha(&self, t: f32) -> f32 {
        if self.old.shape { smooth(((t - 0.62) / 0.38).clamp(0.0, 1.0)) } else { 1.0 }
    }

    /// The top bar coming in: offset from its place (logical px, up) and opacity.
    pub fn bar_arrive(&self, t: f32) -> (f32, f32) {
        let k = ease_out_cubic((t / BAR_PART).clamp(0.0, 1.0));
        ((1.0 - k) * self.old.bar_rect.h.max(34.0), k)
    }

    /// The dock glass between its old and new form.
    pub fn glass(&self, t: f32, new_glass: RectF, new_radius: f32) -> (RectF, f32) {
        let e = ease_in_out(t.min(0.85) / 0.85);
        (lerp_rect(self.old.glass, new_glass, e), lerp(self.old.glass_radius, new_radius, e))
    }

    /// What to draw above the real layers this frame; `target` gives a flight's landing place
    /// now (layers move while the change runs).
    pub fn draws<'a>(
        &'a self,
        now: Instant,
        target: impl Fn(&FlightKey) -> Option<RectF>,
        new_glass: Option<(RectF, f32)>,
    ) -> Vec<MorphDraw<'a>> {
        let mut out = Vec::new();
        if self.started.is_none() {
            return out;
        }
        let t = self.progress(now);
        for f in &self.flights {
            let snap = if f.from_bar { self.bar_snap.as_ref() } else { self.dock_snap.as_ref() };
            let (Some(snap), Some(to)) = (snap, target(&f.key)) else { continue };
            let local = ((t - f.delay) / FLIGHT).clamp(0.0, 1.0);
            let alpha = 1.0 - smooth(((t - REVEAL_FROM) / (1.0 - REVEAL_FROM)).clamp(0.0, 1.0));
            if alpha <= 0.004 {
                continue;
            }
            let src = RectF::new(f.from.x - snap.rect.x, f.from.y - snap.rect.y, f.from.w, f.from.h);
            out.push(MorphDraw::Copy { snap, src, dst: flight_rect(f.from, to, local), alpha, id: f.id.clone() });
        }
        if let Some((g, r)) = new_glass.filter(|_| self.old.shape) {
            let (rect, radius) = self.glass(t, g, r);
            let alpha = 1.0 - smooth(((t - 0.7) / 0.3).clamp(0.0, 1.0));
            if alpha > 0.004 {
                out.push(MorphDraw::Glass { rect, radius, alpha, id: self.glass_id.clone() });
            }
        }
        // The top bar going away: up and out, its groups already flying.
        if self.old.bar_leaving {
            if let Some(bare) = self.bar_bare.as_ref() {
                let k = (t / BAR_PART).clamp(0.0, 1.0);
                let alpha = 1.0 - smooth(k);
                if alpha > 0.004 {
                    let dy = -ease_in_cubic(k) * bare.rect.h;
                    let dst = RectF::new(bare.rect.x, bare.rect.y + dy, bare.rect.w, bare.rect.h);
                    let src = RectF::new(0.0, 0.0, bare.rect.w, bare.rect.h);
                    out.push(MorphDraw::Copy { snap: bare, src, dst, alpha, id: self.bar_id.clone() });
                }
            }
        }
        out
    }

    /// The leaving top bar's frost: where it is and how strong.
    pub fn leaving_bar_frost(&self, now: Instant) -> Option<(RectF, f32)> {
        if !self.old.bar_leaving || self.started.is_none() {
            return None;
        }
        let k = (self.progress(now) / BAR_PART).clamp(0.0, 1.0);
        let r = self.old.bar_rect;
        let alpha = 1.0 - smooth(k);
        (alpha > 0.004).then(|| (RectF::new(r.x, r.y - ease_in_cubic(k) * r.h, r.w, r.h), alpha))
    }
}

/// Where a flight is: along an arc (bowed to the side of its path), scaled from its old size
/// towards its new one with a little lift in the middle; the copy keeps its proportions.
pub fn flight_rect(from: RectF, to: RectF, local: f32) -> RectF {
    let e = ease_out_back(local);
    let (fx, fy) = (from.x + from.w / 2.0, from.y + from.h / 2.0);
    let (tx, ty) = (to.x + to.w / 2.0, to.y + to.h / 2.0);
    let (dx, dy) = (tx - fx, ty - fy);
    let dist = (dx * dx + dy * dy).sqrt();
    let bow = (std::f32::consts::PI * local.clamp(0.0, 1.0)).sin() * (dist * 0.16).min(90.0);
    let (nx, ny) = if dist > 0.5 { (-dy / dist, dx / dist) } else { (0.0, 0.0) };
    let cx = fx + dx * e + nx * bow;
    let cy = fy + dy * e + ny * bow;
    let fit = if from.w > 0.5 && from.h > 0.5 { (to.w / from.w).min(to.h / from.h).clamp(0.45, 2.2) } else { 1.0 };
    let pop = 1.0 + 0.14 * (std::f32::consts::PI * local.clamp(0.0, 1.0)).sin();
    let k = lerp(1.0, fit, ease_out_cubic(local)) * pop;
    RectF::new(cx - from.w * k / 2.0, cy - from.h * k / 2.0, from.w * k, from.h * k)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_rect(a: RectF, b: RectF, t: f32) -> RectF {
    RectF::new(lerp(a.x, b.x, t), lerp(a.y, b.y, t), lerp(a.w, b.w, t), lerp(a.h, b.h, t))
}

fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn ease_in_cubic(t: f32) -> f32 {
    t * t * t
}

fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// Ease-out with a small overshoot (lands with a soft settle).
fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let c1 = 1.25;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn old(shape: bool) -> MorphOld {
        MorphOld {
            icons: vec![("a".into(), RectF::new(100.0, 900.0, 44.0, 44.0))],
            glass: RectF::new(80.0, 880.0, 300.0, 80.0),
            glass_radius: 22.0,
            dock_win: RectF::new(0.0, 850.0, 500.0, 150.0),
            bar_rect: RectF::new(0.0, 0.0, 1920.0, 34.0),
            status: vec![RectF::new(1700.0, 4.0, 80.0, 26.0), RectF::new(0.0, 0.0, 0.0, 0.0)],
            status_in_bar: true,
            bar_leaving: true,
            bar_arriving: false,
            shape,
        }
    }

    #[test]
    fn flights_start_where_they_were_and_land_on_the_target() {
        let from = RectF::new(100.0, 20.0, 40.0, 20.0);
        let to = RectF::new(900.0, 1000.0, 80.0, 40.0);
        let a = flight_rect(from, to, 0.0);
        assert!((a.x - from.x).abs() < 0.01 && (a.y - from.y).abs() < 0.01 && (a.w - from.w).abs() < 0.01);
        let b = flight_rect(from, to, 1.0);
        assert!((b.x - to.x).abs() < 0.01 && (b.y - to.y).abs() < 0.01 && (b.w - to.w).abs() < 0.01);
        // Bowed off the straight line half way.
        let m = flight_rect(from, to, 0.5);
        let (mx, my) = (m.x + m.w / 2.0, m.y + m.h / 2.0);
        let cross = (to.x + 40.0 - 120.0) * (my - 30.0) - (to.y + 20.0 - 30.0) * (mx - 120.0);
        assert!(cross.abs() > 1000.0);
    }

    #[test]
    fn empty_groups_do_not_fly_and_layers_come_in_at_the_end() {
        let m = Morph::new(old(false));
        assert_eq!(m.flights.len(), 2);
        assert!(m.flights.iter().all(|f| f.delay <= MAX_DELAY + 1e-6));
        assert_eq!(m.reveal(0.5), 0.0);
        assert_eq!(m.reveal(1.0), 1.0);
        assert_eq!(m.dock_alpha(0.1), 1.0);
        let s = Morph::new(old(true));
        assert_eq!(s.dock_alpha(0.3), 0.0);
        assert_eq!(s.dock_alpha(1.0), 1.0);
        let (g, r) = s.glass(1.0, RectF::new(0.0, 1000.0, 1920.0, 66.0), 0.0);
        assert_eq!((g.x, g.w, r), (0.0, 1920.0, 0.0));
    }

    #[test]
    fn nothing_moves_before_the_capture_and_it_ends() {
        let mut m = Morph::new(old(false));
        let now = Instant::now();
        assert_eq!(m.progress(now), 0.0);
        assert!(!m.finished(now));
        m.started = Some(now);
        assert!(m.finished(now + MORPH_DURATION));
        assert!(m.leaving_bar_frost(now).is_some());
        assert!(m.leaving_bar_frost(now + MORPH_DURATION).is_none());
    }
}
