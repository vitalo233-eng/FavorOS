//! Calibration of a pen display: the user touches four marks, the compositor compares where the
//! pen reports itself with where it was aimed, and keeps the correction in the pen's profile
//! once the user has tried it and pressed Save.

use favor_config::{compute_calibration_from_4_points, normalize_tablet_name, TabletProfile, IDENTITY_CALIBRATION};
use favor_shell::pen_calibration::{mark_points, Button};
use smithay::{
    output::Output,
    utils::{Logical, Point, Rectangle, Transform},
};
use tracing::{info, warn};

use crate::state::{Backend, FavorState};
use crate::tablet::{place_on_area, tablet_point_for};

/// A touch further from its mark than this part of the screen's shorter side is a slip.
const MAX_OFFSET: f64 = 0.12;
/// The pen may wander this far (part of the tablet) while it touches a mark.
const MAX_WANDER: f64 = 0.02;
/// How far the four touches may disagree with the correction made from them.
const MAX_RESIDUAL: f64 = 0.012;

/// Why a touch was refused, as the layer numbers its hints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    None = 0,
    TooFar = 1,
    Moved = 2,
    Uneven = 3,
}

#[derive(Debug)]
pub struct PenCalibration {
    /// Normalized name of the pen display.
    pub device: String,
    pub output: String,
    /// The screen on the desktop.
    pub geo: Rectangle<i32, Logical>,
    transform: Transform,
    aspect: Option<f64>,
    /// The pen's profile without any correction.
    profile: TabletProfile,
    measured: Vec<(f64, f64)>,
    samples: Vec<(f64, f64)>,
    pub hint: Hint,
    /// The correction being tried.
    pub result: Option<[f64; 6]>,
    drawing: bool,
    /// The state the layer has to show changed.
    pub changed: bool,
}

impl PenCalibration {
    fn new(
        device: String,
        output: String,
        geo: Rectangle<i32, Logical>,
        transform: Transform,
        aspect: Option<f64>,
        mut profile: TabletProfile,
    ) -> Self {
        profile.calibration = IDENTITY_CALIBRATION;
        Self {
            device,
            output,
            geo,
            transform,
            aspect,
            profile,
            measured: Vec::new(),
            samples: Vec::new(),
            hint: Hint::None,
            result: None,
            drawing: false,
            changed: true,
        }
    }

    pub fn step(&self) -> usize {
        self.measured.len()
    }

    fn mark(&self, i: usize) -> Point<f64, Logical> {
        let (x, y) = mark_points(self.geo.size.w as f32, self.geo.size.h as f32)[i];
        Point::from((x as f64, y as f64))
    }

    /// What the tablet would report for the mark `i` if it needed no correction.
    fn expected(&self, i: usize) -> (f64, f64) {
        tablet_point_for(&self.profile, self.mark(i), self.aspect, self.geo.size, self.transform)
    }

    /// Where the pen lands on the screen, with the correction being tried.
    pub fn place(&self, x: f64, y: f64) -> Point<f64, Logical> {
        place_on_area(&self.profile, x, y, self.aspect, self.geo.size, self.transform)
    }

    /// The pen was lifted: takes the touch as the next mark or says what was wrong with it.
    fn finish_touch(&mut self) {
        let samples = std::mem::take(&mut self.samples);
        if samples.is_empty() || self.result.is_some() {
            return;
        }
        self.changed = true;
        let n = samples.len() as f64;
        let mean = samples.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0 / n, a.1 + p.1 / n));
        if samples.iter().any(|p| (p.0 - mean.0).hypot(p.1 - mean.1) > MAX_WANDER) {
            self.hint = Hint::Moved;
            return;
        }
        let (at, mark) = (self.place(mean.0, mean.1), self.mark(self.step()));
        let short = self.geo.size.w.min(self.geo.size.h) as f64;
        if (at.x - mark.x).hypot(at.y - mark.y) > MAX_OFFSET * short {
            self.hint = Hint::TooFar;
            return;
        }
        self.hint = Hint::None;
        self.measured.push(mean);
        if self.measured.len() < 4 {
            return;
        }
        let measured: [(f64, f64); 4] = std::array::from_fn(|i| self.measured[i]);
        let expected: [(f64, f64); 4] = std::array::from_fn(|i| self.expected(i));
        match compute_calibration_from_4_points(measured, expected) {
            Some(cal) if residual(&cal, &measured, &expected) <= MAX_RESIDUAL => {
                self.profile.calibration = cal;
                self.result = Some(cal);
            }
            _ => {
                self.restart();
                self.hint = Hint::Uneven;
            }
        }
    }

    fn restart(&mut self) {
        self.measured.clear();
        self.samples.clear();
        self.result = None;
        self.drawing = false;
        self.hint = Hint::None;
        self.profile.calibration = IDENTITY_CALIBRATION;
        self.changed = true;
    }
}

/// The largest distance between a corrected touch and its mark.
fn residual(cal: &[f64; 6], measured: &[(f64, f64); 4], expected: &[(f64, f64); 4]) -> f64 {
    let [a, b, tx, c, d, ty] = *cal;
    measured
        .iter()
        .zip(expected)
        .map(|(m, e)| (a * m.0 + b * m.1 + tx - e.0).hypot(c * m.0 + d * m.1 + ty - e.1))
        .fold(0.0, f64::max)
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub fn is_calibrating_pen(&self) -> bool {
        self.pen_calibration.is_some()
    }

    /// Opens the calibration for the named tablet (empty: the one in use).
    pub fn start_pen_calibration(&mut self, name: &str) -> Result<(), String> {
        if !self.builtin_shell.is_enabled() || self.builtin_shell.is_locked() {
            return Err("the desktop is not open".into());
        }
        let wanted = normalize_tablet_name(name);
        let names = &self.tablet_rt.device_names;
        let device = [wanted.as_str(), self.tablet_rt.live.device_name.as_str()]
            .into_iter()
            .find(|w| !w.is_empty() && names.values().any(|n| n == w))
            .map(str::to_string)
            .or_else(|| names.values().min().cloned())
            .ok_or("no tablet is connected")?;
        // The pen of a device may have several nodes; the one with known proportions is the surface.
        let id = names
            .iter()
            .filter(|(_, n)| **n == device)
            .map(|(id, _)| id)
            .max_by_key(|id| self.tablet_aspects.contains_key(*id))
            .cloned()
            .ok_or("no tablet is connected")?;
        let profile = self.effective_tablet_profile(&id);
        if profile.relative_mode {
            return Err("the pen moves the pointer like a mouse".into());
        }
        let output = self
            .space
            .outputs()
            .find(|o| o.name() == profile.output)
            .or_else(|| self.space.outputs().next().filter(|_| self.space.outputs().count() == 1))
            .cloned()
            .ok_or("choose the screen of the pen first")?;
        let geo = self.space.output_geometry(&output).ok_or("no screen")?;
        self.close_context_menu();
        self.close_control_center();
        self.close_calendar_popover();
        info!(tablet = %device, output = %output.name(), "Pen calibration started");
        self.pen_calibration = Some(PenCalibration::new(
            device,
            output.name(),
            geo,
            output.current_transform(),
            self.tablet_aspects.get(&id).copied(),
            profile,
        ));
        self.tablet_rt.live.calibrating = true;
        self.mark_dirty();
        Ok(())
    }

    /// Ends the calibration; `save` keeps the correction that was tried.
    pub fn end_pen_calibration(&mut self, save: bool) {
        let Some(cal) = self.pen_calibration.take() else { return };
        self.tablet_rt.live.calibrating = false;
        self.builtin_shell.close_pen_calibration();
        if let (true, Some(m)) = (save, cal.result) {
            let tablet = &mut self.wm.settings.tablet;
            let one_tablet = {
                let mut names: Vec<_> = self.tablet_rt.device_names.values().collect();
                names.sort();
                names.dedup();
                names.len() <= 1
            };
            // A profile of its own is only made when there is another tablet to tell apart from.
            if one_tablet && !tablet.devices.contains_key(&cal.device) {
                tablet.calibration = m;
            } else {
                tablet.profile_mut_for(&cal.device).calibration = m;
            }
            info!(tablet = %cal.device, "Pen calibration saved");
            if let Err(err) = self.wm.save_settings() {
                warn!(%err, "Pen calibration: settings not saved");
            }
        }
        self.mark_dirty();
    }

    fn calibration_button(&mut self, b: Button) {
        match b {
            Button::Cancel => self.end_pen_calibration(false),
            Button::Save => self.end_pen_calibration(true),
            Button::Again => {
                if let Some(c) = self.pen_calibration.as_mut() {
                    c.restart();
                }
            }
        }
        self.mark_dirty();
    }

    fn is_calibrated_pen(&self, device_id: &str) -> bool {
        let name = self.tablet_rt.device_names.get(device_id);
        self.pen_calibration.as_ref().is_some_and(|c| Some(&c.device) == name)
    }

    /// The pen moved to `(x, y)` of the tablet, uncorrected.
    pub fn calibration_pen_motion(&mut self, device_id: &str, x: f64, y: f64) {
        if !self.is_calibrated_pen(device_id) {
            return;
        }
        let Some(c) = self.pen_calibration.as_mut() else { return };
        let at = c.place(x, y);
        if c.result.is_none() && !c.samples.is_empty() {
            c.samples.push((x, y));
        }
        let drawing = c.drawing;
        self.builtin_shell.calibration_pen(at, drawing, false);
        self.mark_dirty();
    }

    /// The tip touched the tablet at `(x, y)`, uncorrected.
    pub fn calibration_pen_down(&mut self, device_id: &str, x: f64, y: f64) {
        if !self.is_calibrated_pen(device_id) {
            return;
        }
        let Some(c) = self.pen_calibration.as_mut() else { return };
        let at = c.place(x, y);
        if let Some(b) = self.builtin_shell.calibration_button_at(at) {
            self.calibration_button(b);
            return;
        }
        if c.result.is_some() {
            c.drawing = true;
            self.builtin_shell.calibration_pen(at, true, true);
        } else {
            c.samples = vec![(x, y)];
            self.builtin_shell.calibration_pressed(true);
        }
        self.mark_dirty();
    }

    pub fn calibration_pen_up(&mut self) {
        let Some(c) = self.pen_calibration.as_mut() else { return };
        c.drawing = false;
        c.finish_touch();
        self.builtin_shell.calibration_pressed(false);
        self.mark_dirty();
    }

    /// The pen left the tablet: an unfinished touch does not count.
    pub fn calibration_pen_out(&mut self) {
        let Some(c) = self.pen_calibration.as_mut() else { return };
        c.samples.clear();
        c.drawing = false;
        self.builtin_shell.calibration_pen_out();
    }

    /// A click or a finger at a place of the desktop: only the buttons react.
    pub fn calibration_click(&mut self, at: Point<f64, Logical>) {
        let Some(c) = self.pen_calibration.as_ref() else { return };
        if let Some(b) = self.builtin_shell.calibration_button_at(at - c.geo.loc.to_f64()) {
            self.calibration_button(b);
        }
    }

    /// Follows the pointer over the buttons.
    pub fn calibration_hover(&mut self, at: Point<f64, Logical>) {
        let Some(c) = self.pen_calibration.as_ref() else { return };
        self.builtin_shell.calibration_hover(at - c.geo.loc.to_f64());
        self.mark_dirty();
    }

    /// Enter during the check.
    pub fn calibration_confirm(&mut self) {
        if self.pen_calibration.as_ref().is_some_and(|c| c.result.is_some()) {
            self.end_pen_calibration(true);
        }
    }

    /// Ends it when its screen or its tablet is gone, or the session got locked.
    pub fn check_pen_calibration(&mut self, output: &Output) {
        let Some(c) = self.pen_calibration.as_ref() else { return };
        let lost_screen = output.name() == c.output
            && (self.space.output_geometry(output) != Some(c.geo) || output.current_transform() != c.transform);
        let gone = !self.space.outputs().any(|o| o.name() == c.output);
        let unplugged = !self.tablet_rt.device_names.values().any(|n| *n == c.device);
        if lost_screen || gone || unplugged || self.builtin_shell.is_locked() {
            self.end_pen_calibration(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::utils::Size;

    fn session(transform: Transform, rotation: &str) -> PenCalibration {
        let size: Size<i32, Logical> = if matches!(transform, Transform::_90 | Transform::_270) { (900, 1600).into() } else { (1600, 900).into() };
        let profile = TabletProfile { rotation: rotation.parse().unwrap(), ..TabletProfile::default() };
        PenCalibration::new("Pen".into(), "A".into(), Rectangle::new((100, 50).into(), size), transform, Some(16.0 / 9.0), profile)
    }

    /// What a pen display with an error reports when it is aimed at `(x, y)`.
    fn skew((x, y): (f64, f64)) -> (f64, f64) {
        (x * 1.01 + 0.012, y * 0.985 - 0.008)
    }

    fn touch(c: &mut PenCalibration, p: (f64, f64)) {
        c.samples = vec![p, (p.0 + 0.001, p.1), (p.0 - 0.001, p.1)];
        c.finish_touch();
    }

    #[test]
    fn four_touches_put_the_pen_under_the_tip_on_every_screen_rotation() {
        for t in [Transform::Normal, Transform::_90, Transform::_180, Transform::_270] {
            for r in ["0", "90", "180", "270"] {
                let mut c = session(t, r);
                for i in 0..4 {
                    let p = skew(c.expected(i));
                    touch(&mut c, p);
                    assert_eq!(c.hint, Hint::None, "{t:?} {r} mark {i}");
                }
                assert!(c.result.is_some());
                let aim = Point::<f64, Logical>::from((300.0, 500.0));
                let raw = {
                    let mut plain = c.profile.clone();
                    plain.calibration = IDENTITY_CALIBRATION;
                    skew(tablet_point_for(&plain, aim, c.aspect, c.geo.size, c.transform))
                };
                let at = c.place(raw.0, raw.1);
                assert!((at.x - aim.x).hypot(at.y - aim.y) < 1.0, "{t:?} {r}: {at:?}");
            }
        }
    }

    #[test]
    fn slips_are_refused() {
        let mut c = session(Transform::Normal, "0");
        touch(&mut c, (0.5, 0.5));
        assert_eq!((c.hint, c.step()), (Hint::TooFar, 0));
        let p = c.expected(0);
        c.samples = vec![p, (p.0 + 0.1, p.1)];
        c.finish_touch();
        assert_eq!((c.hint, c.step()), (Hint::Moved, 0));
        // One touch off in its own way cannot be corrected with the others.
        for i in 0..4 {
            let p = c.expected(i);
            touch(&mut c, if i == 2 { (p.0 - 0.06, p.1) } else { p });
        }
        assert_eq!((c.hint, c.step(), c.result), (Hint::Uneven, 0, None));
    }
}
