//! Installed applications for the dock, the overview grid and search: freedesktop
//! `.desktop` entries from the system and Flatpak exports, plus FavorOS's own apps.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use favor_config::versions;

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
    /// Of a program that is in several places (`favor_config::versions`): its key, …
    pub program: String,
    /// … the place this entry is from, empty while the person has not chosen, …
    pub version: String,
    /// … all places and the entries of all of them.
    pub versions: Vec<String>,
    pub version_ids: Vec<String>,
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
    if map.get("X-FavorOS-Needs").is_some_and(|part| !favor_config::board::has(part)) {
        return None;
    }
    let list = |k: &str| -> Vec<String> {
        localized(&map, k, lang).map(|v| v.split(';').filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default()
    };
    let mut exec = parse_exec(map.get("Exec")?);
    if exec.is_empty() {
        return None;
    }
    let asks = exec.get(1).is_some_and(|a| a == "ask-app");
    // Chromium-based programs get the switches that make them tell where the text cursor is.
    let mut rest = exec.split_off(1);
    favor_config::text_cursor::add_flags(std::path::Path::new("/"), &exec[0], &mut rest);
    exec.append(&mut rest);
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
        program: map.get(versions::KEY_PROGRAM).cloned().unwrap_or_default(),
        version: map.get(versions::KEY_PLACE).filter(|_| !asks).cloned().unwrap_or_default(),
        versions: map.get(versions::KEY_PLACES).map(|v| versions::list(v)).unwrap_or_default(),
        version_ids: map.get(versions::KEY_IDS).map(|v| versions::list(v)).unwrap_or_default(),
    })
}

/// `[Desktop Action]` of an entry: what the program offers in the menu of its icon. For Windows
/// programs this is the jump list (`favor-exec`, `jump_lists`).
#[derive(Debug, Clone, PartialEq)]
pub struct EntryAction {
    pub name: String,
    pub exec: Vec<String>,
    pub separator_before: bool,
}

/// The actions of a desktop entry in the order of `Actions`, without "New window", which the menu
/// has for every program.
pub fn parse_actions(text: &str, lang: &str) -> Vec<EntryAction> {
    let mut groups: HashMap<&str, HashMap<String, String>> = HashMap::new();
    let mut group = "";
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name;
        } else if let Some((k, v)) = line.split_once('=').filter(|_| !line.starts_with('#')) {
            groups.entry(group).or_default().insert(k.trim().to_string(), unescape(v.trim()));
        }
    }
    let Some(order) = groups.get("Desktop Entry").and_then(|e| e.get("Actions")) else { return Vec::new() };
    order
        .split(';')
        .filter(|id| !matches!(id.to_ascii_lowercase().replace(['-', '_'], "").as_str(), "" | "newwindow" | "windownew"))
        .filter_map(|id| {
            let action = groups.get(format!("Desktop Action {id}").as_str())?;
            let mut exec = parse_exec(action.get("Exec")?);
            if exec.is_empty() {
                return None;
            }
            let mut rest = exec.split_off(1);
            favor_config::text_cursor::add_flags(Path::new("/"), &exec[0], &mut rest);
            exec.append(&mut rest);
            Some(EntryAction {
                name: localized(action, "Name", lang).filter(|n| !n.is_empty())?.clone(),
                exec,
                separator_before: action.get("X-FavorOS-Separator").is_some_and(|v| v == "true"),
            })
        })
        .collect()
}

/// The entry that stands in the menu for `id` now, when another version of the program has been
/// chosen: places in the dock and in the applications grid follow it.
pub fn moved_to<'a>(catalog: &'a [App], id: &str) -> Option<&'a str> {
    if catalog.iter().any(|a| a.id.eq_ignore_ascii_case(id)) {
        return None;
    }
    catalog.iter().find(|a| a.version_ids.iter().any(|v| v.eq_ignore_ascii_case(id))).map(|a| a.id.as_str())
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

/// What was read from a desktop entry, and the state of the file then.
struct Read {
    changed: (i64, i64),
    size: u64,
    entry: Option<App>,
}

/// Entries read before, for one language and one set of found parts of the device.
#[derive(Default)]
struct ReadBefore {
    lang: String,
    parts: Option<std::time::SystemTime>,
    entries: HashMap<PathBuf, Read>,
}

/// A program that has just been put in place may miss a part its entry depends on: the entry is
/// read again until it has been there this long, in seconds.
const SETTLED: i64 = 60;

/// A desktop entry, read and parsed only when the file is another one than the last time: the
/// lists are asked for while a finger pulls them up.
fn entry_of(file: &Path, id: &str, lang: &str) -> Option<App> {
    use std::os::unix::fs::MetadataExt;
    static BEFORE: std::sync::Mutex<Option<ReadBefore>> = std::sync::Mutex::new(None);
    let read = || std::fs::read_to_string(file).ok().and_then(|t| parse_desktop(id, &t, lang));
    let (Ok(meta), Ok(mut before)) = (std::fs::metadata(file), BEFORE.lock()) else { return read() };
    let parts = std::fs::metadata(favor_config::board::FOUND).and_then(|m| m.modified()).ok();
    let before = before.get_or_insert_with(ReadBefore::default);
    if before.lang != lang || before.parts != parts {
        *before = ReadBefore { lang: lang.to_string(), parts, entries: HashMap::new() };
    }
    let (changed, size) = ((meta.ctime(), meta.ctime_nsec()), meta.len());
    if let Some(r) = before.entries.get(file).filter(|r| r.changed == changed && r.size == size) {
        return r.entry.clone();
    }
    let entry = read();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    if now - changed.0 > SETTLED {
        before.entries.insert(file.to_path_buf(), Read { changed, size, entry: entry.clone() });
    } else {
        before.entries.remove(file);
    }
    entry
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
            let entry = entry_of(&f, &id, lang);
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
        // A game of Steam: its shortcut starts `steam://rungameid/N`.
        .or_else(|| {
            let run = format!("steam://rungameid/{}", id.strip_prefix("steam_app_").filter(|n| n.parse::<u32>().is_ok())?);
            apps.iter().find(|a| a.exec.iter().any(|arg| *arg == run))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_of_an_entry() {
        let text = "[Desktop Entry]\nType=Application\nName=App\nExec=app\nActions=new-window;private;jump1;none;\n\n\
            [Desktop Action new-window]\nName=New Window\nExec=app --new\n\n\
            [Desktop Action private]\nName=New Private Window\nName[ru]=Приватное окно\nExec=app --private %u\n\n\
            [Desktop Action jump1]\nName=a\\\\b 100%\nExec=favor-win \"/x/1 $.lnk\" \"100%%\"\nX-FavorOS-Separator=true\n";
        let got = parse_actions(text, "ru");
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].name.as_str(), &got[0].exec[..]), ("Приватное окно", &["app".to_string(), "--private".into()][..]));
        assert_eq!(got[1].name, "a\\b 100%");
        assert_eq!(got[1].exec, ["favor-win", "/x/1 $.lnk", "100%"]);
        assert!(got[1].separator_before && !got[0].separator_before);
        assert!(parse_actions("[Desktop Entry]\nName=App\n", "ru").is_empty());
    }

    #[test]
    fn places_follow_the_chosen_version() {
        let text = "[Desktop Entry]\nX-FavorProgram=gimp\nX-FavorVersion=arch\nX-FavorVersions=ubuntu;arch;\nX-FavorVersionIds=favorbox-ubuntu-gimp;favorbox-arch-gimp;\nType=Application\nName=GIMP\nExec=EXEC\n";
        let a = parse_desktop("favorbox-arch-gimp", &text.replace("EXEC", "favor-box run arch --as-user -- gimp %U"), "en").unwrap();
        assert_eq!((a.program.as_str(), a.version.as_str(), a.versions.len()), ("gimp", "arch", 2));
        let asks = parse_desktop("x", &text.replace("EXEC", "favor-box ask-app gimp arch %U -- favor-box run arch -- gimp %U"), "en").unwrap();
        assert_eq!(asks.version, "");
        let all = [a];
        assert_eq!(moved_to(&all, "favorbox-ubuntu-gimp"), Some("favorbox-arch-gimp"));
        assert_eq!(moved_to(&all, "favorbox-arch-gimp"), None);
        assert_eq!(moved_to(&all, "firefox"), None);
    }

    #[test]
    fn the_browser_takes_the_place_of_firefox() {
        let own = parse_desktop("favor-browser", include_str!("../../../os-builder/browser/favor-browser.desktop"), "ru").unwrap();
        assert!(own.versions.is_empty());
        let all = [own];
        assert_eq!(moved_to(&all, "firefox"), Some("favor-browser"));
    }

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
    fn a_game_of_steam_is_found_by_its_number() {
        let entry = |id: &str, n: u32| {
            parse_desktop(id, &format!("[Desktop Entry]\nType=Application\nName={id}\nExec=steam steam://rungameid/{n}\nIcon=steam_icon_{n}\n"), "en").unwrap()
        };
        let apps = vec![entry("Dota 2", 570), entry("Counter-Strike 2", 730)];
        assert_eq!(for_window(&apps, "steam_app_730").unwrap().id, "Counter-Strike 2");
        assert!(for_window(&apps, "steam_app_73").is_none() && for_window(&apps, "steam_app_").is_none());
    }

    /// The entry of a program that was put in place a moment ago may still be written on.
    #[test]
    fn a_fresh_entry_is_read_again() {
        let dir = std::env::temp_dir().join(format!("favor-apps-fresh-{}", std::process::id()));
        let apps = dir.join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        let names = |text: &str| {
            std::fs::write(apps.join("one.desktop"), text).unwrap();
            scan(std::slice::from_ref(&dir), "en").into_iter().map(|a| a.name).collect::<Vec<_>>()
        };
        assert!(names("[Desktop Entry]\nType=Application\n").is_empty());
        assert_eq!(names("[Desktop Entry]\nType=Application\nName=One\nExec=one\n"), ["One"]);
        assert_eq!(names("[Desktop Entry]\nType=Application\nName=Two\nExec=one\n"), ["Two"]);
        std::fs::remove_dir_all(&dir).unwrap();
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
