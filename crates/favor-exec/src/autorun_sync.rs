//! Synchronizes Windows registry Run autorun entries (`HKCU`/`HKLM` `CurrentVersion\Run`)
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
        });
    }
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

/// Syncs Windows `CurrentVersion\Run` entries into `~/.config/autostart/favor-win-run-*.desktop`.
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

    for e in entries {
        let resolved = sysroot
            .win_to_linux(&e.target_exe)
            .ok()
            .filter(|p| p.is_file());
        let Some(linux_exe) = resolved else {
            continue;
        };
        let fname = format!("{AUTORUN_PREFIX}{}.desktop", slugify(&e.name));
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

        let exec_cmd = if e.extra_args.is_empty() {
            format!("favor-win \"{}\"", linux_exe.display())
        } else {
            format!("favor-win \"{}\" {}", linux_exe.display(), e.extra_args)
        };
        let body = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name={}\n\
             Exec={}\n\
             X-FavorOS-WinAutorun=true\n\
             {}",
            e.name.replace(['\r', '\n'], " "),
            exec_cmd.replace(['\r', '\n'], " "),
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
        _ => None,
    }
}

/// Extracts `exe_basename_lower -> {mime_types}` from Windows `Software\Classes` registry hives.
pub fn extract_exe_mime_types(prefix: &Path) -> HashMap<String, BTreeSet<String>> {
    let mut ext_to_progid: BTreeMap<String, String> = BTreeMap::new();
    let mut ext_to_mime: BTreeMap<String, String> = BTreeMap::new();
    let mut progid_to_exe: BTreeMap<String, String> = BTreeMap::new();

    for reg_name in ["system.reg", "user.reg"] {
        let Ok(text) = fs::read_to_string(prefix.join(reg_name)) else {
            continue;
        };
        parse_classes_from_reg(&text, &mut ext_to_progid, &mut ext_to_mime, &mut progid_to_exe);
    }

    let mut out: HashMap<String, BTreeSet<String>> = HashMap::new();
    for (ext, progid) in &ext_to_progid {
        let Some(exe) = progid_to_exe.get(&progid.to_ascii_lowercase()) else {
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
    out
}

fn parse_classes_from_reg(
    reg_text: &str,
    ext_to_progid: &mut BTreeMap<String, String>,
    ext_to_mime: &mut BTreeMap<String, String>,
    progid_to_exe: &mut BTreeMap<String, String>,
) {
    enum Section {
        None,
        Ext(String),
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
            Section::OpenCmd(progid) => {
                if let Some(val) = line.strip_prefix("@=") {
                    if val.starts_with('"') {
                        let cmd = unescape_reg_string(val);
                        if let Some((exe, _)) = split_windows_command(&cmd) {
                            if let Some(base) = exe.rsplit(['\\', '/']).next() {
                                let b = base.to_ascii_lowercase();
                                if b.ends_with(".exe") {
                                    progid_to_exe.insert(progid.clone(), b);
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
}
