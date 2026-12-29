//! Two programs side by side in tablet mode, with a divider that is drawn with a finger.
//!
//! The pair is one page: it goes home, comes back and is switched to together. On an upright
//! screen the halves lie one above the other.

use std::time::Duration;

use smithay::{
    backend::renderer::element::Id,
    utils::{IsAlive, Logical, Point, Rectangle, Size},
};

use crate::{
    anim::{Spring1D, SpringParams},
    decorations::HEADER_BAR_HEIGHT,
    state::{Backend, FavorState},
    tablet_nav::Source,
    wm::{SnapZone, WindowSnapState},
};

/// Free space between the halves, where the divider lies.
const GAP: i32 = 14;
/// The divider is grabbed this far around it.
const REACH: f64 = 18.0;
/// Where the divider rests.
const STOPS: [f64; 3] = [1.0 / 3.0, 0.5, 2.0 / 3.0];
/// Let go nearer to an edge than this, the smaller program leaves.
const AWAY: f64 = 0.17;
/// A program being started has this long to take its half.
const START_TIME: Duration = Duration::from_secs(20);
/// Programs are told their new size this often while the divider is drawn.
const RESIZE_EVERY: Duration = Duration::from_millis(45);
/// A press on the divider this short is a tap, and two taps this close swap the programs, in ms.
const TAP: u32 = 250;
const TWICE: u32 = 300;

const SETTLE: SpringParams = SpringParams { stiffness: 420.0, damping: 36.0, epsilon_pos: 0.0006, epsilon_vel: 0.01 };

#[derive(Debug, Clone, Copy)]
pub struct Split {
    /// Left and right, or upper and lower; `None`: free for the next program.
    pub ids: [Option<u64>; 2],
    /// Share of the first half.
    ratio: f64,
    /// The divider on its way to a stop.
    shown: Spring1D,
    drag: Option<Drag>,
    /// When the divider was tapped.
    tapped: Option<u32>,
    last: Option<Duration>,
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    source: Source,
    /// From the divider's middle to the finger.
    grab: f64,
    /// Where and when it was taken.
    from: (f64, u32),
    moved: bool,
    at: f64,
    time: u32,
    /// Shares per second.
    speed: f64,
    told: Duration,
}

/// Which half a carried program would take, as drawn.
#[derive(Debug, Clone)]
pub struct HalfHint {
    pub output: String,
    /// Place of the half and the screen's edge it grows from.
    pub area: Rectangle<i32, Logical>,
    pub first: bool,
    pub upright: bool,
    pub shown: Spring1D,
    pub id: Id,
}

/// The divider as drawn: its monitor, place, how much it is held.
#[derive(Debug, Clone, PartialEq)]
pub struct DividerDraw {
    pub output: String,
    pub area: Rectangle<i32, Logical>,
    pub held: bool,
    pub id: Id,
}

impl Split {
    fn new(ids: [Option<u64>; 2]) -> Self {
        Self { ids, ratio: 0.5, shown: Spring1D::settled(0.5, SETTLE), drag: None, tapped: None, last: None }
    }

    pub fn slot(&self, id: u64) -> Option<usize> {
        self.ids.iter().position(|i| *i == Some(id))
    }

    pub fn partner(&self, id: u64) -> Option<u64> {
        self.slot(id).and_then(|s| self.ids[1 - s])
    }

    /// The finger was taken away by something else: the divider stays where it was before.
    pub fn cancel(&mut self) {
        if self.drag.take().is_some() {
            self.shown.set_target(self.ratio, true);
        }
    }

    pub fn is_active(&self) -> bool {
        self.drag.is_some() || !self.shown.is_settled()
    }
}

/// The halves of `work` and the divider between them.
fn halves(work: Rectangle<i32, Logical>, ratio: f64) -> ([Rectangle<i32, Logical>; 2], Rectangle<i32, Logical>) {
    let upright = work.size.h > work.size.w;
    let long = if upright { work.size.h } else { work.size.w };
    let first = ((f64::from(long - GAP) * ratio.clamp(0.0, 1.0)).round() as i32).clamp(1, (long - GAP - 1).max(1));
    let part = |from: i32, len: i32| {
        if upright {
            Rectangle::new((work.loc.x, work.loc.y + from).into(), (work.size.w, len.max(1)).into())
        } else {
            Rectangle::new((work.loc.x + from, work.loc.y).into(), (len.max(1), work.size.h).into())
        }
    };
    ([part(0, first), part(first + GAP, long - GAP - first)], part(first, GAP))
}

/// `pos` lies between `a` and `b`, that stand side by side or one over the other.
fn between(a: Rectangle<f64, Logical>, b: Rectangle<f64, Logical>, pos: Point<f64, Logical>) -> bool {
    let (ax, ay) = (a.loc.x + a.size.w, a.loc.y + a.size.h);
    let (bx, by) = (b.loc.x + b.size.w, b.loc.y + b.size.h);
    let beside = pos.x >= ax && pos.x < b.loc.x && pos.y >= a.loc.y.max(b.loc.y) && pos.y < ay.min(by);
    let over = pos.y >= ay && pos.y < b.loc.y && pos.x >= a.loc.x.max(b.loc.x) && pos.x < ax.min(bx);
    beside || over
}

/// The stop for a divider let go at `ratio` with `speed`; `Err`: the half that leaves.
fn settle_at(ratio: f64, speed: f64) -> Result<f64, usize> {
    let aim = ratio + speed * 0.12;
    if aim < AWAY {
        return Err(0);
    }
    if aim > 1.0 - AWAY {
        return Err(1);
    }
    Ok(STOPS.into_iter().min_by(|a, b| (a - aim).abs().total_cmp(&(b - aim).abs())).unwrap_or(0.5))
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// The place of a window of the pair within `work`.
    pub(crate) fn tablet_half(&self, id: u64, work: Rectangle<i32, Logical>) -> Option<Rectangle<i32, Logical>> {
        let split = self.tablet_mode.split.as_ref()?;
        Some(halves(work, split.ratio).0[split.slot(id)?])
    }

    /// Puts `id` on the first (left, upper) or the second side; the program the person looked at
    /// takes the other one.
    pub fn tablet_split(&mut self, id: u64, first: bool) {
        self.tablet_split_with(id, first, None);
    }

    fn tablet_split_with(&mut self, id: u64, first: bool, with: Option<u64>) {
        let id = self.wm.root_owner_of(id);
        if !self.tablet_mode.holds(id) {
            return;
        }
        let side = usize::from(!first);
        let old = self.tablet_mode.split.map(|s| s.ids).unwrap_or_default();
        // The half that stays keeps its program; otherwise the one on top, then the ones behind.
        let kept = with.or(old[1 - side].filter(|o| *o != id)).or(old[side].filter(|o| *o != id));
        let Some(me) = self.wm.window_by_id(id) else { return };
        let (ws, screen) = (me.workspace, self.output_geometry_for_window(&me.window));
        let other = kept.or_else(|| {
            let fits = |w: &&crate::wm::WmWindow| {
                w.id != id
                    && w.workspace == ws
                    && w.window.alive()
                    && self.tablet_mode.holds(w.id)
                    && self.output_geometry_for_window(&w.window) == screen
            };
            let seen = self.wm.windows.iter().rev().filter(fits).find(|w| !w.minimized);
            seen.or_else(|| self.wm.windows.iter().rev().find(fits)).map(|w| w.id)
        });
        let mut ids = [None; 2];
        ids[side] = Some(id);
        ids[1 - side] = other;
        self.tablet_mode.split = Some(match self.tablet_mode.split {
            Some(s) => Split { ids, drag: None, ..s },
            None => Split::new(ids),
        });
        for gone in old.into_iter().flatten().filter(|o| !ids.contains(&Some(*o))) {
            self.tablet_refit(gone, true);
        }
        for member in ids.into_iter().flatten() {
            self.tablet_refit(member, true);
        }
        let _ = self.wm_focus_window(id);
        self.mark_dirty();
    }

    /// A program came to the front: with its partner, or into the free half.
    pub(crate) fn tablet_front(&mut self, id: u64) {
        let Some(split) = self.tablet_mode.split.as_mut() else { return };
        let id = self.wm.root_owner_of(id);
        if split.slot(id).is_none() {
            let free = split.ids.iter().position(Option::is_none);
            if let (Some(free), true) = (free, self.tablet_mode.holds(id)) {
                if let Some(s) = self.tablet_mode.split.as_mut() {
                    s.ids[free] = Some(id);
                }
                self.tablet_refit(id, true);
            }
            return;
        }
        if let Some(partner) = split.partner(id) {
            if self.wm.window_by_id(partner).is_some_and(|w| w.minimized) {
                let _ = self.wm_unminimize_window(partner);
            }
            self.wm.raise_in_stack(partner);
        }
    }

    /// A program left the pair (closed, put away, taken to another desktop): the other one gets
    /// the whole screen.
    pub(crate) fn tablet_split_without(&mut self, id: u64) {
        let Some(split) = self.tablet_mode.split.filter(|s| s.slot(id).is_some()) else { return };
        self.tablet_mode.split = None;
        for member in split.ids.into_iter().flatten() {
            self.tablet_refit(member, member != id);
        }
    }

    /// The side of the screen at `(x, y)` of the monitor with the dock (`true`: left, upper),
    /// when an icon carried there would share the screen.
    pub(crate) fn tablet_side_at(&self, x: f32, y: f32) -> Option<bool> {
        if !self.tablet_mode.is_on() || self.builtin_shell.is_overview_visible() {
            return None;
        }
        let name = self.shell_primary_output_name()?;
        let output = self.space.outputs().find(|o| o.name() == name)?;
        let origin = self.space.output_geometry(output)?.loc;
        let work = self.work_area_for_output(output);
        let pos = Point::<f64, Logical>::from((f64::from(x) + f64::from(origin.x), f64::from(y) + f64::from(origin.y)));
        // Away from the dock: there an icon only changes its place.
        let inner = Rectangle::new(work.loc + Point::from((24, 24)), (work.size.w - 48, work.size.h - 72).into());
        if !Rectangle::<f64, Logical>::contains(inner.to_f64(), pos) {
            return None;
        }
        let ratio = self.tablet_mode.split.map_or(0.5, |s| s.ratio);
        Some(share(work, pos) < ratio)
    }

    pub(crate) fn tablet_hint_at(&mut self, x: f32, y: f32) {
        self.tablet_mode.icon_side = self.tablet_side_at(x, y);
    }

    /// "Split the screen" in the menu of a card: it waits at the edge for the second program.
    pub fn tablet_stage(&mut self, id: u64) {
        if !self.tablet_mode.holds(id) {
            return;
        }
        if self.builtin_shell.overview_mut().is_some_and(|o| o.stage(id)) {
            self.sync_overview_state();
            self.mark_dirty();
        }
    }

    /// The program goes back into the row. `false`: none was waiting.
    pub fn tablet_unstage(&mut self) -> bool {
        let was = self.builtin_shell.is_overview_open() && self.builtin_shell.overview_mut().is_some_and(|o| o.unstage());
        if was {
            self.sync_overview_state();
            self.mark_dirty();
        }
        was
    }

    pub(crate) fn tablet_staged(&self) -> Option<(u64, bool)> {
        self.builtin_shell.overview().filter(|_| self.builtin_shell.is_overview_open())?.staged()
    }

    /// The second program is chosen (`None`: it is being started). `false`: none was waiting, or
    /// this one cannot share the screen.
    pub(crate) fn tablet_staged_with(&mut self, other: Option<u64>) -> bool {
        let Some((id, first)) = self.tablet_staged() else { return false };
        let other = other.map(|o| self.wm.root_owner_of(o));
        if other.is_some_and(|o| o == id || !self.tablet_mode.holds(o)) {
            return false;
        }
        for member in [Some(id), other].into_iter().flatten() {
            self.nav_show(member);
        }
        match other {
            Some(o) => self.tablet_split_with(o, !first, Some(id)),
            None => self.tablet_wait_with(!first, Some(id)),
        }
        let half = self.wm.window_by_id(id).map(|w| w.window.clone()).map(|w| self.work_area_for_window(&w));
        let origin = self.builtin_shell.last_output_geo.loc;
        if let (Some(r), Some(ov)) = (half, self.builtin_shell.overview_mut()) {
            ov.confirm_staged(favor_shell::overview::Rect::new((r.loc.x - origin.x) as f32, (r.loc.y - origin.y) as f32, r.size.w as f32, r.size.h as f32));
        }
        self.nav_dock_away();
        true
    }

    /// Room for a program that is being started; without it the pair ends after a while.
    pub fn tablet_split_wait(&mut self, first: bool) {
        self.tablet_wait_with(first, None);
    }

    fn tablet_wait_with(&mut self, first: bool, with: Option<u64>) {
        let ws = self.wm.workspaces.active();
        let top = self.wm.windows.iter().rev().find(|w| w.workspace == ws && !w.minimized && self.tablet_mode.holds(w.id)).map(|w| w.id);
        let side = usize::from(!first);
        let old = self.tablet_mode.split.map(|s| s.ids).unwrap_or_default();
        let mut ids = [None; 2];
        ids[1 - side] = with.or(old[1 - side]).or(top);
        // Nothing to share the screen with: it opens as usual.
        if ids[1 - side].is_none() {
            return;
        }
        self.tablet_mode.split = Some(match self.tablet_mode.split {
            Some(s) => Split { ids, drag: None, ..s },
            None => Split::new(ids),
        });
        for id in old.into_iter().chain(ids).flatten() {
            self.tablet_refit(id, true);
        }
        self.tablet_mode.split_wait = self.tablet_mode.split_wait.wrapping_add(1);
        let wait = self.tablet_mode.split_wait;
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(START_TIME);
        let _ = self.handle.insert_source(timer, move |_, _, state| {
            if let Some(s) = state.tablet_mode.split.filter(|s| s.ids.contains(&None) && state.tablet_mode.split_wait == wait) {
                if let Some(id) = s.ids.into_iter().flatten().next() {
                    state.tablet_mode.split = None;
                    state.tablet_refit(id, true);
                }
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
        self.mark_dirty();
    }

    /// The half a carried icon or card would take lights up.
    fn tick_half_hint(&mut self, dt: Duration) {
        let card = self.builtin_shell.overview().and_then(favor_shell::overview::OverviewLayer::card_side);
        let side = card.or(self.tablet_mode.icon_side).filter(|_| self.tablet_mode.is_on());
        let animate = self.wm.animations_enabled();
        if let Some(first) = side {
            let output = self.shell_primary_output_name().and_then(|n| self.space.outputs().find(|o| o.name() == n).cloned());
            if let Some((o, geo)) = output.and_then(|o| self.space.output_geometry(&o).map(|g| (o, g))) {
                let work = self.work_area_for_output(&o);
                let mut area = halves(work, self.tablet_mode.split.map_or(0.5, |s| s.ratio)).0[usize::from(!first)];
                area.loc -= geo.loc;
                let hint = self.wm.half_hint.take().filter(|h| h.first == first);
                let mut shown = hint.as_ref().map_or_else(|| Spring1D::settled(0.0, SETTLE), |h| h.shown);
                shown.set_target(1.0, animate);
                let id = hint.map_or_else(Id::new, |h| h.id);
                self.wm.half_hint = Some(HalfHint { output: o.name(), area, first, upright: work.size.h > work.size.w, shown, id });
            }
        } else if let Some(h) = self.wm.half_hint.as_mut() {
            h.shown.set_target(0.0, animate);
        }
        if let Some(h) = self.wm.half_hint.as_mut() {
            h.shown.advance(dt);
            if h.shown.is_settled() && h.shown.target() == 0.0 {
                self.wm.half_hint = None;
            }
            self.mark_dirty();
        }
    }

    /// Pairs whose windows are gone.
    pub(crate) fn tablet_split_check(&mut self) {
        let Some(split) = self.tablet_mode.split else { return };
        let ws = |id: u64| self.wm.window_by_id(id).filter(|w| w.window.alive()).map(|w| w.workspace);
        let places: Vec<(u64, Option<u32>)> = split.ids.into_iter().flatten().map(|id| (id, ws(id))).collect();
        if let Some((gone, _)) = places.iter().find(|(_, ws)| ws.is_none()) {
            self.tablet_split_without(*gone);
        } else if places.len() == 2 && places[0].1 != places[1].1 {
            self.tablet_split_without(places[1].0);
        }
    }

    /// The window takes the place it has now, moving there or at once.
    fn tablet_refit(&mut self, id: u64, animate: bool) {
        if !self.tablet_mode.holds(id) {
            return;
        }
        if animate {
            self.tablet_mode.refit = Some(id);
            let _ = self.wm_maximize_window(id);
            self.tablet_mode.refit = None;
            return;
        }
        let Some((window, minimized, ws)) = self.wm.window_by_id(id).map(|w| (w.window.clone(), w.minimized, w.workspace)) else { return };
        let to = self.work_area_for_window(&window);
        let size = Size::from((to.size.w, (to.size.h - if window.is_ssd() { HEADER_BAR_HEIGHT } else { 0 }).max(1)));
        crate::shell::x11::request_size(&window, size);
        #[allow(irrefutable_let_patterns)]
        if let Some(toplevel) = window.0.toplevel() {
            toplevel.with_pending_state(|s| s.size = Some(size));
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
        if let Some(w) = self.wm.window_by_id_mut(id) {
            w.location = to.loc;
            w.anim = None;
        }
        if !minimized && ws == self.wm.workspaces.active() {
            self.space.map_element(window, to.loc, false);
        }
    }

    /// Work area of the monitor with the pair, while the pair is what the person sees.
    fn tablet_split_seen(&self) -> Option<(String, Rectangle<i32, Logical>)> {
        let split = self.tablet_mode.split.as_ref()?;
        let [Some(a), Some(b)] = split.ids else { return None };
        let ws = self.wm.workspaces.active();
        let w = self.wm.window_by_id(a)?;
        let screen = self.output_geometry_for_window(&w.window);
        let top = self.wm.windows.iter().rev().find(|w| {
            w.workspace == ws
                && !w.minimized
                && w.window.alive()
                && (self.tablet_mode.holds(w.id) || w.saved_fullscreen_geo.is_some())
                && self.output_geometry_for_window(&w.window) == screen
        })?;
        let up = [a, b].iter().all(|id| self.wm.window_by_id(*id).is_some_and(|w| !w.minimized && w.saved_fullscreen_geo.is_none()));
        let hidden = self.builtin_shell.is_overview_visible() || self.is_session_locked() || self.wm.workspaces.is_transitioning();
        if !up || hidden || (top.id != a && top.id != b) {
            return None;
        }
        let output = self.space.outputs().find(|o| self.space.output_geometry(o) == Some(screen))?;
        Some((output.name(), self.work_area_for_output(output)))
    }

    /// The place between the two programs of a pair. Asked while the pointer is locked: only the
    /// windows themselves are looked at, `work_area_for_output` would wait for it for ever.
    pub(crate) fn tablet_gap_at(&self, pos: Point<f64, Logical>) -> bool {
        let Some(Split { ids: [Some(a), Some(b)], .. }) = self.tablet_mode.split else { return false };
        let at = |id| self.wm.window_by_id(id).filter(|w| !w.minimized).map(|w| w.frame_rect().to_f64());
        at(a).zip(at(b)).is_some_and(|(a, b)| between(a, b, pos))
    }

    /// A finger or the mouse on the divider takes it.
    pub(crate) fn tablet_divider_down(&mut self, source: Source, pos: Point<f64, Logical>, time: u32) -> bool {
        if self.tablet_mode.split.is_some_and(|s| s.drag.is_some()) {
            return false;
        }
        let Some((_, work)) = self.tablet_split_seen() else { return false };
        let Some(split) = self.tablet_mode.split.as_mut() else { return false };
        let area = halves(work, split.shown.value()).1.to_f64();
        let upright = work.size.h > work.size.w;
        let grown = if upright {
            Rectangle::new((area.loc.x, area.loc.y - REACH + 7.0).into(), (area.size.w, area.size.h + 2.0 * REACH - 14.0).into())
        } else {
            Rectangle::new((area.loc.x - REACH + 7.0, area.loc.y).into(), (area.size.w + 2.0 * REACH - 14.0, area.size.h).into())
        };
        if !Rectangle::<f64, Logical>::contains(grown, pos) {
            return false;
        }
        let at = share(work, pos);
        let grab = at - split.shown.value();
        split.drag = Some(Drag { source, grab, from: (at, time), moved: false, at, time, speed: 0.0, told: Duration::ZERO });
        self.close_context_menu();
        self.mark_dirty();
        true
    }

    /// Returns true when the movement is the divider's.
    pub(crate) fn tablet_divider_motion(&mut self, source: Source, pos: Point<f64, Logical>, time: u32) -> bool {
        let Some(work) = self.tablet_divider_work() else { return false };
        let now: Duration = self.clock.now().into();
        let Some(split) = self.tablet_mode.split.as_mut() else { return false };
        let Some(drag) = split.drag.as_mut().filter(|d| d.source == source) else { return false };
        let at = share(work, pos);
        let long = f64::from(work.size.w.max(work.size.h)).max(1.0);
        drag.moved |= (at - drag.from.0).abs() * long > 8.0;
        let dt = f64::from(time.wrapping_sub(drag.time)) / 1000.0;
        if dt > 0.0005 {
            let k = 1.0 - (-dt / 0.03).exp();
            drag.speed += ((at - drag.at) / dt - drag.speed) * k;
            (drag.at, drag.time) = (at, time);
        }
        let ratio = (at - drag.grab).clamp(0.06, 0.94);
        split.shown.set_immediate(ratio);
        // The programs follow as fast as they can.
        if now.saturating_sub(drag.told) >= RESIZE_EVERY {
            drag.told = now;
            split.ratio = ratio.clamp(0.12, 0.88);
            for id in split.ids.into_iter().flatten() {
                self.tablet_refit(id, false);
            }
        }
        self.mark_dirty();
        true
    }

    pub(crate) fn tablet_divider_up(&mut self, source: Source, time: u32) -> bool {
        let animate = self.wm.animations_enabled();
        let Some(split) = self.tablet_mode.split.as_mut() else { return false };
        let Some(drag) = split.drag.take_if(|d| d.source == source) else { return false };
        let tap = !drag.moved && time.wrapping_sub(drag.from.1) < TAP;
        let before = std::mem::replace(&mut split.tapped, tap.then_some(time));
        if tap && before.is_some_and(|t| drag.from.1.wrapping_sub(t) < TWICE) {
            // `DividerView.DoubleTapListener`: they change places, each keeps its size.
            split.tapped = None;
            split.ids.swap(0, 1);
            split.ratio = 1.0 - split.ratio;
            split.shown.set_target(split.ratio, animate);
            for id in split.ids.into_iter().flatten() {
                self.tablet_refit(id, true);
            }
            self.feel(crate::feel::Feel::Tap);
            self.schedule_pointer_focus_refresh();
            self.mark_dirty();
            return true;
        }
        // It rested before it was let go.
        let speed = if time.wrapping_sub(drag.time) > 90 { 0.0 } else { drag.speed };
        match settle_at(split.shown.value(), speed) {
            Ok(stop) => {
                split.ratio = stop;
                split.shown.set_target_with_velocity(stop, speed.clamp(-4.0, 4.0), animate);
                for id in split.ids.into_iter().flatten() {
                    self.tablet_refit(id, true);
                }
            }
            Err(side) => {
                let ids = split.ids;
                if let Some(id) = ids[side] {
                    self.tablet_split_without(id);
                    let _ = self.wm_minimize_window(id);
                }
                if let Some(id) = ids[1 - side] {
                    let _ = self.wm_focus_window(id);
                }
            }
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        true
    }

    pub(crate) fn tablet_divider_held(&self) -> bool {
        self.tablet_mode.split.is_some_and(|s| s.drag.is_some())
    }

    fn tablet_divider_work(&self) -> Option<Rectangle<i32, Logical>> {
        let id = self.tablet_mode.split?.ids.into_iter().flatten().next()?;
        let w = self.wm.window_by_id(id)?;
        let screen = self.output_geometry_for_window(&w.window);
        let o = self.space.outputs().find(|o| self.space.output_geometry(o) == Some(screen))?;
        Some(self.work_area_for_output(o))
    }

    /// Moves the divider on and says where it is drawn.
    pub(crate) fn tick_tablet_split(&mut self, now: Duration) {
        let since = self.tablet_mode.hint_tick.replace(now);
        self.tick_half_hint(since.map_or(Duration::from_millis(16), |t| now.saturating_sub(t)).min(Duration::from_millis(50)));
        if self.wm.half_hint.is_none() {
            self.tablet_mode.hint_tick = None;
        }
        self.tick_covered();
        if self.tablet_mode.split.is_none() && self.wm.divider.is_none() {
            return;
        }
        if let Some(split) = self.tablet_mode.split.as_mut() {
            let dt = split.last.map_or(Duration::from_millis(16), |t| now.saturating_sub(t)).min(Duration::from_millis(50));
            if split.drag.is_none() {
                split.shown.advance(dt);
            }
            split.last = split.is_active().then_some(now);
        }
        let carried = self.wm.nav_draw.carries;
        let seen = if carried { None } else { self.tablet_split_seen() };
        let id = self.wm.divider.as_ref().map_or_else(Id::new, |d| d.id.clone());
        self.wm.divider = seen.zip(self.tablet_mode.split).and_then(|((output, work), split)| {
            let origin = self.space.outputs().find(|o| o.name() == output).and_then(|o| self.space.output_geometry(o))?.loc;
            let held = split.drag.is_some();
            let area = halves(work, split.shown.value()).1;
            let (long, thick) = if held { (72, 6) } else { (52, 4) };
            let size: Size<i32, Logical> = if work.size.h > work.size.w { (long, thick).into() } else { (thick, long).into() };
            let loc = area.loc - origin + Point::from(((area.size.w - size.w) / 2, (area.size.h - size.h) / 2));
            Some(DividerDraw { output, area: Rectangle::new(loc, size), held, id })
        });
    }

    /// Programs behind the pair are not drawn: between the halves one sees the wallpaper. When the
    /// pair ends they come back once the remaining program fills the screen.
    fn tick_covered(&mut self) {
        let Some((_, work)) = self.tablet_split_seen().filter(|_| !self.wm.nav_draw.carries) else {
            let moving = self.wm.windows.iter().any(|w| w.anim.is_some() && self.tablet_mode.holds(w.id));
            if !moving || self.tablet_mode.split.is_some() {
                self.wm.covered.clear();
            }
            return;
        };
        let pair = self.tablet_mode.split.map(|s| s.ids).unwrap_or_default();
        let screen = work.to_f64();
        self.wm.covered = self
            .wm
            .windows
            .iter()
            .take_while(|w| !pair.contains(&Some(w.id)))
            .filter(|w| Rectangle::<f64, Logical>::contains(screen, w.frame_rect().loc.to_f64()) && !w.minimized)
            .map(|w| w.id)
            .collect();
    }

    /// Tablet mode ends: the pair stands side by side as two windows.
    pub(crate) fn tablet_split_ends(&mut self) -> Vec<(u64, WindowSnapState)> {
        let Some(split) = self.tablet_mode.split.take() else { return Vec::new() };
        let sides = [SnapZone::Left, SnapZone::Right].map(WindowSnapState::Snapped);
        split.ids.into_iter().zip(sides).filter_map(|(id, s)| Some((id?, s))).collect()
    }
}

/// Where along the screen the finger is.
fn share(work: Rectangle<i32, Logical>, pos: Point<f64, Logical>) -> f64 {
    if work.size.h > work.size.w {
        (pos.y - f64::from(work.loc.y)) / f64::from(work.size.h.max(1))
    } else {
        (pos.x - f64::from(work.loc.x)) / f64::from(work.size.w.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_halves_fill_the_place_with_the_divider_between() {
        let wide = Rectangle::new((0, 34).into(), (1920, 940).into());
        for ratio in [0.0, 0.2, 1.0 / 3.0, 0.5, 0.9, 1.0] {
            let ([a, b], d) = halves(wide, ratio);
            assert_eq!(a.size.w + d.size.w + b.size.w, 1920);
            assert_eq!((a.loc.x + a.size.w, d.loc.x + d.size.w), (d.loc.x, b.loc.x));
            assert_eq!((a.size.h, b.size.h), (940, 940));
        }
        let ([a, b], _) = halves(Rectangle::new((0, 34).into(), (1080, 1800).into()), 0.5);
        assert_eq!((a.size.w, b.size.w), (1080, 1080));
        assert!(b.loc.y > a.loc.y && (a.size.h - b.size.h).abs() <= 1);
    }

    #[test]
    fn the_divider_rests_at_thirds_and_the_middle_and_leaves_at_the_edges() {
        assert_eq!(settle_at(0.46, 0.0), Ok(0.5));
        assert_eq!(settle_at(0.36, 0.0), Ok(1.0 / 3.0));
        assert_eq!(settle_at(0.45, 1.6), Ok(2.0 / 3.0));
        assert_eq!(settle_at(0.10, 0.0), Err(0));
        assert_eq!(settle_at(0.75, 2.0), Err(1));
    }
}
