//! Settings, lists and passwords carried between a person's own devices.
//!
//! They travel as one file encrypted with a password of its own: on a stick, or sent through the
//! Device Link that connects the devices anyway. Nothing goes to any server. Only what makes sense
//! on another device is taken along, and only that is accepted from a file.

pub mod link;
pub mod person;

use base64::Engine;
use favor_config::{tr, Settings};
use favor_vault::{sealed, store, VaultError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const MARK: &[u8; 8] = b"FAVSYNC1";
pub const EXTENSION: &str = "favorsync";
pub const MAX_FILE: u64 = 128 << 20;
/// How many states from before a change are kept.
const KEPT: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Look,
    Desktop,
    Input,
    Notices,
    Modes,
    Passwords,
}

impl Group {
    pub const ALL: [Self; 6] = [Self::Look, Self::Desktop, Self::Input, Self::Notices, Self::Modes, Self::Passwords];

    /// The sections of the settings and what in them stays at home: sizes of this screen, files of
    /// this disk, what was only seen or asked once.
    fn sections(self) -> &'static [(&'static str, &'static [&'static str])] {
        match self {
            Self::Look => &[("appearance", &["wallpaper_image", "scale_percent", "effects_auto_off", "wallpaper_audio_default_applied"]), ("icons", &[])],
            Self::Desktop => &[
                ("dock", &["seeded"]),
                ("panel", &[]),
                ("desktop", &["tablet_mode", "tablet_auto", "gesture_hint", "gestures_shown", "greeting", "icon_prefs_saved"]),
                ("apps", &["seen"]),
            ],
            Self::Input => &[("pointer", &["dwt_default_applied"]), ("keyboard", &[])],
            Self::Notices => &[("notifications", &["do_not_disturb"]), ("accessibility", &["screen_keyboard", "magnifier"])],
            Self::Modes => &[("profiles", &["active_id"])],
            Self::Passwords => &[],
        }
    }
}

/// What is inside the file.
#[derive(Clone, Serialize, Deserialize)]
pub struct Payload {
    pub version: u32,
    pub created: u64,
    pub device: String,
    /// The chosen sections as TOML.
    #[serde(default)]
    pub settings: String,
    /// The vault as it is on the disk, still locked with its own password.
    #[serde(default)]
    pub vault: String,
}

const VERSION: u32 = 1;

impl Payload {
    pub fn collect(settings: &Settings, groups: &[Group], vault: Option<&[u8]>, device: &str, created: u64) -> Result<Self, String> {
        let all = table(settings).ok_or_else(broken)?;
        let mut out = toml::Table::new();
        for (section, stays) in groups.iter().flat_map(|g| g.sections()) {
            if let Some(toml::Value::Table(t)) = all.get(*section) {
                let t = t.iter().filter(|(k, _)| !stays.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
                out.insert((*section).to_string(), toml::Value::Table(t));
            }
        }
        Ok(Self {
            version: VERSION,
            created,
            device: device.to_string(),
            settings: toml::to_string(&out).map_err(|e| e.to_string())?,
            vault: vault.map(|v| base64::engine::general_purpose::STANDARD.encode(v)).unwrap_or_default(),
        })
    }

    /// What can be taken from this file.
    pub fn groups(&self) -> Vec<Group> {
        let t: toml::Table = self.settings.parse().unwrap_or_default();
        Group::ALL
            .into_iter()
            .filter(|g| match g {
                Group::Passwords => !self.vault.is_empty(),
                g => g.sections().iter().any(|(s, _)| t.get(*s).and_then(toml::Value::as_table).is_some_and(|t| !t.is_empty())),
            })
            .collect()
    }

    pub fn vault_bytes(&self) -> Option<Vec<u8>> {
        base64::engine::general_purpose::STANDARD.decode(&self.vault).ok().filter(|v| !v.is_empty())
    }

    /// The settings here with the chosen groups of the file put over them. A value this version
    /// does not know is left out; nothing outside the groups is touched, whatever the file says.
    pub fn apply(&self, here: &Settings, groups: &[Group]) -> Result<Settings, String> {
        let from: toml::Table = self.settings.parse().map_err(|_| broken())?;
        let mut to = table(here).ok_or_else(broken)?;
        for (section, stays) in groups.iter().flat_map(|g| g.sections()) {
            let Some(toml::Value::Table(new)) = from.get(*section) else { continue };
            for (k, v) in new.iter().filter(|(k, _)| !stays.contains(&k.as_str())) {
                let mut with = to.clone();
                if let Some(toml::Value::Table(t)) = with.get_mut(*section) {
                    t.insert(k.clone(), v.clone());
                }
                if toml::Value::Table(with.clone()).try_into::<Settings>().is_ok() {
                    to = with;
                }
            }
        }
        let mut s: Settings = toml::Value::Table(to).try_into().map_err(|_| broken())?;
        // Saving writes only what differs from what was loaded.
        s.save_base = here.save_base.clone();
        Ok(s)
    }

    pub fn seal(&self, password: &str) -> Result<Vec<u8>, String> {
        let plain = Zeroizing::new(serde_json::to_vec(self).map_err(|e| e.to_string())?);
        sealed::seal(MARK, password, &plain).map_err(|e| words(&e))
    }

    pub fn open(blob: &[u8], password: &str) -> Result<Self, String> {
        let plain = sealed::open(MARK, password, blob).map_err(|e| words(&e))?;
        let p: Self = serde_json::from_slice(&plain).map_err(|_| words(&VaultError::Newer))?;
        if p.version != VERSION {
            return Err(words(&VaultError::Newer));
        }
        Ok(p)
    }
}

fn table(s: &Settings) -> Option<toml::Table> {
    match toml::Value::try_from(s) {
        Ok(toml::Value::Table(t)) => Some(t),
        _ => None,
    }
}

fn broken() -> String {
    tr!("Настройки прочитать не удалось.", "The settings could not be read.", "Налаштування прочитати не вдалося.")
}

/// The vault speaks of passwords; here it is a file with settings.
fn words(e: &VaultError) -> String {
    match e {
        VaultError::Damaged => tr!("Это не файл с настройками, или он повреждён.", "This is not a file with settings, or it is damaged.", "Це не файл із налаштуваннями, або він пошкоджений."),
        VaultError::Newer => tr!("Файл сделан более новой версией. Обновите систему.", "The file was made by a newer version. Update the system.", "Файл зроблено новішою версією. Оновіть систему."),
        e => e.message(),
    }
}

/// Reads a file somebody chose, without a password.
pub fn read(path: &Path) -> Result<Vec<u8>, String> {
    let b = store::read_limited(path, MAX_FILE).map_err(|e| words(&e))?;
    sealed::is_sealed(MARK, &b).map_err(|e| words(&e))?;
    Ok(b.to_vec())
}

/// `FavorOS laptop 2026-12-23.favorsync`
pub fn file_name(device: &str, day: &str) -> String {
    let device: String = device.chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).take(40).collect();
    format!("FavorOS {} {day}.{EXTENSION}", device.trim()).replace("  ", " ")
}

/// Writes a new file into `dir`, with a number in its name when there is one already.
pub fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, EXTENSION));
    for n in 1..1000 {
        let p = dir.join(if n == 1 { name.to_string() } else { format!("{stem} ({n}).{ext}") });
        match store::write_new_private(&p, bytes) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(VaultError::Io(e).message()),
        }
    }
    Err(VaultError::Exists.message())
}

/// Copies of the settings from before each change.
pub struct Before {
    dir: PathBuf,
}

impl Before {
    pub fn new(data_dir: &Path) -> Self {
        Self { dir: data_dir.join("favor-sync").join("before") }
    }

    fn all(&self) -> Vec<(u64, PathBuf)> {
        let mut v: Vec<(u64, PathBuf)> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some((e.file_name().to_str()?.strip_suffix(".toml")?.parse().ok()?, e.path())))
            .collect();
        v.sort();
        v
    }

    pub fn keep(&self, s: &Settings, now: u64) -> Result<(), String> {
        store::private_dir(&self.dir).map_err(|e| VaultError::Io(e).message())?;
        let all = self.all();
        let at = all.last().map_or(now, |(t, _)| now.max(t + 1));
        store::write_new_private(&self.dir.join(format!("{at}.toml")), s.to_toml().as_bytes()).map_err(|e| VaultError::Io(e).message())?;
        for (_, p) in all.iter().rev().skip(KEPT - 1) {
            let _ = std::fs::remove_file(p);
        }
        Ok(())
    }

    /// When the last change was made here.
    pub fn last(&self) -> Option<u64> {
        self.all().last().map(|(t, _)| *t)
    }

    /// The settings with everything this program can change put back; [`Self::done`] afterwards.
    pub fn undo(&self, here: &Settings) -> Result<Settings, String> {
        let (_, p) = self.all().pop().ok_or_else(broken)?;
        let text = store::read_limited(&p, 4 << 20).map_err(|e| words(&e))?;
        let settings = String::from_utf8(text.to_vec()).map_err(|_| broken())?;
        Payload { version: VERSION, created: 0, device: String::new(), settings, vault: String::new() }.apply(here, &Group::ALL)
    }

    pub fn done(&self) {
        if let Some((_, p)) = self.all().pop() {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn other() -> Settings {
        let mut s = Settings::default();
        s.appearance.dark = !s.appearance.dark;
        s.appearance.scale_percent = 175;
        s.appearance.wallpaper_image = "/home/x/beach.jpg".into();
        s.dock.pinned = vec!["firefox".into(), "a \"b\"\n".into()];
        s.keyboard.repeat_rate = 55;
        s.session.user_name = "Somebody".into();
        s.privacy.camera_kill_switch = true;
        s
    }

    #[test]
    fn what_belongs_to_one_device_stays_there() {
        let p = Payload::collect(&other(), &[Group::Look, Group::Desktop], None, "laptop", 5).unwrap();
        assert!(!p.settings.contains("Somebody") && !p.settings.contains("beach") && !p.settings.contains("repeat_rate"));
        assert_eq!(p.groups(), [Group::Look, Group::Desktop]);
        let here = Settings::default();
        let s = p.apply(&here, &[Group::Look, Group::Desktop]).unwrap();
        assert_eq!(s.appearance.dark, other().appearance.dark);
        assert_eq!(s.dock.pinned, other().dock.pinned);
        assert_eq!(s.appearance.scale_percent, here.appearance.scale_percent);
        assert_eq!(s.keyboard, here.keyboard);
        // Only what was chosen.
        assert_eq!(p.apply(&here, &[Group::Desktop]).unwrap().appearance, here.appearance);
    }

    #[test]
    fn a_file_cannot_reach_other_settings() {
        let here = Settings::default();
        let mut p = Payload::collect(&here, &[], None, "x", 0).unwrap();
        p.settings = "[privacy]\nmic_kill_switch = true\n[session]\nauto_login = true\n[appearance]\ndark = \"yes\"\nblur = false\nunknown = 3\nwallpaper_image = \"/etc/shadow\"\n".into();
        let s = p.apply(&here, &Group::ALL).unwrap();
        assert_eq!((&s.privacy, &s.session), (&here.privacy, &here.session));
        assert_eq!(s.appearance.dark, here.appearance.dark);
        assert_eq!(s.appearance.wallpaper_image, here.appearance.wallpaper_image);
        assert!(!s.appearance.blur);
        p.settings = "not toml [".into();
        assert!(p.apply(&here, &Group::ALL).is_err());
    }

    #[test]
    fn sealed_and_opened() {
        let p = Payload::collect(&other(), &Group::ALL, Some(b"a locked vault"), "laptop", 5).unwrap();
        let b = p.seal("tram lemon").unwrap();
        assert!(!String::from_utf8_lossy(&b).contains("laptop"));
        assert!(Payload::open(&b, "other").is_err());
        let q = Payload::open(&b, "tram lemon").unwrap();
        assert_eq!((q.device.as_str(), q.groups().len()), ("laptop", 6));
        assert_eq!(q.vault_bytes().unwrap(), b"a locked vault");
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("x"), "hello").unwrap();
        assert!(read(&d.path().join("x")).is_err());
    }

    #[test]
    fn no_file_is_written_over() {
        let d = tempfile::tempdir().unwrap();
        let name = file_name("Work/../ПК \"1\"", "2026-12-23");
        assert_eq!(name, "FavorOS WorkПК 1 2026-12-23.favorsync");
        let a = write_new(d.path(), &name, b"1").unwrap();
        let b = write_new(d.path(), &name, b"2").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), b"1");
        assert_eq!(std::fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn the_state_before_comes_back() {
        let d = tempfile::tempdir().unwrap();
        let before = Before::new(d.path());
        assert!(before.last().is_none() && before.undo(&Settings::default()).is_err());
        let here = other();
        for _ in 0..8 {
            before.keep(&here, 100).unwrap();
        }
        assert_eq!(before.all().len(), KEPT);
        let mut changed = here.clone();
        changed.appearance.dark = !changed.appearance.dark;
        changed.dock.pinned.clear();
        changed.session.user_name = "New name".into();
        let s = before.undo(&changed).unwrap();
        assert_eq!((s.appearance.dark, &s.dock.pinned), (here.appearance.dark, &here.dock.pinned));
        assert_eq!(s.session.user_name, "New name");
        before.done();
        assert_eq!(before.all().len(), KEPT - 1);
    }

    #[test]
    fn only_what_changed_is_saved() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("system")).unwrap();
        std::fs::write(d.path().join("system/favor.toml"), "[audio]\n[keyboard]\nrepeat_rate = 31\n").unwrap();
        std::env::set_var("FAVOR_SESSION_USER", "nobody-here");
        let here = Settings::load(d.path());
        let p = Payload::collect(&other(), &[Group::Look], None, "x", 0).unwrap();
        p.apply(&here, &[Group::Look]).unwrap().save(d.path()).unwrap();
        let back = Settings::load(d.path());
        assert_eq!(back.keyboard.repeat_rate, 31);
        assert_eq!(back.appearance.dark, other().appearance.dark);
    }
}
