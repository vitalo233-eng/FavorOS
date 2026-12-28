//! Between a profile and the lists of its page.

use crate::{ProfileEdit, ProfilesUi, SettingsWindow};
use favor_config::profiles::ScenarioProfile;
use favor_config::{tr, LiveWallpaper, PowerProfile};
use favor_profiles::machine::{Display, Machine, Real};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

/// In the order of the list in `profiles.slint`.
const WALLPAPERS: [LiveWallpaper; 10] = [
    LiveWallpaper::Aurora,
    LiveWallpaper::Waves,
    LiveWallpaper::Particles,
    LiveWallpaper::Folds,
    LiveWallpaper::Hills,
    LiveWallpaper::Petals,
    LiveWallpaper::Prism,
    LiveWallpaper::Bloom,
    LiveWallpaper::Dunes,
    LiveWallpaper::Horizon,
];
const POWER: [PowerProfile; 3] = [PowerProfile::PowerSaver, PowerProfile::Balanced, PowerProfile::Performance];

/// What this computer lets one choose. A saved choice that is not in a list (a card taken out)
/// has the index -1 and is kept until another is picked.
#[derive(Default)]
pub struct Lists {
    /// Value of `gpu_mode` and its name.
    pub cards: Vec<(String, String)>,
    pub sounds: Vec<(&'static str, String)>,
    pub rates: Vec<u32>,
    pub light: bool,
    pub battery: bool,
}

fn sound_name(id: &str) -> String {
    match id {
        "flat" => tr!("Ровный", "Flat", "Рівний"),
        "bass" => tr!("Басы", "Bass", "Баси"),
        "music" => tr!("Музыка", "Music", "Музика"),
        "movie" => tr!("Кино", "Movies", "Кіно"),
        "games" => tr!("Игры", "Games", "Ігри"),
        "voice" => tr!("Голос", "Voice", "Голос"),
        "treble" => tr!("Высокие", "Treble", "Високі"),
        "night" => tr!("Ночь", "Night", "Ніч"),
        "headphones" => tr!("Наушники", "Headphones", "Навушники"),
        "laptop" => tr!("Динамики ноутбука", "Laptop speakers", "Динаміки ноутбука"),
        "hall" => tr!("Концертный зал", "Concert hall", "Концертна зала"),
        o => o.to_string(),
    }
}

/// Limits that would slow at least one display down.
pub fn useful_rates(displays: &[Display]) -> Vec<u32> {
    [60, 90, 120, 144]
        .into_iter()
        .filter(|cap| {
            let top = cap * 1000 + 500;
            displays.iter().any(|d| d.rates.iter().any(|r| *r > top) && d.rates.iter().any(|r| *r <= top && *r + 2000 > top))
        })
        .collect()
}

impl Lists {
    pub fn new(m: &dyn Machine, names: Vec<(String, String)>, battery: bool) -> Self {
        let mut cards = Vec::new();
        if m.cards().len() > 1 {
            cards.push(("integrated".to_string(), tr!("Встроенная", "Built-in", "Вбудована")));
            cards.push(("discrete".to_string(), tr!("Мощная", "The powerful one", "Потужна")));
            cards.extend(names);
        }
        Self {
            cards,
            sounds: favor_dsp::presets::OUTPUT_PRESETS.iter().map(|p| (p.id, sound_name(p.id))).collect(),
            rates: useful_rates(&m.displays()),
            light: !m.brightness().is_empty(),
            battery,
        }
    }

    pub fn of_this_computer() -> Self {
        let names = favor_config::gpu::list().iter().map(|g| (g.id(), g.name.clone())).collect();
        Self::new(&Real, names, favor_sys::power::read_battery_details().is_some())
    }

    pub fn show(&self, ui: &SettingsWindow) {
        let list = |v: Vec<String>| {
            let mut all: Vec<SharedString> = vec![tr!("Не менять", "Leave as it is", "Не змінювати").into()];
            all.extend(v.into_iter().map(SharedString::from));
            ModelRc::new(VecModel::from(all))
        };
        let ui = ui.global::<ProfilesUi>();
        ui.set_cards(list(self.cards.iter().map(|c| c.1.clone()).collect()));
        ui.set_sounds(list(self.sounds.iter().map(|c| c.1.clone()).collect()));
        ui.set_rates(list(self.rates.iter().map(|r| tr!("До {} Гц", "Up to {} Hz", "До {} Гц", r)).collect()));
        ui.set_has_light(self.light);
        ui.set_has_battery(self.battery);
    }

    pub fn to_edit(&self, p: &ScenarioProfile) -> ProfileEdit {
        let at = |i: Option<usize>| i.map(|i| i as i32 + 1).unwrap_or(-1);
        ProfileEdit {
            id: p.id.as_str().into(),
            name: p.shown_name().into(),
            builtin: p.builtin,
            dnd: p.dnd,
            theme: match p.dark_theme {
                None => 0,
                Some(true) => 1,
                Some(false) => 2,
            },
            power: p.power_profile.map_or(0, |v| at(POWER.iter().position(|x| *x == v))),
            card: if matches!(p.gpu_mode.as_str(), "" | "auto") { 0 } else { at(self.cards.iter().position(|c| c.0 == p.gpu_mode)) },
            sound: if p.eq_preset.is_empty() { 0 } else { at(self.sounds.iter().position(|c| c.0 == p.eq_preset)) },
            wallpaper: p.wallpaper.map_or(0, |v| at(WALLPAPERS.iter().position(|x| *x == v))),
            light: p.brightness_pct.is_some(),
            light_pct: f32::from(p.brightness_pct.unwrap_or(60)),
            rate: p.refresh_cap_hz.map_or(0, |v| at(self.rates.iter().position(|x| *x == v))),
            battery: p.auto_on_battery,
            game: p.auto_on_game,
            hours: !p.schedule_from.is_empty() && !p.schedule_to.is_empty(),
            from: if p.schedule_from.is_empty() { "22:00".into() } else { p.schedule_from.as_str().into() },
            to: if p.schedule_to.is_empty() { "07:00".into() } else { p.schedule_to.as_str().into() },
        }
    }

    pub fn to_profile(&self, e: &ProfileEdit, was: &ScenarioProfile) -> ScenarioProfile {
        fn pick<T: Clone>(i: i32, was: &T, none: T, get: impl Fn(usize) -> Option<T>) -> T {
            match i {
                0 => none,
                i if i > 0 => get(i as usize - 1).unwrap_or_else(|| was.clone()),
                _ => was.clone(),
            }
        }
        let time = |s: &str| favor_profiles::auto::minutes(s).map(|m| format!("{:02}:{:02}", m / 60, m % 60));
        let hours = if e.hours { time(&e.from).zip(time(&e.to)) } else { None };
        // Half-written hours change nothing yet.
        let hours = if e.hours && hours.is_none() { (was.schedule_from.clone(), was.schedule_to.clone()) } else { hours.unwrap_or_default() };
        let name = e.name.trim();
        ScenarioProfile {
            id: was.id.clone(),
            // A name that was not changed stays translatable.
            name: if name == was.shown_name() || name.is_empty() { was.name.clone() } else { name.chars().take(60).collect() },
            builtin: was.builtin,
            dnd: e.dnd,
            dark_theme: [None, Some(true), Some(false)][e.theme.clamp(0, 2) as usize],
            power_profile: pick(e.power, &was.power_profile, None, |i| POWER.get(i).map(|p| Some(*p))),
            gpu_mode: pick(e.card, &was.gpu_mode, String::new(), |i| self.cards.get(i).map(|c| c.0.clone())),
            eq_preset: pick(e.sound, &was.eq_preset, String::new(), |i| self.sounds.get(i).map(|c| c.0.to_string())),
            wallpaper: pick(e.wallpaper, &was.wallpaper, None, |i| WALLPAPERS.get(i).map(|p| Some(*p))),
            brightness_pct: e.light.then_some(e.light_pct.round().clamp(5.0, 100.0) as u8),
            refresh_cap_hz: pick(e.rate, &was.refresh_cap_hz, None, |i| self.rates.get(i).map(|p| Some(*p))),
            auto_on_battery: e.battery,
            auto_on_game: e.game,
            schedule_from: hours.0,
            schedule_to: hours.1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_config::profiles::builtin_profiles;
    use favor_profiles::machine::fake::Fake;

    #[test]
    fn opening_the_page_changes_nothing() {
        for m in [Fake::laptop(), Fake::desktop()] {
            let l = Lists::new(&m, vec![], true);
            for mut p in builtin_profiles() {
                p.wallpaper = Some(LiveWallpaper::Dunes);
                assert_eq!(l.to_profile(&l.to_edit(&p), &p), p, "also what this computer cannot show");
            }
        }
    }

    #[test]
    fn hours_are_checked_and_written_the_same_way() {
        let l = Lists::new(&Fake::laptop(), vec![], true);
        let p = builtin_profiles().remove(2);
        let mut e = l.to_edit(&p);
        e.from = "9:05".into();
        assert_eq!(l.to_profile(&e, &p).schedule_from, "09:05");
        e.from = "9".into();
        assert_eq!(l.to_profile(&e, &p).schedule_from, "22:30");
        e.hours = false;
        assert_eq!(l.to_profile(&e, &p).schedule_from, "");
    }

    #[test]
    fn only_limits_that_do_something_are_offered() {
        assert_eq!(useful_rates(&Fake::laptop().displays()), [60]);
        assert!(useful_rates(&[]).is_empty());
    }
}
