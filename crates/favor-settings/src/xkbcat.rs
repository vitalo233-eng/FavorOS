//! Full XKB layout catalogue (from xkeyboard-config's `evdev.lst`, embedded) with localized
//! names for common languages, search, and a keyboard picture of a layout via xkbcommon.

#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    /// "" = the layout's default variant.
    pub code: String,
    pub desc: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub code: String,
    pub desc: String,
    pub variants: Vec<Variant>,
}

const LST: &str = include_str!("../data/xkb-evdev.lst");

/// Parses `! layout` / `! variant` sections of an xkeyboard-config `.lst` file.
pub fn parse(lst: &str) -> Vec<Layout> {
    let mut layouts: Vec<Layout> = Vec::new();
    let mut section = "";
    for line in lst.lines() {
        if let Some(s) = line.strip_prefix("! ") {
            section = s.trim();
            continue;
        }
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let Some((code, rest)) = t.split_once(char::is_whitespace) else { continue };
        let rest = rest.trim();
        match section {
            "layout" => layouts.push(Layout {
                code: code.to_string(),
                desc: rest.to_string(),
                variants: vec![Variant { code: String::new(), desc: rest.to_string() }],
            }),
            "variant" => {
                if let Some((lay, desc)) = rest.split_once(": ") {
                    if let Some(l) = layouts.iter_mut().find(|l| l.code == lay) {
                        l.variants.push(Variant { code: code.to_string(), desc: desc.trim().to_string() });
                    }
                }
            }
            _ => {}
        }
    }
    layouts
}

pub fn catalog() -> Vec<Layout> {
    parse(LST)
}

/// Localized language names (ru, uk) for the most used layouts; others keep the English
/// xkeyboard-config description.
// i18n: table -,en,ru,uk
const NAMES: &[(&str, &str, &str, &str)] = &[
    ("us", "English (US)", "Английская (США)", "Англійська (США)"),
    ("gb", "English (UK)", "Английская (Великобритания)", "Англійська (Велика Британія)"),
    ("ru", "Russian", "Русская", "Російська"),
    ("ua", "Ukrainian", "Украинская", "Українська"),
    ("by", "Belarusian", "Белорусская", "Білоруська"),
    ("kz", "Kazakh", "Казахская", "Казахська"),
    ("de", "German", "Немецкая", "Німецька"),
    ("fr", "French", "Французская", "Французька"),
    ("es", "Spanish", "Испанская", "Іспанська"),
    ("it", "Italian", "Итальянская", "Італійська"),
    ("pt", "Portuguese", "Португальская", "Португальська"),
    ("br", "Portuguese (Brazil)", "Португальская (Бразилия)", "Португальська (Бразилія)"),
    ("pl", "Polish", "Польская", "Польська"),
    ("cz", "Czech", "Чешская", "Чеська"),
    ("sk", "Slovak", "Словацкая", "Словацька"),
    ("hu", "Hungarian", "Венгерская", "Угорська"),
    ("ro", "Romanian", "Румынская", "Румунська"),
    ("bg", "Bulgarian", "Болгарская", "Болгарська"),
    ("rs", "Serbian", "Сербская", "Сербська"),
    ("hr", "Croatian", "Хорватская", "Хорватська"),
    ("lt", "Lithuanian", "Литовская", "Литовська"),
    ("lv", "Latvian", "Латышская", "Латиська"),
    ("ee", "Estonian", "Эстонская", "Естонська"),
    ("fi", "Finnish", "Финская", "Фінська"),
    ("se", "Swedish", "Шведская", "Шведська"),
    ("no", "Norwegian", "Норвежская", "Норвезька"),
    ("dk", "Danish", "Датская", "Данська"),
    ("nl", "Dutch", "Нидерландская", "Нідерландська"),
    ("tr", "Turkish", "Турецкая", "Турецька"),
    ("gr", "Greek", "Греческая", "Грецька"),
    ("il", "Hebrew", "Иврит", "Іврит"),
    ("ara", "Arabic", "Арабская", "Арабська"),
    ("ge", "Georgian", "Грузинская", "Грузинська"),
    ("am", "Armenian", "Армянская", "Вірменська"),
    ("az", "Azerbaijani", "Азербайджанская", "Азербайджанська"),
    ("uz", "Uzbek", "Узбекская", "Узбецька"),
    ("kg", "Kyrgyz", "Киргизская", "Киргизька"),
    ("tj", "Tajik", "Таджикская", "Таджицька"),
    ("tm", "Turkmen", "Туркменская", "Туркменська"),
    ("md", "Moldavian", "Молдавская", "Молдовська"),
    ("cn", "Chinese", "Китайская", "Китайська"),
    ("jp", "Japanese", "Японская", "Японська"),
    ("kr", "Korean", "Корейская", "Корейська"),
    ("in", "Indian", "Индийская", "Індійська"),
    ("ir", "Persian", "Персидская", "Перська"),
    ("vn", "Vietnamese", "Вьетнамская", "Вʼєтнамська"),
    ("th", "Thai", "Тайская", "Тайська"),
    ("ch", "German (Switzerland)", "Швейцарская", "Швейцарська"),
    ("at", "German (Austria)", "Немецкая (Австрия)", "Німецька (Австрія)"),
    ("be", "Belgian", "Бельгийская", "Бельгійська"),
    ("ca", "French (Canada)", "Канадская", "Канадська"),
    ("latam", "Spanish (Latin American)", "Испанская (Латинская Америка)", "Іспанська (Латинська Америка)"),
];

/// Suggested at the top of the add dialog.
const POPULAR: [&str; 8] = ["ru", "ua", "us", "gb", "by", "kz", "de", "pl"];

/// Russian/Ukrainian names of the Russian and Ukrainian variants people actually pick.
// i18n: table -,-,en,ru,uk
const VARIANT_NAMES: &[(&str, &str, &str, &str, &str)] = &[
    ("ru", "phonetic", "Russian (phonetic)", "Русская (фонетическая)", "Російська (фонетична)"),
    ("ru", "phonetic_winkeys", "Russian (phonetic, Windows)", "Русская (фонетическая, Windows)", "Російська (фонетична, Windows)"),
    ("ru", "typewriter", "Russian (typewriter)", "Русская (машинописная)", "Російська (машинописна)"),
    ("ru", "legacy", "Russian (legacy)", "Русская (устаревшая)", "Російська (застаріла)"),
    ("ru", "mac", "Russian (Macintosh)", "Русская (Macintosh)", "Російська (Macintosh)"),
    ("ru", "dos", "Russian (DOS)", "Русская (DOS)", "Російська (DOS)"),
    ("ua", "phonetic", "Ukrainian (phonetic)", "Украинская (фонетическая)", "Українська (фонетична)"),
    ("ua", "typewriter", "Ukrainian (typewriter)", "Украинская (машинописная)", "Українська (машинописна)"),
    ("ua", "winkeys", "Ukrainian (Windows)", "Украинская (Windows)", "Українська (Windows)"),
    ("ua", "legacy", "Ukrainian (legacy)", "Украинская (устаревшая)", "Українська (застаріла)"),
    ("ua", "macOS", "Ukrainian (macOS)", "Украинская (macOS)", "Українська (macOS)"),
    ("us", "intl", "English (US, intl., with dead keys)", "Английская (США, международная)", "Англійська (США, міжнародна)"),
    ("us", "dvorak", "English (Dvorak)", "Английская (Дворак)", "Англійська (Дворак)"),
    ("us", "colemak", "English (Colemak)", "Английская (Colemak)", "Англійська (Colemak)"),
    ("us", "rus", "Russian (US, phonetic)", "Русская (на основе США)", "Російська (на основі США)"),
];

pub fn layout_name(code: &str, english: &str, lang: &str) -> String {
    match NAMES.iter().find(|(c, _, _, _)| *c == code) {
        Some((_, en, ru, uk)) => favor_config::i18n::pick_in(lang, ru, en, uk).to_string(),
        None => english.to_string(),
    }
}

/// Display name of a layout+variant pair ("Русская (фонетическая)").
pub fn display_name(cat: &[Layout], code: &str, variant: &str, lang: &str) -> String {
    if !variant.is_empty() {
        if let Some((_, _, en, ru, uk)) = VARIANT_NAMES.iter().find(|(l, v, _, _, _)| *l == code && *v == variant) {
            return favor_config::i18n::pick_in(lang, ru, en, uk).to_string();
        }
    }
    let Some(l) = cat.iter().find(|l| l.code == code) else { return code.to_uppercase() };
    if variant.is_empty() {
        return layout_name(code, &l.desc, lang);
    }
    l.variants.iter().find(|v| v.code == variant).map(|v| v.desc.clone()).unwrap_or_else(|| format!("{} ({variant})", l.desc))
}

/// Layouts whose names, codes or variant names match `query`; localized names first.
pub fn search<'a>(cat: &'a [Layout], query: &str, lang: &str) -> Vec<&'a Layout> {
    let q = query.trim().to_lowercase();
    let mut v: Vec<(u8, String, &Layout)> = cat
        .iter()
        .filter_map(|l| {
            let name = layout_name(&l.code, &l.desc, lang);
            let rank = if q.is_empty() {
                // Suggested first (like GNOME), then the localized catalogue, then the rest.
                if let Some(p) = POPULAR.iter().position(|c| *c == l.code) {
                    return Some((0, format!("{p:02}"), l));
                }
                if NAMES.iter().any(|(c, _, _, _)| *c == l.code) {
                    1
                } else {
                    2
                }
            } else if name.to_lowercase().starts_with(&q) || l.code == q {
                0
            } else if name.to_lowercase().contains(&q) || l.desc.to_lowercase().contains(&q) {
                1
            } else if l.variants.iter().any(|v| v.desc.to_lowercase().contains(&q)) {
                2
            } else {
                return None;
            };
            Some((rank, name.to_lowercase(), l))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    v.into_iter().map(|(_, _, l)| l).collect()
}

/// Physical keys of the picture (evdev codes): 4 rows of a 105-key keyboard.
pub const ROWS: [&[u32]; 4] = [
    &[41, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
    &[16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 43],
    &[30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40],
    &[86, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53],
];

/// Characters on each key: (row, base, shifted) for a layout/variant; None if xkb fails.
pub fn key_labels(layout: &str, variant: &str) -> Option<Vec<(usize, String, String)>> {
    use xkbcommon::xkb;
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let km = xkb::Keymap::new_from_names(&ctx, "evdev", "pc105", layout, variant, None, xkb::KEYMAP_COMPILE_NO_FLAGS)?;
    let mut out = Vec::new();
    for (r, row) in ROWS.iter().enumerate() {
        for code in row.iter() {
            let kc = xkb::Keycode::new(code + 8);
            let sym = |level| km.key_get_syms_by_level(kc, 0, level).first().map(|s| xkb::keysym_to_utf8(*s)).unwrap_or_default();
            let clean = |s: String| s.trim_matches('\0').to_string();
            out.push((r, clean(sym(0)), clean(sym(1))));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_has_layouts_and_variants() {
        let c = catalog();
        assert!(c.len() > 80);
        let ru = c.iter().find(|l| l.code == "ru").unwrap();
        assert!(ru.variants.iter().any(|v| v.code == "phonetic"));
        assert_eq!(ru.variants[0].code, "");
        assert_eq!(display_name(&c, "ru", "phonetic", "ru"), "Русская (фонетическая)");
        assert_eq!(display_name(&c, "de", "", "ru"), "Немецкая");
        assert_eq!(display_name(&c, "de", "", "en"), "German");
    }

    #[test]
    fn searching() {
        let c = catalog();
        assert_eq!(search(&c, "рус", "ru")[0].code, "ru");
        assert_eq!(search(&c, "germ", "en")[0].code, "de");
        assert!(search(&c, "dvorak", "en").iter().any(|l| l.code == "us"));
        assert!(search(&c, "", "ru").len() > 80);
    }

    #[test]
    fn labels_from_xkb() {
        let Some(k) = key_labels("ru", "") else { return }; // no xkb data in the build box
        let q = k.iter().find(|(r, _, _)| *r == 1).unwrap();
        assert_eq!(q.1, "й");
        assert_eq!(q.2, "Й");
    }
}
