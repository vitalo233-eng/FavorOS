//! System file clipboard (`text/uri-list` + `x-special/gnome-copied-files`, interoperable with
//! Nautilus, Thunar, Dolphin, browsers, etc.) and lightweight cross-window drag handoff via
//! `$XDG_RUNTIME_DIR/favor-files-drag.uri`.

use crate::xbel::{file_uri_to_path, path_to_file_uri};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileClipboard {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

/// Formats paths as `x-special/gnome-copied-files` (`copy\nfile://...\nfile://...`).
pub fn encode_gnome_copied_files(paths: &[PathBuf], cut: bool) -> String {
    let mut out = String::from(if cut { "cut" } else { "copy" });
    for p in paths {
        out.push('\n');
        out.push_str(&path_to_file_uri(p));
    }
    out
}

/// Parses `x-special/gnome-copied-files` payload back into `(cut, paths)`.
pub fn parse_gnome_copied_files(data: &str) -> Option<FileClipboard> {
    let mut lines = data.lines().map(str::trim).filter(|l| !l.is_empty());
    let mode = lines.next()?;
    let cut = match mode {
        "cut" => true,
        "copy" => false,
        _ => return None,
    };
    let paths: Vec<PathBuf> = lines.filter_map(file_uri_to_path).collect();
    if paths.is_empty() {
        None
    } else {
        Some(FileClipboard { paths, cut })
    }
}

/// Formats paths as RFC 2483 `text/uri-list` (`file://...\r\n`).
pub fn encode_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for p in paths {
        out.push_str(&path_to_file_uri(p));
        out.push_str("\r\n");
    }
    out
}

/// Parses RFC 2483 `text/uri-list` (ignoring `#` comment lines and blank lines).
pub fn parse_uri_list(data: &str) -> Vec<PathBuf> {
    data.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(file_uri_to_path)
        .collect()
}

/// Asks favor-comp (`clipboard files copy|cut <uri>...` on its socket) to put the files on the
/// clipboard. False when there is no FavorOS compositor (other desktops, tests).
fn compositor_copy_files(cut: bool, uris: &[String]) -> bool {
    compositor_command(&format!("clipboard files {} {}", if cut { "cut" } else { "copy" }, uris.join(" ")))
}

/// Hands a drag that left the Files window to favor-comp, which drags the files to any program
/// (Telegram, browsers, other file managers). False without a FavorOS compositor.
pub fn start_compositor_drag(paths: &[PathBuf]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let uris: Vec<String> = paths.iter().map(|p| path_to_file_uri(p)).collect();
    // Files opened by a program (a browser's "show in the folder") runs without rights: its
    // commands are not taken, its request is.
    compositor_command(&format!("clipboard drag {}", uris.join(" "))) || favor_config::open_request::drag_files(&uris)
}

/// One command on favor-comp's socket; true when it answered `ok`.
fn compositor_command(cmd: &str) -> bool {
    use std::io::{BufRead, BufReader};
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/run/user/0"));
    let mut tried = vec![dir.join("favor-comp.sock")];
    tried.push(PathBuf::from("/run/user/0/favor-comp.sock"));
    for sock in tried {
        let Ok(mut s) = std::os::unix::net::UnixStream::connect(&sock) else { continue };
        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        if s.write_all(format!("{cmd}\n").as_bytes()).is_err() {
            continue;
        }
        let mut line = String::new();
        if BufReader::new(s).read_line(&mut line).is_ok() && line.trim() == "ok" {
            return true;
        }
    }
    false
}

/// Publishes copied/cut files to the system Wayland/X11 clipboard in `x-special/gnome-copied-files`
/// and `text/uri-list` (non-blocking helper spawn; fails silently in headless environments).
pub fn write_system_file_clipboard(paths: &[PathBuf], cut: bool) {
    if paths.is_empty() {
        return;
    }
    let gnome = encode_gnome_copied_files(paths, cut);
    let uri_list = encode_uri_list(paths);

    let gnome_c = gnome.clone();
    let uri_c = uri_list.clone();
    let uris: Vec<String> = paths.iter().map(|p| path_to_file_uri(p)).collect();
    std::thread::spawn(move || {
        // FavorOS: the compositor owns the selection and offers every type at once
        // (text/uri-list for Qt/GTK/browsers/Telegram, gnome-copied-files for file managers).
        if compositor_copy_files(cut, &uris) {
            return;
        }
        let mut wrote = false;
        // `wl-copy` offers one type: text/uri-list is the one most programs can paste.
        if let Ok(mut child) = Command::new("wl-copy")
            .args(["--type", "text/uri-list"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(uri_c.as_bytes());
            }
            let _ = child.wait();
            wrote = true;
        }
        if !wrote {
            if let Ok(mut child) = Command::new("xclip")
                .args([
                    "-selection",
                    "clipboard",
                    "-t",
                    "x-special/gnome-copied-files",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(gnome_c.as_bytes());
                }
                let _ = child.wait();
            } else if let Ok(mut child) = Command::new("xclip")
                .args(["-selection", "clipboard", "-t", "text/uri-list"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(uri_c.as_bytes());
                }
                let _ = child.wait();
            }
        }
    });
}

/// What the clipboard of the desktop holds, whichever window or program put it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemClipboard {
    Files(FileClipboard),
    /// Something else: a text, a picture.
    Other,
    /// Empty, or there is no way to ask (no desktop, tests).
    Unknown,
}

impl SystemClipboard {
    /// Is there something to paste as files? Files that were cut and pasted already are gone from
    /// their place, though the clipboard still names them. `None` when the clipboard cannot tell.
    pub fn has_files(&self) -> Option<bool> {
        match self {
            SystemClipboard::Files(fc) => Some(fc.paths.iter().any(|p| p.symlink_metadata().is_ok())),
            SystemClipboard::Other => Some(false),
            SystemClipboard::Unknown => None,
        }
    }
}

pub fn read_system_clipboard() -> SystemClipboard {
    if let Some(fc) = read_system_file_clipboard() {
        return SystemClipboard::Files(fc);
    }
    let types = Command::new("wl-paste").arg("--list-types").stderr(Stdio::null()).output();
    match types {
        Ok(out) if out.status.success() && !out.stdout.trim_ascii().is_empty() => SystemClipboard::Other,
        _ => SystemClipboard::Unknown,
    }
}

/// Reads copied/cut files from the system Wayland/X11 clipboard (`x-special/gnome-copied-files`
/// first, then `text/uri-list`). Returns `None` if unavailable or empty.
pub fn read_system_file_clipboard() -> Option<FileClipboard> {
    if let Ok(types_out) = Command::new("wl-paste")
        .arg("--list-types")
        .stderr(Stdio::null())
        .output()
    {
        if types_out.status.success() {
            let types = String::from_utf8_lossy(&types_out.stdout);
            if types
                .lines()
                .any(|t| t.trim() == "x-special/gnome-copied-files")
            {
                if let Ok(out) = Command::new("wl-paste")
                    .args(["--no-newline", "--type", "x-special/gnome-copied-files"])
                    .stderr(Stdio::null())
                    .output()
                {
                    if out.status.success() {
                        if let Some(fc) =
                            parse_gnome_copied_files(&String::from_utf8_lossy(&out.stdout))
                        {
                            return Some(fc);
                        }
                    }
                }
            }
            if types.lines().any(|t| t.trim() == "text/uri-list") {
                if let Ok(out) = Command::new("wl-paste")
                    .args(["--no-newline", "--type", "text/uri-list"])
                    .stderr(Stdio::null())
                    .output()
                {
                    if out.status.success() {
                        let paths = parse_uri_list(&String::from_utf8_lossy(&out.stdout));
                        if !paths.is_empty() {
                            return Some(FileClipboard { paths, cut: false });
                        }
                    }
                }
            }
        }
    }
    for (mime, is_gnome) in [
        ("x-special/gnome-copied-files", true),
        ("text/uri-list", false),
    ] {
        if let Ok(out) = Command::new("xclip")
            .args(["-o", "-selection", "clipboard", "-t", mime])
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                if is_gnome {
                    if let Some(fc) = parse_gnome_copied_files(&s) {
                        return Some(fc);
                    }
                } else {
                    let paths = parse_uri_list(&s);
                    if !paths.is_empty() {
                        return Some(FileClipboard { paths, cut: false });
                    }
                }
            }
        }
    }
    None
}

/// Copies plain text (such as a file path) to the system clipboard.
pub fn write_system_text(text: &str) {
    let text = text.to_string();
    std::thread::spawn(move || {
        for (bin, args) in [
            ("wl-copy", &[][..]),
            ("xclip", &["-selection", "clipboard"][..]),
        ] {
            if let Ok(mut child) = Command::new(bin)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                let _ = child.wait();
                return;
            }
        }
    });
}

// ---------- Cross-window Drag & Drop handoff (`text/uri-list`) ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragAction {
    Auto,
    Copy,
    Move,
    Link,
}

impl DragAction {
    pub fn as_str(self) -> &'static str {
        match self {
            DragAction::Auto => "auto",
            DragAction::Copy => "copy",
            DragAction::Move => "move",
            DragAction::Link => "link",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "copy" => DragAction::Copy,
            "move" => DragAction::Move,
            "link" => DragAction::Link,
            _ => DragAction::Auto,
        }
    }
}

pub fn drag_handoff_path() -> PathBuf {
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        if !rt.trim().is_empty() {
            return PathBuf::from(rt).join("favor-files-drag.uri");
        }
    }
    std::env::temp_dir().join("favor-files-drag.uri")
}

/// Publishes an active drag payload to an explicit file path (for tests or custom runtimes).
pub fn publish_drag_handoff_to(path: &Path, pid: u32, paths: &[PathBuf], action: DragAction) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut payload = format!("# favor-drag pid={pid} ts={ts} action={}\n", action.as_str());
    payload.push_str(&encode_uri_list(paths));
    let _ = fs::write(path, payload);
}

/// Publishes an active drag payload so another `favor-files` window or desktop layer can receive it.
pub fn publish_drag_handoff(paths: &[PathBuf], action: DragAction) {
    publish_drag_handoff_to(&drag_handoff_path(), std::process::id(), paths, action);
}

pub fn clear_drag_handoff() {
    let _ = fs::remove_file(drag_handoff_path());
}

fn read_drag_handoff_inner(
    path: &Path,
    ignore_pid: Option<u32>,
    consume: bool,
) -> Option<(Vec<PathBuf>, DragAction)> {
    let content = fs::read_to_string(path).ok()?;
    let header = content.lines().next()?;
    let rest = header.strip_prefix("# favor-drag ")?;
    let mut pid = 0u32;
    let mut ts = 0u64;
    let mut action = DragAction::Auto;
    for tok in rest.split_whitespace() {
        if let Some(v) = tok.strip_prefix("pid=") {
            pid = v.parse().unwrap_or(0);
        } else if let Some(v) = tok.strip_prefix("ts=") {
            ts = v.parse().unwrap_or(0);
        } else if let Some(v) = tok.strip_prefix("action=") {
            action = DragAction::parse(v);
        }
    }
    if ignore_pid == Some(pid) {
        return None;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if now.saturating_sub(ts) > 15 {
        let _ = fs::remove_file(path);
        return None;
    }
    let paths = parse_uri_list(&content);
    if consume {
        let _ = fs::remove_file(path);
    }
    if paths.is_empty() {
        None
    } else {
        Some((paths, action))
    }
}

/// Non-consuming check for an active external drag payload published by another process.
pub fn peek_external_drag_handoff() -> Option<(Vec<PathBuf>, DragAction)> {
    read_drag_handoff_inner(&drag_handoff_path(), Some(std::process::id()), false)
}

/// Consumes an active external drag payload from an explicit file path (excluding `self_pid`).
pub fn take_drag_handoff_from(path: &Path, self_pid: u32) -> Option<(Vec<PathBuf>, DragAction)> {
    read_drag_handoff_inner(path, Some(self_pid), true)
}

/// Consumes an active external drag payload published within the last 15 seconds by another window.
pub fn take_external_drag_handoff() -> Option<(Vec<PathBuf>, DragAction)> {
    take_drag_handoff_from(&drag_handoff_path(), std::process::id())
}

// ---------- What Files itself gave out ----------

/// Two ways files leave a window of Files and come back to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Given {
    Clipboard,
    Drag,
}

/// Root's record is where only root writes: any program can offer the clipboard and drags that
/// look like those of Files, so what comes back is compared with it.
fn given_path(way: Given) -> PathBuf {
    let name = match way {
        Given::Clipboard => "favor-files-clipboard.given",
        Given::Drag => "favor-files-drag.given",
    };
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        Path::new("/run").join(name)
    } else {
        drag_handoff_path().with_file_name(name)
    }
}

/// A window of Files gives `paths` out: the person chose them there.
pub fn remember_given(way: Given, paths: &[PathBuf]) {
    remember_given_in(&given_path(way), paths);
}

fn remember_given_in(file: &Path, paths: &[PathBuf]) {
    use std::os::unix::fs::OpenOptionsExt;
    // Always a new file: never what someone may have put in its place.
    let _ = fs::remove_file(file);
    if let Ok(mut f) = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(file) {
        let _ = f.write_all(encode_uri_list(paths).as_bytes());
    }
}

/// Whether every one of `paths` was last given out by a window of Files. The others were named by
/// another program: they are handled with the rights of the person only.
pub fn was_given(way: Given, paths: &[PathBuf]) -> bool {
    was_given_in(&given_path(way), paths)
}

fn was_given_in(file: &Path, paths: &[PathBuf]) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    let kept = fs::symlink_metadata(file).is_ok_and(|m| m.is_file() && m.uid() == me && m.mode() & 0o077 == 0);
    if !kept || paths.is_empty() {
        return false;
    }
    let given: std::collections::HashSet<PathBuf> = parse_uri_list(&fs::read_to_string(file).unwrap_or_default()).into_iter().collect();
    paths.iter().all(|p| given.contains(p))
}

/// Resolves the effective transfer action given user modifiers and source/destination paths.
pub fn resolve_drag_action(
    requested: DragAction,
    sources: &[PathBuf],
    dest_dir: &Path,
) -> DragAction {
    match requested {
        DragAction::Copy | DragAction::Move | DragAction::Link => requested,
        DragAction::Auto => {
            if let Some(first) = sources.first() {
                if crate::fsops::same_filesystem(first, dest_dir) {
                    DragAction::Move
                } else {
                    DragAction::Copy
                }
            } else {
                DragAction::Copy
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_that_are_gone_are_nothing_to_paste() {
        let dir = std::env::temp_dir().join(format!("favor-clip-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let there = dir.join("a.txt");
        fs::write(&there, b"a").unwrap();
        let files = |paths: Vec<PathBuf>| SystemClipboard::Files(FileClipboard { paths, cut: true }).has_files();
        assert_eq!(files(vec![dir.join("gone"), there.clone()]), Some(true));
        assert_eq!(files(vec![dir.join("gone")]), Some(false));
        assert_eq!(SystemClipboard::Other.has_files(), Some(false));
        assert_eq!(SystemClipboard::Unknown.has_files(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    /// On a desktop with files on the clipboard: another program sees them.
    #[test]
    #[ignore]
    fn sees_the_files_another_window_copied() {
        let clip = read_system_clipboard();
        assert_eq!(clip.has_files(), Some(true));
    }

    #[test]
    fn gnome_copied_files_and_uri_list_roundtrip() {
        let paths = vec![
            PathBuf::from("/home/alex/Documents/Отчёт 2026.pdf"),
            PathBuf::from("/home/alex/Pictures/a & b.png"),
        ];
        let gnome = encode_gnome_copied_files(&paths, true);
        assert!(gnome.starts_with("cut\nfile:///home/alex/"));
        let parsed = parse_gnome_copied_files(&gnome).unwrap();
        assert!(parsed.cut);
        assert_eq!(parsed.paths, paths);

        let uri = encode_uri_list(&paths);
        assert!(uri.contains("\r\n"));
        let parsed_uri = parse_uri_list(&format!("# comment\r\n{uri}"));
        assert_eq!(parsed_uri, paths);
    }

    #[test]
    fn only_what_files_gave_out_is_known_as_such() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("favor-fileops-given-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("given");
        let p = |s: &str| PathBuf::from(s);
        assert!(!was_given_in(&f, &[p("/a")]));
        // A link put in its place is not written through.
        fs::write(dir.join("other"), "kept").unwrap();
        std::os::unix::fs::symlink(dir.join("other"), &f).unwrap();
        remember_given_in(&f, &[p("/a b"), p("/ї%20.txt")]);
        assert_eq!(fs::read_to_string(dir.join("other")).unwrap(), "kept");
        assert!(was_given_in(&f, &[p("/ї%20.txt"), p("/a b")]) && was_given_in(&f, &[p("/a b")]));
        assert!(!was_given_in(&f, &[p("/a b"), p("/etc/shadow")]) && !was_given_in(&f, &[]));
        // One that others could write says nothing.
        fs::set_permissions(&f, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(!was_given_in(&f, &[p("/a b")]));
        remember_given_in(&f, &[p("/c")]);
        assert!(!was_given_in(&f, &[p("/a b")]) && was_given_in(&f, &[p("/c")]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn drag_handoff_between_processes_roundtrip() {
        let dir = std::env::temp_dir().join(format!("favor-fileops-drag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("drag.uri");
        let paths = vec![PathBuf::from("/tmp/example file.txt")];
        publish_drag_handoff_to(&f, 1111, &paths, DragAction::Copy);
        assert!(take_drag_handoff_from(&f, 1111).is_none());
        let got = take_drag_handoff_from(&f, 2222).expect("consumed by other pid");
        assert_eq!(got, (paths, DragAction::Copy));
        assert!(take_drag_handoff_from(&f, 2222).is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
