//! The bar's own quick switches (HUD pin, Instant Replay, clip length) for when the shared
//! settings file is not writable: the bar runs as the desktop user, the settings belong to
//! root. Each value is kept with the shared value it replaced; once Settings changes that
//! value, the shared one wins again.

use std::path::{Path, PathBuf};

use favor_config::Gaming;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Entry<T> {
    value: T,
    base: T,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Overrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hud_pinned: Option<Entry<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replay_enabled: Option<Entry<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replay_seconds: Option<Entry<u32>>,
}

fn keep<T: Copy + PartialEq>(e: &mut Option<Entry<T>>, field: &mut T) {
    match *e {
        Some(x) if *field == x.base => *field = x.value,
        Some(_) => *e = None,
        None => {}
    }
}

fn diff<T: Copy + PartialEq>(base: T, want: T) -> Option<Entry<T>> {
    (base != want).then_some(Entry { value: want, base })
}

impl Overrides {
    /// What to remember so that `base` (shared settings) shows as `want`.
    pub fn between(base: &Gaming, want: &Gaming) -> Self {
        Self {
            hud_pinned: diff(base.hud_pinned, want.hud_pinned),
            replay_enabled: diff(base.replay_enabled, want.replay_enabled),
            replay_seconds: diff(base.replay_seconds, want.replay_seconds),
        }
    }

    /// Applies the values still valid onto `g`; drops those Settings has changed since.
    pub fn apply(&mut self, g: &mut Gaming) {
        keep(&mut self.hud_pinned, &mut g.hud_pinned);
        keep(&mut self.replay_enabled, &mut g.replay_enabled);
        keep(&mut self.replay_seconds, &mut g.replay_seconds);
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// `$XDG_CONFIG_HOME/favoros/gamebar.json` (or `~/.config/...`).
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("favoros").join("gamebar.json"))
}

pub fn load(path: &Path) -> Overrides {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn store(path: &Path, o: &Overrides) -> std::io::Result<()> {
    if o.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(o).unwrap_or_default())?;
    std::fs::rename(&tmp, path)
}

/// Shared settings with the bar's own switches on top (and stale ones forgotten).
pub fn apply_from(path: &Path, g: &mut Gaming) {
    let mut o = load(path);
    let before = o.clone();
    o.apply(g);
    if o != before {
        let _ = store(path, &o);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_follow_settings_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gamebar.json");
        let base = Gaming::default();
        let mut want = base.clone();
        want.hud_pinned = !base.hud_pinned;
        want.replay_seconds = 60;
        store(&path, &Overrides::between(&base, &want)).unwrap();

        // Shared settings unchanged: the bar's values show.
        let mut g = base.clone();
        apply_from(&path, &mut g);
        assert_eq!(g.hud_pinned, want.hud_pinned);
        assert_eq!(g.replay_seconds, 60);

        // Settings changed the clip length: that one is the shared value again, the pin stays.
        let mut g = base.clone();
        g.replay_seconds = 15;
        apply_from(&path, &mut g);
        assert_eq!(g.replay_seconds, 15);
        assert_eq!(g.hud_pinned, want.hud_pinned);
        assert!(load(&path).replay_seconds.is_none());

        // Nothing left to remember: the file goes away.
        store(&path, &Overrides::default()).unwrap();
        assert!(!path.exists());
    }
}
