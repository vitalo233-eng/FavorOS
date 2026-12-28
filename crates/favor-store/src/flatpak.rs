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

/// `flatpak` as the desktop user: the installation (on C:\) belongs to that account and
/// flatpak refuses to touch a user installation as root.
pub fn command() -> Command {
    // SAFETY: getuid is always safe.
    let as_user = unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists();
    let mut cmd = if as_user {
        let mut c = Command::new("/usr/bin/favor-box");
        c.args(["as-user", "--", "flatpak"]);
        c
    } else {
        Command::new("flatpak")
    };
    cmd.env("FLATPAK_USER_DIR", installation_dir());
    if Path::new("/etc/ssl/certs/ca-certificates.crt").exists() {
        cmd.env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt");
    }
    if Path::new(favor_config::arch::GIO_MODULES).exists() {
        cmd.env("GIO_EXTRA_MODULES", favor_config::arch::GIO_MODULES);
    }
    // Machine-readable, English output for parsing.
    cmd.env("LC_ALL", "C").env("LANG", "C");
    cmd
}

/// The programs were moved to a disk that is not connected.
fn disk_away() -> Option<String> {
    let (_, disk) = favor_config::away::link(&installation_dir())?;
    Some(favor_config::tr!("Подключите диск «{}»", "Connect the disk “{}”", "Під'єднайте диск «{}»", disk))
}

fn run(args: &[&str]) -> Result<String, String> {
    if let Some(e) = disk_away() {
        return Err(e);
    }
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
    let repo = favor_config::flathub::REPO_FILES
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .unwrap_or("https://dl.flathub.org/repo/flathub.flatpakrepo");
    run(&["--user", "remote-add", "--if-not-exists", "flathub", repo])?;
    // Registered while the clock was wrong: without the key nothing it says is believed.
    if let Err(e) = favor_config::flathub::restore_key(&installation_dir(), command()) {
        eprintln!("[favor-store] Flathub key: {e}");
    }
    Ok(())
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
    if let Some(e) = disk_away() {
        return report(Progress::Failed(e));
    }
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

/// Puts a program in, or updates the one that is there: without `--or-update` Flatpak skips an
/// installed program and calls that a success, so "Update" on its page did nothing.
fn install_args(id: &str) -> [&str; 7] {
    ["--user", "install", "--or-update", "-y", "--noninteractive", "flathub", id]
}

pub fn install(id: &str, mut report: impl FnMut(Progress)) {
    if let Err(e) = ensure_flathub() {
        return report(Progress::Failed(e));
    }
    transaction(&install_args(id), report);
    sync_menu();
}

/// The same program may be in a container as well: one entry of it stays in the menu.
fn sync_menu() {
    let _ = Command::new("favor-box").arg("sync-menu").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

pub fn uninstall(id: &str, report: impl FnMut(Progress)) {
    transaction(&["--user", "uninstall", "-y", "--noninteractive", id], report);
    sync_menu();
}

pub fn update_all(report: impl FnMut(Progress)) {
    transaction(&["--user", "update", "-y", "--noninteractive"], report);
}

/// Removes runtimes nothing uses any more.
pub fn cleanup() {
    let _ = run(&["--user", "uninstall", "--unused", "-y", "--noninteractive"]);
}

/// The command of a catalogue app that is already here another way, so that the store opens it
/// instead of offering a second copy: Firefox shipped with FavorOS, or the program's Linux
/// package in a container (Steam from its own .deb).
pub fn builtin(id: &str) -> Option<Vec<String>> {
    if id == "org.mozilla.firefox" && Path::new("/usr/bin/firefox").exists() && Path::new("/opt/firefox").is_dir() {
        return Some(vec!["firefox".to_string()]);
    }
    let stems = PACKAGED_AS.iter().find(|(app, _)| *app == id)?.1;
    let apps = favor_config::user_data_dir().join("applications");
    boxed_command(&apps, stems)
}

/// Desktop file names (without `.desktop`) of the Linux packages of catalogue apps.
const PACKAGED_AS: &[(&str, &[&str])] = &[
    ("com.valvesoftware.Steam", &["steam"]),
    ("com.visualstudio.code", &["code"]),
    ("com.discordapp.Discord", &["discord"]),
    ("com.spotify.Client", &["spotify"]),
    ("org.telegram.desktop", &["org.telegram.desktop", "telegram-desktop", "telegramdesktop"]),
    ("org.videolan.VLC", &["vlc", "org.videolan.vlc"]),
    ("org.gimp.GIMP", &["gimp", "org.gimp.gimp"]),
    ("org.blender.Blender", &["blender", "org.blender.blender"]),
    ("com.obsproject.Studio", &["com.obsproject.studio", "obs"]),
    ("org.libreoffice.LibreOffice", &["libreoffice-startcenter"]),
];

/// The Exec command of `favorbox-<box>-<stem>.desktop` (favor-box's menu entry of a package).
fn boxed_command(apps: &Path, stems: &[&str]) -> Option<Vec<String>> {
    let entry = std::fs::read_dir(apps).ok()?.flatten().map(|e| e.path()).find(|p| {
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else { return false };
        let Some(rest) = name.strip_prefix("favorbox-").and_then(|r| r.strip_suffix(".desktop")) else { return false };
        let rest = rest.to_ascii_lowercase();
        stems.iter().any(|s| rest.split_once('-').is_some_and(|(_, stem)| stem == *s))
    })?;
    let text = std::fs::read_to_string(entry).ok()?;
    let exec = text
        .lines()
        .skip_while(|l| l.trim() != "[Desktop Entry]")
        .find_map(|l| l.strip_prefix("Exec="))?;
    let argv: Vec<String> = exec
        .split_whitespace()
        .filter(|a| !(a.len() == 2 && a.starts_with('%')))
        .map(str::to_string)
        .collect();
    (!argv.is_empty()).then_some(argv)
}

pub fn launch(id: &str) -> Result<(), String> {
    // command() already runs as the desktop user; LC_ALL/LANG=C there is for parsing
    // flatpak's output, the app gets the session language.
    let mut c = command();
    c.env_remove("LC_ALL");
    match std::env::var("LANG") {
        Ok(l) => c.env("LANG", l),
        Err(_) => c.env_remove("LANG"),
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
    fn update_of_one_program_is_not_skipped_as_installed() {
        let a = install_args("org.example.App");
        assert!(a.contains(&"--or-update") && a.ends_with(&["flathub", "org.example.App"]));
    }

    #[test]
    fn steam_from_a_container_is_opened_not_offered() {
        let dir = std::env::temp_dir().join(format!("favor-store-boxed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("favorbox-ubuntu-steam.desktop"),
            "[Desktop Entry]\nName=Steam\nExec=favor-box run ubuntu --as-user -- /usr/bin/steam %U\n[Desktop Action Store]\nExec=x\n",
        )
        .unwrap();
        std::fs::write(dir.join("steam.desktop"), "[Desktop Entry]\nNoDisplay=true\n").unwrap();
        assert_eq!(
            boxed_command(&dir, &["steam"]).unwrap(),
            ["favor-box", "run", "ubuntu", "--as-user", "--", "/usr/bin/steam"]
        );
        assert_eq!(boxed_command(&dir, &["code"]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
