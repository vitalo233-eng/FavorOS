//! Profiles of work: named sets of switches ("Work", "Games", "Night", "Battery" and the person's
//! own). `favor-profiles` turns them on and off; a profile changes only what it lists.

use crate::{LiveWallpaper, PowerProfile};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScenarioProfile {
    pub id: String,
    pub name: String,
    pub builtin: bool,
    /// Graphics card for programs started meanwhile: `integrated`, `discrete` or `vvvv:dddd`;
    /// empty or `auto` leaves the choice alone.
    pub gpu_mode: String,
    /// Id of a sound preset (`favor_dsp::presets`); empty leaves the sound alone.
    pub eq_preset: String,
    pub wallpaper: Option<LiveWallpaper>,
    pub dark_theme: Option<bool>,
    /// Turns "Do not disturb" on; `false` leaves it alone.
    pub dnd: bool,
    pub power_profile: Option<PowerProfile>,
    pub brightness_pct: Option<u8>,
    /// Highest refresh rate of the displays, Hz.
    pub refresh_cap_hz: Option<u32>,
    pub auto_on_battery: bool,
    pub auto_on_game: bool,
    /// Daily hours (`"22:00"`, `"07:00"`), empty for none.
    pub schedule_from: String,
    pub schedule_to: String,
}

impl ScenarioProfile {
    /// The name in the language of the interface; a name the person gave is shown as it is.
    pub fn shown_name(&self) -> String {
        match (self.id.as_str(), self.name.as_str()) {
            ("work", "Work") => crate::tr!("Работа", "Work", "Робота"),
            ("gaming", "Gaming") => crate::tr!("Игры", "Gaming", "Ігри"),
            ("night", "Night & Reading") => crate::tr!("Ночь и чтение", "Night and reading", "Ніч і читання"),
            ("battery", "Battery Saver") => crate::tr!("Экономия заряда", "Battery saver", "Економія заряду"),
            (id, "") => id.to_string(),
            (_, name) => name.to_string(),
        }
    }
}

pub fn builtin_profiles() -> Vec<ScenarioProfile> {
    vec![
        ScenarioProfile {
            id: "work".into(),
            name: "Work".into(),
            builtin: true,
            dnd: true,
            power_profile: Some(PowerProfile::Balanced),
            ..Default::default()
        },
        ScenarioProfile {
            id: "gaming".into(),
            name: "Gaming".into(),
            builtin: true,
            gpu_mode: "discrete".into(),
            dnd: true,
            power_profile: Some(PowerProfile::Performance),
            auto_on_game: true,
            ..Default::default()
        },
        ScenarioProfile {
            id: "night".into(),
            name: "Night & Reading".into(),
            builtin: true,
            eq_preset: "night".into(),
            dark_theme: Some(true),
            dnd: true,
            brightness_pct: Some(35),
            schedule_from: "22:30".into(),
            schedule_to: "07:00".into(),
            ..Default::default()
        },
        ScenarioProfile {
            id: "battery".into(),
            name: "Battery Saver".into(),
            builtin: true,
            gpu_mode: "integrated".into(),
            power_profile: Some(PowerProfile::PowerSaver),
            brightness_pct: Some(45),
            refresh_cap_hz: Some(60),
            auto_on_battery: true,
            ..Default::default()
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilesConfig {
    /// The profile that is on (empty = none). Written by `favor-profiles`: setting it alone
    /// changes nothing else.
    pub active_id: String,
    /// Turn profiles on by themselves: on battery, in a game, by the hours.
    pub auto_switch: bool,
    pub items: Vec<ScenarioProfile>,
}

impl Default for ProfilesConfig {
    fn default() -> Self {
        Self { active_id: String::new(), auto_switch: false, items: builtin_profiles() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_files_are_read() {
        // Fields that are gone (firewall_stealth, pinned_apps) do not stop the reading.
        let old = "auto_switch = true\n[[items]]\nid = \"x\"\nname = \"Mine\"\ngpu_mode = \"auto\"\npower_profile = \"power_saver\"\nfirewall_stealth = true\npinned_apps = [\"a\"]\n";
        let c: ProfilesConfig = toml::from_str(old).unwrap();
        assert_eq!(c.items[0].power_profile, Some(PowerProfile::PowerSaver));
        assert_eq!(c.items[0].shown_name(), "Mine");
        let again: ProfilesConfig = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(c, again);
    }

    #[test]
    fn a_new_profile_lists_nothing() {
        let p = ScenarioProfile::default();
        assert!(p.power_profile.is_none() && p.dark_theme.is_none() && !p.dnd && p.gpu_mode.is_empty());
    }
}
