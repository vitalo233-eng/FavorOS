//! Keyboard layout switching shortcut representation and parsing.
//!
//! Stored in `favor.toml` under `[keyboard] layout_switch_shortcut`. Supports:
//! - Modifier-only combinations of two or more modifiers (e.g. `Alt+Shift`, `Ctrl+Shift`,
//!   `Ctrl+Alt`), which trigger on release like on Windows so combos such as `Alt+Shift+Tab`
//!   keep working.
//! - Modifier + key combinations (e.g. `Super+Space`, `Ctrl+Space`, `Ctrl+Alt+L`).
//! - Standalone special keys (`CapsLock`, `F1`–`F12`, `Print`, `ScrollLock`, `Pause`, `Insert`,
//!   `Menu`).

use std::fmt;

/// Linux evdev key code for Caps Lock.
pub const KEY_CAPSLOCK: u16 = 58;
/// Linux evdev key code for Space.
pub const KEY_SPACE: u16 = 57;
/// Linux evdev key code for Tab.
pub const KEY_TAB: u16 = 15;
/// Linux evdev key code for Enter.
pub const KEY_ENTER: u16 = 28;
/// Linux evdev key code for Backspace.
pub const KEY_BACKSPACE: u16 = 14;

/// Default layout switching shortcut.
pub const DEFAULT_LAYOUT_SWITCH: &str = "Alt+Shift";

/// Built-in presets shown in Settings → Keyboard → Layout switching, in display order.
pub const PRESET_LAYOUT_SWITCHES: [&str; 5] = [
    "Alt+Shift",
    "Ctrl+Shift",
    "Super+Space",
    "CapsLock",
    "Ctrl+Space",
];

/// Canonical names for evdev key codes accepted in layout switch shortcuts.
const KEY_NAMES: &[(u16, &str)] = &[
    (1, "Escape"),
    (2, "1"),
    (3, "2"),
    (4, "3"),
    (5, "4"),
    (6, "5"),
    (7, "6"),
    (8, "7"),
    (9, "8"),
    (10, "9"),
    (11, "0"),
    (12, "Minus"),
    (13, "Equal"),
    (14, "Backspace"),
    (15, "Tab"),
    (16, "Q"),
    (17, "W"),
    (18, "E"),
    (19, "R"),
    (20, "T"),
    (21, "Y"),
    (22, "U"),
    (23, "I"),
    (24, "O"),
    (25, "P"),
    (26, "BracketLeft"),
    (27, "BracketRight"),
    (28, "Enter"),
    (30, "A"),
    (31, "S"),
    (32, "D"),
    (33, "F"),
    (34, "G"),
    (35, "H"),
    (36, "J"),
    (37, "K"),
    (38, "L"),
    (39, "Semicolon"),
    (40, "Apostrophe"),
    (41, "Grave"),
    (43, "Backslash"),
    (44, "Z"),
    (45, "X"),
    (46, "C"),
    (47, "V"),
    (48, "B"),
    (49, "N"),
    (50, "M"),
    (51, "Comma"),
    (52, "Period"),
    (53, "Slash"),
    (57, "Space"),
    (58, "CapsLock"),
    (59, "F1"),
    (60, "F2"),
    (61, "F3"),
    (62, "F4"),
    (63, "F5"),
    (64, "F6"),
    (65, "F7"),
    (66, "F8"),
    (67, "F9"),
    (68, "F10"),
    (70, "ScrollLock"),
    (87, "F11"),
    (88, "F12"),
    (99, "Print"),
    (102, "Home"),
    (103, "Up"),
    (104, "PageUp"),
    (105, "Left"),
    (106, "Right"),
    (107, "End"),
    (108, "Down"),
    (109, "PageDown"),
    (110, "Insert"),
    (111, "Delete"),
    (119, "Pause"),
    (127, "Menu"),
];

/// Look up an evdev key code by key name (case-insensitive, supports common aliases).
pub fn key_code(name: &str) -> Option<u16> {
    let n = name.trim().to_ascii_lowercase();
    let alias = match n.as_str() {
        "esc" => "escape",
        "return" => "enter",
        "del" => "delete",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        "prtsc" | "printscreen" | "sysrq" => "print",
        "caps" | "caps lock" | "caps_lock" => "capslock",
        "scroll lock" | "scroll_lock" => "scrolllock",
        "contextmenu" => "menu",
        "-" => "minus",
        "=" => "equal",
        "[" => "bracketleft",
        "]" => "bracketright",
        ";" => "semicolon",
        "'" => "apostrophe",
        "`" => "grave",
        "\\" => "backslash",
        "," => "comma",
        "." => "period",
        "/" => "slash",
        other => other,
    };
    KEY_NAMES
        .iter()
        .find(|(_, k)| k.eq_ignore_ascii_case(alias))
        .map(|(c, _)| *c)
}

/// Canonical name for an evdev key code.
pub fn key_name(code: u16) -> Option<&'static str> {
    KEY_NAMES.iter().find(|(c, _)| *c == code).map(|(_, n)| *n)
}

/// True for evdev key codes that are safe as a standalone layout-switch key without modifiers.
pub fn is_standalone_special_key(code: u16) -> bool {
    matches!(
        code,
        KEY_CAPSLOCK | 59..=68 | 70 | 87 | 88 | 99 | 110 | 119 | 127
    )
}

/// Parsed keyboard shortcut for switching input layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayoutSwitchShortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub sup: bool,
    /// Evdev key code, or `0` for modifier-only shortcuts (such as `Alt+Shift`).
    pub key: u16,
}

impl LayoutSwitchShortcut {
    /// Number of active modifiers in this shortcut (`0..=4`).
    pub fn modifier_count(&self) -> u8 {
        u8::from(self.ctrl) + u8::from(self.alt) + u8::from(self.shift) + u8::from(self.sup)
    }

    /// True when the shortcut consists solely of modifiers (at least two) and triggers on release.
    pub fn is_modifier_only(&self) -> bool {
        self.key == 0 && self.modifier_count() >= 2
    }

    /// True when the shortcut is bare `CapsLock` with no modifiers.
    pub fn is_caps_lock(&self) -> bool {
        self.key == KEY_CAPSLOCK && self.modifier_count() == 0
    }

    /// Validates that this shortcut will not interfere with ordinary typing.
    pub fn is_valid(&self) -> bool {
        if self.key == 0 {
            return self.modifier_count() >= 2;
        }
        if key_name(self.key).is_none() {
            return false;
        }
        if self.ctrl || self.alt || self.sup {
            return true;
        }
        if is_standalone_special_key(self.key) {
            return true;
        }
        self.shift && matches!(self.key, KEY_SPACE | KEY_TAB | KEY_ENTER | KEY_BACKSPACE)
    }

    /// Parses a shortcut string such as `"Alt+Shift"`, `"Ctrl+Space"`, `"CapsLock"`, or `"Ctrl+Alt+L"`.
    /// Also accepts legacy `input.conf` mode names (`"alt_shift"`, `"ctrl_shift"`, `"win_space"`, `"caps"`).
    /// Returns `None` for empty, `"none"`, `"off"`, or invalid strings.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("off")
        {
            return None;
        }
        if let Some(legacy) = Self::from_legacy_switch(trimmed) {
            return Some(legacy);
        }

        let mut sc = Self::default();
        let parts: Vec<&str> = trimmed
            .split('+')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            return None;
        }

        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => sc.ctrl = true,
                "alt" => sc.alt = true,
                "shift" => sc.shift = true,
                "super" | "win" | "meta" => sc.sup = true,
                other if last => {
                    sc.key = key_code(other)?;
                }
                _ => return None,
            }
        }

        sc.is_valid().then_some(sc)
    }

    /// Converts legacy `input.conf` `switch = ...` values to a [`LayoutSwitchShortcut`].
    pub fn from_legacy_switch(switch: &str) -> Option<Self> {
        match switch.trim().to_ascii_lowercase().as_str() {
            "alt_shift" => Some(Self { alt: true, shift: true, ..Default::default() }),
            "ctrl_shift" => Some(Self { ctrl: true, shift: true, ..Default::default() }),
            "win_space" => Some(Self { sup: true, key: KEY_SPACE, ..Default::default() }),
            "caps" => Some(Self { key: KEY_CAPSLOCK, ..Default::default() }),
            "ctrl_space" => Some(Self { ctrl: true, key: KEY_SPACE, ..Default::default() }),
            "alt_space" => Some(Self { alt: true, key: KEY_SPACE, ..Default::default() }),
            "ctrl_alt" => Some(Self { ctrl: true, alt: true, ..Default::default() }),
            _ => None,
        }
    }

    /// Index in [`PRESET_LAYOUT_SWITCHES`] if this shortcut matches one of the built-in presets.
    pub fn preset_index(&self) -> Option<usize> {
        PRESET_LAYOUT_SWITCHES
            .iter()
            .position(|p| Self::parse(p) == Some(*self))
    }

    /// Canonical serialized string (e.g. `"Alt+Shift"`, `"Ctrl+Space"`, `"CapsLock"`).
    pub fn render(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.sup {
            parts.push("Super");
        }
        if self.key != 0 {
            parts.push(key_name(self.key).unwrap_or("?"));
        }
        parts.join("+")
    }

    /// Friendly display label for UI chips (e.g. `"Alt + Shift"`, `"Caps Lock"`).
    pub fn display_label(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.sup {
            parts.push("Super");
        }
        if self.key != 0 {
            let label = match self.key {
                KEY_CAPSLOCK => "Caps Lock",
                70 => "Scroll Lock",
                104 => "Page Up",
                109 => "Page Down",
                _ => key_name(self.key).unwrap_or("?"),
            };
            parts.push(label);
        }
        parts.join(" + ")
    }
}

impl fmt::Display for LayoutSwitchShortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_presets_and_custom_combos() {
        let alt_shift = LayoutSwitchShortcut::parse("Alt+Shift").unwrap();
        assert!(alt_shift.is_modifier_only());
        assert_eq!(alt_shift.preset_index(), Some(0));
        assert_eq!(alt_shift.render(), "Alt+Shift");
        assert_eq!(alt_shift.display_label(), "Alt + Shift");

        let ctrl_shift = LayoutSwitchShortcut::parse("Shift+Ctrl").unwrap();
        assert!(ctrl_shift.is_modifier_only());
        assert_eq!(ctrl_shift.preset_index(), Some(1));
        assert_eq!(ctrl_shift.render(), "Ctrl+Shift");

        let super_space = LayoutSwitchShortcut::parse("Win+Space").unwrap();
        assert!(!super_space.is_modifier_only());
        assert_eq!(super_space.preset_index(), Some(2));
        assert_eq!(super_space.render(), "Super+Space");

        let caps = LayoutSwitchShortcut::parse("Caps Lock").unwrap();
        assert!(caps.is_caps_lock());
        assert_eq!(caps.preset_index(), Some(3));
        assert_eq!(caps.render(), "CapsLock");
        assert_eq!(caps.display_label(), "Caps Lock");

        let ctrl_space = LayoutSwitchShortcut::parse("Ctrl+Space").unwrap();
        assert_eq!(ctrl_space.preset_index(), Some(4));
        assert_eq!(ctrl_space.render(), "Ctrl+Space");

        let custom_mod = LayoutSwitchShortcut::parse("Ctrl+Alt").unwrap();
        assert!(custom_mod.is_modifier_only());
        assert_eq!(custom_mod.preset_index(), None);

        let custom_key = LayoutSwitchShortcut::parse("Ctrl+Alt+L").unwrap();
        assert!(!custom_key.is_modifier_only());
        assert_eq!(custom_key.preset_index(), None);
        assert_eq!(custom_key.render(), "Ctrl+Alt+L");

        let f12 = LayoutSwitchShortcut::parse("F12").unwrap();
        assert_eq!(f12.key, 88);
        assert_eq!(f12.modifier_count(), 0);
    }

    #[test]
    fn rejects_invalid_and_typing_unsafe_combos() {
        assert_eq!(LayoutSwitchShortcut::parse(""), None);
        assert_eq!(LayoutSwitchShortcut::parse("none"), None);
        assert_eq!(LayoutSwitchShortcut::parse("Off"), None);
        // Single modifiers alone are rejected.
        assert_eq!(LayoutSwitchShortcut::parse("Alt"), None);
        assert_eq!(LayoutSwitchShortcut::parse("Ctrl"), None);
        assert_eq!(LayoutSwitchShortcut::parse("Shift"), None);
        assert_eq!(LayoutSwitchShortcut::parse("Super"), None);
        // Plain typing keys and Shift+letter are rejected.
        assert_eq!(LayoutSwitchShortcut::parse("A"), None);
        assert_eq!(LayoutSwitchShortcut::parse("Space"), None);
        assert_eq!(LayoutSwitchShortcut::parse("Shift+A"), None);
        assert_eq!(LayoutSwitchShortcut::parse("Shift+1"), None);
        // Shift+Space is allowed.
        assert!(LayoutSwitchShortcut::parse("Shift+Space").is_some());
    }

    #[test]
    fn legacy_switch_names_parse() {
        assert_eq!(
            LayoutSwitchShortcut::parse("alt_shift"),
            LayoutSwitchShortcut::parse("Alt+Shift")
        );
        assert_eq!(
            LayoutSwitchShortcut::parse("ctrl_shift"),
            LayoutSwitchShortcut::parse("Ctrl+Shift")
        );
        assert_eq!(
            LayoutSwitchShortcut::parse("win_space"),
            LayoutSwitchShortcut::parse("Super+Space")
        );
        assert_eq!(
            LayoutSwitchShortcut::parse("caps"),
            LayoutSwitchShortcut::parse("CapsLock")
        );
        assert_eq!(
            LayoutSwitchShortcut::parse("ctrl_space"),
            LayoutSwitchShortcut::parse("Ctrl+Space")
        );
    }
}
