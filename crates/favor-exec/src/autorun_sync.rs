//! Synchronizes Windows registry Run autorun entries (`HKCU`/`HKLM` `CurrentVersion\Run`)
//! and scheduled tasks with a logon trigger (`C:\windows\system32\Tasks`)
//! into standard XDG autostart `.desktop` files (`~/.config/autostart/favor-win-run-*.desktop`),
//! and extracts Windows file-type associations (`Software\Classes`) for `.desktop` `MimeType=`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use favor_sysroot::WinSysroot;

const AUTORUN_PREFIX: &str = "favor-win-run-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinAutorunEntry {
    pub name: String,
    pub target_exe: String,
    pub extra_args: String,
    /// Windows path of the working directory, empty when none is set.
    pub work_dir: String,
}

/// Unescapes a Wine `.reg` quoted string literal (e.g. `"\"C:\\Program Files\\App.exe\" /bg"`).
pub(crate) fn unescape_reg_string(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits a Windows command line like `"C:\Program Files\App\app.exe" --minimized`
/// into `(exe_path, rest_args)`.
pub fn split_windows_command(cmd: &str) -> Option<(String, String)> {
    let s = cmd.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = rest[..end].trim().to_string();
        let args = rest[end + 1..].trim().to_string();
        return (!exe.is_empty()).then_some((exe, args));
    }
    // Unquoted: look for `.exe` boundary first so paths with spaces like `C:\Program Files\a.exe /min` work.
    let lower = s.to_ascii_lowercase();
    if let Some(idx) = lower.find(".exe") {
        let split = idx + 4;
        let exe = s[..split].trim().to_string();
        let args = s[split..].trim().to_string();
        return Some((exe, args));
    }
    let mut parts = s.splitn(2, char::is_whitespace);
    let exe = parts.next()?.trim().to_string();
    let args = parts.next().unwrap_or("").trim().to_string();
    (!exe.is_empty()).then_some((exe, args))
}

fn is_noise_autorun(name: &str, exe: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let base = exe
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(exe)
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "wineboot.exe"
            | "winemenubuilder.exe"
            | "services.exe"
            | "explorer.exe"
            | "rundll32.exe"
            | "regsvr32.exe"
            | "cmd.exe"
            | "conhost.exe"
            | "msiexec.exe"
    ) || n.contains("wine")
}

/// Parses `Software\Microsoft\Windows\CurrentVersion\Run` entries from Wine `.reg` file text.
pub fn parse_run_entries(reg_text: &str) -> Vec<WinAutorunEntry> {
    let mut out = Vec::new();
    let mut in_run = false;
    for raw_line in reg_text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            let lower = line.to_ascii_lowercase();
            in_run = lower.starts_with("[software\\\\microsoft\\\\windows\\\\currentversion\\\\run]")
                || lower.starts_with("[software\\\\microsoft\\\\windows\\\\currentversion\\\\run ")
                || lower.starts_with("[software\\\\wow6432node\\\\microsoft\\\\windows\\\\currentversion\\\\run]")
                || lower.starts_with("[software\\\\wow6432node\\\\microsoft\\\\windows\\\\currentversion\\\\run ");
            continue;
        }
        if !in_run || !line.starts_with('"') {
            continue;
        }
        let Some(eq) = line.find("\"=") else {
            continue;
        };
        let key_name = unescape_reg_string(&line[..=eq]);
        let val_raw = line[eq + 2..].trim();
        if !val_raw.starts_with('"') {
            continue;
        }
        let cmd = unescape_reg_string(val_raw);
        let Some((exe, args)) = split_windows_command(&cmd) else {
            continue;
        };
        if is_noise_autorun(&key_name, &exe) {
            continue;
        }
        out.push(WinAutorunEntry {
            name: key_name,
            target_exe: exe,
            extra_args: args,
            work_dir: String::new(),
        });
    }
    out
}

/// The text of a task file: UTF-16 as Windows writes it, or UTF-8.
fn decode_task_file(bytes: &[u8]) -> String {
    let wide = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| unit([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        [b'<', 0, ..] => wide(bytes, u16::from_le_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Contents of every `<name>` element of `xml`; an empty element gives an empty string.
fn xml_elements<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find(&open) {
        rest = &rest[at + open.len()..];
        if !rest.starts_with(['>', '/', ' ', '\t', '\r', '\n']) {
            continue;
        }
        let Some(end) = rest.find('>') else { break };
        let empty = rest[..end].ends_with('/');
        rest = &rest[end + 1..];
        if empty {
            out.push("");
            continue;
        }
        let Some(end) = rest.find(&close) else { break };
        out.push(&rest[..end]);
        rest = &rest[end + close.len()..];
    }
    out
}

fn xml_text(xml: &str, name: &str) -> Option<String> {
    let text = xml_elements(xml, name).first()?.trim();
    Some(
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// The programs a task starts at logon. `now` is the local time as `2026-01-31T10:00:00`.
pub fn parse_logon_task(name: &str, xml: &str, now: &str) -> Vec<WinAutorunEntry> {
    let off = |block: &str| xml_text(block, "Enabled").is_some_and(|v| v == "false" || v == "0");
    let settings = xml_elements(xml, "Settings").first().copied().unwrap_or("");
    let due = xml_elements(xml, "LogonTrigger").into_iter().any(|t| {
        let ended = xml_text(t, "EndBoundary").is_some_and(|end| end.as_str() < now);
        let early = xml_text(t, "StartBoundary").is_some_and(|start| start.as_str() > now);
        !off(t) && !ended && !early
    });
    if !due || off(settings) {
        return Vec::new();
    }
    let actions = xml_elements(xml, "Actions").first().copied().unwrap_or("");
    xml_elements(actions, "Exec")
        .into_iter()
        .filter_map(|exec| {
            let target_exe = xml_text(exec, "Command")?.trim_matches('"').to_string();
            (!target_exe.is_empty()).then(|| WinAutorunEntry {
                name: name.to_string(),
                target_exe,
                extra_args: xml_text(exec, "Arguments").unwrap_or_default(),
                work_dir: xml_text(exec, "WorkingDirectory").unwrap_or_default().trim_matches('"').to_string(),
            })
        })
        .collect()
}

fn local_time() -> String {
    // SAFETY: both structures belong to this function.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Logon tasks of a folder and the folders in it, as `(path of the task, entry)`.
fn collect_logon_tasks(dir: &Path, folder: &str, now: &str, out: &mut Vec<(String, WinAutorunEntry)>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut items: Vec<_> = rd.flatten().collect();
    items.sort_by_key(|i| i.file_name());
    for item in items {
        let name = item.file_name().to_string_lossy().into_owned();
        let Ok(kind) = item.file_type() else { continue };
        let task = format!("{folder}{name}");
        if kind.is_dir() {
            collect_logon_tasks(&item.path(), &format!("{task}-"), now, out);
        } else if kind.is_file() {
            let Ok(bytes) = fs::read(item.path()) else { continue };
            for (i, entry) in parse_logon_task(&name, &decode_task_file(&bytes), now).into_iter().enumerate() {
                let id = if i == 0 { task.clone() } else { format!("{task}-{}", i + 1) };
                out.push((id, entry));
            }
        }
    }
}

/// Replaces the `%NAME%` variables a task may use in its paths.
pub(crate) fn expand_windows_vars(text: &str, user: &str) -> String {
    let home = format!("C:\\Users\\{user}");
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('%') {
        let Some(len) = rest[at + 1..].find('%') else { break };
        let value = match rest[at + 1..at + 1 + len].to_ascii_lowercase().as_str() {
            "systemroot" | "windir" => "C:\\windows".to_string(),
            "systemdrive" | "homedrive" => "C:".to_string(),
            "programfiles" | "programw6432" => "C:\\Program Files".to_string(),
            "programfiles(x86)" => "C:\\Program Files (x86)".to_string(),
            "programdata" | "allusersprofile" => "C:\\ProgramData".to_string(),
            "public" => "C:\\Users\\Public".to_string(),
            "userprofile" => home.clone(),
            "appdata" => format!("{home}\\AppData\\Roaming"),
            "localappdata" => format!("{home}\\AppData\\Local"),
            "temp" | "tmp" => format!("{home}\\AppData\\Local\\Temp"),
            _ => {
                out.push_str(&rest[..at + 1]);
                rest = &rest[at + 1..];
                continue;
            }
        };
        out.push_str(&rest[..at]);
        out.push_str(&value);
        rest = &rest[at + len + 2..];
    }
    out + rest
}

/// The program of a task: a full path, or a name to look for in the Windows folders.
fn find_task_program(sysroot: &WinSysroot, command: &str) -> Option<PathBuf> {
    let candidates: Vec<String> = if command.contains(['\\', '/']) {
        vec![command.to_string()]
    } else {
        vec![format!("C:\\windows\\system32\\{command}"), format!("C:\\windows\\{command}")]
    };
    candidates
        .iter()
        .flat_map(|c| [c.clone(), format!("{c}.exe")])
        .filter_map(|c| sysroot.win_to_linux(&c).ok())
        .find(|p| p.is_file())
}

/// Divides an argument string as `CommandLineToArgvW` does.
pub(crate) fn split_windows_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                let mut count = 1;
                while it.next_if_eq(&'\\').is_some() {
                    count += 1;
                }
                any = true;
                if it.peek() == Some(&'"') {
                    cur.extend(std::iter::repeat_n('\\', count / 2));
                    if count % 2 == 1 {
                        it.next();
                        cur.push('"');
                    }
                } else {
                    cur.extend(std::iter::repeat_n('\\', count));
                }
            }
            '"' => {
                if quoted && it.next_if_eq(&'"').is_some() {
                    cur.push('"');
                } else {
                    quoted = !quoted;
                }
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// One argument of an `Exec=` line. The value of a key is unescaped before the line is divided,
/// so a backslash inside the quotes is written four times.
fn exec_arg(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '\\' => out.push_str("\\\\\\\\"),
            '"' => out.push_str("\\\\\""),
            '%' => out.push_str("%%"),
            '\r' | '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "app".to_string()
    } else {
        trimmed.to_string()
    }
}

fn desktop_user_autostart_dir() -> Option<PathBuf> {
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() && home != "/root" {
            return Some(PathBuf::from(home).join(".config/autostart"));
        }
    }
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let user = settings.session.user_name.trim();
    if !user.is_empty() {
        let p = PathBuf::from("/home").join(user).join(".config/autostart");
        if p.parent().is_some_and(|d| d.exists()) {
            return Some(p);
        }
    }
    None
}

/// Syncs Windows `CurrentVersion\Run` entries and logon tasks into `~/.config/autostart/favor-win-run-*.desktop`.
/// Preserves user's `Hidden=true` / `X-GNOME-Autostart-enabled=false` toggles if edited in Settings.
pub fn sync_autorun(sysroot: &WinSysroot) -> usize {
    let Some(autostart_dir) = desktop_user_autostart_dir() else {
        return 0;
    };
    sync_autorun_into(sysroot, &autostart_dir)
}

pub fn sync_autorun_into(sysroot: &WinSysroot, autostart_dir: &Path) -> usize {
    let prefix = sysroot.wine_prefix();
    let mut entries = Vec::new();
    for reg_name in ["user.reg", "system.reg"] {
        if let Ok(text) = fs::read_to_string(prefix.join(reg_name)) {
            entries.extend(parse_run_entries(&text));
        }
    }

    let _ = fs::create_dir_all(autostart_dir);
    let mut keep = BTreeSet::new();
    let mut written = 0;

    let mut found: Vec<(String, WinAutorunEntry, PathBuf)> = Vec::new();
    for e in entries {
        let resolved = sysroot
            .win_to_linux(&e.target_exe)
            .ok()
            .filter(|p| p.is_file());
        if let Some(exe) = resolved {
            found.push((slugify(&e.name), e, exe));
        }
    }
    let mut tasks = Vec::new();
    collect_logon_tasks(&sysroot.drive_c().join("windows/system32/Tasks"), "", &local_time(), &mut tasks);
    for (id, mut e) in tasks {
        e.target_exe = expand_windows_vars(&e.target_exe, sysroot.user_name());
        e.extra_args = expand_windows_vars(&e.extra_args, sysroot.user_name());
        e.work_dir = expand_windows_vars(&e.work_dir, sysroot.user_name());
        if let Some(exe) = find_task_program(sysroot, &e.target_exe) {
            found.push((format!("task-{}", slugify(&id)), e, exe));
        }
    }

    for (slug, e, linux_exe) in found {
        let fname = format!("{AUTORUN_PREFIX}{slug}.desktop");
        let path = autostart_dir.join(&fname);
        keep.insert(fname);

        // Preserve user's disabled toggle if they turned off autostart in Settings.
        let mut disabled_lines = String::new();
        if let Ok(existing) = fs::read_to_string(&path) {
            for l in existing.lines() {
                if l.starts_with("Hidden=") || l.starts_with("X-GNOME-Autostart-enabled=") {
                    disabled_lines.push_str(l);
                    disabled_lines.push('\n');
                }
            }
        }

        let mut exec_cmd = format!("favor-win {}", exec_arg(&linux_exe.to_string_lossy()));
        for arg in split_windows_args(&e.extra_args) {
            exec_cmd.push(' ');
            exec_cmd.push_str(&exec_arg(&arg));
        }
        let work_dir = sysroot
            .win_to_linux(&e.work_dir)
            .ok()
            .filter(|p| p.is_dir())
            .map(|p| format!("Path={}\n", p.display().to_string().replace('\\', "\\\\")))
            .unwrap_or_default();
        let body = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name={}\n\
             Exec={}\n\
             {}\
             X-FavorOS-WinAutorun=true\n\
             {}",
            e.name.replace(['\r', '\n'], " ").replace('\\', "\\\\"),
            exec_cmd,
            work_dir,
            disabled_lines
        );
        if fs::read_to_string(&path).ok().as_deref() != Some(body.as_str()) {
            if fs::write(&path, body).is_ok() {
                written += 1;
            }
        }
    }

    // Remove stale autorun entries whose Windows app was uninstalled or removed from Run.
    if let Ok(rd) = fs::read_dir(autostart_dir) {
        for item in rd.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            if name.starts_with(AUTORUN_PREFIX) && name.ends_with(".desktop") && !keep.contains(&name) {
                let _ = fs::remove_file(item.path());
            }
        }
    }

    written
}

/// Maps common file extensions to standard XDG MIME types for `.desktop` `MimeType=`.
fn mime_for_extension(ext: &str) -> Option<&'static str> {
    match ext {
        "flp" => Some("application/x-fl-studio-project"),
        "psd" => Some("image/vnd.adobe.photoshop"),
        "pdf" => Some("application/pdf"),
        "txt" | "log" | "ini" | "cfg" => Some("text/plain"),
        "rtf" => Some("application/rtf"),
        "csv" => Some("text/csv"),
        "xml" => Some("application/xml"),
        "json" => Some("application/json"),
        "doc" => Some("application/msword"),
        "docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "xls" => Some("application/vnd.ms-excel"),
        "xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "ppt" => Some("application/vnd.ms-powerpoint"),
        "pptx" => Some("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "zip" => Some("application/zip"),
        "rar" => Some("application/vnd.rar"),
        "7z" => Some("application/x-7z-compressed"),
        "tar" => Some("application/x-tar"),
        "gz" => Some("application/gzip"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "gif" => Some("image/gif"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/vnd.microsoft.icon"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "flac" => Some("audio/flac"),
        "ogg" => Some("audio/ogg"),
        "mp4" => Some("video/mp4"),
        "mkv" => Some("video/x-matroska"),
        "avi" => Some("video/x-msvideo"),
        "epub" => Some("application/epub+zip"),
        "djvu" => Some("image/vnd.djvu"),
        "torrent" => Some("application/x-bittorrent"),
        "dwg" => Some("image/vnd.dwg"),
        "dxf" => Some("image/vnd.dxf"),
        "html" | "htm" => Some("text/html"),
        "favorsync" => Some("application/x-favoros-settings"),
        _ => None,
    }
}

/// A custom URI protocol registered under `HKCR\<scheme>` (`"URL Protocol"=""`) by a Windows app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlProtocolHandler {
    pub scheme: String,
    pub exe_win_path: String,
    pub exe_basename: String,
    pub extra_args: Vec<String>,
}

/// Built-in web/system URI schemes that Windows apps must never hijack from FavorOS/Firefox.
fn is_reserved_url_scheme(scheme: &str) -> bool {
    matches!(
        scheme,
        "http"
            | "https"
            | "ftp"
            | "ftps"
            | "file"
            | "mailto"
            | "about"
            | "javascript"
            | "data"
            | "blob"
            | "ws"
            | "wss"
            | "ms-settings"
            | "ms-help"
            | "res"
            | "mhtml"
            | "mk"
            | "its"
            | "shell"
            | "search-ms"
            | "rlogin"
            | "telnet"
            | "tn3270"
            | "gopher"
            | "news"
            | "nntp"
            | "snews"
            | "wais"
            | "htmlfile"
    )
}

fn is_valid_url_scheme(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && s.len() <= 40
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Extracts `exe_basename_lower -> {mime_types}` (including `x-scheme-handler/<scheme>` from
/// registered Windows `URL Protocol` handlers) from `Software\Classes` registry hives.
pub fn extract_exe_mime_types(prefix: &Path) -> HashMap<String, BTreeSet<String>> {
    let mut ext_to_progid: BTreeMap<String, String> = BTreeMap::new();
    let mut ext_to_mime: BTreeMap<String, String> = BTreeMap::new();
    let mut progid_to_cmd: BTreeMap<String, (String, String, Vec<String>)> = BTreeMap::new();
    let mut url_schemes: BTreeSet<String> = BTreeSet::new();

    for reg_name in ["system.reg", "user.reg"] {
        let Ok(text) = fs::read_to_string(prefix.join(reg_name)) else {
            continue;
        };
        parse_classes_from_reg(
            &text,
            &mut ext_to_progid,
            &mut ext_to_mime,
            &mut progid_to_cmd,
            &mut url_schemes,
        );
    }

    let mut out: HashMap<String, BTreeSet<String>> = HashMap::new();
    for (ext, progid) in &ext_to_progid {
        let Some((_, exe, _)) = progid_to_cmd.get(&progid.to_ascii_lowercase()) else {
            continue;
        };
        if is_noise_autorun("", exe) || exe == "notepad.exe" || exe == "wordpad.exe" || exe == "winebrowser.exe" {
            continue;
        }
        let mime = ext_to_mime
            .get(ext)
            .cloned()
            .or_else(|| mime_for_extension(ext).map(str::to_string));
        if let Some(m) = mime {
            out.entry(exe.clone()).or_default().insert(m);
        }
    }

    for scheme in &url_schemes {
        if is_reserved_url_scheme(scheme) || !is_valid_url_scheme(scheme) {
            continue;
        }
        let Some((_, exe, _)) = progid_to_cmd.get(scheme) else {
            continue;
        };
        if is_noise_autorun("", exe) || exe == "winebrowser.exe" || exe == "iexplore.exe" {
            continue;
        }
        out.entry(exe.clone())
            .or_default()
            .insert(format!("x-scheme-handler/{scheme}"));
    }

    out
}

/// Extracts custom Windows `URL Protocol` handlers (e.g. `discord://`, `roblox-player://`, `tg://`)
/// from `Software\Classes` registry hives.
pub fn extract_url_protocols(prefix: &Path) -> Vec<UrlProtocolHandler> {
    let mut ext_to_progid: BTreeMap<String, String> = BTreeMap::new();
    let mut ext_to_mime: BTreeMap<String, String> = BTreeMap::new();
    let mut progid_to_cmd: BTreeMap<String, (String, String, Vec<String>)> = BTreeMap::new();
    let mut url_schemes: BTreeSet<String> = BTreeSet::new();

    for reg_name in ["system.reg", "user.reg"] {
        let Ok(text) = fs::read_to_string(prefix.join(reg_name)) else {
            continue;
        };
        parse_classes_from_reg(
            &text,
            &mut ext_to_progid,
            &mut ext_to_mime,
            &mut progid_to_cmd,
            &mut url_schemes,
        );
    }

    let mut out = Vec::new();
    for scheme in url_schemes {
        if is_reserved_url_scheme(&scheme) || !is_valid_url_scheme(&scheme) {
            continue;
        }
        let Some((exe_win_path, exe_basename, extra_args)) = progid_to_cmd.get(&scheme) else {
            continue;
        };
        if is_noise_autorun("", exe_basename)
            || exe_basename == "winebrowser.exe"
            || exe_basename == "iexplore.exe"
        {
            continue;
        }
        out.push(UrlProtocolHandler {
            scheme,
            exe_win_path: exe_win_path.clone(),
            exe_basename: exe_basename.clone(),
            extra_args: extra_args.clone(),
        });
    }
    out
}

/// Splits extra arguments from a Windows `shell\open\command` tail, dropping `%1` / `"%1"` / `%l`
/// placeholders (which FreeDesktop `%u` supplies at launch).
fn extract_static_url_args(tail: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in tail.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    let tok = std::mem::take(&mut cur);
                    if !matches!(tok.to_ascii_lowercase().as_str(), "%1" | "%l" | "%*") && !tok.contains("%1") {
                        out.push(tok);
                    }
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any && !matches!(cur.to_ascii_lowercase().as_str(), "%1" | "%l" | "%*") && !cur.contains("%1") {
        out.push(cur);
    }
    out
}

fn parse_classes_from_reg(
    reg_text: &str,
    ext_to_progid: &mut BTreeMap<String, String>,
    ext_to_mime: &mut BTreeMap<String, String>,
    progid_to_cmd: &mut BTreeMap<String, (String, String, Vec<String>)>,
    url_schemes: &mut BTreeSet<String>,
) {
    enum Section {
        None,
        Ext(String),
        Scheme(String),
        OpenCmd(String),
    }
    let mut cur = Section::None;
    for raw_line in reg_text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            cur = Section::None;
            let Some(close) = line.find(']') else {
                continue;
            };
            let key = &line[1..close];
            let lower = key.to_ascii_lowercase();
            let sub = if let Some(s) = lower.strip_prefix("software\\\\classes\\\\") {
                s
            } else {
                continue;
            };
            if let Some(ext) = sub.strip_prefix('.') {
                if !ext.is_empty() && !ext.contains("\\\\") && ext.len() <= 12 {
                    cur = Section::Ext(ext.to_string());
                }
            } else if let Some(progid) = sub.strip_suffix("\\\\shell\\\\open\\\\command") {
                if !progid.is_empty() && !progid.contains("\\\\") {
                    cur = Section::OpenCmd(progid.to_string());
                }
            } else if !sub.is_empty() && !sub.contains("\\\\") {
                cur = Section::Scheme(sub.to_string());
            }
            continue;
        }
        match &cur {
            Section::Ext(ext) => {
                if let Some(val) = line.strip_prefix("@=") {
                    if val.starts_with('"') {
                        let pid = unescape_reg_string(val);
                        if !pid.is_empty() {
                            ext_to_progid.insert(ext.clone(), pid);
                        }
                    }
                } else if line.to_ascii_lowercase().starts_with("\"content type\"=") {
                    if let Some(eq) = line.find('=') {
                        let m = unescape_reg_string(&line[eq + 1..]);
                        if m.contains('/') && !m.contains(';') {
                            ext_to_mime.insert(ext.clone(), m.to_ascii_lowercase());
                        }
                    }
                }
            }
            Section::Scheme(scheme) => {
                if line.to_ascii_lowercase().starts_with("\"url protocol\"=") {
                    url_schemes.insert(scheme.clone());
                }
            }
            Section::OpenCmd(progid) => {
                if let Some(val) = line.strip_prefix("@=") {
                    if val.starts_with('"') {
                        let cmd = unescape_reg_string(val);
                        if let Some((exe, rest)) = split_windows_command(&cmd) {
                            if let Some(base) = exe.rsplit(['\\', '/']).next() {
                                let b = base.to_ascii_lowercase();
                                if b.ends_with(".exe") {
                                    let extra = extract_static_url_args(&rest);
                                    progid_to_cmd.insert(progid.clone(), (exe, b, extra));
                                }
                            }
                        }
                    }
                }
            }
            Section::None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_run_entries_and_filters_wine_noise() {
        let reg = r#"
[Software\\Microsoft\\Windows\\CurrentVersion\\Run] 1700000000
"BloodyWorkShop8"="\"C:\\Program Files (x86)\\BloodyWorkShop8\\BloodyWorkShop8.exe\" /tray"
"WineHelper"="C:\\windows\\system32\\winemenubuilder.exe"
"#;
        let entries = parse_run_entries(reg);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "BloodyWorkShop8");
        assert_eq!(entries[0].target_exe, r"C:\Program Files (x86)\BloodyWorkShop8\BloodyWorkShop8.exe");
        assert_eq!(entries[0].extra_args, "/tray");
    }

    #[test]
    fn extracts_mime_types_from_classes() {
        let dir = tempfile::tempdir().unwrap();
        let reg = r#"
[Software\\Classes\\.flp] 1700000000
@="FLStudio.Project"

[Software\\Classes\\FLStudio.Project\\shell\\open\\command] 1700000000
@="\"C:\\Program Files\\Image-Line\\FL Studio 2026\\FL64.exe\" \"%1\""

[Software\\Classes\\.psd] 1700000000
@="Photoshop.Image"
"Content Type"="image/vnd.adobe.photoshop"

[Software\\Classes\\Photoshop.Image\\shell\\open\\command] 1700000000
@="\"C:\\Program Files\\Adobe\\Photoshop.exe\" \"%1\""
"#;
        fs::write(dir.path().join("system.reg"), reg).unwrap();
        let map = extract_exe_mime_types(dir.path());
        assert!(map.get("fl64.exe").unwrap().contains("application/x-fl-studio-project"));
        assert!(map.get("photoshop.exe").unwrap().contains("image/vnd.adobe.photoshop"));
    }

    #[test]
    fn extracts_custom_url_protocols_without_hijacking_http() {
        let dir = tempfile::tempdir().unwrap();
        let reg = r#"
[Software\\Classes\\discord] 1700000000
@="URL:Discord Protocol"
"URL Protocol"=""

[Software\\Classes\\discord\\shell\\open\\command] 1700000000
@="\"C:\\Users\\User\\AppData\\Local\\Discord\\Discord.exe\" --url -- \"%1\""

[Software\\Classes\\roblox-player] 1700000000
"URL Protocol"=""

[Software\\Classes\\roblox-player\\shell\\open\\command] 1700000000
@="\"C:\\Program Files\\Roblox\\RobloxPlayerLauncher.exe\" \"%1\""

[Software\\Classes\\https] 1700000000
"URL Protocol"=""

[Software\\Classes\\https\\shell\\open\\command] 1700000000
@="\"C:\\Program Files\\SomeApp\\browser.exe\" \"%1\""
"#;
        fs::write(dir.path().join("user.reg"), reg).unwrap();
        let map = extract_exe_mime_types(dir.path());
        assert!(map.get("discord.exe").unwrap().contains("x-scheme-handler/discord"));
        assert!(map.get("robloxplayerlauncher.exe").unwrap().contains("x-scheme-handler/roblox-player"));
        assert!(!map.contains_key("browser.exe"));

        let handlers = extract_url_protocols(dir.path());
        assert_eq!(handlers.len(), 2);
        let discord = handlers.iter().find(|h| h.scheme == "discord").unwrap();
        assert_eq!(discord.exe_basename, "discord.exe");
        assert_eq!(discord.extra_args, vec!["--url", "--"]);
    }

    #[test]
    fn sync_autorun_preserves_hidden_flag_and_cleans_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();
        let exe = sys.drive_c().join("Program Files/MyApp/MyApp.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"MZ").unwrap();

        let prefix = sys.wine_prefix();
        fs::create_dir_all(&prefix).unwrap();
        fs::write(
            prefix.join("user.reg"),
            "[Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Run] 1\n\"MyApp\"=\"\\\"C:\\\\Program Files\\\\MyApp\\\\MyApp.exe\\\" --tray\"\n",
        )
        .unwrap();

        let autostart = tmp.path().join("autostart");
        fs::create_dir_all(&autostart).unwrap();
        fs::write(autostart.join("favor-win-run-stale.desktop"), "[Desktop Entry]\n").unwrap();
        fs::write(
            autostart.join("favor-win-run-myapp.desktop"),
            "[Desktop Entry]\nHidden=true\n",
        )
        .unwrap();

        sync_autorun_into(&sys, &autostart);
        assert!(!autostart.join("favor-win-run-stale.desktop").exists());
        let body = fs::read_to_string(autostart.join("favor-win-run-myapp.desktop")).unwrap();
        assert!(body.contains("Exec=favor-win "));
        assert!(body.contains("--tray"));
        assert!(body.contains("Hidden=true"));
    }

    const TASK: &str = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers>
  <Settings><Enabled>true</Enabled></Settings>
  <Actions Context="Author">
    <Exec><Command>"%ProgramFiles%\MyApp\MyApp.exe"</Command><Arguments>--dir "C:\new folder\" a&amp;b 50%</Arguments><WorkingDirectory>C:\Program Files\MyApp</WorkingDirectory></Exec>
  </Actions>
</Task>"#;

    #[test]
    fn logon_tasks_follow_their_triggers() {
        let now = "2026-06-01T12:00:00";
        let entries = parse_logon_task("t", TASK, now);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].target_exe, r"%ProgramFiles%\MyApp\MyApp.exe");
        assert_eq!(entries[0].extra_args, r#"--dir "C:\new folder\" a&b 50%"#);
        assert_eq!(parse_logon_task("t", &TASK.replace("<LogonTrigger><Enabled>true</Enabled></LogonTrigger>", "<LogonTrigger />"), now).len(), 1);

        let none = |from: &str, to: &str| parse_logon_task("t", &TASK.replace(from, to), now).is_empty();
        assert!(none("LogonTrigger", "BootTrigger"));
        assert!(none("<LogonTrigger><Enabled>true", "<LogonTrigger><Enabled>false"));
        assert!(none("<Settings><Enabled>true", "<Settings><Enabled>false"));
        assert!(none("<LogonTrigger>", "<LogonTrigger><EndBoundary>2026-01-01T00:00:00</EndBoundary>"));
        assert!(none("<LogonTrigger>", "<LogonTrigger><StartBoundary>2027-01-01T00:00:00</StartBoundary>"));
    }

    #[test]
    fn windows_arguments_survive_the_exec_line() {
        assert_eq!(split_windows_args(r#"a "b c" "C:\dir\\" \"q\" """#), ["a", "b c", r"C:\dir\", "\"q\"", ""]);
        assert_eq!(exec_arg(r#"C:\new "x" 5%"#), r#""C:\\\\new \\"x\\" 5%%""#);
        assert_eq!(expand_windows_vars("%SystemRoot%\\a %nosuch% 5%", "User"), "C:\\windows\\a %nosuch% 5%");
    }

    #[test]
    fn a_logon_task_becomes_an_autostart_entry_and_leaves_with_the_task() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();
        let exe = sys.drive_c().join("Program Files/MyApp/MyApp.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"MZ").unwrap();
        let task = sys.drive_c().join("windows/system32/Tasks/Vendor/Start My App");
        fs::create_dir_all(task.parent().unwrap()).unwrap();
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(TASK.encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(&task, bytes).unwrap();

        let autostart = tmp.path().join("autostart");
        sync_autorun_into(&sys, &autostart);
        let entry = autostart.join("favor-win-run-task-vendor-start-my-app.desktop");
        let body = fs::read_to_string(&entry).unwrap();
        assert!(body.contains("Name=Start My App\n"), "{body}");
        assert!(body.contains("/Program Files/MyApp/MyApp.exe\" \"--dir\""), "{body}");
        assert!(body.contains("\nPath="), "{body}");

        fs::remove_file(&task).unwrap();
        sync_autorun_into(&sys, &autostart);
        assert!(!entry.exists());
    }
}
