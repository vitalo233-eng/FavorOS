//! Settings → Apps → Installed apps: every app in the menu with where it comes from (FavorOS,
//! Flathub, an Ubuntu / Fedora / Arch box, Windows) and its actions: open, remove.
//! Removal goes through the owner of the app: Flatpak, the box's package manager
//! (`favor-box remove-app`), or the program's own Windows uninstaller.

use crate::{InstalledApp, SettingsWindow};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where an app comes from (`InstalledApp.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    System = 0,
    Flatpak = 1,
    Linux = 2,
    Windows = 3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub exec: String,
    pub source: Source,
    /// Box name for [`Source::Linux`], Flatpak app id for [`Source::Flatpak`].
    pub origin: String,
    pub path: PathBuf,
}

const FLATPAK_DIR: &str = "/var/lib/favoros/flatpak";
const WINE: &str = "/opt/favoros/runtime/bin/wine";
const WINE_PREFIX: &str = "/var/lib/favoros/wineprefix";

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/root"))
}

/// Directories with `applications/` (and `icons/`), most specific first.
fn data_dirs() -> Vec<PathBuf> {
    vec![
        home().join(".local/share"),
        PathBuf::from(FLATPAK_DIR).join("exports/share"),
        home().join(".local/share/flatpak/exports/share"),
        PathBuf::from("/usr/local/share"),
        PathBuf::from("/usr/share"),
    ]
}

fn desktop_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            desktop_files(&p, out); // wine/Programs/…
        } else if p.extension().is_some_and(|x| x == "desktop") {
            out.push(p);
        }
    }
}

/// Parses one `.desktop` file (localized `Name[xx]`); hidden entries are skipped.
pub fn parse(path: &Path, text: &str, lang: &str) -> Option<Entry> {
    let mut in_entry = false;
    let mut kv: BTreeMap<String, String> = BTreeMap::new();
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            in_entry = t == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            kv.entry(k.trim().to_string()).or_insert_with(|| v.trim().to_string());
        }
    }
    let yes = |k: &str| kv.get(k).is_some_and(|v| v == "true");
    if kv.get("Type").map(String::as_str) != Some("Application") || yes("NoDisplay") || yes("Hidden") {
        return None;
    }
    let short = lang.split(['_', '-']).next().unwrap_or(lang);
    let name = kv
        .get(&format!("Name[{lang}]"))
        .or_else(|| kv.get(&format!("Name[{short}]")))
        .or_else(|| kv.get("Name"))?
        .clone();
    let exec = kv.get("Exec").cloned().unwrap_or_default();
    let id = path.file_stem()?.to_string_lossy().into_owned();
    let p = path.to_string_lossy();
    let (source, origin) = if let Some(b) = kv.get("X-FavorBox") {
        (Source::Linux, b.clone())
    } else if let Some(f) = kv.get("X-Flatpak") {
        (Source::Flatpak, f.clone())
    } else if p.contains("/flatpak/exports/") {
        (Source::Flatpak, id.clone())
    } else if p.contains("/applications/wine/") || exec.contains("wine ") || exec.contains("favor-win") {
        (Source::Windows, String::new())
    } else {
        (Source::System, String::new())
    };
    Some(Entry { id, name, icon: kv.get("Icon").cloned().unwrap_or_default(), exec, source, origin, path: path.to_path_buf() })
}

/// Every app in the menu, by name.
pub fn scan(lang: &str) -> Vec<Entry> {
    let mut seen: BTreeMap<String, Entry> = BTreeMap::new();
    for d in data_dirs() {
        let mut files = Vec::new();
        desktop_files(&d.join("applications"), &mut files);
        files.sort();
        for f in files {
            let Ok(text) = fs::read_to_string(&f) else { continue };
            if let Some(e) = parse(&f, &text, lang) {
                seen.entry(e.id.clone()).or_insert(e);
            }
        }
    }
    let mut v: Vec<Entry> = seen.into_values().filter(|e| e.id != "favor-install").collect();
    v.sort_by_key(|e| e.name.to_lowercase());
    v
}

fn find_icon(icon: &str) -> Option<PathBuf> {
    if icon.is_empty() {
        return None;
    }
    let p = Path::new(icon);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    for d in data_dirs() {
        for size in ["scalable", "256x256", "128x128", "96x96", "64x64", "48x48", "32x32"] {
            for ext in ["svg", "png"] {
                let f = d.join("icons/hicolor").join(size).join("apps").join(format!("{icon}.{ext}"));
                if f.is_file() {
                    return Some(f);
                }
            }
        }
        for ext in ["svg", "png"] {
            let f = d.join("pixmaps").join(format!("{icon}.{ext}"));
            if f.is_file() {
                return Some(f);
            }
        }
    }
    None
}

fn source_label(ui: &SettingsWindow, e: &Entry) -> String {
    match e.source {
        Source::System => ui.get_tr_app_system().to_string(),
        Source::Flatpak => "Flathub".to_string(),
        Source::Windows => "Windows".to_string(),
        Source::Linux => match e.origin.as_str() {
            "ubuntu" => "Ubuntu",
            "debian" => "Debian",
            "fedora" => "Fedora",
            "arch" => "Arch Linux",
            o => o,
        }
        .to_string(),
    }
}

thread_local! {
    static APPS: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn push(ui: &SettingsWindow) {
    let query = ui.get_apps_query().to_lowercase();
    let rows: Vec<InstalledApp> = APPS.with(|a| {
        a.borrow()
            .iter()
            .enumerate()
            .filter(|(_, e)| query.is_empty() || e.name.to_lowercase().contains(&query))
            .map(|(i, e)| InstalledApp {
                index: i as i32,
                name: SharedString::from(e.name.as_str()),
                source: source_label(ui, e).into(),
                icon: find_icon(&e.icon).and_then(|p| Image::load_from_path(&p).ok()).unwrap_or_default(),
                kind: e.source as i32,
                removable: e.source != Source::System,
            })
            .collect()
    });
    ui.set_installed_apps(ModelRc::new(VecModel::from(rows)));
}

/// Re-reads the menu (after a removal, or when the page opens).
pub fn reload(ui: &SettingsWindow) {
    let lang = favor_ui::language_code(ui.get_language());
    APPS.with(|a| *a.borrow_mut() = scan(lang));
    push(ui);
}

fn entry(i: i32) -> Option<Entry> {
    APPS.with(|a| a.borrow().get(usize::try_from(i).ok()?).cloned())
}

fn spawn_quiet(c: &mut Command) -> std::io::Result<std::process::Child> {
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

/// Starts the app like the menu does (field codes dropped).
fn open(e: &Entry) {
    let cmd: Vec<&str> = e.exec.split_whitespace().filter(|a| !a.starts_with('%')).collect();
    if cmd.is_empty() {
        return;
    }
    let _ = spawn_quiet(Command::new("sh").arg("-c").arg(cmd.join(" ")));
}

/// `program` as the desktop user. Settings runs as root, but the Flatpak installation and the
/// Wine prefix belong to the user: flatpak refuses a user installation as root and Wine a
/// prefix it does not own (that is why removing silently did nothing).
fn as_user(program: &str) -> Command {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() {
        let mut c = Command::new("/usr/bin/favor-box");
        c.args(["as-user", "--", program]);
        c
    } else {
        Command::new(program)
    }
}

/// What went wrong, from a finished command (last meaningful line of its output).
fn failure(out: std::io::Result<std::process::Output>) -> Result<(), String> {
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let text = format!("{}\n{}", String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&o.stdout));
            Err(text.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("").chars().take(160).collect())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Removes the app through its owner; blocks (runs on a worker thread). `Err` = why not.
fn remove(e: &Entry) -> Result<(), String> {
    match e.source {
        Source::System => Err(String::new()),
        Source::Flatpak => {
            if e.origin.is_empty() {
                return Err("no Flatpak id".into());
            }
            failure(
                as_user("flatpak")
                    .env("FLATPAK_USER_DIR", FLATPAK_DIR)
                    .env("LC_ALL", "C")
                    .args(["--user", "uninstall", "-y", "--noninteractive", &e.origin])
                    .stdin(Stdio::null())
                    .output(),
            )
        }
        Source::Linux => {
            let stem = e.id.strip_prefix(&format!("favorbox-{}-", e.origin)).unwrap_or(&e.id).to_string();
            failure(Command::new("favor-box").args(["remove-app", &e.origin, &stem]).stdin(Stdio::null()).output())
        }
        Source::Windows => remove_windows(e),
    }
}

/// Windows program: its own uninstaller (found by name in Wine's list of installed programs);
/// without one, its menu entry goes.
fn remove_windows(e: &Entry) -> Result<(), String> {
    let wine = || {
        let mut c = as_user(WINE);
        c.env("WINEPREFIX", WINE_PREFIX).env("WINEDEBUG", "-all");
        c
    };
    let list = wine().args(["uninstaller", "--list"]).stdin(Stdio::null()).output();
    let name = e.name.to_lowercase();
    // Lines: "{GUID}|||Display Name"
    let guid = list.ok().and_then(|o| {
        String::from_utf8_lossy(&o.stdout).lines().find_map(|l| {
            let (g, n) = l.split_once("|||")?;
            let n = n.trim().to_lowercase();
            (n.contains(&name) || name.contains(&n)).then(|| g.trim().to_string())
        })
    });
    match guid {
        // The program's own uninstaller (it may show its windows; this waits for it).
        Some(g) => failure(wine().args(["uninstaller", "--remove", &g]).stdin(Stdio::null()).output()),
        None => fs::remove_file(&e.path).map_err(|err| err.to_string()),
    }
}

/// Extracts the Windows executable/shortcut path from an Exec line like `favor-win "/path/app.lnk" %f`.
fn windows_target_from_exec(exec: &str) -> Option<String> {
    let rest = exec
        .trim()
        .strip_prefix("favor-win ")
        .or_else(|| exec.trim().strip_prefix("/usr/bin/favor-win "))?
        .trim();
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        let target = quoted[..end].trim();
        return (!target.is_empty()).then(|| target.to_string());
    }
    let tok = rest.split_whitespace().next()?;
    (!tok.is_empty() && !tok.starts_with('%')).then(|| tok.to_string())
}

/// Index (in the full list) of the app with desktop id `id`.
pub fn index_of(id: &str) -> Option<i32> {
    APPS.with(|a| a.borrow().iter().position(|e| e.id == id)).and_then(|i| i32::try_from(i).ok())
}

pub fn wire(ui: &SettingsWindow) {
    reload(ui);
    {
        let weak = ui.as_weak();
        ui.on_apps_search(move || {
            if let Some(ui) = weak.upgrade() {
                push(&ui);
            }
        });
    }
    ui.on_app_open(|i| {
        if let Some(e) = entry(i) {
            open(&e);
        }
    });
    ui.on_app_compat(|i| {
        if let Some(e) = entry(i) {
            if let Some(target) = windows_target_from_exec(&e.exec) {
                let _ = Command::new("favor-win")
                    .args(["compat", &target])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
        }
    });
    {
        let weak = ui.as_weak();
        ui.on_repair_windows(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_win_repair_busy(true);
            ui.set_win_repair_message("".into());
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let out = Command::new("favor-win")
                    .arg("repair")
                    .stdin(Stdio::null())
                    .output();
                let msg = match out {
                    Ok(o) if o.status.success() => {
                        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        if s.is_empty() {
                            favor_config::i18n::pick(
                                "Слой Windows восстановлен.",
                                "Windows layer repaired.",
                                "Шар Windows відновлено.",
                            )
                            .to_string()
                        } else {
                            s
                        }
                    }
                    Ok(o) => {
                        let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        if e.is_empty() {
                            format!("favor-win repair exited with {:?}", o.status.code())
                        } else {
                            e
                        }
                    }
                    Err(e) => e.to_string(),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_win_repair_busy(false);
                        ui.set_win_repair_message(msg.into());
                    }
                });
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_app_remove(move |i| {
            let Some(e) = entry(i) else { return };
            let Some(ui) = weak.upgrade() else { return };
            ui.set_app_busy(i);
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let res = remove(&e);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_app_busy(-1);
                        if let Err(why) = res {
                            let text = if why.is_empty() { e.name.clone() } else { format!("{} — {why}", e.name) };
                            ui.set_app_error(SharedString::from(text.as_str()));
                        }
                        reload(&ui);
                    }
                });
            });
        });
    }
    let _ = ui.get_installed_apps().row_count();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_recognised() {
        let p = Path::new("/home/u/.local/share/applications/favorbox-fedora-gimp.desktop");
        let e = parse(p, "[Desktop Entry]\nX-FavorBox=fedora\nType=Application\nName=GIMP\nName[ru]=ГИМП\nExec=gimp %U\n", "ru").unwrap();
        assert_eq!((e.source, e.origin.as_str(), e.name.as_str()), (Source::Linux, "fedora", "ГИМП"));
        let f = parse(Path::new("/var/lib/favoros/flatpak/exports/share/applications/org.gimp.GIMP.desktop"), "[Desktop Entry]\nType=Application\nName=GIMP\nExec=flatpak run org.gimp.GIMP\nX-Flatpak=org.gimp.GIMP\n", "en").unwrap();
        assert_eq!((f.source, f.origin.as_str()), (Source::Flatpak, "org.gimp.GIMP"));
        let w = parse(Path::new("/home/u/.local/share/applications/wine/Programs/WinBox.desktop"), "[Desktop Entry]\nType=Application\nName=WinBox\nExec=env WINEPREFIX=/home/u/.wine wine C:\\\\x.lnk\n", "en").unwrap();
        assert_eq!(w.source, Source::Windows);
        assert!(parse(p, "[Desktop Entry]\nType=Application\nName=X\nExec=x\nNoDisplay=true\n", "en").is_none());
    }
}
