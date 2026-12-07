//! WiLi UI: Slint component library (`ui/lib.slint`), theme tokens and translations.
//!
//! Apps import the library in their `.slint` files through the `@wili` library path
//! (see [`slint_library_path`]) and call [`apply_language`] / [`accent_color`] to follow the
//! system settings.

use std::path::PathBuf;

/// Absolute path of `ui/lib.slint`, for `slint_build::CompilerConfiguration::with_library_paths`.
pub fn slint_library_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui").join("lib.slint")
}

/// Languages the system UI ships: (code, native name).
pub const LANGUAGES: &[(&str, &str)] = &[("ru", "Русский"), ("en", "English"), ("uk", "Українська")];

/// Switches bundled Slint translations at runtime. English is the source language.
pub fn apply_language(code: &str) {
    let code = if LANGUAGES.iter().any(|(c, _)| *c == code) { code } else { "en" };
    // "en" has no catalogue: selecting it restores the source strings.
    let _ = slint::select_bundled_translation(code);
}

/// Call first thing in `main`, before any window exists. WiLi apps draw with Slint's software
/// renderer: their windows are simple, it repaints only what changed, and it avoids loading the
/// OpenGL driver (≈100–170 MB of LLVM and driver pages per process). `SLINT_BACKEND` set by the
/// user still wins.
pub fn prefer_software_renderer() {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
}

/// Call right after creating the first window component (Slint's context exists only then)
/// and before showing it: sets the Wayland app id (matches `<app_id>.desktop` for the dock)
/// and the UI language.
pub fn init_app(app_id: &str, language: &str) {
    let _ = slint::set_xdg_app_id(app_id);
    apply_language(language);
}

/// Accent colour for the Slint `Theme.accent` property.
pub fn accent_color(accent: wili_config::Accent) -> slint::Color {
    let rgb = accent.rgb();
    slint::Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}
