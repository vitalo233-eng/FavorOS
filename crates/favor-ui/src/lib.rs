//! FavorOS UI: Slint component library (`ui/lib.slint`), theme tokens and translations.
//!
//! Apps import the library in their `.slint` files through the `@favor` library path
//! (see [`slint_library_path`]) and call [`apply_language`] / [`accent_color`] to follow the
//! system settings.

use std::path::PathBuf;

/// Absolute path of `ui/lib.slint`, for `slint_build::CompilerConfiguration::with_library_paths`.
pub fn slint_library_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui").join("lib.slint")
}

/// Interface languages (`i18n/languages.tsv`), in the order offered to the user.
pub fn languages() -> &'static [favor_config::i18n::Language] {
    favor_config::i18n::languages()
}

/// Code of the language at position `i` of `languages()` (English when out of range).
pub fn language_code(i: i32) -> &'static str {
    usize::try_from(i).ok().and_then(|i| languages().get(i)).map(|l| l.code).unwrap_or("en")
}

/// Position of a language code in `languages()`.
pub fn language_index(code: &str) -> i32 {
    favor_config::i18n::language_index(code) as i32
}

/// Native names ("Deutsch", "日本語") for a language picker.
pub fn language_names() -> slint::ModelRc<slint::SharedString> {
    let v: Vec<slint::SharedString> = languages().iter().map(|l| l.native.into()).collect();
    slint::ModelRc::new(slint::VecModel::from(v))
}

/// Switches bundled Slint translations and Rust messages at runtime. English is the source
/// language; any code of `languages()` works (`de_AT` finds `de`).
pub fn apply_language(code: &str) {
    let code = favor_config::i18n::language(code).code;
    favor_config::i18n::set_lang(code);
    // "en" has no catalogue: selecting it restores the source strings.
    let _ = slint::select_bundled_translation(code);
}

/// Call first thing in `main`, before any window exists. Picks the Slint renderer:
/// - a real GPU (amdgpu, i915/xe, nouveau, …) → OpenGL (FemtoVG): smooth scrolling and
///   animations at full resolution; the driver pages are shared between processes;
/// - no GPU or a virtual one (virtio, vmwgfx, simpledrm → llvmpipe) → the software renderer,
///   which repaints only what changed and avoids ≈100–170 MB of llvmpipe pages per process.
///
/// `SLINT_BACKEND` set by the user still wins.
pub fn prefer_software_renderer() {
    if std::env::var_os("SLINT_BACKEND").is_some() {
        return;
    }
    let backend = if has_hardware_gpu() { "winit-femtovg" } else { "winit-software" };
    std::env::set_var("SLINT_BACKEND", backend);
}

/// True when a render node is driven by a hardware GPU driver.
pub fn has_hardware_gpu() -> bool {
    favor_config::hardware_acceleration()
}

/// Call right after creating the first window component (Slint's context exists only then)
/// and before showing it: sets the Wayland app id (matches `<app_id>.desktop` for the dock)
/// and the UI language.
pub fn init_app(app_id: &str, language: &str) {
    let _ = slint::set_xdg_app_id(app_id);
    apply_language(language);
}

/// Effective window transparency level for `Theme.window-transparency` (0 none, 1 subtle,
/// 2 strong). Off when the compositor draws no blur (blur switched off, effects off for lack of
/// graphics acceleration) and with the software renderer, whose window buffer has no alpha.
pub fn window_transparency(settings: &favor_config::Settings) -> i32 {
    let software = std::env::var("SLINT_BACKEND").is_ok_and(|b| b.contains("software"));
    if software {
        0
    } else {
        i32::from(settings.appearance.effective_window_transparency())
    }
}

/// Accent colour for the Slint `Theme.accent` property.
pub fn accent_color(accent: favor_config::Accent) -> slint::Color {
    let rgb = accent.rgb();
    slint::Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// Directory listing for the shared `FilePicker` dialog.
pub mod clock;
pub mod zones;

pub mod picker {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, PartialEq)]
    pub struct Entry {
        pub name: String,
        pub path: PathBuf,
        pub is_dir: bool,
        pub size: u64,
    }

    /// Folders first, then files whose extension is in `exts` (empty = all). Hidden skipped.
    pub fn list(dir: &Path, exts: &[&str]) -> Vec<Entry> {
        let mut v: Vec<Entry> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    return None;
                }
                let path = e.path();
                let meta = std::fs::metadata(&path).ok()?;
                let is_dir = meta.is_dir();
                if !is_dir && !exts.is_empty() {
                    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
                    if !exts.contains(&ext.as_str()) {
                        return None;
                    }
                }
                Some(Entry { name, path, is_dir, size: if is_dir { 0 } else { meta.len() } })
            })
            .collect();
        v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        v
    }

    /// "12 KB" style size.
    pub fn human(b: u64) -> String {
        if b >= 1 << 30 {
            format!("{:.1} GB", b as f64 / (1u64 << 30) as f64)
        } else if b >= 1 << 20 {
            format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
        } else {
            format!("{} KB", b.div_ceil(1024))
        }
    }

    /// User folders under `C:\Users\<name>` that exist: (key, path) with keys
    /// home/desktop/documents/downloads/pictures/music/videos.
    pub fn places(home: &Path) -> Vec<(&'static str, PathBuf)> {
        let mut v = vec![("home", home.to_path_buf())];
        for (k, d) in [("desktop", "Desktop"), ("documents", "Documents"), ("downloads", "Downloads"), ("pictures", "Pictures"), ("music", "Music"), ("videos", "Videos")] {
            let p = home.join(d);
            if p.is_dir() {
                v.push((k, p));
            }
        }
        v
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn lists_folders_first_and_filters() {
            let d = std::env::temp_dir().join(format!("favor-picker-{}", std::process::id()));
            std::fs::create_dir_all(d.join("z")).unwrap();
            std::fs::write(d.join("a.txt"), "x").unwrap();
            std::fs::write(d.join("b.png"), "x").unwrap();
            std::fs::write(d.join(".hidden"), "x").unwrap();
            let v = super::list(&d, &["txt"]);
            let names: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, vec!["z", "a.txt"]);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

pub use favor_config;

/// Keeps an app in step with the system settings while it runs: theme, accent colour,
/// animations, accessibility and language change at once when Settings, the control centre or
/// the automatic theme write them. `favor_ui::follow_settings!(ui, Theme);`
#[macro_export]
macro_rules! follow_settings {
    ($ui:expr, $theme:ty) => {{
        let weak = $ui.as_weak();
        let root = $crate::favor_config::favor_root();
        let mut watch = $crate::favor_config::Watcher::new(&root);
        // Window transparency is applied right away (the other values are set by each app).
        $ui.global::<$theme>()
            .set_window_transparency($crate::window_transparency(&$crate::favor_config::Settings::load(&root)));
        let mut lang = $crate::favor_config::i18n::lang().to_string();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(400), move || {
            if !watch.changed() {
                return;
            }
            let Some(ui) = weak.upgrade() else { return };
            let s = $crate::favor_config::Settings::load(&root);
            let t = ui.global::<$theme>();
            t.set_dark(s.appearance.dark);
            t.set_accent($crate::accent_color(s.appearance.accent));
            t.set_animations(s.appearance.animations);
            t.set_window_transparency($crate::window_transparency(&s));
            $crate::apply_accessibility!(t, &s);
            if s.locale.language != lang {
                lang = s.locale.language.clone();
                $crate::apply_language(&lang);
            }
        });
        // The watcher lives as long as the app.
        std::mem::forget(timer);
    }};
}

#[cfg(test)]
mod tests {
    /// `Theme.window-opacity` in `ui/theme.slint` must use the same numbers as the compositor's
    /// `favor_config::window_bg_opacity` (header tint and readability checks rely on them).
    #[test]
    fn theme_window_opacity_matches_config() {
        let theme = include_str!("../ui/theme.slint");
        let start = theme.find("out property <float> window-opacity").expect("window-opacity in theme.slint");
        let end = start + theme[start..].find(';').expect("end of window-opacity");
        let expr = &theme[start..end];
        let want = format!(
            "window-transparency == 1 ? (dark ? {} : {})",
            favor_config::window_bg_opacity(1, true),
            favor_config::window_bg_opacity(1, false)
        );
        assert!(expr.contains(&want), "{expr}\nmissing: {want}");
        let want = format!(
            "(dark ? {} : {})",
            favor_config::window_bg_opacity(2, true),
            favor_config::window_bg_opacity(2, false)
        );
        assert!(expr.trim_end().ends_with(&want), "{expr}\nmissing: {want}");
    }
}

/// Applies Settings → Accessibility (high contrast, large text) to an app's `Theme` global:
/// `favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);`
#[macro_export]
macro_rules! apply_accessibility {
    ($theme:expr, $settings:expr) => {{
        let a = &$settings.accessibility;
        let t = $theme;
        t.set_high_contrast(a.high_contrast);
        t.set_text_scale(a.text_scale());
    }};
}
