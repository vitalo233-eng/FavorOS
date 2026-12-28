//! Privileged root daemon (`favor-droid daemon`) allowing unprivileged desktop apps
//! (Start menu, Files, `favor-pkg`, `favor-settings`) to start/stop/freeze Android containers,
//! install APKs, and manage overlays without `sudo` prompts (`59.3`, `59.7`, `59.8`).
//!
//! Security: authenticates every connecting client via kernel `SO_PEERCRED` (`uid`/`gid`),
//! strictly scoping all container operations to the connecting user's own `UserPaths`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use favor_config::i18n::pick;

use crate::config::UserPaths;

pub const DEFAULT_DAEMON_SOCK: &str = "/run/favor-droid/daemon.sock";

pub fn daemon_socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("FAVOR_ANDROID_DAEMON_SOCK") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from(DEFAULT_DAEMON_SOCK)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonRequest {
    pub args: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonEvent {
    Stdout { line: String },
    Stderr { line: String },
    Exit { code: i32 },
}

/// Commands the service runs for a user. Their state lies in folders only root may enter.
const ALLOWED: &[&str] = &[
    "start", "stop", "freeze", "thaw", "status", "install", "uninstall", "run", "open-uri", "list",
    "sync-desktop", "config", "app-config", "device", "touch", "adb", "android-id", "reset", "google-install",
];

/// Longest request: a command with one path or address.
const MAX_REQUEST: u64 = 64 * 1024;
/// Commands that may run at once, for all users and for one.
const MAX_CLIENTS: usize = 32;
const MAX_CLIENTS_PER_USER: usize = 12;

pub fn command_needs_root(cmd: &str) -> bool {
    ALLOWED.contains(&cmd)
}

/// These change what every user of the PC gets.
fn needs_admin(args: &[String]) -> bool {
    args.first().is_some_and(|a| a == "google-install")
}

/// Returns true if an unprivileged caller should forward `args` to the running root daemon.
pub fn try_forward_to_daemon(args: &[String]) -> Option<i32> {
    if unsafe { libc::geteuid() } == 0 {
        return None;
    }
    let sock_path = daemon_socket_path();
    if !sock_path.exists() {
        return None;
    }
    let mut stream = UnixStream::connect(&sock_path).ok()?;
    // The service runs elsewhere: files are named by their full path.
    let mut args = args.to_vec();
    if matches!(args.first().map(String::as_str), Some("install" | "run" | "open-uri")) {
        for a in args.iter_mut().skip(1).filter(|a| !a.starts_with('/') && Path::new(a).is_file()) {
            if let Ok(full) = std::path::absolute(&*a) {
                *a = full.to_string_lossy().into_owned();
            }
        }
    }
    // The right to come to the front, given by the menu or the program that asked for the start.
    if matches!(args.first().map(String::as_str), Some("run" | "open-uri")) {
        if let Some(t) = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty()) {
            args.extend(["--token".to_string(), t]);
        }
    }
    let req = DaemonRequest { args };
    let line = serde_json::to_string(&req).ok()?;
    writeln!(stream, "{line}").ok()?;
    stream.flush().ok()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);

    let reader = BufReader::new(stream);
    let mut exit_code = 1;
    for raw in reader.lines().map_while(Result::ok) {
        if let Ok(ev) = serde_json::from_str::<DaemonEvent>(&raw) {
            match ev {
                DaemonEvent::Stdout { line } => {
                    println!("{line}");
                    let _ = std::io::stdout().flush();
                }
                DaemonEvent::Stderr { line } => {
                    eprintln!("{line}");
                }
                DaemonEvent::Exit { code } => {
                    exit_code = code;
                }
            }
        }
    }
    Some(exit_code)
}

/// Runs the root `favor-droid daemon` socket server indefinitely.
pub fn run_daemon() -> Result<(), String> {
    let sock_path = daemon_socket_path();
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let _ = fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)
        .map_err(|e| format!("bind {}: {e}", sock_path.display()))?;
    if let Ok(c) = std::ffi::CString::new(sock_path.as_os_str().as_encoded_bytes()) {
        unsafe {
            libc::chmod(c.as_ptr(), 0o666);
        }
    }

    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let Some(uid) = peer_uid(&stream) else { continue };
        let Some(slot) = Slot::take(uid) else { continue };
        thread::spawn(move || {
            let _slot = slot;
            handle_client(stream, uid);
        });
    }
    Ok(())
}

/// Place of a running request.
struct Slot(u32);
static BUSY: Mutex<Vec<u32>> = Mutex::new(Vec::new());

impl Slot {
    fn take(uid: u32) -> Option<Self> {
        let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if busy.len() >= MAX_CLIENTS || busy.iter().filter(|u| **u == uid).count() >= MAX_CLIENTS_PER_USER {
            return None;
        }
        busy.push(uid);
        Some(Self(uid))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = busy.iter().position(|u| *u == self.0) {
            busy.swap_remove(i);
        }
    }
}

pub fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    (rc == 0 && cred.uid != u32::MAX).then_some(cred.uid)
}

fn username_for_uid(uid: u32) -> Option<String> {
    if uid == 0 {
        return Some("root".into());
    }
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    for entry in favor_config::users::parse_passwd(&passwd) {
        if entry.uid == uid {
            return Some(entry.login);
        }
    }
    None
}

/// Sanitizes forwarded arguments so a non-root caller can never spoof `--user` or invoke `daemon`.
pub fn sanitize_forwarded_args(raw_args: &[String], caller_user: &str) -> Result<Vec<String>, String> {
    let Some(cmd) = raw_args.first().map(String::as_str) else {
        return Err("empty daemon request".into());
    };
    // The command itself must come first: options before it could hide another one.
    if !ALLOWED.contains(&cmd) {
        return Err(format!("command '{cmd}' is not permitted via daemon RPC"));
    }
    // A caller's own file would become part of the root file system of the container.
    if raw_args.iter().any(|a| a == "--file") {
        return Err("--file is not permitted via daemon RPC".into());
    }
    let mut out = Vec::with_capacity(raw_args.len() + 2);
    let mut i = 0;
    while i < raw_args.len() {
        if raw_args[i] == "--user" {
            // Strip any caller-supplied `--user <x>` and force the kernel-verified peer user.
            i += 2;
            continue;
        }
        out.push(raw_args[i].clone());
        i += 1;
    }
    out.push("--user".into());
    out.push(caller_user.to_string());
    Ok(out)
}

fn handle_client(stream: UnixStream, uid: u32) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some(user) = username_for_uid(uid) else { return };
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    if (&mut reader).take(MAX_REQUEST).read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let req: DaemonRequest = match serde_json::from_str(first.trim()) {
        Ok(r) => r,
        Err(e) => {
            send_event(&mut writer, &DaemonEvent::Stderr { line: format!("invalid request: {e}") });
            send_event(&mut writer, &DaemonEvent::Exit { code: 2 });
            return;
        }
    };
    let clean_args = match sanitize_forwarded_args(&req.args, &user) {
        Ok(a) => a,
        Err(e) => {
            send_event(&mut writer, &DaemonEvent::Stderr { line: e });
            send_event(&mut writer, &DaemonEvent::Exit { code: 1 });
            return;
        }
    };

    // Without an entry in /etc/passwd the command would fall back to root's own home.
    let paths = UserPaths::current(Some(&user));
    if paths.uid != uid {
        return;
    }
    if needs_admin(&clean_args) && !crate::access::is_admin(&user, uid, paths.gid) {
        let line = pick(
            "Это может только администратор",
            "Only an administrator may do this",
            "Це може лише адміністратор",
        );
        send_event(&mut writer, &DaemonEvent::Stderr { line: line.into() });
        send_event(&mut writer, &DaemonEvent::Exit { code: 1 });
        return;
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/favor-droid"));
    let mut child = match Command::new(exe)
        .args(&clean_args)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            send_event(&mut writer, &DaemonEvent::Stderr { line: format!("spawn failed: {e}") });
            send_event(&mut writer, &DaemonEvent::Exit { code: 1 });
            return;
        }
    };

    let stderr_handle = child.stderr.take().map(|err_pipe| {
        let Ok(mut w_err) = writer.try_clone() else {
            return thread::spawn(|| {});
        };
        thread::spawn(move || {
            for line in BufReader::new(err_pipe).lines().map_while(Result::ok) {
                send_event(&mut w_err, &DaemonEvent::Stderr { line });
            }
        })
    });

    if let Some(out_pipe) = child.stdout.take() {
        for line in BufReader::new(out_pipe).lines().map_while(Result::ok) {
            send_event(&mut writer, &DaemonEvent::Stdout { line });
        }
    }
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }
    let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
    send_event(&mut writer, &DaemonEvent::Exit { code });
}

fn send_event(writer: &mut UnixStream, ev: &DaemonEvent) {
    if let Ok(s) = serde_json::to_string(ev) {
        let _ = writeln!(writer, "{s}");
        let _ = writer.flush();
    }
}

/// Checks whether the socket path exists and is responsive.
#[allow(dead_code)]
pub fn daemon_running(sock: &Path) -> bool {
    UnixStream::connect(sock).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_spoofed_user_and_blocks_internal_cmds() {
        let args: Vec<String> = ["start", "--user", "root", "--gui"]
            .into_iter()
            .map(String::from)
            .collect();
        let clean = sanitize_forwarded_args(&args, "alice").unwrap();
        assert_eq!(clean, vec!["start", "--gui", "--user", "alice"]);

        let bad: Vec<String> = vec!["daemon".into()];
        assert!(sanitize_forwarded_args(&bad, "alice").is_err());
    }

    #[test]
    fn root_command_classification_matches_privilege_boundary() {
        assert!(command_needs_root("start"));
        assert!(command_needs_root("install"));
        assert!(command_needs_root("adb"));
        assert!(command_needs_root("status"));
        assert!(!command_needs_root("daemon"));
        assert!(!command_needs_root("bridge"));
        // Android itself changes only with the system.
        assert!(!command_needs_root("update"));
    }

    #[test]
    fn only_shared_changes_need_an_administrator() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(needs_admin(&a(&["google-install"])));
        assert!(!needs_admin(&a(&["start"])));
    }

    #[test]
    fn one_user_cannot_take_every_slot() {
        let mine: Vec<_> = std::iter::from_fn(|| Slot::take(4_000_001)).collect();
        assert_eq!(mine.len(), MAX_CLIENTS_PER_USER);
        assert!(Slot::take(4_000_002).is_some());
        drop(mine);
        assert!(Slot::take(4_000_001).is_some());
    }
}
