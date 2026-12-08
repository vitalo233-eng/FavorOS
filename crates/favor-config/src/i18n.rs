//! Language of messages built in Rust (errors, progress, statuses): the same three languages
//! as the Slint catalogues. GUI apps set it with `favor_ui::apply_language`; daemons and command
//! line tools call `init_from_settings` once at start.
//!
//! ```
//! use favor_config::{i18n, tr};
//! i18n::set_lang("uk");
//! assert_eq!(tr!("Диск {}", "Disk {}", "Диск {}", 2), "Диск 2");
//! assert_eq!(i18n::pick("Да", "Yes", "Так"), "Так");
//! i18n::set_lang("ru");
//! ```

use std::sync::atomic::{AtomicU8, Ordering};

static LANG: AtomicU8 = AtomicU8::new(0);

/// "ru" (default), "en" or "uk"; anything else means English.
pub fn set_lang(code: &str) {
    let i = match code {
        "ru" => 0,
        "uk" => 2,
        _ => 1,
    };
    LANG.store(i, Ordering::Relaxed);
}

pub fn lang() -> &'static str {
    match index() {
        1 => "en",
        2 => "uk",
        _ => "ru",
    }
}

/// 0 ru, 1 en, 2 uk.
pub fn index() -> u8 {
    LANG.load(Ordering::Relaxed)
}

/// The text in the current language (arguments in the order ru, en, uk).
pub fn pick<'a>(ru: &'a str, en: &'a str, uk: &'a str) -> &'a str {
    match index() {
        1 => en,
        2 => uk,
        _ => ru,
    }
}

/// Reads the language from the system settings (for daemons and command line tools).
pub fn init_from_settings() {
    set_lang(&crate::Settings::load(&crate::favor_root()).locale.language);
}

/// `format!` in the current language: `tr!("ru {}", "en {}", "uk {}", args…)`.
#[macro_export]
macro_rules! tr {
    ($ru:literal, $en:literal, $uk:literal $(, $arg:expr)* $(,)?) => {
        match $crate::i18n::index() {
            1 => format!($en $(, $arg)*),
            2 => format!($uk $(, $arg)*),
            _ => format!($ru $(, $arg)*),
        }
    };
}
