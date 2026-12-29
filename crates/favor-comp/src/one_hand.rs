//! One-handed mode of touch mode (`OneHandedController` of Android's WM Shell): a swipe down at the
//! bottom edge brings the upper part of an upright screen down to the thumb. The whole picture moves,
//! programs know nothing of it; only fingers are counted back to where the picture was.
//!
//! The way and the times are ported from AOSP `android-17.0.0_r2`
//! (`com.android.wm.shell.onehanded`, `OneHandedModeInputConsumer` of Launcher3), Apache-2.0.

use std::time::Duration;

use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::{
    backend::input::TouchSlot,
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
        utils::{CommitCounter, DamageSet, OpaqueRegions},
        Renderer,
    },
    utils::{Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Transform},
};

use crate::{
    feel::Feel,
    nav_gestures::{BOTTOM_INSET, TOUCH_SLOP},
    state::{Backend, FavorState},
};

/// `config_one_handed_offset`
const WAY: f64 = 0.4;
/// `config_one_handed_translate_animation_duration`
const TAKES: Duration = Duration::from_millis(600);
/// `ONE_HANDED_TIMEOUT_MEDIUM_IN_SECONDS`
const STAYS: Duration = Duration::from_secs(8);
/// `NAVBAR_BOTTOM_GESTURE_LARGER_SIZE`: here the swipe begins.
const REGION: f64 = 48.0;
/// `gestures_onehanded_drag_threshold`
const OUT_WAY: f64 = 20.0;
/// `ANGLE_MIN`: the swipe may lean so far.
const LEAN: f64 = 30.0;

/// `OneHandedInterpolator`
fn ease(t: f64) -> f64 {
    if t >= 1.0 {
        return 1.0;
    }
    2f64.powf(-10.0 * t) * ((t - 4.0) / 4.0 * std::f64::consts::FRAC_PI_2).sin() + 1.0
}

/// Whether `(dx, dy)` leads down (or up) and not along the edge.
fn leads(dx: f64, dy: f64, down: bool) -> bool {
    let angle = (if down { dy } else { -dy }).atan2(dx).to_degrees();
    angle > LEAN && angle < 180.0 - LEAN
}

#[derive(Debug, Clone, Copy)]
struct Swipe {
    slot: TouchSlot,
    from: Point<f64, Logical>,
    last: Point<f64, Logical>,
    taken: bool,
    /// Above the picture: lifted there it ends the mode.
    outside: bool,
}

#[derive(Debug, Default)]
pub struct OneHand {
    on: bool,
    /// The way of a whole pull.
    way: f64,
    now: f64,
    /// From where, since when.
    moves: Option<(f64, Option<Duration>)>,
    swipe: Option<Swipe>,
    /// Where the pen is on the glass; the pointer it moves is in the picture.
    pen: Option<Point<f64, Logical>>,
    /// Fingers that came down while the picture was lower, and how much.
    fingers: Vec<(TouchSlot, f64)>,
    /// What was in front: another program ends the mode (`TAPS_APP_TO_EXIT`).
    front: Option<u64>,
    turn: u64,
}

impl OneHand {
    pub fn is_on(&self) -> bool {
        self.on
    }

    pub fn is_active(&self) -> bool {
        self.moves.is_some()
    }

    /// How much lower the picture is now.
    pub fn down(&self) -> f64 {
        self.now
    }

    /// The place on the glass of a pen that is at `pos` of the picture: fingers are told by it.
    pub fn pen_on_glass(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        self.pen.unwrap_or(pos)
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn one_hand_screen(&self) -> Option<Rectangle<f64, Logical>> {
        let o = self.touch_output()?;
        self.builtin_shell.is_panel_output(o, self.shell_primary_output_name().as_deref()).then_some(())?;
        Some(self.space.output_geometry(o)?.to_f64())
    }

    /// Only an upright screen in use has a top that is out of reach.
    fn one_hand_can(&self) -> bool {
        self.wm.settings.desktop.one_hand
            && self.tablet_mode.is_on()
            && self.builtin_shell.is_enabled()
            && !self.is_session_locked()
            && !self.is_installer_mode()
            && !self.pinned.is_on()
            && !self.is_calibrating_pen()
            && !self.builtin_shell.is_screenshot_ui_open()
            && !self.rotation_transition.is_active()
            && self.one_hand_screen().is_some_and(|s| s.size.h > s.size.w)
    }

    pub fn one_hand_starts(&mut self) {
        if self.one_hand.on || !self.one_hand_can() {
            return;
        }
        let Some(screen) = self.one_hand_screen() else { return };
        // The keyboard would lie below the screen.
        if self.osk.is_shown() {
            self.osk_call(Some(false));
        }
        self.one_hand.way = (screen.size.h * WAY).round();
        self.one_hand.on = true;
        self.one_hand.front = self.wm.active_window_id;
        self.one_hand_goes();
        self.one_hand_waits();
        self.feel(Feel::Go);
    }

    pub fn one_hand_ends(&mut self) {
        if self.one_hand.on {
            self.one_hand.on = false;
            self.one_hand.turn += 1;
            self.one_hand_goes();
        }
    }

    fn one_hand_goes(&mut self) {
        if self.wm.animations_enabled() {
            self.one_hand.moves = Some((self.one_hand.now, None));
        } else {
            self.one_hand.now = if self.one_hand.on { self.one_hand.way } else { 0.0 };
            self.one_hand_shows();
        }
        self.mark_dirty();
    }

    fn one_hand_shows(&mut self) {
        self.builtin_shell.one_hand_down = (self.one_hand.now, self.one_hand.way);
    }

    /// Untouched for a while it goes back by itself (`OneHandedTimeoutHandler`).
    fn one_hand_waits(&mut self) {
        self.one_hand.turn += 1;
        let turn = self.one_hand.turn;
        let _ = self.handle.insert_source(Timer::from_duration(STAYS), move |_, _, state| {
            // A finger that still rests is a use of it: its lift begins the time anew.
            if state.one_hand.turn != turn || !state.one_hand.fingers.is_empty() {
                return TimeoutAction::Drop;
            }
            if state.tablet_rt.live.tip_down {
                return TimeoutAction::ToDuration(STAYS);
            }
            state.one_hand_ends();
            TimeoutAction::Drop
        });
    }

    pub(crate) fn tick_one_hand(&mut self, now: Duration) {
        if self.one_hand.on
            && (!self.one_hand_can() || self.wm.active_window_id != self.one_hand.front || self.osk.is_shown())
        {
            self.one_hand_ends();
        }
        let Some((from, since)) = self.one_hand.moves else { return };
        let since = since.unwrap_or(now);
        let t = now.saturating_sub(since).as_secs_f64() / TAKES.as_secs_f64();
        let to = if self.one_hand.on { self.one_hand.way } else { 0.0 };
        self.one_hand.now = from + (to - from) * ease(t);
        self.one_hand.moves = (t < 1.0).then_some((from, Some(since)));
        self.one_hand_shows();
        self.mark_dirty();
    }

    /// A pen over `glass`: where that is in the picture.
    pub(crate) fn one_hand_pen(&mut self, glass: Point<f64, Logical>) -> Point<f64, Logical> {
        self.one_hand.pen = None;
        let down = self.one_hand.now;
        if down <= 0.0 || self.one_hand_screen().is_none_or(|s| !s.contains(glass)) {
            return glass;
        }
        self.one_hand.pen = Some(glass);
        glass - Point::from((0.0, down))
    }

    /// The same for a pen that moves the pointer from where it was.
    pub(crate) fn one_hand_pen_at(&mut self, pos: Point<f64, Logical>) {
        let down = self.one_hand.now;
        self.one_hand.pen = (down > 0.0 && self.one_hand_screen().is_some_and(|s| s.contains(pos))).then(|| pos + Point::from((0.0, down)));
    }

    /// The tip came down: above the picture it ends the mode, in it the mode stays.
    pub fn one_hand_pen_beside(&mut self) -> bool {
        let Some((pen, screen)) = self.one_hand.pen.zip(self.one_hand_screen()).filter(|_| self.one_hand.on) else { return false };
        if pen.y - screen.loc.y < self.one_hand.now {
            self.one_hand_ends();
            return true;
        }
        self.one_hand_waits();
        false
    }

    /// Where the finger is in the picture; `None`: it is not for what is shown.
    pub(crate) fn one_hand_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>) -> Option<Point<f64, Logical>> {
        let Some(screen) = self.one_hand_screen().filter(|s| s.contains(pos)) else { return Some(pos) };
        let y = pos.y - screen.loc.y;
        let edge = screen.size.h - y;
        let near = if self.one_hand.on || !self.osk_covers(pos) { REGION } else { BOTTOM_INSET };
        let down = self.one_hand.now;
        let outside = down > 0.0 && y < down;
        if self.one_hand.swipe.is_none() && (outside || edge < near && (self.one_hand.on || self.one_hand_can())) {
            self.one_hand.swipe = Some(Swipe { slot, from: pos, last: pos, taken: outside, outside });
        } else if self.one_hand.swipe.is_some_and(|s| !s.taken) {
            // Two fingers are something else.
            self.one_hand.swipe = None;
        }
        if outside {
            return None;
        }
        if down > 0.0 {
            self.one_hand.fingers.push((slot, down));
        }
        Some(pos - Point::from((0.0, down)))
    }

    pub(crate) fn one_hand_motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) -> Option<Point<f64, Logical>> {
        let on = self.one_hand.on;
        let bottom = self.one_hand_screen().map_or(f64::MAX, |s| s.loc.y + s.size.h - BOTTOM_INSET);
        if let Some(s) = self.one_hand.swipe.as_mut().filter(|s| s.slot == slot) {
            s.last = pos;
            if s.taken {
                return None;
            }
            let (dx, dy) = (pos.x - s.from.x, pos.y - s.from.y);
            if dx.hypot(dy) > TOUCH_SLOP {
                if pos.y > bottom - if on { REGION } else { 0.0 } && leads(dx, dy, !on) {
                    s.taken = true;
                    self.one_hand_takes(time);
                    return None;
                }
                self.one_hand.swipe = None;
            }
        }
        let down = self.one_hand.fingers.iter().find(|(f, _)| *f == slot).map_or(0.0, |(_, d)| *d);
        Some(pos - Point::from((0.0, down)))
    }

    /// The program and the gestures at the edge lose the finger.
    fn one_hand_takes(&mut self, time: u32) {
        self.nav_forget_wait();
        self.finger_cancel(time);
        if let Some(touch) = self.seat.get_touch() {
            touch.cancel(self);
        }
    }

    /// Returns true when the lift was the swipe's.
    pub(crate) fn one_hand_up(&mut self, slot: TouchSlot) -> bool {
        self.one_hand.fingers.retain(|(f, _)| *f != slot);
        if self.one_hand.on {
            self.one_hand_waits();
        }
        let Some(s) = self.one_hand.swipe.take_if(|s| s.slot == slot) else { return false };
        if !s.taken {
            return false;
        }
        let (dx, dy) = (s.last.x - s.from.x, s.last.y - s.from.y);
        if s.outside || self.one_hand.on {
            if s.outside || dy < 0.0 && dx.hypot(dy) > OUT_WAY {
                self.one_hand_ends();
            }
        } else if dy >= 0.0 {
            // `isSwipeToNotificationEnabled`
            if self.wm.settings.desktop.one_hand_shade {
                self.open_calendar_popover();
            } else {
                self.one_hand_starts();
            }
        }
        true
    }

    pub(crate) fn one_hand_cancel(&mut self) {
        self.one_hand.swipe = None;
        self.one_hand.fingers.clear();
    }
}

/// An element of the frame, lower than it says.
pub struct Lowered<'a, E> {
    inner: &'a E,
    down: i32,
}

/// The frame with its first `top` elements in place and the others `down` lower.
pub fn lowered<E>(elements: &[E], top: usize, down: i32) -> Vec<Lowered<'_, E>> {
    elements.iter().enumerate().map(|(i, inner)| Lowered { inner, down: if i < top { 0 } else { down } }).collect()
}

impl<E: Element> Element for Lowered<'_, E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale) + Point::from((0, self.down))
    }
    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.inner.src()
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        let mut geo = self.inner.geometry(scale);
        geo.loc.y += self.down;
        geo
    }
    fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.inner.opaque_regions(scale)
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<R: Renderer, E: RenderElement<R>> RenderElement<R> for Lowered<'_, E> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        crate::render::drawn_moved((0, self.down).into(), || self.inner.draw(frame, src, dst, damage, opaque_regions))
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        self.inner.underlying_storage(renderer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_down_begins_fast_and_ends_softly() {
        assert!(ease(0.0).abs() < 1e-9 && (ease(1.0) - 1.0).abs() < 1e-9);
        assert!(ease(0.13) > 0.55 && ease(0.5) > 0.95);
        assert!((ease(0.999) - 1.0).abs() < 0.002);
    }

    #[test]
    fn round_corners_come_along() {
        use crate::{render::RoundedSurfaceElement, screenshot::ScreenshotRenderer};
        use smithay::backend::{
            allocator::Fourcc,
            renderer::{
                element::memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                pixman::PixmanRenderer,
                Color32F,
            },
        };
        let mut r = PixmanRenderer::new().expect("renderer");
        let white = MemoryRenderBuffer::from_slice(&[255; 40 * 40 * 4], Fourcc::Abgr8888, (40, 40), 1, Transform::Normal, None);
        let e = MemoryRenderBufferRenderElement::from_buffer(&mut r, (10.0, 10.0), &white, None, None, None, Kind::Unspecified).expect("element");
        let clip = Rectangle::new((10.0, 10.0).into(), (40.0, 40.0).into());
        let e = [RoundedSurfaceElement::new(e, None, clip, [12.0; 4]).software(true)];
        let mut shot = |down: i32| r.capture_elements_rgba((60, 100).into(), Scale::from(1.0), &lowered(&e, 0, down), Color32F::BLACK).expect("picture").2;
        let (plain, low) = (shot(0), shot(30));
        let row = 60 * 4;
        assert!(plain[10 * row + 10 * 4] < 40 && plain[30 * row + 30 * 4] == 255, "the corner is cut");
        assert!(plain[..70 * row] == low[30 * row..]);
    }

    #[test]
    fn only_a_swipe_down_counts() {
        assert!(leads(0.0, 20.0, true) && leads(20.0, 20.0, true));
        assert!(!leads(20.0, 5.0, true) && !leads(0.0, -20.0, true));
        assert!(leads(3.0, -20.0, false) && !leads(0.0, 20.0, false));
    }
}
