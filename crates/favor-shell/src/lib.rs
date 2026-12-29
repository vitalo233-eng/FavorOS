//! FavorOS built-in shell: Slint UI layers rendered with FemtoVG on the compositor's GPU
//! (with automatic software-renderer fallback when running on Pixman).
//!
//! Each GPU layer owns an EGL context shared with the compositor's GLES renderer and a texture
//! with an FBO. Slint's FemtoVG renderer always draws into framebuffer 0, so the GL loader we
//! hand to Slint wraps `glBindFramebuffer` and redirects 0 to the layer's FBO. The compositor
//! then samples the texture like any other surface.

pub mod ambient;
pub mod app_grid;
pub mod apps;
pub mod call;
mod card_row;
pub mod clock;
pub mod context_menu;
pub mod control;
pub mod desktop;
mod desktop_folder;
mod desktop_pages;
mod desktop_room;
pub mod dock;
pub mod dock_preview;
mod dock_scroll;
pub mod drag_ghost;
pub mod file_search;
pub mod gl_layer;
pub mod lock;
pub mod lock_bio;
mod lock_code;
pub mod lock_face;
pub mod notify;
pub mod one_hand;
pub mod overview;
pub mod pen_calibration;
pub mod pen_card;
pub mod record_panel;
pub mod sound_sheet;
pub mod platform;
pub mod power;
pub mod radial_menu;
pub mod screenshot;
pub mod switcher;
pub mod titlebar;
pub mod topbar;
pub mod clip_card;
pub mod shot_card;
mod split_select;
pub mod tour;
pub mod tray;

/// Generated Slint components for all shell layers (`ui/shell.slint`).
pub mod ui {
    slint::include_modules!();
}

/// Converts a `favor_config::Accent` preset into 8-bit sRGB `[r, g, b]`.
pub fn accent_rgb(accent: favor_config::Accent) -> [u8; 3] {
    let rgb = accent.rgb();
    [
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    ]
}

/// Linearly interpolates two sRGB colours for smooth 200 ms accent transitions.
pub fn lerp_rgb_u8(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let k = t.clamp(0.0, 1.0);
    let mix = |c0: u8, c1: u8| -> u8 {
        (c0 as f32 + (c1 as f32 - c0 as f32) * k)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [mix(a[0], b[0]), mix(a[1], b[1]), mix(a[2], b[2])]
}

thread_local! {
    static ELEMENTS: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
    static TEXT: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
    static FROST: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// The compositor says whether it can blur what lies under the panels: without a graphics card
/// it cannot, and see-through panels would mix their text with what is below.
pub fn set_frost(on: bool) {
    FROST.set(on);
}

/// How see-through the panels of the shell are (0 not, 1 light, 2 strong).
pub fn panel_glass(settings: &favor_config::Settings) -> u8 {
    if FROST.get() { settings.appearance.effective_window_transparency() } else { 0 }
}

/// How much larger than usual the elements of the shell are (Settings → size of the elements).
///
/// Layers laid out by Slint alone (panels, menus, the lock) are drawn as a whole at this scale:
/// inside they count in their own pixels ([`inner_output`]), what they tell the compositor is in
/// pixels of the screen. The desktop, the dock and the programs, whose places are counted in
/// Rust, take larger icons and cells, and `Theme.elements` for the rest.
pub fn elements() -> f32 {
    ELEMENTS.get()
}

/// The compositor sets it for the shell of its thread, then resizes the layers. `true`: changed.
pub fn set_elements(scale: f32) -> bool {
    let scale = if scale.is_finite() { scale.clamp(0.5, 2.0) } else { 1.0 };
    (ELEMENTS.replace(scale) - scale).abs() > 1e-4
}

/// The size of the text on top of [`elements`], for the title bars of windows (the layers take it
/// from the settings).
pub fn text() -> f32 {
    TEXT.get()
}

pub fn set_text(scale: f32) {
    TEXT.set(if scale.is_finite() { scale.clamp(0.5, 2.0) } else { 1.0 });
}

/// The size and scale of an output as a layer drawn at [`elements`] counts them.
pub(crate) fn inner_output(w: u32, h: u32, scale: f32) -> (u32, u32, f32) {
    let k = elements();
    let inner = |v: u32| (v as f32 / k).round().max(1.0) as u32;
    (inner(w), inner(h), scale * k)
}

/// Shared theme parameters applied consistently across every Slint shell layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellTheme {
    pub dark: bool,
    pub accent_rgb: [u8; 3],
    pub animations: bool,
    pub high_contrast: bool,
    /// Size of the text over that of the elements, per cent (Settings → text size).
    pub text: u16,
    /// Size of all elements, per cent; 100 inside a layer that is scaled as a whole.
    pub elements: u16,
    /// Tablet mode: what is pressed is as large as a finger.
    pub touch: bool,
    /// The way there: 0 for the mouse, 255 for a finger.
    pub finger: u8,
    /// Effective "Window transparency" level (0 off, 1 light, 2 strong): shell glass follows it.
    pub glass: u8,
}

impl ShellTheme {
    /// Builds a `ShellTheme` from `favor_config::Settings`.
    pub fn from_settings(settings: &favor_config::Settings) -> Self {
        Self {
            dark: settings.appearance.dark,
            accent_rgb: accent_rgb(settings.appearance.accent),
            animations: settings.appearance.animations,
            high_contrast: settings.accessibility.high_contrast,
            text: settings.text_percent(settings.desktop.tablet_mode) as u16,
            elements: (elements() * 100.0).round() as u16,
            touch: settings.desktop.tablet_mode,
            finger: if settings.desktop.tablet_mode { 255 } else { 0 },
            glass: panel_glass(settings),
        }
    }

    /// For a layer that is drawn at [`elements`] as a whole.
    pub fn scaled_whole(self) -> Self {
        Self { elements: 100, ..self }
    }

    /// Converts `accent_rgb` to a `slint::Color`.
    pub fn accent_color(self) -> slint::Color {
        slint::Color::from_rgb_u8(self.accent_rgb[0], self.accent_rgb[1], self.accent_rgb[2])
    }
}

/// Single shared function that applies dark mode, accent colour, and animation preference
/// to a shell layer's Slint `Theme` global. Returns `true` if any property changed.
pub fn apply_theme_to_global(theme: &ui::Theme<'_>, spec: ShellTheme) -> bool {
    let mut changed = false;
    if theme.invoke_longest_word("ab".into()) <= 0.0 {
        theme.on_longest_word(|name| favor_ui::longest_word(&name));
        changed = true;
    }
    if theme.get_dark() != spec.dark {
        theme.set_dark(spec.dark);
        changed = true;
    }
    let accent = spec.accent_color();
    if theme.get_accent() != accent {
        theme.set_accent(accent);
        changed = true;
    }
    if theme.get_animations() != spec.animations {
        theme.set_animations(spec.animations);
        changed = true;
    }
    if theme.get_high_contrast() != spec.high_contrast {
        theme.set_high_contrast(spec.high_contrast);
        changed = true;
    }
    if theme.get_window_transparency() != i32::from(spec.glass) {
        theme.set_window_transparency(i32::from(spec.glass));
        changed = true;
    }
    if theme.get_touch() != spec.touch {
        theme.set_touch(spec.touch);
        changed = true;
    }
    let finger = f32::from(spec.finger) / 255.0;
    if (theme.get_finger() - finger).abs() > f32::EPSILON {
        theme.set_finger(finger);
        changed = true;
    }
    let ts = f32::from(spec.text) / 100.0;
    if (theme.get_text_scale() - ts).abs() > f32::EPSILON {
        theme.set_text_scale(ts);
        changed = true;
    }
    let elements = f32::from(spec.elements) / 100.0;
    if (theme.get_elements() - elements).abs() > f32::EPSILON {
        theme.set_elements(elements);
        changed = true;
    }
    changed
}

/// Extracts `[r, g, b]` from a shell layer's `Theme.accent`.
pub fn theme_accent_rgb(theme: &ui::Theme<'_>) -> [u8; 3] {
    let c = theme.get_accent();
    [c.red(), c.green(), c.blue()]
}

#[cfg(test)]
mod theme_tests {
    use std::path::Path;

    use favor_config::{Accent, Settings};

    use super::*;
    use crate::{
        context_menu::ContextMenuLayer,
        control::{BannerLayer, CalendarLayer, ControlCenterLayer, OsdLayer},
        desktop::DesktopLayer,
        dock::DockLayer,
        dock_preview::DockPreviewLayer,
        lock::LockScreenLayer,
        overview::OverviewLayer,
        power::PowerMenuLayer,
        screenshot::ScreenshotLayer,
        switcher::WindowSwitcherLayer,
        topbar::TopBarLayer,
    };

    #[test]
    fn shared_theme_helper_applies_all_six_accents_across_all_twelve_shell_layers() {
        let tmp =
            std::env::temp_dir().join(format!("favor-shell-accent-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let root: &Path = &tmp;

        let mut settings = Settings::default();
        settings.appearance.accent = Accent::Coral;
        let expected_coral = accent_rgb(Accent::Coral);

        let mut top_bar = TopBarLayer::new_software(1280, 1.0).expect("TopBar");
        top_bar.apply_settings(&settings);
        let mut desktop =
            DesktopLayer::new_software(1280, 800, 1.0, root, &settings).expect("Desktop");
        let mut dock = DockLayer::new_software(1280, 800, 1.0, root, &settings).expect("Dock");
        let mut dock_preview =
            DockPreviewLayer::new_software(1280, 800, 1.0, root, &settings).expect("DockPreview");
        let mut menu = ContextMenuLayer::new_software(1.0, &settings).expect("ContextMenu");
        let mut overview =
            OverviewLayer::new_software(1280, 800, 1.0, root, &settings).expect("Overview");
        let mut switcher =
            WindowSwitcherLayer::new_software(1280, 800, 1.0, &settings).expect("Switcher");
        let mut control =
            ControlCenterLayer::new_software(1280, 800, 1.0, &settings).expect("Control");
        let mut calendar =
            CalendarLayer::new_software(1280, 800, 1.0, root, &settings).expect("Calendar");
        let mut osd = OsdLayer::new_software(1280, 800, 1.0, &settings).expect("Osd");
        let mut banner =
            BannerLayer::new_software(1280, 800, 1.0, root, &settings).expect("Banner");
        let mut lock =
            LockScreenLayer::new_software(1280, 800, 1.0, root, &settings).expect("Lock");
        let mut power = PowerMenuLayer::new_software(1280, 800, 1.0, &settings).expect("Power");
        let mut screenshot =
            ScreenshotLayer::new_software(1280, 800, 1.0, root, &settings).expect("Screenshot");

        let check_all = |expected: [u8; 3],
                         tb: &TopBarLayer,
                         dk: &DesktopLayer,
                         dc: &DockLayer,
                         cm: &ContextMenuLayer,
                         ov: &OverviewLayer,
                         sw: &WindowSwitcherLayer,
                         cc: &ControlCenterLayer,
                         ca: &CalendarLayer,
                         os: &OsdLayer,
                         bn: &BannerLayer,
                         lk: &LockScreenLayer,
                         pw: &PowerMenuLayer| {
            assert_eq!(tb.theme_accent_rgb(), expected, "TopBar accent mismatch");
            assert_eq!(dk.theme_accent_rgb(), expected, "Desktop accent mismatch");
            assert_eq!(dc.theme_accent_rgb(), expected, "Dock accent mismatch");
            assert_eq!(cm.theme_accent_rgb(), expected, "ContextMenu accent mismatch");
            assert_eq!(ov.theme_accent_rgb(), expected, "Overview accent mismatch");
            assert_eq!(sw.theme_accent_rgb(), expected, "WindowSwitcher accent mismatch");
            assert_eq!(cc.theme_accent_rgb(), expected, "ControlCenter accent mismatch");
            assert_eq!(ca.theme_accent_rgb(), expected, "Calendar accent mismatch");
            assert_eq!(os.theme_accent_rgb(), expected, "Osd accent mismatch");
            assert_eq!(bn.theme_accent_rgb(), expected, "Banner accent mismatch");
            assert_eq!(lk.theme_accent_rgb(), expected, "LockScreen accent mismatch");
            assert_eq!(pw.theme_accent_rgb(), expected, "PowerMenu accent mismatch");
        };

        // Startup accent is applied to every layer.
        assert_eq!(dock_preview.theme_accent_rgb(), expected_coral, "DockPreview accent mismatch");
        assert_eq!(screenshot.theme_accent_rgb(), expected_coral, "Screenshot accent mismatch");
        check_all(
            expected_coral,
            &top_bar,
            &desktop,
            &dock,
            &menu,
            &overview,
            &switcher,
            &control,
            &calendar,
            &osd,
            &banner,
            &lock,
            &power,
        );

        // Live reload across all 6 accents updates every layer via `apply_theme`.
        for accent in [
            Accent::Ocean,
            Accent::Violet,
            Accent::Emerald,
            Accent::Coral,
            Accent::Amber,
            Accent::Graphite,
            Accent::Black,
        ] {
            settings.appearance.accent = accent;
            let spec = ShellTheme::from_settings(&settings);
            top_bar.apply_theme(spec);
            desktop.apply_theme(spec);
            dock.apply_theme(spec);
            dock_preview.apply_theme(spec);
            menu.apply_theme(spec);
            overview.apply_theme(spec);
            switcher.apply_theme(spec);
            control.apply_theme(spec);
            calendar.apply_theme(spec);
            osd.apply_theme(spec);
            banner.apply_theme(spec);
            lock.apply_theme(spec);
            power.apply_theme(spec);
            screenshot.apply_theme(spec);

            assert_eq!(
                dock_preview.theme_accent_rgb(),
                spec.accent_rgb,
                "DockPreview accent mismatch"
            );
            assert_eq!(
                screenshot.theme_accent_rgb(),
                spec.accent_rgb,
                "Screenshot accent mismatch"
            );
            check_all(
                spec.accent_rgb,
                &top_bar,
                &desktop,
                &dock,
                &menu,
                &overview,
                &switcher,
                &control,
                &calendar,
                &osd,
                &banner,
                &lock,
                &power,
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn translations_match_slint_ui() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let ui_dir = root.join("ui");
        let mut msgids = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(&ui_dir).expect("read ui dir").flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("slint") {
                continue;
            }
            let src = std::fs::read_to_string(&path).expect("read slint");
            let mut rest = src.as_str();
            while let Some(pos) = rest.find("@tr(\"") {
                rest = &rest[pos + 5..];
                if let Some(end) = rest.find('"') {
                    msgids.insert(rest[..end].to_string());
                    rest = &rest[end + 1..];
                } else {
                    break;
                }
            }
        }
        assert!(!msgids.is_empty());

        let tsv = std::fs::read_to_string(root.join("../../i18n/ru.tsv")).expect("read tsv");
        let tsv_keys: std::collections::HashSet<&str> = tsv
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split('\t').next())
            .collect();

        for lang in ["ru", "uk"] {
            let po = std::fs::read_to_string(
                root.join(format!("po/{lang}/LC_MESSAGES/favor-shell.po")),
            )
            .expect("read po");
            for id in &msgids {
                assert!(
                    tsv_keys.contains(id.as_str()),
                    "missing `{id}` in i18n/ru.tsv"
                );
                let needle = format!("msgid \"{id}\"");
                assert!(
                    po.contains(&needle),
                    "missing `{id}` in po/{lang}/LC_MESSAGES/favor-shell.po"
                );
            }
        }
    }
}
