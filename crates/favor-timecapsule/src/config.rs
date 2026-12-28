//! What is copied, where to and how often; in the person's own settings folder.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The disk or folder chosen for the copies; without one they are kept in the home folder.
    #[serde(with = "crate::names::one")]
    pub place: Option<PathBuf>,
    /// The capsule used there, to notice another disk in its place.
    pub capsule: String,
    #[serde(with = "crate::names::many")]
    pub folders: Vec<PathBuf>,
    /// Settings of programs and the encrypted vault of passwords.
    pub programs: bool,
    /// Hours between copies made by themselves; 0: only by hand.
    pub every_hours: u32,
    /// How many of those are kept.
    pub keep: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self { place: None, capsule: String::new(), folders: Vec::new(), programs: true, every_hours: 0, keep: 30 }
    }
}

pub fn path(home: &Path) -> PathBuf {
    let dir = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()).map(PathBuf::from).filter(|d| d.starts_with(home)).unwrap_or_else(|| home.join(".config"));
    dir.join("favor-timecapsule").join("settings.toml")
}

impl Config {
    /// The settings, or for the first time the usual folders that exist.
    pub fn load(home: &Path) -> Self {
        match std::fs::read_to_string(path(home)) {
            Ok(t) => toml::from_str(&t).unwrap_or_else(|_| Self::first(home)),
            Err(_) => Self::first(home),
        }
    }

    fn first(home: &Path) -> Self {
        let folders = ["Desktop", "Documents", "Pictures"].iter().map(|d| home.join(d)).filter(|p| p.is_dir()).collect();
        Self { folders, ..Default::default() }
    }

    pub fn save(&self, home: &Path) -> std::io::Result<()> {
        let p = path(home);
        if let Some(d) = p.parent() {
            crate::private_dir(d)?;
        }
        crate::write_atomic(&p, &[toml::to_string(self).map_err(std::io::Error::other)?.as_bytes()])
    }

    /// Where the copies are when no other place is chosen.
    pub fn home_store(home: &Path) -> PathBuf {
        home.join(".local/share/favor-timecapsule")
    }

    pub fn open(&self, home: &Path) -> Result<crate::Capsule, crate::Error> {
        // Only a disk can be missing; in the home folder a new one may be made.
        let known = Some(self.capsule.as_str()).filter(|c| !c.is_empty() && self.place.is_some());
        crate::Capsule::open(self.place.as_deref(), &Self::home_store(home), known)
    }

    /// Everything to copy, without folders inside others of the list.
    pub fn roots(&self, home: &Path) -> Vec<PathBuf> {
        let mut all = self.folders.clone();
        if self.programs {
            all.extend([home.join(".config"), home.join(".local/share/favor-vault")]);
        }
        all.retain(|p| p.is_dir());
        all.sort();
        all.dedup();
        let whole = all.clone();
        all.retain(|p| !whole.iter().any(|o| o != p && p.starts_with(o)));
        all
    }
}

/// Copies by themselves run from the list of programs started with the desktop, where the person
/// can see and stop them.
pub fn autostart_path(home: &Path) -> PathBuf {
    home.join(".config/autostart/favor-timecapsule.desktop")
}

/// Whether they are started: the person may have switched the line off in the list.
pub fn autostart_on(home: &Path) -> bool {
    std::fs::read_to_string(autostart_path(home)).is_ok_and(|t| {
        !t.lines().any(|l| l.split_once('=').is_some_and(|(k, v)| match k.trim() {
            "Hidden" => v.trim().eq_ignore_ascii_case("true"),
            "X-GNOME-Autostart-enabled" | "X-FavorOS-Autostart-enabled" => v.trim().eq_ignore_ascii_case("false"),
            _ => false,
        }))
    })
}

pub fn set_autostart(home: &Path, on: bool) -> std::io::Result<()> {
    let p = autostart_path(home);
    if !on {
        return match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if autostart_on(home) {
        return Ok(());
    }
    if let Some(d) = p.parent() {
        crate::private_dir(d)?;
    }
    let text = "[Desktop Entry]\nType=Application\nName=Time Capsule\nName[ru]=Капсула времени\nName[uk]=Капсула часу\nExec=favor-timecapsule --watch\nIcon=favor-timecapsule\nNoDisplay=true\n";
    crate::write_atomic(&p, &[text.as_bytes()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_back_and_nested_folders_are_taken_once() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let odd = d.path().join(std::ffi::OsStr::from_bytes(b"odd \xff\n"));
        for p in [d.path().join("Documents/Work"), odd.clone(), d.path().join(".config")] {
            std::fs::create_dir_all(p).unwrap();
        }
        let mut c = Config::load(d.path());
        assert_eq!(c.folders, [d.path().join("Documents")]);
        c.folders.extend([d.path().join("Documents/Work"), odd.clone(), d.path().join("gone")]);
        c.place = Some(d.path().into());
        c.save(d.path()).unwrap();
        assert_eq!(Config::load(d.path()), c);
        assert_eq!(c.roots(d.path()), [d.path().join(".config"), d.path().join("Documents"), odd]);
        set_autostart(d.path(), true).unwrap();
        assert!(autostart_on(d.path()));
        let line = std::fs::read_to_string(autostart_path(d.path())).unwrap() + "X-GNOME-Autostart-enabled=false\n";
        std::fs::write(autostart_path(d.path()), line).unwrap();
        assert!(!autostart_on(d.path()));
        set_autostart(d.path(), false).unwrap();
        set_autostart(d.path(), false).unwrap();
        assert!(!autostart_path(d.path()).exists());
    }
}
