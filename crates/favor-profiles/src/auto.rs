//! Profiles that turn on by themselves: on battery, in a full-screen game, by the hours.

use crate::comp::Window;
use favor_config::profiles::ScenarioProfile;
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Now {
    pub on_battery: bool,
    pub in_game: bool,
    /// Minute of the day by the clock on the wall.
    pub minute: u16,
}

/// `"22:30"` as a minute of the day.
pub fn minutes(s: &str) -> Option<u16> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m) = (h.parse::<u16>().ok()?, m.parse::<u16>().ok()?);
    (h < 24 && m < 60 && s.trim().len() <= 5).then_some(h * 60 + m)
}

fn in_hours(p: &ScenarioProfile, now: u16) -> bool {
    match (minutes(&p.schedule_from), minutes(&p.schedule_to)) {
        (Some(f), Some(t)) if f < t => (f..t).contains(&now),
        (Some(f), Some(t)) if f > t => now >= f || now < t,
        _ => false,
    }
}

/// The profile for this moment: a game first, then the battery, then the hours.
pub fn pick(profiles: &[ScenarioProfile], now: Now) -> Option<&ScenarioProfile> {
    let first = |ok: &dyn Fn(&ScenarioProfile) -> bool| profiles.iter().find(|p| ok(p));
    None.or_else(|| now.in_game.then(|| first(&|p| p.auto_on_game)).flatten())
        .or_else(|| now.on_battery.then(|| first(&|p| p.auto_on_battery)).flatten())
        .or_else(|| first(&|p| in_hours(p, now.minute)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    TurnOn(String),
    TurnOff,
}

/// Decides only when the moment changes, so a profile the person turned off (or chose) by hand is
/// not fought with.
#[derive(Debug, Default)]
pub struct Watcher {
    /// `None` until the first look: a profile left on by an earlier session is judged anew.
    last: Option<Option<String>>,
}

impl Watcher {
    /// `active` is the profile that is on, `by_itself` tells it was turned on by this watcher.
    pub fn step(&mut self, picked: Option<&str>, active: &str, by_itself: bool) -> Option<Step> {
        let picked = picked.map(str::to_string);
        if self.last.as_ref() == Some(&picked) {
            return None;
        }
        self.last = Some(picked.clone());
        if !active.is_empty() && !by_itself {
            return None;
        }
        match picked {
            Some(id) if id == active => None,
            Some(id) => Some(Step::TurnOn(id)),
            None if active.is_empty() => None,
            None => Some(Step::TurnOff),
        }
    }
}

/// A game is a program of a game library, or a Windows program, over a whole display.
pub fn game_on_screen(windows: &[Window], outputs: &str) -> bool {
    let Ok(Value::Array(outputs)) = serde_json::from_str(outputs) else { return false };
    windows.iter().filter(|w| w.active && !w.minimized).any(|w| {
        let id = w.app_id.to_lowercase();
        if !(id.starts_with("steam_app_") || id.ends_with(".exe") || id == "gamescope") {
            return false;
        }
        outputs.iter().filter(|o| o["enabled"] == true).any(|o| {
            let scale = o["scale"].as_f64().filter(|s| *s > 0.1).unwrap_or(1.0);
            let side = |k: &str| o["current"][k].as_f64().unwrap_or(f64::MAX) / scale;
            f64::from(w.client.2) >= side("width") - 2.0 && f64::from(w.client.3) >= side("height") - 2.0
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_config::profiles::builtin_profiles;

    #[test]
    fn a_game_before_the_battery_before_the_hours() {
        let items = builtin_profiles();
        let id = |b, g, m| pick(&items, Now { on_battery: b, in_game: g, minute: m }).map(|p| p.id.as_str());
        assert_eq!(id(true, true, 0), Some("gaming"));
        assert_eq!(id(true, false, 0), Some("battery"));
        assert_eq!(id(false, false, 23 * 60 + 15), Some("night"));
        assert_eq!(id(false, false, 7 * 60 - 1), Some("night"));
        assert_eq!(id(false, false, 7 * 60), None);
        assert_eq!(minutes("7:05"), Some(425));
        assert!(minutes("25:00").is_none() && minutes("").is_none() && minutes("7").is_none());
    }

    #[test]
    fn the_choice_of_the_person_is_respected() {
        let mut w = Watcher::default();
        assert_eq!(w.step(Some("battery"), "", false), Some(Step::TurnOn("battery".into())));
        // Turned off by hand while still on battery: stays off.
        assert_eq!(w.step(Some("battery"), "", false), None);
        // Back on the wire: nothing is on, nothing to do.
        assert_eq!(w.step(None, "", false), None);
        assert_eq!(w.step(Some("battery"), "", false), Some(Step::TurnOn("battery".into())));
        assert_eq!(w.step(None, "battery", true), Some(Step::TurnOff));
        // A profile chosen by hand is neither replaced nor turned off.
        assert_eq!(w.step(Some("gaming"), "work", false), None);
        assert_eq!(w.step(None, "work", false), None);
        // Left on by the last session, and its time is over.
        assert_eq!(Watcher::default().step(None, "night", true), Some(Step::TurnOff));
    }

    #[test]
    fn only_a_game_over_the_whole_display_counts() {
        let out = r#"[{"name":"a","enabled":true,"scale":1.5,"current":{"width":2880,"height":1800,"refresh_mhz":1}}]"#;
        let w = |id: &str, wh: (i32, i32), active| Window { id: 1, app_id: id.into(), active, client: (0, 0, wh.0, wh.1), ..Default::default() };
        assert!(game_on_screen(&[w("steam_app_10", (1920, 1200), true)], out));
        assert!(game_on_screen(&[w("Game.EXE", (1920, 1200), true)], out));
        assert!(!game_on_screen(&[w("game.exe", (1280, 720), true)], out));
        assert!(!game_on_screen(&[w("game.exe", (1920, 1200), false)], out));
        assert!(!game_on_screen(&[w("firefox", (1920, 1200), true)], out));
        assert!(!game_on_screen(&[w("game.exe", (1920, 1200), true)], ""));
    }
}
