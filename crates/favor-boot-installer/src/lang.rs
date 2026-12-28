//! The languages of FavorOS inside the program: `i18n/*.tsv` of the repository, packed by build.rs.

use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};

include!(concat!(env!("OUT_DIR"), "/words.rs"));

static NOW: AtomicUsize = AtomicUsize::new(0);

pub fn choose(i: usize) {
    NOW.store(i.min(LANGUAGES.len() - 1), Ordering::Relaxed);
}

pub fn chosen() -> usize {
    NOW.load(Ordering::Relaxed)
}

/// «pt_BR.UTF-8», «pt-BR», «zh-Hant-TW» → the place in the list; English for one we do not have.
pub fn index(locale: &str) -> usize {
    let l = locale.split(['.', '@']).next().unwrap_or_default().replace('-', "_");
    let mut parts = l.split('_');
    let lang = match parts.next().unwrap_or_default() { "no" | "nn" => "nb", "iw" => "he", "in" => "id", l => l }.to_string();
    let rest: Vec<&str> = parts.collect();
    let at = |code: &str| LANGUAGES.iter().position(|(c, _)| *c == code);
    if lang == "zh" {
        let old = rest.iter().any(|r| matches!(*r, "Hant" | "TW" | "HK" | "MO"));
        return at(if old { "zh_TW" } else { "zh_CN" }).unwrap_or(0);
    }
    rest.last().and_then(|r| at(&format!("{lang}_{r}"))).or_else(|| at(&lang)).unwrap_or(0)
}

#[cfg(unix)]
pub fn of_the_system() -> usize {
    let first = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|v| std::env::var(v).ok()).find(|v| !v.is_empty());
    index(&first.unwrap_or_default())
}

#[cfg(windows)]
pub fn of_the_system() -> usize {
    let mut b = [0u16; 85];
    let n = unsafe { windows_sys::Win32::Globalization::GetUserDefaultLocaleName(b.as_mut_ptr(), b.len() as i32) };
    index(&String::from_utf16_lossy(&b[..(n - 1).max(0) as usize]))
}

/// Puts the values into the places marked `{}`.
pub fn fill(text: &str, values: &[&dyn Display]) -> String {
    let mut out = String::new();
    let mut values = values.iter();
    for (i, piece) in text.split("{}").enumerate() {
        if i > 0 {
            out += &values.next().map(|v| v.to_string()).unwrap_or_default();
        }
        out += piece;
    }
    out
}

pub fn text(ru: &'static str, en: &'static str, uk: &'static str) -> &'static str {
    match LANGUAGES[chosen()].0 {
        "en" => en,
        "ru" => ru,
        "uk" => uk,
        _ => WORDS[chosen()].binary_search_by_key(&en, |w| w.0).map_or(en, |i| WORDS[chosen()][i].1),
    }
}

/// `tr!("ru", "en", "uk", values…)`, collected by tools/i18n.py as in the other crates.
#[macro_export]
macro_rules! tr {
    ($ru:literal, $en:literal, $uk:literal $(, $v:expr)* $(,)?) => {
        $crate::lang::fill($crate::lang::text($ru, $en, $uk), &[$(&$v as &dyn ::std::fmt::Display),*])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_language_of_a_system() {
        let code = |l: &str| LANGUAGES[index(l)].0;
        for (l, c) in [("ru_RU.UTF-8", "ru"), ("uk-UA", "uk"), ("pt-BR", "pt_BR"), ("pt_PT", "pt"), ("zh-Hant-HK", "zh_TW"), ("zh_CN.utf8", "zh_CN"),
            ("nn-NO", "nb"), ("C", "en"), ("", "en"), ("sr-Latn-RS", "sr")] {
            assert_eq!(code(l), c, "{l}");
        }
        assert_eq!(fill("{} of {}!", &[&1, &"x"]), "1 of x!");
    }
}
