//! Terminal preferences persisted to `~/.config/favor/terminal.toml`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Minimum allowed font size in logical pixels.
pub const MIN_FONT_SIZE: f32 = 8.0;
/// Maximum allowed font size in logical pixels.
pub const MAX_FONT_SIZE: f32 = 36.0;
/// Default font size in logical pixels.
pub const DEFAULT_FONT_SIZE: f32 = 14.0;
/// Available font families shown in Settings.
pub const FONT_FAMILIES: &[&str] = &["JetBrains Mono", "DejaVu Sans Mono", "Noto Sans Mono"];

/// Default cursor shape configured by the user (overridable at runtime via DECSCUSR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorShapeConfig {
    #[default]
    Block,
    Beam,
    Underline,
}

impl CursorShapeConfig {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Beam,
            2 => Self::Underline,
            _ => Self::Block,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Block => 0,
            Self::Beam => 1,
            Self::Underline => 2,
        }
    }

    pub fn to_vte(self) -> alacritty_terminal::vte::ansi::CursorShape {
        use alacritty_terminal::vte::ansi::CursorShape;
        match self {
            Self::Block => CursorShape::Block,
            Self::Beam => CursorShape::Beam,
            Self::Underline => CursorShape::Underline,
        }
    }
}

/// Persistent user configuration for `favor-terminal`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub font_family: String,
    pub font_size: f32,
    pub cursor_shape: CursorShapeConfig,
    pub cursor_animation: bool,
    pub cursor_blink: bool,
    /// Background opacity in `0.5..=1.0`.
    pub opacity: f32,
    /// Scrollback history line count (`100..=100_000`).
    pub scrollback: usize,
    /// PowerShell and cmd commands on the same input line as Linux ones (new tabs).
    pub windows_commands: bool,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            font_family: "JetBrains Mono".into(),
            font_size: DEFAULT_FONT_SIZE,
            cursor_shape: CursorShapeConfig::Block,
            cursor_animation: true,
            cursor_blink: true,
            opacity: 0.92,
            scrollback: 10_000,
            windows_commands: true,
        }
    }
}

impl TerminalConfig {
    /// Clamps all numeric fields into valid ranges and restores empty strings.
    pub fn sanitize(&mut self) {
        if self.font_family.trim().is_empty() {
            self.font_family = "JetBrains Mono".into();
        }
        if !self.font_size.is_finite() {
            self.font_size = DEFAULT_FONT_SIZE;
        }
        self.font_size = self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if !self.opacity.is_finite() {
            self.opacity = 0.92;
        }
        self.opacity = self.opacity.clamp(0.5, 1.0);
        self.scrollback = self.scrollback.clamp(100, 100_000);
    }

    /// Parses TOML; invalid or missing keys fall back to defaults.
    pub fn from_toml(raw: &str) -> Self {
        let mut cfg: Self = toml::from_str(raw).unwrap_or_default();
        cfg.sanitize();
        cfg
    }

    /// Serializes to pretty TOML.
    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    /// Returns `~/.config/favor/terminal.toml` (honouring `$XDG_CONFIG_HOME`).
    pub fn default_path() -> PathBuf {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("favor").join("terminal.toml");
            }
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/root"));
        home.join(".config").join("favor").join("terminal.toml")
    }

    /// Loads settings from `path`, returning defaults if missing or unreadable.
    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .map(|raw| Self::from_toml(&raw))
            .unwrap_or_default()
    }

    /// Loads settings from the user config path.
    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    /// Saves atomically (temp file + rename) to `path`.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml())?;
        std::fs::rename(&tmp, path)
    }

    /// Saves atomically to the user config path.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::default_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_atomic_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("favor").join("terminal.toml");
        let cfg = TerminalConfig {
            font_family: "DejaVu Sans Mono".into(),
            font_size: 16.5,
            cursor_shape: CursorShapeConfig::Beam,
            cursor_animation: false,
            cursor_blink: false,
            opacity: 0.85,
            scrollback: 25_000,
            windows_commands: false,
        };
        cfg.save_to(&path).unwrap();
        assert!(!path.with_extension("toml.tmp").exists());
        let loaded = TerminalConfig::load_from(&path);
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn partial_and_invalid_toml_sanitized() {
        let partial = TerminalConfig::from_toml(
            "font_size = 999.0\nopacity = 0.1\nscrollback = 5\ncursor_shape = \"underline\"\nunknown_key = true\n",
        );
        assert_eq!(partial.font_size, MAX_FONT_SIZE);
        assert_eq!(partial.opacity, 0.5);
        assert_eq!(partial.scrollback, 100);
        assert_eq!(partial.cursor_shape, CursorShapeConfig::Underline);
        assert_eq!(partial.font_family, "JetBrains Mono");

        let broken = TerminalConfig::from_toml("not valid toml [[[");
        assert_eq!(broken, TerminalConfig::default());
    }

    /// Which lines go to Linux, PowerShell or cmd: the table lies beside the script itself.
    #[test]
    fn windows_lines_table_of_the_input_line() {
        let table = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/bash/tests/windows-lines.sh");
        let out = std::process::Command::new("bash").arg(table).output().expect("bash");
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
}
