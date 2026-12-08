//! Key geometry (evdev codes, widths in key units) and labels for the layouts FavorOS ships.
//! Labels only decorate the keys: the compositor's xkb keymap decides the typed character.

use crate::KeyCap;

/// Character keys per row: evdev codes.
const CHAR_ROWS: [&[i32]; 4] = [
    &[41, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
    &[16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 43],
    &[30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40],
    &[44, 45, 46, 47, 48, 49, 50, 51, 52, 53],
];

struct Labels {
    base: [&'static str; 4],
    shift: [&'static str; 4],
}

const US: Labels = Labels {
    base: ["`1234567890-=", "qwertyuiop[]\\", "asdfghjkl;'", "zxcvbnm,./"],
    shift: ["~!@#$%^&*()_+", "QWERTYUIOP{}|", "ASDFGHJKL:\"", "ZXCVBNM<>?"],
};
const RU: Labels = Labels {
    base: ["ё1234567890-=", "йцукенгшщзхъ\\", "фывапролджэ", "ячсмитьбю."],
    shift: ["Ё!\"№;%:?*()_+", "ЙЦУКЕНГШЩЗХЪ/", "ФЫВАПРОЛДЖЭ", "ЯЧСМИТЬБЮ,"],
};
const UA: Labels = Labels {
    base: ["'1234567890-=", "йцукенгшщзхї\\", "фівапролджє", "ячсмитьбю."],
    shift: ["₴!\"№;%:?*()_+", "ЙЦУКЕНГШЩЗХЇ/", "ФІВАПРОЛДЖЄ", "ЯЧСМИТЬБЮ,"],
};

fn labels(short: &str) -> &'static Labels {
    match short {
        "ru" => &RU,
        "ua" | "uk" => &UA,
        _ => &US,
    }
}

pub fn display_name(short: &str) -> String {
    match short {
        "us" | "" => "EN".into(),
        "ua" => "UA".into(),
        s => s.to_uppercase(),
    }
}

fn cap(code: i32, base: &str, shift: &str, row: i32, x: f32, w: f32, kind: i32, icon: &str) -> KeyCap {
    KeyCap { code, base: base.into(), shift: shift.into(), row, x, w, kind, icon: icon.into() }
}

/// All keys for `short` (xkb layout name), total width in units and row count.
pub fn build(short: &str) -> (Vec<KeyCap>, f32, i32) {
    let l = labels(short);
    let mut keys = Vec::new();
    let put_chars = |row: usize, mut x: f32, keys: &mut Vec<KeyCap>| -> f32 {
        let base: Vec<char> = l.base[row].chars().collect();
        let shift: Vec<char> = l.shift[row].chars().collect();
        for (i, code) in CHAR_ROWS[row].iter().enumerate() {
            let b = base.get(i).map(|c| c.to_string()).unwrap_or_default();
            let s = shift.get(i).map(|c| c.to_string()).unwrap_or_default();
            // Letters show one case at a time; symbols keep their own shifted glyph.
            keys.push(cap(*code, &b, &s, row as i32, x, 1.0, 0, ""));
            x += 1.0;
        }
        x
    };
    // Row 0: ` 1 … = ⌫
    let x = put_chars(0, 0.0, &mut keys);
    keys.push(cap(14, "⌫", "", 0, x, 2.0, 2, ""));
    // Row 1: ⇥ q … \
    keys.push(cap(15, "⇥", "", 1, 0.0, 1.5, 2, ""));
    let x = put_chars(1, 1.5, &mut keys);
    if let Some(k) = keys.last_mut() {
        k.w = 1.5;
    }
    let _ = x;
    // Row 2: Esc a … ' ↵
    keys.push(cap(1, "Esc", "", 2, 0.0, 1.75, 2, ""));
    let x = put_chars(2, 1.75, &mut keys);
    keys.push(cap(28, "↵", "", 2, x, 15.0 - x, 2, ""));
    // Row 3: ⇧ z … / ⇧
    keys.push(cap(42, "⇧", "", 3, 0.0, 2.25, 1, ""));
    let x = put_chars(3, 2.25, &mut keys);
    keys.push(cap(54, "⇧", "", 3, x, 15.0 - x, 1, ""));
    // Row 4: Ctrl Win Alt 🌐 space ← ↓ ↑ → hide
    let mut x = 0.0;
    for (code, label, w, kind, icon) in [
        (29, "Ctrl", 1.5, 1, ""),
        (125, "Win", 1.25, 1, ""),
        (56, "Alt", 1.25, 1, ""),
        (0, "", 1.25, 4, ""),
        (57, "", 4.25, 3, ""),
        (105, "", 1.0, 2, "back"),
        (108, "", 1.0, 2, "down"),
        (103, "", 1.0, 2, "up"),
        (106, "", 1.0, 2, "forward"),
        (0, "", 1.5, 5, "hide"),
    ] {
        keys.push(cap(code, label, "", 4, x, w, kind, icon));
        x += w;
    }
    (keys, 15.0, 5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_fill_the_board_and_labels_match_codes() {
        for short in ["us", "ru", "ua", "de"] {
            let (keys, units, rows) = build(short);
            assert_eq!(rows, 5);
            for r in 0..5 {
                let right = keys.iter().filter(|k| k.row == r).map(|k| k.x + k.w).fold(0.0f32, f32::max);
                assert!((right - units).abs() < 1e-3, "{short} row {r} ends at {right}");
            }
            assert!(keys.iter().filter(|k| k.kind == 0).all(|k| !k.base.is_empty()), "{short}");
        }
        let (ru, _, _) = build("ru");
        assert_eq!(ru.iter().find(|k| k.code == 16).unwrap().base, "й");
        assert_eq!(display_name("us"), "EN");
    }
}
