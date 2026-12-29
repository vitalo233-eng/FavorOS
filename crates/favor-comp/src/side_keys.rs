//! Touch mode: the buttons at the edge of a phone or a tablet (`PhoneWindowManager`).
//!
//! A volume button steps the volume and goes on while it is held. Together with the power button it
//! does something else: quieter takes a picture of the screen, louder stops the ringing. For that
//! the first step waits a moment, as the buttons are never pressed at quite the same time.

use std::time::Duration;

use smithay::reexports::calloop::{
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};
use tracing::warn;

use favor_config::{Hush, Ring};

use crate::state::{Backend, FavorState};

/// `KeyCombinationManager.COMBINE_KEY_DELAY_MILLIS`.
const TOGETHER: Duration = Duration::from_millis(150);
/// `ViewConfiguration`: the time to the first repeat, less the wait above, and between repeats.
const HELD: Duration = Duration::from_millis(400 - 150);
const REPEATS: Duration = Duration::from_millis(50);

/// The volume button that is down.
#[derive(Debug)]
pub struct VolumeKey {
    up: bool,
    stepped: bool,
    timer: RegistrationToken,
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(crate) fn volume_button(&mut self, up: bool, pressed: bool) {
        let before = self.volume_key.take();
        if let Some(k) = &before {
            self.handle.remove(k.timer);
        }
        if !pressed {
            // Let go before its turn: the step is due.
            if let Some(k) = before.filter(|k| !k.stepped) {
                self.volume_steps(k.up);
            }
            return;
        }
        if self.power_is_down() && self.buttons_together(up) {
            return;
        }
        let timer = self.handle.insert_source(Timer::from_duration(TOGETHER), move |_, _, state| {
            let Some(k) = state.volume_key.as_mut() else { return TimeoutAction::Drop };
            let next = if std::mem::replace(&mut k.stepped, true) { REPEATS } else { HELD };
            state.volume_steps(up);
            TimeoutAction::ToDuration(next)
        });
        match timer {
            Ok(timer) => self.volume_key = Some(VolumeKey { up, stepped: false, timer }),
            Err(err) => {
                warn!("Volume button: {err}");
                self.volume_steps(up);
            }
        }
    }

    fn volume_steps(&mut self, up: bool) {
        self.handle_volume_step(if up { 5 } else { -5 });
    }

    /// The power button went down: is it together with a volume button?
    pub(crate) fn power_joins_volume(&mut self) -> bool {
        let Some(up) = self.volume_key.as_ref().filter(|k| !k.stepped).map(|k| k.up) else { return false };
        if !self.buttons_together(up) {
            return false;
        }
        if let Some(k) = self.volume_key.take() {
            self.handle.remove(k.timer);
        }
        true
    }

    fn buttons_together(&mut self, up: bool) -> bool {
        let ring = match self.wm.settings.audio.hush {
            _ if !up => None,
            Hush::Off => return false,
            Hush::Vibrate => Some(Ring::Vibrate),
            Hush::Mute => Some(Ring::Silent),
        };
        // Neither the menu nor the rest of the screen follows from this press.
        self.power_press_is_spent();
        match ring {
            Some(ring) => self.choose_ring(ring),
            None => self.trigger_screenshot_full(),
        }
        true
    }
}
