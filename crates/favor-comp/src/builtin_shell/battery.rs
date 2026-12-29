//! Little charge is left. After `PowerUI` and `PowerNotificationWarnings` of Android 17
//! (Copyright The Android Open Source Project, Apache License 2.0): saving power is offered at 20
//! and at 10 percent, unless it begins by itself.

use favor_config::power_tuning::{PowerTuningConfig, LOW_BATTERY_PCT};

use super::*;

/// `config_criticalBatteryWarningLevel`
const SEVERE: u8 = 10;
const SAVES: u8 = 0;

/// Is it time to offer it (`shouldShowLowBatteryWarning`)?
fn offered(was: u8, left: u8, saves: bool) -> bool {
    !saves && left > 5 && [SEVERE, LOW_BATTERY_PCT].iter().any(|l| left <= *l && was > *l)
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(super) fn warn_of_low_battery(&mut self, was: u8, left: u8) {
        use favor_config::i18n::{pick_in, tr_in};
        use favor_config::power_tuning::EMPTY_BATTERY_PCT;
        if self.offers_saver(was, left) {
            return;
        }
        let Some(level) = [EMPTY_BATTERY_PCT, 5, 10].into_iter().find(|l| left <= *l).filter(|l| was > *l) else {
            return;
        };
        let lang = &self.wm.settings.locale.language;
        let title = tr_in(lang, "Осталось {}% заряда", "{}% battery left", "Залишилося {}% заряду", &[&left]);
        let body = if level == EMPTY_BATTERY_PCT {
            pick_in(
                lang,
                "Подключите зарядку: через минуту устройство выключится.",
                "Plug in the charger: the device turns off in a minute.",
                "Підключіть зарядку: за хвилину пристрій вимкнеться.",
            )
        } else {
            pick_in(lang, "Подключите зарядку.", "Plug in the charger.", "Підключіть зарядку.")
        };
        let app = pick_in(lang, "Батарея", "Battery", "Батарея").to_string();
        self.push_local_error_banner(app, title, body.to_string());
    }

    fn offers_saver(&mut self, was: u8, left: u8) -> bool {
        use favor_config::i18n::{pick_in, tr_in};
        let mode = self.builtin_shell.system_status.power_mode;
        // Without power modes there is nothing to turn on.
        if mode.is_none() || !offered(was, left, mode == Some(SAVES)) || PowerTuningConfig::load(self.wm.config_root()).low_battery_saver {
            return false;
        }
        self.withdraw_system_note(|k| *k == LocalUpdateNotice::Saver);
        let lang = &self.wm.settings.locale.language;
        let app = pick_in(lang, "Батарея", "Battery", "Батарея").to_string();
        let title = pick_in(lang, "Включить режим энергосбережения?", "Turn on Battery Saver?", "Увімкнути режим енергозбереження?").to_string();
        let body = tr_in(lang, "Осталось {}% заряда", "{}% battery left", "Залишилося {}% заряду", &[&left]);
        let actions = vec![
            // The first one stands out.
            ("on".to_string(), pick_in(lang, "Включить", "Turn on", "Увімкнути").to_string()),
            ("no".to_string(), pick_in(lang, "Нет", "No thanks", "Ні, дякую").to_string()),
        ];
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.post_local_system_note(LocalUpdateNotice::Saver, app, "battery-caution", title, body, actions, 1, 8000, now);
        true
    }

    pub(super) fn saver_answered(&mut self, key: &str) {
        match key {
            "no" => {}
            "on" => {
                self.builtin_shell.saver_from = self.builtin_shell.system_status.power_mode.filter(|m| *m != SAVES);
                self.set_power_mode(SAVES);
            }
            _ => self.spawn_shell_command(&["favor-settings".to_string(), "--page".to_string(), "power".to_string()]),
        }
    }

    fn set_power_mode(&mut self, mode: u8) {
        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
            worker.send(SysCommand::SetPowerMode(mode));
        }
    }

    /// The charger answers the question; what was agreed to ends with it
    /// (`BatterySaverStateMachine`).
    pub(super) fn saver_goes_on(&mut self) {
        let st = &self.builtin_shell.system_status;
        let (plugged, mode) = (st.plugged, st.power_mode);
        if plugged || mode == Some(SAVES) {
            self.withdraw_system_note(|k| *k == LocalUpdateNotice::Saver);
        }
        if plugged {
            if let Some(before) = self.builtin_shell.saver_from.take().filter(|_| mode == Some(SAVES)) {
                self.set_power_mode(before);
            }
        }
    }

    #[doc(hidden)]
    pub fn battery_for_tests(&mut self, plugged: bool, left: u8) {
        let mut st = self.builtin_shell.system_status.clone();
        (st.battery, st.plugged, st.charging, st.power_mode) = (Some(left), plugged, plugged, st.power_mode.or(Some(1)));
        self.handle_sys_worker_event(SysEvent::Status(st));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_is_offered_at_twenty_and_at_ten_percent() {
        assert!(offered(21, 20, false) && offered(11, 10, false) && offered(100, 15, false));
        assert!(!offered(20, 19, false) && !offered(22, 21, false) && !offered(21, 20, true));
        // The last percents ask for the charger.
        assert!(!offered(100, 5, false));
    }
}
