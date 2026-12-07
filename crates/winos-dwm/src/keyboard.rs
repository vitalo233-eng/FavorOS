//! Keyboard layouts and modifier state via libxkbcommon (loaded at runtime).
//!
//! The keymap is compiled from the system XKB database (`/usr/share/X11/xkb`) for the layouts
//! configured in `<WINOS_ROOT>/system/input.conf`, so every language XKB knows is available and
//! layout switching (Alt+Shift, Ctrl+Shift, Win+Space, Caps Lock) is handled by XKB itself.
//! When libxkbcommon cannot be loaded the compositor falls back to its built-in US+RU keymap.

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use xkbcommon_dl::{
    xkb_context, xkb_context_flags, xkb_key_direction, xkb_keymap, xkb_keymap_compile_flags,
    xkb_keymap_format, xkb_rule_names, xkb_state, xkb_state_component, xkbcommon_option,
    XkbCommon,
};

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
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            layouts: vec!["us".into(), "ru".into()],
            variants: vec![String::new(), String::new()],
            switch: "alt_shift".into(),
            caps: "caps".into(),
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
            "# WiLi OS keyboard settings\nlayouts = {}\nvariants = {}\nswitch = {}\ncaps = {}\n",
            self.layouts.join(","),
            self.variants.join(","),
            self.switch,
            self.caps
        )
    }

    fn xkb_options(&self) -> String {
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
        opts.push("grp_led:caps");
        opts.join(",")
    }
}

/// Live XKB keymap + state.
pub struct Keyboard {
    xkb: &'static XkbCommon,
    ctx: *mut xkb_context,
    keymap: *mut xkb_keymap,
    state: *mut xkb_state,
    keymap_text: String,
    layout_names: Vec<String>,
}

// SAFETY: used only from the compositor thread.
unsafe impl Send for Keyboard {}

/// Serialized modifier state as sent in `wl_keyboard.modifiers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModState {
    pub depressed: u32,
    pub latched: u32,
    pub locked: u32,
    pub group: u32,
}

impl Keyboard {
    /// Compiles a keymap for `cfg`. Returns `None` when libxkbcommon or the XKB data are missing.
    pub fn new(cfg: &InputConfig) -> Option<Self> {
        let xkb = xkbcommon_option()?;
        unsafe {
            let ctx = (xkb.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
            if ctx.is_null() {
                return None;
            }
            let rules = CString::new("evdev").ok()?;
            let model = CString::new("pc105").ok()?;
            let layout = CString::new(cfg.layouts.join(",")).ok()?;
            let variant = CString::new(cfg.variants.join(",")).ok()?;
            let options = CString::new(cfg.xkb_options()).ok()?;
            let names = xkb_rule_names {
                rules: rules.as_ptr(),
                model: model.as_ptr(),
                layout: layout.as_ptr(),
                variant: variant.as_ptr(),
                options: options.as_ptr(),
            };
            let keymap = (xkb.xkb_keymap_new_from_names)(
                ctx,
                &names,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            if keymap.is_null() {
                (xkb.xkb_context_unref)(ctx);
                return None;
            }
            let text_ptr = (xkb.xkb_keymap_get_as_string)(keymap, xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1);
            if text_ptr.is_null() {
                (xkb.xkb_keymap_unref)(keymap);
                (xkb.xkb_context_unref)(ctx);
                return None;
            }
            let keymap_text = CStr::from_ptr(text_ptr).to_string_lossy().into_owned();
            libc::free(text_ptr as *mut libc::c_void);
            let state = (xkb.xkb_state_new)(keymap);
            if state.is_null() {
                (xkb.xkb_keymap_unref)(keymap);
                (xkb.xkb_context_unref)(ctx);
                return None;
            }
            // Layout codes in group order (libxkbcommon-dl does not expose layout names).
            let n = (xkb.xkb_keymap_num_layouts)(keymap) as usize;
            let mut layout_names: Vec<String> = cfg.layouts.iter().take(n).cloned().collect();
            layout_names.resize(n, String::new());
            Some(Self { xkb, ctx, keymap, state, keymap_text, layout_names })
        }
    }

    pub fn keymap_text(&self) -> &str {
        &self.keymap_text
    }

    pub fn layout_names(&self) -> &[String] {
        &self.layout_names
    }

    /// Feeds an evdev key event; returns true when the modifier/layout state changed.
    pub fn update_key(&mut self, evdev_code: u32, pressed: bool) -> bool {
        let dir = if pressed {
            xkb_key_direction::XKB_KEY_DOWN
        } else {
            xkb_key_direction::XKB_KEY_UP
        };
        let changed = unsafe { (self.xkb.xkb_state_update_key)(self.state, evdev_code + 8, dir) };
        !changed.is_empty()
    }

    pub fn mods(&self) -> ModState {
        unsafe {
            ModState {
                depressed: (self.xkb.xkb_state_serialize_mods)(
                    self.state,
                    xkb_state_component::XKB_STATE_MODS_DEPRESSED,
                ),
                latched: (self.xkb.xkb_state_serialize_mods)(
                    self.state,
                    xkb_state_component::XKB_STATE_MODS_LATCHED,
                ),
                locked: (self.xkb.xkb_state_serialize_mods)(
                    self.state,
                    xkb_state_component::XKB_STATE_MODS_LOCKED,
                ),
                group: (self.xkb.xkb_state_serialize_layout)(
                    self.state,
                    xkb_state_component::XKB_STATE_LAYOUT_EFFECTIVE,
                ),
            }
        }
    }

    /// Switches to the next layout (used by the shell's layout indicator / Win+Space fallback).
    pub fn next_layout(&mut self) {
        let n = self.layout_names.len().max(1) as u32;
        let m = self.mods();
        let next = (m.group + 1) % n;
        unsafe {
            (self.xkb.xkb_state_update_mask)(self.state, m.depressed, m.latched, m.locked, 0, 0, next);
        }
    }

    /// Selects layout `idx` directly.
    pub fn set_layout(&mut self, idx: u32) {
        let n = self.layout_names.len().max(1) as u32;
        let m = self.mods();
        unsafe {
            (self.xkb.xkb_state_update_mask)(self.state, m.depressed, m.latched, m.locked, 0, 0, idx % n);
        }
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        unsafe {
            (self.xkb.xkb_state_unref)(self.state);
            (self.xkb.xkb_keymap_unref)(self.keymap);
            (self.xkb.xkb_context_unref)(self.ctx);
        }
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
        };
        assert_eq!(InputConfig::parse(&cfg.serialize()), cfg);
        assert!(cfg.xkb_options().contains("grp:win_space_toggle"));
        assert!(cfg.xkb_options().contains("ctrl:nocaps"));
    }

    #[test]
    fn compiles_real_keymap_when_xkb_is_available() {
        if xkbcommon_option().is_none() || !Path::new("/usr/share/X11/xkb/rules/evdev").exists() {
            return;
        }
        let mut kb = Keyboard::new(&InputConfig::default()).expect("keymap");
        assert_eq!(kb.layout_names().len(), 2);
        assert!(kb.keymap_text().contains("xkb_keymap"));
        // Alt+Shift switches us -> ru
        kb.update_key(56, true);
        kb.update_key(42, true);
        kb.update_key(42, false);
        kb.update_key(56, false);
        assert_eq!(kb.mods().group, 1);
        // Shift first, then Alt (order of a USB HID report) switches back.
        kb.update_key(42, true);
        kb.update_key(56, true);
        kb.update_key(56, false);
        kb.update_key(42, false);
        assert_eq!(kb.mods().group, 0);
    }
}
