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
    Android = 4,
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

pub(crate) const FLATPAK_DIR: &str = "/var/lib/favoros/flatpak";
const WINE: &str = "/opt/favoros/runtime/bin/wine";
const WINE_PREFIX: &str = "/var/lib/favoros/wineprefix";

fn home() -> PathBuf {
    favor_config::user_home()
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
    if kv.get("Type").map(String::as_str) != Some("Application")
        // Out of the menu only because another version of the program is chosen: still installed.
        || (yes("NoDisplay") && !yes(favor_config::versions::KEY_HIDDEN))
        || yes("Hidden")
    {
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
    let (source, origin) = if let Some(a) = kv.get("X-FavorAndroid") {
        (Source::Android, a.clone())
    } else if let Some(b) = kv.get("X-FavorBox") {
        (Source::Linux, b.clone())
    } else if let Some(f) = kv.get("X-Flatpak") {
        (Source::Flatpak, f.clone())
    } else if p.contains("/flatpak/exports/") {
        (Source::Flatpak, id.clone())
    } else if let Some(g) = kv.get("X-FavorOS-XboxGame") {
        (Source::Windows, format!("xbox:{g}"))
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

pub(crate) fn find_icon(icon: &str) -> Option<PathBuf> {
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

/// Rows show icons at 32 px, the renderer takes single pixels of a larger picture: big ones are
/// averaged down to 64 px first.
pub(crate) fn load_icon(p: &Path) -> Option<Image> {
    const SIDE: u32 = 64;
    if p.extension().is_some_and(|e| e == "png") {
        if let Ok(img) = image::open(p) {
            if img.width() > SIDE || img.height() > SIDE {
                // Premultiplied: transparent pixels must not bleed their colour into the edge.
                let mut px = img.to_rgba8();
                for q in px.pixels_mut() {
                    let a = q.0[3] as u16;
                    for c in &mut q.0[..3] {
                        *c = ((*c as u16 * a + 127) / 255) as u8;
                    }
                }
                let k = SIDE as f32 / px.width().max(px.height()) as f32;
                let (w, h) = ((px.width() as f32 * k).round().max(1.0) as u32, (px.height() as f32 * k).round().max(1.0) as u32);
                let small = image::imageops::resize(&px, w, h, image::imageops::FilterType::Triangle);
                let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(small.as_raw(), w, h);
                return Some(Image::from_rgba8_premultiplied(buf));
            }
        }
    }
    Image::load_from_path(p).ok()
}

fn source_label(ui: &SettingsWindow, e: &Entry) -> String {
    let l = label(e);
    if l.is_empty() { ui.get_tr_app_system().to_string() } else { l }
}

/// Where a program comes from; empty for a part of FavorOS.
pub(crate) fn label(e: &Entry) -> String {
    match e.source {
        Source::System => String::new(),
        Source::Flatpak => "Flathub".to_string(),
        Source::Windows if e.origin.starts_with("xbox:") => "Xbox".to_string(),
        Source::Windows => "Windows".to_string(),
        Source::Android => "Android".to_string(),
        Source::Linux => match e.origin.as_str() {
            "ubuntu" => "Ubuntu",
            "debian" => "Debian",
            "fedora" => "Fedora",
            "arch" => "Arch Linux",
            "x86ubuntu" => "Ubuntu (x86-64)",
            "x86fedora" => "Fedora (x86-64)",
            "x86arch" => "Arch Linux (x86-64)",
            o => o,
        }
        .to_string(),
    }
}

thread_local! {
    static APPS: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Pictures read so far, by the name in the menu entry.
    static ICONS: std::cell::RefCell<std::collections::HashMap<String, Image>> = std::cell::RefCell::default();
    static ICON_TIMER: slint::Timer = slint::Timer::default();
}

pub const PAGE: i32 = 16;

/// The pictures of the rows, a few at a time: reading a hundred of them at once held the window up.
fn fill_icons(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    let mut at = 0;
    ICON_TIMER.with(|t| {
        t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(1), move || {
            let begun = std::time::Instant::now();
            let rows = weak.upgrade().map(|ui| ui.get_installed_apps());
            while let Some(mut row) = rows.as_ref().and_then(|r| r.row_data(at)) {
                if let Some(e) = entry(row.index).filter(|e| !ICONS.with(|i| i.borrow().contains_key(&e.icon))) {
                    row.icon = find_icon(&e.icon).and_then(|p| load_icon(&p)).unwrap_or_default();
                    ICONS.with(|i| i.borrow_mut().insert(e.icon, row.icon.clone()));
                    if let Some(rows) = &rows {
                        rows.set_row_data(at, row);
                    }
                }
                at += 1;
                if begun.elapsed() > std::time::Duration::from_millis(4) {
                    return;
                }
            }
            ICON_TIMER.with(slint::Timer::stop);
        });
    });
}

/// The list is read when its page is opened.
pub fn shown(ui: &SettingsWindow, page: i32) {
    if page == PAGE && APPS.with(|a| a.borrow().is_empty()) {
        reload(ui);
    }
}

fn row(ui: &SettingsWindow, i: usize, e: &Entry) -> InstalledApp {
    InstalledApp {
        index: i as i32,
        name: SharedString::from(e.name.as_str()),
        source: crate::memory::with_place(&e.path, source_label(ui, e)).into(),
        icon: ICONS.with(|i| i.borrow().get(&e.icon).cloned()).unwrap_or_default(),
        kind: e.source as i32,
        removable: e.source != Source::System,
        compat: e.source == Source::Windows && windows_target_from_exec(&e.exec).is_some(),
        movable: crate::memory::movable(&e.path, e.source == Source::System),
    }
}

/// The program with the desktop id `id` as the list shows it, with its picture.
pub(crate) fn find(ui: &SettingsWindow, id: &str) -> Option<(i32, InstalledApp)> {
    APPS.with(|a| {
        let a = a.borrow();
        let i = a.iter().position(|e| e.id == id)?;
        let mut row = row(ui, i, &a[i]);
        if row.icon.size().width == 0 {
            row.icon = find_icon(&a[i].icon).and_then(|p| load_icon(&p)).unwrap_or_default();
        }
        Some((i as i32, row))
    })
}

pub(crate) fn push(ui: &SettingsWindow) {
    let query = ui.get_apps_query().to_lowercase();
    let rows: Vec<InstalledApp> = APPS.with(|a| {
        a.borrow()
            .iter()
            .enumerate()
            .filter(|(_, e)| query.is_empty() || e.name.to_lowercase().contains(&query))
            .map(|(i, e)| row(ui, i, e))
            .collect()
    });
    ui.set_installed_apps(ModelRc::new(VecModel::from(rows)));
    fill_icons(ui);
    crate::appinfo::follow(ui);
}

/// Re-reads the menu (after a removal, or when the page opens).
fn reload(ui: &SettingsWindow) {
    let lang = favor_ui::language_code(ui.get_language());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let found = scan(lang);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            APPS.with(|a| *a.borrow_mut() = found);
            push(&ui);
        });
    });
}

/// With all pictures, before it returns.
pub fn load_at_once(ui: &SettingsWindow) {
    let found = scan(favor_ui::language_code(ui.get_language()));
    for e in &found {
        let icon = find_icon(&e.icon).and_then(|p| load_icon(&p)).unwrap_or_default();
        ICONS.with(|i| i.borrow_mut().insert(e.icon.clone(), icon));
    }
    APPS.with(|a| *a.borrow_mut() = found);
    push(ui);
}

pub(crate) fn entry(i: i32) -> Option<Entry> {
    APPS.with(|a| a.borrow().get(usize::try_from(i).ok()?).cloned())
}

fn spawn_quiet(c: &mut Command) -> std::io::Result<std::process::Child> {
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

/// Starts the app like the menu does: field codes dropped, quotes honoured, no shell, and as
/// the desktop user unless it is one of FavorOS's own system programs.
fn open(e: &Entry) {
    let Some((prog, args)) = favor_fileops::apps::expand_exec_standalone(&e.exec) else { return };
    let mut argv = vec![prog];
    argv.extend(args);
    let argv = favor_fileops::apps::as_user_argv(&argv);
    let Some((first, rest)) = argv.split_first() else { return };
    let _ = spawn_quiet(Command::new(first).args(rest));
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
            .inspect(|()| {
                // Another version of the program may be the only one now.
                let _ = Command::new("favor-box").arg("sync-menu").stdin(Stdio::null()).status();
            })
        }
        Source::Linux => {
            let stem = e.id.strip_prefix(&format!("favorbox-{}-", e.origin)).unwrap_or(&e.id).to_string();
            failure(Command::new("favor-box").args(["remove-app", &e.origin, &stem]).stdin(Stdio::null()).output())
        }
        Source::Windows => remove_windows(e),
        Source::Android => {
            if e.origin.is_empty() {
                return Err("no Android package id".into());
            }
            failure(
                Command::new("favor-droid")
                    .args(["uninstall", &e.origin])
                    .stdin(Stdio::null())
                    .output(),
            )
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WinUninstallEntry {
    key_name: String,
    display_name: String,
    uninstall_string: String,
    install_location: String,
    display_icon: String,
    version: String,
}

fn unescape_reg_val(raw: &str) -> String {
    let s = raw.trim();
    let inner = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(s);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parses `Uninstall` subkeys from a Wine `.reg` hive (`system.reg` or `user.reg`).
fn parse_uninstall_entries(reg_text: &str) -> Vec<WinUninstallEntry> {
    let mut entries: Vec<WinUninstallEntry> = Vec::new();
    let mut cur: Option<WinUninstallEntry> = None;

    for raw_line in reg_text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            if let Some(prev) = cur.take() {
                if !prev.display_name.is_empty() && !prev.uninstall_string.is_empty() {
                    entries.push(prev);
                }
            }
            let Some(close) = line.find(']') else { continue };
            let key = &line[1..close];
            let lower = key.to_ascii_lowercase();
            let sub = lower
                .strip_prefix("software\\\\microsoft\\\\windows\\\\currentversion\\\\uninstall\\\\")
                .or_else(|| lower.strip_prefix("software\\\\wow6432node\\\\microsoft\\\\windows\\\\currentversion\\\\uninstall\\\\"));
            if let Some(sub_lower) = sub {
                if !sub_lower.is_empty() && !sub_lower.contains("\\\\") {
                    // Keep original case of the subkey name for `wine uninstaller --remove`.
                    let orig_key = key.rsplit("\\\\").next().unwrap_or(sub_lower).to_string();
                    cur = Some(WinUninstallEntry {
                        key_name: orig_key,
                        display_name: String::new(),
                        uninstall_string: String::new(),
                        install_location: String::new(),
                        display_icon: String::new(),
                        version: String::new(),
                    });
                }
            }
            continue;
        }
        let Some(entry) = cur.as_mut() else { continue };
        let Some((k, v)) = line.split_once('=') else { continue };
        let kl = k.trim().trim_matches('"').to_ascii_lowercase();
        let val = unescape_reg_val(v);
        match kl.as_str() {
            "displayname" => entry.display_name = val,
            "uninstallstring" => {
                if entry.uninstall_string.is_empty() {
                    entry.uninstall_string = val;
                }
            }
            "installlocation" => entry.install_location = val,
            "displayicon" => entry.display_icon = val,
            "displayversion" => entry.version = val,
            _ => {}
        }
    }
    if let Some(prev) = cur.take() {
        if !prev.display_name.is_empty() && !prev.uninstall_string.is_empty() {
            entries.push(prev);
        }
    }
    entries
}

/// Uninstall entries of both hives (64-bit and Wow6432Node).
fn registry_entries() -> Vec<WinUninstallEntry> {
    let hives = ["system.reg", "user.reg"].map(|h| fs::read_to_string(Path::new(WINE_PREFIX).join(h)).unwrap_or_default());
    hives.iter().flat_map(|t| parse_uninstall_entries(t)).collect()
}

/// `C:\\Program Files\\X` on this side. A folder that holds other programs as well is not taken.
fn own_folder(root: &Path, location: &str) -> Option<PathBuf> {
    let rest = location.trim().trim_matches('"').replace('\\', "/");
    let rest = rest.strip_prefix("C:/").or_else(|| rest.strip_prefix("c:/"))?;
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    (parts.len() >= 2 && !parts.contains(&"..")).then(|| parts.iter().fold(root.join("drive_c"), |p, x| p.join(x)))
}

/// Size and version of a Windows program, as its installer wrote them down.
pub(crate) fn windows_facts(e: &Entry) -> crate::appfacts::Facts {
    let mut facts = crate::appfacts::Facts::default();
    if let Some(u) = find_matching_uninstaller(&registry_entries(), &e.name, windows_target_from_exec(&e.exec).as_deref()) {
        facts.size = own_folder(&favor_config::favor_root(), &u.install_location).filter(|d| d.is_dir()).map(|d| crate::appfacts::taken(&[d]));
        facts.version = u.version;
    }
    facts
}

/// Finds the best matching Windows Uninstall registry entry for a desktop app.
fn find_matching_uninstaller(
    entries: &[WinUninstallEntry],
    app_name: &str,
    exec_target: Option<&str>,
) -> Option<WinUninstallEntry> {
    let want_name = app_name.trim().to_ascii_lowercase();
    let target_lower = exec_target.map(|s| s.replace('/', "\\").to_ascii_lowercase());
    let mut best: Option<(u32, WinUninstallEntry)> = None;

    for e in entries {
        let disp = e.display_name.trim().to_ascii_lowercase();
        if disp.len() < 2 {
            continue;
        }
        let mut score = 0u32;
        if !want_name.is_empty() && disp == want_name {
            score = 100;
        } else if let Some(ref tgt) = target_lower {
            let loc = e.install_location.trim().trim_end_matches('\\').to_ascii_lowercase();
            let icon = e.display_icon.trim().to_ascii_lowercase();
            if loc.len() >= 6 && tgt.contains(&loc) {
                score = 90;
            } else if icon.len() >= 6 && tgt.contains(icon.split(',').next().unwrap_or("")) {
                score = 85;
            }
        }
        if score == 0 && want_name.len() >= 3 && disp.len() >= 3 {
            if disp.contains(&want_name) || want_name.contains(&disp) {
                score = 60;
            }
        }
        if score > 0 && best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, e.clone()));
        }
    }
    best.map(|(_, e)| e)
}

/// Reads a single key from a `.desktop` file (e.g. `StartupWMClass` or `X-FavorOS-Source`).
fn read_desktop_field(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines() {
        if let Some(val) = line.trim().strip_prefix(&format!("{key}=")) {
            let v = val.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Windows program: looks up its real Uninstall entry in `system.reg`/`user.reg` (with fallback to
/// `wine uninstaller --list`), runs the program's own uninstaller, and cleans up stale menu
/// shortcuts, URI scheme handlers, icons, autorun entries, and per-app compat overrides.
fn remove_windows(e: &Entry) -> Result<(), String> {
    // A game of the Xbox app: its service closes it, deletes the files and the menu entry.
    if let Some(id) = e.origin.strip_prefix("xbox:") {
        return failure(as_user("favor-win").args(["xbox-game", "uninstall", id]).stdin(Stdio::null()).output());
    }
    // The Xbox app is a package, not a program with an uninstaller.
    if e.id == "favor-win-xbox" {
        failure(Command::new("favor-win").args(["remove-appx", "Microsoft.GamingApp"]).stdin(Stdio::null()).output())?;
        return fs::remove_file(&e.path).map_err(|e| e.to_string());
    }
    let wine = || {
        let mut c = as_user(WINE);
        c.env("WINEPREFIX", WINE_PREFIX).env("WINEDEBUG", "-all");
        c
    };
    let exec_target = windows_target_from_exec(&e.exec);
    let wm_class = read_desktop_field(&e.path, "StartupWMClass");
    let source_lnk = read_desktop_field(&e.path, "X-FavorOS-Source");

    // 1. Direct registry lookup in system.reg and user.reg (handles 64-bit & Wow6432Node).
    let reg_entries = registry_entries();
    let matched = find_matching_uninstaller(&reg_entries, &e.name, exec_target.as_deref());

    // `favor-win` recorded what the installer had added.
    let undo = |args: &[&str]| as_user("favor-win").arg("undo-install").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().ok().and_then(|s| s.code());
    let key = matched.as_ref().map(|u| u.key_name.clone()).unwrap_or_default();
    let mut asked = None;
    let res = if let Some(u) = matched {
        // Prefer Wine's uninstaller by key name; fall back to executing UninstallString directly.
        let r = failure(wine().args(["uninstaller", "--remove", &u.key_name]).stdin(Stdio::null()).output());
        if r.is_ok() {
            Ok(())
        } else {
            failure(wine().args(["cmd", "/c", &u.uninstall_string]).stdin(Stdio::null()).output())
        }
    } else {
        // 2. Fallback to `wine uninstaller --list`.
        let list = wine().args(["uninstaller", "--list"]).stdin(Stdio::null()).output();
        let name = e.name.trim().to_lowercase();
        let guid = list.ok().and_then(|o| {
            String::from_utf8_lossy(&o.stdout).lines().find_map(|l| {
                let (g, n) = l.split_once("|||")?;
                let n = n.trim().to_lowercase();
                (name.len() >= 3 && n.len() >= 3 && (n.contains(&name) || name.contains(&n)))
                    .then(|| g.trim().to_string())
            })
        });
        match guid {
            Some(g) => failure(wine().args(["uninstaller", "--remove", &g]).stdin(Stdio::null()).output()),
            // No uninstaller: the record of the installation, if there is one, asks and undoes it.
            None if exec_target.is_some() && { asked = undo(&["--target", exec_target.as_deref().unwrap_or_default()]); asked.is_some_and(|c| c == 0 || c == 1) } => {
                if asked == Some(0) { Ok(()) } else { Err(String::new()) }
            }
            None => {
                // 3. Portable / leftover shortcut without a registry uninstaller: remove shortcut & desktop entry.
                if let Some(ref src) = source_lnk {
                    let src_path = Path::new(src);
                    if src.contains("Start Menu") && src_path.is_file() {
                        let _ = fs::remove_file(src_path);
                    }
                }
                let _ = fs::remove_file(&e.path);
                Ok(())
            }
        }
    };

    // Its uninstaller is missing or broken: the installation is undone instead, after a question.
    let res = match res {
        Err(_) if !key.is_empty() && undo(&[&key]) == Some(0) => Ok(()),
        r => r,
    };
    if res.is_ok() && !key.is_empty() {
        // Takes what the uninstaller left; waits until it is done and does nothing if it was closed.
        if let Ok(mut c) = as_user("favor-win").args(["undo-install", "--leftovers", &key]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            std::thread::spawn(move || c.wait());
        }
    }
    if res.is_ok() {
        // Clean up any leftover `.desktop`, per-app compat overrides, and re-sync menu/URI/autorun.
        if e.path.exists() {
            let _ = fs::remove_file(&e.path);
        }
        if let Some(exe) = wm_class {
            let clean: String = exe
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
                .collect();
            let override_toml = Path::new("/var/lib/favoros/drive_c/ProgramData/FavorOS/compat")
                .join(format!("{clean}.toml"));
            let _ = fs::remove_file(override_toml);
        }
        let _ = as_user("favor-win")
            .arg("sync-menu")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    res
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
    if !tok.contains(['/', '\\', '.']) {
        return None; // a command of favor-win (`launch-xbox`), not a program
    }
    (!tok.is_empty() && !tok.starts_with('%')).then(|| tok.to_string())
}

/// Index (in the full list) of the app with desktop id `id`.
pub fn index_of(id: &str) -> Option<i32> {
    if APPS.with(|a| a.borrow().is_empty()) {
        APPS.with(|a| *a.borrow_mut() = scan(favor_config::i18n::lang()));
    }
    APPS.with(|a| a.borrow().iter().position(|e| e.id == id)).and_then(|i| i32::try_from(i).ok())
}

pub fn wire(ui: &SettingsWindow) {
    ui.set_win_kill_title(
        favor_config::i18n::pick(
            "Завершить все Windows-процессы",
            "Stop all Windows processes",
            "Завершити всі Windows-процеси",
        )
        .into(),
    );
    ui.set_win_kill_sub(
        favor_config::i18n::pick(
            "Останавливает зависшие Windows-программы и фоновый сервер без перезагрузки ПК",
            "Stops frozen Windows apps and background server without rebooting",
            "Зупиняє завислі Windows-програми та фоновий сервер без перезавантаження ПК",
        )
        .into(),
    );
    ui.set_win_kill_btn(
        favor_config::i18n::pick("Завершить", "Stop all", "Завершити").into(),
    );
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
        ui.on_kill_windows(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_win_repair_busy(true);
            ui.set_win_repair_message("".into());
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let out = Command::new("favor-win")
                    .arg("kill-all")
                    .stdin(Stdio::null())
                    .output();
                let msg = match out {
                    Ok(o) if o.status.success() => {
                        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        if s.is_empty() {
                            favor_config::i18n::pick(
                                "Все Windows-процессы завершены.",
                                "All Windows processes stopped.",
                                "Усі Windows-процеси завершено.",
                            )
                            .to_string()
                        } else {
                            s
                        }
                    }
                    Ok(o) => {
                        let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        if e.is_empty() {
                            format!("favor-win kill-all exited with {:?}", o.status.code())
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
                let moved = crate::memory::moved_folder(&e.path);
                let res = remove(&e);
                // It lived on another disk: its empty place there goes too.
                if let (Ok(()), Some(dir)) = (&res, moved) {
                    let _ = Command::new("favor-place").arg("forget").arg(dir).stdin(Stdio::null()).status();
                }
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
        let x = parse(Path::new("/home/u/.local/share/applications/favor-xbox-9abc.desktop"), "[Desktop Entry]\nType=Application\nName=Cuphead\nExec=favor-win xbox-game run 9ABC\nX-FavorOS-XboxGame=9ABC\n", "ru").unwrap();
        assert_eq!((x.source, x.origin.as_str()), (Source::Windows, "xbox:9ABC"));
        assert_eq!(windows_target_from_exec(&x.exec), None);
        assert!(parse(p, "[Desktop Entry]\nType=Application\nName=X\nExec=x\nNoDisplay=true\n", "en").is_none());
    }

    #[test]
    fn parses_and_matches_windows_uninstall_entries() {
        let reg = r#"
[Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\FL Studio 2026] 1700000000
"DisplayName"="Image-Line FL Studio 2026"
"InstallLocation"="C:\\Program Files\\Image-Line\\FL Studio 2026\\"
"UninstallString"="\"C:\\Program Files\\Image-Line\\FL Studio 2026\\uninstall.exe\""

[Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{1234-ABCD}] 1700000000
"DisplayName"="BloodyWorkShop8"
"UninstallString"="MsiExec.exe /X{1234-ABCD}"
"#;
        let entries = parse_uninstall_entries(reg);
        assert_eq!(entries.len(), 2);

        let by_name = find_matching_uninstaller(&entries, "BloodyWorkShop8", None).unwrap();
        assert_eq!(by_name.key_name, "{1234-ABCD}");

        let by_loc = find_matching_uninstaller(
            &entries,
            "FL64",
            Some(r"C:\Program Files\Image-Line\FL Studio 2026\FL64.exe"),
        )
        .unwrap();
        assert_eq!(by_loc.key_name, "FL Studio 2026");
    }
}
