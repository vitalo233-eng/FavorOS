//! "Open With" application discovery from freedesktop `.desktop` files (`MimeType=`),
//! `~/.config/mimeapps.list` read/write (preserving unrelated entries), `.desktop` shortcut
//! parsing for Desktop icons, and `favoros` handling for `.exe`/`.msi` Windows executables.

use crate::fsops::Kind;
use crate::xbel::path_to_file_uri;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub use crate::icons::{default_data_dirs, find_icon, resolve_icon_with_override};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    pub desktop_id: String,
    pub name: String,
    pub icon: String,
    pub exec: String,
    pub mime_types: Vec<String>,
    pub terminal: bool,
    pub is_default: bool,
    pub recommended: bool,
}

/// Parsed `.desktop` shortcut file placed on the Desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopShortcut {
    pub name: String,
    pub icon: String,
    pub exec: String,
    pub terminal: bool,
}

/// Parses a `.desktop` file on the user's Desktop into a `DesktopShortcut`.
pub fn parse_desktop_shortcut(path: &Path, lang: &str) -> Option<DesktopShortcut> {
    let content = fs::read_to_string(path).ok()?;
    parse_desktop_shortcut_str(&content, lang)
}

/// Parses `.desktop` file text into a `DesktopShortcut` (Application or Link).
pub fn parse_desktop_shortcut_str(content: &str, lang: &str) -> Option<DesktopShortcut> {
    let mut in_main = false;
    let mut name_default = String::new();
    let mut name_loc = String::new();
    let mut icon = String::new();
    let mut exec = String::new();
    let mut url = String::new();
    let mut terminal = false;
    let mut entry_type = String::new();
    let loc_key = format!("Name[{lang}]");

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k == "Type" {
            entry_type = v.to_string();
        } else if k == "Name" {
            name_default = v.to_string();
        } else if k == loc_key {
            name_loc = v.to_string();
        } else if k == "Icon" {
            icon = v.to_string();
        } else if k == "Exec" {
            exec = v.to_string();
        } else if k == "URL" {
            url = v.to_string();
        } else if k == "Terminal" {
            terminal = v.eq_ignore_ascii_case("true");
        }
    }

    let eff_exec = if !exec.is_empty() {
        exec
    } else if entry_type == "Link" && !url.is_empty() {
        format!("xdg-open {url}")
    } else {
        return None;
    };

    let name = if !name_loc.is_empty() {
        name_loc
    } else if !name_default.is_empty() {
        name_default
    } else {
        return None;
    };

    Some(DesktopShortcut {
        name,
        icon,
        exec: eff_exec,
        terminal,
    })
}

/// Expands a `.desktop` `Exec=` line without a file target (for launching a shortcut directly).
pub fn expand_exec_standalone(exec: &str) -> Option<(String, Vec<String>)> {
    let tokens = split_exec_tokens(exec);
    let prog = tokens.first()?.clone();
    let args: Vec<String> = tokens
        .into_iter()
        .skip(1)
        .filter(|tok| {
            !matches!(
                tok.as_str(),
                "%f" | "%F" | "%u" | "%U" | "%i" | "%c" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m"
            )
        })
        .collect();
    Some((prog, args))
}

/// Default path for freedesktop user MIME associations (`~/.config/mimeapps.list`).
pub fn default_mimeapps_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("mimeapps.list");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".config/mimeapps.list");
    }
    std::env::temp_dir().join("mimeapps.list")
}

/// Standard directories where `.desktop` launchers live.
pub fn default_desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    let user_data = favor_config::user_data_dir();
    push_unique(user_data.join("applications"));
    push_unique(user_data.join("flatpak/exports/share/applications"));
    push_unique(favor_config::favor_root().join("flatpak/exports/share/applications"));
    push_unique(PathBuf::from("/usr/local/share/applications"));
    push_unique(PathBuf::from("/usr/share/applications"));
    push_unique(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    dirs
}

/// Returns true if `path` is a Windows executable/installer handled by `favoros`.
pub fn is_favor_executable(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "exe" | "msi" | "msix" | "appx" | "bat" | "cmd" | "lnk")
}

/// Computes the MIME type for a path (more detailed than `Kind::mime_guess` for `.desktop` matching).
pub fn mime_for_path(path: &Path, kind: Kind) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "exe" => "application/x-ms-dos-executable".into(),
        "msi" => "application/x-msi".into(),
        "tar" => "application/x-tar".into(),
        "gz" | "tgz" => "application/gzip".into(),
        "xz" => "application/x-xz".into(),
        "7z" => "application/x-7z-compressed".into(),
        "rar" => "application/vnd.rar".into(),
        "py" => "text/x-python".into(),
        "js" | "mjs" => "text/javascript".into(),
        "ts" => "text/typescript".into(),
        "css" => "text/css".into(),
        "xml" => "application/xml".into(),
        "csv" => "text/csv".into(),
        "toml" | "yaml" | "yml" | "ini" | "conf" | "cfg" => "text/plain".into(),
        _ => kind.mime_guess(path).to_string(),
    }
}

/// Checks if a `.desktop` `MimeType=` entry matches a target MIME type (exact or `type/*`).
pub fn mime_matches(pattern: &str, target: &str) -> bool {
    let p = pattern.trim();
    let t = target.trim();
    if p.eq_ignore_ascii_case(t) {
        return true;
    }
    if let Some((p_main, "*")) = p.split_once('/') {
        if let Some((t_main, _)) = t.split_once('/') {
            return p_main.eq_ignore_ascii_case(t_main);
        }
    }
    if let Some((t_main, "*")) = t.split_once('/') {
        if let Some((p_main, _)) = p.split_once('/') {
            return p_main.eq_ignore_ascii_case(t_main);
        }
    }
    false
}

/// Parses a single `.desktop` file content into an `AppEntry`, respecting `lang` (`ru`, `uk`, `en`).
pub fn parse_desktop_entry(desktop_id: &str, content: &str, lang: &str) -> Option<AppEntry> {
    let mut in_main = false;
    let mut entry_type = String::new();
    let mut name_default = String::new();
    let mut name_loc = String::new();
    let mut icon = String::new();
    let mut exec = String::new();
    let mut mimes = Vec::new();
    let mut no_display = false;
    let mut hidden = false;
    let mut terminal = false;

    let loc_key = format!("Name[{lang}]");

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k == "Type" {
            entry_type = v.to_string();
        } else if k == "Name" {
            name_default = v.to_string();
        } else if k == loc_key {
            name_loc = v.to_string();
        } else if k == "Icon" {
            icon = v.to_string();
        } else if k == "Exec" {
            exec = v.to_string();
        } else if k == "MimeType" {
            mimes = v
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
        } else if k == "NoDisplay" {
            no_display = v.eq_ignore_ascii_case("true");
        } else if k == "Hidden" {
            hidden = v.eq_ignore_ascii_case("true");
        } else if k == "Terminal" {
            terminal = v.eq_ignore_ascii_case("true");
        }
    }

    if entry_type != "Application" || no_display || hidden || exec.is_empty() {
        return None;
    }
    let name = if !name_loc.is_empty() {
        name_loc
    } else if !name_default.is_empty() {
        name_default
    } else {
        desktop_id.trim_end_matches(".desktop").to_string()
    };

    Some(AppEntry {
        desktop_id: desktop_id.to_string(),
        name,
        icon,
        exec,
        mime_types: mimes,
        terminal,
        is_default: false,
        recommended: false,
    })
}

/// Built-in FavorOS apps so Open With always has clean handlers even on minimal images.
fn builtin_favor_apps(lang: &str) -> Vec<AppEntry> {
    use favor_config::i18n::pick_in;
    let viewer_name = pick_in(lang, "Просмотрщик изображений", "Image Viewer", "Переглядач зображень");
    let text_name = pick_in(lang, "Текстовый редактор", "Text Editor", "Текстовий редактор");
    let favor_name = pick_in(lang, "Среда Windows (FavorOS)", "FavorOS Windows Runner", "Середовище Windows (FavorOS)");
    let store_name = pick_in(lang, "Магазин приложений", "App Store", "Магазин програм");
    let media_name = pick_in(lang, "Медиаплеер", "Media Player", "Медіаплеєр");
    let pdf_name = pick_in(lang, "Просмотр PDF", "PDF Viewer", "Перегляд PDF");
    vec![
        AppEntry {
            desktop_id: "favor-media.desktop".into(),
            name: media_name.into(),
            icon: "favor-media".into(),
            exec: "favor-media %f".into(),
            mime_types: vec!["video/*".into(), "audio/*".into()],
            terminal: false,
            is_default: false,
            recommended: false,
        },
        AppEntry {
            desktop_id: "favor-pdf.desktop".into(),
            name: pdf_name.into(),
            icon: "favor-pdf".into(),
            exec: "favor-pdf %f".into(),
            mime_types: vec!["application/pdf".into()],
            terminal: false,
            is_default: false,
            recommended: false,
        },
        AppEntry {
            desktop_id: "favor-viewer.desktop".into(),
            name: viewer_name.into(),
            icon: "favor-viewer".into(),
            exec: "favor-viewer %f".into(),
            mime_types: vec![
                "image/png".into(),
                "image/jpeg".into(),
                "image/webp".into(),
                "image/gif".into(),
                "image/bmp".into(),
                "image/svg+xml".into(),
                "image/*".into(),
            ],
            terminal: false,
            is_default: false,
            recommended: false,
        },
        AppEntry {
            desktop_id: "favor-text.desktop".into(),
            name: text_name.into(),
            icon: "favor-text".into(),
            exec: "favor-text %f".into(),
            mime_types: vec![
                "text/plain".into(),
                "text/markdown".into(),
                "text/x-rust".into(),
                "text/x-python".into(),
                "application/json".into(),
                "text/html".into(),
                "text/css".into(),
                "text/*".into(),
            ],
            terminal: false,
            is_default: false,
            recommended: false,
        },
        AppEntry {
            desktop_id: "favor-win.desktop".into(),
            name: favor_name.into(),
            icon: "favor-win".into(),
            exec: "favor-win %f".into(),
            mime_types: vec![
                "application/x-ms-dos-executable".into(),
                "application/x-msi".into(),
            ],
            terminal: false,
            is_default: false,
            recommended: false,
        },
        AppEntry {
            desktop_id: "favor-store.desktop".into(),
            name: store_name.into(),
            icon: "favor-store".into(),
            exec: "favor-store %f".into(),
            mime_types: vec!["application/vnd.flatpak.ref".into()],
            terminal: false,
            is_default: false,
            recommended: false,
        },
    ]
}

/// Scans `.desktop` directories + built-in FavorOS apps (deduplicated by desktop_id).
pub fn scan_desktop_apps(dirs: &[PathBuf], lang: &str) -> Vec<AppEntry> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    for dir in dirs {
        let Ok(rd) = fs::read_dir(dir) else {
            continue;
        };
        for e in rd.flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("desktop") {
                continue;
            }
            let id = e.file_name().to_string_lossy().into_owned();
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&path) {
                if let Some(app) = parse_desktop_entry(&id, &content, lang) {
                    apps.push(app);
                }
            }
        }
    }

    for b in builtin_favor_apps(lang) {
        if seen.insert(b.desktop_id.clone()) {
            apps.push(b);
        }
    }

    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

// ---------- `~/.config/mimeapps.list` parser & writer ----------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MimeAppsList {
    pub default_apps: BTreeMap<String, Vec<String>>,
    pub added_associations: BTreeMap<String, Vec<String>>,
    /// Other sections preserved verbatim (`section_name -> lines`).
    pub other_sections: BTreeMap<String, Vec<String>>,
}

impl MimeAppsList {
    pub fn parse(src: &str) -> Self {
        let mut out = Self::default();
        let mut section = String::new();
        for raw in src.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].to_string();
                continue;
            }
            match section.as_str() {
                "Default Applications" | "Added Associations" => {
                    if let Some((mime, vals)) = line.split_once('=') {
                        let ids: Vec<String> = vals
                            .split(';')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .collect();
                        if !ids.is_empty() {
                            let target = if section == "Default Applications" {
                                &mut out.default_apps
                            } else {
                                &mut out.added_associations
                            };
                            target.insert(mime.trim().to_string(), ids);
                        }
                    }
                }
                other if !other.is_empty() => {
                    out.other_sections
                        .entry(other.to_string())
                        .or_default()
                        .push(line.to_string());
                }
                _ => {}
            }
        }
        out
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        if !self.default_apps.is_empty() {
            out.push_str("[Default Applications]\n");
            for (mime, ids) in &self.default_apps {
                out.push_str(&format!("{mime}={};\n", ids.join(";")));
            }
            out.push('\n');
        }
        if !self.added_associations.is_empty() {
            out.push_str("[Added Associations]\n");
            for (mime, ids) in &self.added_associations {
                out.push_str(&format!("{mime}={};\n", ids.join(";")));
            }
            out.push('\n');
        }
        for (sec, lines) in &self.other_sections {
            out.push_str(&format!("[{sec}]\n"));
            for l in lines {
                out.push_str(l);
                out.push('\n');
            }
            out.push('\n');
        }
        out
    }

    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .map(|s| Self::parse(&s))
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, self.serialize())
    }

    pub fn default_for(&self, mime: &str) -> Option<&str> {
        self.default_apps
            .get(mime)
            .and_then(|v| v.first())
            .map(String::as_str)
    }

    pub fn set_default(&mut self, mime: &str, desktop_id: &str) {
        let entry = self.default_apps.entry(mime.to_string()).or_default();
        entry.retain(|id| id != desktop_id);
        entry.insert(0, desktop_id.to_string());

        let added = self.added_associations.entry(mime.to_string()).or_default();
        if !added.iter().any(|id| id == desktop_id) {
            added.push(desktop_id.to_string());
        }
    }
}

/// Returns `(recommended_apps, other_apps)` for `mime`, marking the current default app first.
pub fn apps_for_mime(
    dirs: &[PathBuf],
    mimeapps_path: &Path,
    mime: &str,
    lang: &str,
) -> (Vec<AppEntry>, Vec<AppEntry>) {
    let all = scan_desktop_apps(dirs, lang);
    let ma = MimeAppsList::load(mimeapps_path);
    let default_id = ma.default_for(mime).map(str::to_string);
    let added: HashSet<&str> = ma
        .added_associations
        .get(mime)
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();

    let mut rec = Vec::new();
    let mut other = Vec::new();
    for mut app in all {
        let is_def = default_id.as_deref() == Some(app.desktop_id.as_str());
        let matches = is_def
            || added.contains(app.desktop_id.as_str())
            || app.mime_types.iter().any(|m| mime_matches(m, mime));
        app.is_default = is_def;
        app.recommended = matches;
        if matches {
            rec.push(app);
        } else {
            other.push(app);
        }
    }
    rec.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    (rec, other)
}

/// Expands a `.desktop` `Exec=` line into `(program, args)` for a target file path.
pub fn expand_exec(exec: &str, target: &Path) -> Option<(String, Vec<String>)> {
    let tokens = split_exec_tokens(exec);
    let prog = tokens.first()?.clone();
    let mut args = Vec::new();
    let mut inserted = false;
    let path_str = target.to_string_lossy().into_owned();
    let uri_str = path_to_file_uri(target);

    for tok in tokens.into_iter().skip(1) {
        match tok.as_str() {
            "%f" | "%F" => {
                args.push(path_str.clone());
                inserted = true;
            }
            "%u" | "%U" => {
                args.push(uri_str.clone());
                inserted = true;
            }
            "%i" | "%c" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            other => {
                if other.contains("%f") || other.contains("%u") {
                    args.push(other.replace("%f", &path_str).replace("%u", &uri_str));
                    inserted = true;
                } else {
                    args.push(other.to_string());
                }
            }
        }
    }
    if !inserted {
        args.push(path_str);
    }
    Some((prog, args))
}

fn split_exec_tokens(exec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut esc = false;
    for ch in exec.chars() {
        if esc {
            cur.push(ch);
            esc = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            esc = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// FavorOS programs that must stay root: they change the system (Settings, installer, store,
/// firewall, printers), mount disks (Files), talk to the compositor's root socket, or switch
/// users themselves (favor-box, favor-win).
const ROOT_PROGRAMS: &[&str] = &[
    "favor-settings", "favor-install", "favor-store", "favor-files", "favor-monitor", "favor-firewall",
    "favor-pkg", "favor-svc", "favor-box", "favor-win", "favor-exec", "favor-init", "favor-comp", "favor-ctl",
    "favor-print", "favor-record", "favor-osk", "favor-clip", "favor-remote", "favor-splash", "favor-picker",
];

/// The program a command line really starts (`sh -c "prog args"` → `prog`).
fn effective_program(argv: &[String]) -> String {
    let base = |p: &str| Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let first = argv.first().map(|p| base(p)).unwrap_or_default();
    if matches!(first.as_str(), "sh" | "bash" | "dash") {
        if let Some(i) = argv.iter().position(|a| a == "-c") {
            if let Some(cmd) = argv.get(i + 1) {
                let word = cmd.split_whitespace().find(|w| !w.contains('=') && *w != "exec" && *w != "env").unwrap_or("");
                return base(word);
            }
        }
    }
    first
}

/// Programs run as the desktop user, not as root: wraps the command line with
/// `favor-box as-user --` when called by a root process (the compositor, Files, Settings).
/// Electron/Chromium apps refuse root outright ("Running as root without --no-sandbox"), and
/// files a program saves must belong to the user. Only [`ROOT_PROGRAMS`] keep root.
pub fn as_user_argv(argv: &[String]) -> Vec<String> {
    let Some(_) = argv.first() else { return vec![] };
    // SAFETY: getuid is always safe.
    let root = unsafe { libc::getuid() } == 0;
    let prog = effective_program(argv);
    if root && !ROOT_PROGRAMS.contains(&prog.as_str()) && Path::new("/usr/bin/favor-box").exists() {
        let mut v = vec!["favor-box".to_string(), "as-user".to_string(), "--".to_string()];
        v.extend(argv.iter().cloned());
        return v;
    }
    argv.to_vec()
}

/// `Command` for `argv` that runs as the desktop user when the caller is root (see
/// [`as_user_argv`]).
pub fn user_command(argv: &[&str]) -> Command {
    let owned: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let full = as_user_argv(&owned);
    let mut c = Command::new(&full[0]);
    c.args(&full[1..]);
    c
}

/// Launches `app` with `target` (inside `favor-terminal -e` if `app.terminal` is true).
pub fn launch_with_app(app: &AppEntry, target: &Path) -> io::Result<()> {
    let Some((prog, args)) = expand_exec(&app.exec, target) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty Exec"));
    };
    if app.terminal {
        user_command(&["favor-terminal", "-e"]).arg(&prog).args(&args).spawn()?;
    } else {
        let mut full = vec![prog.clone()];
        full.extend(args.iter().cloned());
        let full = as_user_argv(&full);
        Command::new(&full[0]).args(&full[1..]).spawn()?;
    }
    Ok(())
}

/// Resolves the best default app name for a file (used by Quick Look "Open in …" and Properties).
pub fn default_app_for_file(
    dirs: &[PathBuf],
    mimeapps_path: &Path,
    path: &Path,
    kind: Kind,
    lang: &str,
) -> Option<AppEntry> {
    if is_favor_executable(path) {
        return builtin_favor_apps(lang)
            .into_iter()
            .find(|a| a.desktop_id == "favor-win.desktop");
    }
    let mime = mime_for_path(path, kind);
    let (rec, _) = apps_for_mime(dirs, mimeapps_path, &mime, lang);
    rec.into_iter().next()
}


/// AppImage or a native Linux program (ELF) the user downloaded.
pub fn is_linux_program(path: &Path) -> bool {
    let is_appimage = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("appimage"));
    if is_appimage {
        return true;
    }
    let mut magic = [0u8; 4];
    fs::File::open(path).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic)).is_ok() && &magic == b"\x7fELF"
}

/// A Linux package installable through a distro container (favor-box).
pub fn is_linux_package(path: &Path) -> bool {
    let n = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    n.ends_with(".deb") || n.ends_with(".rpm") || n.contains(".pkg.tar.")
}

/// Installs a .deb / .rpm / Arch package with the FavorOS installer window (favor-pkg).
pub fn install_linux_package(path: &Path) -> io::Result<()> {
    Command::new("favor-pkg").arg(path).spawn().map(|_| ())
}

/// Marks `path` executable and starts it in its own folder (AppImages fall back to
/// self-extraction when FUSE is unavailable).
pub fn run_linux_program(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(path)?;
    let mode = meta.permissions().mode();
    if mode & 0o111 == 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o755))?;
    }
    // Downloaded programs run as the desktop user, not as root (favor-box as-user drops
    // privileges and sets up the user's session environment).
    let mut cmd = if Path::new("/usr/bin/favor-box").exists() {
        let mut c = Command::new("favor-box");
        c.arg("as-user").arg("--").arg(path);
        c
    } else {
        Command::new(path)
    };
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    if !Path::new("/dev/fuse").exists() {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
    }
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_program_sees_through_sh_c() {
        let a: Vec<String> = ["sh", "-c", "env FOO=1 favor-box run ubuntu gimp"].iter().map(|s| s.to_string()).collect();
        assert_eq!(effective_program(&a), "favor-box");
        let b: Vec<String> = vec!["/usr/bin/favor-terminal".into()];
        assert_eq!(effective_program(&b), "favor-terminal");
    }

    #[test]
    fn flatpak_runs_as_user_only_when_root() {
        let argv: Vec<String> = ["flatpak", "run", "org.gimp.GIMP"].iter().map(|s| s.to_string()).collect();
        let out = as_user_argv(&argv);
        // SAFETY: getuid is always safe.
        if unsafe { libc::getuid() } != 0 || !Path::new("/usr/bin/favor-box").exists() {
            assert_eq!(out, argv);
        } else {
            assert_eq!(&out[..3], &["favor-box", "as-user", "--"]);
        }
        let own: Vec<String> = vec!["favor-settings".into()];
        assert_eq!(as_user_argv(&own), own);
    }

    #[test]
    fn linux_packages() {
        assert!(is_linux_package(Path::new("/x/google-chrome-stable_current_amd64.deb")));
        assert!(is_linux_package(Path::new("a.RPM")));
        assert!(is_linux_package(Path::new("yay-12.4-1-x86_64.pkg.tar.zst")));
        assert!(!is_linux_package(Path::new("debian.txt")));
    }

    #[test]
    fn mimeapps_list_read_write_preserves_sections() {
        let raw = "\
[Default Applications]
image/png=org.gnome.Loupe.desktop;
text/plain=favor-text.desktop;

[Added Associations]
image/png=favor-viewer.desktop;

[Removed Associations]
text/plain=gedit.desktop;
";
        let mut ma = MimeAppsList::parse(raw);
        assert_eq!(ma.default_for("image/png"), Some("org.gnome.Loupe.desktop"));
        ma.set_default("image/png", "favor-viewer.desktop");
        assert_eq!(ma.default_for("image/png"), Some("favor-viewer.desktop"));

        let dir =
            std::env::temp_dir().join(format!("favor-fileops-mimeapps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p = dir.join("mimeapps.list");
        ma.save(&p).unwrap();

        let reloaded = MimeAppsList::load(&p);
        assert_eq!(reloaded.default_for("image/png"), Some("favor-viewer.desktop"));
        assert_eq!(reloaded.default_for("text/plain"), Some("favor-text.desktop"));
        assert_eq!(
            reloaded.other_sections.get("Removed Associations"),
            Some(&vec!["text/plain=gedit.desktop;".to_string()])
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn desktop_entry_parsing_mime_matching_and_exec_expansion() {
        let desktop = "\
[Desktop Entry]
Type=Application
Name=Image Editor
Name[ru]=Редактор изображений
Icon=gimp
Exec=gimp --new-window %U
MimeType=image/png;image/jpeg;image/*;
";
        let app = parse_desktop_entry("gimp.desktop", desktop, "ru").unwrap();
        assert_eq!(app.name, "Редактор изображений");
        assert_eq!(app.icon, "gimp");
        assert!(app.mime_types.iter().any(|m| mime_matches(m, "image/webp")));
        let (prog, args) = expand_exec(&app.exec, Path::new("/tmp/a b.png")).unwrap();
        assert_eq!(prog, "gimp");
        assert_eq!(args, vec!["--new-window", "file:///tmp/a%20b.png"]);

        let sc = parse_desktop_shortcut_str(desktop, "ru").unwrap();
        assert_eq!(sc.name, "Редактор изображений");
        assert_eq!(sc.icon, "gimp");
        let (p2, a2) = expand_exec_standalone(&sc.exec).unwrap();
        assert_eq!(p2, "gimp");
        assert_eq!(a2, vec!["--new-window"]);
    }
}
