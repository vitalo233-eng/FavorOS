//! Installed applications for the dock, the overview grid and search: freedesktop
//! `.desktop` entries from the system and Flatpak exports, plus FavorOS's own apps.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct App {
    /// Desktop file id (`org.gnome.Calculator`), used for pinning and window matching.
    pub id: String,
    pub name: String,
    pub generic: String,
    pub comment: String,
    pub keywords: Vec<String>,
    pub exec: Vec<String>,
    pub icon: String,
    pub terminal: bool,
    pub categories: Vec<String>,
    pub wm_class: String,
}

/// `Name[ru]` beats `Name[ru_UA]`-less fallback beats `Name`.
fn localized<'a>(map: &'a HashMap<String, String>, key: &str, lang: &str) -> Option<&'a String> {
    map.get(&format!("{key}[{lang}]")).or_else(|| map.get(key))
}

/// Unescapes a desktop-entry string value (`\s`, `\n`, `\t`, `\\`).
fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('s') => out.push(' '),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits `Exec` into argv, honouring quotes, and drops field codes (%f %U …).
pub fn parse_exec(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut has = false;
    let mut it = exec.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            '\\' if quoted => {
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' if !quoted => {
                if has || !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            _ => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        args.push(cur);
    }
    args.into_iter()
        .filter(|a| !(a.len() == 2 && a.starts_with('%') && a.as_bytes()[1].is_ascii_alphabetic()))
        .map(|a| a.replace("%%", "%"))
        .collect()
}

/// Parses one desktop entry. `None` for hidden/non-application entries.
pub fn parse_desktop(id: &str, text: &str, lang: &str) -> Option<App> {
    let mut map = HashMap::new();
    let mut in_entry = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_entry = l == "[Desktop Entry]";
            continue;
        }
        if !in_entry || l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            map.insert(k.trim().to_string(), unescape(v.trim()));
        }
    }
    let yes = |k: &str| map.get(k).is_some_and(|v| v == "true");
    if map.get("Type").map(String::as_str) != Some("Application") || yes("NoDisplay") || yes("Hidden") {
        return None;
    }
    if let Some(only) = map.get("OnlyShowIn") {
        if only.split(';').any(|d| !d.is_empty()) && !only.split(';').any(|d| d == "FavorOS") {
            return None;
        }
    }
    if map.get("NotShowIn").is_some_and(|n| n.split(';').any(|d| d == "FavorOS")) {
        return None;
    }
    let list = |k: &str| -> Vec<String> {
        localized(&map, k, lang).map(|v| v.split(';').filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default()
    };
    let exec = parse_exec(map.get("Exec")?);
    if exec.is_empty() {
        return None;
    }
    Some(App {
        id: id.to_string(),
        name: localized(&map, "Name", lang)?.clone(),
        generic: localized(&map, "GenericName", lang).cloned().unwrap_or_default(),
        comment: localized(&map, "Comment", lang).cloned().unwrap_or_default(),
        keywords: list("Keywords"),
        exec,
        icon: map.get("Icon").cloned().unwrap_or_default(),
        terminal: yes("Terminal"),
        categories: list("Categories"),
        wm_class: map.get("StartupWMClass").cloned().unwrap_or_default(),
    })
}

/// Directories with `applications/` in priority order (first wins for the same id).
pub fn data_dirs(flatpak_installation: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let user_data = favor_config::user_data_dir();
    if !user_data.as_os_str().is_empty() {
        v.push(user_data.clone());
        v.push(user_data.join("flatpak/exports/share"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let local = PathBuf::from(home).join(".local/share");
        if !v.contains(&local) {
            v.push(local.clone());
        }
        let user_fp = local.join("flatpak/exports/share");
        if !v.contains(&user_fp) {
            v.push(user_fp);
        }
    }
    let fp = flatpak_installation.join("exports/share");
    if !v.contains(&fp) {
        v.push(fp);
    }
    let sys_fp = PathBuf::from("/var/lib/flatpak/exports/share");
    if !v.contains(&sys_fp) {
        v.push(sys_fp);
    }
    for d in std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into()).split(':') {
        if !d.is_empty() {
            let pb = PathBuf::from(d);
            if !v.contains(&pb) {
                v.push(pb);
            }
        }
    }
    v
}

/// Scans all application directories. Sorted by name.
pub fn scan(dirs: &[PathBuf], lang: &str) -> Vec<App> {
    let mut seen = HashMap::new();
    for d in dirs {
        let apps = d.join("applications");
        let Ok(rd) = std::fs::read_dir(&apps) else { continue };
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "desktop")).collect();
        files.sort();
        for f in files {
            let id = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if seen.contains_key(&id) {
                continue;
            }
            let entry = std::fs::read_to_string(&f).ok().and_then(|t| parse_desktop(&id, &t, lang));
            seen.insert(id, entry);
        }
    }
    // Live / installer session (booted from the stick); also built into favor-monitor via #[path].
    let live = std::fs::read_to_string("/proc/cmdline")
        .map(|c| c.split_whitespace().any(|w| w == "favoros.live=1" || w == "favoros.installer=1"))
        .unwrap_or(false);
    let mut v: Vec<App> = seen
        .into_values()
        .flatten()
        // «Install FavorOS» belongs to the system booted from the stick, not the installed one.
        .filter(|a| live || a.id != "favor-install")
        .collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

/// Finds an icon file for an `Icon=` value: absolute path, hicolor/Adwaita theme (largest
/// raster or scalable), FavorOS extracted/custom icon folders, or pixmaps.
pub fn find_icon(dirs: &[PathBuf], icon: &str) -> Option<PathBuf> {
    let icon = icon.trim();
    if icon.is_empty() {
        return None;
    }
    let p = Path::new(icon);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let stem = icon
        .strip_suffix(".png")
        .or_else(|| icon.strip_suffix(".svg"))
        .or_else(|| icon.strip_suffix(".xpm"))
        .unwrap_or(icon);
    const SIZES: [&str; 9] = ["scalable", "512x512", "256x256", "128x128", "96x96", "64x64", "48x48", "32x32", "24x24"];
    for d in dirs {
        for theme in ["hicolor", "Adwaita"] {
            for size in SIZES {
                for ext in ["svg", "png"] {
                    let f = d.join("icons").join(theme).join(size).join("apps").join(format!("{stem}.{ext}"));
                    if f.is_file() {
                        return Some(f);
                    }
                }
            }
        }
        for sub in ["favor-custom", "favorwin"] {
            for ext in ["png", "svg"] {
                let f = d.join("icons").join(sub).join(format!("{stem}.{ext}"));
                if f.is_file() {
                    return Some(f);
                }
            }
        }
        for ext in ["svg", "png"] {
            let f = d.join("icons").join(format!("{stem}.{ext}"));
            if f.is_file() {
                return Some(f);
            }
        }
        for ext in ["svg", "png", "xpm"] {
            let f = d.join("pixmaps").join(format!("{stem}.{ext}"));
            if f.is_file() {
                return Some(f);
            }
        }
    }
    None
}

/// Path of the `.desktop` file for app `id` (first data dir that has it).
pub fn desktop_file_path(dirs: &[PathBuf], id: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join("applications").join(format!("{id}.desktop"))).find(|p| p.is_file())
}

/// Search score: lower is better; `None` = no match.
pub fn score(app: &App, query: &str) -> Option<u8> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(9);
    }
    let name = app.name.to_lowercase();
    if name.starts_with(&q) {
        Some(0)
    } else if name.split_whitespace().any(|w| w.starts_with(&q)) {
        Some(1)
    } else if name.contains(&q) {
        Some(2)
    } else if app.generic.to_lowercase().contains(&q) || app.keywords.iter().any(|k| k.to_lowercase().starts_with(&q)) {
        Some(3)
    } else if app.comment.to_lowercase().contains(&q) || app.id.to_lowercase().contains(&q) {
        Some(4)
    } else {
        None
    }
}

pub fn search<'a>(apps: &'a [App], query: &str) -> Vec<&'a App> {
    let mut v: Vec<(u8, &App)> = apps.iter().filter_map(|a| score(a, query).map(|s| (s, a))).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
    v.into_iter().map(|(_, a)| a).collect()
}

fn strip_exe_suffix(s: &str) -> &str {
    s.strip_suffix(".exe").unwrap_or(s)
}

/// Matches a Wayland window `app_id` to an app (id, StartupWMClass, executable name,
/// including case-insensitive Wine `.exe` matching such as `fl64.exe` / `winbox.exe`).
pub fn for_window<'a>(apps: &'a [App], app_id: &str) -> Option<&'a App> {
    let id = app_id.trim().to_lowercase();
    if id.is_empty() {
        return None;
    }
    let id_stem = strip_exe_suffix(&id);
    // An explicit StartupWMClass wins: a FavorOS entry that wraps another program owns its windows
    // even when that program's own .desktop (e.g. a Flatpak) is installed too.
    apps.iter()
        .find(|a| a.wm_class.to_lowercase() == id && a.id.to_lowercase() != id)
        .or_else(|| apps.iter().find(|a| a.id.to_lowercase() == id))
        .or_else(|| apps.iter().find(|a| a.wm_class.to_lowercase() == id))
        .or_else(|| {
            apps.iter().find(|a| {
                !a.wm_class.is_empty() && strip_exe_suffix(&a.wm_class.to_lowercase()) == id_stem
            })
        })
        .or_else(|| apps.iter().find(|a| a.id.to_lowercase().rsplit('.').next() == Some(id.as_str())))
        .or_else(|| {
            apps.iter().find(|a| {
                a.exec.first().and_then(|e| Path::new(e).file_name()).is_some_and(|n| {
                    let name = n.to_string_lossy().to_lowercase();
                    name == id || strip_exe_suffix(&name) == id_stem
                })
            })
        })
        .or_else(|| {
            apps.iter().find(|a| {
                let is_win = a
                    .exec
                    .first()
                    .and_then(|e| Path::new(e).file_name())
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("favor-win"));
                is_win
                    && a.exec.iter().skip(1).any(|arg| {
                        Path::new(arg)
                            .file_stem()
                            .is_some_and(|s| s.to_string_lossy().to_lowercase() == id_stem)
                    })
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALC: &str = "[Desktop Entry]\nName=Calculator\nName[ru]=Калькулятор\nComment=Perform calculations\nKeywords=math;arithmetic;\nKeywords[ru]=математика;\nExec=/usr/bin/flatpak run --branch=stable --command=gnome-calculator org.gnome.Calculator %U\nIcon=org.gnome.Calculator\nType=Application\nCategories=GNOME;Utility;\nStartupWMClass=gnome-calculator\n\n[Desktop Action new]\nName=New\nExec=bad\n";

    #[test]
    fn parses_and_localises() {
        let a = parse_desktop("org.gnome.Calculator", CALC, "ru").unwrap();
        assert_eq!(a.name, "Калькулятор");
        assert_eq!(a.keywords, vec!["математика"]);
        assert_eq!(a.exec, vec!["/usr/bin/flatpak", "run", "--branch=stable", "--command=gnome-calculator", "org.gnome.Calculator"]);
        assert_eq!(a.categories, vec!["GNOME", "Utility"]);
        let en = parse_desktop("x", CALC, "en").unwrap();
        assert_eq!(en.name, "Calculator");
    }

    #[test]
    fn hidden_entries_are_skipped() {
        assert!(parse_desktop("a", "[Desktop Entry]\nType=Application\nName=A\nExec=a\nNoDisplay=true\n", "en").is_none());
        assert!(parse_desktop("a", "[Desktop Entry]\nType=Link\nName=A\nURL=x\n", "en").is_none());
        assert!(parse_desktop("a", "[Desktop Entry]\nType=Application\nName=A\nExec=a\nOnlyShowIn=KDE;\n", "en").is_none());
    }

    #[test]
    fn exec_quoting_and_field_codes() {
        assert_eq!(parse_exec(r#""/opt/My App/run" --flag %f"#), vec!["/opt/My App/run", "--flag"]);
        assert_eq!(parse_exec(r#"sh -c "echo \"hi\"" %%"#), vec!["sh", "-c", "echo \"hi\"", "%"]);
        assert_eq!(parse_exec("prog\\sname"), vec!["prog\\sname"]);
    }

    #[test]
    fn search_and_window_matching() {
        let apps = vec![
            parse_desktop("org.gnome.Calculator", CALC, "en").unwrap(),
            parse_desktop("org.wezfurlong.wezterm", "[Desktop Entry]\nType=Application\nName=WezTerm\nGenericName=Terminal\nExec=wezterm start\n", "en").unwrap(),
        ];
        assert_eq!(search(&apps, "term")[0].id, "org.wezfurlong.wezterm");
        assert_eq!(search(&apps, "math")[0].id, "org.gnome.Calculator");
        assert!(search(&apps, "zzz").is_empty());
        assert_eq!(for_window(&apps, "gnome-calculator").unwrap().id, "org.gnome.Calculator");
        assert_eq!(for_window(&apps, "org.wezfurlong.wezterm").unwrap().name, "WezTerm");
        assert_eq!(for_window(&apps, "wezterm").unwrap().name, "WezTerm");
    }

    #[test]
    fn matches_wine_windows_by_startup_wm_class_and_exe_stem() {
        let apps = vec![
            parse_desktop(
                "favorwin-fl-studio-2026",
                "[Desktop Entry]\nType=Application\nName=FL Studio 2026\nExec=favor-win \"/sys/FL.lnk\"\nIcon=/tmp/fl.png\nStartupWMClass=fl64.exe\n",
                "en",
            )
            .unwrap(),
            parse_desktop(
                "favorwin-winbox",
                "[Desktop Entry]\nType=Application\nName=WinBox\nExec=favor-win \"/sys/winbox.exe\"\nIcon=/tmp/wb.png\nStartupWMClass=winbox.exe\n",
                "en",
            )
            .unwrap(),
        ];
        assert_eq!(for_window(&apps, "fl64.exe").unwrap().id, "favorwin-fl-studio-2026");
        assert_eq!(for_window(&apps, "FL64.exe").unwrap().id, "favorwin-fl-studio-2026");
        assert_eq!(for_window(&apps, "fl64").unwrap().id, "favorwin-fl-studio-2026");
        assert_eq!(for_window(&apps, "winbox.exe").unwrap().id, "favorwin-winbox");
    }

    #[test]
    fn scan_reads_directories() {
        let d = std::env::temp_dir().join(format!("favor-apps-{}", std::process::id()));
        let apps = d.join("a/applications");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(apps.join("org.gnome.Calculator.desktop"), CALC).unwrap();
        std::fs::create_dir_all(d.join("a/icons/hicolor/scalable/apps")).unwrap();
        std::fs::write(d.join("a/icons/hicolor/scalable/apps/org.gnome.Calculator.svg"), "<svg/>").unwrap();
        let dirs = vec![d.join("a")];
        let v = scan(&dirs, "ru");
        assert_eq!(v.len(), 1);
        assert!(find_icon(&dirs, &v[0].icon).unwrap().ends_with("org.gnome.Calculator.svg"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
