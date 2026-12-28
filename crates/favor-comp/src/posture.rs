//! How the device is held: the keyboard was taken off or folded back, or it is there again.
//! What tablet mode makes of it is chosen in Settings: nothing, a question, or it follows.

use std::time::Duration;

use favor_config::{tr, TabletAuto};
use smithay::reexports::calloop::{
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};

use crate::state::{Backend, FavorState};

/// Devices leave and come in several pieces; a wireless keyboard may drop out for a moment.
const SETTLE: Duration = Duration::from_millis(900);

#[derive(Debug, Default)]
pub struct Posture {
    /// What the switch in the hinge says, where there is one.
    folded: Option<bool>,
    tablet: Option<bool>,
    /// Tablet mode was turned on because of the keyboard, and goes when it returns.
    ours: bool,
    timer: Option<RegistrationToken>,
}

/// What to do when the device is held another way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Nothing,
    Ask,
    On,
    Off,
    /// The question is out of date.
    Forget,
}

impl Posture {
    fn turn(&mut self, tablet: bool, auto: TabletAuto, mode: bool) -> Turn {
        let before = self.tablet.replace(tablet);
        if before == Some(tablet) {
            return Turn::Nothing;
        }
        match (tablet, auto) {
            (true, TabletAuto::Always) if !mode => Turn::On,
            // At the start there is nothing to ask: it was like that already.
            (true, TabletAuto::Ask) if !mode && before.is_some() => Turn::Ask,
            (false, _) if self.ours && mode => Turn::Off,
            (false, _) if before.is_some() => Turn::Forget,
            _ => Turn::Nothing,
        }
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// The switch in the hinge of a convertible.
    pub(crate) fn posture_switch(&mut self, folded: bool) {
        self.posture.folded = Some(folded);
        self.posture_changes();
    }

    /// An input device came or went.
    pub(crate) fn posture_changes(&mut self) {
        if let Some(t) = self.posture.timer.take() {
            self.handle.remove(t);
        }
        let look = self.handle.insert_source(Timer::from_duration(SETTLE), |_, _, state| {
            state.posture.timer = None;
            state.posture_settled(favor_config::board::touch_without_keyboard());
            TimeoutAction::Drop
        });
        self.posture.timer = look.ok();
    }

    pub fn posture_settled(&mut self, bare: bool) {
        if self.is_installer_mode() {
            return;
        }
        let tablet = bare || self.posture.folded == Some(true);
        let (auto, mode) = (self.wm.settings.desktop.tablet_auto, self.wm.settings.desktop.tablet_mode);
        match self.posture.turn(tablet, auto, mode) {
            Turn::Nothing => {}
            Turn::On => self.posture_answered(),
            Turn::Off => {
                self.posture.ours = false;
                self.set_tablet_mode(false);
            }
            Turn::Forget => self.withdraw_tablet_question(),
            Turn::Ask => {
                self.withdraw_tablet_question();
                self.ask_for_tablet_mode(
                    tr!("Сенсорный режим", "Touch mode", "Сенсорний режим"),
                    tr!("Клавиатура отсоединена", "The keyboard is detached", "Клавіатуру від'єднано"),
                    tr!(
                        "Перейти в сенсорный режим? Он выключится, когда клавиатура вернётся.",
                        "Switch to touch mode? It turns off when the keyboard is back.",
                        "Перейти в сенсорний режим? Він вимкнеться, коли клавіатура повернеться."
                    ),
                    tr!("Включить", "Turn on", "Увімкнути"),
                    tr!("Всегда", "Always", "Завжди"),
                );
            }
        }
    }

    /// Turned on because of the keyboard.
    pub(crate) fn posture_answered(&mut self) {
        self.posture.ours = true;
        self.set_tablet_mode(true);
    }

    /// The person chose the mode by hand: it stays as chosen.
    pub(crate) fn posture_by_hand(&mut self) {
        self.posture.ours = false;
        self.withdraw_tablet_question();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_goes_with_the_keyboard_only_when_it_came_with_it() {
        let mut p = Posture::default();
        assert_eq!(p.turn(false, TabletAuto::Always, false), Turn::Nothing);
        assert_eq!(p.turn(true, TabletAuto::Always, false), Turn::On);
        p.ours = true;
        assert_eq!(p.turn(true, TabletAuto::Always, true), Turn::Nothing);
        assert_eq!(p.turn(false, TabletAuto::Always, true), Turn::Off);
        p.ours = false;
        // Chosen by hand: it stays.
        assert_eq!(p.turn(true, TabletAuto::Always, true), Turn::Nothing);
        assert_ne!(p.turn(false, TabletAuto::Always, true), Turn::Off);
    }

    #[test]
    fn a_question_is_asked_once_and_not_at_the_start() {
        let mut p = Posture::default();
        assert_eq!(p.turn(true, TabletAuto::Ask, false), Turn::Nothing);
        assert_eq!(p.turn(false, TabletAuto::Ask, false), Turn::Forget);
        assert_eq!(p.turn(true, TabletAuto::Ask, false), Turn::Ask);
        assert_eq!(p.turn(true, TabletAuto::Ask, false), Turn::Nothing);
        assert_eq!(p.turn(false, TabletAuto::Never, false), Turn::Forget);
        assert_eq!(p.turn(true, TabletAuto::Never, false), Turn::Nothing);
    }
}
