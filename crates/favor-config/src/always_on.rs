//! The always-on screen: what is shown while the screen rests, and when.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AlwaysOnWhen {
    #[default]
    Always,
    /// Only while the device is charged; a computer without a battery always is.
    Charging,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AlwaysOnFace {
    #[default]
    Line,
    /// Hours over minutes.
    Tower,
    /// A dial with hands.
    Dial,
    Ring,
}

impl AlwaysOnFace {
    pub const ALL: [Self; 4] = [Self::Line, Self::Tower, Self::Dial, Self::Ring];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlwaysOn {
    pub enabled: bool,
    pub when: AlwaysOnWhen,
    /// Minutes it is shown for, on battery and on mains; 0: until the screen is used.
    pub battery_min: u32,
    pub mains_min: u32,
    /// What brings it back when its time is over: a finger, the device in the hand, the mouse.
    pub on_tap: bool,
    pub on_lift: bool,
    pub on_mouse: bool,
    /// Dark between `night_from` and `night_to` ("HH:MM").
    pub night_off: bool,
    pub night_from: String,
    pub night_to: String,
    pub face: AlwaysOnFace,
    /// The accent colour for the details, or everything white.
    pub tinted: bool,
    /// Its own brightness in percent, whatever the screen had before.
    pub brightness: u32,
    /// Less in the dark, more in daylight (needs a light sensor).
    pub adapt: bool,
    pub date: bool,
    pub battery: bool,
    pub notifications: bool,
    pub weather: bool,
    /// The place the weather is for, as the person wrote it; empty: the time zone's city.
    pub city: String,
    pub fahrenheit: bool,
}

impl Default for AlwaysOn {
    fn default() -> Self {
        Self {
            enabled: false,
            when: AlwaysOnWhen::Always,
            battery_min: 10,
            mains_min: 0,
            on_tap: true,
            on_lift: true,
            on_mouse: false,
            night_off: false,
            night_from: "23:00".into(),
            night_to: "07:00".into(),
            face: AlwaysOnFace::Line,
            tinted: true,
            brightness: 40,
            adapt: true,
            date: true,
            battery: true,
            notifications: true,
            weather: false,
            city: String::new(),
            fahrenheit: false,
        }
    }
}

impl AlwaysOn {
    /// Whether the resting screen shows it at `minutes` after midnight.
    pub fn wanted(&self, minutes: u32, on_mains: bool) -> bool {
        self.enabled
            && (self.when == AlwaysOnWhen::Always || on_mains)
            && !(self.night_off && crate::within_hours(&self.night_from, &self.night_to, minutes) == Some(true))
    }

    /// How long it is shown; `None`: until the screen is used.
    pub fn shown_for(&self, on_mains: bool) -> Option<std::time::Duration> {
        let min = if on_mains { self.mains_min } else { self.battery_min };
        (min > 0).then(|| std::time::Duration::from_secs(u64::from(min.min(24 * 60)) * 60))
    }

    /// The place to ask the weather for, if it is wanted (empty: the time zone's city).
    pub fn weather_city(&self) -> Option<&str> {
        (self.enabled && self.weather).then_some(self.city.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_it_is_shown() {
        let mut a = AlwaysOn::default();
        assert!(!a.wanted(600, true));
        a.enabled = true;
        assert!(a.wanted(600, false));
        a.when = AlwaysOnWhen::Charging;
        assert!(!a.wanted(600, false) && a.wanted(600, true));
        a.night_off = true;
        assert!(!a.wanted(23 * 60, true) && !a.wanted(6 * 60 + 59, true) && a.wanted(7 * 60, true));
        a.night_to = "nonsense".into();
        assert!(a.wanted(23 * 60, true));
    }

    #[test]
    fn how_long_it_is_shown() {
        let mut a = AlwaysOn::default();
        assert_eq!(a.shown_for(true), None);
        assert_eq!(a.shown_for(false), Some(std::time::Duration::from_secs(600)));
        a.mains_min = 1;
        assert_eq!(a.shown_for(true), Some(std::time::Duration::from_secs(60)));
    }

    #[test]
    fn weather_only_when_wanted() {
        let mut a = AlwaysOn { enabled: true, weather: true, city: "  ".into(), ..Default::default() };
        assert_eq!(a.weather_city(), Some(""));
        a.city = " Oslo ".into();
        assert_eq!(a.weather_city(), Some("Oslo"));
        a.enabled = false;
        assert_eq!(a.weather_city(), None);
    }
}
