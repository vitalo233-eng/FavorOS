//! Picture in picture: any window, shrunk to a corner, above the others and on every workspace.
//!
//! The program keeps its size and draws as before; the compositor shows it smaller. So it works for
//! every program alike, a video goes on playing, and the way back needs nothing from the program.

use std::time::Duration;

use smithay::{
    backend::renderer::element::Id,
    desktop::space::SpaceElement,
    input::pointer::{CursorIcon, CursorImageStatus, Focus},
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{IsAlive, Logical, Point, Rectangle, Size, SERIAL_COUNTER},
};

use super::{start_geometry_animation, WindowLayer, WindowSnapState};
use crate::{
    anim::{Spring1D, SpringParams},
    shell::{PointerMoveSurfaceGrab, TouchMoveSurfaceGrab, WindowElement},
    state::{Backend, FavorState},
};

#[path = "pip_touch.rs"]
pub mod touch;

const MARGIN: i32 = 16;
/// Between pictures in one corner.
const GAP: i32 = 12;
/// How much of the screen the picture takes: at first, at least, at most.
const SHARE: f64 = 0.27;
const SHARE_MIN: f64 = 0.15;
const SHARE_MAX: f64 = 0.6;
/// A press that moves less is a click.
const CLICK_SLOP: f64 = 6.0;
const DOUBLE_CLICK_MS: u32 = 350;
/// The buttons stay this long after a tap.
const AFTER_TAP: Duration = Duration::from_secs(3);
/// How far ahead a throw reaches, in seconds.
const THROW: f64 = 0.16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PipPart {
    Back,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Corner {
    pub right: bool,
    pub bottom: bool,
}

/// What a window was before, and how its picture is now.
#[derive(Debug)]
pub struct Pip {
    place: Rectangle<i32, Logical>,
    snap: WindowSnapState,
    layer: WindowLayer,
    sticky: bool,
    /// It filled this monitor.
    fullscreen: Option<String>,
    output: String,
    corner: Corner,
    share: f64,
    /// The picture fits in here, in its own proportions.
    room: Size<i32, Logical>,
    pub shown: Spring1D,
    pub over: Option<PipPart>,
    pressed: Option<PipPart>,
    dragged: bool,
    moved: bool,
    /// For throwing it: the last place and time of the drag, and its speed (px/s).
    last: Option<(Duration, Point<f64, Logical>)>,
    speed: Point<f64, Logical>,
    clicked: Option<u32>,
    tap: u64,
    /// Under a finger (`touch`): the share of the largest size (none is the first one) and the one
    /// the person gave it.
    scale: Option<f64>,
    own_scale: Option<f64>,
    /// How far down the edge it is, 0..1; behind the edge, with a strip to be seen.
    down: f64,
    hidden: bool,
    /// Pressed and not yet moved; whether soon after another press.
    tapped: Option<bool>,
    pinch: Option<touch::Pinch>,
    /// The circle that closes it: there, with the picture in it, and where.
    pub circle: Spring1D,
    pub near: Spring1D,
    pub circle_at: Point<f64, Logical>,
    held: bool,
    leaving: bool,
    /// The face of the person over a recording: it has no buttons, stands where it is put and a
    /// tap changes its shape.
    pub selfie: Option<Selfie>,
    pub ids: Vec<Id>,
}

/// The window of the camera over a recording (`ScreenCaptureCameraTransformationViewModel` of
/// Android 17).
pub const SELFIE_APP: &str = "favor-selfie";

#[derive(Debug)]
pub struct Selfie {
    /// 1 is a circle, 0 a square with round corners.
    pub round: Spring1D,
    /// Its middle, from the corner of the monitor; at first it is in a corner.
    at: Option<Point<f64, Logical>>,
}

/// Its first size, of the largest.
const SELFIE_FIRST: f64 = 0.28;

impl Selfie {
    /// Radius of its corners, of its width.
    pub fn corner(&self) -> f64 {
        const SQUARE: f64 = 0.22;
        SQUARE + (0.5 - SQUARE) * self.round.value().clamp(0.0, 1.0)
    }
}

impl Pip {
    pub fn size_of(&self, window: Size<i32, Logical>) -> Size<i32, Logical> {
        fit(window, self.room)
    }
}

fn fit(window: Size<i32, Logical>, room: Size<i32, Logical>) -> Size<i32, Logical> {
    let (w, h) = (f64::from(window.w.max(1)), f64::from(window.h.max(1)));
    let k = (f64::from(room.w) / w).min(f64::from(room.h) / h).min(1.0);
    Size::from(((w * k).round().max(1.0) as i32, (h * k).round().max(1.0) as i32))
}

fn room(area: Rectangle<i32, Logical>, share: f64) -> Size<i32, Logical> {
    Size::from((
        (f64::from(area.size.w) * share).round() as i32,
        (f64::from(area.size.h) * (share * 1.25).min(0.7)).round() as i32,
    ))
}

/// The buttons, within a picture of this size.
pub fn buttons(size: Size<f64, Logical>) -> [(PipPart, Rectangle<f64, Logical>); 2] {
    let back = (size.w * 0.3).min(size.h * 0.42).clamp(24.0, 56.0);
    let close = (size.w * 0.2).min(size.h * 0.24).clamp(20.0, 34.0);
    let inset = (close * 0.26).round();
    [
        (PipPart::Close, Rectangle::new((size.w - close - inset, inset).into(), (close, close).into())),
        (PipPart::Back, Rectangle::new(((size.w - back) / 2.0, (size.h - back) / 2.0).into(), (back, back).into())),
    ]
}

fn part_at(size: Size<i32, Logical>, at: Point<f64, Logical>, slack: f64) -> Option<PipPart> {
    buttons(size.to_f64())
        .into_iter()
        .find(|(_, r)| {
            let c = r.loc + Point::from((r.size.w / 2.0, r.size.h / 2.0));
            (at.x - c.x).hypot(at.y - c.y) <= r.size.w / 2.0 + slack
        })
        .map(|(p, _)| p)
}

/// The corner nearest to where a picture thrown from `at` with `speed` comes to rest.
fn corner_for(area: Rectangle<i32, Logical>, center: Point<f64, Logical>, speed: Point<f64, Logical>) -> Corner {
    let to = Point::<f64, Logical>::from((center.x + speed.x * THROW, center.y + speed.y * THROW));
    Corner {
        right: to.x >= f64::from(area.loc.x) + f64::from(area.size.w) / 2.0,
        bottom: to.y >= f64::from(area.loc.y) + f64::from(area.size.h) / 2.0,
    }
}

fn place_in(area: Rectangle<i32, Logical>, corner: Corner, size: Size<i32, Logical>, before: i32) -> Point<i32, Logical> {
    let x = if corner.right { area.loc.x + area.size.w - size.w - MARGIN } else { area.loc.x + MARGIN };
    let y = if corner.bottom { area.loc.y + area.size.h - size.h - MARGIN - before } else { area.loc.y + MARGIN + before };
    Point::from((x, y.max(area.loc.y)))
}

/// A browser's own picture in picture window: Wayland has no way for it to ask for its place.
pub(crate) fn is_program_picture(title: &str) -> bool {
    let t = title.to_lowercase().replace(['-', '‑', '\u{a0}'], " ");
    matches!(
        t.trim(),
        "picture in picture" | "картинка в картинке" | "зображення в зображенні" | "картинка в картинці" | "bild im bild"
    )
}

pub enum PipInput {
    Enter(Point<f64, Logical>),
    Motion(Point<f64, Logical>),
    Leave,
    Press { button: u32, time: u32 },
    Release { button: u32 },
    Wheel(f64),
    TouchDown(Point<f64, Logical>, u32),
    TouchUp,
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub fn wm_is_pip(&self, id: u64) -> bool {
        self.wm.window_by_id(id).is_some_and(|w| w.pip.is_some())
    }

    /// A dialog goes nowhere without its window, and a window waiting for its dialog is needed.
    pub fn wm_pip_allowed(&self, id: u64) -> bool {
        !self.is_installer_mode()
            && self.wm.window_by_id(id).is_some_and(|w| w.placed && !w.minimized && !w.is_modal && w.window.alive())
            && self.wm.owner_of(id).is_none()
            && !self.wm.owned_by(id).into_iter().any(|d| self.wm.window_by_id(d).is_some_and(|w| !w.minimized))
    }

    /// The window in use becomes a picture; with one already there, it comes back.
    pub fn wm_toggle_pip(&mut self) {
        let shown = self.wm.windows.iter().rev().find(|w| w.pip.is_some() && !w.minimized).map(|w| w.id);
        match shown {
            Some(id) => {
                let _ = self.wm_focus_window(id);
            }
            None => {
                if let Some(id) = self.wm.active_window_id {
                    self.wm_make_pip(id);
                }
            }
        }
    }

    pub fn wm_make_pip(&mut self, id: u64) {
        if self.pinned.window() == Some(id) || self.wm_is_pip(id) || !self.wm_pip_allowed(id) || self.is_session_locked() {
            return;
        }
        self.tablet_split_without(id);
        self.wm.sync_locations_from_space(&self.space);
        let Some(entry) = self.wm.window_by_id(id) else { return };
        let (vis, frame) = (self.wm_window_transform(entry), entry.frame_rect());
        let Some(output) = self.output_of_rect(frame) else { return };
        let fullscreen = self.wm_fullscreen_output(id).map(|o| o.name());
        self.wm_set_fullscreen_on(id, None);
        let area = self.work_area_for_output(&output);
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        let by_finger = self.tablet_mode.is_on();
        let Some(entry) = self.wm.window_by_id_mut(id) else { return };
        let selfie = entry.window.app_id_and_title().0 == SELFIE_APP;
        // It grows where it stands, as every new window.
        let animate = animate && !selfie;
        entry.skip_taskbar |= selfie;
        let (layer, sticky) = (entry.layer, entry.sticky);
        let bar = entry.window.is_ssd().then_some(true);
        entry.pip = Some(Box::new(Pip {
            place: frame,
            snap: entry.snap_state,
            layer,
            sticky,
            fullscreen,
            output: output.name(),
            corner: Corner { right: true, bottom: true },
            share: SHARE,
            room: room(area, SHARE),
            shown: Spring1D::settled(0.0, SpringParams::ui()),
            over: None,
            pressed: None,
            dragged: false,
            moved: false,
            last: None,
            speed: Point::default(),
            clicked: None,
            tap: 0,
            scale: selfie.then_some(SELFIE_FIRST),
            own_scale: None,
            down: 1.0,
            hidden: false,
            tapped: None,
            pinch: None,
            circle: Spring1D::settled(0.0, SpringParams::ui()),
            near: Spring1D::settled(0.0, SpringParams::ui()),
            circle_at: Point::default(),
            held: false,
            leaving: false,
            selfie: selfie.then(|| Selfie { round: Spring1D::settled(1.0, SpringParams::ui()), at: None }),
            ids: (0..8).map(|_| Id::new()).collect(),
        }));
        entry.snap_state = WindowSnapState::Floating;
        // The title bar fades away with the last picture of the window as it was.
        let content = Size::from((frame.size.w, (frame.size.h - if bar.is_some() { crate::decorations::HEADER_BAR_HEIGHT } else { 0 }).max(1)));
        let size = fit(content, if by_finger { touch::room(area.size, content, None) } else { room(area, SHARE) });
        if animate && frame.size.w > 0 {
            let target = Rectangle::new(place_in(area, Corner { right: true, bottom: true }, size, 0), size);
            start_geometry_animation(entry, now, vis, target, 1.0, if bar.is_some() { frame.size } else { size });
        } else {
            entry.anim = None;
        }
        entry.set_bar(bar);
        self.wm_set_layer(id, WindowLayer::Above);
        self.wm_set_sticky(id, true);
        self.wm_settle_pips(animate);
        if self.wm.active_window_id == Some(id) {
            self.wm_focus_top_on_active_workspace();
        }
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// The window returns to where and what it was.
    pub fn wm_pip_return(&mut self, id: u64) {
        self.wm.sync_locations_from_space(&self.space);
        let Some(entry) = self.wm.window_by_id(id).filter(|w| w.pip.as_ref().is_some_and(|p| p.selfie.is_none())) else { return };
        let (vis, small) = (self.wm_window_transform(entry), entry.frame_rect().size);
        let window = entry.window.clone();
        let minimized = entry.minimized;
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled() && !minimized;
        let bar = (window.wants_ssd() && !self.tablet_mode.holds(id)).then_some(false);
        let Some(entry) = self.wm.window_by_id_mut(id) else { return };
        let Some(pip) = entry.pip.take() else { return };
        entry.snap_state = pip.snap;
        entry.location = pip.place.loc;
        if self.space.element_location(&window).is_some() {
            self.space.map_element(window.clone(), pip.place.loc, false);
        }
        self.wm_set_layer(id, pip.layer);
        self.wm_set_sticky(id, pip.sticky);

        let full = pip
            .fullscreen
            .as_ref()
            .and_then(|n| self.space.outputs().find(|o| o.name() == *n))
            .and_then(|o| Some((o.clone(), self.space.output_geometry(o)?)));
        let content = window.0.geometry().size;
        let own = Size::from((content.w, content.h + if full.is_none() { crate::tablet_mode::bar_height_after(&window, bar) } else { 0 }));
        let (target, layout) = match (&full, self.wm_layout_rect(&window)) {
            (Some((_, geo)), _) => (*geo, true),
            (None, Some(rect)) => (rect, true),
            (None, None) => {
                let area = self.output_of_rect(pip.place).map_or(pip.place, |o| self.work_area_for_output(&o));
                (Rectangle::new(super::clamp_window_to_work_area(pip.place.loc, own, area), own), false)
            }
        };
        // Its place may have changed meanwhile (another monitor, a panel).
        if layout && target.size != own {
            let client = Size::from((target.size.w, (target.size.h - (own.h - content.h)).max(1)));
            crate::shell::x11::request_size(&window, client);
            #[allow(irrefutable_let_patterns)]
            if let Some(tl) = window.0.toplevel() {
                tl.with_pending_state(|s| s.size = Some(client));
                if tl.is_initial_configure_sent() {
                    tl.send_pending_configure();
                }
            }
        }
        if let Some((output, _)) = &full {
            self.wm_set_fullscreen_on(id, Some(output));
        }
        let bar = bar.filter(|_| full.is_none());
        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.location = target.loc;
            if animate {
                let round = if entry.snap_state == WindowSnapState::Maximized || full.is_some() { 0.0 } else { 1.0 };
                start_geometry_animation(entry, now, vis, target, round, if bar.is_some() { small } else { target.size });
            } else {
                entry.anim = None;
            }
            entry.set_bar(bar);
        }
        if self.space.element_location(&window).is_some() {
            self.space.map_element(window.clone(), target.loc, false);
        }
        self.wm.raise_in_stack(id);
        self.sync_space_stack_order();
        self.wm_settle_pips(self.wm.animations_enabled());
        self.sync_x11_windows();
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// The program left its fullscreen while it is a picture: only the way back changes.
    pub(super) fn wm_pip_unfullscreen(&mut self, id: u64) -> Option<(Rectangle<i32, Logical>, bool)> {
        let entry = self.wm.window_by_id_mut(id)?;
        let saved = entry.saved_fullscreen_geo.take();
        let pip = entry.pip.as_mut()?;
        pip.fullscreen = None;
        pip.place = saved.unwrap_or(pip.place);
        let (snap, place) = (pip.snap, pip.place);
        let output = self.output_of_rect(place)?;
        let zone = match snap {
            WindowSnapState::Floating => return Some((place, false)),
            WindowSnapState::Maximized => super::SnapZone::Maximize,
            WindowSnapState::Snapped(z) => z,
        };
        Some((super::snap_rect(zone, self.work_area_for_output(&output)), true))
    }

    /// Every picture to its corner: after a move, a new size, a change of monitors or panels.
    pub fn wm_settle_pips(&mut self, animate: bool) {
        let ids: Vec<u64> = self.wm.windows.iter().filter(|w| w.pip.is_some() && w.window.alive()).map(|w| w.id).collect();
        if ids.is_empty() {
            return;
        }
        let now: Duration = self.clock.now().into();
        let mut taken: Vec<(String, Corner, i32)> = Vec::new();
        let by_finger = self.tablet_mode.is_on();
        let mut standing: Vec<(String, Rectangle<i32, Logical>)> = Vec::new();
        let mut ids = ids;
        ids.sort_unstable();
        let mut changed = false;
        for id in ids {
            let Some(entry) = self.wm.window_by_id(id) else { continue };
            let vis = self.wm_window_transform(entry);
            let old = entry.frame_rect();
            let Some(pip) = entry.pip.as_ref() else { continue };
            let output = self.space.outputs().find(|o| o.name() == pip.output).or_else(|| self.space.outputs().next()).cloned();
            let Some(output) = output else { continue };
            let area = self.work_area_for_output(&output);
            let (corner, share, dragged) = (pip.corner, pip.share, pip.dragged || pip.held || pip.leaving);
            let (scale, down, hidden) = (pip.scale, pip.down, pip.hidden);
            let own_place = pip.selfie.as_ref().and_then(|s| s.at);
            let content = SpaceElement::geometry(&entry.window).size;
            // The title bar is on its way out: the picture is without it.
            let bar = if entry.bare_after_snapshot == Some(true) && entry.window.is_ssd() { crate::decorations::HEADER_BAR_HEIGHT } else { 0 };
            let content = Size::from((content.w, (content.h - bar).max(1)));
            let room = if by_finger { touch::room(area.size, content, scale) } else { room(area, share) };
            let size = fit(content, room);
            let before = taken.iter().filter(|(o, c, _)| *o == output.name() && *c == corner).map(|(_, _, h)| h + GAP).sum();
            taken.push((output.name(), corner, size.h));
            let target = if let Some(at) = own_place {
                let screen = self.space.output_geometry(&output).unwrap_or(area).loc.to_f64();
                let (lo, hi) = (area.loc.to_f64(), (area.loc + area.size).to_f64());
                let c = ((screen.x + at.x).clamp(lo.x, hi.x), (screen.y + at.y).clamp(lo.y, hi.y));
                Rectangle::new(((c.0 - f64::from(size.w) / 2.0).round() as i32, (c.1 - f64::from(size.h) / 2.0).round() as i32).into(), size)
            } else if by_finger {
                let screen = self.space.output_geometry(&output).unwrap_or(area);
                let area = self.pip_area(&output);
                let mut to = Rectangle::new(touch::place(area, screen, corner.right, down, hidden, size), size);
                // Over the one that stands there already, or under it.
                for (_, r) in standing.iter().filter(|(o, _)| *o == output.name()) {
                    if to.overlaps(*r) {
                        let up = r.loc.y - GAP - size.h;
                        to.loc.y = if up >= area.loc.y { up } else { r.loc.y + r.size.h + GAP };
                    }
                }
                standing.push((output.name(), to));
                to
            } else {
                Rectangle::new(place_in(area, corner, size, before), size)
            };
            let window = entry.window.clone();
            let shown = !entry.minimized;
            let Some(entry) = self.wm.window_by_id_mut(id) else { continue };
            if let Some(pip) = entry.pip.as_mut().filter(|_| !dragged) {
                pip.room = room;
                pip.output = output.name();
            }
            if dragged {
                continue;
            }
            entry.location = target.loc;
            if old != target {
                changed = true;
                if animate && shown && old.size.w > 0 {
                    // Under way already, with its title bar fading: that goes on, to the new place.
                    let fading = entry.needs_snapshot || entry.anim.as_ref().is_some_and(|a| !a.has_new_buffer());
                    match entry.anim.as_mut() {
                        Some(anim) if fading => {
                            anim.redirect(target);
                        }
                        _ => {
                            start_geometry_animation(entry, now, vis, target, 1.0, target.size);
                            entry.needs_snapshot = false;
                        }
                    }
                } else {
                    entry.anim = None;
                }
                self.mark_dirty();
            }
            if self.space.element_location(&window).is_some_and(|l| l != target.loc) {
                self.space.map_element(window, target.loc, false);
                changed = true;
            }
        }
        if changed {
            self.sync_space_stack_order();
        }
    }

    /// To the picture's corner of another monitor.
    pub(super) fn wm_pip_to_output(&mut self, id: u64, output: String) {
        if let Some(pip) = self.wm.window_by_id_mut(id).and_then(|w| w.pip.as_mut()) {
            pip.output = output;
        }
        let animate = self.wm.animations_enabled();
        self.wm_settle_pips(animate);
    }

    /// Moves the picture with the pointer or finger. False when `window` is an ordinary one.
    pub(crate) fn pip_drag(&mut self, window: &WindowElement, initial: Point<i32, Logical>, delta: Point<f64, Logical>, at: Point<f64, Logical>) -> bool {
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        let Some(entry) = self.wm.window_by_id_mut(window.id()) else { return false };
        let Some(pip) = entry.pip.as_mut() else { return false };
        if !pip.moved && delta.x.hypot(delta.y) < CLICK_SLOP {
            return true;
        }
        pip.moved = true;
        pip.dragged = true;
        pip.shown.set_target(0.0, animate);
        if let Some((then, was)) = pip.last {
            let dt = now.saturating_sub(then).as_secs_f64();
            if dt > 0.001 {
                let k = (dt / 0.05).min(1.0);
                let v = Point::<f64, Logical>::from(((at.x - was.x) / dt, (at.y - was.y) / dt));
                pip.speed = Point::from((pip.speed.x + (v.x - pip.speed.x) * k, pip.speed.y + (v.y - pip.speed.y) * k));
                pip.last = Some((now, at));
            }
        } else {
            pip.last = Some((now, at));
        }
        let loc = (initial.to_f64() + delta).to_i32_round();
        pip.tapped = None;
        if self.tablet_mode.is_on() && self.pip_near_circle(window.id(), at, loc) {
            return true;
        }
        let Some(entry) = self.wm.window_by_id_mut(window.id()) else { return true };
        entry.location = loc;
        if let Some(anim) = entry.anim.as_mut() {
            anim.update_drag_target_loc(loc);
        }
        self.space.map_element(window.clone(), loc, false);
        self.sync_space_stack_order();
        self.mark_dirty();
        true
    }

    /// Lets it go: to the nearest corner, or further where it was thrown. A press without a move
    /// shows the buttons (a finger). False when `window` is an ordinary one.
    pub(crate) fn pip_drop(&mut self, window: &WindowElement, at: Point<f64, Logical>) -> bool {
        let now: Duration = self.clock.now().into();
        let id = window.id();
        let Some(entry) = self.wm.window_by_id(id).filter(|w| w.pip.is_some()) else { return false };
        let rect = entry.frame_rect().to_f64();
        let output = self.space.output_under(at).next().cloned();
        let area = output.as_ref().map(|o| self.work_area_for_output(o));
        let animate = self.wm.animations_enabled();
        let Some(pip) = self.wm.window_by_id_mut(id).and_then(|w| w.pip.as_mut()) else { return true };
        let moved = std::mem::take(&mut pip.moved);
        pip.dragged = false;
        let last = pip.last.take();
        let speed = std::mem::take(&mut pip.speed);
        if moved {
            // Held still before it was let go: not a throw.
            let speed = if last.is_some_and(|(t, _)| now.saturating_sub(t) < Duration::from_millis(80)) { speed } else { Point::default() };
            if self.tablet_mode.is_on() {
                self.pip_let_go(id, at, speed);
                self.schedule_pointer_focus_refresh();
                self.mark_dirty();
                return true;
            }
            if let (Some(o), Some(area)) = (output, area) {
                pip.output = o.name();
                let center = rect.loc + Point::from((rect.size.w / 2.0, rect.size.h / 2.0));
                if pip.selfie.is_some() {
                    let screen = self.space.output_geometry(&o).map(|g| g.loc.to_f64()).unwrap_or_default();
                    self.selfie_stands(id, center - screen);
                    self.schedule_pointer_focus_refresh();
                    return true;
                }
                pip.corner = corner_for(area, center, speed);
            }
            self.wm_settle_pips(animate);
        } else if self.tablet_mode.is_on() {
            self.pip_tapped(id, false);
        } else {
            self.selfie_tapped(id);
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        true
    }

    /// Its middle, from the corner of its monitor.
    pub(super) fn selfie_stands(&mut self, id: u64, at: Point<f64, Logical>) {
        if let Some(s) = self.wm.window_by_id_mut(id).and_then(|w| w.pip.as_mut()).and_then(|p| p.selfie.as_mut()) {
            s.at = Some(at);
        }
        let animate = self.wm.animations_enabled();
        self.wm_settle_pips(animate);
        self.mark_dirty();
    }

    /// A tap changes its shape. False when it is another picture.
    pub(super) fn selfie_tapped(&mut self, id: u64) -> bool {
        let animate = self.wm.animations_enabled();
        let Some(s) = self.wm.window_by_id_mut(id).and_then(|w| w.pip.as_mut()).and_then(|p| p.selfie.as_mut()) else { return false };
        s.round.set_target(1.0 - s.round.target().round(), animate);
        self.feel(crate::feel::Feel::Point);
        self.mark_dirty();
        true
    }

    fn pip_show(&mut self, id: u64, on: bool) {
        let animate = self.wm.animations_enabled();
        if let Some(pip) = self.wm.window_by_id_mut(id).and_then(|w| w.pip.as_mut()).filter(|p| p.selfie.is_none()) {
            pip.shown.set_target(if on { 1.0 } else { 0.0 }, animate);
            if !on {
                pip.over = None;
                pip.pressed = None;
            }
            self.mark_dirty();
        }
    }

    /// The pointer or a finger on the picture; its program gets none of it. False when `window` is
    /// an ordinary one.
    pub(crate) fn pip_input(&mut self, window: &WindowElement, input: PipInput) -> bool {
        const LEFT: u32 = 0x110;
        const RIGHT: u32 = 0x111;
        let id = window.id();
        let by_finger = self.tablet_mode.is_on();
        let Some(entry) = self.wm.window_by_id_mut(id) else { return false };
        let size = entry.frame_rect().size;
        let Some(pip) = entry.pip.as_mut() else { return false };
        let selfie = pip.selfie.is_some();
        if selfie {
            // Two taps are two taps.
            pip.clicked = None;
        }
        let part_at = |size, at, slack| part_at(size, at, slack).filter(|_| !selfie);
        match input {
            PipInput::Enter(at) | PipInput::Motion(at) => {
                let over = part_at(size, at, 2.0);
                let hidden = pip.shown.target() < 0.5;
                if pip.hidden {
                    // Behind the edge it has no buttons.
                } else if !selfie && (hidden || over != pip.over) {
                    pip.over = over;
                    self.pip_show(id, true);
                }
                self.cursor_status = CursorImageStatus::Named(if over.is_some() { CursorIcon::Pointer } else { CursorIcon::Grab });
            }
            PipInput::Leave => {
                if !pip.dragged {
                    self.pip_show(id, false);
                }
                self.cursor_status = CursorImageStatus::default_named();
            }
            PipInput::Press { button: LEFT, time } => {
                pip.pressed = pip.over;
                if pip.pressed.is_none() {
                    let twice = pip.clicked.take().is_some_and(|t| time.wrapping_sub(t) <= DOUBLE_CLICK_MS);
                    if by_finger {
                        pip.tapped = Some(twice);
                        pip.clicked = (!twice).then_some(time);
                        pip.tap += 1;
                        let window = window.clone();
                        self.handle.insert_idle(move |s| s.pip_grab(window));
                    } else if twice {
                        self.pip_come_back(id);
                    } else {
                        pip.clicked = Some(time);
                        let window = window.clone();
                        self.handle.insert_idle(move |s| s.pip_grab(window));
                    }
                }
                self.mark_dirty();
            }
            PipInput::Release { button: LEFT } => {
                let pressed = pip.pressed.take();
                let hit = pressed.filter(|p| Some(*p) == pip.over);
                self.pip_press(id, hit);
            }
            PipInput::Press { button: RIGHT, .. } if !selfie => {
                self.handle.insert_idle(move |s| {
                    let at = s.pointer.current_location();
                    s.open_window_menu(id, Some(at));
                });
            }
            PipInput::Press { .. } | PipInput::Release { .. } => {}
            PipInput::Wheel(steps) => {
                if by_finger {
                    let to = (pip.scale.unwrap_or(0.6) * 1.1_f64.powf(steps)).clamp(0.5, 1.0);
                    (pip.scale, pip.own_scale) = (Some(to), Some(to));
                    let animate = self.wm.animations_enabled();
                    self.wm_settle_pips(animate);
                    self.schedule_pointer_focus_refresh();
                    return true;
                }
                let share = (pip.share * 1.1_f64.powf(steps)).clamp(SHARE_MIN, SHARE_MAX);
                if (share - pip.share).abs() > 1e-4 {
                    pip.share = share;
                    let animate = self.wm.animations_enabled();
                    self.wm_settle_pips(animate);
                    self.schedule_pointer_focus_refresh();
                }
            }
            PipInput::TouchDown(at, time) => {
                // Only a button the person sees is a button.
                pip.pressed = part_at(size, at, 8.0).filter(|_| pip.shown.value() > 0.5);
                pip.over = pip.pressed;
                if pip.pressed.is_none() && by_finger {
                    let twice = pip.clicked.take().is_some_and(|t| time.wrapping_sub(t) <= DOUBLE_CLICK_MS);
                    pip.tapped = Some(twice);
                    pip.clicked = (!twice).then_some(time);
                    pip.tap += 1;
                    let window = window.clone();
                    self.handle.insert_idle(move |s| s.pip_grab_touch(window));
                } else if pip.pressed.is_none() {
                    if pip.clicked.take().is_some_and(|t| time.wrapping_sub(t) <= DOUBLE_CLICK_MS) {
                        self.pip_come_back(id);
                        return true;
                    }
                    pip.clicked = Some(time);
                    pip.tap += 1;
                    let tap = pip.tap;
                    let on = pip.shown.target() < 0.5;
                    self.pip_show(id, on);
                    if on {
                        self.pip_hide_later(id, tap);
                    }
                    let window = window.clone();
                    self.handle.insert_idle(move |s| s.pip_grab_touch(window));
                }
                self.mark_dirty();
            }
            PipInput::TouchUp => {
                let pressed = pip.pressed.take();
                pip.over = None;
                if by_finger && pressed.is_none() && !pip.moved {
                    self.pip_tapped(id, true);
                    return true;
                }
                self.pip_press(id, pressed);
            }
        }
        true
    }

    fn pip_press(&mut self, id: u64, part: Option<PipPart>) {
        match part {
            Some(PipPart::Back) => self.pip_come_back(id),
            Some(PipPart::Close) => {
                self.handle.insert_idle(move |s| {
                    let _ = s.wm_close_window(id);
                });
            }
            None => {}
        }
        self.mark_dirty();
    }

    /// Back to its place and in use.
    fn pip_come_back(&mut self, id: u64) {
        self.handle.insert_idle(move |s| {
            let _ = s.wm_focus_window(id);
        });
    }

    fn pip_hide_later(&mut self, id: u64, tap: u64) {
        let _ = self.handle.insert_source(Timer::from_duration(if self.tablet_mode.is_on() { touch::MENU } else { AFTER_TAP }), move |_, _, s| {
            let same = s.wm.window_by_id(id).and_then(|w| w.pip.as_ref()).is_some_and(|p| p.tap == tap && p.over.is_none());
            if same {
                s.pip_show(id, false);
            }
            TimeoutAction::Drop
        });
    }

    fn pip_grab(&mut self, window: WindowElement) {
        let pointer = self.pointer.clone();
        let Some(start_data) = pointer.grab_start_data() else { return };
        let Some(initial_window_location) = self.wm.window_by_id(window.id()).map(|w| w.location) else { return };
        self.wm.cursor_override = Some(CursorIcon::Grabbing);
        let grab = PointerMoveSurfaceGrab { start_data, window, initial_window_location, pending_unsnap: false };
        pointer.set_grab(self, grab, SERIAL_COUNTER.next_serial(), Focus::Clear);
        self.mark_dirty();
    }

    fn pip_grab_touch(&mut self, window: WindowElement) {
        let Some(touch) = self.seat.get_touch() else { return };
        let Some(start_data) = touch.grab_start_data() else { return };
        let Some(initial_window_location) = self.wm.window_by_id(window.id()).map(|w| w.location) else { return };
        let last_location = start_data.location;
        let grab = TouchMoveSurfaceGrab { start_data, window, initial_window_location, pending_unsnap: false, last_location, second: None };
        touch.set_grab(self, grab, SERIAL_COUNTER.next_serial());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_keeps_its_proportions_and_stays_on_the_screen() {
        let area = Rectangle::new((0, 34).into(), (1920, 1000).into());
        for size in [(1920, 1080), (400, 900), (300, 100)] {
            let s = fit(size.into(), room(area, SHARE));
            assert!((f64::from(s.w) / f64::from(s.h) - f64::from(size.0) / f64::from(size.1)).abs() < 0.03, "{s:?}");
            for (right, bottom) in [(false, false), (true, false), (false, true), (true, true)] {
                let at = place_in(area, Corner { right, bottom }, s, 0);
                assert!(area.contains_rect(Rectangle::new(at, s)), "{at:?} {s:?}");
            }
        }
        // A small window is not blown up.
        assert_eq!(fit((200, 100).into(), room(area, SHARE)), Size::from((200, 100)));
    }

    #[test]
    fn a_throw_reaches_the_other_corner() {
        let area = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let still = corner_for(area, (1600.0, 900.0).into(), Point::default());
        assert_eq!(still, Corner { right: true, bottom: true });
        let thrown = corner_for(area, (1600.0, 900.0).into(), (-6000.0, 0.0).into());
        assert_eq!(thrown, Corner { right: false, bottom: true });
    }

    #[test]
    fn the_buttons_do_not_overlap() {
        for (w, h) in [(288.0, 162.0), (520.0, 292.0), (120.0, 260.0)] {
            let [(_, close), (_, back)] = buttons((w, h).into());
            assert!(!close.overlaps(back), "{w}x{h}");
            assert_eq!(part_at(Size::from((w as i32, h as i32)), (w / 2.0, h / 2.0).into(), 0.0), Some(PipPart::Back));
        }
    }

    #[test]
    fn pictures_of_browsers_are_known_by_their_titles() {
        assert!(is_program_picture("Picture-in-Picture") && is_program_picture("Картинка в картинке"));
        assert!(!is_program_picture("How to use picture in picture - YouTube"));
    }
}
