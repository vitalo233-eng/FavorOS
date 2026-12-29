//! The circles of [`super::bubbles`] under a finger or the mouse, and their picture. Ported from
//! `BubbleStackView`, `StackAnimationController` and `ExpandedViewAnimationController` of the
//! window manager shell of Android 17 (Copyright The Android Open Source Project, Apache License
//! 2.0); the look is ours.

use std::time::Duration;

use smithay::{
    reexports::calloop::{
        timer::{TimeoutAction, Timer},
        RegistrationToken,
    },
    utils::{Logical, Point, Rectangle, Size},
};

use super::{
    bubbles::{down_of, params, SIZE},
    pip::touch::{circle_center, CIRCLE},
};
use crate::{
    anim::{Spring1D, SpringParams},
    feel::Feel,
    state::{Backend, FavorState},
    tablet_nav::Source,
};

/// The finger moved, it did not touch (`ViewConfiguration.getScaledTouchSlop`).
const SLOP: f64 = 8.0;
/// `ESCAPE_VELOCITY`: a throw as fast takes the stack to the other edge.
const ESCAPES: f64 = 750.0;
/// `FLING_TO_DISMISS_MIN_VELOCITY`.
const THROWN: f64 = 4000.0;
/// `FLING_FRICTION_Y` 1.9 × 4.2 per second.
const FLING: f64 = 1.0 / (1.9 * 4.2);
/// `bubble_bar_drop_zone_side_size`.
const CORNER: f32 = 200.0;
const HOLD: Duration = Duration::from_millis(450);
/// `SPRING_AFTER_FLING_DAMPING_RATIO`.
const AFTER_FLING: SpringParams = SpringParams { stiffness: 700.0, damping: 45.0, epsilon_pos: 0.3, epsilon_vel: 2.0 };

/// What was pressed.
#[derive(Debug, Clone, Copy, PartialEq)]
enum On {
    Bubble(u64),
    /// Beside the open card.
    Beside,
}

#[derive(Debug)]
pub struct Press {
    by: Source,
    on: On,
    start: Point<f64, Logical>,
    /// From the corner of the circle to the finger.
    grab: Point<f64, Logical>,
    moves: bool,
    /// In the circle that closes.
    held: bool,
    /// Its menu opened: letting go does nothing more.
    done: bool,
    trail: Vec<(Point<f64, Logical>, u32)>,
    rest: Option<RegistrationToken>,
}

/// The closing circle: whether it is there, how much smaller it is, where.
#[derive(Debug)]
pub struct Closing {
    pub shown: Spring1D,
    pub near: Spring1D,
    pub at: Point<f64, Logical>,
    pub id: smithay::backend::renderer::element::Id,
}

impl Default for Closing {
    fn default() -> Self {
        let rest = || Spring1D::settled(0.0, SpringParams::ui());
        Self { shown: rest(), near: rest(), at: Point::default(), id: smithay::backend::renderer::element::Id::new() }
    }
}

impl Press {
    /// Pixels per second over the last tenth.
    fn speed(&self, time: u32) -> Point<f64, Logical> {
        let recent = || self.trail.iter().filter(|(_, t)| time.saturating_sub(*t) <= 100);
        let (Some(a), Some(b)) = (recent().next(), recent().last()) else { return Point::default() };
        let dt = f64::from(b.1.saturating_sub(a.1)) / 1000.0;
        if dt < 0.005 { Point::default() } else { Point::from(((b.0.x - a.0.x) / dt, (b.0.y - a.0.y) / dt)) }
    }
}

/// Which edge the stack goes to after it is let go with this speed.
fn goes_left(x_in_area: f64, width: f64, speed: f64) -> bool {
    if x_in_area + SIZE / 2.0 < width / 2.0 { speed < ESCAPES } else { speed < -ESCAPES }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// The circle under a point; those in front first.
    fn bubble_at(&self, pos: Point<f64, Logical>) -> Option<u64> {
        // With a mouse a film or a game has the whole screen to itself.
        let covered = !self.wm.settings.desktop.tablet_mode && self.wm.fullscreen_on(&self.wm.bubbles.output, self.wm.workspaces.active()).is_some();
        if self.wm.bubbles.list.is_empty() || covered || self.is_session_locked() {
            return None;
        }
        self.wm
            .bubbles
            .list
            .iter()
            .find(|b| (pos.x - b.x.value() - SIZE / 2.0).hypot(pos.y - b.y.value() - SIZE / 2.0) <= SIZE / 2.0 + 2.0)
            .map(|b| b.id)
    }

    /// The pointer is over a circle: what is under it does not see it.
    pub(crate) fn bubble_covers(&self, pos: Point<f64, Logical>) -> bool {
        self.wm.bubble_press.is_some() || self.bubble_at(pos).is_some() && !self.shell_above_windows_at(pos)
    }

    /// Returns true when the press belongs to the circles.
    pub(crate) fn bubble_down(&mut self, by: Source, pos: Point<f64, Logical>, time: u32) -> bool {
        if self.wm.bubbles.list.is_empty() || self.is_session_locked() || self.shell_above_windows_at(pos) {
            return false;
        }
        if self.wm.bubble_press.is_some() {
            return true;
        }
        let on = match self.bubble_at(pos) {
            Some(id) => On::Bubble(id),
            // With a mouse the window that is clicked comes to the front and the card closes itself.
            None if self.wm.bubbles.open.is_some() && by != Source::Mouse && !self.bubble_card_at(pos) => On::Beside,
            None => return false,
        };
        let front = self.wm.bubbles.list.first().map(|b| Point::from((b.x.value(), b.y.value())));
        let corner = match on {
            On::Bubble(id) if self.wm.bubbles.open.is_some() => self.wm.bubbles.list.iter().find(|b| b.id == id).map(|b| Point::from((b.x.value(), b.y.value()))),
            _ => front,
        };
        let rest = matches!(on, On::Bubble(_)).then(|| {
            self.handle
                .insert_source(Timer::from_duration(HOLD), move |_, _, s| {
                    s.bubble_rests();
                    TimeoutAction::Drop
                })
                .ok()
        });
        self.wm.bubble_press = Some(Press {
            by,
            on,
            start: pos,
            grab: corner.map(|c: Point<f64, Logical>| pos - c).unwrap_or_default(),
            moves: false,
            held: false,
            done: false,
            trail: vec![(pos, time)],
            rest: rest.flatten(),
        });
        self.mark_dirty();
        true
    }

    /// The open card, its dialogs and menus.
    fn bubble_card_at(&self, pos: Point<f64, Logical>) -> bool {
        let Some(open) = self.wm.bubbles.open else { return false };
        self.wm.windows.iter().any(|w| !w.minimized && self.wm.root_owner_of(w.id) == open && w.frame_rect().to_f64().contains(pos)) || self.osk_covers(pos)
    }

    /// The finger rests on a circle: its menu.
    fn bubble_rests(&mut self) {
        let Some(p) = self.wm.bubble_press.as_mut().filter(|p| !p.moves && !p.done) else { return };
        let On::Bubble(id) = p.on else { return };
        p.done = true;
        p.rest = None;
        let at = p.start;
        self.feel(Feel::Hold);
        self.open_bubble_menu(id, at);
    }

    pub(crate) fn bubble_motion(&mut self, by: Source, pos: Point<f64, Logical>, time: u32) -> bool {
        let Some(p) = self.wm.bubble_press.as_mut() else { return false };
        if p.by != by || p.done {
            return true;
        }
        p.trail.push((pos, time));
        p.trail.retain(|(_, t)| time.saturating_sub(*t) <= 150);
        if !p.moves {
            if (pos.x - p.start.x).hypot(pos.y - p.start.y) < SLOP {
                return true;
            }
            p.moves = true;
            if let Some(t) = p.rest.take() {
                self.handle.remove(t);
            }
        }
        let Some(p) = self.wm.bubble_press.as_ref() else { return true };
        let (on, corner, held) = (p.on, pos - p.grab, p.held);
        let On::Bubble(id) = on else { return true };
        let Some(area) = self.bubble_area() else { return true };
        let animate = self.wm.animations_enabled();
        let c = circle_center(area.to_i32_round());
        let inside = (pos.x - c.x).hypot(pos.y - c.y) <= CIRCLE * 1.25;
        let to = if inside { Point::from((c.x - SIZE / 2.0, c.y - SIZE / 2.0)) } else { corner };
        let closing = &mut self.wm.bubble_closing;
        closing.at = c;
        closing.shown.set_target(1.0, animate);
        closing.near.set_target(f64::from(u8::from(inside)), animate);
        let one = self.wm.bubbles.open.is_some();
        for (i, b) in self.wm.bubbles.list.iter_mut().enumerate() {
            if one && b.id != id {
                continue;
            }
            // The first is at the finger, the others run after it.
            let leads = one || i == 0;
            let to = if leads { to } else { to + Point::from((0.0, super::bubbles::BEHIND)) };
            for (s, v) in [(&mut b.x, to.x), (&mut b.y, to.y)] {
                s.set_params(params(i));
                if leads && !inside && !held && (s.is_settled() || (s.value() - v).abs() < 6.0) {
                    s.set_immediate(v);
                } else {
                    s.set_target(v, animate);
                }
            }
        }
        if inside != held {
            if let Some(p) = self.wm.bubble_press.as_mut() {
                p.held = inside;
            }
            self.feel(Feel::Point);
        }
        self.mark_dirty();
        true
    }

    pub(crate) fn bubble_up(&mut self, by: Source, time: u32) -> bool {
        match self.wm.bubble_press.as_ref() {
            None => return false,
            Some(p) if p.by != by => return true,
            _ => {}
        }
        let Some(p) = self.wm.bubble_press.take() else { return false };
        if let Some(t) = p.rest {
            self.handle.remove(t);
        }
        let animate = self.wm.animations_enabled();
        self.wm.bubble_closing.shown.set_target(0.0, animate);
        self.wm.bubble_closing.near.set_target(0.0, animate);
        self.mark_dirty();
        if p.done {
            return true;
        }
        let On::Bubble(id) = p.on else {
            self.wm_bubble_close();
            return true;
        };
        let open = self.wm.bubbles.open;
        if !p.moves {
            self.feel(Feel::Tap);
            match open {
                Some(o) if o == id => self.wm_bubble_close(),
                Some(_) => self.wm_bubble_open(id),
                None => {
                    if let Some(id) = self.wm.bubbles.list.first().map(|b| b.id) {
                        self.wm_bubble_open(id);
                    }
                }
            }
            return true;
        }
        let Some(area) = self.bubble_area() else { return true };
        let speed = p.speed(time);
        let at = p.trail.last().map_or(p.start, |t| t.0);
        let c = circle_center(area.to_i32_round());
        let t = if speed.y > THROWN { (c.y - at.y) / speed.y } else { -1.0 };
        if p.held || (t > 0.0 && (at.x + speed.x * t - c.x).abs() < CIRCLE * 1.5) {
            // Put away one of the row, or all of them; the programs are closed as by their cross.
            let ids: Vec<u64> = if open.is_some() { vec![id] } else { self.wm.bubbles.list.iter().map(|b| b.id).collect() };
            for id in ids {
                self.wm_bubble_dismiss(id);
            }
            return true;
        }
        if open.is_none() {
            let corner = at - p.grab;
            self.wm.bubbles.left = goes_left(corner.x - area.loc.x, area.size.w, speed.x);
            self.wm.bubbles.down = Some(down_of(area, corner.y + speed.y * FLING));
            self.bubbles_settle();
            for b in self.wm.bubbles.list.iter_mut().take(1) {
                b.x.set_params(AFTER_FLING);
                b.y.set_params(AFTER_FLING);
                let (x, y) = (b.x.target(), b.y.target());
                b.x.set_target_with_velocity(x, speed.x, animate);
                b.y.set_target_with_velocity(y, speed.y, animate);
            }
        } else {
            self.bubbles_settle();
        }
        true
    }

    pub(crate) fn bubble_cancel(&mut self) {
        if let Some(p) = self.wm.bubble_press.take() {
            if let Some(t) = p.rest {
                self.handle.remove(t);
            }
            let animate = self.wm.animations_enabled();
            self.wm.bubble_closing.shown.set_target(0.0, animate);
            self.wm.bubble_closing.near.set_target(0.0, animate);
            self.bubbles_settle();
        }
    }

    /// An icon of the dock is at `(x, y)` of its monitor: over a lower corner it would become a
    /// circle there (`bubble_bar_drop_zone_side_size`).
    pub fn bubble_hint_at(&mut self, app: &str, x: f32, y: f32) {
        self.wm.bubble_hint = self.bubble_corner_at(app, x, y);
        if self.wm.bubble_hint.is_some() && self.wm.bubbles.list.is_empty() {
            self.wm.bubbles.output = self.shell_primary_output_name().unwrap_or_default();
        }
        self.wm.bubble_hint_at = self.wm.bubble_hint.and_then(|_| self.bubble_rest());
    }

    fn bubble_corner_at(&self, app: &str, x: f32, y: f32) -> Option<bool> {
        if app == favor_shell::dock::LAUNCHER_APP_ID || !self.bubbles_allowed() || self.builtin_shell.is_overview_visible() {
            return None;
        }
        let name = self.shell_primary_output_name()?;
        let geo = self.space.outputs().find(|o| o.name() == name).and_then(|o| self.space.output_geometry(o))?;
        let (w, h) = (geo.size.w as f32, geo.size.h as f32);
        // Over the dock an icon only changes its place; a phone has no room for corners.
        let slide = self.builtin_shell.dock_slide_offset();
        let over_dock = self.builtin_shell.dock().is_some_and(|d| d.drop_slot_at(x - slide.x as f32, y - slide.y as f32).is_some());
        if over_dock || w.min(h) < 600.0 || y < h - CORNER {
            return None;
        }
        if x < CORNER { Some(true) } else if x > w - CORNER { Some(false) } else { None }
    }

    /// The right button of the mouse on a circle.
    pub(crate) fn bubble_asked(&mut self, pos: Point<f64, Logical>) -> bool {
        let Some(id) = self.bubble_at(pos).filter(|_| !self.shell_above_windows_at(pos)) else { return false };
        self.open_bubble_menu(id, pos);
        true
    }
}

/// How large the picture of a circle is: with room for its shadow and light.
pub const FACE: f64 = SIZE + 24.0;
/// The icon in it.
const ICON: f64 = 38.0;

/// Premultiplied pixels of a circle: glass of the accent colour with a bright rim, the icon in it;
/// the one that is open shines.
pub(crate) fn face(icon: Option<&image::RgbaImage>, accent: u32, dark: bool, lit: bool, dot: Option<bool>, px: u32) -> Vec<u8> {
    let unit = FACE as f32 / px as f32;
    let accent = [16, 8, 0].map(|s| ((accent >> s) & 0xFF) as f32 / 255.0);
    let mix = |a: [f32; 3], b: [f32; 3], k: f32| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * k);
    let glass = if dark { mix([0.07, 0.09, 0.14], accent, 0.26) } else { mix([0.96, 0.97, 0.99], accent, 0.18) };
    let side = (ICON as f32 / unit).round().max(1.0) as u32;
    let icon = icon.map(|i| image::imageops::resize(i, side, side, image::imageops::FilterType::Triangle));
    let from = (px.saturating_sub(side)) / 2;
    let (mid, r0) = (FACE as f32 / 2.0, SIZE as f32 / 2.0);
    let cover = |d: f32| (0.5 - d / unit).clamp(0.0, 1.0);
    let mut out = Vec::with_capacity((px * px * 4) as usize);
    for y in 0..px {
        for x in 0..px {
            let (fx, fy) = ((x as f32 + 0.5) * unit - mid, (y as f32 + 0.5) * unit - mid);
            let r = fx.hypot(fy) - r0;
            let mut c = [0.0f32; 4];
            let mut over = |rgb: [f32; 3], a: f32| {
                for i in 0..3 {
                    c[i] = rgb[i] * a + c[i] * (1.0 - a);
                }
                c[3] = a + c[3] * (1.0 - a);
            };
            // Under it a shadow, a little lower, or light.
            let fall = |d: f32| (1.0 - d.max(0.0) / 9.0).clamp(0.0, 1.0).powi(2);
            over([0.0; 3], if dark { 0.42 } else { 0.24 } * fall(fx.hypot(fy - 2.0) - r0));
            if lit {
                over(accent, 0.62 * fall(r));
            }
            // Nothing of the shadow is seen through the glass.
            let body = cover(r);
            for v in &mut c {
                *v *= 1.0 - body;
            }
            let mut over = |rgb: [f32; 3], a: f32| {
                for i in 0..3 {
                    c[i] = rgb[i] * a + c[i] * (1.0 - a);
                }
                c[3] = a + c[3] * (1.0 - a);
            };
            over(glass, 0.86 * body);
            // Light from above.
            let up = (-fy / r0 * 0.5 + 0.5).clamp(0.0, 1.0);
            over([1.0; 3], if dark { 0.10 } else { 0.30 } * up * up * body);
            let wide = if lit { 1.1 } else { 0.7 };
            let rim = cover((r + wide).abs() - wide);
            over(mix(accent, [1.0; 3], 0.45 * up), rim * if lit { 1.0 } else { 0.40 + 0.45 * up });
            if let Some(p) = icon.as_ref().and_then(|i| i.get_pixel_checked(x.wrapping_sub(from), y.wrapping_sub(from))) {
                let a = f32::from(p[3]) / 255.0;
                for i in 0..3 {
                    c[i] = f32::from(p[i]) / 255.0 + c[i] * (1.0 - a);
                }
                c[3] = a + c[3] * (1.0 - a);
            }
            // A dot of new notes, on the side away from the edge (`true`: the right one).
            if let Some(right) = dot {
                let d = (fx - if right { 20.5 } else { -20.5 }).hypot(fy + 20.5);
                for (rgb, r) in [([1.0; 3], 8.0), (accent, 6.2)] {
                    let a = cover(d - r);
                    for i in 0..3 {
                        c[i] = rgb[i] * a + c[i] * (1.0 - a);
                    }
                    c[3] = a + c[3] * (1.0 - a);
                }
            }
            out.extend(c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
        }
    }
    out
}

/// The picture of a circle with its corner at `at`.
pub(crate) fn face_at(at: Point<f64, Logical>) -> Rectangle<f64, Logical> {
    let out = (FACE - SIZE) / 2.0;
    Rectangle::new((at.x - out, at.y - out).into(), Size::from((FACE, FACE)))
}

impl super::bubbles::Bubble {
    /// Where its picture is drawn on the desktop; it grows in.
    pub(crate) fn face_rect(&self) -> Rectangle<f64, Logical> {
        let d = FACE * (0.4 + 0.6 * self.shown.value().clamp(0.0, 1.2));
        let c = Point::<f64, Logical>::from((self.x.value() + SIZE / 2.0, self.y.value() + SIZE / 2.0));
        Rectangle::new((c.x - d / 2.0, c.y - d / 2.0).into(), Size::from((d, d)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_throw_takes_the_stack_over() {
        assert!(goes_left(10.0, 400.0, 0.0) && goes_left(10.0, 400.0, 700.0));
        assert!(!goes_left(10.0, 400.0, 800.0));
        assert!(!goes_left(300.0, 400.0, -700.0) && goes_left(300.0, 400.0, -800.0));
    }

    #[test]
    fn a_face_is_round_and_premultiplied() {
        let red = image::RgbaImage::from_pixel(64, 64, image::Rgba([255, 0, 0, 255]));
        let px = face(Some(&red), 0x7755FF, true, true, None, 84);
        assert!(px.chunks(4).all(|p| p[..3].iter().all(|v| *v <= p[3])));
        let at = |x: usize, y: usize| &px[(y * 84 + x) * 4..][..4];
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(42, 42), [255, 0, 0, 255]);
        assert!((210..=235).contains(&at(42, 66)[3]), "{:?}", at(42, 66));
    }
}
