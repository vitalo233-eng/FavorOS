//! «Startup apps»: the same sources the compositor starts at login — `~/.config/autostart`
//! (`.desktop`) and the Windows Startup folder of the user. Disabling writes
//! `X-FavorOS-Autostart-enabled=false` (desktop entries) or moves the file into `Startup/.disabled`
//! (the compositor skips dot-folders), so nothing is deleted.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct StartupItem {
    pub name: String,
    pub icon: String,
    /// Executable name (to find the running process for the impact estimate).
    pub exe: String,
    pub path: PathBuf,
    pub windows: bool,
    pub enabled: bool,
}

fn desktop_value(text: &str, key: &str, lang: &str) -> Option<String> {
    let mut in_entry = false;
    let mut plain = None;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_entry = l == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            let k = k.trim();
            if k == format!("{key}[{lang}]") {
                return Some(v.trim().to_string());
            }
            if k == key && plain.is_none() {
                plain = Some(v.trim().to_string());
            }
        }
    }
    plain
}

pub fn desktop_enabled(text: &str) -> bool {
    let off = |k: &str| desktop_value(text, k, "").is_some_and(|v| v.eq_ignore_ascii_case("false"));
    !(desktop_value(text, "Hidden", "").is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || off("X-GNOME-Autostart-enabled")
        || off("X-FavorOS-Autostart-enabled"))
}

/// Sets `X-FavorOS-Autostart-enabled` inside `[Desktop Entry]` (and clears `Hidden`).
pub fn set_desktop_enabled(text: &str, enabled: bool) -> String {
    let mut out = Vec::new();
    let mut in_entry = false;
    let mut written = false;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            if in_entry && !written {
                out.push(format!("X-FavorOS-Autostart-enabled={enabled}"));
                written = true;
            }
            in_entry = t == "[Desktop Entry]";
        } else if in_entry {
            let key = t.split_once('=').map(|(k, _)| k.trim());
            if matches!(key, Some("X-FavorOS-Autostart-enabled") | Some("X-GNOME-Autostart-enabled") | Some("Hidden")) {
                continue;
            }
        }
        out.push(l.to_string());
    }
    if !written {
        out.push(format!("X-FavorOS-Autostart-enabled={enabled}"));
    }
    out.join("\n") + "\n"
}

/// Startup folder `C:\Users\<user>\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup`.
pub fn windows_startup_dir(favor_root: &Path, user: &str) -> PathBuf {
    let user = if user.trim().is_empty() { "User" } else { user.trim() };
    favor_root.join("drive_c/Users").join(user).join("AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup")
}

pub fn xdg_dir() -> Option<PathBuf> {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(c) if !c.trim().is_empty() => Some(PathBuf::from(c).join("autostart")),
        _ => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/autostart")),
    }
}

pub fn list(xdg: Option<&Path>, win_startup: &Path, lang: &str) -> Vec<StartupItem> {
    let mut out = Vec::new();
    if let Some(dir) = xdg {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "desktop") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let exec = desktop_value(&text, "Exec", "").unwrap_or_default();
            let exe = exec.split_whitespace().find(|t| !t.contains('=') && *t != "env").unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
            out.push(StartupItem {
                name: desktop_value(&text, "Name", lang).unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned()),
                icon: desktop_value(&text, "Icon", "").unwrap_or_default(),
                exe,
                enabled: desktop_enabled(&text),
                path,
                windows: false,
            });
        }
    }
    for (dir, enabled) in [(win_startup.to_path_buf(), true), (win_startup.join(".disabled"), false)] {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") || !path.is_file() {
                continue;
            }
            let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            out.push(StartupItem { name: stem, icon: String::new(), exe: name, path, windows: true, enabled });
        }
    }
    out.sort_by_key(|i| i.name.to_lowercase());
    out
}

/// Enables/disables an item; returns its new path.
pub fn set_enabled(item: &StartupItem, enabled: bool) -> std::io::Result<PathBuf> {
    if !item.windows {
        let text = fs::read_to_string(&item.path)?;
        fs::write(&item.path, set_desktop_enabled(&text, enabled))?;
        return Ok(item.path.clone());
    }
    let file = item.path.file_name().unwrap_or_default();
    let parent = item.path.parent().unwrap_or(Path::new("."));
    let target = if enabled {
        if parent.file_name().is_some_and(|n| n == ".disabled") {
            parent.parent().unwrap_or(parent).join(file)
        } else {
            return Ok(item.path.clone());
        }
    } else {
        if parent.file_name().is_some_and(|n| n == ".disabled") {
            return Ok(item.path.clone());
        }
        let d = parent.join(".disabled");
        fs::create_dir_all(&d)?;
        d.join(file)
    };
    fs::rename(&item.path, &target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_toggle_roundtrip() {
        let t = "[Desktop Entry]\nType=Application\nName=Telegram\nName[ru]=Телеграм\nExec=env A=1 /usr/bin/telegram -startintray\nX-GNOME-Autostart-enabled=true\n\n[Desktop Action x]\nName=X\n";
        assert!(desktop_enabled(t));
        let off = set_desktop_enabled(t, false);
        assert!(!desktop_enabled(&off));
        assert!(off.contains("X-FavorOS-Autostart-enabled=false\n\n[Desktop Action x]") || off.contains("X-FavorOS-Autostart-enabled=false\n[Desktop Action x]"));
        assert!(!off.contains("X-GNOME-Autostart-enabled"));
        assert!(desktop_enabled(&set_desktop_enabled(&off, true)));
        assert!(!desktop_enabled("[Desktop Entry]\nHidden=true\n"));
    }

    #[test]
    fn list_and_toggle_both_kinds() {
        let d = tempfile::tempdir().unwrap();
        let xdg = d.path().join("autostart");
        let win = d.path().join("Startup");
        fs::create_dir_all(&xdg).unwrap();
        fs::create_dir_all(&win).unwrap();
        fs::write(xdg.join("tg.desktop"), "[Desktop Entry]\nName=Telegram\nName[uk]=Телеграм\nExec=env A=1 /usr/bin/telegram -x\nIcon=telegram\n").unwrap();
        fs::write(win.join("Tool.exe"), b"MZ").unwrap();
        fs::write(win.join("desktop.ini"), b"").unwrap();
        let items = list(Some(&xdg), &win, "uk");
        assert_eq!(items.len(), 2);
        let tg = items.iter().find(|i| !i.windows).unwrap();
        assert_eq!((tg.name.as_str(), tg.exe.as_str(), tg.enabled), ("Телеграм", "telegram", true));
        let tool = items.iter().find(|i| i.windows).unwrap().clone();
        let moved = set_enabled(&tool, false).unwrap();
        assert!(moved.ends_with(".disabled/Tool.exe") && moved.exists());
        let items = list(Some(&xdg), &win, "en");
        let tool = items.iter().find(|i| i.windows).unwrap().clone();
        assert!(!tool.enabled);
        let back = set_enabled(&tool, true).unwrap();
        assert_eq!(back, win.join("Tool.exe"));
        set_enabled(&tg, false).unwrap();
        assert!(!list(Some(&xdg), &win, "en").iter().find(|i| !i.windows).unwrap().enabled);
    }
}
