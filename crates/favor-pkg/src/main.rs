//! favor-pkg FILE — installs a .deb / .rpm / Arch package with a FavorOS window instead of a
//! terminal. The work is done by `favor-box install --gui`, whose `@@` event lines drive the
//! window; containers stay invisible.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use favor_config::i18n::pick;
use slint::ComponentHandle;

slint::include_modules!();

/// Package name from the file name: `name_ver_arch.deb`, `name-ver-rel.arch.rpm`,
/// `name-ver-rel-arch.pkg.tar.zst`.
fn name_from_file(path: &Path) -> String {
    let n = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    // Drop `count` trailing "-part"s (version, release, arch) when there are enough.
    let strip = |s: &str, count: usize| {
        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() > count { parts[..parts.len() - count].join("-") } else { s.to_string() }
    };
    if let Some(stem) = n.split(".pkg.tar").next().filter(|_| n.contains(".pkg.tar")) {
        return strip(stem, 3);
    }
    if let Some(stem) = n.strip_suffix(".rpm") {
        let no_arch = stem.rsplit_once('.').map(|(a, _)| a).unwrap_or(stem);
        return strip(no_arch, 2);
    }
    let stem = n.strip_suffix(".deb").unwrap_or(&n);
    stem.split('_').next().unwrap_or(stem).to_string()
}

/// "google-chrome-stable" → "Google Chrome Stable" (until the package says better).
fn pretty(name: &str) -> String {
    name.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn origin(path: &Path) -> String {
    let n = path.to_string_lossy().to_lowercase();
    if n.ends_with(".deb") {
        pick("Пакет .deb (Debian / Ubuntu)", ".deb package (Debian / Ubuntu)", "Пакет .deb (Debian / Ubuntu)").into()
    } else if n.ends_with(".rpm") {
        pick("Пакет .rpm (Fedora / Red Hat)", ".rpm package (Fedora / Red Hat)", "Пакет .rpm (Fedora / Red Hat)").into()
    } else {
        pick("Пакет Arch Linux", "Arch Linux package", "Пакет Arch Linux").into()
    }
}

/// Starts the program of an exported desktop entry (Exec= without field codes).
fn launch_desktop(path: &Path) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let mut inside = false;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            inside = t == "[Desktop Entry]";
            continue;
        }
        if let Some(cmd) = t.strip_prefix("Exec=").filter(|_| inside) {
            let mut clean = String::new();
            let mut it = cmd.chars().peekable();
            while let Some(c) = it.next() {
                if c == '%' {
                    if it.next() == Some('%') {
                        clean.push('%');
                    }
                    continue;
                }
                clean.push(c);
            }
            let _ = Command::new("sh").arg("-c").arg(format!("exec {clean}")).stdin(Stdio::null()).spawn();
            return;
        }
    }
}

/// One `@@KIND\tfields` event from favor-box applied to the window.
fn apply_event(ui: &PkgWindow, line: &str) {
    let Some(rest) = line.strip_prefix("@@") else { return };
    let f: Vec<&str> = rest.split('\t').collect();
    match f[0] {
        "STAGE" => ui.set_stage(f.get(1).copied().unwrap_or("").into()),
        "DETAIL" => ui.set_detail(f.get(1).copied().unwrap_or("").into()),
        "PROGRESS" => {
            if let Some(p) = f.get(1).and_then(|v| v.parse::<f32>().ok()) {
                ui.set_progress(p.max(ui.get_progress()));
            }
        }
        "INFO" => {
            if let Some(n) = f.get(1).filter(|n| !n.is_empty()) {
                ui.set_app_name(pretty(n).into());
            }
            ui.set_version(f.get(2).copied().unwrap_or("").into());
            ui.set_summary(f.get(3).copied().unwrap_or("").into());
        }
        "APP" => {
            // The first program the package put into the menu: its real name and icon.
            if ui.get_open_target().is_empty() {
                if let Some(n) = f.get(1) {
                    ui.set_app_name((*n).into());
                }
                if let Some(icon) = f.get(2).filter(|i| i.starts_with('/')) {
                    if let Ok(img) = slint::Image::load_from_path(Path::new(icon)) {
                        ui.set_app_icon(img);
                    }
                }
                if let Some(d) = f.get(3) {
                    ui.set_open_target((*d).into());
                    ui.set_can_open(true);
                }
            }
        }
        "ERROR" => {
            let msg = f.get(1).copied().unwrap_or("");
            // favor-box writes "<why> Details: <log>" in its own language (see explain_failure).
            let split = [" Подробности: ", " Details: ", " Подробиці: "].iter().find_map(|s| msg.split_once(s));
            if let Some((text, log)) = split {
                ui.set_error(text.into());
                ui.set_log_path(log.trim().into());
            } else {
                ui.set_error(msg.into());
            }
            ui.set_phase(Phase::Failed);
        }
        "DONE" => {
            ui.set_progress(100.0);
            ui.set_phase(Phase::Done);
        }
        _ => {}
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = PkgWindow::new()?;
    favor_ui::init_app("favor-pkg", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);

    let file: PathBuf = std::env::args().nth(1).map(PathBuf::from).ok_or("usage: favor-pkg FILE")?;
    ui.set_app_name(pretty(&name_from_file(&file)).into());
    ui.set_origin(origin(&file).into());

    {
        let (weak, file) = (ui.as_weak(), file.clone());
        ui.on_install(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_phase(Phase::Working);
            ui.set_stage(pick("Подготовка…", "Preparing…", "Підготовка…").into());
            let weak = ui.as_weak();
            let file = file.clone();
            std::thread::spawn(move || {
                let child = Command::new("favor-box")
                    .args(["install", "--gui"])
                    .arg(&file)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn();
                let mut child = match child {
                    Ok(c) => c,
                    Err(e) => {
                        let msg = format!("@@ERROR\tfavor-box: {e}");
                        let _ = weak.upgrade_in_event_loop(move |ui| apply_event(&ui, &msg));
                        return;
                    }
                };
                if let Some(out) = child.stdout.take() {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        let w = weak.clone();
                        let _ = w.upgrade_in_event_loop(move |ui| apply_event(&ui, &line));
                    }
                }
                let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if ui.get_phase() == Phase::Working {
                        if code == 0 {
                            apply_event(&ui, "@@DONE\t0");
                        } else {
                            let msg = format!("@@ERROR\t{}", pick("Установка не удалась.", "Installation failed.", "Встановлення не вдалося."));
                            apply_event(&ui, &msg);
                        }
                    }
                });
            });
        });
    }
    ui.on_cancel(|| {
        let _ = slint::quit_event_loop();
    });
    {
        let weak = ui.as_weak();
        ui.on_open_app(move || {
            if let Some(ui) = weak.upgrade() {
                launch_desktop(Path::new(ui.get_open_target().as_str()));
            }
            let _ = slint::quit_event_loop();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_show_log(move || {
            if let Some(ui) = weak.upgrade() {
                let log = ui.get_log_path().to_string();
                if !log.is_empty() {
                    let _ = Command::new("favor-text").arg(log).spawn();
                }
            }
        });
    }
    ui.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(name_from_file(Path::new("/d/google-chrome-stable_131.0-1_amd64.deb")), "google-chrome-stable");
        assert_eq!(pretty("google-chrome-stable"), "Google Chrome Stable");
        assert_eq!(name_from_file(Path::new("yay-bin-12.4.2-1-x86_64.pkg.tar.zst")), "yay-bin");
        assert_eq!(name_from_file(Path::new("code-1.95.3-1731513157.el8.x86_64.rpm")), "code");
    }
}
