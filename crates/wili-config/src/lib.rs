//! WiLi OS system settings.
//!
//! One TOML file (`<root>/system/wili.toml`, root = `$WINOS_ROOT` or `/var/lib/winos`) shared by
//! the compositor, the built-in shell and the apps. Every field has a default, unknown keys are
//! ignored, so old files keep loading after upgrades. Writers save atomically (temp + rename);
//! readers poll [`Watcher::changed`] (one `stat` per call).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Root of the persistent WiLi data (`C:` drive and system settings).
pub fn winos_root() -> PathBuf {
    std::env::var_os("WINOS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/winos"))
}

/// Path of the settings file under `root`.
pub fn settings_path(root: &Path) -> PathBuf {
    root.join("system").join("wili.toml")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    #[default]
    Ocean,
    Violet,
    Emerald,
    Coral,
    Amber,
    Graphite,
}

impl Accent {
    pub const ALL: [Accent; 6] =
        [Accent::Ocean, Accent::Violet, Accent::Emerald, Accent::Coral, Accent::Amber, Accent::Graphite];

    /// Main accent colour as 0xRRGGBB.
    pub fn rgb(self) -> u32 {
        match self {
            Accent::Ocean => 0x38BDF8,
            Accent::Violet => 0xA78BFA,
            Accent::Emerald => 0x34D399,
            Accent::Coral => 0xFB7185,
            Accent::Amber => 0xFBBF24,
            Accent::Graphite => 0x94A3B8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LiveWallpaper {
    #[default]
    Aurora,
    Waves,
    Particles,
    Folds,
    Hills,
    Petals,
    Prism,
    Bloom,
    Dunes,
    Horizon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperFit {
    #[default]
    Cover,
    Contain,
    Center,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub dark: bool,
    pub accent: Accent,
    pub wallpaper: LiveWallpaper,
    /// Custom image; empty = use `wallpaper`.
    pub wallpaper_image: String,
    pub wallpaper_fit: WallpaperFit,
    /// Animate the live wallpaper (otherwise a still frame).
    pub animate_wallpaper: bool,
    /// Window open/close/minimize and shell animations.
    pub animations: bool,
    /// Blur behind panels and menus (GPU only).
    pub blur: bool,
    /// UI scale in percent (100, 125, 150, 175, 200).
    pub scale_percent: u32,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            dark: true,
            accent: Accent::Ocean,
            wallpaper: LiveWallpaper::Aurora,
            wallpaper_image: String::new(),
            wallpaper_fit: WallpaperFit::Cover,
            animate_wallpaper: false,
            animations: true,
            blur: true,
            scale_percent: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DockPosition {
    #[default]
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DockVisibility {
    /// Always shown, windows avoid it.
    #[default]
    Always,
    /// Hides when a window overlaps it.
    Intelligent,
    /// Hidden until the pointer touches the screen edge.
    AutoHide,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dock {
    pub position: DockPosition,
    pub visibility: DockVisibility,
    /// Icon size in logical pixels (32..=72).
    pub icon_size: u32,
    pub magnification: bool,
    /// Pinned apps by desktop-entry id (e.g. `wili-files`).
    pub pinned: Vec<String>,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            position: DockPosition::Bottom,
            visibility: DockVisibility::Always,
            icon_size: 44,
            magnification: true,
            pinned: ["wili-launcher", "wili-files", "wili-store", "wili-terminal", "wili-monitor", "wili-settings"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Panel {
    pub show_seconds: bool,
    pub show_date: bool,
    pub show_battery_percent: bool,
    pub clock_24h: bool,
}

impl Default for Panel {
    fn default() -> Self {
        Self { show_seconds: false, show_date: true, show_battery_percent: true, clock_24h: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desktop {
    /// Greeting with the user name and date in the top-left corner.
    pub greeting: bool,
    pub icons: bool,
    pub workspaces: u32,
}

impl Default for Desktop {
    fn default() -> Self {
        Self { greeting: true, icons: true, workspaces: 4 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Locale {
    /// UI language code: `ru`, `en`, `uk`.
    pub language: String,
    /// IANA time zone, e.g. `Europe/Kyiv`.
    pub timezone: String,
}

impl Default for Locale {
    fn default() -> Self {
        Self { language: "ru".into(), timezone: "Europe/Kyiv".into() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// Display name of the user (also the Linux login alias).
    pub user_name: String,
    pub auto_login: bool,
    /// Lock after this many minutes idle (0 = never).
    pub lock_after_min: u32,
    /// Turn the screen off after this many minutes idle (0 = never).
    pub screen_off_min: u32,
}

impl Default for Session {
    fn default() -> Self {
        Self { user_name: "User".into(), auto_login: false, lock_after_min: 5, screen_off_min: 10 }
    }
}

/// All system settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub appearance: Appearance,
    pub dock: Dock,
    pub panel: Panel,
    pub desktop: Desktop,
    pub locale: Locale,
    pub session: Session,
}

impl Settings {
    /// Parses TOML; unreadable or invalid files give defaults (never fails at boot).
    pub fn from_toml(raw: &str) -> Self {
        toml::from_str(raw).unwrap_or_default()
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    pub fn load(root: &Path) -> Self {
        std::fs::read_to_string(settings_path(root))
            .map(|s| Self::from_toml(&s))
            .unwrap_or_default()
    }

    /// Saves atomically (write temp file, then rename over the old one).
    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let path = settings_path(root);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml())?;
        std::fs::rename(&tmp, &path)
    }
}

/// Cheap change detection for the settings file (modification time + size).
pub struct Watcher {
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
}

impl Watcher {
    pub fn new(root: &Path) -> Self {
        let path = settings_path(root);
        let stamp = Self::stamp_of(&path);
        Self { path, stamp }
    }

    fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
        let m = std::fs::metadata(path).ok()?;
        Some((m.modified().ok()?, m.len()))
    }

    /// True once after every change of the file (including creation and removal).
    pub fn changed(&mut self) -> bool {
        let now = Self::stamp_of(&self.path);
        if now != self.stamp {
            self.stamp = now;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_roundtrip_and_partial_files() {
        let s = Settings::default();
        assert_eq!(Settings::from_toml(&s.to_toml()), s);
        let partial = Settings::from_toml("[appearance]\ndark = false\nunknown = 1\n");
        assert!(!partial.appearance.dark);
        assert_eq!(partial.dock, Dock::default());
        assert_eq!(Settings::from_toml("not toml at all ]]"), Settings::default());
    }

    #[test]
    fn save_is_atomic_and_watched() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Watcher::new(dir.path());
        assert!(!w.changed());
        let mut s = Settings::default();
        s.locale.language = "en".into();
        s.save(dir.path()).unwrap();
        assert!(w.changed());
        assert!(!w.changed());
        assert_eq!(Settings::load(dir.path()).locale.language, "en");
        assert!(!settings_path(dir.path()).with_extension("toml.tmp").exists());
    }
}
