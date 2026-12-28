//! Keys, the mouse and a gamepad as fingers: the layout of one Android game.
//!
//! The game bar edits it, `favor-droid touch` keeps it, and Android's window service gets it as
//! the plain text described in `hwcomposer/touchmap.h`. Places and sizes are parts of the window,
//! codes are those of `linux/input-event-codes.h`.

use serde::{Deserialize, Serialize};

use crate::i18n::pick;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
const PAD_A: u16 = 0x130;
const PAD_B: u16 = 0x131;
const PAD_X: u16 = 0x133;
const PAD_Y: u16 = 0x134;
const PAD_LB: u16 = 0x136;
const PAD_RB: u16 = 0x137;
const PAD_LT: u16 = 0x138;
const PAD_RT: u16 = 0x139;

const MAX_CONTROLS: usize = 48;
const MAX_KEYS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A finger while the key is held.
    #[default]
    Tap,
    /// A finger again and again while the key is held.
    Turbo,
    /// One stroke.
    Swipe,
    /// The stick on the screen; its keys are up, down, left, right.
    Stick,
    /// Turning the view with the mouse.
    Look,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadStick {
    #[default]
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Control {
    pub kind: Kind,
    pub x: f32,
    pub y: f32,
    /// Stick: how far the finger goes, a part of the window's shorter side. Look: of the window.
    #[serde(default)]
    pub r: f32,
    #[serde(default)]
    pub dx: f32,
    #[serde(default)]
    pub dy: f32,
    #[serde(default)]
    pub ms: u32,
    #[serde(default)]
    pub speed: f32,
    #[serde(default)]
    pub pad: PadStick,
    #[serde(default)]
    pub keys: Vec<u16>,
}

impl Control {
    /// A new one, ready to use but for its keys.
    pub fn new(kind: Kind, x: f32, y: f32) -> Self {
        let c = Self { kind, x, y, ..Default::default() };
        match kind {
            Kind::Tap => c,
            Kind::Turbo => Self { ms: 100, ..c },
            Kind::Swipe => Self { dy: -0.2, ms: 120, ..c },
            Kind::Stick => Self { r: 0.12, pad: PadStick::Left, keys: vec![17, 31, 30, 32], ..c },
            Kind::Look => Self { r: 0.22, speed: 1.0, pad: PadStick::Right, ..c },
        }
    }

    fn with(mut self, keys: &[u16]) -> Self {
        self.keys = keys.to_vec();
        self
    }

    /// What is written on it.
    pub fn label(&self) -> String {
        match self.kind {
            Kind::Look => pick("Мышь", "Mouse", "Миша").to_string(),
            Kind::Stick => self.keys.iter().filter(|k| **k != 0).map(|k| key_label(*k)).collect::<Vec<_>>().join(" "),
            _ => self.keys.iter().take(2).map(|k| key_label(*k)).collect::<Vec<_>>().join(" / "),
        }
    }
}

fn yes() -> bool {
    true
}
fn mouse_key() -> u16 {
    41
}
fn pause_key() -> u16 {
    68
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    #[serde(default)]
    pub enabled: bool,
    /// Keys are written over the game where its buttons are.
    #[serde(default = "yes")]
    pub hints: bool,
    /// Gives the mouse to the view and takes it back.
    #[serde(default = "mouse_key")]
    pub mouse_key: u16,
    /// Turns the controls off and on, to type.
    #[serde(default = "pause_key")]
    pub pause_key: u16,
    #[serde(default)]
    pub controls: Vec<Control>,
}

impl Default for Layout {
    fn default() -> Self {
        Self { enabled: false, hints: true, mouse_key: mouse_key(), pause_key: pause_key(), controls: Vec::new() }
    }
}

/// Ready layouts to start from: the buttons then go where the game has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Shooter,
    Action,
    Racing,
    Arcade,
}

impl Preset {
    pub const ALL: [Self; 4] = [Self::Shooter, Self::Action, Self::Racing, Self::Arcade];

    pub fn controls(self) -> Vec<Control> {
        let tap = |x, y, keys: &[u16]| Control::new(Kind::Tap, x, y).with(keys);
        let stick = Control::new(Kind::Stick, 0.16, 0.72);
        match self {
            Self::Shooter => vec![
                stick,
                Control::new(Kind::Look, 0.62, 0.42),
                tap(0.86, 0.66, &[BTN_LEFT, PAD_RT]),
                tap(0.93, 0.48, &[BTN_RIGHT, PAD_LT]),
                tap(0.94, 0.80, &[57, PAD_A]),
                tap(0.86, 0.88, &[46, PAD_B]),
                tap(0.76, 0.88, &[19, PAD_X]),
                tap(0.70, 0.60, &[33, PAD_Y]),
                tap(0.44, 0.92, &[2, PAD_LB]),
                tap(0.54, 0.92, &[3, PAD_RB]),
            ],
            Self::Action => vec![
                stick,
                tap(0.90, 0.82, &[57, PAD_A]),
                tap(0.78, 0.86, &[16, PAD_X]),
                tap(0.80, 0.68, &[18, PAD_Y]),
                tap(0.91, 0.60, &[19, PAD_B]),
                tap(0.68, 0.88, &[33, PAD_RB]),
            ],
            Self::Racing => vec![
                tap(0.10, 0.78, &[30, 105, 0x222]),
                tap(0.24, 0.78, &[32, 106, 0x223]),
                tap(0.90, 0.72, &[17, 103, PAD_RT]),
                tap(0.76, 0.82, &[31, 108, PAD_LT]),
                tap(0.90, 0.46, &[57, PAD_A]),
            ],
            Self::Arcade => vec![
                Control { keys: vec![103, 108, 105, 106], ..stick },
                tap(0.90, 0.78, &[57, PAD_A]),
                tap(0.78, 0.86, &[45, PAD_X]),
            ],
        }
    }
}

/// The name of a key as people know it, whatever the layout of the keyboard is.
pub fn key_label(code: u16) -> String {
    const ROWS: [(u16, &str); 6] = [
        (2, "1234567890-="),
        (16, "QWERTYUIOP[]"),
        (30, "ASDFGHJKL;'`"),
        (43, "\\ZXCVBNM,./"),
        (71, "789-456+1230."),
        (0, ""),
    ];
    let s = match code {
        BTN_LEFT => pick("ЛКМ", "LMB", "ЛКМ"),
        BTN_RIGHT => pick("ПКМ", "RMB", "ПКМ"),
        0x112 => pick("СКМ", "MMB", "СКМ"),
        0x113 | 0x116 => "M4",
        0x114 | 0x115 => "M5",
        14 => "⌫",
        15 => "Tab",
        28 | 96 => "Enter",
        29 | 97 => "Ctrl",
        42 | 54 => "Shift",
        55 => "Num*",
        56 | 100 => "Alt",
        57 => pick("Пробел", "Space", "Пробіл"),
        58 => "Caps",
        69 => "NumLock",
        98 => "Num/",
        102 => "Home",
        103 => "↑",
        104 => "PgUp",
        105 => "←",
        106 => "→",
        107 => "End",
        108 => "↓",
        109 => "PgDn",
        110 => "Ins",
        111 => "Del",
        PAD_A => "Ⓐ",
        PAD_B => "Ⓑ",
        PAD_X => "Ⓧ",
        PAD_Y => "Ⓨ",
        PAD_LB => "LB",
        PAD_RB => "RB",
        PAD_LT => "LT",
        PAD_RT => "RT",
        0x13a => "Select",
        0x13b => "Start",
        0x13d => "L3",
        0x13e => "R3",
        0x220 => "✚↑",
        0x221 => "✚↓",
        0x222 => "✚←",
        0x223 => "✚→",
        _ => "",
    };
    if !s.is_empty() {
        return s.to_string();
    }
    match code {
        59..=68 => return format!("F{}", code - 58),
        87 | 88 => return format!("F{}", code - 76),
        _ => {}
    }
    for (first, row) in ROWS {
        if let Some(c) = code.checked_sub(first).and_then(|i| row.chars().nth(i as usize)) {
            return if first == 71 { format!("Num{c}") } else { c.to_string() };
        }
    }
    format!("#{code}")
}

/// Keys a layout may use: Escape stays «back», the Windows keys and the guide button the system's.
pub fn usable(code: u16) -> bool {
    !matches!(code, 0 | 1 | 125 | 126 | 0x13c) && code < 0x230
}

impl Layout {
    /// Everything within its bounds, whoever wrote it.
    pub fn checked(mut self) -> Self {
        let part = |v: f32, low: f32, high: f32| if v.is_finite() { v.clamp(low, high) } else { low };
        self.controls.truncate(MAX_CONTROLS);
        for c in &mut self.controls {
            c.x = part(c.x, 0.0, 1.0);
            c.y = part(c.y, 0.0, 1.0);
            c.dx = part(c.dx, -1.0, 1.0);
            c.dy = part(c.dy, -1.0, 1.0);
            c.ms = c.ms.clamp(30, 2000);
            c.speed = part(c.speed, 0.1, 5.0);
            c.r = if c.kind == Kind::Look { part(c.r, 0.05, 0.5) } else { part(c.r, 0.03, 0.4) };
            if c.kind == Kind::Stick {
                c.keys.resize(4, 0);
                c.keys.iter_mut().filter(|k| !usable(**k)).for_each(|k| *k = 0);
            } else {
                c.keys.retain(|k| usable(*k));
                c.keys.truncate(MAX_KEYS);
            }
        }
        self
    }

    /// What Android's window service reads; empty when the layout is off.
    pub fn compile(&self) -> String {
        use std::fmt::Write;
        let me = self.clone().checked();
        let mut out = String::new();
        if !me.enabled {
            return out;
        }
        for c in &me.controls {
            let keys = c.keys.iter().map(u16::to_string).collect::<Vec<_>>();
            if keys.is_empty() && c.kind != Kind::Look {
                continue;
            }
            let (x, y, pad) = (c.x, c.y, c.pad as u8);
            let _ = match c.kind {
                Kind::Tap => writeln!(out, "tap\t{x:.4}\t{y:.4}\t{}", keys.join(",")),
                Kind::Turbo => writeln!(out, "turbo\t{x:.4}\t{y:.4}\t{}\t{}", c.ms, keys.join(",")),
                Kind::Swipe => writeln!(out, "swipe\t{x:.4}\t{y:.4}\t{:.4}\t{:.4}\t{}\t{}", c.dx, c.dy, c.ms, keys.join(",")),
                Kind::Stick => writeln!(out, "stick\t{x:.4}\t{y:.4}\t{:.4}\t{}\t{pad}", c.r, keys.join("\t")),
                Kind::Look => writeln!(out, "look\t{x:.4}\t{y:.4}\t{:.4}\t{:.3}\t{pad}", c.r, c.speed),
            };
            if me.hints && c.kind != Kind::Look {
                let _ = writeln!(out, "hint\t{x:.4}\t{y:.4}\t{}", c.label());
            }
        }
        if !out.is_empty() {
            let _ = writeln!(out, "mouse\t{}\npause\t{}", me.mouse_key, me.pause_key);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_names() {
        for (code, name) in [(17, "W"), (30, "A"), (2, "1"), (11, "0"), (44, "Z"), (59, "F1"), (68, "F10"), (88, "F12"), (41, "`"), (82, "Num0")] {
            assert_eq!(key_label(code), name, "{code}");
        }
        assert_eq!(key_label(200), "#200");
    }

    #[test]
    fn a_layout_becomes_text() {
        let mut l = Layout { controls: Preset::Shooter.controls(), ..Default::default() };
        assert_eq!(l.compile(), "");
        l.enabled = true;
        let text = l.compile();
        assert!(text.starts_with("stick\t0.1600\t0.7200\t0.1200\t17\t31\t30\t32\t1\nhint\t0.1600\t0.7200\tW S A D\n"), "{text}");
        assert!(text.contains("look\t0.6200\t0.4200\t0.2200\t1.000\t2\n"));
        assert!(text.contains("tap\t0.8600\t0.6600\t272,313\n"));
        assert!(text.ends_with("mouse\t41\npause\t68\n"));
        l.hints = false;
        assert!(!l.compile().contains("hint"));
    }

    #[test]
    fn a_strange_layout_is_put_right() {
        let bad = Control { x: f32::NAN, y: 7.0, ms: 0, keys: vec![1, 0, 30, 9999], ..Default::default() };
        let stick = Control { kind: Kind::Stick, keys: vec![17], ..Default::default() };
        let l = Layout { controls: vec![bad, stick], ..Default::default() }.checked();
        assert_eq!((l.controls[0].x, l.controls[0].y, l.controls[0].ms), (0.0, 1.0, 30));
        assert_eq!(l.controls[0].keys, [30]);
        assert_eq!(l.controls[1].keys, [17, 0, 0, 0]);
        assert!(Layout { controls: vec![Control::default(); 500], ..Default::default() }.checked().controls.len() <= MAX_CONTROLS);
    }
}
