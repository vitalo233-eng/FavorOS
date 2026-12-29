//! Night light: warmer screen colours through the CRTC gamma ramps (DRM backend only).
//! The colour temperature fades smoothly (~0.8 s) when night light turns on or off, either
//! manually (quick settings, Settings → Display) or by schedule (checked every clock minute).
//! The fade follows the wall clock, not a step count: on real GPUs every gamma update waits for
//! a vblank (or longer), and 36 fixed steps used to stretch to many seconds.

use std::time::Duration;

use smithay::reexports::calloop::{
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};
use tracing::warn;

use crate::state::{Backend, FavorState};

const NEUTRAL_K: f32 = 6500.0;
const FADE: Duration = Duration::from_millis(800);
const FADE_STEP: Duration = Duration::from_millis(40);
/// The final colour is sent once more after the fade: a gamma update can be refused while a page
/// flip is pending.
const SETTLE: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub struct NightLightState {
    pub current_k: f32,
    pub target_k: f32,
    from_k: f32,
    /// Extra dim, in the same way.
    dim: f32,
    target_dim: f32,
    from_dim: f32,
    vision: favor_config::vision::Vision,
    started: Option<std::time::Instant>,
    timer: Option<RegistrationToken>,
}

impl Default for NightLightState {
    fn default() -> Self {
        Self { current_k: NEUTRAL_K, target_k: NEUTRAL_K, from_k: NEUTRAL_K, dim: 1.0, target_dim: 1.0, from_dim: 1.0, vision: Default::default(), started: None, timer: None }
    }
}

/// Gamma ramp (`len` entries, 16-bit) for one channel with linear gain.
pub fn gamma_ramp(len: usize, gain: f32) -> Vec<u16> {
    let n = len.max(2);
    (0..len).map(|i| ((i as f32 / (n - 1) as f32) * gain.clamp(0.0, 1.0) * 65535.0).round() as u16).collect()
}

/// `drm_color_ctm`: nine numbers with a sign bit and 32 bits after the point.
pub fn matrix_for_drm(m: &favor_config::vision::Matrix) -> [u64; 9] {
    std::array::from_fn(|i| {
        let v = f64::from(m[i / 3][i % 3]);
        (v.abs() * 4_294_967_296.0).round() as u64 | if v < 0.0 { 1 << 63 } else { 0 }
    })
}

/// Local time as minutes after midnight.
pub fn local_minutes() -> u32 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    // SAFETY: `tm` is a plain C struct filled by `localtime_r` from a valid time_t.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };
    (tm.tm_hour.max(0) as u32) * 60 + tm.tm_min.max(0) as u32
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Re-evaluates night light from settings/schedule and starts a fade if the target changed.
    pub fn update_night_light(&mut self) {
        let d = &self.wm.settings.display;
        let target = if d.night_light_active_at(local_minutes()) {
            d.night_light_temperature.clamp(2500, 6000) as f32
        } else {
            NEUTRAL_K
        };
        let vision = d.vision.clone();
        let dim = vision.dimmed();
        let mixes = self.tablet_mode.is_on() && self.backend_data.mixes_colours();
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.set_night_light(target < NEUTRAL_K);
            cc.set_mixes_colours(mixes);
        }
        // Colours change at once, only light goes slowly.
        if self.night_light.vision != vision {
            self.night_light.vision = vision;
            self.apply_night_light_k(self.night_light.current_k);
        }
        let nl = &mut self.night_light;
        if (nl.target_k - target).abs() < 1.0 && (nl.target_dim - dim).abs() < 0.002 && nl.timer.is_none() {
            return;
        }
        // A pending settle pass would delay the new fade by SETTLE: restart the timer instead.
        if nl.started.is_none() {
            if let Some(tok) = nl.timer.take() {
                self.handle.remove(tok);
            }
        }
        let nl = &mut self.night_light;
        nl.from_k = nl.current_k;
        nl.target_k = target;
        (nl.from_dim, nl.target_dim) = (nl.dim, dim);
        nl.started = Some(std::time::Instant::now());
        if !self.wm.animations_enabled() {
            self.night_light.current_k = target;
            self.night_light.dim = dim;
            self.apply_night_light_k(target);
            return;
        }
        if self.night_light.timer.is_none() {
            let timer = Timer::from_duration(FADE_STEP);
            match self.handle.insert_source(timer, |_, _, state| {
                let nl = &mut state.night_light;
                let Some(started) = nl.started else {
                    // Settle pass after the fade: send the final colour once more.
                    let k = nl.target_k;
                    nl.timer = None;
                    state.apply_night_light_k(k);
                    return TimeoutAction::Drop;
                };
                let t = (started.elapsed().as_secs_f32() / FADE.as_secs_f32()).min(1.0);
                let e = t * t * (3.0 - 2.0 * t);
                nl.current_k = nl.from_k + (nl.target_k - nl.from_k) * e;
                nl.dim = nl.from_dim + (nl.target_dim - nl.from_dim) * e;
                let k = nl.current_k;
                let done = t >= 1.0;
                state.apply_night_light_k(k);
                if done {
                    state.night_light.started = None;
                    TimeoutAction::ToDuration(SETTLE)
                } else {
                    TimeoutAction::ToDuration(FADE_STEP)
                }
            }) {
                Ok(tok) => self.night_light.timer = Some(tok),
                Err(err) => warn!("Failed to start night light fade: {err}"),
            }
        }
    }

    /// Re-sends the current gamma (after VT switch / monitor hotplug).
    pub fn reapply_night_light(&mut self) {
        let k = self.night_light.current_k;
        let nl = &self.night_light;
        if (k - NEUTRAL_K).abs() >= 1.0 || nl.dim < 1.0 || nl.vision.invert || nl.vision.correct {
            self.apply_night_light_k(k);
        }
        self.update_night_light();
    }

    fn apply_night_light_k(&mut self, k: f32) {
        let nl = &self.night_light;
        let light = favor_config::temperature_rgb(k.round() as u32).map(|g| g * nl.dim);
        let (matrix, gains, inverted) = favor_config::vision::Vision { dim: false, ..nl.vision.clone() }.screen(light);
        self.backend_data.set_colour_matrix(matrix, inverted);
        self.backend_data.set_color_gains(gains);
    }

    /// A tile of the shade that is only a setting.
    pub(crate) fn toggle_setting(&mut self, id: &str) {
        let s = &mut self.wm.settings;
        let on = match id {
            "dim" => &mut s.display.vision.dim,
            "invert" => &mut s.display.vision.invert,
            "correct" => &mut s.display.vision.correct,
            "onehand" => &mut s.desktop.one_hand,
            _ => return,
        };
        *on = !*on;
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to save a setting of the shade");
        }
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.apply_settings(&self.wm.settings.as_shown());
        }
        self.update_night_light();
        self.mark_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramps_are_linear_and_scaled() {
        let r = gamma_ramp(256, 1.0);
        assert_eq!((r[0], r[255]), (0, 65535));
        let w = gamma_ramp(256, 0.5);
        assert!((w[255] as i32 - 32768).abs() <= 1);
        assert!(w.windows(2).all(|p| p[0] <= p[1]));
        assert!(local_minutes() < 24 * 60);
        let m = matrix_for_drm(&[[1.0, -0.5, 0.0], [0.0; 3], [0.0; 3]]);
        assert_eq!(m[..3], [1 << 32, 1 << 63 | 1 << 31, 0]);
    }
}
