//! The on-screen keyboard: when it comes up, how it moves and what it moves out of its way.
//!
//! The keys are drawn by `favor-osk`, a layer surface at the bottom. When it is seen is decided
//! here, as on a phone: a finger on a text field brings it up, leaving the field takes it away,
//! and the window rises just enough for the text cursor to stay in sight. The program is not
//! resized for that. The keyboard that is switched on in Settings stays and takes its place.

use std::{cell::Cell, collections::VecDeque, time::Duration};

use smithay::{
    desktop::{layer_map_for_output, LayerMap, LayerSurface},
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle},
    backend::renderer::utils::with_renderer_surface_state,
    input::{
        keyboard::Layout,
        pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData, MotionEvent},
    },
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::Resource,
    },
    utils::SERIAL_COUNTER,
    wayland::{
        compositor::{with_states, CompositorHandler},
        pointer_constraints::with_pointer_constraint,
        seat::WaylandFocus,
        shm::with_buffer_contents,
        shell::wlr_layer::Layer,
        text_input::{FieldKind, TextInputSeat},
    },
};
use tracing::warn;

use crate::{
    anim::{Spring1D, SpringParams},
    builtin_shell::ShellLayerId,
    focus::{KeyboardFocusTarget, PointerFocusTarget},
    state::{Backend, FavorState},
};

const MOVE: SpringParams = SpringParams { stiffness: 340.0, damping: 37.0, epsilon_pos: 0.0005, epsilon_vel: 0.005 };
const LIFT: SpringParams = SpringParams { stiffness: 340.0, damping: 37.0, epsilon_pos: 0.2, epsilon_vel: 1.0 };
/// A program answers a tap by naming its text field; slower ones are no longer believed.
const ANSWER: Duration = Duration::from_millis(1200);
/// A program that is asked with the pointer sets its picture within this time.
const FEEL: Duration = Duration::from_millis(80);
/// One that is slow (made for another processor, or still building its page) may do so until then.
const FEEL_SLOW: Duration = Duration::from_millis(2500);
/// It is asked again this often: browsers do not believe a pointer that moves right after a finger.
const FEEL_AGAIN: Duration = Duration::from_millis(600);
/// A page that is being replaced says what is under the pointer only when it is there.
const DOUBT: Duration = Duration::from_secs(10);
/// How often it is looked at while a program is asked.
const LOOK: Duration = Duration::from_millis(16);
/// Longer or further is a scroll or a selection.
const TAP: Duration = Duration::from_millis(600);
const SLOP: f64 = 14.0;
/// Room kept between the text cursor and the keyboard.
const AIR: f64 = 28.0;

thread_local! {
    /// How far down the keyboard is: 0 at its place, 1 out of sight.
    static DOWN: Cell<f64> = const { Cell::new(1.0) };
    /// It takes touches.
    static TOUCHED: Cell<bool> = const { Cell::new(false) };
}

/// How far the keyboard is moved down now, for its height.
pub(crate) fn offset(height: i32) -> f64 {
    DOWN.get() * f64::from(height)
}

/// The keyboard is wholly out of sight.
pub(crate) fn is_away() -> bool {
    DOWN.get() >= 0.9995
}

/// The layer surface under `pos` (relative to the monitor); a keyboard put away is not there.
pub(crate) fn layer_under(map: &LayerMap, layer: Layer, pos: Point<f64, Logical>) -> Option<&LayerSurface> {
    map.layers_on(layer).rev().find(|l| {
        if !TOUCHED.get() && crate::render::is_own_osk(l.wl_surface()) {
            return false;
        }
        map.layer_geometry(l).is_some_and(|geo| {
            let mut area = l.bbox_with_popups();
            area.loc += geo.loc;
            area.to_f64().contains(pos)
        })
    })
}

/// A text field that has the keys now.
#[derive(Debug, Clone, PartialEq)]
struct Field {
    /// The program's surface; `None` is a field of the shell.
    surface: Option<WlSurface>,
    /// Counts how often the program said "this is a text field".
    said: u32,
    /// The text cursor: of a program on the desktop, of the shell in its own panel.
    caret: Option<Rectangle<i32, Logical>>,
    kind: FieldKind,
    /// The next letter begins a sentence.
    sentence: bool,
}

#[derive(Debug)]
struct Tap {
    at: Point<f64, Logical>,
    down: Duration,
    up: Option<Duration>,
    /// The panel of the shell it was on, and where in it.
    shell: Option<(ShellLayerId, Point<f64, Logical>)>,
    before: Option<Field>,
}

/// Where and when text was believed to be, and since when the pointer says otherwise.
#[derive(Debug, Clone, Copy)]
struct Doubt {
    at: Point<f64, Logical>,
    since: Duration,
    other: Option<Duration>,
}

#[derive(Debug)]
pub struct Osk {
    /// Keys on their way to the program.
    typing: Typing,
    pid: Option<u32>,
    /// The setting was applied once.
    pub(crate) synced: bool,
    /// The monitor it was started on.
    on: Option<String>,
    want: bool,
    /// It was up because it always is there.
    stayed: bool,
    /// Out of sight and to be kept ready.
    kept: bool,
    /// Called by hand: it stays without a text field.
    by_hand: bool,
    shown: Spring1D,
    lift: Spring1D,
    /// Windows that rise for it.
    lifted: Vec<u64>,
    tap: Option<Tap>,
    /// What the keys were told about the field: its kind and whether a sentence begins.
    told: Option<(FieldKind, bool)>,
    /// The cursor was put elsewhere, which the keys do not know yet.
    cursor: bool,
    /// Keys of a real keyboard were used since the last finger or click of tablet mode.
    typed: bool,
    /// The last thing used was a finger (or the mouse in its place).
    finger: bool,
    /// A window whose program says nothing about text fields (X11, Wine), but shows the pointer
    /// of one where it was tapped.
    guess: Option<WlSurface>,
    /// The pointer was brought to the tapped place then; how often pictures had been set.
    felt: Option<(Duration, u32)>,
    /// How often it was moved there again.
    felt_again: u32,
    /// Taken for text a moment ago: a slow program may still show the picture of the field that
    /// was tapped before.
    doubt: Option<Doubt>,
    /// A timer runs that looks again.
    looks: bool,
    pointers: u32,
    /// There is no other keyboard on this device.
    alone: bool,
    /// The lock screen asks for the password with nothing else to type it with.
    lock: bool,
    last: Option<Duration>,
    /// Height taken from the windows by a keyboard that stays, and the monitor.
    pub(crate) zone: Option<(String, i32)>,
}

/// A key with its modifiers (evdev), and its layout if not the one in use.
#[derive(Debug, Clone, PartialEq)]
struct Stroke {
    code: u32,
    mods: Vec<u32>,
    group: Option<u32>,
}

/// Chromium takes a key pressed again within a tenth of a second for a worn switch and drops it, at
/// least where Wine runs it. Fingers are not as quick; a word put in at once is.
const AGAIN: Duration = Duration::from_millis(120);

#[derive(Debug, Default)]
struct Typing {
    left: VecDeque<Stroke>,
    /// Keys pressed a moment ago.
    last: Vec<(u32, Duration)>,
    /// A timer will go on with it.
    waits: bool,
}

#[derive(Debug, PartialEq)]
enum Next {
    Key(Stroke),
    Wait(Duration),
    Nothing,
}

impl Typing {
    /// `foreign`: a program of X11 or Windows, for which the same letter of a word must not come too
    /// soon. Keys pressed one by one only keep their order: one that is held repeats quickly.
    fn next(&mut self, now: Duration, foreign: bool) -> Next {
        self.last.retain(|l| now.saturating_sub(l.1) < AGAIN);
        let Some(s) = self.left.front() else { return Next::Nothing };
        if let Some(l) = self.last.iter().find(|l| l.0 == s.code).filter(|_| foreign && s.group.is_some()) {
            return Next::Wait(AGAIN - now.saturating_sub(l.1));
        }
        self.last.retain(|l| l.0 != s.code);
        self.last.push((s.code, now));
        Next::Key(self.left.pop_front().unwrap())
    }
}

impl Default for Osk {
    fn default() -> Self {
        Self {
            typing: Typing::default(),
            pid: None,
            synced: false,
            on: None,
            want: false,
            stayed: false,
            kept: false,
            by_hand: false,
            shown: Spring1D::settled(0.0, MOVE),
            lift: Spring1D::settled(0.0, LIFT),
            lifted: Vec::new(),
            tap: None,
            told: None,
            cursor: false,
            typed: false,
            finger: false,
            guess: None,
            felt: None,
            felt_again: 0,
            doubt: None,
            looks: false,
            pointers: 0,
            alone: false,
            lock: false,
            last: None,
            zone: None,
        }
    }
}

impl Osk {
    pub fn is_active(&self) -> bool {
        !self.shown.is_settled() || !self.lift.is_settled()
    }

    /// It is up or on its way up.
    pub fn is_shown(&self) -> bool {
        self.want
    }

    /// A program set the picture of the pointer.
    pub(crate) fn pointer_said(&mut self) {
        self.pointers = self.pointers.wrapping_add(1);
    }

    pub(crate) fn started(&self, pid: u32) -> bool {
        self.pid == Some(pid)
    }

    /// The process that draws the keys is there already (tests).
    #[doc(hidden)]
    pub fn adopt(&mut self, pid: u32) {
        self.pid = Some(pid);
    }

    fn alive(&self) -> bool {
        self.pid.is_some_and(|p| std::path::Path::new(&format!("/proc/{p}")).exists())
    }

    fn stop(&mut self) {
        if let (true, Some(pid)) = (self.alive() && self.pid != Some(std::process::id()), self.pid.take()) {
            // SAFETY: kill(2) on the pid of a child this compositor spawned.
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
        self.pid = None;
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Switched on in Settings, or needed for the password.
    fn osk_stays(&self) -> bool {
        self.wm.settings.accessibility.screen_keyboard || self.osk.lock
    }

    /// Settings, the lock screen or a hand changed what is wanted.
    pub fn sync_screen_keyboard(&mut self) {
        self.osk.alone = favor_config::board::touch_without_keyboard();
        let stays = self.osk_stays();
        if stays {
            self.osk.want = true;
            self.osk.by_hand = false;
        } else if self.osk.stayed {
            self.osk.want = false;
        }
        self.osk.stayed = stays;
        self.osk_update();
        self.osk_tell();
        self.osk_tell_lock();
    }

    /// The lock screen says what to do in the words that fit the hand, and makes room.
    fn osk_tell_lock(&mut self) {
        if !self.builtin_shell.is_locked() {
            return;
        }
        let finger = self.osk.finger || self.osk.alone || (self.wm.settings.desktop.tablet_mode && !self.osk.typed);
        let height = if TOUCHED.get() { self.osk_rect().map_or(0, |(_, r)| r.size.h) } else { 0 };
        self.builtin_shell.set_lock_touch(finger, height);
        self.mark_dirty();
    }

    /// The tile in quick settings: offered where a finger may need it.
    pub(crate) fn osk_tell(&mut self) {
        self.osk.kept = false;
        let offered = self.wm.settings.desktop.tablet_mode
            || self.wm.settings.accessibility.screen_keyboard
            || self.seat.get_touch().is_some();
        self.builtin_shell.set_screen_keyboard(self.osk.want, offered);
    }

    /// The tile in quick settings, a command, the key on the keyboard itself.
    pub fn osk_call(&mut self, on: Option<bool>) {
        let on = on.unwrap_or(!self.osk.want);
        self.osk.tap = None;
        if !on && self.osk.lock {
            // Without it there is nothing to type with: the lock screen shows the clock again.
            self.builtin_shell.fold_lock();
            self.osk_update();
            return;
        }
        self.osk.want = on;
        self.osk.by_hand = on;
        if !on && self.wm.settings.accessibility.screen_keyboard {
            // Put away by hand it does not come back at the next start.
            self.wm.settings.accessibility.screen_keyboard = false;
            self.osk.stayed = false;
            if let Err(err) = self.wm.save_settings() {
                warn!(%err, "Cannot save the on-screen keyboard setting");
            }
        }
        self.osk_update();
    }

    /// "Back" puts it away first.
    pub(crate) fn osk_can_close(&self) -> bool {
        self.osk.want && !self.osk.stayed
    }

    /// A finger (or the mouse in its place) went down. Called before anybody gets the touch.
    pub(crate) fn osk_tap_down(&mut self, at: Point<f64, Logical>, mouse: bool) {
        self.osk.tap = None;
        self.osk.felt = None;
        self.osk.doubt = None;
        let asks = !mouse || self.wm.settings.desktop.tablet_mode;
        self.osk.finger = asks;
        if asks {
            self.osk.typed = false;
        }
        if self.builtin_shell.is_locked() {
            self.osk_go_to(at);
            self.osk_tell_lock();
        }
        if !self.wm.settings.accessibility.screen_keyboard_auto || self.osk.stayed {
            return;
        }
        if !asks {
            return;
        }
        let shell = match self.surface_under(at) {
            Some((PointerFocusTarget::ShellLayer(id), origin)) => Some((id, at - origin)),
            Some((PointerFocusTarget::WlSurface(s), _)) if crate::render::is_own_osk(&s) => return,
            _ => None,
        };
        let before = self.osk_field();
        self.osk.tap = Some(Tap { at, down: self.clock.now().into(), up: None, shell, before });
    }

    pub(crate) fn osk_tap_moved(&mut self, at: Point<f64, Logical>) {
        if self.osk.tap.as_ref().is_some_and(|t| t.up.is_none() && (t.at.x - at.x).hypot(t.at.y - at.y) > SLOP) {
            self.osk.tap = None;
        }
    }

    pub(crate) fn osk_tap_up(&mut self) {
        let now: Duration = self.clock.now().into();
        match self.osk.tap.as_mut() {
            Some(t) if now.saturating_sub(t.down) <= TAP => t.up = Some(now),
            _ => self.osk.tap = None,
        }
    }

    /// A key of a real keyboard: the one on the screen is in the way now.
    pub(crate) fn osk_real_key(&mut self, evdev: u32) {
        // The rows with letters and digits; volume and power buttons say nothing.
        if !(2..=57).contains(&evdev) {
            return;
        }
        self.osk.typed = true;
        self.osk.finger = false;
        self.osk_tell_lock();
        if self.osk.stayed {
            return;
        }
        if self.osk.want && !self.osk.by_hand {
            self.osk.want = false;
            self.osk_update();
        }
    }

    fn osk_field(&self) -> Option<Field> {
        if let Some(caret) = favor_shell::platform::text_field() {
            let focus = self.seat.get_keyboard().and_then(|k| k.current_focus());
            if matches!(focus, Some(KeyboardFocusTarget::ShellLayer(_)))
                || self.builtin_shell.is_locked()
                || self.builtin_shell.is_overview_open()
                || self.builtin_shell.is_control_center_open()
                || self.builtin_shell.is_calendar_open()
            {
                let caret = Rectangle::new((caret[0] as i32, caret[1] as i32).into(), (1, caret[2].max(1.0) as i32).into());
                return Some(Field { surface: None, said: 0, caret: Some(caret), kind: if self.builtin_shell.is_locked() { FieldKind::Password } else { FieldKind::Plain }, sentence: false });
            }
        }
        if self.is_session_locked() || self.builtin_shell.is_overview_open() {
            return None;
        }
        let Some(f) = self.seat.text_input().field() else {
            let surface = self.osk.guess.clone().filter(|g| g.is_alive() && self.osk_silent().as_ref() == Some(g))?;
            return Some(Field { surface: Some(surface), said: 0, caret: None, kind: FieldKind::Plain, sentence: false });
        };
        let caret = f.caret.and_then(|r| {
            let origin = self.osk_surface_origin(&f.surface)?;
            Some(Rectangle::new(origin.to_i32_round() + r.loc, r.size))
        });
        Some(Field { surface: Some(f.surface), said: f.enabled, caret, kind: f.kind, sentence: f.kind == FieldKind::Text && f.sentence == Some(true) })
    }

    /// The surface with the keys, when its program never tells about text fields.
    fn osk_silent(&self) -> Option<WlSurface> {
        let focus = self.seat.get_keyboard()?.current_focus()?;
        if !matches!(focus, KeyboardFocusTarget::Window(_)) {
            return None;
        }
        let surface = focus.wl_surface()?.into_owned();
        (!self.seat.text_input().is_told_by(&surface)).then_some(surface)
    }

    /// Such a program is asked with the pointer: over text it is an upright bar.
    fn osk_feel(&mut self, now: Duration) {
        let Some(tap) = self.osk.tap.as_ref().filter(|t| t.up.is_some() && t.shell.is_none()) else { return };
        let at = tap.at;
        let Some(surface) = self.osk_silent() else { return };
        let Some((since, pointers)) = self.osk.felt else {
            if self.pointer.is_grabbed() || self.seat.get_touch().is_some_and(|t| t.is_grabbed()) {
                return;
            }
            self.osk.felt = Some((now, self.osk.pointers));
            self.osk.felt_again = 0;
            if (self.pointer.current_location() - at).x.hypot((self.pointer.current_location() - at).y) > 0.5 {
                let held = self.pointer.current_focus().and_then(|f| f.wl_surface().map(|s| s.into_owned())).is_some_and(|s| {
                    with_pointer_constraint(&s, &self.pointer.clone(), |c| c.is_some_and(|c| c.is_active()))
                });
                if held {
                    self.osk.tap = None;
                    return;
                }
                self.osk_move_pointer(at, now);
            }
            self.osk_look_again();
            return;
        };
        let waited = now.saturating_sub(since);
        let text = self.pointer_is_text();
        let answered = self.osk.pointers != pointers;
        // The old picture says less: the keyboard may stay for it, but comes up a little later.
        if text && (answered || waited > if self.osk.want { FEEL } else { FEEL * 4 }) {
            self.osk.guess = Some(surface);
            self.osk.doubt = Some(Doubt { at, since: now, other: None });
            self.osk.felt_again = 0;
            self.osk.want = true;
            self.osk.by_hand = false;
            self.osk.told = None;
            self.osk.cursor = true;
            self.osk_go_to(at);
            let field = self.osk_field();
            self.osk_lift(field.as_ref(), at);
            self.osk.tap = None;
        } else if waited > FEEL_SLOW {
            self.osk.tap = None;
        } else {
            if waited > FEEL * 4 && !text {
                // A button or an empty place, as far as is known.
                self.osk.guess = None;
            }
            self.osk_nudge(at, waited, now);
            self.osk_look_again();
        }
    }

    /// Nothing tells when a program is late: the round is made again a little later. A timer and
    /// not a redraw, which would keep the main loop turning without a pause.
    fn osk_look_again(&mut self) {
        if self.osk.looks {
            return;
        }
        self.osk.looks = self
            .handle
            .insert_source(Timer::from_duration(LOOK), |_, _, state| {
                state.osk.looks = false;
                TimeoutAction::Drop
            })
            .is_ok();
    }

    /// The program answered after all: what was tapped is no text.
    fn osk_doubt(&mut self, now: Duration) {
        let Some(Doubt { at, since, other }) = self.osk.doubt else { return };
        let there = self.pointer.current_location() - at;
        if self.osk.guess.is_none() || now.saturating_sub(since) > DOUBT || there.x.hypot(there.y) > SLOP {
            self.osk.doubt = None;
            return;
        }
        // Between two pictures there may be a third for a moment; a hidden pointer says nothing.
        let text = self.pointer_is_text() || matches!(self.cursor_status, CursorImageStatus::Hidden);
        let other = (!text).then(|| other.unwrap_or(now));
        if other.is_some_and(|o| now.saturating_sub(o) > FEEL * 4) {
            self.osk.doubt = None;
            self.osk.guess = None;
        } else {
            self.osk.doubt = Some(Doubt { at, since, other });
            // What it shows may have changed under a pointer at rest.
            self.osk_nudge(at, now.saturating_sub(since), now);
            self.osk_look_again();
        }
    }

    /// The pointer moves by a hair now and then, so that the program says what is under it.
    fn osk_nudge(&mut self, at: Point<f64, Logical>, waited: Duration, now: Duration) {
        let times = (waited.as_millis() / FEEL_AGAIN.as_millis()) as u32;
        if times > self.osk.felt_again && !self.pointer.is_grabbed() {
            self.osk.felt_again = times;
            self.osk_move_pointer(at + Point::from((f64::from(times % 2), 0.0)), now);
        }
    }

    fn osk_move_pointer(&mut self, at: Point<f64, Logical>, now: Duration) {
        let under = self.surface_under(at);
        let pointer = self.pointer.clone();
        let event = MotionEvent { location: at, serial: SERIAL_COUNTER.next_serial(), time: now.as_millis() as u32 };
        pointer.motion(self, under, &event);
        pointer.frame(self);
    }

    fn pointer_is_text(&self) -> bool {
        match &self.cursor_status {
            CursorImageStatus::Named(icon) => matches!(icon, CursorIcon::Text | CursorIcon::VerticalText),
            CursorImageStatus::Surface(surface) => {
                let spot = with_states(surface, |s| {
                    s.data_map.get::<CursorImageSurfaceData>().map(|d| d.lock().unwrap().hotspot).unwrap_or_default()
                });
                // The spot is told in points of the desktop; the picture of an X11 program is in
                // pixels, more of them on a screen that is enlarged.
                let dense = surface.client().map_or(1.0, |c| self.client_compositor_state(&c).client_scale());
                with_renderer_surface_state(surface, |s| {
                    let scale = dense * f64::from(s.buffer_scale());
                    let spot = ((f64::from(spot.x) * scale).round() as i32, (f64::from(spot.y) * scale).round() as i32);
                    let buffer = s.buffer()?;
                    with_buffer_contents(buffer, |ptr, len, d| {
                        let (w, h, stride, from) = (d.width as usize, d.height as usize, d.stride as usize, d.offset as usize);
                        if stride < w * 4 || from + stride * h > len {
                            return false;
                        }
                        // SAFETY: checked against the length of the pool just above.
                        let bytes = unsafe { std::slice::from_raw_parts(ptr.add(from), stride * h) };
                        is_text_bar(w, h, spot, |x, y| bytes[y * stride + x * 4 + 3] >= 128)
                    })
                    .ok()
                })
                .flatten()
                .unwrap_or(false)
            }
            CursorImageStatus::Hidden => false,
        }
    }

    /// Where a program's surface is on the desktop, as if no window had risen.
    fn osk_surface_origin(&self, surface: &WlSurface) -> Option<Point<f64, Logical>> {
        let entry = self.wm.window_for_surface(surface)?;
        let full = self.space.outputs().find_map(|o| {
            self.active_fullscreen_on_output(o).filter(|w| w.id() == entry.id).and_then(|_| self.space.output_geometry(o))
        });
        if let Some(geo) = full {
            return Some(geo.loc.to_f64());
        }
        let rect = entry.frame_rect();
        let header = if entry.window.is_ssd() { crate::decorations::HEADER_BAR_HEIGHT } else { 0 };
        let geo = smithay::desktop::space::SpaceElement::geometry(&entry.window.0);
        let at = self.space.element_location(&entry.window).unwrap_or(rect.loc);
        Some((at + Point::from((0, header)) - geo.loc).to_f64())
    }

    /// The keyboard's place on its monitor, once it has drawn itself.
    fn osk_rect(&self) -> Option<(Output, Rectangle<i32, Logical>)> {
        self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            let layer = map
                .layers_on(Layer::Overlay)
                .find(|l| crate::render::is_own_osk(l.wl_surface()) && l.bbox().size.h > 0)?;
            let geo = map.layer_geometry(layer)?;
            let out = self.space.output_geometry(o)?;
            Some((o.clone(), Rectangle::new(geo.loc + out.loc, geo.size)))
        })
    }

    /// How much of the screen with the panel the keyboard takes, from below.
    pub(crate) fn clip_card_keys(&self) -> f32 {
        let screen = self.builtin_shell.last_output_geo;
        let up = self.osk_rect().filter(|(_, r)| self.osk.want && screen.overlaps(*r));
        up.map_or(0.0, |(_, r)| (screen.loc.y + screen.size.h - r.loc.y).max(0) as f32)
    }

    /// The keyboard is on the screen and `pos` lies on it.
    pub(crate) fn osk_covers(&self, pos: Point<f64, Logical>) -> bool {
        self.osk.want && self.osk_rect().is_some_and(|(_, r)| r.to_f64().contains(pos))
    }

    /// After every round of the main loop: what the person and the programs did meanwhile.
    pub fn osk_update(&mut self) {
        self.clip_card_follows();
        let lock = self.builtin_shell.lock_wants_keys()
            && ((self.osk.finger && self.wm.settings.accessibility.screen_keyboard_auto) || self.osk.alone);
        if lock != self.osk.lock {
            self.osk.lock = lock;
            self.sync_screen_keyboard();
            return;
        }
        let stays = self.osk.stayed;
        let away = !self.osk.want && !stays && self.osk.shown.target() == 0.0;
        if away && self.osk.tap.is_none() && (self.osk.pid.is_none() || self.osk.kept) {
            return;
        }
        let now: Duration = self.clock.now().into();
        self.osk_doubt(now);
        let field = self.osk_field();
        if let Some(tap) = &self.osk.tap {
            let answered = tap.up.is_some() && field.as_ref().is_some_and(|f| wanted(tap, f));
            if answered {
                self.osk.want = true;
                self.osk.by_hand = false;
                // The finger may have moved the cursor: the word begun there is another one.
                self.osk.told = None;
                self.osk.cursor = true;
                let at = tap.at;
                self.osk_go_to(at);
                // Where the cursor is, if the program does not say.
                self.osk_lift(field.as_ref(), at);
                self.osk.tap = None;
            } else if tap.up.is_some_and(|up| now.saturating_sub(up) > if self.osk.felt.is_some() { FEEL_SLOW + FEEL } else { ANSWER }) {
                self.osk.tap = None;
            }
        }
        if !stays && self.osk.tap.is_some() {
            self.osk_feel(now);
        }
        let field = field.or_else(|| self.osk_field());
        if stays {
            self.osk.want = true;
        } else if self.osk.want && !self.osk.by_hand && field.is_none() {
            self.osk.want = false;
        }
        if self.osk.want && !self.osk.alive() {
            self.osk_start();
        }

        if self.osk.want {
            let say = field.as_ref().map_or((FieldKind::Plain, false), |f| (f.kind, f.sentence));
            if std::mem::take(&mut self.osk.cursor) {
                crate::ipc::broadcast_event(self, "cursor");
            }
            if self.osk.told != Some(say) {
                self.osk.told = Some(say);
                let line = self.osk_field_line();
                crate::ipc::broadcast_event(self, &line);
            }
        }

        let place = self.osk_rect();
        let animate = self.wm.animations_enabled();
        let up = self.osk.want && place.is_some();
        TOUCHED.set(up);
        if self.osk.shown.target() != f64::from(u8::from(up)) {
            self.osk.shown.set_target(f64::from(u8::from(up)), animate);
            self.osk.last = None;
            DOWN.set(1.0 - self.osk.shown.value());
            self.osk_tell();
            self.osk_tell_lock();
            self.mark_dirty();
        }

        // The last programs of the grid can be brought clear of the keyboard.
        let covered = place.as_ref().filter(|_| up).map_or(0, |(_, r)| r.size.h);
        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.set_covered(covered as f32);
        }

        let zone = place
            .as_ref()
            .filter(|_| up && self.wm.settings.accessibility.screen_keyboard)
            .map(|(o, r)| (o.name(), r.size.h));
        if zone != self.osk.zone {
            self.osk.zone = zone;
            for o in self.space.outputs().cloned().collect::<Vec<_>>() {
                self.wm_relayout_for_work_area_change(&o);
            }
        }

        if up && self.osk.zone.is_none() {
            if let Some(f) = field.as_ref().filter(|f| f.caret.is_some()) {
                self.osk_lift(Some(f), Point::default());
            }
        } else if self.osk.lift.target() != 0.0 && !self.osk.want {
            self.osk.lift.set_target(0.0, animate);
            self.osk.last = None;
            self.mark_dirty();
        } else if self.osk.zone.is_some() && self.osk.lift.target() != 0.0 {
            self.osk.lift.set_target(0.0, animate);
            self.mark_dirty();
        }
        if !self.osk.is_active() {
            self.osk_give();
        }
        if self.osk.want {
            self.osk.kept = false;
        } else if self.osk.shown.is_settled() && self.osk.pid.is_some() && !self.osk.kept {
            // Kept ready where it is needed again soon; a desktop with a mouse does without it.
            self.osk.kept = self.wm.settings.desktop.tablet_mode || self.osk.alone;
            if !self.osk.kept {
                self.osk.stop();
            }
        }
    }

    /// What the keyboard needs to know about the field: `field <kind> <0|1: a sentence begins>`.
    pub(crate) fn osk_field_line(&self) -> String {
        let (kind, sentence) = self.osk.told.unwrap_or((FieldKind::Plain, false));
        let kind = match kind {
            FieldKind::Text => "text",
            FieldKind::Plain => "plain",
            FieldKind::Number => "number",
            FieldKind::Password => "password",
            FieldKind::Terminal => "terminal",
        };
        format!("field {kind} {}", u8::from(sentence))
    }

    /// Types what the keyboard on the screen shows. With real keys where a layout has them (every
    /// program understands those), otherwise straight into the text field, at last by pasting.
    pub fn type_text(&mut self, text: &str) {
        let keys: Option<Vec<_>> = text.chars().map(|c| self.key_for_char(c)).collect();
        if let Some(keys) = keys {
            let keys = keys.into_iter().map(|(code, mods, group)| Stroke { code, mods: mods.to_vec(), group: Some(group) });
            self.osk.typing.left.extend(keys);
            self.type_on();
            return;
        }
        let layer = match self.seat.get_keyboard().and_then(|k| k.current_focus()) {
            _ if self.builtin_shell.is_locked() => Some(ShellLayerId::LockScreen),
            Some(KeyboardFocusTarget::ShellLayer(layer)) => Some(layer),
            _ => None,
        };
        if let Some(layer) = layer {
            for c in text.chars() {
                let sym = ::xkbcommon::xkb::utf32_to_keysym(c as u32).raw();
                let utf8 = c.to_string();
                self.shell_key(layer, sym, Some(&utf8), true, false, false, false);
                self.shell_key(layer, sym, Some(&utf8), false, false, false, false);
            }
        } else if self.osk_field().is_some_and(|f| f.kind == FieldKind::Terminal) || !self.seat.text_input().commit_text(text) {
            self.paste_text(text.to_string());
        }
    }

    /// The keyboard puts another word in the place of the one it has typed. A program that tells
    /// what stands before the cursor is believed: elsewhere nothing is erased.
    pub fn osk_replace(&mut self, old: &str, new: &str, back: bool) {
        let before = self.seat.text_input().before();
        if before.is_some_and(|b| !is_whole_word(&b, old)) {
            if back {
                self.type_key(14, &[]);
            }
            return;
        }
        let same = old.chars().zip(new.chars()).take_while(|(a, b)| a == b).count();
        for _ in old.chars().skip(same) {
            self.type_key(14, &[]);
        }
        let rest: String = new.chars().skip(same).collect();
        if !rest.is_empty() {
            self.type_text(&rest);
        }
    }

    /// A word drawn in one stroke, with a space before it where one is due.
    pub fn osk_new_word(&mut self, word: &str, near: bool) {
        if self.seat.text_input().before().map_or(near, |b| wants_space(&b)) {
            self.type_key(57, &[]);
        }
        self.type_text(word);
    }

    /// One key of the keyboard on the screen, after those that are still on their way.
    pub fn type_key(&mut self, code: u32, mods: &[u32]) {
        self.osk.typing.left.push_back(Stroke { code, mods: mods.to_vec(), group: None });
        self.type_on();
    }

    /// Sends what may go now. The rest follows by a timer, to the same program only.
    fn type_on(&mut self) {
        if self.osk.typing.waits {
            return;
        }
        loop {
            let focus = self.seat.get_keyboard().and_then(|k| k.current_focus());
            let foreign = !self.builtin_shell.is_locked() && matches!(&focus, Some(KeyboardFocusTarget::Window(w)) if w.x11_surface().is_some());
            let now: Duration = self.clock.now().into();
            match self.osk.typing.next(now, foreign) {
                Next::Key(Stroke { code, mods, group: Some(g) }) => self.inject_in_group(code, &mods, g),
                Next::Key(s) => self.inject_chord(s.code, &s.mods),
                Next::Nothing => return,
                Next::Wait(d) => {
                    let sent = self.handle.insert_source(Timer::from_duration(d), move |_, _, state| {
                        state.osk.typing.waits = false;
                        if state.seat.get_keyboard().and_then(|k| k.current_focus()) != focus {
                            state.osk.typing.left.clear();
                        }
                        state.type_on();
                        TimeoutAction::Drop
                    });
                    self.osk.typing.waits = sent.is_ok();
                    if sent.is_err() {
                        self.osk.typing.left.clear();
                    }
                    return;
                }
            }
        }
    }

    /// The key, its modifiers and the layout that give `c`; the layout in use comes first.
    pub(crate) fn key_for_char(&mut self, c: char) -> Option<(u32, &'static [u32], u32)> {
        // evdev: Shift 42, AltGr 100.
        const LEVELS: [&[u32]; 4] = [&[], &[42], &[100], &[42, 100]];
        let keyboard = self.seat.get_keyboard()?;
        keyboard.with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().ok()?;
            let active = xkb.active_layout().0;
            // SAFETY: the keymap is only looked at while the lock is held.
            let map = unsafe { xkb.keymap() };
            let others = (0..map.num_layouts()).filter(|g| *g != active);
            std::iter::once(active).chain(others).find_map(|group| {
                (0..4).find_map(|level| {
                    let code = (2..=53).chain([57, 86]).filter(|c| !matches!(c, 14 | 15 | 28 | 29 | 42)).find(|code| {
                        let syms = map.key_get_syms_by_level((code + 8).into(), group, level);
                        syms.len() == 1 && ::xkbcommon::xkb::keysym_to_utf32(syms[0]) == c as u32
                    })?;
                    Some((code, LEVELS[level as usize], group))
                })
            })
        })
    }

    fn inject_in_group(&mut self, code: u32, mods: &[u32], group: u32) {
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        let active = keyboard.with_xkb_state(self, |mut ctx| {
            let active = ctx.xkb().lock().map(|x| x.active_layout()).unwrap_or(Layout(0));
            if active.0 != group {
                ctx.set_layout(Layout(group));
            }
            active
        });
        self.inject_chord(code, mods);
        if active.0 != group {
            keyboard.with_xkb_state(self, |mut ctx| ctx.set_layout(active));
        }
    }

    /// It belongs on the monitor that is touched.
    fn osk_go_to(&mut self, at: Point<f64, Logical>) {
        let on = self.space.output_under(at).next().map(|o| o.name());
        if on.is_some() && self.osk.on.is_some() && on != self.osk.on {
            self.osk.stop();
            self.osk.shown.set_immediate(0.0);
        }
        self.osk.on = on;
    }

    /// How far the window of `field` rises so that its text cursor is above the keyboard.
    fn osk_lift(&mut self, field: Option<&Field>, touched: Point<f64, Logical>) {
        let Some(id) = field
            .and_then(|f| f.surface.as_ref())
            .and_then(|s| self.wm.window_for_surface(s))
            .map(|w| w.id)
        else {
            return;
        };
        // Not there yet: its usual height, so both start together.
        let top = self.osk_rect().map(|(_, r)| r.loc.y).or_else(|| {
            let o = self.space.output_under(touched).next()?;
            let g = self.space.output_geometry(o)?;
            Some(g.loc.y + g.size.h - favor_config::SCREEN_KEYBOARD_HEIGHT)
        });
        let Some(top) = top.map(f64::from) else { return };
        let bottom = match field.and_then(|f| f.caret) {
            Some(r) => f64::from(r.loc.y + r.size.h.max(1)),
            None => touched.y + self.wm.window_by_id(id).map_or(0.0, |w| w.lift),
        };
        // The window itself never leaves a gap above the keyboard.
        let ids = self.osk_family(id);
        let edge = ids
            .iter()
            .filter_map(|i| self.wm.window_by_id(*i))
            .map(|w| {
                let r = w.frame_rect();
                let full = self.space.outputs().find_map(|o| {
                    self.active_fullscreen_on_output(o).filter(|f| f.id() == w.id).and_then(|_| self.space.output_geometry(o))
                });
                let r = full.unwrap_or(r);
                f64::from(r.loc.y + r.size.h)
            })
            .fold(f64::MIN, f64::max);
        let lift = (bottom + AIR - top).min(edge - top).max(0.0).round();
        if ids != self.osk.lifted {
            if self.osk.lifted.iter().all(|i| !ids.contains(i)) {
                self.osk.lift.set_immediate(0.0);
            }
            self.osk.lifted = ids;
        }
        if (self.osk.lift.target() - lift).abs() >= 1.0 {
            let animate = self.wm.animations_enabled();
            self.osk.lift.set_target(lift, animate);
            self.osk.last = None;
            self.mark_dirty();
        }
    }

    /// A window with its dialogs and the one it belongs to: they rise together.
    fn osk_family(&self, id: u64) -> Vec<u64> {
        let root = |mut id: u64| {
            for _ in 0..8 {
                match self.wm.owner_of(id) {
                    Some(o) => id = o,
                    None => break,
                }
            }
            id
        };
        let mine = root(id);
        self.wm.windows.iter().map(|w| w.id).filter(|i| root(*i) == mine).collect()
    }

    /// What the springs say goes to the windows and to the keyboard.
    fn osk_give(&mut self) {
        DOWN.set(1.0 - self.osk.shown.value());
        let lift = self.osk.lift.value();
        for w in self.wm.windows.iter_mut() {
            w.lift = if self.osk.lifted.contains(&w.id) { lift } else { 0.0 };
        }
        if self.osk.lift.is_settled() && lift == 0.0 {
            self.osk.lifted.clear();
        }
    }

    pub(crate) fn tick_osk(&mut self, now: Duration) {
        if !self.osk.is_active() {
            return;
        }
        let dt = self.osk.last.replace(now).map_or(Duration::from_millis(8), |l| now.saturating_sub(l));
        let dt = dt.min(Duration::from_millis(50));
        self.osk.shown.advance(dt);
        self.osk.lift.advance(dt);
        self.osk_give();
        self.mark_dirty();
    }

    fn osk_start(&mut self) {
        let mut cmd = std::process::Command::new("favor-osk");
        if let Some(on) = &self.osk.on {
            cmd.args(["--output", on]);
        }
        match cmd
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .stdin(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => {
                self.osk.pid = Some(child.id());
                self.track_child(child);
            }
            Err(err) => {
                warn!(%err, "Cannot start the on-screen keyboard");
                self.osk.pid = None;
                self.osk.want = false;
                self.osk.by_hand = false;
            }
        }
    }
}

/// The picture of the pointer is that of text: tall, thin in the middle, with a bar or two
/// horns at both ends, and it points with its middle. An arrow up and down ends in points.
fn is_text_bar(w: usize, h: usize, spot: (i32, i32), solid: impl Fn(usize, usize) -> bool) -> bool {
    let span = |y: usize| {
        let first = (0..w).find(|x| solid(*x, y))?;
        let last = (first..w).rev().find(|x| solid(*x, y))?;
        Some((first, last))
    };
    let rows: Vec<_> = (0..h).filter_map(|y| span(y).map(|s| (y, s))).collect();
    let (Some((top, _)), Some((bottom, _))) = (rows.first(), rows.last()) else { return false };
    let left = rows.iter().map(|r| r.1 .0).min().unwrap_or(0);
    let right = rows.iter().map(|r| r.1 .1).max().unwrap_or(0);
    let (wide, tall) = (right - left + 1, bottom - top + 1);
    if tall < 10 || tall * 2 < wide * 3 {
        return false;
    }
    let inside = |v: i32, from: usize, len: usize| (v as f64 - from as f64 - len as f64 / 2.0).abs() <= len as f64 * 0.3 + 2.0;
    if !inside(spot.1, *top, tall) || !inside(spot.0, left, wide) {
        return false;
    }
    let widest = |from: usize, to: usize| rows.iter().filter(|r| (from..to).contains(&(r.0 - top))).map(|r| r.1 .1 - r.1 .0 + 1).max().unwrap_or(0);
    // Some have a small cross in the very middle.
    let stem = widest(tall * 3 / 10, tall * 4 / 10).max(1);
    let end = (tall / 12).max(1);
    let (head, foot) = (widest(0, end), widest(tall - end, tall));
    let plain = stem == wide && wide * 5 <= tall;
    plain || (head * 10 >= stem * 14 && foot * 10 >= stem * 14 && stem * 4 <= tall)
}

/// The tap was meant for this text field.
/// `word` stands at the end of the text, and is not the end of a longer one.
fn is_whole_word(before: &str, word: &str) -> bool {
    before.strip_suffix(word).is_some_and(|rest| !rest.ends_with(char::is_alphanumeric))
}

/// After a word, and after the signs that a space usually follows.
fn wants_space(before: &str) -> bool {
    before.ends_with(|c: char| c.is_alphanumeric() || ".,;:!?)]}&…".contains(c))
}

fn wanted(tap: &Tap, field: &Field) -> bool {
    let near = |at: Point<f64, Logical>| {
        field.caret.is_some_and(|c| {
            let h = f64::from(c.size.h.max(1));
            let middle = f64::from(c.loc.y) + h / 2.0;
            (at.y - middle).abs() <= (h * 0.9).max(26.0)
        })
    };
    if field.surface.is_none() {
        // Panels give their search the keys when they open; only a tap on it asks for typing.
        return tap.shell.is_some_and(|(_, at)| near(at));
    }
    if tap.shell.is_some() {
        return false;
    }
    match &tap.before {
        // Named again, or the cursor went where the finger was.
        Some(b) if b.surface == field.surface => {
            b.said != field.said || b.caret != field.caret || field.kind == FieldKind::Terminal || near(tap.at)
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_word_gives_way() {
        assert!(is_whole_word("thsi", "thsi") && is_whole_word("I said: thsi", "thsi") && is_whole_word("да, превет ", "превет "));
        assert!(!is_whole_word("anthsi", "thsi"), "the cursor was in the middle of a word");
        assert!(!is_whole_word("something else", "thsi") && !is_whole_word("", "thsi"));
    }

    #[test]
    fn a_drawn_word_stands_apart() {
        assert!(wants_space("one") && wants_space("One.") && wants_space("(one)"));
        assert!(!wants_space("") && !wants_space("one ") && !wants_space("(") && !wants_space("one\n"));
    }

    #[test]
    fn a_word_is_typed_so_that_no_letter_is_lost() {
        let ms = Duration::from_millis;
        let s = |code, group| Stroke { code, mods: Vec::new(), group };
        let mut t = Typing { left: [48, 30, 49, 30].map(|c| s(c, Some(0))).into(), ..Typing::default() };
        for c in [48, 30, 49] {
            assert_eq!(t.next(ms(1000), true), Next::Key(s(c, Some(0))));
        }
        // A key pressed meanwhile comes after the word.
        t.left.push_back(s(14, None));
        assert_eq!(t.next(ms(1020), true), Next::Wait(ms(100)));
        assert_eq!(t.next(ms(1120), true), Next::Key(s(30, Some(0))));
        assert_eq!(t.next(ms(1120), true), Next::Key(s(14, None)));
        t.left.push_back(s(14, None));
        assert_eq!(t.next(ms(1130), true), Next::Key(s(14, None)), "a held key repeats");
        assert_eq!(t.next(ms(1130), true), Next::Nothing);
        // Programs of our own time take all at once.
        t.left.extend([s(30, Some(0)), s(30, Some(0))]);
        assert!((0..2).all(|_| matches!(t.next(ms(1140), false), Next::Key(_))));
    }

    fn field(caret: i32) -> Field {
        Field { surface: None, said: 0, caret: Some(Rectangle::new((40, caret).into(), (1, 18).into())), kind: FieldKind::Plain, sentence: false }
    }

    fn tap(y: f64) -> Tap {
        let at = Point::from((60.0, y));
        Tap { at, down: Duration::ZERO, up: Some(Duration::ZERO), shell: Some((ShellLayerId::Overview, at)), before: None }
    }

    #[test]
    fn a_search_that_has_the_keys_anyway_waits_for_a_tap_on_it() {
        assert!(wanted(&tap(112.0), &field(100)));
        assert!(!wanted(&tap(400.0), &field(100)), "an icon below was meant");
    }

    /// Every picture of the themes found here, in all sizes: only those of text are.
    #[test]
    fn the_pointer_over_text_is_known_by_its_picture() {
        let mut seen = 0;
        for theme in std::fs::read_dir("/usr/share/icons").into_iter().flatten().flatten() {
            for file in std::fs::read_dir(theme.path().join("cursors")).into_iter().flatten().flatten() {
                let name = file.file_name().to_string_lossy().to_string();
                let Some(images) = std::fs::read(file.path()).ok().and_then(|b| xcursor::parser::parse_xcursor(&b)) else { continue };
                for i in images.iter().filter(|i| i.size >= 20) {
                    let text = is_text_bar(i.width as usize, i.height as usize, (i.xhot as i32, i.yhot as i32), |x, y| i.pixels_rgba[(y * i.width as usize + x) * 4 + 3] >= 128);
                    let should = matches!(name.as_str(), "text" | "xterm" | "ibeam");
                    assert_eq!(text, should, "{:?} {name} {}", theme.file_name(), i.size);
                    seen += usize::from(should);
                }
            }
        }
        println!("{seen} pictures of text");
        // Drawn here, for machines without themes: a bar, and an arrow up and down.
        let bar = |x: usize, y: usize| (6..18).contains(&y) && (x == 8 || ((y == 6 || y == 17) && (5..12).contains(&x)));
        assert!(is_text_bar(16, 24, (8, 12), bar));
        let arrow = |x: usize, y: usize| {
            let d = (x as i32 - 8).abs();
            (4..20).contains(&y) && (d <= 1 || d <= (y as i32 - 4).min(19 - y as i32).min(4)) && !(d > 1 && (9..15).contains(&y))
        };
        assert!(!is_text_bar(16, 24, (8, 12), arrow));
        assert!(!is_text_bar(16, 24, (0, 0), bar), "it points with its corner");
        // The same bar drawn for a screen at 200 %.
        let dense = |x: usize, y: usize| bar(x / 2, y / 2);
        assert!(is_text_bar(32, 48, (16, 24), dense));
        assert!(!is_text_bar(32, 48, (8, 12), dense), "the spot must be in pixels of the picture");
    }
}
