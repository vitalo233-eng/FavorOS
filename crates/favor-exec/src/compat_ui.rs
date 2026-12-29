//! «Compatibility» window of one Windows program (`favor-win compat <program>`, the Files menu):
//! the Windows version it sees, the graphics path (DXVK / WineD3D), extra launch arguments, the
//! log of its last failed start, and buttons to install the common runtimes and to open its
//! folder. The choices are kept by `app_overrides` and applied at every start.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use favor_config::i18n::pick;
use favor_config::tr;

use crate::app_overrides::{self, AppOverrides};
use crate::fixer::{self, Component};

/// Windows versions offered: (stored value, label). The first one is "decide automatically".
pub const VERSIONS: [(&str, &str); 6] =
    [("", ""), ("win11", "11"), ("win10", "10"), ("win81", "8.1"), ("win7", "7"), ("winxp", "XP")];
/// Graphics paths offered: stored value; the first one is automatic.
pub const GRAPHICS: [&str; 3] = ["", "dxvk", "wined3d"];
/// Display drivers offered: stored value; the first one is automatic.
pub const DISPLAY_DRIVERS: [&str; 3] = ["", "x11", "wayland"];

pub type WineCommand = Arc<dyn Fn(&[String]) -> Command + Send + Sync>;

/// What the window needs to know about the program.
pub struct Target {
    pub exe: PathBuf,
    pub drive_c: PathBuf,
    pub x86: bool,
    /// Where downloaded runtime installers are kept while they run.
    pub cache: PathBuf,
    /// Builds a Wine command in the program's environment, as its user.
    pub wine: WineCommand,
}

impl Target {
    pub fn exe_name(&self) -> String {
        self.exe.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// Stores the choices and gives the Windows version to Wine (`AppDefaults\<exe>\Version`).
pub fn store(t: &Target, o: &AppOverrides) -> Result<(), String> {
    let exe = t.exe_name();
    app_overrides::save(&t.drive_c, &exe, o).map_err(|e| e.to_string())?;
    // "Reset" also takes back "Always allow" and "Start without this window".
    if *o == AppOverrides::default() {
        let _ = favor_fileops::remember::forget(&favor_fileops::trust::Store::system(), &t.exe);
    }
    let key = format!(r"HKCU\Software\Wine\AppDefaults\{exe}");
    let argv: Vec<String> = match o.windows_version.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => ["reg", "add", &key, "/v", "Version", "/t", "REG_SZ", "/d", &app_overrides::wine_version(v, t.x86), "/f"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        None => ["reg", "delete", &key, "/v", "Version", "/f"].iter().map(|s| s.to_string()).collect(),
    };
    // Deleting a value that is not there fails; that is fine.
    let _ = (t.wine)(&argv).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    Ok(())
}

/// The log of the program's last failed start, when the last recorded failure was this program.
pub fn last_failure(exe: &Path) -> Option<String> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    let text = std::fs::read_to_string(PathBuf::from(home).join(".local/share/favoros/win-diag.log")).ok()?;
    let target = text.lines().next()?.strip_prefix("target: ")?;
    (Path::new(target) == exe).then_some(text)
}

/// The runtimes most programs want: what this one declares, both Visual C++ 2015–2022 and DirectX.
fn common_runtimes(t: &Target) -> Vec<Component> {
    let mut v = fixer::missing_before_launch(&t.exe, &t.drive_c, t.x86);
    for c in [fixer::vcredist(2015, true), fixer::vcredist(2015, false), fixer::directx_end_user()] {
        if !v.contains(&c) {
            v.push(c);
        }
    }
    v
}

fn index_of<T: PartialEq>(all: &[T], v: &T) -> i32 {
    all.iter().position(|x| x == v).unwrap_or(0) as i32
}

fn from_ui(d: &CompatDialog) -> AppOverrides {
    let version = VERSIONS.get(d.get_version_index() as usize).map(|v| v.0).unwrap_or("");
    let graphics = GRAPHICS.get(d.get_graphics_index() as usize).copied().unwrap_or("");
    let display = DISPLAY_DRIVERS.get(d.get_display_index() as usize).copied().unwrap_or("");
    AppOverrides {
        windows_version: (!version.is_empty()).then(|| version.to_string()),
        graphics: (!graphics.is_empty()).then(|| graphics.to_string()),
        display_driver: (!display.is_empty()).then(|| display.to_string()),
        args: app_overrides::split_args(d.get_args().as_str()),
    }
}

fn to_ui(d: &CompatDialog, o: &AppOverrides) {
    let versions: Vec<&str> = VERSIONS.iter().map(|v| v.0).collect();
    d.set_version_index(index_of(&versions, &o.windows_version.as_deref().unwrap_or("")));
    d.set_graphics_index(index_of(&GRAPHICS, &o.graphics.as_deref().unwrap_or("")));
    d.set_display_index(index_of(&DISPLAY_DRIVERS, &o.display_driver.as_deref().unwrap_or("")));
    d.set_args(app_overrides::join_args(&o.args).into());
}

/// Shows the window; returns when it is closed.
pub fn show(target: Target) {
    use slint::ComponentHandle;
    let Ok(d) = CompatDialog::new() else { return };
    let target = Arc::new(target);
    let auto = pick("Авто", "Auto", "Авто");
    let name = target.exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();

    d.set_dark(favor_config::Settings::load(&favor_config::favor_root()).appearance.dark);
    d.set_app_name(name.into());
    d.set_subtitle(pick("Совместимость с Windows", "Windows compatibility", "Сумісність із Windows").into());
    d.set_version_label(pick("Версия Windows", "Windows version", "Версія Windows").into());
    d.set_graphics_label(pick("Режим графики", "Graphics mode", "Режим графіки").into());
    d.set_display_label(pick("Драйвер экрана", "Display driver", "Драйвер екрана").into());
    d.set_args_label(pick("Параметры запуска", "Launch arguments", "Параметри запуску").into());
    d.set_args_hint(pick("например: -windowed -dx9", "for example: -windowed -dx9", "наприклад: -windowed -dx9").into());
    let versions: Vec<slint::SharedString> =
        VERSIONS.iter().map(|v| if v.0.is_empty() { auto.into() } else { v.1.into() }).collect();
    d.set_versions(slint::ModelRc::new(slint::VecModel::from(versions)));
    let graphics: Vec<slint::SharedString> = vec![auto.into(), "DXVK (Vulkan)".into(), "WineD3D (OpenGL)".into()];
    d.set_graphics(slint::ModelRc::new(slint::VecModel::from(graphics)));
    let displays: Vec<slint::SharedString> = vec![auto.into(), "XWayland".into(), "Wayland (HiDPI)".into()];
    d.set_display_drivers(slint::ModelRc::new(slint::VecModel::from(displays)));
    d.set_runtimes_text(pick("Установить библиотеки", "Install runtimes", "Встановити бібліотеки").into());
    d.set_folder_text(pick("Открыть папку", "Open folder", "Відкрити теку").into());
    d.set_log_text(pick("Журнал сбоя", "Failure log", "Журнал збою").into());
    d.set_reset_text(pick("Сбросить", "Reset", "Скинути").into());
    d.set_cancel_text(pick("Отмена", "Cancel", "Скасувати").into());
    d.set_save_text(pick("Сохранить", "Save", "Зберегти").into());
    to_ui(&d, &app_overrides::load(&target.drive_c, &target.exe_name()));

    {
        let weak = d.as_weak();
        d.on_cancel(move || {
            if let Some(d) = weak.upgrade() {
                let _ = d.hide();
            }
        });
    }
    {
        let weak = d.as_weak();
        let target = target.clone();
        d.on_save(move || {
            let Some(d) = weak.upgrade() else { return };
            match store(&target, &from_ui(&d)) {
                Ok(()) => {
                    let _ = d.hide();
                }
                Err(e) => d.set_status(tr!("Не удалось сохранить: {0}", "Could not save: {0}", "Не вдалося зберегти: {0}", e).into()),
            }
        });
    }
    {
        let weak = d.as_weak();
        d.on_reset(move || {
            if let Some(d) = weak.upgrade() {
                to_ui(&d, &AppOverrides::default());
            }
        });
    }
    {
        let target = target.clone();
        d.on_open_folder(move || {
            if let Some(dir) = target.exe.parent() {
                let _ = Command::new("xdg-open").arg(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            }
        });
    }
    {
        let weak = d.as_weak();
        let target = target.clone();
        d.on_toggle_log(move || {
            let Some(d) = weak.upgrade() else { return };
            if !d.get_log_open() {
                d.set_log(
                    last_failure(&target.exe)
                        .unwrap_or_else(|| {
                            pick(
                                "Сбоев при запуске этой программы не записано.",
                                "No failed start of this program has been recorded.",
                                "Збоїв під час запуску цієї програми не записано.",
                            )
                            .to_string()
                        })
                        .into(),
                );
            }
            d.set_log_open(!d.get_log_open());
        });
    }
    {
        let weak = d.as_weak();
        let target = target.clone();
        d.on_install_runtimes(move || {
            let Some(d) = weak.upgrade() else { return };
            d.set_busy(true);
            let weak = d.as_weak();
            let target = target.clone();
            std::thread::spawn(move || {
                let say = |s: &str| {
                    let (s, w) = (s.to_string(), weak.clone());
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(d) = w.upgrade() {
                            d.set_status(s.into());
                        }
                    });
                };
                let mut failed = Vec::new();
                for c in common_runtimes(&target) {
                    if let Err(e) = fixer::install(&c, &target.cache, &*target.wine, &say) {
                        failed.push(e);
                    }
                }
                let text = if failed.is_empty() {
                    pick("Библиотеки установлены.", "The runtimes are installed.", "Бібліотеки встановлено.").to_string()
                } else {
                    failed.join(" ")
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(d) = weak.upgrade() {
                        d.set_busy(false);
                        d.set_status(text.into());
                    }
                });
            });
        });
    }
    let _ = d.run();
}

slint::slint! {
    component Chip inherits Rectangle {
        in property <string> text;
        in property <bool> on;
        in property <bool> dark;
        callback clicked();
        height: 30px;
        width: max(44px, t.preferred-width + 24px);
        border-radius: 9px;
        background: root.on ? #38BDF8 : ta.has-hover ? (root.dark ? #FFFFFF22 : #0F172A1C) : (root.dark ? #FFFFFF12 : #0F172A0D);
        animate background { duration: 120ms; }
        t := Text { text: root.text; font-size: 12px; font-weight: root.on ? 700 : 500; color: root.on ? #062030 : (root.dark ? #E2E8F0 : #1E293B); }
        ta := TouchArea { clicked => { root.clicked(); } }
    }

    component Btn inherits Rectangle {
        in property <string> text;
        in property <bool> primary;
        in property <bool> dark;
        in property <bool> enabled: true;
        callback clicked();
        height: 34px;
        width: t.preferred-width + 30px;
        border-radius: 10px;
        opacity: root.enabled ? 1 : 0.45;
        background: root.primary ? (ta.has-hover ? #5CCBFA : #38BDF8) : ta.has-hover ? (root.dark ? #FFFFFF22 : #0F172A1C) : (root.dark ? #FFFFFF12 : #0F172A0D);
        animate background { duration: 120ms; }
        t := Text { text: root.text; font-size: 13px; font-weight: root.primary ? 700 : 500; color: root.primary ? #062030 : (root.dark ? #F1F5F9 : #0F172A); }
        ta := TouchArea { enabled: root.enabled; clicked => { root.clicked(); } }
    }

    export component CompatDialog inherits Window {
        in property <bool> dark: true;
        in property <string> app-name;
        in property <string> subtitle;
        in property <string> version-label;
        in property <string> graphics-label;
        in property <string> display-label;
        in property <string> args-label;
        in property <string> args-hint;
        in property <[string]> versions;
        in property <[string]> graphics;
        in property <[string]> display-drivers;
        in-out property <int> version-index;
        in-out property <int> graphics-index;
        in-out property <int> display-index;
        in-out property <string> args <=> input.text;
        in property <string> runtimes-text;
        in property <string> folder-text;
        in property <string> log-text;
        in property <string> reset-text;
        in property <string> cancel-text;
        in property <string> save-text;
        in property <bool> busy;
        in property <string> status;
        in-out property <bool> log-open;
        in property <string> log;
        callback save();
        callback reset();
        callback cancel();
        callback install-runtimes();
        callback open-folder();
        callback toggle-log();
        property <color> fg: root.dark ? #F1F5F9 : #0F172A;
        property <color> dim: root.dark ? #A9B4C7 : #475569;
        title: root.app-name;
        width: 600px;
        height: col.preferred-height;
        background: root.dark ? #0D1426F2 : #F7F9FDF2;
        Rectangle { x: -60px; y: -80px; width: 240px; height: 240px; border-radius: 120px; background: @radial-gradient(circle, #38BDF83A 0%, #38BDF800 70%); }
        Rectangle { x: parent.width - 170px; y: parent.height - 150px; width: 220px; height: 220px; border-radius: 110px; background: @radial-gradient(circle, #A78BFA30 0%, #A78BFA00 70%); }
        col := VerticalLayout {
            padding: 24px;
            spacing: 16px;
            HorizontalLayout {
                spacing: 14px;
                Rectangle {
                    width: 44px;
                    height: 44px;
                    border-radius: 14px;
                    background: #38BDF833;
                    // Four panes of a window.
                    for i in 4: Rectangle {
                        x: 12px + mod(i, 2) * 11px;
                        y: 12px + floor(i / 2) * 11px;
                        width: 9px;
                        height: 9px;
                        border-radius: 2px;
                        background: #38BDF8;
                    }
                }
                VerticalLayout {
                    alignment: center;
                    spacing: 4px;
                    Text { text: root.app-name; font-size: 17px; font-weight: 700; overflow: elide; color: root.fg; }
                    Text { text: root.subtitle; font-size: 13px; color: root.dim; }
                }
            }
            VerticalLayout {
                spacing: 8px;
                Text { text: root.version-label; font-size: 12px; font-weight: 600; color: root.dim; }
                HorizontalLayout {
                    alignment: start;
                    spacing: 6px;
                    for label[i] in root.versions: Chip {
                        text: label;
                        dark: root.dark;
                        on: root.version-index == i;
                        clicked => { root.version-index = i; }
                    }
                }
            }
            VerticalLayout {
                spacing: 8px;
                Text { text: root.graphics-label; font-size: 12px; font-weight: 600; color: root.dim; }
                HorizontalLayout {
                    alignment: start;
                    spacing: 6px;
                    for label[i] in root.graphics: Chip {
                        text: label;
                        dark: root.dark;
                        on: root.graphics-index == i;
                        clicked => { root.graphics-index = i; }
                    }
                }
            }
            VerticalLayout {
                spacing: 8px;
                Text { text: root.display-label; font-size: 12px; font-weight: 600; color: root.dim; }
                HorizontalLayout {
                    alignment: start;
                    spacing: 6px;
                    for label[i] in root.display-drivers: Chip {
                        text: label;
                        dark: root.dark;
                        on: root.display-index == i;
                        clicked => { root.display-index = i; }
                    }
                }
            }
            VerticalLayout {
                spacing: 8px;
                Text { text: root.args-label; font-size: 12px; font-weight: 600; color: root.dim; }
                Rectangle {
                    height: 36px;
                    border-radius: 10px;
                    background: root.dark ? #FFFFFF12 : #0F172A0D;
                    border-width: input.has-focus ? 1.5px : 0px;
                    border-color: #38BDF8;
                    if input.text == "": Text { x: 12px; width: parent.width - 24px; text: root.args-hint; font-size: 13px; color: root.dark ? #64748B : #94A3B8; vertical-alignment: center; horizontal-alignment: left; }
                    input := TextInput { x: 12px; width: parent.width - 24px; height: parent.height; font-size: 13px; color: root.fg; single-line: true; vertical-alignment: center; }
                }
            }
            HorizontalLayout {
                alignment: start;
                spacing: 8px;
                Btn { text: root.runtimes-text; dark: root.dark; enabled: !root.busy; clicked => { root.install-runtimes(); } }
                Btn { text: root.folder-text; dark: root.dark; clicked => { root.open-folder(); } }
                Btn { text: root.log-text; dark: root.dark; clicked => { root.toggle-log(); } }
            }
            if root.busy: Rectangle {
                height: 6px;
                border-radius: 3px;
                background: root.dark ? #FFFFFF14 : #0F172A14;
                clip: true;
                Rectangle {
                    width: parent.width * 0.32;
                    x: (parent.width - self.width) * (0.5 + 0.5 * sin(animation-tick() * 360deg / 1.6s));
                    border-radius: 3px;
                    background: #38BDF8;
                }
            }
            if root.status != "": Text { text: root.status; font-size: 12px; wrap: word-wrap; color: root.dim; }
            if root.log-open: Rectangle {
                height: 170px;
                border-radius: 10px;
                background: root.dark ? #00000040 : #0F172A0D;
                clip: true;
                Flickable {
                    x: 10px;
                    y: 8px;
                    width: parent.width - 20px;
                    height: parent.height - 16px;
                    content-height: log-t.preferred-height;
                    log-t := Text { width: parent.width; text: root.log; font-family: "monospace"; font-size: 11px; wrap: word-wrap; color: root.dim; }
                }
            }
            HorizontalLayout {
                spacing: 8px;
                Btn { text: root.reset-text; dark: root.dark; clicked => { root.reset(); } }
                Rectangle { horizontal-stretch: 1; }
                Btn { text: root.cancel-text; dark: root.dark; clicked => { root.cancel(); } }
                Btn { text: root.save-text; dark: root.dark; primary: true; enabled: !root.busy; clicked => { root.save(); } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_log_only_for_its_program() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".local/share/favoros");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("win-diag.log"), "target: /c/Games/a.exe\nexit_code: Some(1)\n").unwrap();
        // SAFETY: the only test in this crate that changes HOME.
        unsafe { std::env::set_var("HOME", home.path()) };
        assert!(last_failure(Path::new("/c/Games/a.exe")).is_some());
        assert!(last_failure(Path::new("/c/Games/b.exe")).is_none());
    }
}
