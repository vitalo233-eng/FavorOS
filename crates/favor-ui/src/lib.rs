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

/// The width of the longest word of a name in half-bold Inter, in sizes of the text; a little more
/// than it is. A line may also break after a hyphen.
pub fn longest_word(name: &str) -> f32 {
    let letter = |c: char| match c {
        'i' | 'j' | 'l' | 'I' | 'і' | 'ї' | 'І' | '.' | ',' | '\'' | '’' => 0.32,
        'f' | 'r' | 't' | 'г' | 'т' | 'к' => 0.52,
        'm' | 'w' | 'M' | 'W' | 'м' | 'ж' | 'ш' | 'щ' | 'ю' | 'ф' | 'ы' | 'М' | 'Ж' | 'Ш' | 'Щ' | 'Ю' | 'Ф' | 'Ы' => 0.95,
        // Han, kana, hangul: as wide as high, and a line breaks between any two.
        '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7ff}' => 0.0,
        c if c.is_uppercase() => 0.74,
        _ => 0.64,
    };
    name.split(|c: char| c.is_whitespace() || c == '-')
        .map(|word| word.chars().map(letter).sum())
        .fold(0.0, f32::max)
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
    use favor_config::tr;
    i_slint_backend_winit::set_text_labels([
        tr!("Вырезать", "Cut", "Вирізати").into(),
        tr!("Копировать", "Copy", "Копіювати").into(),
        tr!("Вставить", "Paste", "Вставити").into(),
        tr!("Выделить всё", "Select all", "Вибрати все").into(),
    ]);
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

/// How much larger than usual everything in this program's windows is (Settings → size of the
/// elements). Works on open windows at once; `apply_accessibility!` keeps it up to date.
pub fn set_elements_scale(scale: f32) {
    i_slint_backend_winit::set_elements_scale(scale);
}

/// The size of the pictures a program draws of itself (`--screenshots`): its own, or
/// `FAVOR_SHOTS_SIZE=432x960` to see it as on a phone.
pub fn shot_size(w: u32, h: u32) -> (u32, u32) {
    let asked = std::env::var("FAVOR_SHOTS_SIZE").ok();
    asked.and_then(|s| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))).unwrap_or((w, h))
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
    i_slint_backend_winit::set_text_feel(favor_config::feel);
    apply_language(language);
}

/// What "Back" does (the key, the button of a mouse, the gesture of tablet mode) when no menu,
/// dialog or field of the window took it: to the page before. Says whether there was one; in
/// touch mode a program with nothing to go back to is put away, as on a phone. Never closes it.
pub fn on_back(go: impl Fn() -> bool + 'static) {
    i_slint_backend_winit::set_back_handler(go);
}

/// Follows touch mode: see [`on_back`].
pub fn leave_by_back(touch: bool) {
    i_slint_backend_winit::set_leave_by_back(touch);
}

/// A view that takes keys without being a text field (a terminal) says so, or a finger on it would
/// not bring the on-screen keyboard. `caret` is the text cursor in the window: x, y, width, height.
pub fn terminal_field(window: &slint::Window, caret: [f32; 4]) {
    use i_slint_backend_winit::{winit, WinitWindowAccessor};
    let anew = SAID.get().is_none();
    if SAID.get() == Some(caret) {
        return;
    }
    let done = window.with_winit_window(|w| {
        if anew {
            w.set_ime_purpose(winit::window::ImePurpose::Terminal);
            w.set_ime_allowed(true);
        }
        w.set_ime_cursor_area(
            winit::dpi::LogicalPosition::new(caret[0], caret[1]),
            winit::dpi::LogicalSize::new(caret[2], caret[3]),
        );
    });
    SAID.set(done.map(|()| caret));
}

thread_local! {
    static SAID: std::cell::Cell<Option<[f32; 4]>> = const { std::cell::Cell::new(None) };
}

/// The terminal lost the keys, maybe to a text field of its window: then all is said again.
pub fn terminal_left() {
    SAID.set(None);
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
pub mod countries;
pub mod single;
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
        favor_config::i18n::size(b)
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

    /// Drives mounted for the user (`/run/media`, `/media`, `/mnt`): (name, mount point).
    pub fn drives() -> Vec<(String, PathBuf)> {
        drives_in(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
    }

    fn drives_in(mountinfo: &str) -> Vec<(String, PathBuf)> {
        let mut v: Vec<(String, PathBuf)> = Vec::new();
        for line in mountinfo.lines() {
            let Some(raw) = line.split(' ').nth(4) else { continue };
            // mountinfo escapes space, tab, newline and backslash as \ooo.
            let mut bytes = Vec::new();
            let b = raw.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
                    let n = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
                    bytes.push(n);
                    i += 4;
                } else {
                    bytes.push(b[i]);
                    i += 1;
                }
            }
            let mp = PathBuf::from(String::from_utf8_lossy(&bytes).into_owned());
            let under = ["/run/media/", "/media/", "/mnt/"].iter().any(|r| mp.to_string_lossy().starts_with(r));
            if !under || v.iter().any(|(_, p)| *p == mp) {
                continue;
            }
            let name = mp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            v.push((name, mp));
        }
        v
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn drives_from_mountinfo() {
            let mi = "30 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
                      40 30 8:17 / /run/media/hdd rw - ext4 /dev/sdb1 rw\n\
                      41 30 9:127 / /run/media/My\\040Disk rw - ext4 /dev/md127 rw\n";
            let d = super::drives_in(mi);
            assert_eq!(d.len(), 2);
            assert_eq!(d[1].0, "My Disk");
            assert_eq!(d[1].1, std::path::PathBuf::from("/run/media/My Disk"));
        }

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

/// Buttons grow to the size of a finger in this time when tablet mode begins.
pub const FINGER_GROWTH: std::time::Duration = std::time::Duration::from_millis(380);

/// How far the growth is after `at`: soft at both ends.
pub fn growth_at(at: std::time::Duration, length: std::time::Duration) -> f32 {
    if at >= length {
        return 1.0;
    }
    let t = at.as_secs_f32() / length.as_secs_f32();
    t * t * (3.0 - 2.0 * t)
}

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
        let now = $crate::favor_config::Settings::load(&root);
        let theme = $ui.global::<$theme>();
        theme.set_window_transparency($crate::window_transparency(&now));
        let mut touch = now.desktop.tablet_mode;
        theme.set_touch(touch);
        $crate::leave_by_back(touch);
        theme.set_finger(f32::from(u8::from(touch)));
        theme.set_finger_moves(true);
        theme.set_text_scale(now.text_scale());
        $crate::set_elements_scale(now.elements_scale());
        theme.on_feel(|what| $crate::favor_config::feel(&what));
        let growth = std::rc::Rc::new(slint::Timer::default());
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
            if s.desktop.tablet_mode != touch {
                touch = s.desktop.tablet_mode;
                let (from, to) = (t.get_finger(), f32::from(u8::from(touch)));
                let begin = std::time::Instant::now();
                let (weak, growth_of) = (ui.as_weak(), std::rc::Rc::downgrade(&growth));
                let length = if s.appearance.animations { $crate::FINGER_GROWTH } else { std::time::Duration::ZERO };
                growth.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(16), move || {
                    let k = $crate::growth_at(begin.elapsed(), length);
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<$theme>().set_finger(from + (to - from) * k);
                    }
                    if k >= 1.0 {
                        if let Some(timer) = growth_of.upgrade() {
                            timer.stop();
                        }
                    }
                });
            }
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
        let t = &$theme;
        t.set_high_contrast(a.high_contrast);
        t.set_text_scale($settings.text_scale());
        $crate::set_elements_scale($settings.elements_scale());
        t.set_touch($settings.desktop.tablet_mode);
        $crate::leave_by_back($settings.desktop.tablet_mode);
        if !t.get_finger_moves() {
            t.set_finger(f32::from(u8::from($settings.desktop.tablet_mode)));
        }
    }};
}
