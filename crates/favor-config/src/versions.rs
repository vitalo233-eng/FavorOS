//! The same program from several places (FavorOS itself, Flathub, the Ubuntu, Debian, Fedora and
//! Arch boxes): which one a person has chosen, and what the menu entries tell about it.
//! `favor-box` finds such programs, asks and keeps the menu and the commands in line.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const SYSTEM: &str = "system";
pub const FLATPAK: &str = "flatpak";

/// In a menu entry: the program's key, the place this one is from, all places (`a;b;`), the ids
/// of all entries of the program (`a;b;`).
pub const KEY_PROGRAM: &str = "X-FavorProgram";
pub const KEY_PLACE: &str = "X-FavorVersion";
pub const KEY_PLACES: &str = "X-FavorVersions";
pub const KEY_IDS: &str = "X-FavorVersionIds";
/// This entry is not in the menu because another version is chosen.
pub const KEY_HIDDEN: &str = "X-FavorVersionHidden";

/// Prefix of a launch choice in program menus: `version:ubuntu`.
pub const CHOICE_PREFIX: &str = "version:";

/// The name of a place, as people know it.
pub fn place_name(place: &str) -> &str {
    match place {
        SYSTEM => "FavorOS",
        FLATPAK => "Flathub",
        "ubuntu" => "Ubuntu",
        "debian" => "Debian",
        "fedora" => "Fedora",
        "arch" => "Arch Linux",
        "x86ubuntu" => "Ubuntu (x86-64)",
        "x86fedora" => "Fedora (x86-64)",
        "x86arch" => "Arch Linux (x86-64)",
        o => o,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub place: String,
    /// Where it was to be had then: a new place means a new question.
    pub among: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    /// By command name.
    pub commands: BTreeMap<String, Choice>,
    /// By program key (see [`KEY_PROGRAM`]).
    pub apps: BTreeMap<String, Choice>,
}

impl Choices {
    pub fn path() -> PathBuf {
        crate::user_home().join(".config/favor/program-versions.toml")
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    /// The file is replaced as a whole and belongs to the person, whoever writes it.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let text = toml::to_string(self).map_err(std::io::Error::other)?;
        if let Some(dir) = path.parent() {
            crate::create_user_dir(dir)?;
        }
        let tmp = path.with_extension(format!("toml.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        std::io::Write::write_all(&mut f, text.as_bytes())?;
        // SAFETY: geteuid() has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            if let Some((_, uid, gid, _)) = crate::session_account() {
                std::os::unix::fs::fchown(&f, Some(uid), Some(gid))?;
            }
        }
        std::fs::rename(&tmp, path)
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }
}

impl Choice {
    /// The chosen place, while it still has the program and no other place has been added since.
    pub fn valid<'a>(&'a self, places: &[&str]) -> Option<&'a str> {
        let known = places.iter().all(|p| self.among.iter().any(|a| a == p));
        (known && places.contains(&self.place.as_str())).then_some(self.place.as_str())
    }
}

/// Values of a `a;b;` list.
pub fn list(value: &str) -> Vec<String> {
    value.split(';').filter(|s| !s.is_empty()).map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_holds_until_there_is_something_new() {
        let c = Choice { place: "ubuntu".into(), among: vec!["ubuntu".into(), "fedora".into()] };
        assert_eq!(c.valid(&["ubuntu", "fedora"]), Some("ubuntu"));
        // One of them removed: nothing new to choose from.
        assert_eq!(c.valid(&["ubuntu"]), Some("ubuntu"));
        assert_eq!(c.valid(&["fedora"]), None);
        assert_eq!(c.valid(&["ubuntu", "fedora", "arch"]), None);
    }

    #[test]
    fn choices_come_back_from_the_file() {
        let path = std::env::temp_dir().join(format!("favor-versions-{}/a/v.toml", std::process::id()));
        let mut c = Choices::default();
        c.commands.insert("x86_64-w64-mingw32-g++".into(), Choice { place: SYSTEM.into(), among: vec![SYSTEM.into(), "arch".into()] });
        c.apps.insert("gimp".into(), Choice { place: FLATPAK.into(), among: vec![] });
        c.save_to(&path).unwrap();
        assert_eq!(Choices::load_from(&path), c);
        assert_eq!(Choices::load_from(Path::new("/nonexistent")), Choices::default());
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }
}
