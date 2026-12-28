//! The battery: where charging stops and what changes when the charger is unplugged.
//! One set for the computer, kept by the root service `favor-power --service`
//! (`system/power-tuning.toml`); programs ask the service and never write the file.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::PowerProfile;

/// The charge below which [`PowerTuningConfig::low_battery_saver`] saves power.
pub const LOW_BATTERY_PCT: u8 = 20;
/// The charge at which the system turns the device off, before the battery cuts it off.
pub const EMPTY_BATTERY_PCT: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerTuningConfig {
    /// Charging stops here, in percent (100 = full charge).
    pub charge_limit_pct: u8,
    /// The person chose the limit. Until then the one the firmware keeps is left alone.
    pub charge_limit_chosen: bool,
    /// `battery_profile` is used while the charger is unplugged.
    pub auto_ac_battery_switch: bool,
    pub battery_profile: PowerProfile,
    /// Power saver at [`LOW_BATTERY_PCT`] and below.
    pub low_battery_saver: bool,
    /// Nothing reads these two. They stay until the rows in Settings that write them are gone.
    pub battery_prefer_igpu: bool,
    pub fan_curve_enabled: bool,
}

impl Default for PowerTuningConfig {
    fn default() -> Self {
        Self {
            charge_limit_pct: 100,
            charge_limit_chosen: false,
            auto_ac_battery_switch: false,
            battery_profile: PowerProfile::PowerSaver,
            low_battery_saver: true,
            battery_prefer_igpu: false,
            fan_curve_enabled: false,
        }
    }
}

pub fn path(root: &Path) -> PathBuf {
    root.join("system").join("power-tuning.toml")
}

impl PowerTuningConfig {
    pub fn load(root: &Path) -> Self {
        let mut c: Self = fs::read_to_string(path(root)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
        c.charge_limit_pct = c.charge_limit_pct.clamp(50, 100);
        c
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let p = path(root);
        if let Some(dir) = p.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = p.with_extension("toml.tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        fs::rename(tmp, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_for_the_computer_and_old_files_are_read() {
        let t = tempfile::tempdir().unwrap();
        let c = PowerTuningConfig::load(t.path());
        assert_eq!(c, PowerTuningConfig::default());
        assert!(!c.charge_limit_chosen, "nothing is written to the battery before a choice");
        let c = PowerTuningConfig { charge_limit_pct: 80, charge_limit_chosen: true, ..c };
        c.save(t.path()).unwrap();
        assert_eq!(PowerTuningConfig::load(t.path()), c);
        // Written by the first version of this file; a limit no battery should have.
        fs::write(path(t.path()), "charge_limit_pct = 5\nfan_hysteresis_c = 3\nbattery_refresh_cap_hz = 60\n[[fan_curve]]\ntemp_c = 40\npwm_pct = 20\n").unwrap();
        assert_eq!(PowerTuningConfig::load(t.path()).charge_limit_pct, 50);
    }
}
