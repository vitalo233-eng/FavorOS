//! XTerm keyboard encoding (including Russian layout Ctrl/Alt mapping, F1-F12, keypad,
//! APP_CURSOR), xterm mouse reporting (modes 1000/1002/1003/1006), bracketed paste,
//! and focus reporting.

use alacritty_terminal::term::TermMode;

/// Modifier bitmask matching Slint's `KeyboardModifiers`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    /// XTerm CSI modifier parameter: `1 + shift(1) + alt(2) + ctrl(4)`.
    /// Returns `None` when no xterm modifiers are active.
    pub fn xterm_param(self) -> Option<u8> {
        let mut mask = 0u8;
        if self.shift {
            mask |= 1;
        }
        if self.alt {
            mask |= 2;
        }
        if self.ctrl {
            mask |= 4;
        }
        (mask != 0).then_some(1 + mask)
    }
}

/// Maps a Cyrillic letter (Russian ЙЦУКЕН layout) to its physical QWERTY ASCII counterpart,
/// so Ctrl/Alt shortcuts and terminal control codes work regardless of active layout.
pub fn cyrillic_to_latin(c: char) -> Option<char> {
    let lower = c.to_lowercase().next()?;
    let mapped = match lower {
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'х' => '[',
        'ъ' => ']',
        'ф' => 'a',
        'ы' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'ж' => ';',
        'э' => '\'',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        'б' => ',',
        'ю' => '.',
        'ё' => '`',
        _ => return None,
    };
    Some(mapped)
}

/// Normalizes a single-character shortcut key to lowercase Latin (handling Russian layout).
pub fn shortcut_key_latin(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if ch.is_ascii() {
        Some(ch.to_ascii_lowercase())
    } else {
        cyrillic_to_latin(ch)
    }
}

/// Encodes a Slint `KeyEvent` (`text` + `modifiers`) into PTY input bytes according to `mode`.
/// Returns `None` for bare modifier keys or ignored keys.
pub fn encode_key(text: &str, mods: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    if text.is_empty() {
        return None;
    }

    let mut chars = text.chars();
    let first = chars.next()?;
    let single_char = chars.next().is_none();

    if single_char {
        // Ignore bare modifier key presses emitted by Slint.
        if matches!(
            first,
            '\u{0010}'..='\u{0018}' | '\u{F72F}' | '\u{F730}' | '\u{F731}' | '\u{F734}' | '\u{F735}' | '\u{F748}'
        ) {
            return None;
        }

        let app_cursor = mode.contains(TermMode::APP_CURSOR);

        match first {
            // Return / Enter
            '\u{000a}' | '\r' => {
                if mods.alt && !mods.ctrl {
                    return Some(b"\x1b\r".to_vec());
                }
                if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
                    return Some(b"\r\n".to_vec());
                }
                return Some(b"\r".to_vec());
            }
            // Backspace (DEL 0x7f, or BS 0x08 with Ctrl)
            '\u{0008}' => {
                let b = if mods.ctrl { 0x08 } else { 0x7f };
                return Some(if mods.alt { vec![0x1b, b] } else { vec![b] });
            }
            // Tab / Shift+Tab (Backtab)
            '\u{0009}' => {
                if mods.shift {
                    return Some(b"\x1b[Z".to_vec());
                }
                return Some(if mods.alt { b"\x1b\t".to_vec() } else { b"\t".to_vec() });
            }
            '\u{0019}' => return Some(b"\x1b[Z".to_vec()),
            // Escape
            '\u{001b}' => {
                return Some(if mods.alt { b"\x1b\x1b".to_vec() } else { b"\x1b".to_vec() });
            }
            // Delete
            '\u{007f}' => return Some(csi_tilde(3, mods)),
            // Arrows
            '\u{F700}' => return Some(csi_cursor('A', mods, app_cursor)),
            '\u{F701}' => return Some(csi_cursor('B', mods, app_cursor)),
            '\u{F703}' => return Some(csi_cursor('C', mods, app_cursor)),
            '\u{F702}' => return Some(csi_cursor('D', mods, app_cursor)),
            // Home / End
            '\u{F729}' => return Some(csi_cursor('H', mods, app_cursor)),
            '\u{F72B}' => return Some(csi_cursor('F', mods, app_cursor)),
            // Insert / PageUp / PageDown
            '\u{F727}' => return Some(csi_tilde(2, mods)),
            '\u{F72C}' => return Some(csi_tilde(5, mods)),
            '\u{F72D}' => return Some(csi_tilde(6, mods)),
            // F1..F4 (SS3 when unmodified, CSI 1;mod P..S when modified)
            '\u{F704}' => return Some(ss3_or_csi('P', mods)),
            '\u{F705}' => return Some(ss3_or_csi('Q', mods)),
            '\u{F706}' => return Some(ss3_or_csi('R', mods)),
            '\u{F707}' => return Some(ss3_or_csi('S', mods)),
            // F5..F12
            '\u{F708}' => return Some(csi_tilde(15, mods)),
            '\u{F709}' => return Some(csi_tilde(17, mods)),
            '\u{F70A}' => return Some(csi_tilde(18, mods)),
            '\u{F70B}' => return Some(csi_tilde(19, mods)),
            '\u{F70C}' => return Some(csi_tilde(20, mods)),
            '\u{F70D}' => return Some(csi_tilde(21, mods)),
            '\u{F70E}' => return Some(csi_tilde(23, mods)),
            '\u{F70F}' => return Some(csi_tilde(24, mods)),
            _ => {}
        }

        // Ctrl + key combinations (including Russian keyboard layout mapping).
        if mods.ctrl {
            let effective = if first.is_ascii() {
                first
            } else {
                cyrillic_to_latin(first).unwrap_or(first)
            };
            if let Some(ctrl_byte) = ascii_ctrl_byte(effective) {
                return Some(if mods.alt {
                    vec![0x1b, ctrl_byte]
                } else {
                    vec![ctrl_byte]
                });
            }
        }

        // Alt + character -> ESC prefix + character (also map Cyrillic on Alt+letter for readline).
        if mods.alt {
            let effective = cyrillic_to_latin(first)
                .map(|lat| if mods.shift { lat.to_ascii_uppercase() } else { lat })
                .unwrap_or(first);
            let mut out = Vec::with_capacity(5);
            out.push(0x1b);
            let mut buf = [0u8; 4];
            out.extend_from_slice(effective.encode_utf8(&mut buf).as_bytes());
            return Some(out);
        }

        // Application keypad digits/operators when APP_KEYPAD is active and unmodified.
        // Note: regular top-row digits are identical in Slint KeyEvent; keep standard UTF-8
        // so normal typing always works cleanly.
    }

    // Regular UTF-8 text (ASCII, Cyrillic, composed dead keys, IME, emoji).
    if mods.alt {
        let mut out = Vec::with_capacity(1 + text.len());
        out.push(0x1b);
        out.extend_from_slice(text.as_bytes());
        Some(out)
    } else {
        Some(text.as_bytes().to_vec())
    }
}

fn csi_cursor(final_ch: char, mods: Modifiers, app_cursor: bool) -> Vec<u8> {
    if let Some(p) = mods.xterm_param() {
        format!("\x1b[1;{p}{final_ch}").into_bytes()
    } else if app_cursor {
        format!("\x1bO{final_ch}").into_bytes()
    } else {
        format!("\x1b[{final_ch}").into_bytes()
    }
}

fn ss3_or_csi(final_ch: char, mods: Modifiers) -> Vec<u8> {
    if let Some(p) = mods.xterm_param() {
        format!("\x1b[1;{p}{final_ch}").into_bytes()
    } else {
        format!("\x1bO{final_ch}").into_bytes()
    }
}

fn csi_tilde(code: u8, mods: Modifiers) -> Vec<u8> {
    if let Some(p) = mods.xterm_param() {
        format!("\x1b[{code};{p}~").into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn ascii_ctrl_byte(ch: char) -> Option<u8> {
    match ch {
        '@' | ' ' | '2' => Some(0x00),
        'a'..='z' => Some(ch as u8 - b'a' + 1),
        'A'..='Z' => Some(ch as u8 - b'A' + 1),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '/' | '7' => Some(0x1f),
        '8' => Some(0x7f),
        _ => None,
    }
}

/// Mouse button for xterm mouse reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    None,
}

/// Mouse action for xterm mouse reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Move,
}

/// Encodes a mouse event for programs requesting xterm mouse tracking (1000/1002/1003/1006).
/// `col` and `row` are 0-based viewport cell indices.
pub fn encode_mouse(
    button: MouseButton,
    action: MouseAction,
    col: usize,
    row: usize,
    mods: Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    match action {
        MouseAction::Move => {
            if mode.contains(TermMode::MOUSE_MOTION) {
                // Mode 1003 reports all pointer movement.
            } else if mode.contains(TermMode::MOUSE_DRAG) && button != MouseButton::None {
                // Mode 1002 reports movement while a button is held.
            } else {
                return None;
            }
        }
        MouseAction::Press | MouseAction::Release => {}
    }

    let mut cb: u8 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    if action == MouseAction::Move {
        cb |= 32;
    }
    if mods.shift {
        cb |= 4;
    }
    if mods.alt {
        cb |= 8;
    }
    if mods.ctrl {
        cb |= 16;
    }

    let cx = col + 1;
    let cy = row + 1;

    if mode.contains(TermMode::SGR_MOUSE) {
        let suffix = if action == MouseAction::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes());
    }

    // Legacy X10/normal encoding (coordinates clamped to 223).
    let legacy_cb = if action == MouseAction::Release {
        (cb & !3) | 3
    } else {
        cb
    };
    if cx <= 223 && cy <= 223 {
        Some(vec![0x1b, b'[', b'M', legacy_cb + 32, cx as u8 + 32, cy as u8 + 32])
    } else {
        None
    }
}

/// Encodes clipboard text for pasting into the PTY (with bracketed paste if enabled).
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    // Convert CRLF/LF to CR so shells receive standard enter keys.
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // Strip any embedded bracketed-paste end sequence from untrusted clipboard text.
        let safe = normalized.replace("\x1b[201~", "");
        let mut out = Vec::with_capacity(safe.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(safe.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}

/// Encodes window focus gain/loss if `TermMode::FOCUS_IN_OUT` (DEC 1004) is active.
pub fn encode_focus(focused: bool, mode: TermMode) -> Option<&'static [u8]> {
    if mode.contains(TermMode::FOCUS_IN_OUT) {
        Some(if focused { b"\x1b[I" } else { b"\x1b[O" })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_arrows_fkeys_and_modifiers() {
        let normal = TermMode::default();
        let app = normal | TermMode::APP_CURSOR;
        let none = Modifiers::default();
        let ctrl = Modifiers { ctrl: true, ..Default::default() };
        let shift = Modifiers { shift: true, ..Default::default() };
        let alt = Modifiers { alt: true, ..Default::default() };

        assert_eq!(encode_key("\u{F700}", none, normal), Some(b"\x1b[A".to_vec()));
        assert_eq!(encode_key("\u{F748}", none, normal), None, "Back is not a character");
        assert_eq!(encode_key("\u{F700}", none, app), Some(b"\x1bOA".to_vec()));
        assert_eq!(encode_key("\u{F703}", ctrl, normal), Some(b"\x1b[1;5C".to_vec()));
        assert_eq!(encode_key("\u{F700}", alt, normal), Some(b"\x1b[1;3A".to_vec()));
        assert_eq!(encode_key("\u{F704}", none, normal), Some(b"\x1bOP".to_vec()));
        assert_eq!(encode_key("\u{F704}", shift, normal), Some(b"\x1b[1;2P".to_vec()));
        assert_eq!(encode_key("\u{F708}", none, normal), Some(b"\x1b[15~".to_vec()));
        assert_eq!(encode_key("\u{F70F}", ctrl, normal), Some(b"\x1b[24;5~".to_vec()));
        assert_eq!(encode_key("\u{0009}", shift, normal), Some(b"\x1b[Z".to_vec()));
    }

    #[test]
    fn encodes_ctrl_alt_and_russian_layout() {
        let mode = TermMode::default();
        let ctrl = Modifiers { ctrl: true, ..Default::default() };
        let alt = Modifiers { alt: true, ..Default::default() };
        let none = Modifiers::default();

        // Ctrl+C in English and Russian ('с') both send ETX (0x03).
        assert_eq!(encode_key("c", ctrl, mode), Some(vec![0x03]));
        assert_eq!(encode_key("с", ctrl, mode), Some(vec![0x03]));
        // Ctrl+D in Russian ('в') sends EOT (0x04).
        assert_eq!(encode_key("в", ctrl, mode), Some(vec![0x04]));
        // Alt+b in Russian ('и') sends ESC + 'b'.
        assert_eq!(encode_key("и", alt, mode), Some(b"\x1bb".to_vec()));
        // Plain Russian text passes through unmodified as UTF-8.
        assert_eq!(encode_key("привет", none, mode), Some("привет".as_bytes().to_vec()));
    }

    #[test]
    fn encodes_sgr_and_legacy_mouse_and_bracketed_paste() {
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE;
        let none = Modifiers::default();
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Press, 9, 4, none, sgr),
            Some(b"\x1b[<0;10;5M".to_vec())
        );
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Release, 9, 4, none, sgr),
            Some(b"\x1b[<0;10;5m".to_vec())
        );
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Move, 10, 4, none, sgr),
            Some(b"\x1b[<32;11;5M".to_vec())
        );
        assert_eq!(
            encode_mouse(MouseButton::None, MouseAction::Move, 10, 4, none, sgr),
            None
        );

        let pasted = encode_paste("a\nb\x1b[201~c", TermMode::BRACKETED_PASTE);
        assert_eq!(pasted, b"\x1b[200~a\rbc\x1b[201~");
    }
}
