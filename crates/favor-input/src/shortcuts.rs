//! System keyboard shortcuts shared by `favor-dwm` (which intercepts them globally) and
//! `favor-shell` (which shows and edits them). Stored in `<FAVOR_ROOT>/system/shortcuts.conf`
//! as `action = Combo` lines, e.g. `overview = Super`, `terminal = Ctrl+Alt+T`.
//!
//! Combos use physical evdev keys, so they work the same in every keyboard layout.

use std::path::{Path, PathBuf};

/// Every action with its default combo and Russian label, in the order shown in Settings.
/// Use [`action_label`] for the label in the current language.
pub const ACTIONS: &[(&str, &str, &str)] = &[
    ("overview", "Super", "Обзор окон и рабочих столов"),
    ("launcher", "Super+A", "Все программы"),
    ("explorer", "Super+E", "Проводник"),
    ("settings", "Super+I", "Параметры"),
    ("terminal", "Ctrl+Alt+T", "Терминал"),
    ("taskmgr", "Ctrl+Shift+Escape", "Диспетчер задач"),
    ("run", "Super+R", "Выполнить"),
    ("lock", "Super+L", "Заблокировать экран"),
    ("desktop", "Super+D", "Показать рабочий стол"),
    ("switch_window", "Alt+Tab", "Переключить окно"),
    ("close", "Alt+F4", "Закрыть окно"),
    ("maximize", "Super+Up", "Развернуть окно"),
    ("restore", "Super+Down", "Восстановить / свернуть окно"),
    ("snap_left", "Super+Left", "Окно в левую половину"),
    ("snap_right", "Super+Right", "Окно в правую половину"),
    ("ws_prev", "Ctrl+Super+Left", "Предыдущий рабочий стол"),
    ("ws_next", "Ctrl+Super+Right", "Следующий рабочий стол"),
    ("ws_1", "Super+1", "Рабочий стол 1"),
    ("ws_2", "Super+2", "Рабочий стол 2"),
    ("ws_3", "Super+3", "Рабочий стол 3"),
    ("ws_4", "Super+4", "Рабочий стол 4"),
    ("move_ws_prev", "Shift+Super+Left", "Перенести окно на предыдущий стол"),
    ("move_ws_next", "Shift+Super+Right", "Перенести окно на следующий стол"),
    ("layout_next", "Super+Space", "Следующая раскладка"),
    ("screenshot", "Print", "Снимок экрана"),
    ("notifications", "Super+N", "Центр уведомлений"),
    ("power", "Ctrl+Alt+Delete", "Меню питания"),
    ("magnifier", "Alt+Super+8", "Экранная лупа"),
    ("zoom_in", "Alt+Super+Equal", "Лупа: увеличить"),
    ("zoom_out", "Alt+Super+Minus", "Лупа: уменьшить"),
    ("clipboard", "Super+V", "История буфера обмена"),
    ("emoji", "Super+Period", "Эмодзи и символы"),
];

/// English and Ukrainian labels for [`ACTIONS`] (same order): `(action, en, uk)`.
const ACTION_LABELS: &[(&str, &str, &str)] = &[
    ("overview", "Overview of windows and desktops", "Огляд вікон і робочих столів"),
    ("launcher", "All apps", "Усі програми"),
    ("explorer", "File Explorer", "Провідник"),
    ("settings", "Settings", "Параметри"),
    ("terminal", "Terminal", "Термінал"),
    ("taskmgr", "Task Manager", "Диспетчер завдань"),
    ("run", "Run", "Виконати"),
    ("lock", "Lock screen", "Заблокувати екран"),
    ("desktop", "Show desktop", "Показати робочий стіл"),
    ("switch_window", "Switch window", "Перемкнути вікно"),
    ("close", "Close window", "Закрити вікно"),
    ("maximize", "Maximize window", "Розгорнути вікно"),
    ("restore", "Restore / minimize window", "Відновити / згорнути вікно"),
    ("snap_left", "Snap window to left half", "Вікно в ліву половину"),
    ("snap_right", "Snap window to right half", "Вікно в праву половину"),
    ("ws_prev", "Previous desktop", "Попередній робочий стіл"),
    ("ws_next", "Next desktop", "Наступний робочий стіл"),
    ("ws_1", "Desktop 1", "Робочий стіл 1"),
    ("ws_2", "Desktop 2", "Робочий стіл 2"),
    ("ws_3", "Desktop 3", "Робочий стіл 3"),
    ("ws_4", "Desktop 4", "Робочий стіл 4"),
    ("move_ws_prev", "Move window to previous desktop", "Перенести вікно на попередній стіл"),
    ("move_ws_next", "Move window to next desktop", "Перенести вікно на наступний стіл"),
    ("layout_next", "Next keyboard layout", "Наступна розкладка"),
    ("screenshot", "Screenshot", "Знімок екрана"),
    ("notifications", "Notification center", "Центр сповіщень"),
    ("power", "Power menu", "Меню живлення"),
    ("magnifier", "Magnifier", "Екранна лупа"),
    ("zoom_in", "Magnifier: zoom in", "Лупа: збільшити"),
    ("zoom_out", "Magnifier: zoom out", "Лупа: зменшити"),
    ("clipboard", "Clipboard history", "Історія буфера обміну"),
    ("emoji", "Emoji and symbols", "Емодзі та символи"),
];

/// Label of an action in the current interface language (`None` for an unknown action).
/// Resolved on every call, so a language switch applies immediately.
pub fn action_label(action: &str) -> Option<&'static str> {
    let ru = ACTIONS.iter().find(|(a, _, _)| *a == action)?.2;
    let (en, uk) = ACTION_LABELS
        .iter()
        .find(|(a, _, _)| *a == action)
        .map(|(_, en, uk)| (*en, *uk))
        .unwrap_or((ru, ru));
    Some(favor_config::i18n::pick(ru, en, uk))
}

/// Hardware keys with fixed meaning (not user-editable).
pub const FIXED_KEYS: &[(u16, &str)] = &[
    (113, "vol_mute"),
    (114, "vol_down"),
    (115, "vol_up"),
    (224, "bright_down"),
    (225, "bright_up"),
    (228, "kbd_light_toggle"),
    (229, "kbd_light_down"),
    (230, "kbd_light_up"),
    (116, "power"),
    (142, "sleep"),
    (164, "media_play"),
    (163, "media_next"),
    (165, "media_prev"),
];

pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;

/// A key combination: modifier flags + one non-modifier evdev key (0 = bare Super).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Combo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub sup: bool,
    pub key: u16,
}

impl Combo {
    pub fn parse(s: &str) -> Option<Self> {
        let mut c = Combo::default();
        let parts: Vec<&str> = s.split('+').map(|p| p.trim()).filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return None;
        }
        for (i, p) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            match p.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => c.ctrl = true,
                "alt" => c.alt = true,
                "shift" => c.shift = true,
                "super" | "win" | "meta" => c.sup = true,
                other if last => c.key = key_code(other)?,
                _ => return None,
            }
        }
        // A combo needs a real key, except the bare "Super" tap.
        if c.key == 0 && !(c.sup && !c.ctrl && !c.alt && !c.shift) {
            return None;
        }
        Some(c)
    }

    /// Human-readable form, e.g. `Ctrl+Super+Left` (also via `Display`).
    pub fn render(&self) -> String {
        let mut v: Vec<String> = Vec::new();
        if self.ctrl {
            v.push("Ctrl".into());
        }
        if self.alt {
            v.push("Alt".into());
        }
        if self.shift {
            v.push("Shift".into());
        }
        if self.sup {
            v.push("Super".into());
        }
        if self.key != 0 {
            v.push(key_name(self.key).unwrap_or("?").to_string());
        }
        v.join("+")
    }
}

/// Canonical names for evdev key codes used in combos.
const KEY_NAMES: &[(u16, &str)] = &[
    (1, "Escape"), (2, "1"), (3, "2"), (4, "3"), (5, "4"), (6, "5"), (7, "6"), (8, "7"),
    (9, "8"), (10, "9"), (11, "0"), (12, "Minus"), (13, "Equal"), (14, "Backspace"), (15, "Tab"),
    (16, "Q"), (17, "W"), (18, "E"), (19, "R"), (20, "T"), (21, "Y"), (22, "U"), (23, "I"),
    (24, "O"), (25, "P"), (26, "BracketLeft"), (27, "BracketRight"), (28, "Enter"),
    (30, "A"), (31, "S"), (32, "D"), (33, "F"), (34, "G"), (35, "H"), (36, "J"), (37, "K"),
    (38, "L"), (39, "Semicolon"), (40, "Apostrophe"), (41, "Grave"), (43, "Backslash"),
    (44, "Z"), (45, "X"), (46, "C"), (47, "V"), (48, "B"), (49, "N"), (50, "M"), (51, "Comma"),
    (52, "Period"), (53, "Slash"), (57, "Space"),
    (59, "F1"), (60, "F2"), (61, "F3"), (62, "F4"), (63, "F5"), (64, "F6"), (65, "F7"),
    (66, "F8"), (67, "F9"), (68, "F10"), (87, "F11"), (88, "F12"),
    (99, "Print"), (102, "Home"), (103, "Up"), (104, "PageUp"), (105, "Left"), (106, "Right"),
    (107, "End"), (108, "Down"), (109, "PageDown"), (110, "Insert"), (111, "Delete"),
];

pub fn key_code(name: &str) -> Option<u16> {
    let n = name.to_ascii_lowercase();
    let alias = match n.as_str() {
        "esc" => "escape",
        "return" => "enter",
        "del" => "delete",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        "prtsc" | "printscreen" | "sysrq" => "print",
        other => other,
    };
    KEY_NAMES
        .iter()
        .find(|(_, k)| k.eq_ignore_ascii_case(alias))
        .map(|(c, _)| *c)
}

pub fn key_name(code: u16) -> Option<&'static str> {
    KEY_NAMES.iter().find(|(c, _)| *c == code).map(|(_, n)| *n)
}

pub fn is_modifier(code: u16) -> bool {
    matches!(code, 29 | 97 | 56 | 100 | 42 | 54 | KEY_LEFTMETA | KEY_RIGHTMETA)
}

/// The configured shortcut table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcuts {
    /// (action, combo) — `None` means the action is disabled.
    pub binds: Vec<(String, Option<Combo>)>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self {
            binds: ACTIONS
                .iter()
                .map(|(a, c, _)| (a.to_string(), Combo::parse(c)))
                .collect(),
        }
    }
}

impl Shortcuts {
    pub fn path(favor_root: &Path) -> PathBuf {
        favor_root.join("system").join("shortcuts.conf")
    }

    pub fn parse(raw: &str) -> Self {
        let mut s = Self::default();
        for line in raw.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((a, c)) = line.split_once('=') else { continue };
            let (a, c) = (a.trim(), c.trim());
            if let Some(slot) = s.binds.iter_mut().find(|(x, _)| x == a) {
                slot.1 = if c.is_empty() || c.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Combo::parse(c).or(slot.1)
                };
            }
        }
        s
    }

    pub fn load(favor_root: &Path) -> Self {
        std::fs::read_to_string(Self::path(favor_root))
            .map(|s| Self::parse(&s))
            .unwrap_or_default()
    }

    pub fn serialize(&self) -> String {
        let mut out = String::from("# FavorOS keyboard shortcuts (action = combo, empty = off)\n");
        for (a, c) in &self.binds {
            out.push_str(&format!(
                "{a} = {}\n",
                c.map(|c| c.to_string()).unwrap_or_default()
            ));
        }
        out
    }

    pub fn get(&self, action: &str) -> Option<Combo> {
        self.binds.iter().find(|(a, _)| a == action).and_then(|(_, c)| *c)
    }

    pub fn set(&mut self, action: &str, combo: Option<Combo>) {
        // One combo -> one action: unbind any other action using the same combo.
        if let Some(c) = combo {
            for (a, slot) in self.binds.iter_mut() {
                if a != action && *slot == Some(c) {
                    *slot = None;
                }
            }
        }
        if let Some(slot) = self.binds.iter_mut().find(|(a, _)| a == action) {
            slot.1 = combo;
        }
    }

    /// Action bound to exactly this combination.
    pub fn lookup(&self, combo: Combo) -> Option<&str> {
        self.binds
            .iter()
            .find(|(_, c)| *c == Some(combo))
            .map(|(a, _)| a.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_roundtrip_and_lookup() {
        let c = Combo::parse("Ctrl+Alt+T").unwrap();
        assert_eq!(c.to_string(), "Ctrl+Alt+T");
        assert_eq!(Combo::parse("Super").unwrap().key, 0);
        assert!(Combo::parse("Ctrl").is_none());
        let mut s = Shortcuts::default();
        assert_eq!(s.lookup(c), Some("terminal"));
        s.set("explorer", Some(c));
        assert_eq!(s.lookup(c), Some("explorer"));
        assert_eq!(s.get("terminal"), None);
        assert_eq!(Shortcuts::parse(&s.serialize()), s);
    }

    #[test]
    fn every_action_has_translations() {
        for (a, _, _) in ACTIONS {
            assert!(ACTION_LABELS.iter().any(|(x, _, _)| x == a), "no en/uk label for {a}");
        }
        assert_eq!(ACTION_LABELS.len(), ACTIONS.len());
        assert_eq!(action_label("nope"), None);
    }
}

impl std::fmt::Display for Combo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.render())
    }
}
