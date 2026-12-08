//! Flatpak CLI backend for the store. FavorOS keeps a per-user installation on the system
//! drive (`/var/lib/favoros/flatpak`, FLATPAK_USER_DIR) so no polkit/system helper is needed.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Space a first install may need (GNOME/KDE runtime + GL + locale ≈ 1–1.5 GB, deltas need
/// room for both copies).
pub const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub fn installation_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("FLATPAK_USER_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if Path::new("/etc/favor-release").exists() {
        return PathBuf::from("/var/lib/favoros/flatpak");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/root"));
    home.join(".local/share/flatpak")
}

pub fn command() -> Command {
    let mut cmd = Command::new("flatpak");
    cmd.env("FLATPAK_USER_DIR", installation_dir());
    if Path::new("/etc/ssl/certs/ca-certificates.crt").exists() {
        cmd.env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt");
    }
    if Path::new("/usr/lib/x86_64-linux-gnu/gio/modules").exists() {
        cmd.env("GIO_EXTRA_MODULES", "/usr/lib/x86_64-linux-gnu/gio/modules");
    }
    // Machine-readable, English output for parsing.
    cmd.env("LC_ALL", "C").env("LANG", "C");
    cmd
}

fn run(args: &[&str]) -> Result<String, String> {
    let out = command().args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { err })
    }
}

/// Free bytes on the filesystem holding `path` (or its closest existing parent).
pub fn free_bytes(path: &Path) -> Option<u64> {
    let mut p = path.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0).then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

/// Is the installation on a RAM disk (live system without an installed drive)?
pub fn on_tmpfs(path: &Path) -> bool {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut best: Option<(usize, String)> = None;
    for line in mounts.lines() {
        let mut it = line.split_whitespace();
        let (_, Some(mp), Some(fs)) = (it.next(), it.next(), it.next()) else { continue };
        if target.starts_with(mp) && best.as_ref().is_none_or(|(l, _)| mp.len() > *l) {
            best = Some((mp.len(), fs.to_string()));
        }
    }
    best.is_some_and(|(_, fs)| fs == "tmpfs" || fs == "ramfs")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub available: bool,
    pub flathub: bool,
    pub free: Option<u64>,
    pub ram_disk: bool,
}

pub fn status() -> Status {
    let available = command().arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    let flathub = available && run(&["--user", "remotes", "--columns=name"]).is_ok_and(|o| o.lines().any(|l| l.trim() == "flathub"));
    let dir = installation_dir();
    Status { available, flathub, free: free_bytes(&dir), ram_disk: on_tmpfs(&dir) }
}

/// Adds Flathub (bundled `.flatpakrepo` with the GPG key when present).
pub fn ensure_flathub() -> Result<(), String> {
    let repo = ["/etc/favoros/flathub.flatpakrepo", "/etc/favor/flathub.flatpakrepo"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .unwrap_or("https://dl.flathub.org/repo/flathub.flatpakrepo");
    run(&["--user", "remote-add", "--if-not-exists", "flathub", repo]).map(|_| ())
}

/// Downloads fresh AppStream data (catalogue + icons).
pub fn refresh_appstream() -> Result<(), String> {
    ensure_flathub()?;
    run(&["--user", "update", "--appstream", "flathub"]).map(|_| ())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    pub size: String,
}

pub fn parse_installed(raw: &str) -> Vec<Installed> {
    raw.lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').map(str::trim).collect();
            let id = *c.first()?;
            id.contains('.').then(|| Installed {
                id: id.to_string(),
                name: c.get(1).filter(|s| !s.is_empty()).unwrap_or(&id).to_string(),
                version: c.get(2).unwrap_or(&"").to_string(),
                size: c.get(3).unwrap_or(&"").to_string(),
            })
        })
        .collect()
}

pub fn installed() -> Vec<Installed> {
    run(&["--user", "list", "--app", "--columns=application,name,version,size"]).map(|o| parse_installed(&o)).unwrap_or_default()
}

/// Apps with pending updates.
pub fn updates() -> Vec<String> {
    run(&["--user", "remote-ls", "--updates", "--app", "--columns=application"])
        .map(|o| o.lines().map(str::trim).filter(|l| l.contains('.')).map(String::from).collect())
        .unwrap_or_default()
}

/// Progress of a transaction: `step` of `steps` operations, current ref.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    Step { step: u32, steps: u32, what: String },
    Done,
    Failed(String),
}

/// Parses one output line of `flatpak install/update -y --noninteractive`.
/// Lines look like `Installing 2/7… org.gnome.Platform` (newer) or
/// `Installing runtime/org.gnome.Platform/x86_64/47` (older); the plan lists
/// numbered refs (` 1. org.gnome.Platform ...`).
pub fn parse_progress(line: &str, planned: &mut u32, step: &mut u32) -> Option<Progress> {
    let l = line.trim();
    if let Some((num, _)) = l.split_once(". ") {
        if num.trim().parse::<u32>().is_ok() {
            *planned = (*planned).max(num.trim().parse().unwrap_or(0));
            return None;
        }
    }
    for verb in ["Installing", "Updating", "Uninstalling"] {
        if let Some(rest) = l.strip_prefix(verb) {
            let rest = rest.trim_start_matches(':').trim();
            // "2/7… ref" form
            if let Some((frac, what)) = rest.split_once(char::is_whitespace) {
                if let Some((a, b)) = frac.trim_end_matches('…').trim_end_matches("...").split_once('/') {
                    if let (Ok(a), Ok(b)) = (a.parse(), b.parse()) {
                        *step = a;
                        return Some(Progress::Step { step: a, steps: b, what: short_ref(what.trim()) });
                    }
                }
            }
            *step += 1;
            return Some(Progress::Step { step: *step, steps: (*planned).max(*step), what: short_ref(rest) });
        }
    }
    None
}

/// `runtime/org.gnome.Platform/x86_64/47` → `org.gnome.Platform`.
fn short_ref(r: &str) -> String {
    let r = r.trim_end_matches(['.', '…']);
    let parts: Vec<&str> = r.split('/').collect();
    if parts.len() >= 2 && (parts[0] == "app" || parts[0] == "runtime") {
        parts[1].to_string()
    } else {
        r.to_string()
    }
}

/// Runs install/uninstall/update, reporting progress through `report`.
pub fn transaction(args: &[&str], mut report: impl FnMut(Progress)) {
    let child = command()
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return report(Progress::Failed(e.to_string())),
    };
    let stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr {
            for l in BufReader::new(e).lines().map_while(Result::ok) {
                s.push_str(&l);
                s.push('\n');
            }
        }
        s
    });
    let (mut planned, mut step) = (0, 0);
    if let Some(out) = child.stdout.take() {
        // flatpak redraws progress with '\r'; split on both.
        let mut reader = BufReader::new(out);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let mut byte = [0u8; 1];
            let mut got = false;
            while let Ok(1) = std::io::Read::read(&mut reader, &mut byte) {
                got = true;
                if byte[0] == b'\n' || byte[0] == b'\r' {
                    break;
                }
                buf.push(byte[0]);
            }
            if !got {
                break;
            }
            if let Some(p) = parse_progress(&String::from_utf8_lossy(&buf), &mut planned, &mut step) {
                report(p);
            }
        }
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    let err = err_thread.join().unwrap_or_default();
    report(if ok { Progress::Done } else { Progress::Failed(clean_error(&err)) });
}

/// Keeps the meaningful part of a Flatpak error.
pub fn clean_error(stderr: &str) -> String {
    let line = stderr.lines().rev().find(|l| l.to_lowercase().contains("error")).or_else(|| stderr.lines().last()).unwrap_or("").trim();
    line.trim_start_matches("error:").trim_start_matches("Error:").trim().to_string()
}

pub fn install(id: &str, mut report: impl FnMut(Progress)) {
    if let Err(e) = ensure_flathub() {
        return report(Progress::Failed(e));
    }
    transaction(&["--user", "install", "-y", "--noninteractive", "flathub", id], report);
}

pub fn uninstall(id: &str, report: impl FnMut(Progress)) {
    transaction(&["--user", "uninstall", "-y", "--noninteractive", id], report);
}

pub fn update_all(report: impl FnMut(Progress)) {
    transaction(&["--user", "update", "-y", "--noninteractive"], report);
}

/// Removes runtimes nothing uses any more.
pub fn cleanup() {
    let _ = run(&["--user", "uninstall", "--unused", "-y", "--noninteractive"]);
}

pub fn launch(id: &str) -> Result<(), String> {
    // Apps run as the desktop user, not as root (the Store itself is a system program).
    // SAFETY: getuid is always safe.
    let mut c = if unsafe { libc::getuid() } == 0 && std::path::Path::new("/usr/bin/favor-box").exists() {
        let inner = command();
        let mut c = Command::new("/usr/bin/favor-box");
        c.arg("as-user").arg("--").arg(inner.get_program());
        c.args(inner.get_args());
        for (k, v) in inner.get_envs() {
            // LC_ALL/LANG=C is for parsing flatpak's own output, not for the app.
            if k == "LC_ALL" || k == "LANG" {
                continue;
            }
            match v {
                Some(v) => c.env(k, v),
                None => c.env_remove(k),
            };
        }
        c
    } else {
        let mut c = command();
        c.env_remove("LC_ALL");
        match std::env::var("LANG") {
            Ok(l) => c.env("LANG", l),
            Err(_) => c.env_remove("LANG"),
        };
        c
    };
    c.args(["run", id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_new_style() {
        let (mut p, mut s) = (0, 0);
        assert_eq!(parse_progress(" 1. org.gnome.Platform  51  i  flathub  < 400 MB", &mut p, &mut s), None);
        assert_eq!(p, 1);
        assert_eq!(
            parse_progress("Installing 2/7… org.gnome.Platform.Locale", &mut p, &mut s),
            Some(Progress::Step { step: 2, steps: 7, what: "org.gnome.Platform.Locale".into() })
        );
    }

    #[test]
    fn progress_old_style() {
        let (mut p, mut s) = (0, 0);
        for i in 1..=3 {
            parse_progress(&format!(" {i}. x"), &mut p, &mut s);
        }
        assert_eq!(
            parse_progress("Installing runtime/org.gnome.Platform/x86_64/51", &mut p, &mut s),
            Some(Progress::Step { step: 1, steps: 3, what: "org.gnome.Platform".into() })
        );
        assert_eq!(
            parse_progress("Installing app/org.gnome.Calculator/x86_64/stable", &mut p, &mut s),
            Some(Progress::Step { step: 2, steps: 3, what: "org.gnome.Calculator".into() })
        );
        assert_eq!(parse_progress("F: verbose junk", &mut p, &mut s), None);
    }

    #[test]
    fn installed_list() {
        let v = parse_installed("org.gnome.Calculator\tCalculator\t47.1\t5.1 MB\n\nbad\n");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].name, "Calculator");
    }

    #[test]
    fn errors_are_short() {
        let e = "F: x\nerror: Failed to install org.gnome.Platform: Delta requires 1.0 GB free space, but only 514.4 MB available\n";
        assert!(clean_error(e).starts_with("Failed to install"));
    }

    #[test]
    fn free_space_of_missing_dir_uses_parent() {
        assert!(free_bytes(Path::new("/tmp/definitely/not/here")).is_some());
    }
}
