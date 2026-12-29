//! Programs that played music or video here, by the name each says of itself (`Spotify`): kept by
//! favor-tray for Settings → Dock, where a program is taken out of the player
//! (`Settings.dock.player_hidden`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The oldest ones go when there are more.
const MOST: usize = 40;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Known {
    pub name: String,
    /// Its menu entry without `.desktop`, empty = it did not say.
    pub desktop: String,
}

pub fn file() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    state.unwrap_or_else(|| crate::user_home().join(".local/state")).join("favoros/players.json")
}

pub fn read(file: &Path) -> Vec<Known> {
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Puts `new` into the list; true when that changed it.
pub fn add(list: &mut Vec<Known>, new: Known) -> bool {
    if new.name.is_empty() || list.contains(&new) {
        return false;
    }
    match list.iter_mut().find(|k| same(&k.name, &new.name)) {
        Some(k) => *k = new,
        None => list.push(new),
    }
    let more = list.len().saturating_sub(MOST);
    list.drain(..more);
    true
}

pub fn write(file: &Path, list: &[Known]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        crate::create_user_dir(dir)?;
    }
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string(list)?)?;
    std::fs::rename(&tmp, file)
}

pub fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Whether the program `name` is taken out of the player.
pub fn is_hidden(hidden: &[String], name: &str) -> bool {
    hidden.iter().any(|h| same(h, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_stands_in_the_list_once() {
        let k = |name: &str, desktop: &str| Known { name: name.into(), desktop: desktop.into() };
        let mut l = Vec::new();
        assert!(add(&mut l, k("Spotify", "")) && add(&mut l, k("Mozilla Firefox", "firefox")));
        assert!(add(&mut l, k("spotify", "com.spotify.Client")), "it says more now");
        assert!(!add(&mut l, k("spotify", "com.spotify.Client")) && !add(&mut l, k("", "x")));
        assert_eq!(l, [k("spotify", "com.spotify.Client"), k("Mozilla Firefox", "firefox")]);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("favoros/players.json");
        assert!(read(&file).is_empty());
        write(&file, &l).unwrap();
        assert_eq!(read(&file), l);
        for i in 0..60 {
            add(&mut l, k(&i.to_string(), ""));
        }
        assert_eq!((l.len(), l[0].name.as_str()), (MOST, "20"));
        assert!(is_hidden(&["Mozilla Firefox".into()], "mozilla firefox") && !is_hidden(&[], "Spotify"));
    }
}
