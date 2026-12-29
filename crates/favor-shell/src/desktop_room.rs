//! An icon carried over the desktop by a finger: where it will lie, and how the others make room.
//!
//! Ported from Launcher3 of Android 17 (`CellLayout`, `ReorderAlgorithm`, `ReorderPreviewAnimation`,
//! `Workspace.onDragOver`, `DragLayer.animateView`), Copyright The Android Open Source Project,
//! Apache License 2.0.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::desktop::{GridBounds, GridCell, SCREEN_COL_STRIDE};

/// Over a taken place this long, and the icons there move aside.
pub const MAKE_ROOM_AFTER: Duration = Duration::from_millis(650);
/// An icon moves to its new place.
pub const STEP_ASIDE: Duration = Duration::from_millis(150);
/// There and back of an icon that stands aside.
const SWAY: f32 = 0.3;
/// How far it sways, of its size.
const SWAY_WAY: f32 = 0.12;
const FRAME_FADE: f32 = 0.5;
const ICON_VISIBLE: f32 = 0.92;

fn slow_fast_slow(t: f32) -> f32 {
    0.5 - 0.5 * (t.clamp(0.0, 1.0) * std::f32::consts::PI).cos()
}

/// How long a dropped icon flies `way` pixels.
pub fn drop_time(way: f32) -> Duration {
    let part = 1.0 - (1.0 - (way / 800.0).clamp(0.0, 1.0)).powi(3);
    Duration::from_secs_f32((0.5 * part).max(0.1))
}

/// A way from one place to another.
#[derive(Debug, Clone, Copy)]
pub struct Glide {
    pub from: (f32, f32),
    pub since: Instant,
    pub takes: Duration,
    /// The finger let go of it: it comes down slower and slower.
    pub drop: bool,
}

impl Glide {
    pub fn at(&self, to: (f32, f32), now: Instant) -> (f32, f32) {
        let t = now.saturating_duration_since(self.since).as_secs_f32() / self.takes.as_secs_f32().max(0.001);
        let t = t.clamp(0.0, 1.0);
        let k = if self.drop { 1.0 - (1.0 - t).powi(3) } else { slow_fast_slow(t) };
        (self.from.0 + (to.0 - self.from.0) * k, self.from.1 + (to.1 - self.from.1) * k)
    }

    pub fn is_over(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= self.takes
    }
}

/// The frame that shows where the icon will lie. It comes and goes slowly.
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    pub cell: GridCell,
    /// Columns and rows of a widget; an icon has one of each.
    pub span: (u32, u32),
    since: Instant,
    from: f32,
    leaves: bool,
}

impl Frame {
    pub fn alpha(&self, now: Instant) -> f32 {
        let t = (now.saturating_duration_since(self.since).as_secs_f32() / FRAME_FADE).min(1.0);
        let k = 1.0 - (1.0 - t).powi(5);
        let to = if self.leaves { 0.0 } else { 1.0 };
        self.from + (to - self.from) * k
    }

    fn rests(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since).as_secs_f32() >= FRAME_FADE
    }
}

/// What the carried icon is over.
#[derive(Debug, Default)]
pub struct Carry {
    over: Option<GridCell>,
    since: Option<Instant>,
    /// The icons that stand aside, by their number.
    pub aside: HashMap<usize, GridCell>,
    /// Where each of them goes or went, one step long.
    ways: HashMap<usize, (f32, f32)>,
    /// When they went.
    went: Option<Instant>,
    pub frames: Vec<Frame>,
    pub span: (u32, u32),
}

impl Carry {
    /// The place under the icon and whether another one stands there. True when it is another place.
    pub fn over(&mut self, cell: Option<GridCell>, taken: bool, now: Instant) -> bool {
        if self.over == cell {
            return false;
        }
        self.over = cell;
        self.aside.clear();
        self.ways.clear();
        self.went = None;
        self.since = (taken && cell.is_some()).then_some(now);
        true
    }

    /// The icons that would have to go, while they are asked to.
    pub fn hint(&mut self, bounds: &GridBounds, places: &HashMap<usize, GridCell>, room: &HashMap<usize, GridCell>) {
        self.ways = room.iter().filter_map(|(i, to)| Some((*i, way(bounds, *places.get(i)?, *to)))).collect();
    }

    pub fn waits(&self) -> bool {
        self.since.is_some()
    }

    pub fn is_due(&self, now: Instant) -> bool {
        self.since.is_some_and(|s| now.saturating_duration_since(s) >= MAKE_ROOM_AFTER)
    }

    /// They go.
    pub fn make(&mut self, room: Option<HashMap<usize, GridCell>>, now: Instant) {
        self.since = None;
        match room {
            Some(room) => (self.aside, self.went) = (room, Some(now)),
            None => self.ways.clear(),
        }
    }

    pub fn sways(&self) -> bool {
        self.went.is_some() && !self.aside.is_empty()
    }

    /// How far icon `i` of `size` stands beside its place now.
    pub fn sway(&self, i: usize, size: f32, now: Instant) -> (f32, f32) {
        let Some(&(x, y)) = self.ways.get(&i) else { return (0.0, 0.0) };
        let far = size * SWAY_WAY;
        let k = if let Some(went) = self.went {
            let t = now.saturating_duration_since(went).as_secs_f32() / SWAY;
            let t = t % 2.0;
            1.0 - 2.0 * slow_fast_slow(if t > 1.0 { 2.0 - t } else { t })
        } else if let Some(since) = self.since {
            slow_fast_slow(now.saturating_duration_since(since).as_secs_f32() / MAKE_ROOM_AFTER.as_secs_f32())
        } else {
            0.0
        };
        (x * far * k, y * far * k)
    }

    /// Shows the frame at `cell`. True when it was not there.
    pub fn frame_at(&mut self, cell: Option<GridCell>, now: Instant) -> bool {
        if self.frames.iter().any(|f| !f.leaves && Some(f.cell) == cell) {
            return false;
        }
        for f in self.frames.iter_mut().filter(|f| !f.leaves) {
            *f = Frame { cell: f.cell, span: f.span, since: now, from: f.alpha(now), leaves: true };
        }
        let Some(cell) = cell else { return false };
        let from = self.frames.iter().find(|f| f.cell == cell).map_or(0.0, |f| f.alpha(now));
        self.frames.retain(|f| f.cell != cell);
        self.frames.push(Frame { cell, span: self.span, since: now, from, leaves: false });
        true
    }

    /// Lets go: everybody stands where he stands.
    pub fn end(&mut self, now: Instant) {
        self.over(None, false, now);
        self.frame_at(None, now);
        self.span = (1, 1);
    }

    /// Returns true while something moves.
    pub fn tick(&mut self, now: Instant) -> bool {
        self.frames.retain(|f| !(f.leaves && f.rests(now)));
        self.waits() || self.sways() || self.frames.iter().any(|f| !f.rests(now))
    }

    pub fn moves(&self, now: Instant) -> bool {
        self.waits() || self.sways() || self.frames.iter().any(|f| f.leaves || !f.rests(now))
    }
}

fn way(bounds: &GridBounds, a: GridCell, b: GridCell) -> (f32, f32) {
    let ((ax, ay), (bx, by)) = (bounds.cell_rect(a).center(), bounds.cell_rect(b).center());
    let far = (bx - ax).hypot(by - ay).max(1.0);
    ((bx - ax) / far, (by - ay) / far)
}

/// So near to the middle of a folder, and the icon goes into it: half way between its picture and
/// the distance from which it moves aside.
pub fn folder_reach(bounds: &GridBounds, icon: f32) -> f32 {
    (folder_moves(bounds) + ICON_VISIBLE * icon / 2.0) / 2.0
}

/// Nearer than this to its middle a folder moves aside, farther nothing happens.
pub fn folder_moves(bounds: &GridBounds) -> f32 {
    ((bounds.cell_w + bounds.gap_x) / 2.0).min((bounds.cell_h + bounds.gap_y) / 2.0)
}

/// Where the others go when the icon with its middle at `mid` takes `target`: only those that
/// move. The row of icons is pushed away from the finger, else back, else across; when no side has
/// room, the one icon goes to the nearest free place. `None`: the desktop is full.
pub fn make_room(bounds: &GridBounds, places: &HashMap<usize, GridCell>, target: GridCell, mid: (f32, f32)) -> Option<HashMap<usize, GridCell>> {
    let by_cell: HashMap<GridCell, usize> = places.iter().map(|(i, c)| (*c, *i)).collect();
    let Some(&first) = by_cell.get(&target) else { return Some(HashMap::new()) };
    let (cx, cy) = bounds.cell_rect(target).center();
    for dir in sides(cx - mid.0, cy - mid.1) {
        let mut moved = HashMap::new();
        let mut cell = target;
        while let Some(&i) = by_cell.get(&cell) {
            let Some(next) = beside(bounds, cell, dir) else {
                moved.clear();
                break;
            };
            moved.insert(i, next);
            cell = next;
        }
        if !moved.is_empty() {
            return Some(moved);
        }
    }
    let taken: HashSet<GridCell> = by_cell.into_keys().collect();
    let r = bounds.cell_rect(target);
    bounds.nearest_free_cell(r.x, r.y, &taken).filter(|c| bounds.is_seen(*c)).map(|c| HashMap::from([(first, c)]))
}

/// The sides to push to, the best one first (`computeDirectionVector`, `attemptPushInDirection`).
fn sides(dx: f32, dy: f32) -> [(i32, i32); 4] {
    let far = dx.hypot(dy);
    if far < 1.0 {
        return [(1, 0), (-1, 0), (0, 1), (0, -1)];
    }
    let x = if dx < 0.0 { -1 } else { 1 };
    let y = if dy < 0.0 { -1 } else { 1 };
    match (dx.abs() / far > 0.5, dy.abs() / far > 0.5) {
        (true, true) => [(x, 0), (0, y), (-x, 0), (0, -y)],
        (true, false) => [(x, 0), (-x, 0), (0, 1), (0, -1)],
        _ => [(0, y), (0, -y), (1, 0), (-1, 0)],
    }
}

/// The place beside `cell` on the same screen, `dir` as one sees it.
fn beside(bounds: &GridBounds, cell: GridCell, dir: (i32, i32)) -> Option<GridCell> {
    let dx = if bounds.from_right { -dir.0 } else { dir.0 };
    let dy = if bounds.from_top { dir.1 } else { -dir.1 };
    let (screen, col) = (cell.col / SCREEN_COL_STRIDE, cell.col % SCREEN_COL_STRIDE);
    let col = col.checked_add_signed(dx).filter(|c| *c < SCREEN_COL_STRIDE)?;
    let next = GridCell { col: screen * SCREEN_COL_STRIDE + col, row: cell.row.checked_add_signed(dy)? };
    bounds.is_valid_cell(next).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> GridBounds {
        // Four in a row, as on a phone.
        let b = GridBounds::from_output_with_cell(448.0, 560.0, (0.0, 0.0, 0.0), None, 100.0, 100.0);
        let b = b.with_arrangement(false, true, true, 0);
        assert_eq!((b.cols() >= 4 || b.gap_x > 0.0, b.rows() >= 4), (true, true));
        GridBounds { gap_x: 0.0, ..b }
    }

    fn at(col: u32, row: u32) -> GridCell {
        GridCell { col, row }
    }

    #[test]
    fn the_row_is_pushed_away_from_the_finger() {
        let b = grid();
        let places = HashMap::from([(0, at(0, 0)), (1, at(1, 0)), (2, at(2, 0))]);
        let (cx, cy) = b.cell_rect(at(1, 0)).center();
        // The finger comes from the left: to the right, all that stand in the way.
        let room = make_room(&b, &places, at(1, 0), (cx - 20.0, cy)).unwrap();
        assert_eq!(room, HashMap::from([(1, at(2, 0)), (2, at(3, 0))]));
        // From the right, where the left end is closed: back to the right.
        let room = make_room(&b, &places, at(1, 0), (cx + 20.0, cy)).unwrap();
        assert_eq!(room[&1], at(2, 0));
        // From above: down.
        let room = make_room(&b, &places, at(1, 0), (cx, cy - 20.0)).unwrap();
        assert_eq!(room, HashMap::from([(1, at(1, 1))]));
        assert!(make_room(&b, &places, at(3, 3), (0.0, 0.0)).unwrap().is_empty());
    }

    #[test]
    fn a_full_desktop_has_no_room() {
        let b = grid();
        let full: HashMap<usize, GridCell> = b.valid_cells_in_order().into_iter().enumerate().collect();
        assert_eq!(make_room(&b, &full, at(1, 1), (0.0, 0.0)), None);
        // One free place that no straight push reaches.
        let mut one = full.clone();
        one.retain(|_, c| *c != at(3, 3));
        let room = make_room(&b, &one, at(0, 0), b.cell_rect(at(0, 0)).center()).unwrap();
        assert_eq!(room.values().copied().collect::<Vec<_>>(), [at(3, 3)]);
    }

    #[test]
    fn an_icon_asks_first_and_then_stands_aside() {
        let b = grid();
        let now = Instant::now();
        let places = HashMap::from([(1, at(1, 0))]);
        let mut c = Carry::default();
        assert!(c.over(Some(at(1, 0)), true, now));
        let room = make_room(&b, &places, at(1, 0), (b.cell_rect(at(1, 0)).x, b.cell_rect(at(1, 0)).center().1));
        c.hint(&b, &places, room.as_ref().unwrap());
        assert_eq!(c.sway(1, 50.0, now), (0.0, 0.0));
        let late = now + MAKE_ROOM_AFTER;
        assert!(!c.is_due(late - Duration::from_millis(1)) && c.is_due(late));
        assert!((c.sway(1, 50.0, late).0 - 6.0).abs() < 0.01);
        c.make(room, late);
        // It goes on from there and sways to both sides.
        assert!((c.sway(1, 50.0, late).0 - 6.0).abs() < 0.01);
        assert!((c.sway(1, 50.0, late + Duration::from_millis(300)).0 + 6.0).abs() < 0.1);
        assert_eq!(c.aside[&1], at(2, 0));
        // Elsewhere: it comes back.
        assert!(c.over(Some(at(3, 0)), false, late) && c.aside.is_empty() && !c.sways());
    }

    #[test]
    fn a_far_drop_takes_longer() {
        assert_eq!(drop_time(0.0).as_millis(), 100);
        assert!(drop_time(300.0) > drop_time(100.0));
        assert_eq!(drop_time(2000.0).as_millis(), 500);
    }
}
