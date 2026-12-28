//! What stands on the keys and where. The letters are read from the key map of the system, so
//! every layout shows what it types. Rows are made to fill the whole width of the screen.

use std::collections::HashMap;

use xkbcommon::xkb;

use crate::KeyCap;

/// Kinds of keys, as `KeyCap::kind`.
pub const LETTER: i32 = 0;
pub const SHIFT: i32 = 1;
pub const ACTION: i32 = 2;
pub const SPACE: i32 = 3;
pub const LANGUAGE: i32 = 4;
pub const HIDE: i32 = 5;
/// `code` is the page.
pub const PAGE: i32 = 6;
/// Typed as text, whatever the layout.
pub const SYMBOL: i32 = 7;
/// Ctrl, Alt and Super wait for the next key.
pub const MODIFIER: i32 = 8;

pub const LETTERS: i32 = 0;
pub const SYMBOLS: i32 = 1;
pub const MORE: i32 = 2;
pub const EMOJI: i32 = 3;
pub const NUMBERS: i32 = 4;

pub const BACKSPACE: i32 = 14;
pub const ENTER: i32 = 28;

/// Narrower than this it is held like a phone.
const WIDE: f32 = 620.0;

/// Characters of one layout: evdev code and level (Shift 1, AltGr 2 and 3).
#[derive(Default)]
pub struct Labels(HashMap<(i32, u32), char>);

impl Labels {
    pub fn read(map: &xkb::Keymap, group: u32) -> Self {
        let mut chars = HashMap::new();
        for code in (2..=13).chain(16..=27).chain(30..=41).chain(43..=53).chain([86]) {
            for level in 0..4 {
                let syms = map.key_get_syms_by_level(xkb::Keycode::new(code as u32 + 8), group, level);
                if let [sym] = syms {
                    if let Some(c) = char::from_u32(xkb::keysym_to_utf32(*sym)).filter(|c| !c.is_control()) {
                        chars.insert((code, level), c);
                    }
                }
            }
        }
        Self(chars)
    }

    /// Before the key map is known.
    pub fn english() -> Self {
        let mut chars = HashMap::new();
        for (row, from) in [("qwertyuiop", 16), ("asdfghjkl", 30), ("zxcvbnm", 44)] {
            for (i, c) in row.chars().enumerate() {
                chars.insert((from + i as i32, 0), c);
                chars.insert((from + i as i32, 1), c.to_ascii_uppercase());
            }
        }
        Self(chars)
    }

    fn at(&self, code: i32, level: u32) -> Option<char> {
        self.0.get(&(code, level)).copied()
    }

    fn letters(&self, codes: impl IntoIterator<Item = i32>) -> Vec<i32> {
        codes.into_iter().filter(|c| self.at(*c, 0).is_some_and(is_letter)).collect()
    }
}

fn is_letter(c: char) -> bool {
    let n = c as u32;
    // Vowel signs of Indic scripts and the like belong to the letters.
    c.is_alphabetic() || (n > 0x2ff && !(0x2000..0x2c00).contains(&n) && !c.is_numeric())
}

/// Letters behind a letter, for the scripts that have them.
fn kin(c: char) -> &'static str {
    match c {
        'a' => "àáâäæãåāăą",
        'c' => "çćčĉ",
        'd' => "ďđð",
        'e' => "èéêëēėęě",
        'g' => "ğģĝ",
        'h' => "ĥ",
        'i' => "ìíîïīįı",
        'j' => "ĵ",
        'k' => "ķ",
        'l' => "łļľĺ",
        'n' => "ñńňņ",
        'o' => "òóôöõøōőœ",
        'r' => "řŕ",
        's' => "ßśšşș",
        't' => "ťțţþ",
        'u' => "ùúûüūůűų",
        'w' => "ŵ",
        'y' => "ýÿŷ",
        'z' => "žźż",
        'е' => "ёє",
        'г' => "ґѓ",
        'и' => "йіѝ",
        'і' => "їи",
        'ь' => "ъ",
        'у' => "ўү",
        'к' => "қќ",
        'н' => "ңњ",
        'о' => "ө",
        'х' => "һ",
        'а' => "ә",
        'ж' => "җ",
        'л' => "љ",
        'д' => "ђ",
        _ => "",
    }
}

fn upper(c: char) -> String {
    if c == 'ß' { "ẞ".into() } else { c.to_uppercase().collect() }
}

/// One row being filled from the left.
struct Row<'a> {
    keys: &'a mut Vec<KeyCap>,
    row: i32,
    x: f32,
}

impl Row<'_> {
    fn put(&mut self, w: f32, cap: KeyCap) {
        self.keys.push(KeyCap { row: self.row, x: self.x, w, ..cap });
        self.x += w;
    }

    fn symbol(&mut self, w: f32, label: char, alts: &str) {
        let alts: String = alts.chars().map(String::from).collect::<Vec<_>>().join(" ");
        self.put(w, KeyCap { kind: SYMBOL, label: label.to_string().into(), alts: alts.into(), ..KeyCap::default() });
    }

    /// The last key takes what is left of the row.
    fn rest(&mut self, units: f32, cap: KeyCap) {
        self.put(units - self.x, cap);
    }
}

fn key(kind: i32, code: i32, label: &str, icon: &str) -> KeyCap {
    KeyCap { kind, code, label: label.into(), icon: icon.into(), ..KeyCap::default() }
}

fn backspace() -> KeyCap {
    key(ACTION, BACKSPACE, "", "backspace")
}

fn enter() -> KeyCap {
    key(ACTION, ENTER, "", "enter")
}

pub struct Page {
    pub keys: Vec<KeyCap>,
    pub units: f32,
    pub rows: i32,
}

pub struct Look<'a> {
    pub labels: &'a Labels,
    /// xkb name of the layout.
    pub short: &'a str,
    /// There is another layout to switch to.
    pub several: bool,
    pub width: f32,
}

impl Look<'_> {
    pub fn wide(&self) -> bool {
        self.width >= WIDE
    }

    pub fn page(&self, page: i32) -> Page {
        match page {
            SYMBOLS => self.symbols(&["1234567890", "@#$_&-+()/", "*\"':;!?"], "=\\<", MORE),
            MORE => self.symbols(&["~`|•√π÷×§∆", "£¢€¥^°={}\\", "%©®™✓[]"], "?123", SYMBOLS),
            NUMBERS => self.numbers(),
            _ => self.letters(),
        }
    }

    fn letter(&self, row: &mut Row<'_>, w: f32, code: i32, hint: Option<char>) {
        let l = self.labels;
        let Some(base) = l.at(code, 0) else { return };
        let shift = l.at(code, 1);
        let mut alts: Vec<char> = hint.into_iter().collect();
        let more = [2, 3].into_iter().filter_map(|level| l.at(code, level)).filter(|c| is_letter(*c) && c.is_lowercase() == base.is_lowercase());
        for c in kin(base).chars().chain(more) {
            // What has a key of its own is not hidden behind another one.
            let own = l.0.iter().any(|((k, level), v)| *v == c && *level == 0 && *k != 41 && (16..=53).contains(k));
            if c != base && !alts.contains(&c) && !own {
                alts.push(c);
            }
        }
        let alts: Vec<String> = alts.into_iter().map(String::from).collect();
        row.put(
            w,
            KeyCap {
                kind: LETTER,
                code,
                label: base.to_string().into(),
                shift: shift.map(String::from).unwrap_or_else(|| upper(base)).into(),
                hint: hint.map(String::from).unwrap_or_default().into(),
                alts: alts.join(" ").into(),
                ..KeyCap::default()
            },
        );
    }

    fn letters(&self) -> Page {
        let l = self.labels;
        let digits: Vec<i32> = l.letters((2..=13).chain([41]));
        // Czech, Thai or Armenian keep letters in the row of digits as well.
        let top = if digits.len() >= 6 { digits } else { Vec::new() };
        let rows = [l.letters(16..=27), l.letters((30..=40).chain([43])), l.letters([86].into_iter().chain(44..=53))];
        let [a, b, c] = [0, 1, 2].map(|i| rows[i].len() as f32);
        let wide = self.wide();
        let units = if wide { (a + 1.5).max(b + 1.75).max(c + 4.0) } else { a.max(b).max(c + 2.5).max(top.len() as f32) }.max(top.len() as f32);
        let mut keys = Vec::new();
        let mut row = 0;
        if !top.is_empty() {
            let mut r = Row { keys: &mut keys, row, x: 0.0 };
            top.iter().for_each(|code| self.letter(&mut r, units / top.len() as f32, *code, None));
            row += 1;
        }
        let hints: [&str; 3] = ["1234567890", "@#$_&-+()/", "*\"':;!?"];
        let hint = |r: usize, i: usize| hints[r].chars().nth(i).map(|c| if c == '$' { self.money() } else { c });

        let mut r = Row { keys: &mut keys, row, x: if wide { 0.0 } else { (units - a) / 2.0 } };
        rows[0].iter().enumerate().for_each(|(i, code)| self.letter(&mut r, 1.0, *code, hint(0, i)));
        if wide {
            r.rest(units, backspace());
        }

        let mut r = Row { keys: &mut keys, row: row + 1, x: if wide { ((units - b - 1.5) / 2.0).clamp(0.0, 0.5) } else { (units - b) / 2.0 } };
        rows[1].iter().enumerate().for_each(|(i, code)| self.letter(&mut r, 1.0, *code, hint(1, i)));
        if wide {
            r.rest(units, enter());
        }

        let mut r = Row { keys: &mut keys, row: row + 2, x: 0.0 };
        let left = if wide { 1.0 } else { (units - c) / 2.0 };
        r.put(left, key(SHIFT, 42, "", "shift"));
        rows[2].iter().enumerate().for_each(|(i, code)| self.letter(&mut r, 1.0, *code, hint(2, i)));
        if wide {
            r.symbol(1.0, ',', "!;'");
            r.symbol(1.0, '.', "?:…");
            r.rest(units, key(SHIFT, 54, "", "shift"));
        } else {
            r.rest(units, backspace());
        }

        let mut r = Row { keys: &mut keys, row: row + 3, x: 0.0 };
        r.put(1.5, key(PAGE, SYMBOLS, "?123", ""));
        if !wide {
            r.symbol(1.0, ',', "!;'");
        }
        if self.several {
            r.put(1.0, key(LANGUAGE, 0, "", "globe"));
        } else if !wide {
            r.put(1.0, key(PAGE, EMOJI, "", "emoji"));
        }
        if wide {
            r.put(1.0, key(PAGE, EMOJI, "", "emoji"));
        }
        self.space_and_end(&mut r, units);
        Page { keys, units, rows: row + 4 }
    }

    /// Space and what stands right of it.
    fn space_and_end(&self, r: &mut Row<'_>, units: f32) {
        if self.wide() {
            r.put(units - r.x - 3.5, key(SPACE, 57, "", ""));
            r.put(1.0, key(ACTION, 105, "", "back"));
            r.put(1.0, key(ACTION, 106, "", "forward"));
            r.rest(units, key(HIDE, 0, "", "hide"));
        } else {
            r.put(units - r.x - 2.5, key(SPACE, 57, "", ""));
            r.symbol(1.0, '.', "?:…");
            r.rest(units, enter());
        }
    }

    fn money(&self) -> char {
        match self.short {
            "ua" | "uk" => '₴',
            "ru" => '₽',
            "gb" => '£',
            "kz" => '₸',
            "tr" => '₺',
            "il" => '₪',
            "in" => '₹',
            "jp" => '¥',
            "kr" => '₩',
            "ge" => '₾',
            "am" => '֏',
            "az" => '₼',
            "de" | "fr" | "es" | "it" | "pt" | "gr" | "fi" | "ee" | "lv" | "lt" | "sk" | "si" | "nl" | "be" | "at" | "hr" | "ie" => '€',
            _ => '$',
        }
    }

    fn symbols(&self, chars: &[&str; 3], other: &str, page: i32) -> Page {
        let wide = self.wide();
        let units = if wide { 11.5 } else { 10.0 };
        let mut keys = Vec::new();
        let mut put = |row: i32, x: f32, text: &str, w: f32| {
            let mut r = Row { keys: &mut keys, row, x };
            for c in text.chars() {
                let c = if c == '$' { self.money() } else { c };
                let alts = match c {
                    '0' => "°∅",
                    '1' => "½⅓¼¹",
                    '2' => "²⅔",
                    '3' => "³¾",
                    '-' => "–—·",
                    '+' => "±",
                    '(' => "[{<",
                    ')' => "]}>",
                    '"' => "«»„“”",
                    '\'' => "‘’‚`",
                    '!' => "¡",
                    '?' => "¿",
                    '#' => "№",
                    '*' => "★†",
                    '&' => "§",
                    '%' => "‰",
                    '=' => "≠≈∞",
                    '/' => "\\|",
                    '$' | '₴' | '₽' | '€' | '£' | '₸' | '₺' | '₪' | '₹' | '₩' | '₾' | '֏' | '₼' | '¥' => "$€₴₽£¥¢",
                    _ => "",
                };
                let alts: String = alts.chars().filter(|a| *a != c).collect();
                r.symbol(w, c, &alts);
            }
        };
        put(0, 0.0, chars[0], 1.0);
        put(1, 0.0, chars[1], 1.0);
        let last = if wide { 1.0 } else { 7.0 / chars[2].chars().count() as f32 };
        put(2, 1.5, chars[2], last);
        let end = 1.5 + chars[2].chars().count() as f32 * last;
        if wide {
            Row { keys: &mut keys, row: 0, x: 10.0 }.rest(units, backspace());
            Row { keys: &mut keys, row: 1, x: 10.0 }.rest(units, enter());
            let mut r = Row { keys: &mut keys, row: 2, x: end };
            r.symbol(1.0, ',', "!;'");
            r.symbol(1.0, '.', "?:…");
            r.rest(units, key(PAGE, page, other, ""));
        } else {
            Row { keys: &mut keys, row: 2, x: end }.rest(units, backspace());
        }
        Row { keys: &mut keys, row: 2, x: 0.0 }.put(1.5, key(PAGE, page, other, ""));
        let mut r = Row { keys: &mut keys, row: 3, x: 0.0 };
        r.put(1.5, key(PAGE, LETTERS, &self.abc(), ""));
        if !wide {
            r.symbol(1.0, ',', "!;'");
        }
        r.put(1.0, key(PAGE, NUMBERS, "12\n34", ""));
        if wide {
            r.put(1.0, key(PAGE, EMOJI, "", "emoji"));
        }
        self.space_and_end(&mut r, units);
        Page { keys, units, rows: 4 }
    }

    /// Large digits, as for a phone number.
    fn numbers(&self) -> Page {
        let mut keys = Vec::new();
        for (row, text) in ["+123", "-456", "*789", "#,0."].iter().enumerate() {
            let mut r = Row { keys: &mut keys, row: row as i32, x: 0.0 };
            for (i, c) in text.chars().enumerate() {
                let alts = match c {
                    '+' => "(",
                    '-' => ")",
                    '*' => "/=",
                    '#' => ":",
                    _ => "",
                };
                r.symbol(if i == 0 { 1.0 } else { 1.7 }, c, alts);
            }
            r.rest(
                7.3,
                match row {
                    0 => backspace(),
                    1 => key(SPACE, 57, "", ""),
                    2 => key(PAGE, LETTERS, &self.abc(), ""),
                    _ => enter(),
                },
            );
        }
        Page { keys, units: 7.3, rows: 4 }
    }

    /// The first letters of the script, on the key that brings the letters back.
    pub fn abc(&self) -> String {
        let q = self.labels.at(16, 0).unwrap_or('q') as u32;
        match q {
            0x370..=0x3ff => "ΑΒΓ",
            0x400..=0x52f => "АБВ",
            0x530..=0x58f => "ԱԲԳ",
            0x590..=0x5ff => "אבג",
            0x600..=0x6ff => "ابت",
            0x900..=0x97f => "कखग",
            0xe00..=0xe7f => "กขค",
            0x10a0..=0x10ff => "აბგ",
            _ => "ABC",
        }
        .into()
    }
}

/// Keys of a computer in the strip above: what a phone never needed.
pub fn tools() -> Vec<KeyCap> {
    let mut keys = Vec::new();
    let mut r = Row { keys: &mut keys, row: 0, x: 0.0 };
    for (kind, code, label, icon) in [
        (ACTION, 1, "Esc", ""),
        (ACTION, 15, "Tab", ""),
        (MODIFIER, 29, "Ctrl", ""),
        (MODIFIER, 125, "Win", ""),
        (MODIFIER, 56, "Alt", ""),
        (ACTION, 105, "", "back"),
        (ACTION, 108, "", "down"),
        (ACTION, 103, "", "up"),
        (ACTION, 106, "", "forward"),
        (ACTION, 102, "Home", ""),
        (ACTION, 107, "End", ""),
        (ACTION, 111, "Del", ""),
    ] {
        r.put(1.0, key(kind, code, label, icon));
    }
    keys
}

/// The language by its own name, on the space bar.
pub fn language(short: &str) -> String {
    match short {
        "" | "us" | "gb" => "English",
        "ru" => "Русский",
        "ua" => "Українська",
        "by" => "Беларуская",
        "kz" => "Қазақша",
        "de" | "at" => "Deutsch",
        "fr" => "Français",
        "es" | "latam" => "Español",
        "it" => "Italiano",
        "pt" | "br" => "Português",
        "pl" => "Polski",
        "cz" => "Čeština",
        "sk" => "Slovenčina",
        "si" => "Slovenščina",
        "hr" => "Hrvatski",
        "rs" => "Српски",
        "mk" => "Македонски",
        "bg" => "Български",
        "ro" => "Română",
        "hu" => "Magyar",
        "tr" => "Türkçe",
        "az" => "Azərbaycanca",
        "gr" => "Ελληνικά",
        "il" => "עברית",
        "ara" | "eg" | "sa" => "العربية",
        "ir" => "فارسی",
        "in" => "हिन्दी",
        "th" => "ไทย",
        "am" => "Հայերեն",
        "ge" => "ქართული",
        "lt" => "Lietuvių",
        "lv" => "Latviešu",
        "ee" => "Eesti",
        "fi" => "Suomi",
        "se" => "Svenska",
        "no" => "Norsk",
        "dk" => "Dansk",
        "nl" => "Nederlands",
        "vn" => "Tiếng Việt",
        "jp" => "日本語",
        "kr" => "한국어",
        "cn" => "中文",
        s => return s.to_uppercase(),
    }
    .into()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn labels(layout: &str) -> Labels {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = xkb::Keymap::new_from_names(&ctx, "evdev", "pc105", layout, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        Labels::read(&map, 0)
    }

    #[test]
    fn every_row_goes_from_edge_to_edge() {
        for short in ["us", "ru", "ua", "de", "fr", "cz", "gr", "il", "ara", "th", "ge", "am", "in", "tr"] {
            let labels = labels(short);
            for width in [360.0, 800.0, 1920.0] {
                for several in [false, true] {
                    let look = Look { labels: &labels, short, several, width };
                    for p in [LETTERS, SYMBOLS, MORE, NUMBERS] {
                        let page = look.page(p);
                        for r in 0..page.rows {
                            let mut row: Vec<_> = page.keys.iter().filter(|k| k.row == r).collect();
                            row.sort_by(|a, b| a.x.total_cmp(&b.x));
                            let end = row.last().map_or(0.0, |k| k.x + k.w);
                            let middle = p == LETTERS && !look.wide();
                            assert!(middle || (end - page.units).abs() < 0.01, "{short} {width} page {p} row {r}: {end} of {}", page.units);
                            for k in row.windows(2) {
                                assert!(k[0].x + k[0].w <= k[1].x + 0.01, "{short} page {p} row {r} overlaps");
                            }
                            assert!(row.iter().all(|k| k.w >= 0.95), "{short} {width} page {p} row {r}: a key too narrow");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn letters_come_from_the_key_map() {
        let find = |short: &str, code: i32| {
            let labels = labels(short);
            let keys = Look { labels: &labels, short, several: true, width: 1000.0 }.page(LETTERS).keys;
            keys.into_iter().find(|k| k.kind == LETTER && k.code == code)
        };
        assert_eq!(find("ru", 16).unwrap().label, "й");
        assert_eq!(find("ua", 31).unwrap().label, "і");
        assert_eq!(find("de", 26).unwrap().label, "ü");
        assert_eq!(find("fr", 16).unwrap().label, "a");
        assert!(find("us", 26).is_none(), "brackets are on the page of symbols");
        // The digit first, then the letters of the same family.
        assert_eq!(find("ru", 20).unwrap().alts, "5 ё є");
        assert!(find("us", 18).unwrap().alts.starts_with("3 è é"));
        assert!(find("pl", 30).unwrap().alts.contains('ą'));
        // German has its own key for it.
        assert!(!find("de", 22).unwrap().alts.contains('ü'));
        assert!(find("cz", 3).is_some(), "Czech letters in the row of digits");
    }
}
