//! WiLi OS Aurora integration & live theme synchronizer for **Mission Center** (v1.2.0).
//!
//! Replaces the built-in Task Manager with the full GTK4 + libadwaita Mission Center
//! hardware & process monitor, dynamically styled to match WiLi OS's OVI Aurora aesthetic:
//! - Syncs Dark Glass / Light Frost theme and user Accent preset (`Sky`, `Violet`, `Emerald`,
//!   `Rose`, `Amber`) into `gtk-4.0/gtk.css`, `gtk-4.0/settings.ini`, and GSettings `keyfile`.
//! - Suppresses the first-run English modal (`first-time-running=false`), enables silky
//!   smooth sliding real-time graphs (`performance-smooth-graphs=true`,
//!   `performance-sliding-graphs=true`), and opens in Russian (`LANG=ru_RU.UTF-8`).
//! - Runs completely standalone from `/opt/winos/missioncenter/AppRun` (sharun bundle,
//!   zero systemd or dconf daemon required) natively over Wayland on `winos-dwm`.

use crate::theme::AccentPreset;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy)]
struct McAccentColors {
    main: &'static str,
    bright: &'static str,
    deep: &'static str,
    light_main: &'static str,
    rgb: &'static str,
}

fn accent_palette(accent: AccentPreset) -> McAccentColors {
    match accent {
        AccentPreset::Ocean => McAccentColors {
            main: "#38bdf8",
            bright: "#7dd3fc",
            deep: "#2589f5",
            light_main: "#0284c7",
            rgb: "56, 189, 248",
        },
        AccentPreset::Violet => McAccentColors {
            main: "#a78bfa",
            bright: "#c4b5fd",
            deep: "#8b5cf6",
            light_main: "#7c3aed",
            rgb: "167, 139, 250",
        },
        AccentPreset::Emerald => McAccentColors {
            main: "#34d399",
            bright: "#6ee7b7",
            deep: "#10b981",
            light_main: "#059669",
            rgb: "52, 211, 153",
        },
        AccentPreset::Coral => McAccentColors {
            main: "#fb7185",
            bright: "#fda4af",
            deep: "#f45c76",
            light_main: "#e11d48",
            rgb: "251, 113, 133",
        },
    }
}

/// Generates the bespoke WiLi OS OVI Aurora GTK4 + libadwaita CSS stylesheet.
pub fn generate_gtk4_css(dark_mode: bool, accent: AccentPreset) -> String {
    let ac = accent_palette(accent);
    if dark_mode {
        format!(
            r#"/* WiLi OS 0.5 — OVI Aurora Dark Glass Theme for Mission Center (GTK4 / libadwaita) */
:root {{
  --accent-bg-color: {deep};
  --accent-fg-color: #ffffff;
  --accent-color: {main};
  --window-bg-color: #080e1e;
  --window-fg-color: #e2e8f0;
  --view-bg-color: #0b1327;
  --view-fg-color: #e2e8f0;
  --headerbar-bg-color: #0b1224;
  --headerbar-fg-color: #f8fafc;
  --headerbar-border-color: rgba({rgb}, 0.22);
  --headerbar-backdrop-color: #090f1f;
  --sidebar-bg-color: #0a1122;
  --sidebar-fg-color: #cbd5e1;
  --sidebar-backdrop-color: #090f1f;
  --sidebar-border-color: rgba({rgb}, 0.16);
  --card-bg-color: rgba(17, 27, 51, 0.88);
  --card-fg-color: #f1f5f9;
  --popover-bg-color: #101a34;
  --popover-fg-color: #f1f5f9;
  --dialog-bg-color: #0d162c;
  --dialog-fg-color: #f1f5f9;
  --shade-color: rgba(2, 6, 18, 0.52);
}}

@define-color accent_bg_color {deep};
@define-color accent_fg_color #ffffff;
@define-color accent_color {main};
@define-color window_bg_color #080e1e;
@define-color window_fg_color #e2e8f0;
@define-color view_bg_color #0b1327;
@define-color view_fg_color #e2e8f0;
@define-color headerbar_bg_color #0b1224;
@define-color headerbar_fg_color #f8fafc;
@define-color sidebar_bg_color #0a1122;
@define-color sidebar_fg_color #cbd5e1;
@define-color card_bg_color rgba(17, 27, 51, 0.88);
@define-color card_fg_color #f1f5f9;
@define-color popover_bg_color #101a34;
@define-color popover_fg_color #f1f5f9;

window.background {{
  background-color: #080e1e;
  background-image:
    radial-gradient(ellipse at 14% 12%, rgba({rgb}, 0.14), transparent 52%),
    radial-gradient(ellipse at 88% 82%, rgba(168, 85, 247, 0.13), transparent 55%),
    linear-gradient(150deg, #070b18 0%, #0a1228 52%, #0c1026 100%);
  color: #e2e8f0;
  border-radius: 14px;
  border: 1px solid rgba({rgb}, 0.30);
}}

headerbar {{
  background-color: rgba(11, 18, 36, 0.92);
  background-image: linear-gradient(90deg, rgba({rgb}, 0.10) 0%, rgba(99, 102, 241, 0.08) 55%, rgba(168, 85, 247, 0.09) 100%);
  border-bottom: 1px solid rgba({rgb}, 0.18);
  box-shadow: none;
  min-height: 44px;
}}

/* WiLi OS sleek 14px traffic-light window controls */
windowcontrols button {{
  min-width: 22px;
  min-height: 22px;
  padding: 4px;
  margin: 0 2px;
  background: transparent;
  box-shadow: none;
  border: none;
}}

windowcontrols button > image {{
  min-width: 13px;
  min-height: 13px;
  padding: 0;
  border-radius: 999px;
  -gtk-icon-size: 0px;
  color: transparent;
  transition: all 150ms ease;
}}

windowcontrols button.minimize > image {{
  background-color: #f59e0b;
}}
windowcontrols button.minimize:hover > image {{
  background-color: #fde047;
}}

windowcontrols button.maximize > image {{
  background-color: #10b981;
}}
windowcontrols button.maximize:hover > image {{
  background-color: #6ee7b7;
}}

windowcontrols button.close > image {{
  background-color: #f43f5e;
}}
windowcontrols button.close:hover > image {{
  background-color: #fda4af;
}}

/* Sidebar hardware device list */
.navigation-sidebar,
list.navigation-sidebar,
listbox.navigation-sidebar {{
  background-color: rgba(10, 17, 34, 0.72);
  padding: 6px;
}}

.navigation-sidebar row,
listbox row {{
  border-radius: 10px;
  margin: 2px 4px;
  transition: background-color 160ms ease, border-color 160ms ease;
}}

.navigation-sidebar row:hover,
listbox row:hover {{
  background-color: rgba({rgb}, 0.10);
}}

.navigation-sidebar row:selected,
listbox row:selected {{
  background-color: rgba({rgb}, 0.20);
  border: 1px solid rgba({rgb}, 0.42);
  color: #ffffff;
}}

/* Glass cards & graph containers */
.card,
frame > border,
scrolledwindow.frame {{
  background-color: rgba(15, 24, 46, 0.78);
  border: 1px solid rgba({rgb}, 0.20);
  border-radius: 12px;
}}

/* Bottom & header tab switcher pills */
viewswitcher button,
viewswitcherbar button,
togglebutton {{
  border-radius: 10px;
  transition: all 160ms ease;
}}

viewswitcher button:checked,
viewswitcherbar button:checked,
togglebutton:checked {{
  background-color: rgba({rgb}, 0.22);
  border: 1px solid rgba({rgb}, 0.48);
  color: #ffffff;
}}

button {{
  border-radius: 9px;
  transition: all 150ms ease;
}}

button.suggested-action {{
  background-color: {deep};
  color: #ffffff;
}}

button.suggested-action:hover {{
  background-color: {main};
}}

/* Process / Service tables */
columnview > listview > row:hover {{
  background-color: rgba({rgb}, 0.09);
}}

columnview > listview > row:selected {{
  background-color: rgba({rgb}, 0.22);
  color: #ffffff;
}}

/* Sleek thin aurora scrollbars */
scrollbar slider {{
  background-color: rgba({rgb}, 0.30);
  border-radius: 999px;
  min-width: 6px;
  min-height: 6px;
}}

scrollbar slider:hover {{
  background-color: rgba({rgb}, 0.58);
}}

entry, searchbar > revealer > box {{
  background-color: rgba(13, 21, 42, 0.90);
  border: 1px solid rgba({rgb}, 0.24);
  border-radius: 10px;
  color: #f8fafc;
}}

entry:focus-within {{
  border-color: {bright};
}}
"#,
            main = ac.main,
            bright = ac.bright,
            deep = ac.deep,
            rgb = ac.rgb,
        )
    } else {
        format!(
            r#"/* WiLi OS 0.5 — OVI Aurora Light Frost Theme for Mission Center (GTK4 / libadwaita) */
:root {{
  --accent-bg-color: {light_main};
  --accent-fg-color: #ffffff;
  --accent-color: {light_main};
  --window-bg-color: #f2f6fd;
  --window-fg-color: #0f172a;
  --view-bg-color: #f8fbff;
  --view-fg-color: #0f172a;
  --headerbar-bg-color: #e8f0fc;
  --headerbar-fg-color: #0f172a;
  --headerbar-border-color: rgba(15, 23, 42, 0.12);
  --sidebar-bg-color: #ebf2fc;
  --sidebar-fg-color: #1e293b;
  --card-bg-color: rgba(255, 255, 255, 0.90);
  --card-fg-color: #0f172a;
  --popover-bg-color: #ffffff;
  --popover-fg-color: #0f172a;
}}

@define-color accent_bg_color {light_main};
@define-color accent_fg_color #ffffff;
@define-color accent_color {light_main};
@define-color window_bg_color #f2f6fd;
@define-color window_fg_color #0f172a;
@define-color view_bg_color #f8fbff;
@define-color view_fg_color #0f172a;
@define-color headerbar_bg_color #e8f0fc;
@define-color headerbar_fg_color #0f172a;
@define-color sidebar_bg_color #ebf2fc;
@define-color sidebar_fg_color #1e293b;
@define-color card_bg_color rgba(255, 255, 255, 0.90);
@define-color card_fg_color #0f172a;

window.background {{
  background-color: #f2f6fd;
  background-image:
    radial-gradient(ellipse at 14% 10%, rgba({rgb}, 0.14), transparent 52%),
    radial-gradient(ellipse at 86% 85%, rgba(168, 85, 247, 0.10), transparent 55%),
    linear-gradient(150deg, #f4f7fd 0%, #ebf2fc 55%, #f2f5fc 100%);
  color: #0f172a;
  border-radius: 14px;
  border: 1px solid rgba(15, 23, 42, 0.14);
}}

headerbar {{
  background-color: rgba(232, 240, 252, 0.95);
  border-bottom: 1px solid rgba(15, 23, 42, 0.10);
  box-shadow: none;
  min-height: 44px;
}}

windowcontrols button {{
  min-width: 22px;
  min-height: 22px;
  padding: 4px;
  margin: 0 2px;
  background: transparent;
  box-shadow: none;
  border: none;
}}

windowcontrols button > image {{
  min-width: 13px;
  min-height: 13px;
  padding: 0;
  border-radius: 999px;
  -gtk-icon-size: 0px;
  color: transparent;
  transition: all 150ms ease;
}}

windowcontrols button.minimize > image {{
  background-color: #f59e0b;
}}
windowcontrols button.maximize > image {{
  background-color: #10b981;
}}
windowcontrols button.close > image {{
  background-color: #f43f5e;
}}

.navigation-sidebar row,
listbox row {{
  border-radius: 10px;
  margin: 2px 4px;
  transition: background-color 150ms ease;
}}

.navigation-sidebar row:selected,
listbox row:selected {{
  background-color: rgba({rgb}, 0.20);
  border: 1px solid rgba({rgb}, 0.45);
  color: #0f172a;
}}

.card,
frame > border {{
  background-color: rgba(255, 255, 255, 0.88);
  border: 1px solid rgba(15, 23, 42, 0.10);
  border-radius: 12px;
}}

viewswitcher button:checked,
viewswitcherbar button:checked,
togglebutton:checked {{
  background-color: rgba({rgb}, 0.22);
  border: 1px solid rgba({rgb}, 0.48);
  color: #0f172a;
}}
"#,
            light_main = ac.light_main,
            rgb = ac.rgb,
        )
    }
}

/// Generates the GSettings `keyfile` pre-tuning Mission Center for WiLi OS:
/// smooth animated sliding graphs, no English first-run dialog, wide sidebar layout,
/// and exact Dark/Light mode synchronization.
pub fn generate_gsettings_keyfile(dark_mode: bool) -> String {
    let style = if dark_mode { "dark" } else { "light" };
    let color_scheme = if dark_mode {
        "prefer-dark"
    } else {
        "prefer-light"
    };
    format!(
        "[io/missioncenter/MissionCenter]\n\
         first-time-running=false\n\
         window-interface-style='{style}'\n\
         window-width=1080\n\
         window-height=660\n\
         app-update-interval-u64=uint64 12\n\
         performance-page-data-points=90\n\
         performance-smooth-graphs=true\n\
         performance-sliding-graphs=true\n\
         apps-page-merged-process-stats=true\n\
         apps-page-core-count-affects-percentages=true\n\
         \n\
         [org/gnome/desktop/interface]\n\
         color-scheme='{color_scheme}'\n\
         enable-animations=true\n"
    )
}

pub fn missioncenter_xdg_dir(winos_root: &Path) -> PathBuf {
    winos_root.join("system").join("missioncenter-xdg")
}

/// Writes WiLi OS Aurora GTK4 CSS, settings.ini, and GSettings keyfile for Mission Center.
pub fn sync_missioncenter_theme(
    winos_root: &Path,
    dark_mode: bool,
    accent: AccentPreset,
) -> Result<PathBuf, String> {
    let xdg_dir = missioncenter_xdg_dir(winos_root);
    let gtk_dir = xdg_dir.join("gtk-4.0");
    let gs_dir = xdg_dir.join("glib-2.0").join("settings");
    fs::create_dir_all(&gtk_dir)
        .map_err(|e| format!("Не удалось создать {}: {e}", gtk_dir.display()))?;
    fs::create_dir_all(&gs_dir)
        .map_err(|e| format!("Не удалось создать {}: {e}", gs_dir.display()))?;

    let css = generate_gtk4_css(dark_mode, accent);
    fs::write(gtk_dir.join("gtk.css"), css)
        .map_err(|e| format!("Ошибка записи gtk.css для Mission Center: {e}"))?;

    let ini = format!(
        "[Settings]\n\
         gtk-application-prefer-dark-theme={}\n\
         gtk-font-name=DejaVu Sans 10\n\
         gtk-enable-animations=1\n\
         gtk-decoration-layout=:minimize,maximize,close\n",
        if dark_mode { 1 } else { 0 }
    );
    fs::write(gtk_dir.join("settings.ini"), ini)
        .map_err(|e| format!("Ошибка записи settings.ini для Mission Center: {e}"))?;

    let keyfile_path = gs_dir.join("keyfile");
    let keyfile = if let Ok(existing) = fs::read_to_string(&keyfile_path) {
        update_existing_keyfile(&existing, dark_mode)
    } else {
        generate_gsettings_keyfile(dark_mode)
    };
    fs::write(&keyfile_path, keyfile)
        .map_err(|e| format!("Ошибка записи GSettings keyfile для Mission Center: {e}"))?;

    Ok(xdg_dir)
}

fn update_existing_keyfile(existing: &str, dark_mode: bool) -> String {
    let style = if dark_mode { "'dark'" } else { "'light'" };
    let scheme = if dark_mode {
        "'prefer-dark'"
    } else {
        "'prefer-light'"
    };
    let mut out = Vec::new();
    let mut saw_style = false;
    let mut saw_first = false;
    let mut saw_scheme = false;
    let mut in_mc = false;
    let mut in_iface = false;

    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_mc {
                if !saw_style {
                    out.push(format!("window-interface-style={style}"));
                    saw_style = true;
                }
                if !saw_first {
                    out.push("first-time-running=false".to_string());
                    saw_first = true;
                }
            }
            if in_iface && !saw_scheme {
                out.push(format!("color-scheme={scheme}"));
                saw_scheme = true;
            }
            in_mc = trimmed == "[io/missioncenter/MissionCenter]";
            in_iface = trimmed == "[org/gnome/desktop/interface]";
            out.push(line.to_string());
            continue;
        }
        if in_mc && trimmed.starts_with("window-interface-style=") {
            out.push(format!("window-interface-style={style}"));
            saw_style = true;
        } else if in_mc && trimmed.starts_with("first-time-running=") {
            out.push("first-time-running=false".to_string());
            saw_first = true;
        } else if in_iface && trimmed.starts_with("color-scheme=") {
            out.push(format!("color-scheme={scheme}"));
            saw_scheme = true;
        } else {
            out.push(line.to_string());
        }
    }

    if in_mc {
        if !saw_style {
            out.push(format!("window-interface-style={style}"));
        }
        if !saw_first {
            out.push("first-time-running=false".to_string());
        }
    }
    if in_iface && !saw_scheme {
        out.push(format!("color-scheme={scheme}"));
    }
    if !existing.contains("[io/missioncenter/MissionCenter]") {
        return generate_gsettings_keyfile(dark_mode);
    }
    format!("{}\n", out.join("\n"))
}

fn find_missioncenter_apprun() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/opt/winos/missioncenter/AppRun"),
        PathBuf::from("/usr/bin/missioncenter"),
        PathBuf::from("build/extra-drivers/opt/winos/missioncenter/AppRun"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// Launches the WiLi OS Aurora-styled **Mission Center** monitor natively on `winos-dwm`.
pub fn launch_mission_center(
    winos_root: &Path,
    dark_mode: bool,
    accent: AccentPreset,
) -> Result<String, String> {
    let bin = find_missioncenter_apprun()
        .ok_or_else(|| "Mission Center не найден (/opt/winos/missioncenter/AppRun)".to_string())?;
    let xdg_dir = sync_missioncenter_theme(winos_root, dark_mode, accent)?;

    let mut cmd = Command::new(&bin);
    cmd.env("GDK_BACKEND", "wayland")
        .env("GSK_RENDERER", "cairo")
        .env("ADW_DISABLE_PORTAL", "1")
        .env("GSETTINGS_BACKEND", "keyfile")
        .env("XDG_CONFIG_HOME", &xdg_dir)
        .env("LANG", "ru_RU.UTF-8")
        .env("LANGUAGE", "ru")
        .env("LC_ALL", "ru_RU.UTF-8");

    if std::env::var("WINOS_DESKTOP_SESSION").as_deref() == Ok("1") {
        cmd.env_remove("DISPLAY");
    }
    for key in [
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "WINOS_ROOT",
        "FONTCONFIG_FILE",
    ] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }

    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    cmd.spawn()
        .map_err(|e| format!("Не удалось запустить Mission Center ({}): {e}", bin.display()))?;
    Ok("Запущен системный монитор Mission Center (WiLi OS Aurora)".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_dark_and_light_aurora_css_and_keyfile() {
        let dark_css = generate_gtk4_css(true, AccentPreset::Ocean);
        assert!(dark_css.contains("--window-bg-color: #080e1e;"));
        assert!(dark_css.contains("#38bdf8"));
        assert!(dark_css.contains("windowcontrols button.close"));

        let light_css = generate_gtk4_css(false, AccentPreset::Violet);
        assert!(light_css.contains("--window-bg-color: #f2f6fd;"));
        assert!(light_css.contains("#7c3aed"));

        let kf = generate_gsettings_keyfile(true);
        assert!(kf.contains("first-time-running=false"));
        assert!(kf.contains("window-interface-style='dark'"));
        assert!(kf.contains("performance-smooth-graphs=true"));
        assert!(kf.contains("performance-sliding-graphs=true"));
    }

    #[test]
    fn sync_theme_writes_and_updates_keyfile_preserving_user_keys() {
        let dir = tempfile::tempdir().unwrap();
        let xdg = sync_missioncenter_theme(dir.path(), true, AccentPreset::Ocean).unwrap();
        assert!(xdg.join("gtk-4.0/gtk.css").is_file());
        assert!(xdg.join("gtk-4.0/settings.ini").is_file());

        let kf_path = xdg.join("glib-2.0/settings/keyfile");
        let mut raw = fs::read_to_string(&kf_path).unwrap();
        raw = raw.replace(
            "window-width=1080",
            "window-width=1200\nwindow-selected-page='apps-page'",
        );
        fs::write(&kf_path, raw).unwrap();

        sync_missioncenter_theme(dir.path(), false, AccentPreset::Emerald).unwrap();
        let updated = fs::read_to_string(&kf_path).unwrap();
        assert!(updated.contains("window-interface-style='light'"));
        assert!(updated.contains("color-scheme='prefer-light'"));
        assert!(updated.contains("window-selected-page='apps-page'"));
        assert!(updated.contains("first-time-running=false"));
    }
}
