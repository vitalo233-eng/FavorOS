//! Profiles ("Work", "Gaming", "Night", "Battery" and the person's own): what a profile lists is
//! changed when it is turned on and put back when it is turned off.
//!
//! For every switch the value before and the value set are remembered. Turning the profile off
//! restores only what still has the value the profile gave it: what the person changed meanwhile
//! stays as they left it.

pub mod auto;
pub mod comp;
pub mod machine;

use favor_config::profiles::ScenarioProfile;
use favor_config::{tr, LiveWallpaper, PowerProfile, Settings};
use machine::{Display, Machine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// One switch a profile moved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Moved {
    /// `theme`, `wallpaper`, `gpu`, `sound:<device>`, `dnd`, `power`, `brightness:<display>`,
    /// `refresh:<display>`.
    pub key: String,
    pub before: Value,
    pub applied: Value,
}

/// What the profile that is on has changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub id: String,
    /// Turned on by itself (battery, game, hours), so it also goes off by itself.
    pub auto: bool,
    pub moved: Vec<Moved>,
}

/// Beside the person's settings: each person has their own.
pub fn state_path(root: &Path) -> PathBuf {
    let settings = favor_config::user_settings_path(root).unwrap_or_else(|| favor_config::settings_path(root));
    let who = settings.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "favor".into());
    settings.with_file_name(format!("{who}-profile.json"))
}

pub fn load_state(root: &Path) -> State {
    std::fs::read(state_path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_state(root: &Path, st: &State) -> std::io::Result<()> {
    let path = state_path(root);
    if st.moved.is_empty() && st.id.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(&serde_json::to_vec_pretty(st)?)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, &path).inspect_err(|_| drop(std::fs::remove_file(&tmp)))
}

/// Two copies (the window, quick settings, the watcher) do not switch at the same time.
fn lock(root: &Path) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let path = state_path(root).with_extension("lock");
    std::fs::create_dir_all(path.parent()?).ok()?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(path).ok()?;
    // SAFETY: flock on a descriptor this function owns.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0).then_some(f)
}

/// Why a switch could not be moved.
enum Trouble {
    /// The display or card is not here: nothing to do and nothing to tell.
    Gone,
    Failed(String),
}

type Got<T> = Result<T, Trouble>;

struct Switches<'a> {
    settings: Settings,
    root: &'a Path,
    m: &'a dyn Machine,
    /// Asked once: a display answers slowly.
    displays: Option<Vec<Display>>,
    lights: Option<Vec<(String, i32)>>,
    settings_moved: bool,
}

fn wallpaper_name(w: LiveWallpaper) -> Value {
    serde_json::to_value(w).unwrap_or_default()
}

pub fn power_key(p: PowerProfile) -> &'static str {
    match p {
        PowerProfile::PowerSaver => "saver",
        PowerProfile::Balanced => "balanced",
        PowerProfile::Performance => "performance",
    }
}

/// Preset id, also for the names older settings used.
fn preset_id(name: &str) -> Option<&'static str> {
    let low = name.trim().to_lowercase();
    let low = match low.as_str() {
        "gaming" => "games",
        "soft" => "night",
        o => o,
    };
    favor_dsp::presets::OUTPUT_PRESETS.iter().map(|p| p.id).find(|id| *id == low)
}

impl<'a> Switches<'a> {
    fn new(root: &'a Path, m: &'a dyn Machine) -> Self {
        Self { settings: Settings::load(root), root, m, displays: None, lights: None, settings_moved: false }
    }

    fn displays(&mut self) -> &[Display] {
        let m = self.m;
        self.displays.get_or_insert_with(|| m.displays())
    }

    fn lights(&mut self) -> &[(String, i32)] {
        let m = self.m;
        self.lights.get_or_insert_with(|| m.brightness())
    }

    fn sound_key(&self) -> String {
        let fx = &self.settings.audio.fx;
        format!("sound:{}", if fx.per_device { self.m.sound_device() } else { String::new() })
    }

    /// What the profile asks for on this computer: a card, a display or a power mode that is not
    /// here is left out.
    fn wanted(&mut self, p: &ScenarioProfile) -> Vec<(String, Value)> {
        let mut v = Vec::new();
        if let Some(dark) = p.dark_theme {
            v.push(("theme".into(), json!({ "dark": dark, "auto": false })));
        }
        if let Some(w) = p.wallpaper {
            v.push(("wallpaper".into(), json!({ "live": wallpaper_name(w), "image": "" })));
        }
        let cards = self.m.cards();
        let card = match p.gpu_mode.as_str() {
            "" | "auto" => None,
            // With one card there is nothing to choose.
            _ if cards.len() < 2 => None,
            "integrated" => cards.iter().find(|c| !c.1),
            "discrete" => cards.iter().find(|c| c.1),
            id => cards.iter().find(|c| c.0 == id),
        };
        if let Some((id, _)) = card {
            v.push(("gpu".into(), json!(id)));
        }
        if let Some((id, values)) = preset_id(&p.eq_preset).and_then(|id| Some((id, favor_dsp::presets::output_preset(id)?))) {
            let map = favor_sound::engine::to_map(favor_sound::engine::Chain::Output, &values);
            v.push((self.sound_key(), json!({ "enabled": true, "preset": id, "values": map })));
        }
        if p.dnd {
            v.push(("dnd".into(), json!(true)));
        }
        if let Some(pp) = p.power_profile {
            let key = power_key(pp);
            if self.m.power().is_none_or(|(_, all)| all.iter().any(|m| m == key)) {
                v.push(("power".into(), json!(key)));
            }
        }
        if let Some(pct) = p.brightness_pct {
            for (name, _) in self.lights() {
                v.push((format!("brightness:{name}"), json!(pct.clamp(5, 100))));
            }
        }
        if let Some(cap) = p.refresh_cap_hz {
            for d in self.displays() {
                if let Some(mhz) = d.slower(cap) {
                    v.push((format!("refresh:{}", d.name), json!([d.mode.0, d.mode.1, mhz])));
                }
            }
        }
        v
    }

    fn get(&mut self, key: &str) -> Got<Value> {
        let (kind, of) = key.split_once(':').unwrap_or((key, ""));
        let s = &self.settings;
        Ok(match kind {
            "theme" => json!({ "dark": s.appearance.dark, "auto": s.appearance.auto_theme }),
            "wallpaper" => json!({ "live": wallpaper_name(s.appearance.wallpaper), "image": s.appearance.wallpaper_image }),
            "gpu" => json!(s.graphics.default_gpu),
            "sound" => {
                let o = s.audio.fx.output_for(of);
                json!({ "enabled": o.enabled, "preset": o.preset, "values": o.values })
            }
            "dnd" => json!(self.m.dnd().map_err(Trouble::Failed)?),
            "power" => json!(self.m.power().ok_or(Trouble::Gone)?.0),
            "brightness" => json!(self.lights().iter().find(|l| l.0 == of).ok_or(Trouble::Gone)?.1),
            "refresh" => {
                let m = self.displays().iter().find(|d| d.name == of).ok_or(Trouble::Gone)?.mode;
                json!([m.0, m.1, m.2])
            }
            _ => return Err(Trouble::Gone),
        })
    }

    fn set(&mut self, key: &str, v: &Value) -> Got<()> {
        let (kind, of) = key.split_once(':').unwrap_or((key, ""));
        let flag = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match kind {
            "theme" => {
                self.settings.appearance.dark = flag(v, "dark");
                self.settings.appearance.auto_theme = flag(v, "auto");
            }
            "wallpaper" => {
                if let Ok(w) = serde_json::from_value(v["live"].clone()) {
                    self.settings.appearance.wallpaper = w;
                }
                self.settings.appearance.wallpaper_image = text(v, "image");
            }
            "gpu" => self.settings.graphics.default_gpu = v.as_str().unwrap_or("").to_string(),
            "sound" => {
                let o = self.settings.audio.fx.output_for_mut(of);
                o.enabled = flag(v, "enabled");
                o.preset = text(v, "preset");
                o.values = serde_json::from_value(v["values"].clone()).unwrap_or_default();
            }
            "dnd" => return self.m.set_dnd(v.as_bool().unwrap_or(false)).map_err(Trouble::Failed),
            "power" => return self.m.set_power(v.as_str().unwrap_or("balanced")).map_err(Trouble::Failed),
            "brightness" => {
                let i = self.lights().iter().position(|l| l.0 == of).ok_or(Trouble::Gone)?;
                return self.m.set_brightness(i, v.as_i64().unwrap_or(100) as i32).map_err(Trouble::Failed);
            }
            "refresh" => {
                let n: Vec<u32> = serde_json::from_value(v.clone()).unwrap_or_default();
                let [w, h, mhz] = n[..] else { return Err(Trouble::Gone) };
                return self.m.set_mode(of, w, h, mhz).map_err(Trouble::Failed);
            }
            _ => return Err(Trouble::Gone),
        }
        self.settings_moved = true;
        Ok(())
    }

    fn save(&mut self) -> std::io::Result<()> {
        self.settings.save(self.root)
    }
}

fn is_setting(key: &str) -> bool {
    matches!(key.split(':').next(), Some("theme" | "wallpaper" | "gpu" | "sound"))
}

/// A display rounds its brightness, and the desktop its refresh rate.
fn same(key: &str, a: &Value, b: &Value) -> bool {
    if key.starts_with("brightness:") {
        return matches!((a.as_i64(), b.as_i64()), (Some(a), Some(b)) if (a - b).abs() <= 3);
    }
    a == b
}

fn title(key: &str) -> String {
    match key.split(':').next().unwrap_or("") {
        "theme" => tr!("Тема", "Theme", "Тема"),
        "wallpaper" => tr!("Обои", "Wallpaper", "Шпалери"),
        "gpu" => tr!("Видеокарта", "Graphics card", "Відеокарта"),
        "sound" => tr!("Звук", "Sound", "Звук"),
        "dnd" => tr!("Не беспокоить", "Do not disturb", "Не турбувати"),
        "power" => tr!("Питание", "Power", "Живлення"),
        "brightness" => tr!("Яркость", "Brightness", "Яскравість"),
        _ => tr!("Частота экрана", "Refresh rate", "Частота екрана"),
    }
}

/// Turns the profile on (`Some`) or the current one off (`None`). `Ok` carries what did not work;
/// the rest is done.
fn switch(root: &Path, m: &dyn Machine, to: Option<&str>, auto: bool) -> Result<Vec<String>, String> {
    let _lock = lock(root);
    let old = load_state(root);
    let mut sw = Switches::new(root, m);
    let profile = match to {
        Some(id) => Some(
            sw.settings
                .profiles
                .items
                .iter()
                .find(|p| p.id == id)
                .cloned()
                .ok_or_else(|| tr!("Профиля «{}» нет.", "There is no profile “{}”.", "Профілю «{}» немає.", id))?,
        ),
        None => None,
    };
    let wanted = profile.as_ref().map(|p| sw.wanted(p)).unwrap_or_default();
    let id = profile.map(|p| p.id).unwrap_or_default();

    struct Plan {
        key: String,
        base: Value,
        target: Option<Value>,
        now: Value,
    }
    let mut problems = Vec::new();
    let mut plan = Vec::new();
    let mut kept = Vec::new();
    let mut keys: Vec<String> = old.moved.iter().map(|m| m.key.clone()).collect();
    keys.extend(wanted.iter().map(|w| w.0.clone()));
    keys.sort();
    keys.dedup();
    for key in keys {
        let was = old.moved.iter().find(|m| m.key == key);
        let now = match sw.get(&key) {
            Ok(v) => v,
            Err(Trouble::Gone) => continue,
            Err(Trouble::Failed(e)) => {
                problems.push(format!("{}: {e}", title(&key)));
                kept.extend(was.cloned());
                continue;
            }
        };
        // Changed since the profile set it: that is the person's own choice now.
        let base = was.filter(|w| same(&key, &w.applied, &now)).map(|w| w.before.clone()).unwrap_or_else(|| now.clone());
        let target = wanted.iter().find(|w| w.0 == key).map(|w| w.1.clone());
        plan.push(Plan { key, base, target, now });
    }
    // Written first: after a power cut in the middle the old values are still known.
    let mut state = State { id: id.clone(), auto, moved: kept };
    let done = state.moved.len();
    state.moved.extend(plan.iter().map(|p| Moved { key: p.key.clone(), before: p.base.clone(), applied: p.target.clone().unwrap_or_else(|| p.base.clone()) }));
    save_state(root, &state).map_err(|e| tr!("Профиль не переключён: {}", "The profile was not switched: {}", "Профіль не перемкнуто: {}", e))?;

    sw.settings.profiles.active_id = id;
    let mut failed = Vec::new();
    // Settings first and in one writing, the devices after them.
    for settings in [true, false] {
        for p in plan.iter().filter(|p| is_setting(&p.key) == settings) {
            let target = p.target.as_ref().unwrap_or(&p.base);
            if same(&p.key, target, &p.now) {
                continue;
            }
            if let Err(Trouble::Failed(e)) = sw.set(&p.key, target) {
                problems.push(format!("{}: {e}", title(&p.key)));
                failed.push(p.key.clone());
            }
        }
        if settings {
            if let Err(e) = sw.save() {
                let _ = save_state(root, &old);
                return Err(tr!("Профиль не переключён: {}", "The profile was not switched: {}", "Профіль не перемкнуто: {}", e));
            }
        }
    }
    // Only what the new profile holds is remembered; a switch that did not go back is kept, to be
    // put back the next time.
    let mut i = 0;
    let mut n = 0;
    state.moved.retain(|_| {
        n += 1;
        if n <= done {
            return true;
        }
        let p = &plan[i];
        i += 1;
        match (failed.contains(&p.key), p.target.is_some()) {
            (false, listed) => listed,
            (true, _) => old.moved.iter().any(|m| m.key == p.key),
        }
    });
    for m in state.moved.iter_mut().filter(|m| failed.contains(&m.key)) {
        if let Some(was) = old.moved.iter().find(|w| w.key == m.key) {
            *m = was.clone();
        }
    }
    save_state(root, &state).map_err(|e| e.to_string())?;
    Ok(problems)
}

pub fn apply(root: &Path, m: &dyn Machine, id: &str, auto: bool) -> Result<Vec<String>, String> {
    switch(root, m, Some(id), auto)
}

pub fn revert(root: &Path, m: &dyn Machine) -> Result<Vec<String>, String> {
    switch(root, m, None, false)
}

/// What the profile will do on this computer, in short words for its card.
pub fn summary(p: &ScenarioProfile, m: &dyn Machine) -> Vec<String> {
    let mut v = Vec::new();
    if p.dnd {
        v.push(title("dnd"));
    }
    match p.dark_theme {
        Some(true) => v.push(tr!("Тёмная тема", "Dark theme", "Темна тема")),
        Some(false) => v.push(tr!("Светлая тема", "Light theme", "Світла тема")),
        None => {}
    }
    match p.power_profile {
        Some(PowerProfile::PowerSaver) => v.push(tr!("Экономия энергии", "Power saving", "Заощадження енергії")),
        Some(PowerProfile::Balanced) => v.push(tr!("Обычная мощность", "Balanced power", "Звичайна потужність")),
        Some(PowerProfile::Performance) => v.push(tr!("Полная мощность", "Full power", "Повна потужність")),
        None => {}
    }
    if m.cards().len() > 1 {
        match p.gpu_mode.as_str() {
            "" | "auto" => {}
            "integrated" => v.push(tr!("Встроенная видеокарта", "Built-in graphics", "Вбудована відеокарта")),
            "discrete" => v.push(tr!("Мощная видеокарта", "Powerful graphics", "Потужна відеокарта")),
            _ => v.push(title("gpu")),
        }
    }
    if let Some(b) = p.brightness_pct {
        v.push(tr!("Яркость {}%", "Brightness {}%", "Яскравість {}%", b));
    }
    if let Some(r) = p.refresh_cap_hz {
        v.push(tr!("До {} Гц", "Up to {} Hz", "До {} Гц", r));
    }
    if preset_id(&p.eq_preset).is_some() {
        v.push(tr!("Свой звук", "Its own sound", "Свій звук"));
    }
    if p.wallpaper.is_some() {
        v.push(tr!("Свои обои", "Its own wallpaper", "Свої шпалери"));
    }
    v
}

/// When the profile turns on by itself, for the second line of its card.
pub fn when(p: &ScenarioProfile) -> Vec<String> {
    let mut v = Vec::new();
    if p.auto_on_battery {
        v.push(tr!("от батареи", "on battery", "від батареї"));
    }
    if p.auto_on_game {
        v.push(tr!("в игре", "in a game", "у грі"));
    }
    if auto::minutes(&p.schedule_from).is_some() && auto::minutes(&p.schedule_to).is_some() {
        v.push(format!("{}–{}", p.schedule_from, p.schedule_to));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use machine::fake::Fake;

    fn root() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.appearance.dark = false;
        s.appearance.auto_theme = true;
        s.graphics.default_gpu = String::new();
        s.save(d.path()).unwrap();
        d
    }

    #[test]
    fn on_and_off_returns_to_what_was() {
        let d = root();
        let before = Settings::load(d.path());
        let m = Fake::laptop();
        let start = m.snapshot();
        assert!(apply(d.path(), &m, "night", false).unwrap().is_empty());
        let s = Settings::load(d.path());
        assert!(s.appearance.dark && !s.appearance.auto_theme, "the sun must not undo the profile");
        assert!(s.audio.fx.output.enabled && !s.audio.fx.output.values.is_empty(), "a preset is its values, not only its name");
        assert_eq!(s.profiles.active_id, "night");
        assert!(m.dnd().unwrap());
        assert_eq!(m.brightness()[0].1, 35);
        assert_eq!(m.power().unwrap().0, "balanced", "not listed, not touched");
        assert!(revert(d.path(), &m).unwrap().is_empty());
        let s = Settings::load(d.path());
        assert_eq!(s.appearance, before.appearance);
        assert_eq!(s.audio.fx, before.audio.fx);
        assert_eq!(m.snapshot(), start);
        assert!(!state_path(d.path()).exists());
    }

    #[test]
    fn what_the_person_changed_meanwhile_stays() {
        let d = root();
        let m = Fake::laptop();
        apply(d.path(), &m, "night", false).unwrap();
        m.set_brightness(0, 80).unwrap();
        m.set_dnd(false).unwrap();
        let mut s = Settings::load(d.path());
        s.appearance.accent = favor_config::Accent::Violet;
        s.save(d.path()).unwrap();
        revert(d.path(), &m).unwrap();
        assert_eq!(m.brightness()[0].1, 80);
        assert!(!m.dnd().unwrap());
        let s = Settings::load(d.path());
        assert_eq!(s.appearance.accent, favor_config::Accent::Violet);
        assert!(!s.appearance.dark);
    }

    #[test]
    fn from_one_profile_to_another_and_back_to_the_start() {
        let d = root();
        let m = Fake::laptop();
        let start = m.snapshot();
        apply(d.path(), &m, "night", false).unwrap();
        apply(d.path(), &m, "battery", false).unwrap();
        let s = Settings::load(d.path());
        assert!(!s.appearance.dark, "the battery profile says nothing about the theme");
        assert!(!m.dnd().unwrap());
        assert_eq!(m.brightness()[0].1, 45);
        assert_eq!(m.displays()[0].mode.2, 60_000);
        assert_eq!(s.graphics.default_gpu, "8086:0001");
        // The same profile twice does not forget the start.
        apply(d.path(), &m, "battery", false).unwrap();
        revert(d.path(), &m).unwrap();
        assert_eq!(m.snapshot(), start);
        assert_eq!(Settings::load(d.path()).graphics.default_gpu, "");
    }

    #[test]
    fn a_failure_is_told_and_the_rest_is_done() {
        let d = root();
        let m = Fake { no_notifications: true, ..Fake::laptop() };
        let p = apply(d.path(), &m, "gaming", false).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(m.power().unwrap().0, "performance");
        revert(d.path(), &m).unwrap();
        assert_eq!(m.power().unwrap().0, "balanced");
        assert!(apply(d.path(), &m, "nothing", false).is_err());
    }

    #[test]
    fn missing_hardware_is_not_an_error() {
        let d = root();
        let m = Fake::desktop();
        assert!(apply(d.path(), &m, "battery", false).unwrap().is_empty());
        let st = load_state(d.path());
        assert!(st.moved.iter().all(|k| k.key == "power"), "{st:?}");
        assert_eq!(Settings::load(d.path()).graphics.default_gpu, "");
        assert!(!summary(&favor_config::profiles::builtin_profiles()[3], &m).iter().any(|s| s.contains("graph")));
    }

    #[test]
    fn a_display_taken_away_does_not_stop_the_return() {
        let d = root();
        let m = Fake::laptop();
        apply(d.path(), &m, "battery", false).unwrap();
        m.unplug_display();
        assert!(revert(d.path(), &m).unwrap().is_empty());
        assert_eq!(m.power().unwrap().0, "balanced");
    }

    #[test]
    fn old_preset_names_are_known() {
        assert_eq!(preset_id("Gaming"), Some("games"));
        assert_eq!(preset_id("Soft"), Some("night"));
        assert_eq!(preset_id("nonsense"), None);
    }
}
