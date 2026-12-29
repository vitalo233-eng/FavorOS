//! A finger on the shell: the bar, the dock, the desktop, the panels, title bars.
//!
//! The shell is made for a mouse, so the first finger on it is the left button, with everything
//! that belongs to it: menus close by a tap beside them, icons are dragged from one part to
//! another. A finger that rests is the right button; a circle grows under it before that, so one
//! sees it coming and can move away. The arrow of the mouse is hidden until the mouse moves.

use std::time::Duration;

use smithay::{
    backend::{input::{ButtonState, TouchSlot}, renderer::element::Id},
    input::pointer::MotionEvent,
    utils::{Logical, Point, SERIAL_COUNTER as SCOUNTER},
};

use crate::feel::Feel;
use crate::{
    anim::{Spring1D, SpringParams},
    builtin_shell::ShellLayerId,
    focus::PointerFocusTarget,
    gestures::OverviewStage,
    nav_gestures::TOUCH_SLOP,
    state::{Backend, FavorState},
    tablet_nav::Source,
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
/// The circle starts to grow, the menu opens.
const SEEN: Duration = Duration::from_millis(170);
const HOLD: Duration = Duration::from_millis(400);
/// A finger never rests quite still.
const SLOP: f64 = TOUCH_SLOP;
/// With the menu open the finger takes the icon after this way.
const TAKE: f64 = 16.0;
/// So far a finger may slip on an icon of the dock and still mean to open it.
const DOCK_SLIP: f64 = 24.0;

const GROW: SpringParams = SpringParams { stiffness: 260.0, damping: 32.0, epsilon_pos: 0.002, epsilon_vel: 0.01 };

#[derive(Debug, Clone, Copy, PartialEq)]
enum On {
    /// The left button of the mouse.
    Shell(ShellLayerId),
    /// A title bar has its own way with fingers; here only for the menu.
    Title(u64),
    /// Beside an open menu or panel: it closes; nobody else is told.
    Beside,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Down,
    Moves,
    Menu,
    /// It pulls the icons of a dock that has more of them than fit.
    Scrolls,
    /// It went over the desktop without having rested first: nothing is carried nor marked.
    Passes,
    /// It pulls the pages of the desktop.
    Pages,
}

#[derive(Debug)]
struct Press {
    by: Source,
    on: On,
    start: Point<f64, Logical>,
    at: Point<f64, Logical>,
    /// How long it has been down.
    age: Duration,
    phase: Phase,
    /// It may become the right button.
    holds: bool,
    /// The press was given. At an edge it waits until it is clear that no gesture is meant.
    given: bool,
}

impl Press {
    /// It is held back on a part of the shell with text fields.
    fn may_mean_text(&self) -> bool {
        use ShellLayerId::{Banner, CalendarPopover, ControlCenter, Overview};
        !self.given && matches!(self.on, On::Shell(Overview | ControlCenter | CalendarPopover | Banner))
    }
}

/// The circle under the finger.
#[derive(Debug, Clone)]
pub struct Ring {
    pub at: Point<f64, Logical>,
    pub grown: Spring1D,
    pub alpha: Spring1D,
    pub id: Id,
}

/// The fingers that lie on the screen, as the touchscreen tells it.
#[derive(Debug, Default)]
struct Lying(Vec<TouchSlot>);

impl Lying {
    /// Returns true when this is the first finger, so that nothing of earlier ones can go on.
    fn down(&mut self, slot: TouchSlot) -> bool {
        // It comes down a second time: its end was never told.
        self.0.retain(|s| *s != slot);
        let first = self.0.is_empty();
        self.0.push(slot);
        first
    }

    fn up(&mut self, slot: TouchSlot) -> bool {
        let n = self.0.len();
        self.0.retain(|s| *s != slot);
        self.0.len() != n
    }
}

#[derive(Debug, Default)]
pub struct Finger {
    lying: Lying,
    press: Option<Press>,
    ring: Option<Ring>,
    last_tick: Option<Duration>,
    /// Fingers are used now, not the mouse.
    pub active: bool,
    /// There is, or was, a mouse or a touchpad.
    pointer_seen: bool,
}

impl Finger {
    pub fn is_active(&self) -> bool {
        self.ring.is_some() || self.press.as_ref().is_some_and(|p| (p.holds || p.may_mean_text()) && p.phase == Phase::Down)
    }

    /// Fingers are used and none is on the shell now.
    pub fn is_away(&self) -> bool {
        self.active && self.press.is_none()
    }

    pub fn is_down(&self) -> bool {
        self.press.is_some()
    }

    /// A finger lies on the dock.
    pub fn press_on_dock(&self) -> bool {
        self.press.as_ref().is_some_and(|p| p.on == On::Shell(ShellLayerId::Dock))
    }

    pub fn ring(&self) -> Option<&Ring> {
        self.ring.as_ref()
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// A finger comes down. With the first one everything begins anew: a finger whose end got lost
    /// would hold the screen for good, and no gesture nor a long dock would follow a finger again.
    pub(crate) fn finger_lies(&mut self, slot: TouchSlot, time: u32) {
        if !self.finger.lying.down(slot) {
            return;
        }
        if self.nav_held_by_finger() {
            self.nav_cancel();
        }
        if self.finger.press.as_ref().is_some_and(|p| matches!(p.by, Source::Finger(_))) {
            self.finger_cancel(time);
        }
        self.forget_lost_buttons(time);
        if let Some(touch) = self.seat.get_touch().filter(|t| t.is_grabbed()) {
            touch.cancel(self);
        }
    }

    /// Returns true when the finger was down.
    pub(crate) fn finger_lifts(&mut self, slot: TouchSlot) -> bool {
        self.finger.lying.up(slot)
    }

    pub(crate) fn no_finger_lies(&mut self) {
        self.finger.lying = Lying::default();
    }

    /// Returns true when the finger is dealt with here.
    pub(crate) fn finger_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) -> bool {
        self.something_moves();
        if !std::mem::replace(&mut self.finger.active, true) {
            self.mark_dirty();
        }
        // Other fingers beside the first one do nothing on the shell.
        if let Some(p) = self.finger.press.as_ref() {
            return matches!(p.on, On::Shell(_)) && self.finger_on_shell(pos).is_some();
        }
        if self.is_session_locked() || self.pointer.is_grabbed() {
            return false;
        }
        let shell = self.finger_on_shell(pos);
        if shell == Some(ShellLayerId::Overview) && self.finger_on_handle(pos) {
            self.nav_forget_wait();
        }
        let waits = self.nav_waits(slot);
        let on = match self.surface_under(pos) {
            _ if shell.is_some() => On::Shell(shell.unwrap_or(ShellLayerId::Desktop)),
            // A tap beside an open menu or panel closes it, whatever lies there.
            _ if waits && self.finger_can_close() => On::Beside,
            _ if !waits && self.shell_on_pointer_button_pre(BTN_LEFT, true, pos) => On::Beside,
            Some((PointerFocusTarget::Ssd(ssd), _)) => On::Title(ssd.0.id()),
            _ => return false,
        };
        let holds = match on {
            On::Shell(layer) => self.finger_can_rest(layer),
            On::Title(_) => true,
            On::Beside => false,
        };
        self.finger.press = Some(Press { by: Source::Finger(slot), on, start: pos, at: pos, age: Duration::ZERO, phase: Phase::Down, holds, given: !waits });
        self.finger.last_tick = None;
        // The dock glides: the finger stops it and starts nothing.
        if on == On::Shell(ShellLayerId::Dock) && self.builtin_shell.dock().is_some_and(|d| d.is_gliding()) {
            if let Some(p) = self.finger.press.as_mut() {
                (p.phase, p.given) = (Phase::Scrolls, true);
            }
            self.finger_pulls_dock(pos, time, true);
            self.mark_dirty();
            return true;
        }
        if let (On::Shell(_), false) = (on, waits) {
            self.finger_moves_pointer(pos, time);
            self.finger_button(BTN_LEFT, ButtonState::Pressed, time);
        }
        self.mark_dirty();
        !matches!(on, On::Title(_))
    }

    pub(crate) fn finger_motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) -> bool {
        let Some(p) = self.finger.press.as_mut() else { return false };
        if p.by != Source::Finger(slot) {
            return false;
        }
        p.at = pos;
        if p.phase == Phase::Scrolls {
            self.finger_pulls_dock(pos, time, false);
            return true;
        }
        if p.phase == Phase::Pages {
            self.finger_pulls_page(pos, time);
            return true;
        }
        self.finger_give(time);
        let Some(p) = self.finger.press.as_mut() else { return true };
        let way = (pos.x - p.start.x).hypot(pos.y - p.start.y);
        let (on, phase, start) = (p.on, p.phase, p.start);
        let scrolls = on == On::Shell(ShellLayerId::Dock) && self.dock_overfull();
        let on_dock = matches!(on, On::Shell(ShellLayerId::Dock | ShellLayerId::SideDock(_)));
        let Some(p) = self.finger.press.as_mut() else { return true };
        match phase {
            // It went along the dock without having rested: nothing is carried nor started.
            Phase::Down if on_dock && !scrolls && way > DOCK_SLIP => {
                p.phase = Phase::Passes;
                self.finger_ring_leaves(false);
                if let On::Shell(layer) = on {
                    self.finger_drop_press(layer, time);
                }
                self.mark_dirty();
                return true;
            }
            // The icon grows under the finger and would take that for its way.
            Phase::Down if on_dock && !scrolls => return true,
            Phase::Down if way > if scrolls { TOUCH_SLOP } else { SLOP } => {
                p.phase = Phase::Moves;
                self.finger_ring_leaves(false);
                if on == On::Shell(ShellLayerId::Desktop) && self.tablet_mode.is_on() {
                    let phase = self.finger_takes_page(start, pos, time);
                    if let Some(p) = self.finger.press.as_mut() {
                        p.phase = phase;
                    }
                    if phase == Phase::Moves {
                        self.finger_moves_pointer(pos, time);
                    } else {
                        self.finger_drop_press(ShellLayerId::Desktop, time);
                    }
                    self.mark_dirty();
                    return true;
                }
                // Whatever its way: an icon is carried by a finger that rested on it first.
                if scrolls {
                    if let Some(p) = self.finger.press.as_mut() {
                        p.phase = Phase::Scrolls;
                    }
                    self.finger_drop_press(ShellLayerId::Dock, time);
                    self.finger_pulls_dock(pos, time, true);
                    return true;
                }
            }
            // The menu is open and the finger goes on: it takes the icon after all.
            Phase::Menu if way > TAKE && matches!(on, On::Shell(_)) => {
                p.phase = Phase::Moves;
                self.close_context_menu();
                self.finger_moves_pointer(start, time);
                self.finger_button(BTN_LEFT, ButtonState::Pressed, time);
            }
            Phase::Menu | Phase::Passes | Phase::Pages => return true,
            // The dock would take the icon after a shorter way than decides here.
            Phase::Down if scrolls => return true,
            _ => {}
        }
        match on {
            On::Shell(_) => {
                self.finger_moves_pointer(pos, time);
                self.mark_dirty();
                true
            }
            On::Beside => true,
            On::Title(_) => false,
        }
    }

    pub(crate) fn finger_up(&mut self, slot: TouchSlot, time: u32) -> bool {
        if self.finger.press.as_ref().is_some_and(|p| p.by == Source::Finger(slot)) {
            self.finger_give(time);
        }
        let Some(p) = self.finger.press.take_if(|p| p.by == Source::Finger(slot)) else { return false };
        self.finger_ring_leaves(false);
        if p.phase == Phase::Scrolls {
            self.finger_leaves_dock(time, true);
            return true;
        }
        if p.phase == Phase::Pages {
            self.finger_leaves_page(time, false);
        }
        if let On::Shell(_) = p.on {
            if !matches!(p.phase, Phase::Menu | Phase::Passes | Phase::Pages) {
                self.finger_button(BTN_LEFT, ButtonState::Released, time);
            }
            if p.phase == Phase::Down && p.on != On::Shell(ShellLayerId::Desktop) {
                self.feel(Feel::Tap);
            }
            self.finger_leaves(time);
        }
        self.mark_dirty();
        !matches!(p.on, On::Title(_)) || p.phase == Phase::Menu
    }

    /// Parts of the shell with a menu of the right button.
    fn finger_can_rest(&self, layer: ShellLayerId) -> bool {
        match layer {
            ShellLayerId::TopBar | ShellLayerId::Dock | ShellLayerId::SideDock(_) | ShellLayerId::Desktop => true,
            // A card of a window is lifted by holding it.
            ShellLayerId::Overview => self.builtin_shell.overview_stage() == OverviewStage::AppGrid,
            _ => false,
        }
    }

    /// In tablet mode the left button of the mouse is a finger here too. The press takes its usual
    /// way (or `waits` at an edge); only its resting is watched.
    pub(crate) fn mouse_rests(&mut self, pos: Point<f64, Logical>, waits: bool) {
        if !self.tablet_mode.is_on() || self.finger.press.is_some() || self.is_session_locked() {
            return;
        }
        let Some(layer) = self.finger_on_shell(pos).filter(|l| self.finger_can_rest(*l)) else { return };
        self.finger.press = Some(Press {
            by: Source::Mouse,
            on: On::Shell(layer),
            start: pos,
            at: pos,
            age: Duration::ZERO,
            phase: Phase::Down,
            holds: true,
            given: !waits,
        });
        self.finger.last_tick = None;
        self.mark_dirty();
    }

    pub(crate) fn mouse_rest_moves(&mut self, pos: Point<f64, Logical>, time: u32) {
        let Some(p) = self.finger.press.as_mut().filter(|p| p.by == Source::Mouse) else { return };
        p.at = pos;
        let way = (pos.x - p.start.x).hypot(pos.y - p.start.y);
        match p.phase {
            Phase::Down if way > SLOP && p.on == On::Shell(ShellLayerId::Desktop) => {
                let (start, given) = (p.start, p.given);
                let phase = self.finger_takes_page(start, pos, time);
                if let Some(p) = self.finger.press.as_mut() {
                    p.phase = phase;
                }
                self.finger_ring_leaves(false);
                if given && phase != Phase::Moves {
                    self.finger_drop_press(ShellLayerId::Desktop, time);
                }
            }
            Phase::Pages => self.finger_pulls_page(pos, time),
            Phase::Down if way > SLOP => {
                p.phase = Phase::Moves;
                self.finger_ring_leaves(false);
            }
            Phase::Menu if way > TAKE => {
                p.phase = Phase::Moves;
                let start = p.start;
                self.close_context_menu();
                self.finger_moves_pointer(start, time);
                self.finger_button(BTN_LEFT, ButtonState::Pressed, time);
            }
            _ => {}
        }
    }

    pub(crate) fn mouse_rest_given(&mut self) {
        if let Some(p) = self.finger.press.as_mut().filter(|p| p.by == Source::Mouse) {
            p.given = true;
        }
    }

    /// It went over the desktop without having rested: there is nothing to press, but a menu or a
    /// panel beside it is to close.
    pub(crate) fn mouse_passes(&self) -> bool {
        self.finger.press.as_ref().is_some_and(|p| p.by == Source::Mouse && matches!(p.phase, Phase::Passes | Phase::Pages)) && !self.finger_can_close()
    }

    /// The press it was given closed what was open; its release will not be told.
    pub(crate) fn mouse_press_is_over(&mut self, time: u32) {
        if self.finger.press.as_ref().is_some_and(|p| p.by == Source::Mouse && matches!(p.phase, Phase::Passes | Phase::Pages)) {
            self.finger_drop_press(ShellLayerId::Desktop, time);
        }
    }

    /// The button is up, or a gesture took it. Returns true when its release means nothing more.
    pub(crate) fn mouse_rest_ends(&mut self, time: u32, released: bool) -> bool {
        let Some(p) = self.finger.press.take_if(|p| p.by == Source::Mouse) else { return false };
        if p.phase == Phase::Pages {
            self.finger_leaves_page(time, !released);
        }
        self.finger_ring_leaves(false);
        matches!(p.phase, Phase::Menu | Phase::Passes | Phase::Pages)
    }

    /// The finger became a gesture, or the system took it.
    pub(crate) fn finger_cancel(&mut self, time: u32) {
        let Some(p) = self.finger.press.take() else { return };
        self.finger_ring_leaves(false);
        if p.phase == Phase::Scrolls {
            self.finger_leaves_dock(time, false);
            return;
        }
        if p.phase == Phase::Pages {
            self.finger_leaves_page(time, true);
        }
        if let (On::Shell(layer), true) = (p.on, p.given && !matches!(p.phase, Phase::Menu | Phase::Passes | Phase::Pages)) {
            self.finger_drop_press(layer, time);
        }
        self.finger_leaves(time);
        self.mark_dirty();
    }

    pub(crate) fn tick_finger(&mut self, now: Duration) {
        if !self.finger.is_active() {
            self.finger.last_tick = None;
            return;
        }
        let dt = self.finger.last_tick.map_or(Duration::ZERO, |t| now.saturating_sub(t)).min(Duration::from_millis(50));
        self.finger.last_tick = Some(now);
        let animate = self.wm.animations_enabled();
        // The sheet of the programs is pulled from its search too, the shade from an answer. A finger
        // that rests there is told before it is held: it may mean the text.
        if let Some(p) = self.finger.press.as_mut().filter(|p| p.may_mean_text() && p.phase == Phase::Down) {
            if !p.holds {
                p.age += dt;
            }
            if p.age >= SEEN {
                self.finger_give(now.as_millis() as u32);
            }
        }
        if let Some(p) = self.finger.press.as_mut().filter(|p| p.holds && p.phase == Phase::Down) {
            p.age += dt;
            let (age, at) = (p.age, p.at);
            // A finger on a text field selects a word there, and has no menu.
            let on_text = favor_shell::platform::finger_is_on_text();
            if on_text {
                p.holds = false;
            }
            if !on_text && age >= SEEN && self.finger.ring.is_none() && animate {
                let mut ring = Ring { at, grown: Spring1D::settled(0.0, GROW), alpha: Spring1D::settled(0.0, GROW), id: Id::new() };
                ring.grown.set_target(1.0, true);
                ring.alpha.set_target(1.0, true);
                self.finger.ring = Some(ring);
            }
            if !on_text && age >= HOLD {
                self.finger_held(now.as_millis() as u32);
            }
        }
        if let Some(r) = self.finger.ring.as_mut() {
            r.grown.advance(dt);
            r.alpha.advance(dt);
            if r.alpha.target() == 0.0 && r.alpha.value() < 0.01 {
                self.finger.ring = None;
            }
            self.mark_dirty();
        }
        self.wm.finger_ring = self.finger.ring.clone();
    }

    /// The finger rested: the right button.
    fn finger_held(&mut self, time: u32) {
        let Some(p) = self.finger.press.as_mut() else { return };
        p.phase = Phase::Menu;
        let (on, start) = (p.on, if p.by == Source::Mouse { p.at } else { p.start });
        let given = std::mem::replace(&mut p.given, true);
        self.nav_forget_wait();
        self.finger_ring_leaves(true);
        if on != On::Beside {
            self.feel(Feel::Hold);
        }
        match on {
            On::Shell(layer) => {
                if given {
                    self.finger_drop_press(layer, time);
                }
                self.finger_moves_pointer(start, time);
                self.finger_button(BTN_RIGHT, ButtonState::Pressed, time);
                self.finger_button(BTN_RIGHT, ButtonState::Released, time);
            }
            On::Title(id) => {
                // The title bar thinks the window is being moved.
                if let Some(touch) = self.seat.get_touch() {
                    touch.cancel(self);
                }
                self.open_window_menu(id, Some(start));
            }
            On::Beside => {}
        }
        self.mark_dirty();
    }

    /// The press that waited: no gesture was meant.
    pub(crate) fn finger_give(&mut self, time: u32) {
        let Some(p) = self.finger.press.as_mut().filter(|p| !p.given) else { return };
        p.given = true;
        let (on, start, age) = (p.on, p.start, p.age);
        match on {
            On::Shell(_) => {
                let _finger = favor_shell::platform::ByFinger::after(age);
                self.finger_moves_pointer(start, time);
                self.finger_button(BTN_LEFT, ButtonState::Pressed, time);
            }
            On::Beside => {
                self.shell_on_pointer_button_pre(BTN_LEFT, true, start);
            }
            On::Title(_) => {}
        }
    }

    /// Something is open that a tap beside it closes.
    pub(crate) fn finger_can_close(&self) -> bool {
        let s = &self.builtin_shell;
        s.is_context_menu_open() || s.is_control_center_open() || s.is_calendar_open() || s.is_switcher_open()
    }

    fn finger_ring_leaves(&mut self, done: bool) {
        let animate = self.wm.animations_enabled();
        if let Some(r) = self.finger.ring.as_mut() {
            r.grown.set_target(if done { 1.35 } else { 0.6 }, animate);
            r.alpha.set_target(0.0, animate);
        }
    }

    /// A handle of selected text, or its toolbar, in the search of the programs.
    fn finger_on_handle(&self, pos: Point<f64, Logical>) -> bool {
        let Some(geo) = self.space.outputs().filter_map(|o| self.space.output_geometry(o)).find(|g| g.to_f64().contains(pos)) else { return false };
        let at = pos - geo.loc.to_f64();
        self.builtin_shell.overview().is_some_and(|o| o.text_is_at(at.x as f32, at.y as f32))
    }

    fn finger_on_shell(&self, pos: Point<f64, Logical>) -> Option<ShellLayerId> {
        match self.surface_under(pos)?.0 {
            PointerFocusTarget::ShellLayer(ShellLayerId::LockScreen) => None,
            PointerFocusTarget::ShellLayer(layer) => Some(layer),
            _ => None,
        }
    }

    /// The finger pulls the icons of the dock along.
    /// It went from `start` to `pos` over the desktop: to the side it takes the page along.
    fn finger_takes_page(&mut self, start: Point<f64, Logical>, pos: Point<f64, Logical>, time: u32) -> Phase {
        let aside = (pos.x - start.x).abs() > (pos.y - start.y).abs();
        let closes = self.finger_can_close();
        match self.builtin_shell.desktop_mut() {
            // The size of a widget is pulled at.
            Some(desk) if desk.holds_finger() => Phase::Moves,
            // The list of widgets goes down with the finger.
            Some(desk) if desk.is_picker_open() => {
                if !aside && pos.y > start.y {
                    desk.close_picker();
                }
                Phase::Passes
            }
            Some(desk) if aside && !closes && desk.has_pages() => {
                desk.pan_begin(pos.x as f32, time);
                Phase::Pages
            }
            _ => Phase::Passes,
        }
    }

    fn finger_pulls_page(&mut self, pos: Point<f64, Logical>, time: u32) {
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            desk.pan_to(pos.x as f32, time);
        }
        self.mark_dirty();
    }

    fn finger_leaves_page(&mut self, time: u32, cancelled: bool) {
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            desk.pan_end(time, cancelled);
        }
        self.mark_dirty();
    }

    fn finger_pulls_dock(&mut self, pos: Point<f64, Logical>, time: u32, begins: bool) {
        if let Some(dock) = self.builtin_shell.dock_mut() {
            if begins {
                dock.pan_begin(pos.x as f32, pos.y as f32, time);
            } else {
                dock.pan_to(pos.x as f32, pos.y as f32, time);
            }
        }
        self.mark_dirty();
    }

    /// The dock glides on; taken away by something else, it only comes to rest.
    fn finger_leaves_dock(&mut self, time: u32, glide: bool) {
        if let Some(dock) = self.builtin_shell.dock_mut() {
            dock.pan_end(time, glide);
        }
        self.finger_leaves(time);
        self.mark_dirty();
    }

    fn finger_moves_pointer(&mut self, pos: Point<f64, Logical>, time: u32) {
        let _finger = favor_shell::platform::ByFinger::new();
        self.shell_on_global_pointer_motion(pos);
        let under = self.surface_under(pos);
        let pointer = self.pointer.clone();
        pointer.motion(self, under, &MotionEvent { location: pos, serial: SCOUNTER.next_serial(), time });
        pointer.frame(self);
    }

    fn finger_button(&mut self, button: u32, state: ButtonState, time: u32) {
        let _finger = favor_shell::platform::ByFinger::new();
        let was = std::mem::replace(&mut self.tablet_nav.replay, true);
        self.pointer_button_input(button, state.into(), time);
        self.tablet_nav.replay = was;
    }

    /// The press is taken back: letting go does nothing.
    fn finger_drop_press(&mut self, layer: ShellLayerId, time: u32) {
        let _finger = favor_shell::platform::ByFinger::new();
        self.shell_pointer_leave(layer);
        self.shell_pointer_button(layer, BTN_LEFT, false);
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() {
            pointer.unset_grab(self, SCOUNTER.next_serial(), time);
        }
        self.finger_leaves(time);
        let e = smithay::input::pointer::ButtonEvent {
            button: BTN_LEFT,
            state: ButtonState::Released,
            serial: SCOUNTER.next_serial(),
            time,
        };
        pointer.button(self, &e);
        pointer.frame(self);
    }

    /// Nothing is under a finger that is not there.
    pub(crate) fn finger_leaves(&mut self, time: u32) {
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() || pointer.current_focus().is_none() {
            return;
        }
        let location = pointer.current_location();
        pointer.motion(self, None, &MotionEvent { location, serial: SCOUNTER.next_serial(), time });
        pointer.frame(self);
    }

    /// A device with only a touch screen shows no arrow, from the start.
    pub(crate) fn pointing_device_added(&mut self, touch: bool, pointer: bool) {
        if pointer && !std::mem::replace(&mut self.finger.pointer_seen, true) {
            self.finger.active = false;
        } else if touch && !self.finger.pointer_seen {
            self.finger.active = true;
        }
        self.mark_dirty();
    }

    /// The mouse moved: its arrow is back.
    pub(crate) fn mouse_is_used(&mut self) {
        if std::mem::replace(&mut self.finger.active, false) {
            self.mark_dirty();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_end_of_a_finger_does_not_last() {
        let slot = |n: u32| TouchSlot::from(Some(n));
        let mut l = Lying::default();
        assert!(l.down(slot(0)));
        assert!(!l.down(slot(1)), "a second one goes on with the first");
        assert!(l.up(slot(0)) && l.up(slot(1)) && !l.up(slot(1)));
        assert!(l.down(slot(0)));
        assert!(l.down(slot(0)), "it never went up");
    }
}
