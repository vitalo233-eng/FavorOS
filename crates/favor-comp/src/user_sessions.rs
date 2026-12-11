//! Fast user switching: every person signed in at the computer keeps their own compositor on
//! their own virtual terminal; switching people switches terminals (seatd hands the screen and
//! input over), so nobody's programs are closed.
//!
//! Running desktops are listed in `/run/favor-sessions/<login>`:
//! `pid vt runtime_dir bridge_port bridge_token` (port/token: their loopback RFB bridge, for
//! remote sign-in into a local desktop; `-` for the first desktop, which uses the shared one).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use tracing::{info, warn};

pub const REG_DIR: &str = "/run/favor-sessions";
/// Terminals for people who sign in after the first one.
const EXTRA_VTS: std::ops::RangeInclusive<u32> = 2..=6;

#[derive(Debug, Clone)]
pub struct Entry {
    pub login: String,
    pub pid: i32,
    pub vt: u32,
    pub runtime: PathBuf,
    pub port: Option<u16>,
    pub token: Option<String>,
}

fn alive(pid: i32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "favor-comp")
}

fn safe(login: &str) -> String {
    login.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

/// A running local desktop of `login`.
pub fn find(login: &str) -> Option<Entry> {
    let raw = fs::read_to_string(Path::new(REG_DIR).join(safe(login))).ok()?;
    let f: Vec<&str> = raw.split_whitespace().collect();
    let e = Entry {
        login: login.to_string(),
        pid: f.first()?.parse().ok()?,
        vt: f.get(1)?.parse().ok()?,
        runtime: PathBuf::from(f.get(2)?),
        port: f.get(3).and_then(|p| p.parse().ok()),
        token: f.get(4).filter(|t| **t != "-").map(|t| t.to_string()),
    };
    alive(e.pid).then_some(e)
}

fn all() -> Vec<Entry> {
    let Ok(rd) = fs::read_dir(REG_DIR) else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| e.file_name().to_str().and_then(find))
        .collect()
}

/// The terminal shown right now.
pub fn active_vt() -> Option<u32> {
    fs::read_to_string("/sys/class/tty/tty0/active")
        .ok()?
        .trim()
        .strip_prefix("tty")?
        .parse()
        .ok()
}

/// Lists this desktop (the compositor on a real screen) under its person.
pub fn register_self() {
    if std::env::var_os("FAVOR_REMOTE_GREETER").is_some() {
        return;
    }
    if !ON_SCREEN.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // On the first sign-in screen nobody is signed in here yet: listed once they are.
    if crate::state::STARTUP_LOCK.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Some((login, ..)) = favor_config::session_account() else { return };
    let Some(vt) = std::env::var("FAVOR_SESSION_VT").ok().and_then(|v| v.parse().ok()).or_else(active_vt) else {
        return;
    };
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into());
    let port = std::env::var("FAVOR_REMOTE_BRIDGE_PORT").unwrap_or_else(|_| "-".into());
    let token = std::env::var("FAVOR_REMOTE_BRIDGE_TOKEN").unwrap_or_else(|_| "-".into());
    let _ = fs::create_dir_all(REG_DIR);
    let _ = fs::set_permissions(REG_DIR, fs::Permissions::from_mode(0o700));
    clear_free();
    let path = Path::new(REG_DIR).join(safe(&login));
    let tmp = path.with_extension("tmp");
    let body = format!("{} {vt} {runtime} {port} {token}\n", std::process::id());
    if fs::write(&tmp, body).and_then(|_| fs::rename(&tmp, &path)).is_ok() {
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        info!(%login, vt, "Registered the desktop for fast user switching");
    }
}

/// Shows terminal `vt` (seatd moves the screen and input to the desktop running there).
pub fn activate_vt(vt: u32) {
    const VT_ACTIVATE: libc::c_ulong = 0x5606;
    const VT_WAITACTIVE: libc::c_ulong = 0x5607;
    let Ok(tty) = fs::OpenOptions::new().read(true).write(true).open("/dev/tty0") else {
        warn!(vt, "Cannot open /dev/tty0 to switch terminals");
        return;
    };
    use std::os::fd::AsRawFd;
    // SAFETY: plain VT ioctls with an integer argument on an open tty descriptor.
    unsafe {
        if libc::ioctl(tty.as_raw_fd(), VT_ACTIVATE as _, vt as libc::c_int) != 0 {
            warn!(vt, err = %std::io::Error::last_os_error(), "Terminal switch refused");
        } else {
            info!(vt, "Switched terminals");
        }
    }
    let fd = tty.as_raw_fd();
    // Wait in the background: the switch completes once seatd has released this desktop.
    std::thread::spawn(move || {
        // SAFETY: as above; `tty` is kept open by moving it into the thread.
        unsafe {
            libc::ioctl(fd, VT_WAITACTIVE as _, vt as libc::c_int);
        }
        drop(tty);
    });
}

/// Opens `entry`'s lock screen (its person was checked on ours).
pub fn unlock(entry: &Entry) {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    if let Ok(mut s) = UnixStream::connect(entry.runtime.join("favor-comp.sock")) {
        // No waiting for the reply: the terminal switch follows right away.
        let _ = s.write_all(b"unlock\n");
        let _ = s.shutdown(std::net::Shutdown::Write);
    }
}

/// Moves the screen to `login`'s desktop, starting it on a free terminal when they have none.
/// `own_vt`: this desktop's terminal (the new one returns there when it ends).
pub fn switch_to(login: &str, own_vt: Option<u32>) -> bool {
    if let Some(e) = find(login).or_else(|| find_free(login)) {
        unlock(&e);
        activate_vt(e.vt);
        return true;
    }
    let used: Vec<u32> = all().iter().map(|e| e.vt).collect();
    let Some(vt) = EXTRA_VTS.clone().find(|v| !used.contains(v) && Some(*v) != own_vt) else {
        warn!("No free terminal for another desktop");
        return false;
    };
    let runtime = PathBuf::from(format!("/run/favor-session-{}", safe(login)));
    let _ = fs::remove_dir_all(&runtime);
    let _ = fs::create_dir_all(&runtime);
    let _ = fs::set_permissions(&runtime, fs::Permissions::from_mode(0o711));
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(0);
    let token = favor_remote::new_token();
    let mut cmd = Command::new("/usr/bin/favor-comp");
    cmd.env("FAVOR_SESSION_USER", login)
        .env("FAVOR_SESSION_VT", vt.to_string())
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("FAVOR_REMOTE_BRIDGE_PORT", port.to_string())
        .env("FAVOR_REMOTE_BRIDGE_TOKEN", &token)
        .env("FAVOR_COMP_LOG_FILE", format!("/var/log/favor-comp-{}.log", safe(login)))
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(back) = own_vt {
        cmd.env("FAVOR_RETURN_VT", back.to_string());
    }
    // SAFETY: setsid only, between fork and exec: the desktop outlives this one's process group.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    // Started once this desktop has handed the screen over (seatd gives the new one the
    // terminal shown when it opens the seat; earlier it would still be ours and refuse).
    *PENDING.lock().unwrap() = Some((cmd, login.to_string(), vt, own_vt));
    activate_vt(vt);
    true
}

type Pending = (Command, String, u32, Option<u32>);
static PENDING: std::sync::Mutex<Option<Pending>> = std::sync::Mutex::new(None);

/// This desktop was just paused (terminal switched away): start the desktop waiting for it.
pub fn on_paused() {
    let Some((mut cmd, login, vt, own_vt)) = PENDING.lock().unwrap().take() else { return };
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        match cmd.spawn() {
            Ok(mut child) => {
                info!(%login, vt, pid = child.id(), "Started another person's desktop");
                // Polled: this process may ignore SIGCHLD, and then `wait` only returns once
                // every child is gone.
                let pid = child.id();
                while fs::read_to_string(format!("/proc/{pid}/stat"))
                    .is_ok_and(|st| !st.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'))
                {
                    if let Ok(Some(_)) = child.try_wait() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                let _ = child.try_wait();
                // Signed out (or crashed): back to a desktop that is still there. seatd may
                // still be letting go of the closed desktop, so a request can get lost: retry.
                if let Some(back) = own_vt {
                    // Back on that desktop, its lock screen lists everyone (not a sign-in).
                    SHOW_LIST.store(true, std::sync::atomic::Ordering::Relaxed);
                    for _ in 0..20 {
                        if active_vt() != Some(vt) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                        activate_vt(back);
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            }
            Err(err) => warn!(%login, %err, "Could not start the desktop"),
        }
    });
}

/// Black over the screen around a switch of people (`0` none … `1` black); hides the moment the
/// terminal changes hands. Stored as `f32` bits.
static SWITCH_FADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn switch_fade() -> f32 {
    f32::from_bits(SWITCH_FADE.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn set_switch_fade(v: f32) {
    SWITCH_FADE.store(v.clamp(0.0, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// Set when someone signs out of their desktop and the screen comes back here: show everyone.
pub static SHOW_LIST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This compositor drives a real screen (udev backend): only those are listed.
pub static ON_SCREEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Signed out of a desktop started by a user switch: end once the screen has been handed back.
pub static EXIT_ON_PAUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This desktop's person signed out: no longer listed as signed in.
pub fn unregister_self() {
    if let Some((login, ..)) = favor_config::session_account() {
        let path = Path::new(REG_DIR).join(safe(&login));
        if fs::read_to_string(&path).is_ok_and(|r| r.split_whitespace().next() == Some(&std::process::id().to_string())) {
            let _ = fs::remove_file(path);
        }
    }
}

const FREE: &str = ".free";

/// A desktop on a real screen showing its sign-in list (nobody signed in): it belongs to the
/// computer's default person, so signing them in elsewhere brings them here instead.
pub fn register_free() {
    if !ON_SCREEN.load(std::sync::atomic::Ordering::Relaxed) || std::env::var_os("FAVOR_SESSION_USER").is_some() {
        return;
    }
    let Some((login, ..)) = favor_config::session_account() else { return };
    let Some(vt) = active_vt() else { return };
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into());
    let _ = fs::create_dir_all(REG_DIR);
    let _ = fs::set_permissions(REG_DIR, fs::Permissions::from_mode(0o700));
    let _ = fs::write(Path::new(REG_DIR).join(FREE), format!("{} {vt} {runtime} {login}\n", std::process::id()));
}

fn clear_free() {
    let path = Path::new(REG_DIR).join(FREE);
    if fs::read_to_string(&path).is_ok_and(|r| r.split_whitespace().next() == Some(&std::process::id().to_string())) {
        let _ = fs::remove_file(path);
    }
}

fn find_free(login: &str) -> Option<Entry> {
    let raw = fs::read_to_string(Path::new(REG_DIR).join(FREE)).ok()?;
    let f: Vec<&str> = raw.split_whitespace().collect();
    let pid: i32 = f.first()?.parse().ok()?;
    if f.get(3) != Some(&login) || pid == std::process::id() as i32 || !alive(pid) {
        return None;
    }
    Some(Entry {
        login: login.to_string(),
        pid,
        vt: f.get(1)?.parse().ok()?,
        runtime: PathBuf::from(f.get(2)?),
        port: None,
        token: None,
    })
}

/// `login`'s desktop when it is another one than this.
pub fn find_other(login: &str) -> Option<Entry> {
    find(login).filter(|e| e.pid != std::process::id() as i32)
}

/// Left by a desktop whose person signed out: the one shown next lists everyone.
pub const SHOW_LIST_FILE: &str = "/run/favor-sessions/.show-list";
