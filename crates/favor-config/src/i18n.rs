//! Language of messages built in Rust (errors, progress, statuses, dates). Every language of
//! `i18n/languages.tsv` works: Russian, English and Ukrainian are written inline at the call site
//! (`tr!(ru, en, uk)`), the others come from the catalogue `<code>.tsv` (English source → text)
//! plus CLDR data `cldr/<code>.tsv`, looked up by the English text. Missing translations fall back
//! to English. GUI apps set the language with `favor_ui::apply_language`; daemons and command
//! line tools call `init_from_settings` once at start.
//!
//! ```
//! use favor_config::{i18n, tr};
//! i18n::set_lang("uk");
//! assert_eq!(tr!("Диск {}", "Disk {}", "Диск {}", 2), "Диск 2");
//! assert_eq!(i18n::pick("Да", "Yes", "Так"), "Так");
//! i18n::set_lang("ru");
//! ```

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// Interface languages, in the order offered to the user.
pub const LANGUAGES_TSV: &str = include_str!("../../../i18n/languages.tsv");

#[derive(Debug, Clone, PartialEq)]
pub struct Language {
    pub code: &'static str,
    /// POSIX locale for `LANG` (`de_DE`).
    pub locale: &'static str,
    pub native: &'static str,
    pub english: &'static str,
    /// Default keyboard layouts, XKB names (`us,ru`).
    pub xkb: &'static str,
    pub rtl: bool,
}

pub fn languages() -> &'static [Language] {
    static L: OnceLock<Vec<Language>> = OnceLock::new();
    L.get_or_init(|| {
        LANGUAGES_TSV
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .filter_map(|l| {
                let f: Vec<&'static str> = l.split('\t').collect();
                Some(Language {
                    code: f.first()?,
                    locale: f.get(1)?,
                    native: f.get(2)?,
                    english: f.get(3)?,
                    xkb: f.get(4).copied().unwrap_or("us"),
                    rtl: f.get(5).is_some_and(|d| *d == "rtl"),
                })
            })
            .collect()
    })
}

/// The language for a code; `de_AT` / `de-AT` find `de`, unknown codes find English.
pub fn language(code: &str) -> &'static Language {
    let code = code.replace('-', "_");
    let all = languages();
    all.iter()
        .find(|l| l.code == code)
        .or_else(|| all.iter().find(|l| code.split('_').next() == Some(l.code)))
        .or_else(|| all.iter().find(|l| l.code == "en"))
        .unwrap_or(&all[0])
}

/// Position of a code in `languages()` (English when unknown).
pub fn language_index(code: &str) -> usize {
    let c = language(code).code;
    languages().iter().position(|l| l.code == c).unwrap_or(0)
}

type Catalog = HashMap<&'static str, &'static str>;

/// 0 ru, 1 en, 2 uk, 3 another language with a catalogue.
static INDEX: AtomicU8 = AtomicU8::new(0);
static CODE: AtomicPtr<String> = AtomicPtr::new(std::ptr::null_mut());
static CURRENT: AtomicPtr<Catalog> = AtomicPtr::new(std::ptr::null_mut());

fn catalog_dirs() -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(d) = std::env::var_os("FAVOR_I18N_DIR") {
        v.push(PathBuf::from(d));
    }
    v.push(PathBuf::from("/usr/share/favoros/i18n"));
    v.push(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../i18n")));
    v
}

/// Undoes the C-style escapes catalogue keys and values keep from the source code.
fn unescape(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('u') if it.peek() == Some(&'{') => {
                it.next();
                let hex: String = it.by_ref().take_while(|c| *c != '}').collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

fn parse_into(text: &str, cat: &mut Catalog) {
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        let mut f = line.splitn(2, '\t');
        let (Some(k), Some(v)) = (f.next(), f.next()) else { continue };
        if k.is_empty() || v.is_empty() {
            continue;
        }
        let k: &'static str = Box::leak(unescape(k).into_boxed_str());
        let v: &'static str = Box::leak(unescape(v).into_boxed_str());
        cat.insert(k, v);
    }
}

/// Catalogue of a language (translations + CLDR), loaded once and kept for the process.
fn load(code: &str) -> &'static Catalog {
    static CACHE: OnceLock<Mutex<HashMap<String, &'static Catalog>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = guard.get(code) {
        return c;
    }
    let mut cat = Catalog::new();
    for dir in catalog_dirs() {
        let main = std::fs::read_to_string(dir.join(format!("{code}.tsv")));
        let cldr = std::fs::read_to_string(dir.join("cldr").join(format!("{code}.tsv")));
        if main.is_err() && cldr.is_err() {
            continue;
        }
        // CLDR first: a translator's catalogue may override it.
        parse_into(&cldr.unwrap_or_default(), &mut cat);
        parse_into(&main.unwrap_or_default(), &mut cat);
        break;
    }
    let leaked: &'static Catalog = Box::leak(Box::new(cat));
    guard.insert(code.to_string(), leaked);
    leaked
}

/// Any code of `languages()` (`de`, `pt_BR`, `zh_CN` …); unknown codes mean English.
pub fn set_lang(code: &str) {
    let lang = language(code);
    let i = match lang.code {
        "ru" => 0,
        "en" => 1,
        "uk" => 2,
        _ => 3,
    };
    CURRENT.store(load(lang.code) as *const Catalog as *mut Catalog, Ordering::Release);
    CODE.store(Box::leak(Box::new(lang.code.to_string())), Ordering::Release);
    INDEX.store(i, Ordering::Release);
}

/// Current language code ("ru" until `set_lang`).
pub fn lang() -> &'static str {
    let p = CODE.load(Ordering::Acquire);
    if p.is_null() {
        return "ru";
    }
    // SAFETY: CODE only ever holds leaked, never-freed Strings.
    unsafe { (*p).as_str() }
}

/// 0 ru, 1 en, 2 uk, 3 another language (catalogue).
pub fn index() -> u8 {
    INDEX.load(Ordering::Acquire)
}

fn current() -> Option<&'static Catalog> {
    let p = CURRENT.load(Ordering::Acquire);
    // SAFETY: CURRENT only ever holds leaked, never-freed catalogues.
    (!p.is_null()).then(|| unsafe { &*p })
}

/// The translation of an English source string in the current language, if there is one.
pub fn lookup(en: &str) -> Option<&'static str> {
    current()?.get(en).copied()
}

/// A CLDR value of the current language (`@month.3`, `@pattern.long_date`, `@zone.Europe/Kyiv`).
pub fn cldr(key: &str) -> Option<&'static str> {
    current()?.get(key).copied()
}

/// A catalogue value of a given language (CLDR keys or translations).
pub fn cldr_of(code: &str, key: &str) -> Option<&'static str> {
    load(language(code).code).get(key).copied()
}

/// The language writes decimals with a comma (CLDR: de, fr, ru, uk, pt …).
pub fn decimal_comma(code: &str) -> bool {
    match code {
        "ru" | "uk" => true,
        "en" => false,
        _ => cldr_of(code, "@decimal") == Some(","),
    }
}

/// `1,4`: one digit after the mark of the current language.
pub fn decimal(v: f64) -> String {
    let s = format!("{v:.1}");
    if decimal_comma(lang()) { s.replace('.', ",") } else { s }
}

/// `1,4 ГБ`: a size for a person in the current language, in the units Files shows.
pub fn size(bytes: u64) -> String {
    let units = [pick("Б", "B", "Б"), pick("КБ", "KB", "КБ"), pick("МБ", "MB", "МБ"), pick("ГБ", "GB", "ГБ"), pick("ТБ", "TB", "ТБ")];
    let (mut v, mut i) = (bytes as f64, 0);
    while v >= 1024.0 && i + 1 < units.len() {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} {}", units[0]) } else { format!("{} {}", decimal(v), units[i]) }
}

/// The text in the current language (arguments in the order ru, en, uk).
pub fn pick<'a>(ru: &'a str, en: &'a str, uk: &'a str) -> &'a str {
    match index() {
        0 => ru,
        2 => uk,
        3 => lookup(en).unwrap_or(en),
        _ => en,
    }
}

/// `pick` for a given language code instead of the current one.
pub fn pick_in<'a>(lang: &str, ru: &'a str, en: &'a str, uk: &'a str) -> &'a str {
    match language(lang).code {
        "ru" => ru,
        "uk" => uk,
        "en" => en,
        other => load(other).get(en).copied().unwrap_or(en),
    }
}

/// `tr!` for a given language code: templates use `{}` / `{N}` placeholders, arguments are
/// passed as a slice (`tr_in(lang, "ru {}", "en {}", "uk {}", &[&n])`).
pub fn tr_in(lang: &str, ru: &str, en: &str, uk: &str, args: &[&dyn std::fmt::Display]) -> String {
    let t = match language(lang).code {
        "ru" => ru,
        "uk" => uk,
        "en" => en,
        other => load(other).get(en).copied().unwrap_or(en),
    };
    render(t, args).or_else(|| render(en, args)).unwrap_or_else(|| en.to_string())
}

/// Reads the language from the system settings (for daemons and command line tools).
pub fn init_from_settings() {
    set_lang(&crate::Settings::load(&crate::favor_root()).locale.language);
}

/// Fills a translated template: `{}` (next argument), `{N}` and the format specs FavorOS
/// messages use (`:.N`, width, `<`/`>`/`^`, `0`). `None` for anything else, so the caller keeps
/// the English text.
pub fn render(template: &str, args: &[&dyn std::fmt::Display]) -> Option<String> {
    let mut out = String::with_capacity(template.len() + 16);
    let mut next = 0usize;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let mut inner = String::new();
                loop {
                    let c = chars.next()?;
                    if c == '}' {
                        break;
                    }
                    inner.push(c);
                }
                let (pos, spec) = inner.split_once(':').unwrap_or((inner.as_str(), ""));
                let arg = if pos.is_empty() {
                    let a = *args.get(next)?;
                    next += 1;
                    a
                } else {
                    *args.get(pos.parse::<usize>().ok()?)?
                };
                out.push_str(&format_spec(arg, spec)?);
            }
            c => out.push(c),
        }
    }
    Some(out)
}

fn format_spec(arg: &dyn std::fmt::Display, spec: &str) -> Option<String> {
    if spec.is_empty() {
        return Some(arg.to_string());
    }
    let mut s = spec;
    let align = match s.chars().next() {
        Some(c @ ('<' | '>' | '^')) => {
            s = &s[1..];
            Some(c)
        }
        _ => None,
    };
    let zero = s.starts_with('0') && s.len() > 1;
    if zero {
        s = &s[1..];
    }
    let (w, p) = s.split_once('.').map(|(w, p)| (w, Some(p))).unwrap_or((s, None));
    let width: usize = if w.is_empty() { 0 } else { w.parse().ok()? };
    let prec: Option<usize> = match p {
        Some(p) => Some(p.parse().ok()?),
        None => None,
    };
    Some(match (align, zero, prec) {
        (None, true, Some(p)) => format!("{arg:0width$.p$}"),
        (None, true, None) => format!("{arg:0width$}"),
        (Some('<'), _, Some(p)) => format!("{arg:<width$.p$}"),
        (Some('<'), _, None) => format!("{arg:<width$}"),
        (Some('^'), _, Some(p)) => format!("{arg:^width$.p$}"),
        (Some('^'), _, None) => format!("{arg:^width$}"),
        (Some(_), _, Some(p)) => format!("{arg:>width$.p$}"),
        (Some(_), _, None) => format!("{arg:>width$}"),
        (None, false, Some(p)) => format!("{arg:width$.p$}"),
        (None, false, None) => format!("{arg:width$}"),
    })
}

/// `format!` in the current language: `tr!("ru {}", "en {}", "uk {}", args…)`. Other languages
/// translate the English template through the catalogue (arguments must be `Display`).
#[macro_export]
macro_rules! tr {
    ($ru:literal, $en:literal, $uk:literal $(, $arg:expr)* $(,)?) => {
        match $crate::i18n::index() {
            1 => format!($en $(, $arg)*),
            2 => format!($uk $(, $arg)*),
            // Each argument is evaluated once per arm (it may move a value).
            3 => match $crate::i18n::lookup($en) {
                Some(t) => {
                    let fill = |a: &[&dyn ::std::fmt::Display]| {
                        $crate::i18n::render(t, a)
                            .or_else(|| $crate::i18n::render($en, a))
                            .unwrap_or_else(|| $en.to_string())
                    };
                    fill(&[$(&$arg as &dyn ::std::fmt::Display),*])
                }
                None => format!($en $(, $arg)*),
            },
            _ => format!($ru $(, $arg)*),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_and_specs() {
        let a: [&dyn std::fmt::Display; 3] = [&"x", &2.345f64, &7];
        assert_eq!(render("{} — {1:.1} / {2:03} {{ok}}", &a).as_deref(), Some("x — 2.3 / 007 {ok}"));
        assert_eq!(render("{2} {0}", &a).as_deref(), Some("7 x"));
        assert_eq!(render("{name}", &a), None, "named placeholders are not translatable");
        assert_eq!(render("{5}", &a), None);
        assert_eq!(unescape(r#"a\"b\n\u{e9}"#), "a\"b\né");
    }

    #[test]
    fn tr_in_picks_the_language() {
        let a: [&dyn std::fmt::Display; 2] = [&3, &"x"];
        assert_eq!(tr_in("ru", "р {} {}", "e {} {}", "у {} {}", &a), "р 3 x");
        assert_eq!(tr_in("uk", "р {} {}", "e {} {}", "у {} {}", &a), "у 3 x");
        let de = tr_in("de", "р {} {}", "e {} {}", "у {} {}", &a);
        assert!(!de.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c)), "{de}");
    }

    #[test]
    fn language_table() {
        assert!(languages().len() >= 40);
        assert_eq!(language("de-AT").code, "de");
        assert_eq!(language("pt_BR").native, "Português do Brasil");
        assert_eq!(language("xx").code, "en");
        assert!(language("ar").rtl && !language("de").rtl);
        let de = cldr_of("de", "@month.3").unwrap_or("");
        assert_eq!(de, "März");
    }
}
