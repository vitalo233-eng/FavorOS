//! Session autostart loader for `~/.config/autostart/*.desktop` and Windows Startup folder
//! (`C:\Users\<user>\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup`).

use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use tracing::{debug, info, warn};

/// One resolved autostart command ready to be spawned in the Wayland session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartEntry {
    pub source: PathBuf,
    pub argv: Vec<String>,
    pub work_dir: Option<PathBuf>,
}

/// Resolves `C:\Users\<user_name>\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup`
/// under `favor_root`.
pub fn windows_startup_dir(favor_root: &Path, user_name: &str) -> PathBuf {
    let trimmed = user_name.trim();
    let user = if trimmed.is_empty() { "User" } else { trimmed };
    favor_root
        .join("drive_c")
        .join("Users")
        .join(user)
        .join("AppData")
        .join("Roaming")
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup")
}

/// Resolves `$XDG_CONFIG_HOME/autostart` or `$HOME/.config/autostart`.
pub fn xdg_autostart_dir() -> Option<PathBuf> {
    if let Ok(cfg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = cfg.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("autostart"));
        }
    }
    let home = std::env::var("HOME").ok()?;
    let trimmed = home.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed).join(".config").join("autostart"))
}

/// Collects all autostart entries from both the Windows Startup folder and XDG autostart dir.
pub fn collect_all(favor_root: &Path, user_name: &str) -> Vec<AutostartEntry> {
    let mut entries = collect_windows_startup(&windows_startup_dir(favor_root, user_name));
    if let Some(xdg_dir) = xdg_autostart_dir() {
        entries.extend(collect_xdg_autostart(&xdg_dir));
    }
    entries
}

/// Scans `dir` for `~/.config/autostart/*.desktop` entries.
pub fn collect_xdg_autostart(dir: &Path) -> Vec<AutostartEntry> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("desktop"))
        })
        .collect();
    files.sort();

    let mut out = Vec::new();
    for path in files {
        match fs::read_to_string(&path) {
            Ok(text) => {
                if let Some(entry) = parse_autostart_desktop(&path, &text) {
                    out.push(entry);
                }
            }
            Err(err) => {
                warn!(path = %path.display(), %err, "Failed to read autostart .desktop file");
            }
        }
    }
    out
}

/// Scans a Windows Startup directory (`Startup/`) for `.exe`, `.bat`, `.cmd`, `.lnk`, `.msi`,
/// `.desktop`, `.sh`, or Unix-executable files.
pub fn collect_windows_startup(dir: &Path) -> Vec<AutostartEntry> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    files.sort();

    let mut out = Vec::new();
    for path in files {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let path_str = path.to_string_lossy().into_owned();

        match ext.as_str() {
            "desktop" => {
                if let Ok(text) = fs::read_to_string(&path) {
                    if let Some(entry) = parse_autostart_desktop(&path, &text) {
                        out.push(entry);
                    }
                }
            }
            "exe" | "msi" | "bat" | "cmd" | "lnk" => {
                out.push(AutostartEntry {
                    source: path,
                    // Not a person at the screen: no question about a downloaded file.
                    argv: ["favor-win", "run", "--autostart", &path_str].map(String::from).to_vec(),
                    work_dir: Some(dir.to_path_buf()),
                });
            }
            "sh" => {
                let is_exec = meta.permissions().mode() & 0o111 != 0;
                let argv = if is_exec {
                    vec![path_str]
                } else {
                    vec!["/bin/sh".to_string(), path_str]
                };
                out.push(AutostartEntry {
                    source: path,
                    argv,
                    work_dir: Some(dir.to_path_buf()),
                });
            }
            _ => {
                if meta.permissions().mode() & 0o111 != 0 {
                    out.push(AutostartEntry {
                        source: path,
                        argv: vec![path_str],
                        work_dir: Some(dir.to_path_buf()),
                    });
                } else {
                    debug!(path = %path.display(), "Skipping non-executable Startup entry");
                }
            }
        }
    }
    out
}

/// Parses one XDG autostart `.desktop` file following the Desktop Application Autostart spec.
pub fn parse_autostart_desktop(path: &Path, text: &str) -> Option<AutostartEntry> {
    let mut map = HashMap::new();
    let mut in_entry = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_entry = l == "[Desktop Entry]";
            continue;
        }
        if !in_entry || l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            map.insert(k.trim().to_string(), unescape_desktop_value(v.trim()));
        }
    }

    if let Some(ty) = map.get("Type") {
        if ty != "Application" {
            return None;
        }
    }
    if map
        .get("Hidden")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return None;
    }
    for enabled_key in ["X-GNOME-Autostart-enabled", "X-FavorOS-Autostart-enabled"] {
        if map
            .get(enabled_key)
            .is_some_and(|v| v.eq_ignore_ascii_case("false"))
        {
            return None;
        }
    }

    if let Some(only) = map.get("OnlyShowIn") {
        let entries: Vec<&str> = only.split(';').filter(|s| !s.is_empty()).collect();
        if !entries.is_empty() && !entries.iter().any(|d| d.eq_ignore_ascii_case("favor")) {
            return None;
        }
    }
    if let Some(not_in) = map.get("NotShowIn") {
        if not_in.split(';').any(|d| d.eq_ignore_ascii_case("favor")) {
            return None;
        }
    }

    if let Some(try_exec) = map.get("TryExec").map(String::as_str).filter(|s| !s.is_empty()) {
        if !executable_exists(try_exec) {
            return None;
        }
    }

    let exec_raw = map.get("Exec")?;
    let mut argv = favor_shell::apps::parse_exec(exec_raw);
    if argv.is_empty() {
        return None;
    }
    let mut rest = argv.split_off(1);
    favor_config::text_cursor::add_flags(std::path::Path::new("/"), &argv[0], &mut rest);
    argv.append(&mut rest);

    if map
        .get("Terminal")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        let mut wrapped = vec!["favor-terminal".to_string(), "-e".to_string()];
        wrapped.extend(argv);
        argv = wrapped;
    }

    let work_dir = map
        .get("Path")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir());

    Some(AutostartEntry {
        source: path.to_path_buf(),
        argv,
        work_dir,
    })
}

/// Spawns every resolved autostart entry with session Wayland environment variables.
pub fn spawn_entries(entries: &[AutostartEntry], socket_name: &str) -> Vec<Child> {
    let mut children = Vec::new();
    for entry in entries {
        if favor_fileops::trust_apps::skips(&entry.argv) {
            info!(source = %entry.source.display(), "Autostart entry is blocked in Favor Trust");
            continue;
        }
        // Programs started with the session run as the person, like those from the dock.
        let argv = favor_fileops::apps::as_user_argv(&entry.argv);
        let Some((program, args)) = argv.split_first() else {
            continue;
        };
        let mut cmd = Command::new(program);
        cmd.args(args)
            .env("WAYLAND_DISPLAY", socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "favor")
            .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
            .stdin(Stdio::null());
        if let Some(dir) = &entry.work_dir {
            cmd.current_dir(dir);
        }
        match cmd.spawn() {
            Ok(child) => {
                info!(
                    source = %entry.source.display(),
                    program = %program,
                    pid = child.id(),
                    "Launched autostart entry"
                );
                children.push(child);
            }
            Err(err) => {
                warn!(
                    source = %entry.source.display(),
                    program = %program,
                    %err,
                    "Failed to spawn autostart entry"
                );
            }
        }
    }
    children
}

fn unescape_desktop_value(v: &str) -> String {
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

fn executable_exists(name: &str) -> bool {
    let p = Path::new(name);
    if p.is_absolute() || name.contains('/') {
        return fs::metadata(p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false);
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if fs::metadata(&cand)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static AUTO_TEST_ID: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = AUTO_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "favor-comp-autostart-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn resolves_windows_startup_path() {
        let root = Path::new("/var/lib/favoros");
        assert_eq!(
            windows_startup_dir(root, "Alex"),
            PathBuf::from(
                "/var/lib/favoros/drive_c/Users/Alex/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup"
            )
        );
        assert_eq!(
            windows_startup_dir(root, "  "),
            PathBuf::from(
                "/var/lib/favoros/drive_c/Users/User/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup"
            )
        );
    }

    #[test]
    fn parses_xdg_autostart_desktop_rules() {
        let dir = temp_dir("xdg");
        let work = dir.join("work");
        fs::create_dir_all(&work).expect("create work dir");

        let ok_entry = format!(
            "[Desktop Entry]\nType=Application\nName=Demo\nExec=/usr/bin/demo --flag %U\nPath={}\nOnlyShowIn=favor;GNOME;\n",
            work.display()
        );
        let parsed = parse_autostart_desktop(&dir.join("ok.desktop"), &ok_entry).expect("valid");
        assert_eq!(parsed.argv, vec!["/usr/bin/demo", "--flag"]);
        assert_eq!(parsed.work_dir, Some(work));

        // Hidden or disabled entries are skipped.
        assert!(parse_autostart_desktop(
            &dir.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nExec=foo\nHidden=true\n"
        )
        .is_none());
        assert!(parse_autostart_desktop(
            &dir.join("disabled.desktop"),
            "[Desktop Entry]\nType=Application\nExec=foo\nX-GNOME-Autostart-enabled=false\n"
        )
        .is_none());
        assert!(parse_autostart_desktop(
            &dir.join("otherde.desktop"),
            "[Desktop Entry]\nType=Application\nExec=foo\nOnlyShowIn=KDE;\n"
        )
        .is_none());
        assert!(parse_autostart_desktop(
            &dir.join("notwili.desktop"),
            "[Desktop Entry]\nType=Application\nExec=foo\nNotShowIn=favor;\n"
        )
        .is_none());
        assert!(parse_autostart_desktop(
            &dir.join("missingtry.desktop"),
            "[Desktop Entry]\nType=Application\nTryExec=/nonexistent/bin/nope\nExec=foo\n"
        )
        .is_none());

        // Terminal=true opens in the Terminal.
        let term = parse_autostart_desktop(
            &dir.join("term.desktop"),
            "[Desktop Entry]\nType=Application\nExec=htop\nTerminal=true\n",
        )
        .expect("terminal entry");
        assert_eq!(term.argv, vec!["favor-terminal", "-e", "htop"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_windows_startup_folder_correctly() {
        let dir = temp_dir("winstartup");
        fs::write(dir.join("desktop.ini"), "[.ShellClassInfo]\n").expect("write desktop.ini");
        fs::write(dir.join(".hidden.exe"), b"MZ").expect("write hidden");
        fs::write(dir.join("readme.txt"), b"ignored").expect("write txt");
        fs::write(dir.join("app.exe"), b"MZ").expect("write exe");
        fs::write(dir.join("boot.sh"), b"#!/bin/sh\necho hi\n").expect("write sh");
        fs::write(
            dir.join("tool.desktop"),
            "[Desktop Entry]\nType=Application\nExec=favor-calc\n",
        )
        .expect("write desktop");

        let exec_bin = dir.join("custom-agent");
        fs::write(&exec_bin, b"#!/bin/sh\n").expect("write bin");
        fs::set_permissions(&exec_bin, fs::Permissions::from_mode(0o755)).expect("chmod");

        let entries = collect_windows_startup(&dir);
        assert_eq!(entries.len(), 4);
        assert_eq!(
            entries[0].argv,
            vec!["favor-win", "run", "--autostart", &dir.join("app.exe").to_string_lossy()]
        );
        assert_eq!(
            entries[1].argv,
            vec!["/bin/sh", &dir.join("boot.sh").to_string_lossy()]
        );
        assert_eq!(entries[2].argv, vec![exec_bin.to_string_lossy().as_ref()]);
        assert_eq!(entries[3].argv, vec!["favor-calc"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
