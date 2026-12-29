//! Picture in picture under a finger, as on Android 17: it stands at the left or the right edge at
//! any height, two fingers resize it, a double tap switches between its sizes, half over the edge
//! it hides there, and over the circle at the bottom it closes. Ported from `PipTouchHandler`,
//! `PipMotionHelper`, `PipDismissTargetHandler`, `PipDoubleTapHelper`, `PipPinchResizingAlgorithm`
//! and `PhoneSizeSpecSource` of the window manager shell (Copyright The Android Open Source
//! Project, Apache License 2.0).

use std::time::Duration;

use smithay::{
    output::Output,
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{IsAlive, Logical, Point, Rectangle, Size},
};

use super::{fit, Corner, MARGIN};
use crate::{
    feel::Feel,
    shell::WindowElement,
    state::{Backend, FavorState},
    wm::start_geometry_animation,
};

/// `config_pipLargeScreenOptimizedAspectRatio`.
const BEST_ASPECT: f64 = 0.5625;
/// Of the largest size: at first and at least.
const FIRST: f64 = 0.6;
const LEAST: f64 = 0.5;
/// `default_minimal_size_pip_resizable_task`.
const LEAST_EDGE: f64 = 108.0;
/// So near to the largest it becomes the largest (`PINCH_RESIZE_AUTO_MAX_RATIO`).
const NEARLY_MAX: f64 = 0.9;
/// Past its limits it follows the fingers with this share (`OVERRESIZE_DAMP_FACTOR`).
const DAMP: f64 = 0.25;
/// What is seen of a hidden one (`pip_stash_offset`).
pub(super) const STASH: i32 = 32;
/// How far a throw goes along the edge: `DEFAULT_FRICTION` 1.9 × 4.2 per second.
const FLING: f64 = 1.0 / (1.9 * 4.2);
const DOUBLE_TAP: Duration = Duration::from_millis(300);
/// `INITIAL_DISMISS_DELAY` of the menu.
pub(super) const MENU: Duration = Duration::from_millis(3500);
/// The circle, small when the picture is in it, over the lower edge.
pub const CIRCLE: f64 = 96.0;
pub const CIRCLE_SMALL: f64 = 60.0;
const CIRCLE_UP: f64 = 50.0;
/// `MAGNETIC_FIELD_RADIUS_MULTIPLIER`, `DISMISS_CIRCLE_PERCENT`.
const PULLS: f64 = CIRCLE * 1.25;
const INSIDE: f64 = 0.85;
/// A throw as fast as this (px/s) that would pass near the circle ends in it.
const THROWN: f64 = 1500.0;
/// A program that asked something instead of closing gets its picture back
/// (`config_pipForceCloseDelay`).
const CLOSES: Duration = Duration::from_secs(1);

/// Two fingers on it: where they came down and what it was then.
#[derive(Debug, Clone, Copy)]
pub(super) struct Pinch {
    from: [Point<f64, Logical>; 2],
    rect: Rectangle<f64, Logical>,
}

/// The largest picture of these proportions.
fn largest(area: Size<i32, Logical>, aspect: f64) -> (f64, f64) {
    let short = f64::from(area.w.min(area.h) - 2 * MARGIN).max(LEAST_EDGE);
    if (BEST_ASPECT..=1.0 / BEST_ASPECT).contains(&aspect) {
        let w = (BEST_ASPECT * short + short * (aspect - BEST_ASPECT) / (1.0 + aspect)).min(short);
        (w, w / aspect)
    } else if aspect > 1.0 {
        (short, short / aspect)
    } else {
        (short * aspect, short)
    }
}

/// The least and the first size, as shares of the largest.
fn scales(area: Size<i32, Logical>, aspect: f64) -> (f64, f64) {
    let (w, h) = largest(area, aspect);
    let least = LEAST.max(LEAST_EDGE / w.min(h)).min(1.0);
    (least, FIRST.max(least))
}

fn aspect_of(content: Size<i32, Logical>) -> f64 {
    f64::from(content.w.max(1)) / f64::from(content.h.max(1))
}

/// The room of a picture `scale` large; none is the first size.
pub(super) fn room(area: Size<i32, Logical>, content: Size<i32, Logical>, scale: Option<f64>) -> Size<i32, Logical> {
    let aspect = aspect_of(content);
    let (least, first) = scales(area, aspect);
    let (w, h) = largest(area, aspect);
    let k = scale.unwrap_or(first).clamp(least, 1.0);
    Size::from(((w * k).round() as i32, (h * k).round() as i32))
}

/// At the edge, `down` of the way from the top to the bottom; hidden, only a strip is seen.
pub(super) fn place(area: Rectangle<i32, Logical>, screen: Rectangle<i32, Logical>, right: bool, down: f64, hidden: bool, size: Size<i32, Logical>) -> Point<i32, Logical> {
    let x = match (hidden, right) {
        (false, false) => area.loc.x + MARGIN,
        (false, true) => area.loc.x + area.size.w - size.w - MARGIN,
        (true, false) => screen.loc.x + STASH - size.w,
        (true, true) => screen.loc.x + screen.size.w - STASH,
    };
    let free = (area.size.h - size.h - 2 * MARGIN).max(0);
    Point::from((x, area.loc.y + MARGIN + (f64::from(free) * down.clamp(0.0, 1.0)).round() as i32))
}

/// How far down the edge a picture with its top at `y` is.
fn down_at(area: Rectangle<i32, Logical>, y: f64, h: f64) -> f64 {
    let free = f64::from(area.size.h - 2 * MARGIN) - h;
    if free <= 0.0 { 0.0 } else { ((y - f64::from(area.loc.y + MARGIN)) / free).clamp(0.0, 1.0) }
}

/// The size after a double tap (`nextSizeSpec`): the largest, the first or the person's own.
fn next_scale(now: f64, own: f64, least: f64, first: f64) -> f64 {
    let is = |a: f64, b: f64| (a - b).abs() < 0.005;
    if is(now, first) && is(own, first) {
        1.0
    } else if is(now, 1.0) && is(own, 1.0) {
        first
    } else if is(now, first) || is(now, 1.0) {
        own
    } else if now > (1.0 + least) / 2.0 {
        first
    } else {
        1.0
    }
}

/// The scale of `a pinch` and where the picture is: the middle between the fingers leads it.
fn pinched(p: &Pinch, to: [Point<f64, Logical>; 2], least: f64, most: f64) -> Rectangle<f64, Logical> {
    let dist = |a: [Point<f64, Logical>; 2]| (a[1].x - a[0].x).hypot(a[1].y - a[0].y).max(1.0);
    let k = dist(to) / dist(p.from);
    let k = k.clamp(least - (least - k).max(0.0) * DAMP, most + (k - most).max(0.0) * DAMP);
    let mid = |a: [Point<f64, Logical>; 2]| Point::<f64, Logical>::from(((a[0].x + a[1].x) / 2.0, (a[0].y + a[1].y) / 2.0));
    let (from, to) = (mid(p.from), mid(to));
    let size = Size::<f64, Logical>::from((p.rect.size.w * k, p.rect.size.h * k));
    let c = Point::<f64, Logical>::from((p.rect.loc.x + p.rect.size.w / 2.0 + to.x - from.x, p.rect.loc.y + p.rect.size.h / 2.0 + to.y - from.y));
    Rectangle::new((c.x - size.w / 2.0, c.y - size.h / 2.0).into(), size)
}

/// The middle of the circle on a monitor.
pub fn circle_center(area: Rectangle<i32, Logical>) -> Point<f64, Logical> {
    let a = area.to_f64();
    Point::from((a.loc.x + a.size.w / 2.0, a.loc.y + a.size.h - CIRCLE_UP - CIRCLE / 2.0))
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Where the pictures may stand: on the desktop beside its dock (`setShelfHeight`), over a
    /// program down to the edge.
    pub(super) fn pip_area(&self, output: &Output) -> Rectangle<i32, Logical> {
        use favor_config::DockPosition;
        let mut area = self.work_area_for_output(output);
        let Some(screen) = self.space.output_geometry(output).filter(|_| self.wm.home_front) else { return area };
        if self.shell_primary_output_name().as_deref() != Some(&output.name()) {
            return area;
        }
        let Some(dock) = self.builtin_shell.dock().map(|d| d.resting_rect()) else { return area };
        let (x, y) = (screen.loc.x + dock.x as i32, screen.loc.y + dock.y as i32);
        match self.wm.settings.dock.position {
            DockPosition::Bottom => area.size.h = area.size.h.min(y - area.loc.y),
            DockPosition::Right => area.size.w = area.size.w.min(x - area.loc.x),
            DockPosition::Left => {
                let from = area.loc.x.max(x + dock.w as i32);
                area.size.w -= from - area.loc.x;
                area.loc.x = from;
            }
        }
        area
    }

    /// The desktop came to the front or went: the pictures make room for its dock, or take it.
    pub(crate) fn pip_heed_home(&mut self) {
        let ws = self.wm.workspaces.active();
        let home = self.tablet_mode.is_on() && !self.wm.windows.iter().any(|w| w.workspace == ws && !w.minimized && w.pip.is_none() && w.window.alive());
        if home != self.wm.home_front {
            self.wm.home_front = home;
            if self.tablet_mode.is_on() {
                let animate = self.wm.animations_enabled();
                self.wm_settle_pips(animate);
            }
        }
    }

    /// Dragged by a finger: over the circle it goes into it, else it follows. True while inside.
    pub(super) fn pip_near_circle(&mut self, id: u64, at: Point<f64, Logical>, free: Point<i32, Logical>) -> bool {
        let Some(area) = self.space.output_under(at).next().cloned().map(|o| self.work_area_for_output(&o)) else { return false };
        let c = circle_center(area);
        let inside = (at.x - c.x).hypot(at.y - c.y) <= PULLS;
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        let Some(entry) = self.wm.window_by_id(id) else { return false };
        let vis = self.wm_window_transform(entry);
        let content = entry.window.0.geometry().size;
        let Some(entry) = self.wm.window_by_id_mut(id) else { return false };
        let Some(pip) = entry.pip.as_mut() else { return false };
        pip.circle_at = c;
        pip.circle.set_target(1.0, animate);
        if inside == pip.held {
            return inside;
        }
        pip.held = inside;
        pip.near.set_target(f64::from(u8::from(inside)), animate);
        let d = (CIRCLE * INSIDE).round() as i32;
        pip.room = if inside { Size::from((d, d)) } else { room(area.size, content, pip.scale) };
        let size = pip.size_of(content);
        let loc = if inside { Point::from(((c.x - f64::from(size.w) / 2.0).round() as i32, (c.y - f64::from(size.h) / 2.0).round() as i32)) } else { free };
        entry.location = loc;
        if animate {
            start_geometry_animation(entry, now, vis, Rectangle::new(loc, size), 1.0, size);
            entry.needs_snapshot = false;
        } else {
            entry.anim = None;
        }
        let window = entry.window.clone();
        self.space.map_element(window, loc, false);
        self.sync_space_stack_order();
        self.feel(Feel::Point);
        self.mark_dirty();
        inside
    }

    /// Let go after a drag: into the circle, behind the edge, or along the edge as far as thrown.
    pub(super) fn pip_let_go(&mut self, id: u64, at: Point<f64, Logical>, speed: Point<f64, Logical>) {
        let last = self.wm.window_by_id(id).and_then(|w| w.pip.as_ref()).map(|p| p.output.clone()).unwrap_or_default();
        let output = self.space.output_under(at).next().or_else(|| self.space.outputs().find(|o| o.name() == last)).cloned();
        let Some(output) = output else { return };
        let area = self.work_area_for_output(&output);
        let free = self.pip_area(&output);
        let Some(screen) = self.space.output_geometry(&output) else { return };
        let animate = self.wm.animations_enabled();
        let Some(entry) = self.wm.window_by_id_mut(id) else { return };
        let rect = entry.frame_rect().to_f64();
        let Some(pip) = entry.pip.as_mut() else { return };
        pip.circle.set_target(0.0, animate);
        pip.near.set_target(0.0, animate);
        let c = circle_center(area);
        let t = if speed.y > THROWN { (c.y - at.y) / speed.y } else { -1.0 };
        let selfie = pip.selfie.is_some();
        if pip.held || (!selfie && t > 0.0 && (at.x + speed.x * t - c.x).abs() < CIRCLE * 1.5) {
            pip.leaving = true;
            self.handle.insert_idle(move |s| {
                if selfie {
                    return s.selfie_wanted(false);
                }
                let _ = s.wm_close_window(id);
            });
            let _ = self.handle.insert_source(Timer::from_duration(CLOSES), move |_, _, s| {
                if let Some(pip) = s.wm.window_by_id_mut(id).and_then(|w| w.pip.as_mut()) {
                    (pip.leaving, pip.held) = (false, false);
                    let animate = s.wm.animations_enabled();
                    s.wm_settle_pips(animate);
                }
                TimeoutAction::Drop
            });
            return;
        }
        pip.output = output.name();
        if selfie {
            return self.selfie_stands(id, rect.loc + Point::from((rect.size.w / 2.0, rect.size.h / 2.0)) - screen.loc.to_f64());
        }
        let middle = rect.loc.x + rect.size.w / 2.0;
        let (left, right) = (f64::from(screen.loc.x), f64::from(screen.loc.x + screen.size.w));
        pip.hidden = middle < left || middle > right;
        let to_right = if pip.hidden || speed.x.abs() < 50.0 { middle >= (left + right) / 2.0 } else { speed.x > 0.0 };
        let y = rect.loc.y + if pip.hidden { 0.0 } else { speed.y * FLING };
        pip.down = down_at(free, y, rect.size.h);
        pip.corner = Corner { right: to_right, bottom: pip.down > 0.5 };
        self.wm_settle_pips(animate);
    }

    /// A press that did not move it. `twice`: soon after another one.
    pub(super) fn pip_tapped(&mut self, id: u64, touch: bool) {
        let animate = self.wm.animations_enabled();
        let Some(entry) = self.wm.window_by_id(id) else { return };
        let content = entry.window.0.geometry().size;
        let area = entry.pip.as_ref().and_then(|p| self.space.outputs().find(|o| o.name() == p.output)).map(|o| self.work_area_for_output(o));
        let Some(pip) = self.wm.window_by_id_mut(id).and_then(|w| w.pip.as_mut()) else { return };
        let Some(twice) = pip.tapped.take() else { return };
        if self.selfie_tapped(id) {
            return;
        }
        let Some(pip) = self.wm.window_by_id_mut(id).and_then(|w| w.pip.as_mut()) else { return };
        if pip.hidden {
            pip.hidden = false;
            pip.clicked = None;
            self.wm_settle_pips(animate);
        } else if pip.shown.target() > 0.5 {
            if touch {
                self.pip_show(id, false);
            }
        } else if twice {
            let Some(area) = area else { return };
            let (least, first) = scales(area.size, aspect_of(content));
            let to = next_scale(pip.scale.unwrap_or(first), pip.own_scale.unwrap_or(first), least, first);
            pip.scale = Some(to);
            self.wm_settle_pips(animate);
        } else {
            // It may be the first of two.
            let tap = pip.tap;
            let _ = self.handle.insert_source(Timer::from_duration(DOUBLE_TAP), move |_, _, s| {
                if s.wm.window_by_id(id).and_then(|w| w.pip.as_ref()).is_some_and(|p| p.tap == tap && !p.dragged && !p.hidden) {
                    s.pip_show(id, true);
                    s.pip_hide_later(id, tap);
                }
                TimeoutAction::Drop
            });
        }
        self.mark_dirty();
    }

    /// A second finger came down while the first is on the picture.
    pub(crate) fn pip_pinch_begins(&mut self, window: &WindowElement, from: [Point<f64, Logical>; 2]) -> bool {
        if !self.tablet_mode.is_on() {
            return false;
        }
        let animate = self.wm.animations_enabled();
        let Some(entry) = self.wm.window_by_id_mut(window.id()) else { return false };
        let rect = entry.frame_rect().to_f64();
        let Some(pip) = entry.pip.as_mut().filter(|p| !p.held && !p.leaving && !p.hidden) else { return false };
        pip.pinch = Some(Pinch { from, rect });
        (pip.tapped, pip.clicked) = (None, None);
        pip.tap += 1;
        pip.dragged = true;
        pip.moved = false;
        pip.shown.set_target(0.0, animate);
        pip.circle.set_target(0.0, animate);
        entry.anim = None;
        self.mark_dirty();
        true
    }

    pub(crate) fn pip_pinch_moves(&mut self, window: &WindowElement, to: [Point<f64, Logical>; 2]) {
        let Some(entry) = self.wm.window_by_id(window.id()) else { return };
        let content = window.0.geometry().size;
        let area = self.output_of_rect(entry.frame_rect()).map(|o| self.work_area_for_output(&o));
        let Some(area) = area else { return };
        let (w, _) = largest(area.size, aspect_of(content));
        let (least, _) = scales(area.size, aspect_of(content));
        let Some(entry) = self.wm.window_by_id_mut(window.id()) else { return };
        let Some(pip) = entry.pip.as_mut() else { return };
        let Some(p) = pip.pinch else { return };
        let r = pinched(&p, to, w * least / p.rect.size.w, w / p.rect.size.w);
        pip.room = Size::from((r.size.w.round() as i32, r.size.h.round() as i32));
        pip.scale = Some(r.size.w / w);
        let loc = r.loc.to_i32_round();
        entry.location = loc;
        self.space.map_element(window.clone(), loc, false);
        self.sync_space_stack_order();
        self.mark_dirty();
    }

    /// One of the two fingers went up: it takes a size it may have, at the nearer edge.
    pub(crate) fn pip_pinch_ends(&mut self, window: &WindowElement) {
        let content = window.0.geometry().size;
        let Some(entry) = self.wm.window_by_id(window.id()) else { return };
        let rect = entry.frame_rect().to_f64();
        let Some((area, free)) = self.output_of_rect(entry.frame_rect()).map(|o| (self.work_area_for_output(&o), self.pip_area(&o))) else { return };
        let (least, _) = scales(area.size, aspect_of(content));
        let Some(pip) = self.wm.window_by_id_mut(window.id()).and_then(|w| w.pip.as_mut()) else { return };
        pip.pinch = None;
        pip.dragged = false;
        let k = pip.scale.unwrap_or(FIRST);
        let k = if k >= NEARLY_MAX { 1.0 } else { k.max(least) };
        (pip.scale, pip.own_scale) = (Some(k), Some(k));
        let h = f64::from(fit(content, room(area.size, content, Some(k))).h);
        let c = Point::<f64, Logical>::from((rect.loc.x + rect.size.w / 2.0, rect.loc.y + rect.size.h / 2.0));
        pip.down = down_at(free, c.y - h / 2.0, h);
        pip.corner = Corner { right: c.x >= f64::from(area.loc.x) + f64::from(area.size.w) / 2.0, bottom: pip.down > 0.5 };
        if pip.selfie.is_some() {
            let screen = self.output_of_rect(rect.to_i32_round()).and_then(|o| self.space.output_geometry(&o)).map(|g| g.loc.to_f64()).unwrap_or_default();
            return self.selfie_stands(window.id(), c - screen);
        }
        let animate = self.wm.animations_enabled() && window.alive();
        self.wm_settle_pips(animate);
        self.mark_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sizes_are_those_of_a_phone() {
        // A film on a phone upright and on a tablet: as wide as the screen at most, 0.6 at first.
        for area in [(411, 800), (1280, 720)] {
            let area: Size<i32, Logical> = area.into();
            let short = area.w.min(area.h) - 32;
            let film = Size::from((1920, 1080));
            let most = room(area, film, Some(1.0));
            assert!((most.w - short).abs() <= 1, "{most:?}");
            let first = room(area, film, None);
            assert!(first.w >= short * 6 / 10 - 1 && first.h >= 108 && first.w < most.w, "{first:?}");
            assert!(room(area, film, Some(0.1)).h >= 108);
            // An upright one has the same height for its width.
            let tall = room(area, (400, 900).into(), Some(1.0));
            assert!((tall.h - short).abs() <= 1, "{tall:?}");
        }
    }

    #[test]
    fn two_taps_go_round_the_sizes() {
        let next = |now, own| next_scale(now, own, 0.5, 0.6);
        assert_eq!((next(0.6, 0.6), next(1.0, 0.6)), (1.0, 0.6));
        assert_eq!((next(1.0, 1.0), next(0.8, 0.8)), (0.6, 0.6));
        // Back to the person's own size, and a small one becomes large.
        assert_eq!((next(0.6, 0.8), next(0.7, 0.7)), (0.8, 1.0));
    }

    #[test]
    fn two_fingers_lead_it_and_it_gives_past_its_limits() {
        let p = Pinch { from: [(100.0, 100.0).into(), (200.0, 100.0).into()], rect: Rectangle::new((100.0, 50.0).into(), (100.0, 100.0).into()) };
        let r = pinched(&p, [(90.0, 110.0).into(), (240.0, 110.0).into()], 0.5, 2.0);
        assert_eq!((r.size.w, r.loc.x + r.size.w / 2.0, r.loc.y + r.size.h / 2.0), (150.0, 165.0, 110.0));
        let r = pinched(&p, [(0.0, 100.0).into(), (400.0, 100.0).into()], 0.5, 2.0);
        assert_eq!(r.size.w, 250.0);
    }
}
