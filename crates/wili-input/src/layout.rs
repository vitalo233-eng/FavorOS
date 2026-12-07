//! Keyboard layout settings (`<root>/system/input.conf`), shared by the compositor and Settings.
//! The compositor turns them into an XKB keymap (`rules=evdev`, `layout`, `variant`, `options`).

use std::path::{Path, PathBuf};

/// User-facing keyboard settings shared by the shell and the compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputConfig {
    /// XKB layout codes in switching order, e.g. `["us", "ru", "ua"]`.
    pub layouts: Vec<String>,
    /// Optional XKB variants, parallel to `layouts` (empty string = default).
    pub variants: Vec<String>,
    /// How to switch layouts: `alt_shift`, `ctrl_shift`, `win_space`, `caps`.
    pub switch: String,
    /// Caps Lock behaviour: `caps` (normal), `ctrl` (extra Ctrl), `none`.
    pub caps: String,
    /// Compose key for special characters: `none`, `ralt`, `rwin`, `menu`, `rctrl`, `caps`.
    pub compose: String,
    /// Swap Alt and Super (Win) keys.
    pub swap_alt_win: bool,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            layouts: vec!["us".into(), "ru".into()],
            variants: vec![String::new(), String::new()],
            switch: "alt_shift".into(),
            caps: "caps".into(),
            compose: "none".into(),
            swap_alt_win: false,
        }
    }
}

impl InputConfig {
    pub fn path(winos_root: &Path) -> PathBuf {
        winos_root.join("system").join("input.conf")
    }

    /// Parses `key = value` lines; unknown keys are ignored.
    pub fn parse(raw: &str) -> Self {
        let mut cfg = Self::default();
        for line in raw.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim().trim_matches('"').to_string();
            match k.trim() {
                "layouts" => {
                    let l: Vec<String> = v
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                        .take(4)
                        .collect();
                    if !l.is_empty() {
                        cfg.layouts = l;
                    }
                }
                "variants" => {
                    cfg.variants = v
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                        .collect()
                }
                "switch" => cfg.switch = v,
                "caps" => cfg.caps = v,
                "compose" => cfg.compose = v,
                "swap_alt_win" => cfg.swap_alt_win = v == "true",
                _ => {}
            }
        }
        cfg.variants.resize(cfg.layouts.len(), String::new());
        cfg
    }

    pub fn load(winos_root: &Path) -> Self {
        std::fs::read_to_string(Self::path(winos_root))
            .map(|s| Self::parse(&s))
            .unwrap_or_default()
    }

    pub fn serialize(&self) -> String {
        format!(
            "# WiLi OS keyboard settings\nlayouts = {}\nvariants = {}\nswitch = {}\ncaps = {}\ncompose = {}\nswap_alt_win = {}\n",
            self.layouts.join(","),
            self.variants.join(","),
            self.switch,
            self.caps,
            self.compose,
            self.swap_alt_win
        )
    }

    /// XKB `options` string (layout switching, Caps Lock behaviour, layout LED).
    pub fn xkb_options(&self) -> String {
        let mut opts = Vec::new();
        match self.switch.as_str() {
            "ctrl_shift" => opts.push("grp:ctrl_shift_toggle"),
            "win_space" => opts.push("grp:win_space_toggle"),
            "caps" => opts.push("grp:caps_toggle"),
            "none" => {}
            _ => opts.push("grp:alt_shift_toggle"),
        }
        match self.caps.as_str() {
            "ctrl" if self.switch != "caps" => opts.push("ctrl:nocaps"),
            "none" if self.switch != "caps" => opts.push("caps:none"),
            _ => {}
        }
        match self.compose.as_str() {
            "ralt" => opts.push("compose:ralt"),
            "rwin" => opts.push("compose:rwin"),
            "menu" => opts.push("compose:menu"),
            "rctrl" => opts.push("compose:rctrl"),
            "caps" if self.switch != "caps" && self.caps == "caps" => opts.push("compose:caps"),
            _ => {}
        }
        if self.swap_alt_win {
            opts.push("altwin:swap_alt_win");
        }
        opts.push("grp_led:caps");
        opts.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_config_roundtrip() {
        let cfg = InputConfig {
            layouts: vec!["us".into(), "ua".into(), "de".into()],
            variants: vec![String::new(), String::new(), "nodeadkeys".into()],
            switch: "win_space".into(),
            caps: "ctrl".into(),
            ..Default::default()
        };
        assert_eq!(InputConfig::parse(&cfg.serialize()), cfg);
        assert!(cfg.xkb_options().contains("grp:win_space_toggle"));
        assert!(cfg.xkb_options().contains("ctrl:nocaps"));
        let c2 = InputConfig { compose: "ralt".into(), swap_alt_win: true, ..Default::default() };
        let o = c2.xkb_options();
        assert!(o.contains("compose:ralt") && o.contains("altwin:swap_alt_win"));
        assert_eq!(InputConfig::parse(&c2.serialize()), c2);
    }
}
