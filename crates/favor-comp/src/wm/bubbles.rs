//! Programs in circles at the edge of the screen, above the others: a touch opens one as a card
//! over what is there, a touch beside it puts it back. Ported from `BubblePositioner`,
//! `BubbleData`, `StackAnimationController` and `BubbleStackView` of the window manager shell of
//! Android 17 (Copyright The Android Open Source Project, Apache License 2.0). The window is a real
//! one of the size of the card; while it is a circle it is minimized.

use std::time::Duration;

use favor_config::DockPosition;
use smithay::{
    reexports::calloop::timer::{TimeoutAction, Timer},
    output::Output,
    utils::{IsAlive, Logical, Point, Rectangle, Size},
};

use super::{WindowLayer, WindowSnapState};
use crate::{
    anim::{Spring1D, SpringParams},
    state::{Backend, FavorState},
    tablet_mode::Before,
};

/// `bubble_size`, `bubble_spacing`, `bubble_stack_offset`, `bubble_stack_offscreen`.
pub const SIZE: f64 = 60.0;
const SPACING: f64 = 3.0;
pub(super) const BEHIND: f64 = 12.0;
const OVER_EDGE: f64 = 2.5;
/// `bubble_padding_top`, `bubble_expanded_view_padding`.
const PAD: f64 = 16.0;
/// `bubble_stack_starting_offset_y`, of a phone.
const FIRST_DOWN: f64 = 120.0;
/// `bubbles_max_rendered`.
pub const MOST: usize = 5;
/// `bubble_expanded_view_largescreen_width`, `bubble_expanded_view_largescreen_landscape_padding`.
const LARGE_WIDTH: f64 = 540.0;
const LARGE_INSET: f64 = 102.0;
/// The shorter side of a large screen.
const LARGE: f64 = 600.0;
/// How long a program may take to start.
const STARTS: Duration = Duration::from_secs(20);
/// Between the circles and the card (`bubble_pointer_margin` and the pointer itself).
const GAP: f64 = 12.0;

/// `STACK_SPRING_STIFFNESS` without a bounce, and `CHAIN_STIFFNESS` for those that follow.
const fn spring(stiffness: f64, damping: f64) -> SpringParams {
    SpringParams { stiffness, damping, epsilon_pos: 0.3, epsilon_vel: 2.0 }
}
const LEADS: SpringParams = spring(700.0, 52.9);
const FOLLOWS: SpringParams = spring(800.0, 50.9);

pub struct Bubble {
    pub id: u64,
    pub app: String,
    /// Premultiplied; of no use when the program has none.
    pub icon: Option<image::RgbaImage>,
    /// Notes came since it was last open.
    pub note: bool,
    seen_notes: u32,
    /// Tells its picture from the one of an earlier circle.
    pub key: u64,
    /// How the window stood before, and among which others.
    was: Before,
    layer: WindowLayer,
    sticky: bool,
    /// The corner of the circle on the desktop, and how much of it is there (it grows in).
    pub x: Spring1D,
    pub y: Spring1D,
    pub shown: Spring1D,
}

pub struct Bubbles {
    /// The first is in front.
    pub list: Vec<Bubble>,
    pub open: Option<u64>,
    /// Which edge, and how far down it, 0..1; none is where the first one goes.
    pub(crate) left: bool,
    pub(super) down: Option<f64>,
    pub output: String,
    made: u64,
    /// A program was started to open in a circle: the windows there were, and until when.
    wait: Option<(Vec<u64>, std::time::Instant)>,
}

impl Default for Bubbles {
    fn default() -> Self {
        Self { list: Vec::new(), open: None, left: true, down: None, output: String::new(), made: 0, wait: None }
    }
}

impl Bubbles {
    pub fn has(&self, id: u64) -> bool {
        self.list.iter().any(|b| b.id == id)
    }

    pub fn advance(&mut self, dt: Duration) -> bool {
        self.list.iter_mut().fold(false, |any, b| b.x.advance(dt) | b.y.advance(dt) | b.shown.advance(dt) | any)
    }

    pub fn is_animating(&self) -> bool {
        self.list.iter().any(|b| !(b.x.is_settled() && b.y.is_settled() && b.shown.is_settled()))
    }
}

type Area = Rectangle<f64, Logical>;

fn is_large(area: Area) -> bool {
    area.size.w.min(area.size.h) >= LARGE
}

/// `showBubblesVertically`: beside the card, not over it.
fn upright(area: Area) -> bool {
    area.size.w > area.size.h || is_large(area)
}

/// Where a stack may be along the edge.
fn reach(area: Area) -> (f64, f64) {
    let top = area.loc.y + PAD;
    (top, (area.loc.y + area.size.h - PAD - SIZE - BEHIND).max(top))
}

fn first_down(area: Area) -> f64 {
    let (top, bottom) = reach(area);
    if is_large(area) {
        0.5
    } else {
        (FIRST_DOWN / (bottom - top).max(1.0)).min(1.0)
    }
}

/// How far down the edge a circle with its top at `y` is.
pub(super) fn down_of(area: Area, y: f64) -> f64 {
    let (top, bottom) = reach(area);
    ((y - top) / (bottom - top).max(1.0)).clamp(0.0, 1.0)
}

/// The corner of circle `i` of a stack at rest: the second one looks out from behind the first,
/// the others are behind it.
fn at_rest(area: Area, left: bool, down: f64, i: usize) -> Point<f64, Logical> {
    let (top, bottom) = reach(area);
    let x = if left { area.loc.x - OVER_EDGE } else { area.loc.x + area.size.w - SIZE + OVER_EDGE };
    Point::from((x, top + (bottom - top) * down.clamp(0.0, 1.0) + BEHIND * i.min(1) as f64))
}

/// The free edge beside the circles on a large screen.
fn large_inset(area: Area) -> f64 {
    if area.size.w > area.size.h {
        LARGE_INSET
    } else {
        ((area.size.w - LARGE_WIDTH) / 2.0).max(PAD + SIZE + GAP)
    }
}

/// The corner of circle `i` of `n` while a card is open.
fn in_row(area: Area, left: bool, i: usize, n: usize) -> Point<f64, Logical> {
    let long = n as f64 * SIZE + n.saturating_sub(1) as f64 * SPACING;
    let along = i as f64 * (SIZE + SPACING);
    if !upright(area) {
        return Point::from((area.loc.x + (area.size.w - long) / 2.0 + along, area.loc.y + PAD));
    }
    let side = if is_large(area) { large_inset(area) - GAP - SIZE } else { PAD / 2.0 };
    let x = if left { area.loc.x + side } else { area.loc.x + area.size.w - side - SIZE };
    Point::from((x, area.loc.y + (area.size.h - long) / 2.0 + along))
}

/// The card of the open program.
fn card(area: Area, left: bool) -> Rectangle<i32, Logical> {
    let (w, h) = (area.size.w, area.size.h);
    let (x, y, w, h) = if !upright(area) {
        let y = PAD + SIZE + GAP;
        (PAD, y, w - 2.0 * PAD, h - y - PAD)
    } else if is_large(area) {
        let inset = large_inset(area);
        let wide = LARGE_WIDTH.min(w - inset - PAD);
        (if left { inset } else { w - inset - wide }, PAD, wide, h - 2.0 * PAD)
    } else {
        let beside = PAD / 2.0 + SIZE + GAP;
        (if left { beside } else { PAD }, PAD, w - beside - PAD, h - 2.0 * PAD)
    };
    Rectangle::new(area.loc + Point::from((x, y)), Size::from((w.max(1.0), h.max(1.0)))).to_i32_round()
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(crate) fn bubbles_allowed(&self) -> bool {
        !self.is_installer_mode() && !self.pinned.is_on()
    }

    pub fn bubble_allowed(&self, id: u64) -> bool {
        self.bubbles_allowed()
            && !self.wm.bubbles.has(id)
            && self.wm.window_by_id(id).is_some_and(|w| w.placed && w.pip.is_none() && w.window.alive() && crate::tablet_mode::fills_screen(w))
            && !self.wm.owned_by(id).into_iter().any(|d| self.wm.window_by_id(d).is_some_and(|w| !w.minimized))
    }

    pub(super) fn bubble_area(&self) -> Option<Area> {
        let on = self.space.outputs().find(|o| o.name() == self.wm.bubbles.output).or_else(|| self.space.outputs().next())?;
        Some(self.work_area_for_output(on).to_f64())
    }

    fn bubble_output(&self, id: u64) -> Option<Output> {
        self.wm.window_by_id(id).and_then(|w| self.output_of_rect(w.frame_rect()))
    }

    /// The window becomes a circle at the edge.
    pub fn wm_make_bubble(&mut self, id: u64) {
        if !self.bubble_allowed(id) || self.is_session_locked() {
            return;
        }
        self.tablet_split_without(id);
        if self.wm.bubbles.list.is_empty() {
            self.wm.bubbles.output = self.bubble_output(id).map(|o| o.name()).unwrap_or_default();
        }
        self.wm_set_fullscreen_on(id, None);
        self.wm.sync_locations_from_space(&self.space);
        let held = self.tablet_mode.let_go(id);
        let Some(area) = self.bubble_area() else { return };
        let bubbles = &self.wm.bubbles;
        let at = at_rest(area, bubbles.left, bubbles.down.unwrap_or_else(|| first_down(area)), 0);
        let Some(w) = self.wm.window_by_id(id) else { return };
        let app = w.window.app_id_and_title().0;
        let icon = self.builtin_shell.window_icon(id, &app);
        let notes = self.builtin_shell.window_badge(id, &app);
        let made = self.wm.bubbles.made + 1;
        let was = held.unwrap_or(Before { snap: w.snap_state, floating: w.saved_floating_geo.or(Some(w.frame_rect())) });
        let bubble = Bubble {
            id,
            app,
            icon,
            note: false,
            seen_notes: notes,
            key: made,
            was,
            layer: w.layer,
            sticky: w.sticky,
            x: Spring1D::settled(at.x, LEADS),
            y: Spring1D::settled(at.y, LEADS),
            shown: Spring1D::settled(0.0, SpringParams::open()),
        };
        self.wm.bubbles.made = made;
        self.wm.bubbles.list.insert(0, bubble);
        let _ = self.wm_minimize_window(id);
        self.bubble_fit(id);
        self.wm_set_layer(id, WindowLayer::Above);
        self.wm_set_sticky(id, true);
        while self.wm.bubbles.list.len() > MOST {
            let last = self.wm.bubbles.list[MOST].id;
            self.bubble_leaves(last);
        }
        self.bubbles_settle();
    }

    /// The window takes the size of the card, unseen: what it is seen doing goes on.
    fn bubble_fit(&mut self, id: u64) {
        let Some(area) = self.bubble_area() else { return };
        let to = card(area, self.wm.bubbles.left);
        let Some(w) = self.wm.window_by_id_mut(id) else { return };
        if w.snap_state == WindowSnapState::Floating && w.frame_rect() == to {
            return;
        }
        let seen = (w.anim.take(), w.needs_snapshot);
        w.saved_floating_geo = Some(to);
        w.snap_state = WindowSnapState::Maximized;
        self.tablet_bar_goes(id, true, |s| {
            let _ = s.wm_restore_window(id);
        });
        if let Some(w) = self.wm.window_by_id_mut(id) {
            (w.anim, w.needs_snapshot) = seen;
        }
    }

    /// The program is an ordinary window again, still put away.
    fn bubble_leaves(&mut self, id: u64) {
        let Some(i) = self.wm.bubbles.list.iter().position(|b| b.id == id) else { return };
        let b = self.wm.bubbles.list.remove(i);
        if self.wm.bubbles.open == Some(id) {
            self.wm.bubbles.open = None;
        }
        if self.wm.window_by_id(id).is_none() {
            return;
        }
        self.wm_set_layer(id, b.layer);
        self.wm_set_sticky(id, b.sticky);
        if !self.tablet_takes_back(id, b.was) {
            if let Some(w) = self.wm.window_by_id_mut(id) {
                w.saved_floating_geo = b.was.floating;
                if b.was.snap == WindowSnapState::Floating {
                    w.snap_state = WindowSnapState::Maximized;
                }
            }
            self.tablet_bar_goes(id, false, |s| {
                let _ = match b.was.snap {
                    WindowSnapState::Floating => s.wm_restore_window(id),
                    WindowSnapState::Maximized => s.wm_maximize_window(id),
                    WindowSnapState::Snapped(zone) => s.wm_snap_window(id, zone),
                };
            });
        }
    }

    /// Where a circle would come to stand.
    pub(crate) fn bubble_rest(&self) -> Option<Point<f64, Logical>> {
        let area = self.bubble_area()?;
        let b = &self.wm.bubbles;
        let left = if b.list.is_empty() { self.wm.bubble_hint? } else { b.left };
        Some(at_rest(area, left, b.down.unwrap_or_else(|| first_down(area)), 0))
    }

    /// "Move to fullscreen": the program goes on as before it was a circle.
    pub fn wm_bubble_return(&mut self, id: u64) {
        if !self.wm.bubbles.has(id) {
            return;
        }
        self.bubble_leaves(id);
        self.bubbles_settle();
        let _ = self.wm_focus_window(id);
    }

    /// Opens the card of a program; the one that was open goes back into its circle.
    pub fn wm_bubble_open(&mut self, id: u64) {
        if !self.wm.bubbles.has(id) || self.wm.bubbles.open == Some(id) || self.is_session_locked() {
            return;
        }
        if let Some(other) = self.wm.bubbles.open.replace(id) {
            let _ = self.wm_minimize_window(other);
        }
        self.wm.bubbles.open = Some(id);
        self.bubble_fit(id);
        self.bubbles_settle();
        let _ = self.wm_focus_window(id);
    }

    /// The circle went into the one that closes: the program is told to close.
    pub fn wm_bubble_dismiss(&mut self, id: u64) {
        self.bubble_leaves(id);
        self.bubbles_settle();
        self.handle.insert_idle(move |s| {
            let _ = s.wm_close_window(id);
        });
    }

    pub fn wm_bubble_close(&mut self) {
        if let Some(id) = self.wm.bubbles.open.take() {
            // The one just used is in front (`BubbleData.setSelectedBubble`).
            if let Some(i) = self.wm.bubbles.list.iter().position(|b| b.id == id) {
                let b = self.wm.bubbles.list.remove(i);
                self.wm.bubbles.list.insert(0, b);
            }
            self.bubbles_settle();
            let _ = self.wm_minimize_window(id);
        }
    }

    /// The window becomes a circle and opens as a card.
    pub fn bubble_shown(&mut self, id: u64) {
        self.wm_make_bubble(id);
        self.wm_bubble_open(id);
    }

    /// The next new window opens in a circle: its program is being started for that.
    pub fn wm_bubble_wait(&mut self) {
        let there = self.wm.windows.iter().map(|w| w.id).collect();
        self.wm.bubbles.wait = Some((there, std::time::Instant::now() + STARTS));
    }

    /// The notes of programs changed: a dot on the circles of those that have new ones.
    pub fn bubble_heed_notes(&mut self) {
        let open = self.wm.bubbles.open;
        for b in &mut self.wm.bubbles.list {
            let n = self.builtin_shell.window_badge(b.id, &b.app);
            if open == Some(b.id) || n < b.seen_notes {
                b.seen_notes = n;
            }
            b.note = n > b.seen_notes;
        }
    }

    /// The window in use is another one: the card closes; or it is the one that was waited for.
    pub(super) fn bubble_heeds_focus(&mut self) {
        if let Some((there, until)) = self.wm.bubbles.wait.as_ref() {
            let new = self.wm.active_window_id.filter(|id| !there.contains(id) && self.wm.owner_of(*id).is_none());
            if std::time::Instant::now() > *until {
                self.wm.bubbles.wait = None;
            } else if let Some(id) = new {
                // It has its place a moment later than the keyboard.
                let until = *until;
                let tick = Duration::from_millis(16);
                let _ = self.handle.insert_source(Timer::from_duration(Duration::ZERO), move |_, _, s| {
                    let there = s.wm.window_by_id(id).is_some() && s.wm.bubbles.wait.is_some();
                    if there && s.bubble_allowed(id) {
                        s.wm.bubbles.wait = None;
                        s.bubble_shown(id);
                    } else if there && std::time::Instant::now() < until {
                        return TimeoutAction::ToDuration(tick);
                    }
                    TimeoutAction::Drop
                });
            }
        }
        if self.wm.bubbles.open.is_none() {
            return;
        }
        self.handle.insert_idle(|s| {
            let root = s.wm.active_window_id.map(|a| s.wm.root_owner_of(a));
            if s.wm.bubbles.open.is_some() && root != s.wm.bubbles.open {
                s.wm_bubble_close();
            }
        });
    }

    /// Every circle to its place: after a change of the list, the card or the screen.
    pub fn bubbles_settle(&mut self) {
        if self.wm.bubbles.list.is_empty() {
            return;
        }
        let wm = &self.wm;
        let gone: Vec<u64> = wm.bubbles.list.iter().map(|b| b.id).filter(|id| wm.window_by_id(*id).is_none_or(|w| !w.window.alive())).collect();
        self.wm.bubbles.list.retain(|b| !gone.contains(&b.id));
        if self.wm.bubbles.open.is_some_and(|id| gone.contains(&id)) {
            self.wm.bubbles.open = None;
        }
        let Some(area) = self.bubble_area() else { return };
        let animate = self.wm.animations_enabled();
        let Bubbles { list, open, left, down, .. } = &mut self.wm.bubbles;
        let n = list.len();
        let down = down.unwrap_or_else(|| first_down(area));
        for (i, b) in list.iter_mut().enumerate() {
            let to = if open.is_some() { in_row(area, *left, i, n) } else { at_rest(area, *left, down, i) };
            b.x.set_params(params(i));
            b.y.set_params(params(i));
            b.x.set_target(to.x, animate);
            b.y.set_target(to.y, animate);
            b.shown.set_target(1.0, animate);
        }
        self.bubble_heed_notes();
        self.mark_dirty();
    }

    /// The screen or the panels are others now.
    pub(super) fn bubbles_relayout(&mut self) {
        if self.wm.bubbles.list.is_empty() {
            return;
        }
        if let Some(id) = self.wm.bubbles.open {
            self.bubble_fit(id);
        }
        self.bubbles_settle();
    }

    /// Where the window of a circle flies to and from.
    pub(crate) fn bubble_spot(&self, id: u64) -> Option<(Rectangle<f64, Logical>, DockPosition)> {
        let b = self.wm.bubbles.list.iter().find(|b| b.id == id)?;
        let edge = if self.wm.bubbles.left { DockPosition::Left } else { DockPosition::Right };
        Some((Rectangle::new((b.x.target(), b.y.target()).into(), (SIZE, SIZE).into()), edge))
    }
}

/// Following springs are a little softer than the one that leads.
pub(crate) fn params(i: usize) -> SpringParams {
    if i == 0 { LEADS } else { FOLLOWS }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(w: f64, h: f64) -> Area {
        Rectangle::new((0.0, 34.0).into(), (w, h).into())
    }

    #[test]
    fn a_stack_stands_at_the_edge() {
        let phone = area(400.0, 800.0);
        let first = at_rest(phone, true, first_down(phone), 0);
        assert_eq!((first.x, first.y.round()), (-2.5, 34.0 + 16.0 + 120.0));
        // The second looks out by 12, the third is behind it.
        assert_eq!(at_rest(phone, true, 0.0, 1).y - at_rest(phone, true, 0.0, 0).y, 12.0);
        assert_eq!(at_rest(phone, true, 0.0, 4), at_rest(phone, true, 0.0, 1));
        assert_eq!(at_rest(phone, false, 0.0, 0).x, 342.5);
        // All of it is on the screen at the very bottom.
        assert!(at_rest(phone, true, 1.0, 1).y + SIZE <= 834.0);
        assert_eq!(first_down(area(1200.0, 800.0)), 0.5);
    }

    #[test]
    fn circles_and_card_are_side_by_side() {
        for (a, left) in [(area(400.0, 800.0), true), (area(800.0, 380.0), false), (area(800.0, 380.0), true), (area(1280.0, 780.0), true), (area(1280.0, 780.0), false), (area(800.0, 1240.0), true)] {
            let c = card(a, left).to_f64();
            assert!(a.contains_rect(c), "{a:?} {c:?}");
            for i in 0..MOST {
                let b = Rectangle::new(in_row(a, left, i, MOST), Size::from((SIZE, SIZE)));
                assert!(!b.overlaps(c), "{a:?} {left}: {b:?} is over {c:?}");
                assert!(a.contains_rect(b), "{a:?} {left}: {b:?}");
            }
        }
        assert_eq!(card(area(1280.0, 780.0), true).size.w, 540);
    }
}
