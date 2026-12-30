//! Navigation gestures of tablet mode at work: the windows, the arrow of "back" and the panels
//! follow the finger, or the mouse that stands in for it (`nav_gestures` tells what is meant).
//!
//! The windows stand in a row, the latest first. Two numbers say where each of them is: how high
//! the row is lifted and which window is in the middle. The finger moves them, and when it is
//! lifted springs take over with its speed, so a row on its way can be caught at any moment.

use std::time::Duration;

use smithay::{
    backend::{input::TouchSlot, renderer::element::Id},
    output::Output,
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::protocol::wl_pointer::ButtonState,
    },
    utils::{IsAlive, Logical, Point, Rectangle, Size, SERIAL_COUNTER as SCOUNTER},
    wayland::seat::WaylandFocus,
};

use crate::feel::Feel;
use crate::{
    back_arrow::{Arrow, ArrowSample, Leave},
    anim::{smoothstep, Spring1D, SpringParams, WindowAnim, WindowVisualTransform},
    builtin_shell::ShellLayerId,
    focus::PointerFocusTarget,
    gestures::OverviewStage,
    home_flight::Flight,
    nav_gestures::{
        gate_scale, is_small, lift_after_dock, BackState, End, NavGesture, Step, Target, Zone, BACK_INSET, BACK_STRETCH, BOTTOM_INSET, DOCK_FROM, FLING,
        SHADE_TRIGGER,
    },
    state::{Backend, FavorState},
    tour::TourStep,
};

const GAP: f64 = 24.0;
const BTN_LEFT: u32 = 0x110;
/// `KEY_BACK`: "back" for Android, browsers, GTK and Qt programs alike.
const KEY_BACK: u32 = 158;
/// Over a fullscreen program the first gesture only shows that the edges work, for this long.
const ARMED: Duration = Duration::from_secs(3);
/// A touchpad is smaller than the screen: its way counts for more.
const PAD_GAIN: f64 = 2.0;
/// The dock over a program goes away when nobody has touched it for this long (Android:
/// `NO_TOUCH_TIMEOUT_TO_STASH_MS`).
const DOCK_STAYS: Duration = Duration::from_secs(5);
/// The row of cards goes on for this long at the speed of the finger, ms.
const CARDS_THROW: f64 = 220.0;
/// Until it is clear which way the fingers go.
const PAD_SLOP: f64 = 5.0;

/// Three or four fingers on a touchpad, before and after it is clear what they mean.
#[derive(Debug)]
struct Pad {
    fingers: u32,
    /// Way of the fingers, and where on the screen the gesture they stand for began.
    way: (f64, f64),
    from: Option<Point<f64, Logical>>,
}

/// Springs of values from 0 to 1.
const fn unit(stiffness: f64) -> SpringParams {
    // Critically damped: 2 * sqrt(stiffness), for the two values used here.
    let damping = if stiffness > 500.0 { 50.0 } else { 34.64 };
    SpringParams { stiffness, damping, epsilon_pos: 0.0008, epsilon_vel: 0.004 }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    Finger(TouchSlot),
    Mouse,
    /// Several fingers on a touchpad.
    Pad,
}

#[derive(Debug)]
enum Phase {
    Finger,
    Settle,
    /// The window flies into its icon.
    Home(Vec<(u64, Flight)>),
    /// The overview takes the windows from where they are.
    Recents,
}

#[derive(Debug)]
struct Row {
    ids: Vec<u64>,
    current: usize,
    /// Which window is in the middle.
    pos: Spring1D,
    /// How far the finger has lifted the row, in heights of the screen.
    up: Spring1D,
    /// The neighbours of the current window are shown.
    side: Spring1D,
    /// `pos` and `up` when the finger came down.
    base: (f64, f64),
    /// Where the current window was caught in flight, and how far the row has taken it over.
    caught: Option<(Vec<(u64, WindowVisualTransform)>, Spring1D)>,
    screen: Rectangle<i32, Logical>,
    bottom: f64,
    phase: Phase,
}

impl Row {
    fn scale(&self) -> f64 {
        lift_scale(self.up.value())
    }

    /// Way from one window to the next, in pixels.
    fn pitch(&self) -> f64 {
        (f64::from(self.screen.size.w) + GAP) * self.scale()
    }

    /// Where a window of the row (or a dialog over it) is drawn; `place`: windows to the right
    /// of the middle.
    fn carry(&self, r: Rectangle<f64, Logical>, place: f64) -> Rectangle<f64, Logical> {
        let s = self.scale();
        let cx = f64::from(self.screen.loc.x) + f64::from(self.screen.size.w) / 2.0;
        // With the finger at first, then slower: the window never leaves the screen.
        let rise = 0.62 * (1.0 - (-1.21 * self.up.value()).exp()) * f64::from(self.screen.size.h);
        Rectangle::new(
            Point::from((cx + (r.loc.x - cx) * s + place * self.pitch(), self.bottom - rise - (self.bottom - r.loc.y) * s)),
            Size::from((r.size.w * s, r.size.h * s)),
        )
    }
}

/// The stop of the row nearest to `at`.
fn nearest(stops: &[f32], at: f32) -> Option<usize> {
    (0..stops.len()).min_by(|a, b| (stops[*a] - at).abs().total_cmp(&(stops[*b] - at).abs()))
}

fn lift_scale(up: f64) -> f64 {
    1.0 - 0.62 * (1.0 - (-2.2 * up.max(0.0)).exp())
}

fn mix(a: Rectangle<f64, Logical>, b: Rectangle<f64, Logical>, t: f64) -> Rectangle<f64, Logical> {
    let l = |a: f64, b: f64| a + (b - a) * t;
    Rectangle::new(
        Point::from((l(a.loc.x, b.loc.x), l(a.loc.y, b.loc.y))),
        Size::from((l(a.size.w, b.size.w).max(1.0), l(a.size.h, b.size.h).max(1.0))),
    )
}

/// What "back" would close, shown on its way out while the finger draws the arrow. Only what is
/// certain is shown: a program that gets the key decides itself.
#[derive(Debug)]
struct Preview {
    what: Closes,
    left: bool,
    /// 0: as it stands, 1: as far as it goes under the finger.
    at: Spring1D,
    /// "Back" was done: it stays so until the program has closed it (or asks a question first).
    stays: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Closes {
    /// A dialog of a program.
    Dialog(u64),
    /// Quick settings (`true`) or the notifications.
    Panel(bool),
}

/// Dots of the arrow without a graphics card.
pub const ARROW_DOTS: usize = 11;
/// A program has this long to close its dialog.
const CLOSE_TIME: Duration = Duration::from_millis(600);

/// What the renderer needs to know.
#[derive(Debug, Default)]
pub struct NavDraw {
    pub arrow: Option<(String, ArrowSample)>,
    /// The line at the bottom edge: monitor, opacity, how far it is lifted.
    pub hint: Option<(String, f32, f32)>,
    /// Windows are being carried: a fullscreen one is drawn like the others.
    pub carries: bool,
    /// The icon that flies home with its window: screen, place, how much is seen.
    pub icon: Option<(Rectangle<i32, Logical>, Rectangle<f64, Logical>, f32)>,
    pub ids: Option<(Id, Id)>,
    /// Plates under the bar and the dock over a fullscreen window.
    pub plates: Option<(Id, Id)>,
    /// The parts of the arrow where no graphics card draws it.
    pub dots: Vec<Id>,
}

/// How far below the first finger the second one may come down.
const TWO_NEAR: f64 = 60.0;

#[derive(Debug)]
struct Held {
    source: Source,
    output: String,
    gesture: NavGesture,
    /// Fullscreen, first time: it only shows that the edges work.
    arms: bool,
    /// The dock is out of sight: it comes before the window moves. How long the ways are here.
    gate: Option<f64>,
    pull: Option<Pull>,
    /// A panel at the top follows the finger: from where, over how many pixels.
    shade: Option<(f64, f64)>,
    /// Letting go here already does something, and the finger was told so.
    told: bool,
    /// Two fingers from the upper edge: the quick settings wherever they are (`dualShadeActions`).
    two: bool,
    /// It began over a pinned program.
    pinned: bool,
    /// The open programs pulled from the desktop are all there since then.
    brought: Option<u32>,
}

/// So long all there, the open programs have been seen: the finger may go away as it likes.
const BROUGHT_SEEN: u32 = 150;

/// What the finger moves instead of a window.
#[derive(Debug, Clone, Copy)]
enum Pull {
    /// All programs come up: from how far, over how many pixels.
    Apps { from: f64, way: f64 },
    /// The open programs, from the desktop.
    Recents { from: f64, way: f64 },
    /// The sheet is open: it scrolls from here, or goes down. `head`: held above its programs.
    Sheet { scroll: f64, head: bool, skip: f64 },
    /// The thumb of the bar beside the programs; `y`: where the finger took it on the monitor.
    Fast { y: f64 },
    /// The row of cards, from here.
    Cards { from: f64, skip: f64 },
}

#[derive(Debug, Default)]
pub struct TabletNav {
    held: Option<Held>,
    pad: Option<Pad>,
    row: Option<Row>,
    arrow: Option<Arrow>,
    preview: Option<Preview>,
    hint: Option<Spring1D>,
    /// Fullscreen: for how long the edges still act.
    awake: Option<Duration>,
    /// The bar and the dock over the fullscreen window.
    peek: Option<Spring1D>,
    /// The dock was pulled up over a program and stays until this time.
    dock: Option<Duration>,
    /// A timer looks after it: nothing is drawn while it only waits.
    dock_timer: bool,
    /// The programs go on scrolling, px/ms.
    glide: Option<crate::fling::Fling>,
    /// The row of cards on its way to one of them.
    cards: Option<Spring1D>,
    /// When what is open now has gone: 1: all programs, 0: the open ones.
    next: Option<i32>,
    /// The order of the row stays through several switches in a row, until the person uses a
    /// program: so one goes back and forth between the same windows.
    order: Option<(Vec<u64>, usize)>,
    last_tick: Option<Duration>,
    /// The time of the latest frame.
    frame: Duration,
    /// The press of the mouse is being given to the program after all.
    pub(crate) replay: bool,
}

impl TabletNav {
    pub fn is_active(&self) -> bool {
        self.held.is_some()
            || self.row.is_some()
            || self.arrow.is_some()
            || self.preview.is_some()
            || self.awake.is_some()
            || self.peek.is_some()
            || self.glide.is_some()
            || self.cards.is_some()
            || self.next.is_some()
            || self.hint.is_some_and(|h| !h.is_settled())
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn nav_output(&self, name: &str) -> Option<(Output, Rectangle<i32, Logical>)> {
        let o = self.space.outputs().find(|o| o.name() == name)?.clone();
        let geo = self.space.output_geometry(&o)?;
        Some((o, geo))
    }

    fn nav_available(&self) -> bool {
        self.tablet_mode.is_on()
            && self.builtin_shell.is_enabled()
            && !self.is_session_locked()
            && !self.is_installer_mode()
            && !self.builtin_shell.is_power_menu_open()
            && !self.builtin_shell.is_call_full()
            && !self.builtin_shell.is_screenshot_ui_open()
            && !self.is_calibrating_pen()
    }

    /// This finger may still become a gesture.
    pub(crate) fn nav_waits(&self, slot: TouchSlot) -> bool {
        self.tablet_nav.held.as_ref().is_some_and(|h| h.source == Source::Finger(slot) && !h.gesture.taken())
    }

    pub(crate) fn nav_held_by_finger(&self) -> bool {
        self.tablet_nav.held.as_ref().is_some_and(|h| matches!(h.source, Source::Finger(_)))
    }

    /// The press that waited to become a gesture has become something else.
    pub(crate) fn nav_forget_wait(&mut self) {
        self.tablet_nav.held.take_if(|h| !h.gesture.taken());
    }

    /// The edge at `pos`, with the monitor it belongs to.
    fn nav_zone(&self, pos: Point<f64, Logical>) -> Option<(Zone, String, Rectangle<i32, Logical>)> {
        let (output, geo) = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o).map(|g| (o, g)))
            .find(|(_, g)| g.to_f64().contains(pos))?;
        let (x, y) = (pos.x - f64::from(geo.loc.x), pos.y - f64::from(geo.loc.y));
        let (w, h) = (f64::from(geo.size.w), f64::from(geo.size.h));
        // The keyboard on the screen lies over the sheet: its keys are not the sheet's.
        let under = (!self.osk_covers(pos)).then(|| self.shell_layer_under(output, geo, pos)).flatten().map(|(l, _)| l);
        let zone = if y >= h - BOTTOM_INSET {
            Zone::Bottom
        } else if y < BOTTOM_INSET {
            Zone::Top
        } else if under == Some(ShellLayerId::Dock) && self.dock_at_bottom() {
            Zone::Dock
        } else if self.nav_overview_zone() == Some(Zone::Sheet)
            && !self.osk_covers(pos)
            && self.builtin_shell.overview().is_some_and(|o| o.on_fast_thumb(x as f32, y as f32))
        {
            // As `setSystemGestureExclusionRects`: the thumb goes before "back".
            Zone::Sheet
        } else if (x < BACK_INSET || x >= w - BACK_INSET) && !self.edge_belongs_to_program(pos) {
            if x < BACK_INSET {
                Zone::Left
            } else {
                Zone::Right
            }
        } else if under == Some(ShellLayerId::Banner) && !self.builtin_shell.banner_guts_open() {
            Zone::Banner
        } else if self.shade_rolls_up(under) {
            Zone::Shade
        } else if under == Some(ShellLayerId::Overview) {
            return self.nav_overview_zone().map(|z| (z, output.name(), geo));
        } else if !self.builtin_shell.is_overview_open()
            && self.surface_under(pos).is_none_or(|(t, _)| t == PointerFocusTarget::ShellLayer(ShellLayerId::Desktop))
        {
            Zone::Desktop
        } else {
            return None;
        };
        // Only "back" and the way out of a pinned program.
        if self.pinned.is_on() && !matches!(zone, Zone::Left | Zone::Right | Zone::Bottom) {
            return None;
        }
        Some((zone, output.name(), geo))
    }

    /// The finger lies on the open shade and its list has come to its end: upwards it closes, as on
    /// Android.
    fn shade_rolls_up(&self, under: Option<ShellLayerId>) -> bool {
        let shell = &self.builtin_shell;
        match under {
            Some(ShellLayerId::ControlCenter) => shell.control_center().is_some_and(|c| c.is_at_end()),
            Some(ShellLayerId::CalendarPopover) => shell.calendar().is_some_and(|c| c.is_at_end()),
            _ => false,
        }
    }

    /// On the glass of a dock with more icons than fit; below it the strip of the windows goes on.
    fn is_on_long_dock(&self, pos: Point<f64, Logical>) -> bool {
        if !self.dock_overfull() || !self.dock_at_bottom() || self.osk_covers(pos) {
            return false;
        }
        let over = self.space.outputs().find_map(|o| {
            let geo = self.space.output_geometry(o).filter(|g| g.to_f64().contains(pos))?;
            let (layer, _) = self.shell_layer_under(o, geo, pos)?;
            Some((layer, pos.y - f64::from(geo.loc.y)))
        });
        let glass = self.builtin_shell.dock().map(|d| d.glass_rect());
        matches!((over, glass), (Some((ShellLayerId::Dock, y)), Some(g)) if y < f64::from(g.y + g.h))
    }

    /// What a finger does on the open overview; none while something is carried or typed there.
    fn nav_overview_zone(&self) -> Option<Zone> {
        let shell = &self.builtin_shell;
        let ov = shell.overview().filter(|_| shell.is_overview_open() && !shell.is_overview_dragging())?;
        if ov.is_sheet() {
            ov.grid_is_free().then_some(Zone::Sheet)
        } else {
            (ov.is_row() && ov.mode() == 0).then_some(Zone::Cards)
        }
    }

    /// A slider or a drawer of the program lies at the edge, and it said so.
    fn edge_belongs_to_program(&self, pos: Point<f64, Logical>) -> bool {
        !self.builtin_shell.is_overview_visible()
            && self.surface_under(pos).is_some_and(|(target, origin)| {
                target.wl_surface().is_some_and(|s| crate::protocols::gesture_exclusion::is_excluded(&s, pos - origin))
            })
    }

    fn dock_at_bottom(&self) -> bool {
        self.wm.settings.dock.position == favor_config::DockPosition::Bottom
    }

    fn nav_begin(&mut self, source: Source, pos: Point<f64, Logical>, time: u32) -> bool {
        let found = self.nav_available().then(|| self.nav_zone(pos)).flatten();
        self.nav_begin_in(found.map(|(zone, output, _)| (zone, output)), source, pos, time)
    }

    fn nav_begin_in(&mut self, found: Option<(Zone, String)>, source: Source, pos: Point<f64, Logical>, time: u32) -> bool {
        let Some((zone, output)) = found else {
            // The person uses a program: from now on it is the latest one.
            self.tablet_nav.order = None;
            // Back to the fullscreen program: the bar and the dock go at once.
            self.tablet_nav.awake = None;
            self.nav_dock_away();
            return false;
        };
        if self.tablet_nav.awake.is_some() {
            self.tablet_nav.awake = Some(ARMED);
        }
        let at = self.nav_output(&output);
        let fullscreen = at.as_ref().is_some_and(|(o, _)| self.active_fullscreen_on_output(o).is_some());
        // What still moves stops under the finger.
        match zone {
            Zone::Sheet => self.tablet_nav.glide = None,
            Zone::Cards => self.tablet_nav.cards = None,
            _ => {}
        }
        let gated = zone == Zone::Bottom && source != Source::Pad && self.tablet_nav.row.is_none() && self.nav_dock_is_away();
        let gate = at.filter(|(_, g)| gated && !is_small(g.size.w, g.size.h)).map(|(_, g)| gate_scale(f64::from(g.size.h)));
        let mut gesture = NavGesture::new(zone, pos.x, pos.y, time);
        if let Some(scale) = gate {
            gesture = gesture.behind_dock(scale);
        }
        if matches!(zone, Zone::Dock | Zone::Bottom) && source != Source::Pad && self.is_on_long_dock(pos) {
            gesture = gesture.over_long_dock();
        }
        if zone == Zone::Desktop && !self.finger_can_close() {
            gesture = gesture.with_shade();
        }
        let pinned = self.pinned.is_on();
        if pinned && zone == Zone::Bottom {
            gesture = NavGesture::new(zone, pos.x, pos.y, time).with_long_pause();
        }
        self.tablet_nav.held = Some(Held {
            source,
            output,
            gesture,
            arms: !pinned && fullscreen && self.tablet_nav.awake.is_none() && self.tablet_nav.row.is_none(),
            gate,
            pull: None,
            shade: None,
            told: false,
            two: false,
            pinned: pinned && !matches!(zone, Zone::Left | Zone::Right),
            brought: None,
        });
        true
    }

    /// Feeds a movement. Returns what became of it.
    fn nav_motion(&mut self, source: Source, pos: Point<f64, Logical>, time: u32) -> Option<Step> {
        let held = self.tablet_nav.held.as_mut().filter(|h| h.source == source)?;
        let step = held.gesture.motion(pos.x, pos.y, time);
        match step {
            Step::Take => self.nav_taken(),
            Step::Move => self.nav_follow(),
            Step::Yield => self.tablet_nav.held = None,
            Step::Wait => {}
        }
        Some(step)
    }

    pub(crate) fn nav_touch_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) -> bool {
        if self.nav_divider_at(Source::Finger(slot), pos, time) {
            return true;
        }
        if let Some(held) = self.tablet_nav.held.as_mut() {
            if held.gesture.taken() {
                return true;
            }
            if held.gesture.zone == Zone::Top && (pos.y - held.gesture.start().1).abs() < TWO_NEAR {
                held.two = true;
                return false;
            }
            // A second finger: it is a pinch or a scroll of the program.
            self.tablet_nav.held = None;
            return false;
        }
        self.nav_begin(Source::Finger(slot), pos, time);
        false
    }

    /// Returns true when the program must not see the movement.
    pub(crate) fn nav_touch_motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) -> bool {
        if self.tablet_divider_held() {
            self.tablet_divider_motion(Source::Finger(slot), pos, time);
            return true;
        }
        match self.nav_motion(Source::Finger(slot), pos, time) {
            Some(Step::Take) => {
                self.finger_cancel(time);
                if let Some(touch) = self.seat.get_touch() {
                    touch.cancel(self);
                }
                true
            }
            Some(Step::Wait | Step::Move) => true,
            Some(Step::Yield) => false,
            // Other fingers while a gesture goes on.
            None => self.tablet_nav.held.as_ref().is_some_and(|h| h.gesture.taken()),
        }
    }

    pub(crate) fn nav_touch_up(&mut self, slot: TouchSlot, time: u32) -> bool {
        if self.tablet_divider_held() {
            self.tablet_divider_up(Source::Finger(slot), time);
            return true;
        }
        let Some(held) = self.tablet_nav.held.as_ref() else { return false };
        if held.source != Source::Finger(slot) {
            return held.gesture.taken();
        }
        self.nav_end(time)
    }

    /// Fingers on a touchpad do what one finger does at the edges of the screen, as on Android:
    /// up is home (or the open programs after a pause), three sideways "back", four sideways the
    /// neighbouring program, down the panels.
    pub fn nav_pad_begin(&mut self, fingers: u32) -> bool {
        let ours = (3..=4).contains(&fingers)
            && self.wm.settings.pointer.touchpad_gestures
            && self.nav_available()
            && self.tablet_nav.held.is_none()
            && !self.pointer.is_grabbed();
        self.tablet_nav.pad = ours.then_some(Pad { fingers, way: (0.0, 0.0), from: None });
        ours
    }

    pub fn nav_pad_motion(&mut self, delta: Point<f64, Logical>, time: u32) -> bool {
        let Some(pad) = self.tablet_nav.pad.as_mut() else { return false };
        pad.way = (pad.way.0 + delta.x, pad.way.1 + delta.y);
        let (fingers, (x, y)) = (pad.fingers, pad.way);
        let from = match pad.from {
            Some(from) => from,
            None if x.abs().max(y.abs()) < PAD_SLOP => return true,
            None => {
                let mouse = self.pointer.current_location();
                let under = self.space.output_under(mouse).next().or_else(|| self.space.outputs().next()).cloned();
                let Some((name, geo)) = under.and_then(|o| Some((o.name(), self.space.output_geometry(&o)?))) else { return true };
                let (l, t) = (f64::from(geo.loc.x), f64::from(geo.loc.y));
                let (w, h) = (f64::from(geo.size.w), f64::from(geo.size.h));
                let (zone, from) = match (x.abs() > y.abs(), fingers) {
                    (true, 3) if x > 0.0 => (Zone::Left, (l + 1.0, mouse.y)),
                    (true, 3) => (Zone::Right, (l + w - 1.0, mouse.y)),
                    (false, _) if y > 0.0 => (Zone::Top, (mouse.x, t + 1.0)),
                    _ => (Zone::Bottom, (l + w / 2.0, t + h - 1.0)),
                };
                let from = Point::from(from);
                self.nav_begin_in(Some((zone, name)), Source::Pad, from, time.saturating_sub(8));
                // No program can have meant these fingers: the first one already counts.
                if let Some(held) = self.tablet_nav.held.as_mut() {
                    held.arms = false;
                }
                if let Some(pad) = self.tablet_nav.pad.as_mut() {
                    pad.from = Some(from);
                }
                from
            }
        };
        self.nav_motion(Source::Pad, from + Point::from((x * PAD_GAIN, y * PAD_GAIN)), time);
        self.mark_dirty();
        true
    }

    pub fn nav_pad_end(&mut self, cancelled: bool, time: u32) -> bool {
        if self.tablet_nav.pad.take().is_none() {
            return false;
        }
        if self.tablet_nav.held.as_ref().is_some_and(|h| h.source == Source::Pad) {
            if cancelled {
                self.nav_cancel();
            } else {
                self.nav_end(time);
            }
        }
        true
    }

    pub(crate) fn nav_cancel(&mut self) {
        if self.tablet_nav.held.take_if(|h| h.pinned).is_some() {
            return;
        }
        if let Some(split) = self.tablet_mode.split.as_mut() {
            split.cancel();
        }
        let held = self.tablet_nav.held.take().filter(|h| h.gesture.taken());
        if let Some((base, _)) = held.as_ref().and_then(|h| h.shade) {
            self.popover_pull_end(base >= 0.5, 0.0);
        }
        match held.as_ref().and_then(|h| h.pull) {
            Some(Pull::Apps { .. } | Pull::Recents { .. }) => self.finish_overview_gesture(OverviewStage::Desktop, 0.0, 0.0),
            Some(Pull::Sheet { .. }) => self.finish_overview_gesture(OverviewStage::AppGrid, 0.0, 0.0),
            Some(Pull::Cards { .. }) => self.nav_cards_rest(),
            Some(Pull::Fast { .. }) => self.nav_fast_ends(),
            None => {}
        }
        if held.is_some() {
            self.nav_settle(0, (0.0, 0.0));
            self.nav_end_preview(false);
            if let Some(a) = self.tablet_nav.arrow.as_mut() {
                a.leave(Leave::Cancelled);
            }
        }
    }

    /// The left button of the mouse. Its press at an edge waits until it is clear whether a
    /// gesture is meant; returns true when it goes no further.
    pub(crate) fn nav_mouse_button(&mut self, pressed: bool, pos: Point<f64, Logical>, time: u32) -> bool {
        if self.tablet_nav.replay {
            return false;
        }
        if !pressed && self.tablet_divider_up(Source::Mouse, time) {
            return true;
        }
        if !pressed && self.mouse_rest_ends(time, true) {
            // Let go before it was clear what is meant.
            self.nav_forget_wait();
            return true;
        }
        if pressed && !self.pointer.is_grabbed() && self.nav_divider_at(Source::Mouse, pos, time) {
            return true;
        }
        if pressed {
            if self.tablet_nav.held.is_some() || self.pointer.is_grabbed() {
                return false;
            }
            // A pen draws and writes up to the sides: "back" is for the finger.
            let side = self.tablet_rt.stylus_cursor_active
                && self.nav_zone(pos).is_some_and(|(z, ..)| matches!(z, Zone::Left | Zone::Right));
            let waits = !side && self.nav_begin(Source::Mouse, pos, time);
            self.mouse_rests(pos, waits);
            return waits;
        }
        let Some(held) = self.tablet_nav.held.as_ref().filter(|h| h.source == Source::Mouse) else { return false };
        if held.gesture.taken() {
            self.nav_end(time);
            return true;
        }
        // A click: the program gets the press now and the release right after it.
        self.nav_give_press(pos, time);
        false
    }

    /// The tip of a pen comes down where the edges of the screen are, also over a program that
    /// speaks to the pen itself.
    pub(crate) fn nav_wants_pen(&self, pos: Point<f64, Logical>) -> bool {
        self.nav_available() && self.nav_zone(pos).is_some_and(|(z, ..)| matches!(z, Zone::Bottom | Zone::Top | Zone::Dock))
    }

    /// Returns true when the movement belongs to a gesture: only the arrow of the mouse moves.
    pub(crate) fn nav_mouse_motion(&mut self, pos: Point<f64, Logical>, time: u32) -> bool {
        if self.bubble_motion(Source::Mouse, pos, time) || (!self.pointer.is_grabbed() && self.bubble_covers(pos)) {
            let pointer = self.pointer.clone();
            let serial = SCOUNTER.next_serial();
            pointer.motion(self, None, &smithay::input::pointer::MotionEvent { location: pos, serial, time });
            pointer.frame(self);
            self.mark_dirty();
            return true;
        }
        let divider = self.tablet_divider_motion(Source::Mouse, pos, time);
        self.mouse_rest_moves(pos, time);
        match self.nav_motion(Source::Mouse, pos, time) {
            step if divider || matches!(step, Some(Step::Take | Step::Move)) => {
                let pointer = self.pointer.clone();
                let serial = SCOUNTER.next_serial();
                pointer.motion(self, None, &smithay::input::pointer::MotionEvent { location: pos, serial, time });
                pointer.frame(self);
                self.mark_dirty();
                true
            }
            Some(Step::Yield) => {
                self.nav_give_press(pos, time);
                false
            }
            _ => false,
        }
    }

    /// The divider between two programs lies under the finger; the edges come first.
    fn nav_divider_at(&mut self, source: Source, pos: Point<f64, Logical>, time: u32) -> bool {
        self.nav_available()
            && self.tablet_nav.held.is_none()
            && self.nav_zone(pos).is_none_or(|(z, ..)| z == Zone::Desktop)
            && self.tablet_divider_down(source, pos, time)
    }

    /// The window that stands for its pair in the row; itself otherwise.
    fn tablet_page(&self, id: u64) -> u64 {
        let split = self.tablet_mode.split.filter(|s| s.slot(id).is_some());
        split.and_then(|s| s.ids.into_iter().flatten().next()).unwrap_or(id)
    }

    fn tablet_partner(&self, id: u64) -> Option<u64> {
        self.tablet_mode.split.and_then(|s| s.partner(id))
    }

    /// The press that waited goes to the program, where it was made.
    fn nav_give_press(&mut self, pos: Point<f64, Logical>, time: u32) {
        let start = self.tablet_nav.held.take().map(|h| Point::from(h.gesture.start())).unwrap_or(pos);
        self.tablet_nav.order = None;
        self.mouse_rest_given();
        if self.mouse_passes() {
            return;
        }
        let pointer = self.pointer.clone();
        let under = self.surface_under(start);
        let serial = SCOUNTER.next_serial();
        pointer.motion(self, under, &smithay::input::pointer::MotionEvent { location: start, serial, time });
        pointer.frame(self);
        self.tablet_nav.replay = true;
        self.pointer_button_input(BTN_LEFT, ButtonState::Pressed, time);
        self.tablet_nav.replay = false;
        self.mouse_press_is_over(time);
    }

    /// The finger is a gesture from now on.
    fn nav_taken(&mut self) {
        self.mouse_rest_ends(0, false);
        let Some(held) = self.tablet_nav.held.as_ref() else { return };
        let (zone, arms, output, two) = (held.gesture.zone, held.arms, held.output.clone(), held.two);
        let (start, down) = (held.gesture.start(), held.gesture.pulls_shade());
        let held_moved = held.gesture.moved();
        let Some((_, geo)) = self.nav_output(&output) else { return };
        if self.pinned.is_on() && !matches!(zone, Zone::Left | Zone::Right) {
            return;
        }
        if arms {
            self.tablet_nav.awake = Some(ARMED);
            return;
        }
        match zone {
            Zone::Left | Zone::Right => {
                self.tablet_nav.arrow = Some(Arrow::new(zone == Zone::Left, geo, start.1 - f64::from(geo.loc.y)));
                self.nav_begin_preview(zone == Zone::Left);
            }
            // Notifications on the left, quick settings on the right.
            Zone::Desktop if down => self.nav_take_shade(start.0 >= f64::from(geo.loc.x) + f64::from(geo.size.w) / 2.0),
            // An open panel goes first, like the shade of Android.
            Zone::Bottom | Zone::Desktop | Zone::Dock | Zone::Shade if self.nav_shade_open().is_some() && self.tablet_nav.row.is_none() => {
                let control = self.nav_shade_open().unwrap_or(true);
                self.nav_take_shade(control);
            }
            Zone::Bottom | Zone::Desktop | Zone::Dock if self.builtin_shell.is_overview_open() && self.tablet_nav.row.is_none() => {}
            Zone::Bottom => {
                if !self.nav_catch_row() && !self.nav_make_row(&output, geo) {
                    self.nav_pull_recents(start.1, geo);
                }
            }
            Zone::Shade => {}
            // Down it becomes the list it stands in, up it follows the finger.
            Zone::Banner => {
                if held_moved.1 > 0.0 {
                    self.put_banners_away(false);
                    self.nav_take_shade(false);
                }
            }
            Zone::Desktop | Zone::Dock => self.nav_pull_apps(start.1, geo),
            Zone::Sheet => {
                let dy = held_moved.1;
                let (x, y) = (start.0 - f64::from(geo.loc.x), start.1 - f64::from(geo.loc.y));
                if let Some(ov) = self.builtin_shell.overview_mut().filter(|o| o.on_fast_thumb(x as f32, y as f32)) {
                    ov.fast_begin(y as f32);
                    self.nav_pulls(Pull::Fast { y });
                } else if let Some(ov) = self.builtin_shell.overview() {
                    let head = start.1 - f64::from(geo.loc.y) < f64::from(ov.sheet_head());
                    let pull = Pull::Sheet { scroll: f64::from(ov.grid_scroll()), head, skip: dy };
                    self.nav_pulls(pull);
                }
            }
            Zone::Cards => {
                if let Some(ov) = self.builtin_shell.overview() {
                    let pull = Pull::Cards { from: f64::from(ov.row_scroll()), skip: held_moved.0 };
                    self.nav_pulls(pull);
                }
            }
            // Notifications on the left, quick settings on the right.
            Zone::Top => self.nav_take_shade(two || start.0 >= f64::from(geo.loc.x) + f64::from(geo.size.w) / 2.0),
        }
        self.nav_follow();
    }

    /// The panel at the top that is open: quick settings (`true`) or notifications.
    fn nav_shade_open(&self) -> Option<bool> {
        if self.builtin_shell.is_control_center_open() {
            Some(true)
        } else {
            self.builtin_shell.is_calendar_open().then_some(false)
        }
    }

    fn nav_take_shade(&mut self, control: bool) {
        let base = self.popover_pull_begin(control);
        let way = self.builtin_shell.popover_bottom(control);
        if let Some(h) = self.tablet_nav.held.as_mut() {
            h.shade = Some((base, way));
        }
    }

    fn nav_pulls(&mut self, pull: Pull) {
        if let Some(h) = self.tablet_nav.held.as_mut() {
            h.pull = Some(pull);
        }
    }

    /// All programs come up after the finger; it reaches their upper edge at the top.
    fn nav_pull_apps(&mut self, y: f64, geo: Rectangle<i32, Logical>) {
        self.nav_opens_overview();
        let Some((_, from, _)) = self.begin_overview_gesture_in(true) else { return };
        let Some(r) = self.builtin_shell.overview().map(|o| o.sheet_rect()) else { return };
        let up = y - f64::from(geo.loc.y) - f64::from(r.y);
        self.nav_pulls(Pull::Apps { from, way: up.max(0.6 * f64::from(r.h)) });
    }

    /// The open programs come from the desktop. With none open there is only the way to all.
    fn nav_pull_recents(&mut self, y: f64, geo: Rectangle<i32, Logical>) {
        if !self.nav_has_cards() {
            // On another page of the desktop it leads to the first one.
            if self.builtin_shell.desktop().is_some_and(|d| d.page() != 0) {
                return;
            }
            return self.nav_pull_apps(y, geo);
        }
        self.nav_opens_overview();
        if let Some((_, from, _)) = self.begin_overview_gesture_in(false) {
            self.nav_pulls(Pull::Recents { from, way: 0.4 * f64::from(geo.size.h) });
        }
    }

    /// There is something to show among the open programs.
    pub(crate) fn nav_has_cards(&self) -> bool {
        self.wm.workspaces.count() > 1 || self.wm.overview_windows_on_workspace(self.wm.workspaces.active()).next().is_some()
    }

    pub(crate) fn close_desktop_folder(&mut self) {
        if let Some(desk) = self.builtin_shell.desktop_mut().filter(|d| d.has_open()) {
            desk.close_open();
            self.mark_dirty();
        }
    }

    /// Something of the overview opens: nothing else is waited for.
    pub(crate) fn nav_opens_overview(&mut self) {
        self.close_desktop_folder();
        let nav = &mut self.tablet_nav;
        (nav.glide, nav.cards, nav.next) = (None, None, None);
    }

    /// When what is open has gone, this comes: all programs (1) or the open ones.
    pub(crate) fn nav_opens_next(&mut self, mode: i32) {
        self.tablet_nav.next = Some(mode);
        self.mark_dirty();
    }

    /// The dock is shown although a program lies there.
    pub fn nav_wants_dock(&self) -> bool {
        self.tablet_mode.is_on()
            && (self.tablet_nav.dock.is_some()
                || self.tablet_nav.row.as_ref().is_some_and(|r| matches!(r.phase, Phase::Home(_) | Phase::Recents)))
    }

    fn nav_dock_is_away(&self) -> bool {
        self.dock_at_bottom() && self.builtin_shell.dock_is_away()
    }

    /// The dock comes over the program, or stays longer.
    fn nav_dock_comes(&mut self) {
        let until = self.nav_now() + DOCK_STAYS;
        if self.tablet_nav.dock.replace(until).is_none() {
            self.sync_dock_visibility();
        }
        self.nav_dock_timer();
    }

    /// Frames are timed a little ahead of the clock.
    fn nav_now(&self) -> Duration {
        Duration::from(self.clock.now()).max(self.tablet_nav.frame)
    }

    fn nav_dock_timer(&mut self) {
        let Some(until) = self.tablet_nav.dock.filter(|_| !self.tablet_nav.dock_timer) else { return };
        let wait = until.saturating_sub(self.nav_now()).max(Duration::from_millis(20));
        let armed = self.handle.insert_source(Timer::from_duration(wait), |_, _, state| {
            state.tablet_nav.dock_timer = false;
            state.nav_dock_waits();
            state.nav_dock_timer();
            TimeoutAction::Drop
        });
        match armed {
            Ok(_) => self.tablet_nav.dock_timer = true,
            Err(err) => tracing::warn!(%err, "The dock will not hide by itself"),
        }
    }

    /// The dock goes when its time is over. A finger, the mouse or a menu on it: it stays.
    fn nav_dock_waits(&mut self) {
        let Some(until) = self.tablet_nav.dock else { return };
        let now = self.nav_now();
        if self.nav_dock_in_use() {
            self.tablet_nav.dock = Some(now + DOCK_STAYS);
        } else if now >= until {
            self.nav_dock_away();
        }
    }

    pub(crate) fn nav_dock_away(&mut self) {
        if self.tablet_nav.dock.take().is_some() {
            self.sync_dock_visibility();
            self.mark_dirty();
        }
    }

    /// The windows of the desktop, the latest first, as the row has them.
    pub(crate) fn nav_card_order(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = Vec::new();
        let row = self.tablet_nav.row.as_ref().map(|r| r.ids.clone()).unwrap_or_default();
        for id in row {
            ids.push(id);
            ids.extend(self.tablet_partner(id));
        }
        let windows = || self.wm.windows.iter().rev();
        for w in windows().filter(|w| !w.minimized).chain(windows().filter(|w| w.minimized)) {
            if !ids.contains(&w.id) {
                ids.push(w.id);
            }
        }
        ids
    }

    /// The window that was in the middle of the row stays there among the cards.
    pub(crate) fn nav_row_to_cards(&mut self) {
        let Some(id) = self.tablet_nav.row.as_ref().and_then(|r| r.ids.get(r.current)).copied() else { return };
        if let Some(ov) = self.builtin_shell.overview_mut().filter(|o| o.is_row()) {
            if let Some(stop) = ov.row_stop_of(id) {
                ov.set_row_scroll(stop);
            }
        }
    }

    /// A card always stands in the middle, also after another one was closed.
    pub(crate) fn nav_cards_rest(&mut self) {
        let held = self.tablet_nav.held.as_ref().is_some_and(|h| matches!(h.pull, Some(Pull::Cards { .. })));
        if held || self.tablet_nav.cards.is_some() || !self.builtin_shell.is_overview_open() {
            return;
        }
        let Some(ov) = self.builtin_shell.overview().filter(|o| o.is_row()) else { return };
        let at = ov.row_scroll();
        let Some(stop) = nearest(ov.row_stops(), at) else { return };
        if (ov.row_stops()[stop] - at).abs() > 0.5 {
            self.nav_cards_to(stop, 0.0);
        }
    }

    fn nav_cards_to(&mut self, stop: usize, speed: f64) {
        let animate = self.wm.animations_enabled();
        let Some(ov) = self.builtin_shell.overview() else { return };
        let Some(&to) = ov.row_stops().get(stop) else { return };
        let mut spring = Spring1D::settled(f64::from(ov.row_scroll()), unit(260.0));
        spring.set_target_with_velocity(f64::from(to), speed, animate);
        self.tablet_nav.cards = Some(spring);
        self.mark_dirty();
    }

    /// The finger let go of the sheet or the cards.
    fn nav_free(&mut self, pull: Pull, moved: (f64, f64), v: (f64, f64)) {
        match pull {
            Pull::Sheet { .. } => {
                let down = 1.0 - f64::from(self.builtin_shell.overview_progress());
                let h = self.builtin_shell.overview().map_or(1.0, |o| f64::from(o.sheet_rect().h)).max(1.0);
                if down > 0.0 {
                    let away = v.1 > FLING || (down > 0.3 && v.1 > -FLING);
                    let to = if away { OverviewStage::Desktop } else { OverviewStage::AppGrid };
                    self.finish_overview_gesture(to, -v.1 * 1000.0 / h, 0.0);
                } else if v.1.abs() > 0.05 {
                    self.tablet_nav.glide = Some(crate::fling::Fling::new(-v.1 * 1000.0));
                }
            }
            Pull::Cards { from, .. } => {
                let Some(ov) = self.builtin_shell.overview() else { return };
                let stops = ov.row_stops();
                let at = f64::from(ov.row_scroll());
                let began = nearest(stops, from as f32);
                let mut to = nearest(stops, (at + v.0 * CARDS_THROW) as f32);
                // A flick is at least one card.
                if to == began && v.0.abs() > FLING && (v.0 > 0.0) == (moved.0 > 0.0) {
                    to = to.map(|i| if v.0 > 0.0 { (i + 1).min(stops.len() - 1) } else { i.saturating_sub(1) });
                }
                if let Some(to) = to {
                    self.nav_cards_to(to, v.0 * 1000.0);
                }
            }
            Pull::Fast { .. } => self.nav_fast_ends(),
            Pull::Apps { .. } | Pull::Recents { .. } => {}
        }
    }

    fn nav_fast_ends(&mut self) {
        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.fast_end();
        }
        self.mark_dirty();
    }

    /// The sheet or the cards under the finger.
    fn nav_pull_follow(&mut self, pull: Pull, (dx, dy): (f64, f64)) {
        match pull {
            Pull::Apps { from, way } => self.update_overview_gesture(from - dy / way, 1.0),
            Pull::Recents { from, way } => self.update_overview_gesture(from - dy / way, 0.0),
            Pull::Sheet { scroll, head, skip } => {
                let dy = dy - skip;
                let Some(ov) = self.builtin_shell.overview_mut() else { return };
                let h = f64::from(ov.sheet_rect().h).max(1.0);
                if !head {
                    ov.set_grid_scroll((scroll - dy) as f32);
                }
                // Only from the upper end of the programs, as on Android.
                let down = if head || scroll < 1.0 { dy.max(0.0) } else { 0.0 };
                self.update_overview_gesture(1.0 - down / h, 1.0);
            }
            Pull::Fast { y } => {
                let Some(ov) = self.builtin_shell.overview_mut() else { return };
                if ov.fast_to((y + dy) as f32) {
                    self.feel(crate::feel::Feel::Key);
                }
                self.mark_dirty();
            }
            Pull::Cards { from, skip } => {
                let Some(ov) = self.builtin_shell.overview_mut() else { return };
                let last = f64::from(ov.row_stops().last().copied().unwrap_or(0.0));
                let mut to = from + dx - skip;
                if to < 0.0 {
                    to *= 0.35;
                } else if to > last {
                    to = last + (to - last) * 0.35;
                }
                ov.set_row_scroll(to as f32);
                self.mark_dirty();
            }
        }
    }

    fn nav_tick_overview(&mut self, dt: Duration) {
        let open = self.builtin_shell.is_overview_open();
        if !open {
            (self.tablet_nav.glide, self.tablet_nav.cards) = (None, None);
        }
        if let Some(mode) = self.tablet_nav.next.filter(|_| !open && self.builtin_shell.overview_progress() < 0.03) {
            self.tablet_nav.next = None;
            self.open_overview(mode);
        }
        if let Some(mut fling) = self.tablet_nav.glide {
            let on = fling.step(dt);
            let mut stopped = fling.is_over();
            if let Some(ov) = self.builtin_shell.overview_mut() {
                let to = f64::from(ov.grid_scroll()) + on;
                stopped |= to <= 0.0 || to >= f64::from(ov.grid_scroll_end());
                ov.set_grid_scroll(to as f32);
            }
            self.tablet_nav.glide = (!stopped).then_some(fling);
            self.mark_dirty();
        }
        if let Some(mut s) = self.tablet_nav.cards {
            s.advance(dt);
            if let Some(ov) = self.builtin_shell.overview_mut() {
                ov.set_row_scroll(s.value() as f32);
            }
            self.tablet_nav.cards = (!s.is_settled()).then_some(s);
            self.mark_dirty();
        }
        self.nav_dock_waits();
    }

    fn nav_dock_in_use(&self) -> bool {
        self.tablet_nav.held.is_some()
            || self.finger.press_on_dock()
            || self.builtin_shell.is_context_menu_open()
            || self.builtin_shell.is_dock_preview_open()
            || (!self.finger.active
                && matches!(self.pointer.current_focus(), Some(PointerFocusTarget::ShellLayer(ShellLayerId::Dock))))
    }

    /// The row is still on its way: the finger takes it from where it is.
    fn nav_catch_row(&mut self) -> bool {
        let caught = self.tablet_nav.row.as_ref().and_then(|r| match r.phase {
            Phase::Home(_) => {
                let id = *r.ids.get(r.current)?;
                // The size it has now against its own.
                let w = self.wm.window_by_id(id)?;
                let k = w.visual_transform().rect.size.w / f64::from(w.frame_rect().size.w.max(1));
                let page = [Some(id), self.tablet_partner(id)];
                let at = page.into_iter().flatten().filter_map(|id| Some((id, self.wm.window_by_id(id)?.visual_transform())));
                Some((k, at.collect::<Vec<_>>()))
            }
            _ => None,
        });
        let Some(row) = self.tablet_nav.row.as_mut() else { return false };
        match row.phase {
            // The overview has the windows.
            Phase::Recents => return false,
            Phase::Home(_) => {
                // The height at which the row has the size the window has now.
                if let Some((k, t)) = caught {
                    let s = k.clamp(0.40, 1.0);
                    row.up.set_immediate(-((1.0 - (1.0 - s) / 0.62).max(0.02)).ln() / 2.2);
                    row.caught = Some((t, Spring1D::new(0.0, 1.0, unit(600.0))));
                }
            }
            Phase::Finger | Phase::Settle => {}
        }
        row.pos.set_immediate(row.pos.value());
        row.up.set_immediate(row.up.value());
        row.base = (row.pos.value(), row.up.value());
        row.phase = Phase::Finger;
        true
    }

    /// How many programs a swipe along the edge goes through; none when the desktop is in front.
    pub(crate) fn nav_pages(&self) -> usize {
        let ws = self.wm.workspaces.active();
        let here = self.wm.windows.iter().filter(|w| {
            w.workspace == ws && w.placed && w.window.alive() && self.tablet_mode.holds(w.id) && self.wm.owner_of(w.id).is_none()
        });
        let mut pages: Vec<u64> = here.clone().map(|w| self.tablet_page(w.id)).collect();
        pages.sort_unstable();
        pages.dedup();
        if here.clone().any(|w| !w.minimized) { pages.len() } else { 0 }
    }

    fn nav_make_row(&mut self, output: &str, geo: Rectangle<i32, Logical>) -> bool {
        let ws = self.wm.workspaces.active();
        let here = |w: &&crate::wm::WmWindow| {
            w.workspace == ws
                && w.placed
                && w.window.alive()
                && (self.tablet_mode.holds(w.id) || w.saved_fullscreen_geo.is_some())
                && self.wm.owner_of(w.id).is_none()
                && self.output_geometry_for_window(&w.window) == geo
        };
        let shown: Vec<u64> = self.wm.windows.iter().rev().filter(here).filter(|w| !w.minimized).map(|w| w.id).collect();
        let Some(&top) = shown.first() else { return false };
        let away = self.wm.windows.iter().rev().filter(here).filter(|w| w.minimized).map(|w| w.id);
        // A pair is one page, known by its first window.
        let mut ids: Vec<u64> = Vec::new();
        for id in shown.iter().copied().chain(away) {
            let page = self.tablet_page(id);
            if !ids.contains(&page) {
                ids.push(page);
            }
        }
        let top = self.tablet_page(top);
        let mut current = 0;
        // Still switching: the same row.
        if let Some((order, at)) = self.tablet_nav.order.take() {
            let mut a = order.clone();
            let mut b = ids.clone();
            a.sort_unstable();
            b.sort_unstable();
            if a == b && order.get(at) == Some(&top) {
                (ids, current) = (order, at);
            }
        }
        let bottom = self
            .nav_output(output)
            .map(|(o, _)| self.work_area_for_output(&o))
            .map_or(geo.loc.y + geo.size.h, |w| w.loc.y + w.size.h);
        self.tablet_nav.row = Some(Row {
            ids,
            current,
            pos: Spring1D::settled(current as f64, unit(300.0)),
            up: Spring1D::settled(0.0, unit(300.0)),
            side: Spring1D::settled(1.0, unit(300.0)),
            base: (current as f64, 0.0),
            caught: None,
            screen: geo,
            bottom: f64::from(bottom),
            phase: Phase::Finger,
        });
        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_control_center();
        self.close_calendar_popover();
        true
    }

    /// Everything stands where the finger is.
    fn nav_follow(&mut self) {
        let Some(held) = self.tablet_nav.held.as_ref().filter(|h| !h.arms && !(h.pinned && !self.pinned.is_on())) else { return };
        let (dx, dy) = held.gesture.moved();
        let (inward, back, paused) = (held.gesture.inward(), held.gesture.back_state(), held.gesture.paused());
        if self.pinned.is_on() && !matches!(held.gesture.zone, Zone::Left | Zone::Right) {
            if paused {
                self.pin_let_go();
            }
            return;
        }
        let decided = match held.gesture.zone {
            Zone::Left | Zone::Right => back == BackState::Active,
            Zone::Bottom => paused,
            _ => false,
        };
        if decided != held.told {
            if decided {
                self.feel(Feel::Point);
            }
            if let Some(h) = self.tablet_nav.held.as_mut() {
                h.told = decided;
            }
        }
        let Some(held) = self.tablet_nav.held.as_ref() else { return };
        if let Some((base, way)) = held.shade {
            return self.popover_pull_to(base + dy / way);
        }
        if held.gesture.zone == Zone::Banner {
            if let Some(bn) = self.builtin_shell.banner() {
                bn.lift_to(dy.min(0.0) as f32);
            }
            return self.mark_dirty();
        }
        if let Some(pull) = held.pull {
            self.nav_pull_follow(pull, (dx, dy));
            let all = matches!(pull, Pull::Recents { .. }) && self.builtin_shell.overview_progress() >= 0.95;
            if let Some(h) = self.tablet_nav.held.as_mut() {
                h.brought = all.then(|| h.brought.unwrap_or(h.gesture.last_time()));
            }
            return;
        }
        let gate = held.gate;
        let again = held.gesture.since_cancel();
        // First the dock, then the window; on a phone the window at once and no dock over it.
        let small = self.nav_output(&held.output).is_some_and(|(_, g)| is_small(g.size.w, g.size.h));
        if !small && held.gesture.zone == Zone::Bottom && -dy > DOCK_FROM * gate.unwrap_or(1.0) && self.tablet_nav.row.is_some() {
            self.nav_dock_comes();
        }
        let lift = gate.map_or(-dy, |scale| lift_after_dock(-dy, scale));
        if let Some(a) = self.tablet_nav.arrow.as_mut().filter(|a| !a.is_leaving()) {
            a.follow(inward, dy, again, back);
            let far = if back == BackState::Inactive { 0.0 } else { 1.0 - (1.0 - (inward / BACK_STRETCH).min(1.0)).powi(3) };
            if let Some(p) = self.tablet_nav.preview.as_mut() {
                p.at.set_target(far, true);
            }
        }
        if let Some(row) = self.tablet_nav.row.as_mut().filter(|r| matches!(r.phase, Phase::Finger)) {
            row.up.set_immediate((row.base.1 + lift / f64::from(row.screen.size.h)).max(0.0));
            let last = row.ids.len() as f64 - 1.0;
            let mut pos = row.base.0 + dx / row.pitch();
            // Past the ends the row gives way less and less.
            if pos < 0.0 {
                pos *= 0.35;
            } else if pos > last {
                pos = last + (pos - last) * 0.35;
            }
            row.pos.set_immediate(pos);
            let along = dx.abs() > -dy || row.up.value() < 0.01;
            row.side.set_target(f64::from(u8::from(along || paused)), true);
        }
        self.nav_apply();
    }

    /// The finger is lifted. Returns true when it was a gesture.
    fn nav_end(&mut self, time: u32) -> bool {
        let Some(mut held) = self.tablet_nav.held.take() else { return false };
        let (pages, newer, older) = self.tablet_nav.row.as_ref().map_or((0.0, 0, 0), |r| {
            (r.pos.value() - r.current as f64, r.current as i32, (r.ids.len() - 1 - r.current) as i32)
        });
        let flung = held.gesture.back_was_flung(time);
        let end = held.gesture.end(time, pages, newer, older);
        if end == End::None {
            return false;
        }
        // From the desktop there is nowhere else to go: the open programs that the finger has brought
        // stay, also when it did not rest long enough for a pause. A flick is still the way home, and
        // back down they go away.
        let vy = held.gesture.velocity(time).1;
        let seen = held.brought.is_some_and(|since| time.saturating_sub(since) >= BROUGHT_SEEN);
        let half = matches!(held.pull, Some(Pull::Recents { .. })) && self.builtin_shell.overview_progress() >= 0.5;
        let end = match end {
            End::Bottom(Target::Home | Target::Same) if vy <= FLING && (seen || half && vy >= -FLING) => End::Bottom(Target::Recents),
            end => end,
        };
        // The swipe that unpinned, or came too short for it.
        if held.arms || held.pinned {
            self.mark_dirty();
            return true;
        }
        let v = held.gesture.velocity(time);
        if let Some((base, way)) = held.shade {
            let dy = held.gesture.moved().1;
            let open = match end {
                End::Shade(go) => go,
                // From below: away with a flick, or when it is a good way up.
                _ => !(v.1 < -FLING || (dy < -SHADE_TRIGGER && v.1 < FLING)),
            };
            // Downwards from an open one: it stays.
            self.popover_pull_end(open || base >= 1.0 && dy >= 0.0, v.1 * 1000.0 / way);
            if open && base < 1.0 {
                self.feel(Feel::Go);
                self.tour_saw(TourStep::Shade);
            }
            return true;
        }
        if matches!(end, End::Back(true) | End::Apps(true) | End::Bottom(Target::Home | Target::Switch(_))) {
            self.feel(Feel::Go);
        }
        match end {
            End::Bottom(Target::Home) => self.tour_saw(TourStep::Home),
            End::Apps(true) => self.tour_saw(TourStep::Menu),
            End::Bottom(Target::Recents) => self.tour_saw(TourStep::Recents),
            End::Bottom(Target::Switch(_)) => self.tour_saw(TourStep::Switch),
            _ => {}
        }
        // Home at home.
        let at_home = match held.pull {
            None => !self.builtin_shell.is_overview_visible(),
            pull => matches!(pull, Some(Pull::Recents { .. })),
        };
        if end == End::Bottom(Target::Home) && self.tablet_nav.row.is_none() && at_home {
            if let Some(desk) = self.builtin_shell.desktop_mut() {
                desk.to_first_page();
            }
        }
        match end {
            End::None => {}
            End::Back(go) => {
                if go {
                    self.tour_saw(TourStep::Back);
                }
                if let Some(a) = self.tablet_nav.arrow.as_mut() {
                    a.leave(match (go, flung) {
                        (false, _) => Leave::Cancelled,
                        (true, true) => Leave::Flung,
                        (true, false) => Leave::Committed,
                    });
                }
                if !self.nav_end_preview(go) && go {
                    self.nav_back();
                }
            }
            End::Banner(away) => {
                if let Some(bn) = self.builtin_shell.banner() {
                    bn.lift_end(away);
                }
                if away {
                    self.put_banners_away(true);
                }
            }
            End::Shade(_) => {}
            End::Free => {
                if let Some(pull) = held.pull {
                    self.nav_free(pull, held.gesture.moved(), v);
                }
            }
            End::Apps(_) | End::Bottom(_) if held.pull.is_some() => {
                let (stage, way) = match held.pull {
                    Some(Pull::Recents { way, .. }) => (OverviewStage::Overview, way),
                    Some(Pull::Apps { way, .. }) => (OverviewStage::AppGrid, way),
                    _ => (OverviewStage::Desktop, 1.0),
                };
                // From the edge without a pause it leads to the desktop, and that is already here; all
                // programs come with a flick, as from above the edge.
                let go = match end {
                    End::Apps(go) => go,
                    End::Bottom(Target::Home) => stage == OverviewStage::AppGrid,
                    end => end == End::Bottom(Target::Recents),
                };
                self.finish_overview_gesture(if go { stage } else { OverviewStage::Desktop }, -v.1 * 1000.0 / way, 0.0);
            }
            // Down on the dock over a program: it goes away again.
            End::Apps(_) => {
                if held.gesture.moved().1 > 0.0 {
                    self.nav_dock_away();
                }
            }
            End::Bottom(target) if self.tablet_nav.row.is_none() => {
                // From the open programs or all programs: to the desktop.
                if target == Target::Home && self.builtin_shell.is_overview_visible() {
                    self.nav_all_away(None);
                    self.close_overview(false);
                }
            }
            End::Bottom(Target::Home) if self.nav_home_to_pip() => {}
            End::Bottom(Target::Home) => self.nav_fly_home(v),
            End::Bottom(Target::Recents) => {
                if let Some(row) = self.tablet_nav.row.as_mut() {
                    row.phase = Phase::Recents;
                }
                self.open_overview(0);
            }
            End::Bottom(Target::Switch(n)) => {
                self.nav_dock_away();
                self.nav_settle(n, v);
            }
            End::Bottom(Target::Same) => self.nav_settle(0, v),
        }
        self.mark_dirty();
        true
    }

    /// The row goes down with the window `n` places further in the middle.
    fn nav_settle(&mut self, n: i32, v: (f64, f64)) {
        let animate = self.wm.animations_enabled();
        let Some(row) = self.tablet_nav.row.as_mut() else { return };
        let to = (row.current as i32 + n).clamp(0, row.ids.len() as i32 - 1) as usize;
        row.current = to;
        row.phase = Phase::Settle;
        let pitch = row.pitch();
        row.pos.set_target_with_velocity(to as f64, v.0 * 1000.0 / pitch, animate);
        row.up.set_target_with_velocity(0.0, -v.1 * 1000.0 / f64::from(row.screen.size.h), animate);
        row.side.set_target(1.0, animate);
        let id = row.ids[to];
        self.nav_show(id);
        if self.wm.active_window_id.map(|a| self.tablet_page(self.wm.root_owner_of(a))) != Some(id) {
            let _ = self.wm_focus_window(id);
        }
        self.nav_apply();
    }

    /// A program puts itself away ("back" on its first page): it goes home as with the gesture.
    pub(crate) fn nav_leaves(&mut self, id: u64) -> bool {
        if !self.tablet_mode.holds(id) || self.tablet_nav.held.is_some() || self.tablet_nav.row.is_some() {
            return false;
        }
        let Some((output, geo)) = self.wm.window_by_id(id).filter(|w| !w.minimized).map(|w| self.output_geometry_for_window(&w.window)).and_then(|geo| {
            let output = self.space.outputs().find(|o| self.space.output_geometry(o) == Some(geo))?;
            Some((output.name(), geo))
        }) else {
            return false;
        };
        if self.wm.active_window_id != Some(id) || self.builtin_shell.is_overview_visible() || !self.nav_make_row(&output, geo) {
            return false;
        }
        let page = self.tablet_page(id);
        if self.tablet_nav.row.as_ref().is_none_or(|r| r.ids.get(r.current) != Some(&page)) {
            self.tablet_nav.row = None;
            return false;
        }
        self.nav_fly_home((0.0, 0.0));
        self.mark_dirty();
        true
    }

    /// A film that plays over the whole screen goes on as a small picture when the person goes home
    /// (`createWindowAnimationToPip` of Launcher3). The program asks for that on Android
    /// (`setAutoEnterEnabled`); here the player it announces tells. One picture at a time.
    fn nav_home_to_pip(&mut self) -> bool {
        let Some(id) = self.tablet_nav.row.as_ref().and_then(|r| r.ids.get(r.current).copied()) else { return false };
        let plays = self.builtin_shell.player.as_ref().filter(|p| p.playing).is_some_and(|p| {
            self.wm.window_by_id(id).is_some_and(|w| p.is_of(&w.window.app_id_and_title().0, self.wm_window_pid(&w.window)))
        });
        if !plays
            || self.wm_fullscreen_output(id).is_none()
            || self.tablet_partner(id).is_some()
            || !self.wm_pip_allowed(id)
            || self.wm.windows.iter().any(|w| w.pip.is_some() && !w.minimized)
        {
            return false;
        }
        self.tablet_nav.row = None;
        self.tablet_nav.dock = None;
        self.wm_make_pip(id);
        self.nav_all_away(None);
        self.nav_release_windows();
        self.sync_dock_visibility();
        true
    }

    fn nav_fly_home(&mut self, v: (f64, f64)) {
        let animate = self.wm.animations_enabled();
        let Some(row) = self.tablet_nav.row.as_ref() else { return };
        let Some((id, w)) = row.ids.get(row.current).and_then(|id| self.wm.window_by_id(*id)).map(|w| (w.id, w)) else {
            self.tablet_nav.row = None;
            return;
        };
        let screen = row.screen;
        let _ = w;
        // The programs of a pair go to one place in the middle over the dock, without icons
        // (`mIsSwipeForSplit`, `HomeAnimationFactory.getWindowTargetRect`).
        let partner = self.tablet_partner(id);
        let middle = partner.map(|_| {
            let side = f64::from(self.wm.settings.dock.icon_size.clamp(32, 72));
            let bar = self.dock_at_bottom().then(|| self.builtin_shell.dock().map(|d| f64::from(d.glass_rect().h) + 8.0)).flatten().unwrap_or(96.0);
            let s = screen.to_f64();
            Rectangle::new((s.loc.x + (s.size.w - side) / 2.0, s.loc.y + s.size.h - bar - side / 2.0).into(), (side, side).into())
        });
        let mut from: Vec<_> = [Some(id), partner]
            .into_iter()
            .flatten()
            .filter_map(|id| {
                let w = self.wm.window_by_id(id)?;
                let (app, _) = w.window.app_id_and_title();
                let home = || self.builtin_shell.home_icon(id, &app).filter(|_| screen == self.builtin_shell.last_output_geo).map(|h| h.0);
                let to = middle.or_else(home).unwrap_or_else(|| self.dock_icon_rect_for_window(id, &app, screen).0);
                let mut flight = Flight::new(w.visual_transform(), to, v);
                flight.in_pair = middle.is_some();
                Some((id, flight))
            })
            .collect();
        if from.is_empty() {
            return;
        }
        if !animate {
            self.nav_all_away(None);
            self.tablet_nav.row = None;
            return;
        }
        if let Some((id, flight)) = from.first_mut().filter(|_| partner.is_none()) {
            let app = self.wm.window_by_id(*id).map(|w| w.window.app_id_and_title().0).unwrap_or_default();
            flight.with_icon = self.builtin_shell.fly_icon(*id, &app);
        }
        if let Some(row) = self.tablet_nav.row.as_mut() {
            row.caught = None;
            row.side.set_target(0.0, true);
            row.phase = Phase::Home(from);
        }
        self.tablet_nav.dock = None;
        self.sync_dock_visibility();
    }

    /// Puts every window into the dock without showing it; `last` with a nod of its icon.
    fn nav_all_away(&mut self, last: Option<u64>) {
        let ws = self.wm.workspaces.active();
        let ids: Vec<u64> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == ws && !w.minimized && w.pip.is_none() && w.window.alive() && self.wm.owner_of(w.id).is_none())
            .map(|w| w.id)
            .collect();
        let was = std::mem::replace(&mut self.wm.settings.appearance.animations, false);
        self.tablet_mode.all_away = true;
        for id in ids {
            let _ = self.wm_minimize_window(id);
        }
        self.tablet_mode.all_away = false;
        self.wm.settings.appearance.animations = was;
        if let Some(app) = last.and_then(|id| self.wm.window_by_id(id)).map(|w| w.window.app_id_and_title().0) {
            self.trigger_dock_accept_pulse(last, &app);
        }
    }

    /// A window that was in the dock takes its place in the row, unseen.
    pub(crate) fn nav_show(&mut self, id: u64) {
        for id in [Some(id), self.tablet_partner(id)].into_iter().flatten() {
            self.nav_show_one(id);
        }
    }

    fn nav_show_one(&mut self, id: u64) {
        if self.wm.window_by_id(id).is_some_and(|w| w.minimized) {
            let was = std::mem::replace(&mut self.wm.settings.appearance.animations, false);
            let _ = self.wm_unminimize_window(id);
            self.wm.settings.appearance.animations = was;
        }
    }

    /// Puts the windows where the row says.
    fn nav_apply(&mut self) {
        let Some(row) = self.tablet_nav.row.as_ref() else { return };
        let mid = row.pos.value();
        let near: Vec<u64> =
            row.ids.iter().enumerate().filter(|(j, _)| (*j as f64 - mid).abs() < 1.4).map(|(_, id)| *id).collect();
        for id in near {
            self.nav_show(id);
        }
        let Some(row) = self.tablet_nav.row.as_ref() else { return };
        let ws = self.wm.workspaces.active();
        let up = row.up.value();
        let mut over_current = false;
        let mut changes = Vec::new();
        for w in &self.wm.windows {
            if w.workspace != ws || w.minimized || !w.placed || self.output_geometry_for_window(&w.window) != row.screen {
                continue;
            }
            let rect = w.frame_rect().to_f64();
            let page = self.tablet_page(w.id);
            let place = row.ids.iter().position(|id| *id == page);
            let is_current = place == Some(row.current);
            // A dialog goes with the window it lies on; what lies under the current one is hidden.
            let j = place.or_else(|| {
                let root = self.tablet_page(self.wm.root_owner_of(w.id));
                row.ids.iter().position(|id| *id == root)
            });
            over_current |= is_current;
            let Some(j) = j.or_else(|| over_current.then_some(row.current)) else {
                changes.push((w.id, hidden(rect)));
                continue;
            };
            let at = mid - j as f64;
            // Neighbours wait a little further away until they are asked for.
            let side = row.side.value();
            let beside = if j == row.current { 0.0 } else { (1.0 - side) * 0.45 * at.signum() };
            let mut to = WindowVisualTransform {
                rect: row.carry(rect, at + beside),
                alpha: if j == row.current { 1.0 } else { side as f32 },
                roundness: smoothstep(0.0, 0.05, up.max(at.abs() * 0.5)) as f32 * card_roundness(row.scale()),
                shadow_alpha: smoothstep(0.0, 0.05, up.max(at.abs() * 0.5)) as f32,
            };
            if j == row.current {
                let caught = row.caught.as_ref().and_then(|(at, t)| Some((&at.iter().find(|(id, _)| *id == w.id)?.1, t)));
                if let Some((from, t)) = caught {
                    to.rect = mix(from.rect, to.rect, t.value());
                    to.alpha = from.alpha + (1.0 - from.alpha) * t.value() as f32;
                }
                if let Phase::Home(flights) = &row.phase {
                    if let Some((_, flight)) = flights.iter().find(|(id, _)| *id == w.id) {
                        to = flight.sample();
                    }
                }
            }
            changes.push((w.id, to));
        }
        for (id, transform) in changes {
            if let Some(w) = self.wm.window_by_id_mut(id) {
                w.anim = Some(WindowAnim::Held { transform });
            }
        }
        self.mark_dirty();
    }

    fn nav_release_windows(&mut self) {
        for w in &mut self.wm.windows {
            if matches!(w.anim, Some(WindowAnim::Held { .. })) {
                w.anim = None;
            }
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    pub(crate) fn tick_tablet_nav(&mut self, now: Duration) {
        let on = self.tablet_mode.is_on();
        if !on && self.tablet_nav.held.is_some() {
            self.nav_cancel();
        }
        self.tablet_nav.frame = now;
        let hint_wanted = self.nav_hint_wanted();
        if !on && self.tablet_nav.hint.is_none() && !self.tablet_nav.is_active() {
            return;
        }
        let dt = self.tablet_nav.last_tick.map_or(Duration::from_millis(16), |t| now.saturating_sub(t)).min(Duration::from_millis(50));
        let animate = self.wm.animations_enabled();
        let nav = &mut self.tablet_nav;
        let hint = nav.hint.get_or_insert_with(|| Spring1D::settled(0.0, unit(300.0)));
        hint.set_target(f64::from(u8::from(hint_wanted.is_some())), animate);
        hint.advance(dt);
        nav.awake = nav.awake.and_then(|t| t.checked_sub(dt)).filter(|t| !t.is_zero());
        self.nav_tick_peek(dt);
        self.nav_tick_overview(dt);
        let nav = &mut self.tablet_nav;

        let ms = now.as_millis() as u32;
        if nav.held.as_mut().is_some_and(|h| h.gesture.tick(ms)) {
            self.nav_follow();
        }
        let on_card = self.tablet_nav.held.as_ref().is_some_and(|h| h.gesture.zone == Zone::Cards && h.gesture.rests(ms));
        // A press of the mouse that rests belongs to the program.
        if let Some(pos) = self.tablet_nav.held.as_ref().filter(|h| h.source == Source::Mouse && h.gesture.rests(ms)).map(|h| h.gesture.start()) {
            self.nav_give_press(pos.into(), ms);
        }
        // A finger that rests on a card is about to lift it.
        if on_card {
            self.tablet_nav.held = None;
            self.finger_give(ms);
            if let Some(ov) = self.builtin_shell.overview_mut() {
                ov.press_has_waited(Duration::from_millis(250));
            }
        }
        if let Some(a) = self.tablet_nav.arrow.as_mut() {
            if !a.advance(dt) {
                self.tablet_nav.arrow = None;
            }
        }
        self.nav_tick_row(dt);
        self.nav_tick_preview(dt);

        let hint = self.tablet_nav.hint.map_or(0.0, |h| h.value());
        let lift = self.tablet_nav.row.as_ref().filter(|r| matches!(r.phase, Phase::Finger)).map_or(0.0, |r| r.up.value().min(0.12) / 0.12);
        self.wm.nav_draw.icon = self.tablet_nav.row.as_ref().and_then(|row| {
            let Phase::Home(flights) = &row.phase else { return None };
            let (_, flight) = flights.first().filter(|(_, f)| f.with_icon)?;
            let (place, seen) = flight.icon();
            Some((row.screen, place, seen))
        });
        let lands = self.wm.nav_draw.icon.is_some().then(|| self.tablet_nav.row.as_ref()).flatten().and_then(|row| {
            let Phase::Home(flights) = &row.phase else { return None };
            let w = self.wm.window_by_id(flights.first()?.0)?;
            (row.screen == self.builtin_shell.last_output_geo).then(|| (w.id, w.window.app_id_and_title().0))
        });
        let home = lands.as_ref().and_then(|(id, app)| self.builtin_shell.home_icon(*id, app));
        // The icon of the desktop is where it lands, not the one of the dock.
        let lands = lands.filter(|_| home.is_none());
        if let Some(desktop) = self.builtin_shell.desktop_mut() {
            desktop.set_flying(home.as_ref().and_then(|(_, path)| path.as_deref()));
        }
        if let Some(dock) = self.builtin_shell.dock_mut() {
            dock.set_flying(lands.as_ref().map(|(id, app)| (*id, app.as_str())));
        }
        let name = hint_wanted.or_else(|| self.wm.nav_draw.hint.as_ref().map(|h| h.0.clone()));
        let draw = &mut self.wm.nav_draw;
        draw.ids.get_or_insert_with(|| (Id::new(), Id::new()));
        draw.plates.get_or_insert_with(|| (Id::new(), Id::new()));
        draw.dots.resize_with(ARROW_DOTS + 1, Id::new);
        draw.hint = name.filter(|_| hint > 0.004).map(|n| (n, hint as f32, lift as f32));
        draw.carries = self.tablet_nav.row.is_some();
        let arrow = self.tablet_nav.arrow.as_ref().map(|a| (a.screen, a.sample()));
        self.wm.nav_draw.arrow = arrow.and_then(|(screen, s)| {
            let o = self.space.outputs().find(|o| self.space.output_geometry(o) == Some(screen))?;
            Some((o.name(), s))
        });
        self.tablet_nav.last_tick = self.tablet_nav.is_active().then_some(now);
    }

    /// The bar and the dock over a fullscreen window while the edges are awake.
    fn nav_tick_peek(&mut self, dt: Duration) {
        let panel = self.shell_primary_output_name().and_then(|n| self.nav_output(&n));
        let full = panel.is_some_and(|(o, _)| self.active_fullscreen_on_output(&o).is_some());
        // The mouse rests on the dock or the bar: they stay.
        let on_bars = matches!(
            self.pointer.current_focus(),
            Some(PointerFocusTarget::ShellLayer(ShellLayerId::Dock | ShellLayerId::TopBar))
        );
        if on_bars && self.tablet_nav.awake.is_some() {
            self.tablet_nav.awake = Some(ARMED);
        }
        let want = self.tablet_nav.awake.is_some();
        let animate = self.wm.animations_enabled();
        let nav = &mut self.tablet_nav;
        if !full {
            nav.peek = None;
            nav.awake = None;
        } else if want || nav.peek.is_some() {
            let p = nav.peek.get_or_insert_with(|| Spring1D::settled(0.0, unit(300.0)));
            p.set_target(f64::from(u8::from(want)), animate);
            p.advance(dt);
            if !want && p.is_settled() {
                nav.peek = None;
            }
        }
        let peek = nav.peek.map(|p| p.value().clamp(0.0, 1.0));
        if self.builtin_shell.set_fullscreen_peek(peek) {
            self.sync_dock_visibility();
            self.schedule_pointer_focus_refresh();
        }
    }

    /// The line at the bottom edge, on the monitor with the panels.
    fn nav_hint_wanted(&self) -> Option<String> {
        if !self.tablet_mode.is_on() || !self.wm.settings.desktop.gesture_hint {
            return None;
        }
        let name = self.shell_primary_output_name().or_else(|| self.space.outputs().next().map(|o| o.name()))?;
        let (o, _) = self.nav_output(&name)?;
        let covered = self.active_fullscreen_on_output(&o).is_some() && self.tablet_nav.awake.is_none();
        (!covered && !self.is_session_locked()).then_some(name)
    }

    fn nav_tick_row(&mut self, dt: Duration) {
        let Some(row) = self.tablet_nav.row.as_mut() else { return };
        row.pos.advance(dt);
        row.up.advance(dt);
        row.side.advance(dt);
        if let Some((_, t)) = row.caught.as_mut() {
            t.advance(dt);
            if t.is_settled() {
                row.caught = None;
            }
        }
        let current = row.ids.get(row.current).copied();
        let done = match &mut row.phase {
            Phase::Finger => false,
            Phase::Settle => row.pos.is_settled() && row.up.is_settled(),
            Phase::Home(flights) => {
                flights.iter_mut().for_each(|(_, f)| f.advance(dt));
                flights.iter().all(|(_, f)| f.is_over())
            }
            Phase::Recents => {
                if self.builtin_shell.is_overview_open() {
                    self.builtin_shell.overview_progress() > 0.995
                } else {
                    // Closed before it was fully there: the row goes back down.
                    row.phase = Phase::Settle;
                    row.up.set_target(0.0, true);
                    row.pos.set_target(row.current as f64, true);
                    false
                }
            }
        };
        if !done {
            self.nav_apply();
            return;
        }
        let Some(row) = self.tablet_nav.row.take() else { return };
        match row.phase {
            // No icon nods for a pair.
            Phase::Home(flights) => {
                let one = flights.len() == 1;
                let on_desktop = current.is_some_and(|id| {
                    let app = self.wm.window_by_id(id).map(|w| w.window.app_id_and_title().0).unwrap_or_default();
                    self.builtin_shell.home_icon(id, &app).is_some()
                });
                self.nav_all_away(current.filter(|_| one && !on_desktop));
            }
            Phase::Settle => self.tablet_nav.order = Some((row.ids, row.current)),
            Phase::Finger | Phase::Recents => {}
        }
        self.nav_release_windows();
    }

    fn nav_begin_preview(&mut self, left: bool) {
        // One that is still on its way back stands still at once.
        if let Some(Closes::Dialog(id)) = self.tablet_nav.preview.take().map(|p| p.what) {
            self.nav_let_go(id);
        }
        let what = match self.back_target() {
            Back::Panel(control) => Closes::Panel(control),
            Back::Dialog(id) => Closes::Dialog(id),
            _ => return,
        };
        if !self.wm.animations_enabled() {
            return;
        }
        if let Closes::Panel(control) = what {
            self.popover_pull_begin(control);
        }
        self.tablet_nav.preview = Some(Preview { what, left, at: Spring1D::settled(0.0, unit(600.0)), stays: None });
    }

    /// Returns true when "back" is done with this.
    fn nav_end_preview(&mut self, go: bool) -> bool {
        let Some(p) = self.tablet_nav.preview.as_mut() else { return false };
        match p.what {
            Closes::Panel(_) => {
                self.tablet_nav.preview = None;
                self.popover_pull_end(!go, 0.0);
                go
            }
            Closes::Dialog(_) => {
                if go {
                    p.stays = Some(CLOSE_TIME);
                } else {
                    p.at.set_target(0.0, true);
                }
                false
            }
        }
    }

    fn nav_let_go(&mut self, id: u64) {
        if let Some(w) = self.wm.window_by_id_mut(id).filter(|w| matches!(w.anim, Some(WindowAnim::Held { .. }))) {
            w.anim = None;
        }
        self.mark_dirty();
    }

    fn nav_tick_preview(&mut self, dt: Duration) {
        let Some(p) = self.tablet_nav.preview.as_mut() else { return };
        p.at.advance(dt);
        if let Some(t) = p.stays {
            p.stays = t.checked_sub(dt).filter(|t| !t.is_zero());
            if p.stays.is_none() {
                p.at.set_target(0.0, true);
            }
        }
        let (what, left, at) = (p.what, p.left, p.at.value().clamp(0.0, 1.0));
        let done = p.at.is_settled() && p.at.target() == 0.0 && p.stays.is_none();
        match what {
            Closes::Panel(_) => self.popover_pull_to(1.0 - 0.10 * at),
            Closes::Dialog(id) => {
                let rests = done && self.tablet_nav.held.is_none();
                let Some(w) = self.wm.window_by_id_mut(id).filter(|_| !rests) else {
                    self.tablet_nav.preview = None;
                    return self.nav_let_go(id);
                };
                // Smaller, and a little aside: away from the edge the finger comes from.
                let rect = w.frame_rect().to_f64();
                let k = 1.0 - 0.14 * at;
                let size = Size::from((rect.size.w * k, rect.size.h * k));
                let aside = if left { 22.0 } else { -22.0 } * at;
                let loc = rect.loc + Point::from(((rect.size.w - size.w) / 2.0 + aside, (rect.size.h - size.h) / 2.0));
                w.anim = Some(WindowAnim::Held {
                    transform: WindowVisualTransform {
                        rect: Rectangle::new(loc, size),
                        alpha: (1.0 - 0.18 * at) as f32,
                        roundness: 1.0,
                        shadow_alpha: 1.0,
                    },
                });
                self.mark_dirty();
            }
        }
    }

    fn back_target(&self) -> Back {
        if self.osk_can_close() {
            return Back::Keyboard;
        }
        if self.builtin_shell.is_record_panel_open() {
            return Back::Record;
        }
        if self.builtin_shell.is_sound_sheet_open() {
            return Back::Sound;
        }
        if self.builtin_shell.is_shot_card_shown() {
            return Back::Shot;
        }
        if self.builtin_shell.is_context_menu_open() {
            return Back::Menu;
        }
        if self.builtin_shell.is_control_center_open() {
            return Back::Panel(true);
        }
        if self.builtin_shell.is_calendar_open() {
            return Back::Panel(false);
        }
        if self.builtin_shell.is_switcher_open() {
            return Back::Switcher;
        }
        if self.builtin_shell.is_overview_open() {
            return Back::Overview;
        }
        let Some(w) = self.wm.active_window_id.and_then(|id| self.wm.window_by_id(id)).filter(|w| !w.minimized) else {
            return if self.builtin_shell.desktop().is_some_and(|d| d.has_open()) { Back::Folder } else { Back::Nothing };
        };
        // A dialog of a program is closed; everything else knows the key.
        if self.wm.owner_of(w.id).is_some() || w.is_modal { Back::Dialog(w.id) } else { Back::Key }
    }

    #[doc(hidden)]
    pub fn nav_back_for_tests(&mut self) {
        self.nav_back();
    }

    /// "Back": the first thing that can be closed or gone back from.
    pub(crate) fn nav_back(&mut self) {
        match self.back_target() {
            Back::Keyboard => self.osk_call(Some(false)),
            Back::Record => {
                self.leave_record_panel();
            }
            Back::Sound => {
                self.leave_sound_sheet();
            }
            Back::Shot => {
                self.leave_shot_card();
            }
            Back::Menu => {
                self.close_context_menu();
            }
            Back::Panel(true) => self.close_control_center(),
            Back::Panel(false) => self.close_calendar_popover(),
            Back::Switcher => self.cancel_window_switcher(),
            Back::Overview if self.tablet_unstage() => {}
            Back::Overview => self.close_overview(true),
            Back::Dialog(id) => {
                let _ = self.wm_close_window(id);
            }
            Back::Key => self.inject_chord(KEY_BACK, &[]),
            Back::Folder => self.close_desktop_folder(),
            Back::Nothing => {}
        }
    }
}

/// What "back" would do now.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Back {
    /// The folder open on the desktop.
    Folder,
    Keyboard,
    Record,
    Sound,
    Shot,
    Menu,
    Panel(bool),
    Switcher,
    Overview,
    Dialog(u64),
    Key,
    Nothing,
}

/// Corners of the programs in the row, in pixels: as round as those of the screen of a phone.
pub(crate) const CARD_CORNER: f64 = 24.0;

/// The same corners whatever the size: `roundness` is counted in those of a window and shrinks
/// with it.
pub(crate) fn card_roundness(scale: f64) -> f32 {
    (CARD_CORNER / f64::from(crate::decorations::WINDOW_CORNER_RADIUS) / scale.max(0.05)) as f32
}

fn hidden(rect: Rectangle<f64, Logical>) -> WindowVisualTransform {
    WindowVisualTransform { rect, alpha: 0.0, roundness: 0.0, shadow_alpha: 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(up: f64, pos: f64) -> Row {
        Row {
            ids: vec![1, 2, 3],
            current: 0,
            pos: Spring1D::settled(pos, unit(300.0)),
            up: Spring1D::settled(up, unit(300.0)),
            side: Spring1D::settled(1.0, unit(300.0)),
            base: (0.0, 0.0),
            caught: None,
            screen: Rectangle::from_size((1280, 800).into()),
            bottom: 700.0,
            phase: Phase::Finger,
        }
    }

    #[test]
    fn a_row_at_rest_is_the_windows_themselves() {
        let r = Rectangle::new((0.0, 34.0).into(), (1280.0, 666.0).into());
        assert_eq!(row(0.0, 0.0).carry(r, 0.0), r);
    }

    #[test]
    fn a_lifted_window_stays_on_the_screen_and_shrinks_steadily() {
        let r = Rectangle::new((0.0, 34.0).into(), (1280.0, 666.0).into());
        let mut width = 1281.0;
        for i in 0..=80 {
            let c = row(f64::from(i) / 100.0, 0.0).carry(r, 0.0);
            assert!(c.size.w < width && c.size.w > 480.0, "{c:?}");
            assert!(c.loc.y > -40.0, "{i}: {c:?}");
            assert!((c.loc.x + c.size.w / 2.0 - 640.0).abs() < 1e-6);
            width = c.size.w;
        }
    }

    #[test]
    fn neighbours_stand_side_by_side_with_a_gap() {
        let r = Rectangle::new((0.0, 34.0).into(), (1280.0, 666.0).into());
        let w = row(0.3, 0.4);
        let (a, b) = (w.carry(r, 0.4), w.carry(r, 0.4 - 1.0));
        let gap = a.loc.x - (b.loc.x + b.size.w);
        assert!((gap - GAP * w.scale()).abs() < 1e-6, "{gap}");
    }

    /// Needs a GPU, like `tablet_mode::tests::wave_frames`. Writes the arrow on its way.
    #[test]
    #[ignore]
    fn arrow_frames() {
        use smithay::{
            backend::{
                allocator::Fourcc,
                renderer::{gles::GlesTexture, gles::Uniform, Bind, Color32F, ExportMem, Frame, Offscreen, Renderer},
            },
            utils::{Physical, Transform},
        };
        let node = std::env::var("FAVOR_RENDER_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
        let dir = std::path::PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        let mut gles = crate::headless::open_renderer(&node).expect("open GPU");
        let mut cache = crate::render::ShaderCache::default();
        let shaders = cache.get_or_compile(&mut gles).expect("shaders");
        let size = Size::<i32, Physical>::from((190 * 6, 240));
        let mut tex: GlesTexture = gles.create_buffer(Fourcc::Abgr8888, (size.w, size.h).into()).unwrap();
        let mut fb = gles.bind(&mut tex).unwrap();
        let mut frame = gles.render(&mut fb, size, Transform::Normal).unwrap();
        let all = [Rectangle::from_size(size)];
        frame.clear(Color32F::new(0.30, 0.36, 0.46, 1.0), &all).unwrap();
        for (row, dark) in [(0, true), (1, false)] {
            let mut a = Arrow::new(true, Rectangle::from_size((1280, 800).into()), 124.0);
            let steps = [(6.0, BackState::Entry), (12.0, BackState::Entry), (40.0, BackState::Active), (340.0, BackState::Active), (30.0, BackState::Inactive)];
            for col in 0..6 {
                if let Some((inward, state)) = steps.get(col as usize) {
                    a.follow(*inward, 0.0, 12.0, *state);
                } else {
                    a.follow(80.0, 0.0, 0.0, BackState::Active);
                    (0..20).for_each(|_| drop(a.advance(Duration::from_millis(16))));
                    a.leave(Leave::Committed);
                }
                for _ in 0..(if col == 5 { 7 } else { 40 }) {
                    a.advance(Duration::from_millis(16));
                }
                let s = a.sample();
                let (plate, line) = crate::render::back_arrow_colours([0.29, 0.56, 1.0], dark);
                let dst = Rectangle::new((190 * col, 120 * row).into(), (190, 120).into());
                frame
                    .render_pixel_shader_to(
                        &shaders.back_arrow,
                        Rectangle::from_size((190.0, 120.0).into()),
                        dst,
                        (190, 120).into(),
                        None,
                        1.0,
                        &[
                            Uniform::new("u_center", [s.center.0 as f32, 60.0]),
                            Uniform::new("u_half", [s.half.0, s.half.1]),
                            Uniform::new("u_plate", [plate[0], plate[1], plate[2], 1.0]),
                            Uniform::new("u_line", line),
                            Uniform::new("u_arrow", [s.arrow.0, s.arrow.1]),
                            Uniform::new("u_corners", [s.corners.0, s.corners.1]),
                            Uniform::new("u_side", 1.0f32),
                            Uniform::new("u_ink", s.line),
                            Uniform::new("u_alpha", s.alpha),
                        ],
                    )
                    .unwrap();
            }
        }
        let _ = frame.finish().unwrap();
        let map = gles.copy_framebuffer(&fb, Rectangle::from_size((size.w, size.h).into()), Fourcc::Abgr8888).unwrap();
        let px = gles.map_texture(&map).unwrap();
        image::save_buffer(dir.join("arrow.png"), px, size.w as u32, size.h as u32, image::ColorType::Rgba8).unwrap();
    }
}
