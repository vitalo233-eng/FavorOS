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
    let mut args = args;
    favor_config::text_cursor::add_flags(Path::new("/"), &prog, &mut args);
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

/// Returns true if `path` is a Windows executable/installer/registry file handled by `favoros`.
pub fn is_favor_executable(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "exe" | "msi" | "msix" | "appx" | "bat" | "cmd" | "lnk" | "reg")
}

/// Returns true if `path` is a Windows `.inf` driver setup file.
pub fn is_favor_driver_inf(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("inf"))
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
        "favorsync" => "application/x-favoros-settings".into(),
        "kdenlive" => "application/x-kdenlive".into(),
        "mlt" => "application/vnd.mlt+xml".into(),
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
    favor_config::text_cursor::add_flags(Path::new("/"), &prog, &mut args);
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
    "favor-pkg", "favor-svc", "favor-box", "favor-droid", "favor-win", "favor-exec", "favor-init", "favor-comp", "favor-ctl",
    "favor-print", "favor-record", "favor-osk", "favor-clip", "favor-remote", "favor-splash", "favor-picker", "favor-admin",
    // Its sign-in is kept for the system service, readable by root only (remote help asks there).
    "favor-support",
    // They speak to the desktop's own socket and change the person's settings; the work with
    // files in the shelf and in sharing is done as the person.
    "favor-spotlight", "favor-profiles", "favor-shelf", "favor-share", "favor-privacy",
    // Folders on a disk of another system belong to people unknown here. What it writes is the
    // person's.
    "favor-migrate",
];

/// The FavorOS program a command line starts, when it may keep root: only the system's own copy
/// (`favor-settings` or `/usr/bin/favor-settings`), never a file of the same name elsewhere, and
/// through `sh -c` only a plain command line with nothing the shell would run besides it.
fn effective_program(argv: &[String]) -> String {
    let system = |p: &str| -> String {
        let name = p.strip_prefix("/usr/bin/").unwrap_or(p);
        if name.is_empty() || name.contains('/') || !Path::new("/usr/bin").join(name).is_file() {
            return String::new();
        }
        name.to_string()
    };
    let first = argv.first().map(String::as_str).unwrap_or("");
    let base = Path::new(first).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if matches!(base.as_str(), "sh" | "bash" | "dash") {
        if let Some(i) = argv.iter().position(|a| a == "-c") {
            if let Some(cmd) = argv.get(i + 1) {
                if cmd.chars().any(|c| matches!(c, ';' | '&' | '|' | '`' | '$' | '(' | ')' | '<' | '>' | '\n' | '\\' | '*' | '?')) {
                    return String::new();
                }
                let word = cmd.split_whitespace().find(|w| *w != "exec").unwrap_or("");
                return system(word);
            }
        }
        return String::new();
    }
    system(first)
}

/// Programs run as the desktop user, not as root: wraps the command line with
/// `favor-box as-user --` when called by a root process (the compositor, Files, Settings).
/// Electron/Chromium apps refuse root outright ("Running as root without --no-sandbox"), and
/// files a program saves must belong to the user. Only [`ROOT_PROGRAMS`] keep root.
/// A blocked program is replaced by the window that says so (see [`crate::trust_apps`]).
pub fn as_user_argv(argv: &[String]) -> Vec<String> {
    let Some(_) = argv.first() else { return vec![] };
    if let Some(v) = crate::trust_apps::instead(argv) {
        return v;
    }
    if let Some(v) = favor_config::away::instead(argv, &favor_config::favor_root(), &favor_config::user_home()) {
        return as_user_argv(&v);
    }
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

thread_local! {
    /// The card picked in a "Run on graphics card" menu for the launch in progress.
    static GPU_CHOICE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` (a launch) with the graphics card picked for this one launch: `auto` or `vvvv:dddd`.
pub fn with_gpu_choice<R>(choice: &str, f: impl FnOnce() -> R) -> R {
    let prev = GPU_CHOICE.with(|c| c.replace(Some(choice.to_string())));
    let r = f();
    GPU_CHOICE.with(|c| *c.borrow_mut() = prev);
    r
}

/// Environment that puts the program in `argv` on the graphics card chosen for it: for this
/// launch (`choice`, or [`with_gpu_choice`] around the call), for this program (`keys`: its menu
/// entry and/or file) or for everything, in Settings → Graphics. Windows programs get only the
/// choice itself: `favor-win` knows the program file and applies it.
pub fn gpu_env(argv: &[String], keys: &[&str], choice: Option<&str>) -> Vec<(String, String)> {
    let choice = choice.map(str::to_string).or_else(|| GPU_CHOICE.with(|c| c.borrow().clone()));
    let graphics = favor_config::Settings::load(&favor_config::favor_root()).graphics;
    let first = argv.first().map(|p| Path::new(p).file_name().unwrap_or_default().to_string_lossy().into_owned());
    if first.as_deref() == Some("favor-win") || effective_program(argv) == "favor-win" {
        return favor_config::gpu::explicit_choice(&graphics, choice.as_deref(), keys)
            .map(|c| vec![(favor_config::gpu::ENV_CHOICE.to_string(), c)])
            .unwrap_or_default();
    }
    // Android programs: `favor-droid` knows the settings itself and needs only the choice for this launch.
    if first.as_deref() == Some("favor-droid") {
        use favor_config::devices;
        let named = |c: String| {
            let of = |prefix, name: &str| c.strip_prefix(prefix).map(|v| (name.to_string(), v.to_string()));
            of(devices::CHOICE_PREFIX, devices::ENV_CHOICE)
                .or_else(|| of(devices::CORES_PREFIX, devices::ENV_CORES))
                .unwrap_or_else(|| (favor_config::gpu::ENV_CHOICE.to_string(), c.clone()))
        };
        return choice.map(|c| vec![named(c)]).unwrap_or_default();
    }
    let env = favor_config::gpu::launch_env(&graphics, choice.as_deref(), keys, false);
    if box_lacks_driver(argv, &env, &favor_config::favor_root().join("boxes")) {
        return vec![];
    }
    env
}

/// A program of a distro box (`favor-box run <box> …`) sees the box's own libraries. Sent to an
/// NVIDIA card whose driver libraries the box does not have, it would get no picture at all, so
/// it stays on the card it used before.
fn box_lacks_driver(argv: &[String], env: &[(String, String)], boxes: &Path) -> bool {
    if !env.iter().any(|(k, v)| k == "VK_LOADER_DRIVERS_SELECT" && v.contains("nvidia")) {
        return false;
    }
    let Some(i) = argv.iter().position(|a| Path::new(a).file_name().is_some_and(|n| n == "favor-box")) else {
        return false;
    };
    let (Some(verb), Some(name)) = (argv.get(i + 1), argv.get(i + 2)) else { return false };
    if !matches!(verb.as_str(), "run" | "run-app") || name.starts_with('-') || name.contains('/') {
        return false;
    }
    let root = boxes.join(name).join("rootfs");
    !["usr/share/vulkan/icd.d/nvidia_icd.json", "etc/vulkan/icd.d/nvidia_icd.json"].iter().any(|f| root.join(f).exists())
}

/// The launch choice that stands for "as administrator" where a graphics card is picked
/// (menus pass one string per launch).
pub const AS_ADMIN: &str = "admin";

/// `argv` behind `favor-admin run --`: the program starts as root once `favor-admin` has checked
/// that the person may and has asked them (see `favor_config::admin`).
pub fn admin_argv(argv: &[String]) -> Vec<String> {
    let mut v = vec!["favor-admin".to_string(), "run".to_string(), "--".to_string()];
    v.extend(argv.iter().cloned());
    v
}

/// The command a program file starts, when "Run as administrator" is offered for it: Linux
/// programs and shortcuts to them (not Windows programs, not Flatpak).
pub fn admin_command(path: &Path) -> Option<Vec<String>> {
    let argv = if is_desktop_shortcut(path) {
        let sc = parse_desktop_shortcut(path, "en")?;
        let (prog, args) = expand_exec_standalone(&sc.exec)?;
        let mut v = vec![prog];
        v.extend(args);
        v
    } else if let Some(kind) = crate::scripts::kind(path) {
        // Programs of Windows have administrator rights inside their system already.
        if kind != crate::scripts::Kind::Shell {
            return None;
        }
        vec!["favor-terminal".into(), "--script".into(), path.to_string_lossy().into_owned()]
    } else if is_linux_program(path) {
        vec![path.to_string_lossy().into_owned()]
    } else {
        return None;
    };
    favor_config::admin::offered_for(&argv).then_some(argv)
}

/// Starts a program file as the administrator (after `favor-admin` asked).
pub fn run_program_as_admin(path: &Path) -> io::Result<()> {
    // The Terminal asks about scripts itself.
    if crate::scripts::kind(path).is_none() && first_start_subject(path).is_some() {
        return with_gpu_choice(AS_ADMIN, || ask_first(path));
    }
    start_as_admin(path)
}

/// [`run_program_as_admin`] after the question about the first start.
pub fn start_as_admin(path: &Path) -> io::Result<()> {
    let argv = admin_command(path).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not offered for this program"))?;
    let full = crate::trust_apps::instead(&argv).unwrap_or_else(|| admin_argv(&argv));
    Command::new(&full[0]).args(&full[1..]).spawn().map(|_| ())
}

/// Starts a program file (Windows program, Linux program or shortcut) on the picked card.
pub fn run_program_on_gpu(path: &Path, choice: &str) -> io::Result<()> {
    if choice == AS_ADMIN {
        return run_program_as_admin(path);
    }
    with_gpu_choice(choice, || {
        if is_desktop_shortcut(path) {
            run_desktop_shortcut(path)
        } else if crate::scripts::kind(path).is_some_and(crate::scripts::can_run) {
            crate::scripts::run(path)
        } else if is_favor_executable(path) {
            run_windows_program(path)
        } else {
            run_linux_program(path)
        }
    })
}

/// Starts a Windows program (`.exe`, `.msi`, `.bat`, `.lnk`…) through `favor-win`.
pub fn run_windows_program(path: &Path) -> io::Result<()> {
    let argv = vec!["favor-win".to_string(), path.to_string_lossy().into_owned()];
    let key = path.to_string_lossy();
    Command::new("favor-win").arg(path).envs(gpu_env(&argv, &[key.as_ref()], None)).spawn().map(|_| ())
}

/// Launches `app` with `target` (inside `favor-terminal -e` if `app.terminal` is true).
pub fn launch_with_app(app: &AppEntry, target: &Path) -> io::Result<()> {
    let Some((prog, args)) = expand_exec(&app.exec, target) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty Exec"));
    };
    let mut full = vec![prog.clone()];
    full.extend(args.iter().cloned());
    let gpu = gpu_env(&full, &[app.desktop_id.as_str()], None);
    if app.terminal {
        full.splice(0..0, ["favor-terminal", "-e"].map(String::from));
    }
    let full = as_user_argv(&full);
    Command::new(&full[0]).args(&full[1..]).envs(gpu).spawn()?;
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
    // favor-open is Files itself (`favor-files --open`), for browsers and other programs: it
    // also takes unknown files (`application/octet-stream`), which would bring Files back here.
    rec.into_iter().find(|a| a.desktop_id != "favor-open.desktop")
}


/// Returns true when `path` is a `.desktop` application or URL shortcut.
pub fn is_desktop_shortcut(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("desktop"))
}

/// What the first start of `path` is asked about and why: the file itself, or for a shortcut of
/// one's own the downloaded program behind it. `None` when there is nothing to ask.
pub fn first_start_subject(path: &Path) -> Option<(PathBuf, crate::trust::Origin)> {
    use crate::trust;
    if !is_desktop_shortcut(path) {
        return trust::asks(path).map(|o| (path.to_path_buf(), o));
    }
    if let Some(o) = trust::asks_shortcut(path) {
        return Some((path.to_path_buf(), o));
    }
    let program = PathBuf::from(expand_exec_standalone(&parse_desktop_shortcut(path, "en")?.exec)?.0);
    (program.is_absolute() && program.is_file()).then(|| trust::asks_behind_shortcut(&program)).flatten().map(|o| (program, o))
}

/// Opens `path` through the window about the first start of a program, which starts it after "Run".
fn ask_first(path: &Path) -> io::Result<()> {
    let choice = GPU_CHOICE.with(|c| c.borrow().clone()).unwrap_or_default();
    Command::new("favor-win").arg("open-file").arg(format!("--choice={choice}")).arg("--").arg(path).spawn().map(|_| ())
}

/// Launches a `.desktop` shortcut (Application or Link) as the desktop user. One that came from
/// elsewhere is asked about first.
pub fn run_desktop_shortcut(path: &Path) -> io::Result<()> {
    if first_start_subject(path).is_some() {
        return ask_first(path);
    }
    start_desktop_shortcut(path)
}

/// [`run_desktop_shortcut`] after the question about the first start.
pub fn start_desktop_shortcut(path: &Path) -> io::Result<()> {
    // The shortcut itself may be blocked, or the program it starts.
    if let Some(v) = crate::trust_apps::instead(&[path.to_string_lossy().into_owned()]) {
        return Command::new(&v[0]).args(&v[1..]).spawn().map(|_| ());
    }
    let sc = parse_desktop_shortcut(path, "en")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid .desktop file"))?;
    let Some((prog, args)) = expand_exec_standalone(&sc.exec) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty Exec in .desktop"));
    };
    let mut full = vec![prog.clone()];
    full.extend(args.iter().cloned());
    let key = path.to_string_lossy();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let gpu = gpu_env(&full, &[key.as_ref(), name.as_str()], None);
    if sc.terminal {
        full.splice(0..0, ["favor-terminal", "-e"].map(String::from));
    }
    let full = as_user_argv(&full);
    Command::new(&full[0]).args(&full[1..]).envs(gpu).spawn()?;
    Ok(())
}

/// True when `path` looks like a shared object (`libfoo.so` / `libfoo.so.1`) rather than a runnable binary.
fn is_shared_library_name(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.ends_with(".so") || name.contains(".so.")
}

/// Extensions of documents and media: a file named like that never runs as a program.
const DATA_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "svg", "ico", "heic", "heif", "avif", "jxl",
    "pdf", "txt", "md", "rtf", "doc", "docx", "odt", "xls", "xlsx", "ods", "ppt", "pptx", "odp", "csv", "html", "htm",
    "mp3", "wav", "flac", "ogg", "opus", "m4a", "aac", "mp4", "mkv", "avi", "mov", "webm", "wmv",
    "zip", "7z", "rar", "tar", "gz", "xz", "zst", "iso", "json", "xml", "log", "conf", "ini",
];

/// AppImage, native Linux ELF executable, `.run` installer, or executable `#!` script.
pub fn is_linux_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "appimage" || ext == "run" {
        return true;
    }
    if is_shared_library_name(path) {
        return false;
    }
    // A picture, document or video that is really a program is not started by a double click.
    if DATA_EXTENSIONS.contains(&ext.as_str()) {
        return false;
    }
    let mut magic = [0u8; 4];
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let n = std::io::Read::read(&mut f, &mut magic).unwrap_or(0);
    if n >= 4 && &magic == b"\x7fELF" {
        return true;
    }
    // Executable shebang scripts (`#!/bin/sh`, `#!/usr/bin/env bash`, etc.) with `+x` bit set.
    if n >= 2 && &magic[..2] == b"#!" {
        if let Ok(meta) = fs::metadata(path) {
            if meta.permissions().mode() & 0o111 != 0 {
                return true;
            }
        }
    }
    false
}

/// Parses `ldd` stdout lines and returns shared libraries reported as `not found`.
pub fn parse_ldd_missing(stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        if let Some((left, right)) = line.split_once("=>") {
            if right.trim() == "not found" {
                let lib = left.trim().to_string();
                if !lib.is_empty() && !out.contains(&lib) {
                    out.push(lib);
                }
            }
        }
    }
    out
}

/// Extracts missing shared libraries or package names from a failed program's stderr/stdout:
/// - glibc dynamic linker: `error while loading shared libraries: libfoo.so.1: cannot open shared object file`
/// - Qt/dlopen errors: `(libxcb-cursor.so.0: cannot open shared object file)`
/// - DaVinci Resolve installer: `Please install the following missing packages:\n    libapr1 libaprutil1 ...`
pub fn parse_runtime_missing_libs(output: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |item: String| {
        if !item.is_empty() && !out.contains(&item) {
            out.push(item);
        }
    };

    let mut expect_pkg_list = false;
    for raw in output.lines() {
        let line = raw.trim();
        let lower = line.to_ascii_lowercase();

        // Standard ld.so / dlopen missing library line:
        //   "...: libfoo.so.1: cannot open shared object file: ..."
        //   "Cannot load library /path/libqxcb.so: (libxcb-cursor.so.0: cannot open shared object file)"
        if let Some(pos) = lower.find("cannot open shared object file") {
            let before = line[..pos].trim_end_matches(|c: char| c.is_whitespace() || c == ':');
            if let Some(raw_tok) = before
                .rsplit(|c: char| {
                    c.is_whitespace() || matches!(c, ':' | '(' | ')' | '\'' | '"' | ',' | ';')
                })
                .find(|t| !t.is_empty())
            {
                let t = raw_tok.trim_matches(|c: char| c == '`' || c == '.');
                let base = t.rsplit('/').next().unwrap_or(t);
                if base.starts_with("lib")
                    && (base.ends_with(".so") || base.contains(".so."))
                    && base
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
                {
                    push_unique(base.to_string());
                }
            }
        }

        // DaVinci Resolve / installer missing package list lines.
        if lower.contains("please install the following missing packages")
            || lower.contains("missing or outdated system packages")
        {
            expect_pkg_list = true;
            if let Some((_, after)) = line.split_once(':') {
                for tok in after.split_whitespace() {
                    let clean = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '.' | '(' | ')'));
                    if is_plausible_pkg_token(clean) {
                        push_unique(clean.to_string());
                    }
                }
            }
            continue;
        }
        if expect_pkg_list {
            if line.is_empty() || lower.starts_with("use ") || lower.starts_with("note:") {
                expect_pkg_list = false;
                continue;
            }
            let mut matched_any = false;
            for tok in line.split_whitespace() {
                let clean = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '.' | '(' | ')'));
                if is_plausible_pkg_token(clean) {
                    push_unique(clean.to_string());
                    matched_any = true;
                }
            }
            if !matched_any {
                expect_pkg_list = false;
            }
        }
    }
    out
}

fn is_plausible_pkg_token(tok: &str) -> bool {
    if tok.len() < 3 || tok.len() > 64 {
        return false;
    }
    if !(tok.starts_with("lib")
        || tok.starts_with("ocl-")
        || tok.starts_with("fuse")
        || tok.starts_with("mesa-")
        || tok.starts_with("qt"))
    {
        return false;
    }
    tok.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '+' | '_'))
}

/// Checks if a shared library SONAME is already present on the host or in `/var/lib/favoros/extra-libs`.
fn host_has_shared_lib(soname: &str) -> bool {
    let extra = favor_config::favor_root().join("extra-libs").join(soname);
    Path::new(favor_config::arch::LIB_DIR).join(soname).exists()
        || Path::new(&favor_config::arch::LIB_DIR["/usr".len()..]).join(soname).exists()
        || extra.exists()
}

/// Well-known host libraries required by `.run` installers such as DaVinci Resolve.
pub fn known_installer_missing_libs(path: &Path) -> Vec<String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !(name.contains("davinci") || name.contains("resolve")) {
        return Vec::new();
    }
    const RESOLVE_LIBS: &[&str] = &[
        "libapr-1.so.0",
        "libaprutil-1.so.0",
        "libGLU.so.1",
        "libOpenCL.so.1",
        "libxcb-cursor.so.0",
        "libxcb-icccm.so.4",
        "libxcb-image.so.0",
        "libxcb-keysyms.so.1",
        "libxcb-render-util.so.0",
        "libxcb-xinerama.so.0",
        "libxkbcommon-x11.so.0",
        "libfuse.so.2",
        "libasound.so.2",
        "libcrypt.so.1",
    ];
    RESOLVE_LIBS
        .iter()
        .filter(|lib| !host_has_shared_lib(lib))
        .map(|s| (*s).to_string())
        .collect()
}

/// Checks if a native ELF binary is missing shared libraries on the host.
pub fn missing_host_shared_libs(path: &Path) -> Vec<String> {
    let Ok(out) = crate::unpriv::as_session_user(&mut Command::new("ldd")).arg(path).output() else {
        return Vec::new();
    };
    parse_ldd_missing(&String::from_utf8_lossy(&out.stdout))
}

/// Opens the FavorOS dependency resolver window (`favor-pkg --fix-deps`) for a Linux program or installer.
pub fn resolve_linux_deps(path: &Path, missing: &[String]) -> io::Result<()> {
    let mut cmd = Command::new("favor-pkg");
    cmd.arg("--fix-deps").arg(path);
    if !missing.is_empty() {
        cmd.arg("--missing").arg(missing.join(","));
    }
    cmd.spawn().map(|_| ())
}

/// AppImages that bundle their own WebKitGTK 4.x (Tauri and other web-based apps): that WebKit is
/// older than the system's Mesa. With its DMABUF renderer the window stays empty, and on Wayland
/// the page gets no width (the layout collapses to a column of single words). Through X11 with
/// the shared-memory renderer it works.
fn appimage_bundles_webkit(path: &Path) -> bool {
    let Some(offset) = crate::icons::find_squashfs_offset(path) else {
        return false;
    };
    Command::new("unsquashfs")
        .arg("-o")
        .arg(offset.to_string())
        .arg("-l")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libwebkit2gtk-4"))
}

/// Environment an AppImage starts with (see [`appimage_bundles_webkit`]); the user's own
/// settings win.
pub fn appimage_env(cmd: &mut Command, path: &Path) {
    if !appimage_bundles_webkit(path) {
        return;
    }
    for (k, v) in [("WEBKIT_DISABLE_DMABUF_RENDERER", "1"), ("GDK_BACKEND", "x11")] {
        if std::env::var_os(k).is_none() {
            cmd.env(k, v);
        }
    }
}

/// True when FUSE2 AppImages should self-extract instead of attempting a FUSE2 mount
/// (no writable `/dev/fuse`, or `/usr/bin/fusermount` is actually `fusermount3`).
fn appimage_needs_extract_and_run() -> bool {
    if !Path::new("/dev/fuse").exists() {
        return true;
    }
    if fs::OpenOptions::new().read(true).write(true).open("/dev/fuse").is_err() {
        return true;
    }
    if let Ok(target) = fs::read_link("/usr/bin/fusermount") {
        if target.to_string_lossy().contains("fusermount3") {
            return true;
        }
    }
    false
}

/// A Linux package installable through a distro container (favor-box).
pub fn is_linux_package(path: &Path) -> bool {
    let n = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    n.ends_with(".deb") || n.ends_with(".rpm") || n.contains(".pkg.tar.")
}

/// An Android package installable through `favor-droid` (`.apk`, `.apks`, `.xapk`).
pub fn is_android_package(path: &Path) -> bool {
    let n = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    n.ends_with(".apk") || n.ends_with(".apks") || n.ends_with(".xapk")
}

/// Installs a .deb / .rpm / Arch / .apk / .apks / .xapk package with the FavorOS installer window (favor-pkg).
pub fn install_linux_package(path: &Path) -> io::Result<()> {
    Command::new("favor-pkg").arg(path).spawn().map(|_| ())
}

/// Installs an Android package (`.apk`, `.apks`, `.xapk`) with the FavorOS installer window (`favor-pkg`).
pub fn install_android_package(path: &Path) -> io::Result<()> {
    Command::new("favor-pkg").arg(path).spawn().map(|_| ())
}

/// Starts a Linux program file. The first start of one that came from elsewhere is asked about:
/// until then it does not even become executable.
pub fn run_linux_program(path: &Path) -> io::Result<()> {
    if first_start_subject(path).is_some() {
        return ask_first(path);
    }
    start_linux_program(path).map(|_| ())
}

/// Marks `path` executable and starts it in its own folder:
/// - AppImages automatically use `APPIMAGE_EXTRACT_AND_RUN=1` when FUSE2 mount would fail.
/// - Standalone ELF binaries and `.run` installers missing host libraries open the native
///   FavorOS dependency resolver (`favor-pkg --fix-deps`) so the user can resolve them with one click.
/// - Native launches also watch stderr in the background: if the program exits with a runtime
///   missing-library error (e.g. `dlopen` / Qt plugin / DaVinci package check), the resolver window
///   opens automatically with the detected libraries pre-filled.
///
/// The thread, if there is one, watches the program until it ends.
pub fn start_linux_program(path: &Path) -> io::Result<Option<std::thread::JoinHandle<()>>> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(v) = crate::trust_apps::instead(&[path.to_string_lossy().into_owned()]) {
        return Command::new(&v[0]).args(&v[1..]).spawn().map(|_| None);
    }
    if favor_config::away::link(path).is_some() {
        // The disk it was moved to is not connected; this shows which one.
        let path = path.to_string_lossy();
        return user_command(&[&*path]).spawn().map(|_| None);
    }
    let meta = fs::metadata(path)?;
    let mode = meta.permissions().mode();
    if mode & 0o111 == 0 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o755));
    }
    let is_appimage = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("appimage"));
    let is_run_installer = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("run"));

    let has_favor_box = Path::new("/usr/bin/favor-box").exists();
    let has_favor_pkg = Path::new("/usr/bin/favor-pkg").exists();
    let has_terminal = Path::new("/usr/bin/favor-terminal").exists();

    if favor_config::arch::translator() && favor_config::arch::program_is_for_pc(path) && has_favor_box {
        // Made for PCs: its libraries are in a box of its own. The first time that box is
        // downloaded, with the progress in a terminal.
        let ready = favor_config::favor_root().join("boxes/x86ubuntu/rootfs/etc/os-release").exists();
        let mut c = if has_terminal && !ready { Command::new("favor-terminal") } else { Command::new("favor-box") };
        if has_terminal && !ready {
            c.args(["-e", "favor-box"]);
        }
        c.arg("run-app").arg(path);
        if let Some(dir) = path.parent() {
            c.current_dir(dir);
        }
        return c.spawn().map(|_| None);
    }

    let mut missing_libs = if !is_appimage {
        missing_host_shared_libs(path)
    } else {
        Vec::new()
    };
    if is_run_installer {
        for lib in known_installer_missing_libs(path) {
            if !missing_libs.contains(&lib) {
                missing_libs.push(lib);
            }
        }
    }

    // Proactive GUI dependency prompt before launch whenever required host libraries are missing.
    if !missing_libs.is_empty() && has_favor_pkg && has_favor_box {
        return resolve_linux_deps(path, &missing_libs).map(|()| None);
    }

    let mut cmd = if (is_run_installer || !missing_libs.is_empty()) && has_favor_box {
        // `.run` installers (e.g. DaVinci Resolve) run through `favor-box run-app` so
        // progress is shown in terminal and installed desktop entries are exported.
        if has_terminal {
            let mut c = Command::new("favor-terminal");
            c.args(["-e", "favor-box", "run-app"]).arg(path);
            c
        } else {
            let mut c = Command::new("favor-box");
            c.arg("run-app").arg(path);
            c
        }
    } else if !missing_libs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing shared libraries: {}", missing_libs.join(", ")),
        ));
    } else if has_favor_box {
        // Downloaded programs run as the desktop user, not as root (favor-box as-user drops
        // privileges and sets up the user's session environment).
        let mut c = Command::new("favor-box");
        c.arg("as-user").arg("--").arg(path);
        c
    } else {
        Command::new(path)
    };
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    {
        let key = path.to_string_lossy();
        cmd.envs(gpu_env(&[key.to_string()], &[key.as_ref()], None));
    }
    if is_appimage {
        appimage_env(&mut cmd, path);
        if appimage_needs_extract_and_run() {
            cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
        }
    }

    // Watch stderr of direct host launches: if a program crashes with a runtime missing-library
    // error (dlopen/plugin/package check), automatically offer the "Resolve dependencies" window.
    if !is_run_installer && has_favor_pkg && has_favor_box {
        cmd.stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        let stderr = child.stderr.take();
        let watched_path = path.to_path_buf();
        let watch = std::thread::spawn(move || {
            use std::io::Read;
            let mut captured = Vec::new();
            if let Some(mut err) = stderr {
                let mut chunk = [0u8; 4096];
                while let Ok(n) = err.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    if captured.len() < 16384 {
                        let keep = (16384 - captured.len()).min(n);
                        captured.extend_from_slice(&chunk[..keep]);
                    }
                }
            }
            if let Ok(status) = child.wait() {
                if !status.success() {
                    let text = String::from_utf8_lossy(&captured);
                    let detected = parse_runtime_missing_libs(&text);
                    if !detected.is_empty() {
                        let _ = resolve_linux_deps(&watched_path, &detected);
                    }
                }
            }
        });
        return Ok(Some(watch));
    }

    cmd.spawn().map(|_| None)
}

#[cfg(test)]
mod tests {

    #[test]
    fn program_named_like_a_picture_does_not_run() {
        let dir = std::env::temp_dir().join(format!("favor-elfname-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, runs) in [("photo.jpg", false), ("report.PDF", false), ("tool", true), ("game.x86_64", true)] {
            let p = dir.join(name);
            std::fs::write(&p, b"\x7fELF\x02\x01\x01\x00").unwrap();
            assert_eq!(super::is_linux_program(&p), runs, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn appimage_with_its_own_webkit_gets_x11_and_shm_rendering() {
        if Command::new("mksquashfs").arg("-version").output().is_err() {
            return;
        }
        let tmp = std::env::temp_dir().join(format!("favor-appimage-webkit-{}", std::process::id()));
        let make = |name: &str, lib: &str| -> PathBuf {
            let tree = tmp.join(format!("{name}-tree/usr/lib"));
            fs::create_dir_all(&tree).unwrap();
            fs::write(tree.join(lib), b"x").unwrap();
            let sq = tmp.join(format!("{name}.sqsh"));
            let ok = Command::new("mksquashfs")
                .arg(tmp.join(format!("{name}-tree")))
                .arg(&sq)
                .args(["-noappend", "-quiet"])
                .stdout(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            assert!(ok);
            let img = tmp.join(format!("{name}.AppImage"));
            // The runtime carries the SquashFS magic too (as a constant).
            let mut bytes = b"\x7fELF runtime stub hsqs".to_vec();
            bytes.extend(fs::read(&sq).unwrap());
            fs::write(&img, bytes).unwrap();
            img
        };
        let tauri = make("tauri", "libwebkit2gtk-4.1.so.0");
        let plain = make("plain", "libQt6Core.so.6");
        assert!(appimage_bundles_webkit(&tauri));
        assert!(!appimage_bundles_webkit(&plain));
        let _ = fs::remove_dir_all(&tmp);
    }

    use super::*;

    #[test]
    fn box_program_is_not_sent_to_a_card_the_box_has_no_driver_for() {
        let tmp = std::env::temp_dir().join(format!("favor-boxgpu-{}", std::process::id()));
        let icd = tmp.join("fedora/rootfs/usr/share/vulkan/icd.d");
        fs::create_dir_all(&icd).unwrap();
        fs::write(icd.join("nvidia_icd.json"), b"{}").unwrap();
        fs::create_dir_all(tmp.join("ubuntu/rootfs/usr")).unwrap();
        let v = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        let nv = vec![("VK_LOADER_DRIVERS_SELECT".to_string(), "*nvidia*".to_string())];
        let intel = vec![("VK_LOADER_DRIVERS_SELECT".to_string(), "*intel*".to_string())];
        assert!(box_lacks_driver(&v(&["favor-box", "run", "ubuntu", "--as-user", "--", "app"]), &nv, &tmp));
        assert!(!box_lacks_driver(&v(&["/usr/bin/favor-box", "run", "fedora", "--", "app"]), &nv, &tmp));
        assert!(!box_lacks_driver(&v(&["favor-box", "run", "ubuntu", "--", "app"]), &intel, &tmp));
        assert!(!box_lacks_driver(&v(&["firefox"]), &nv, &tmp));
        assert!(!box_lacks_driver(&v(&["favor-box", "as-user", "--", "/home/u/game"]), &nv, &tmp));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn effective_program_sees_through_sh_c() {
        let v = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        // /usr/bin/ls stands in for a FavorOS program: present on every build host.
        assert_eq!(effective_program(&v(&["sh", "-c", "ls -l /"])), "ls");
        assert_eq!(effective_program(&v(&["sh", "-c", "exec ls"])), "ls");
        assert_eq!(effective_program(&v(&["/usr/bin/ls"])), "ls");
        assert_eq!(effective_program(&v(&["ls", "-a"])), "ls");
    }

    #[test]
    fn root_only_for_the_systems_own_program() {
        let v = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        // A file named like a system program, elsewhere, is not it.
        assert_eq!(effective_program(&v(&["/home/u/ls"])), "");
        assert_eq!(effective_program(&v(&["./ls"])), "");
        // Whatever else a shell line runs besides the program.
        assert_eq!(effective_program(&v(&["sh", "-c", "ls; rm -rf ~"])), "");
        assert_eq!(effective_program(&v(&["sh", "-c", "ls $(id)"])), "");
        assert_eq!(effective_program(&v(&["sh", "-c", "LD_PRELOAD=/tmp/x.so ls"])), "");
        assert_ne!(effective_program(&v(&["sh", "-c", "env LD_PRELOAD=/tmp/x.so ls"])), "ls");
        assert_eq!(effective_program(&v(&["bash", "/tmp/script"])), "");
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
        assert!(is_android_package(Path::new("/home/u/Downloads/telegram.apk")));
        assert!(is_android_package(Path::new("bundle.APKS")));
        assert!(is_android_package(Path::new("game.xapk")));
        assert!(!is_android_package(Path::new("notes.txt")));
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

    #[test]
    fn parses_missing_ldd_libs_and_classifies_linux_programs() {
        let ldd_out = "\tlinux-vdso.so.1 (0x00007fff)\n\tlibQt6Widgets.so.6 => not found\n\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f)\n\tlibxcb-cursor.so.0 => not found\n";
        assert_eq!(
            parse_ldd_missing(ldd_out),
            vec!["libQt6Widgets.so.6", "libxcb-cursor.so.0"]
        );

        let dir = std::env::temp_dir().join(format!("favor-fileops-linux-prog-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let elf = dir.join("mytool");
        fs::write(&elf, b"\x7fELF\x02\x01\x01\x00").unwrap();
        assert!(is_linux_program(&elf));

        let so = dir.join("libfoo.so.1");
        fs::write(&so, b"\x7fELF\x02\x01\x01\x00").unwrap();
        assert!(!is_linux_program(&so));

        let sh = dir.join("launch.sh");
        fs::write(&sh, "#!/bin/sh\necho hi\n").unwrap();
        assert!(!is_linux_program(&sh));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sh, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(is_linux_program(&sh));
        }
        assert!(is_desktop_shortcut(Path::new("/home/u/Desktop/App.desktop")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_runtime_missing_libs_and_davinci_errors() {
        let ld_err = "/opt/resolve/bin/resolve: error while loading shared libraries: libapr-1.so.0: cannot open shared object file: No such file or directory\n";
        assert_eq!(parse_runtime_missing_libs(ld_err), vec!["libapr-1.so.0"]);

        let qt_err = "qt.qpa.plugin: Could not load the Qt platform plugin \"xcb\" because:\nCannot load library /usr/lib/qt6/plugins/platforms/libqxcb.so: (libxcb-cursor.so.0: cannot open shared object file: No such file or directory)\n";
        assert_eq!(parse_runtime_missing_libs(qt_err), vec!["libxcb-cursor.so.0"]);

        let davinci_err = "Error: Missing or outdated system packages detected.\n\nPlease install the following missing packages:\n    libapr1 libaprutil1 libasound2 libglib2.0-0\n\nUse SKIP_PACKAGE_CHECK=1 to bypass the system package check.\n";
        assert_eq!(
            parse_runtime_missing_libs(davinci_err),
            vec!["libapr1", "libaprutil1", "libasound2", "libglib2.0-0"]
        );
    }
}
