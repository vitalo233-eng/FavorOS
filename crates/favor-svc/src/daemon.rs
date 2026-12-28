//! The supervisor (`favor-svc daemon`, started by favor-init): one cgroup per service under
//! /sys/fs/cgroup/services, child subreaper (forking daemons stay ours), restart policies,
//! per-service logs in /var/log/services and a control socket for systemctl / service.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::auth;
use crate::unit::{self, Cmd, Kind, Restart, Unit};
use favor_config::{i18n::pick, tr};

pub const SOCK: &str = "/run/favor-svc.sock";

/// Where the manager listens (`FAVOR_SVC_SOCK`: a second one beside the system's, for tests).
fn sock() -> PathBuf {
    std::env::var_os("FAVOR_SVC_SOCK").map_or_else(|| PathBuf::from(SOCK), PathBuf::from)
}
pub const LOG_DIR: &str = "/var/log/services";
const CG_ROOT: &str = "/sys/fs/cgroup";
const SEP: char = '\x1f';
const SYNC_TIMEOUT: Duration = Duration::from_secs(90);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Inactive,
    Activating,
    Active,
    Deactivating,
    Failed,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Inactive => "inactive",
            State::Activating => "activating",
            State::Active => "active",
            State::Deactivating => "deactivating",
            State::Failed => "failed",
        }
    }
}

struct Svc {
    unit: Unit,
    state: State,
    sub: &'static str,
    main_pid: Option<i32>,
    since: SystemTime,
    result: String,
    stopping: bool,
    next_restart: Option<Instant>,
    starts: Vec<Instant>,
}

impl Svc {
    fn new(unit: Unit) -> Svc {
        Svc {
            unit,
            state: State::Inactive,
            sub: "dead",
            main_pid: None,
            since: SystemTime::now(),
            result: String::new(),
            stopping: false,
            next_restart: None,
            starts: vec![],
        }
    }
    fn set(&mut self, state: State, sub: &'static str) {
        if self.state != state {
            self.since = SystemTime::now();
        }
        let changed = self.state != state || self.sub != sub;
        self.state = state;
        self.sub = sub;
        if changed {
            crate::bus::changed(&self.unit.name);
        }
    }
}

#[derive(Default)]
pub struct Mgr {
    svcs: HashMap<String, Svc>,
    cgroups: bool,
    /// Exit statuses collected by the reaper: pid → (wait status, when).
    exits: HashMap<i32, (i32, Instant)>,
}

pub type Shared = Arc<Mutex<Mgr>>;

// ---------------------------------------------------------------- small helpers

pub fn stamp(t: SystemTime, fmt: &str) -> String {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let mut buf = [0u8; 64];
    let f = CString::new(fmt).unwrap_or_default();
    // SAFETY: valid pointers to a local tm and buffer.
    let n = unsafe {
        libc::localtime_r(&secs, &mut tm);
        libc::strftime(buf.as_mut_ptr() as *mut libc::c_char, buf.len(), f.as_ptr(), &tm)
    };
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

pub fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}min {}s ago", s / 60, s % 60),
        3600..=86399 => format!("{}h {}min ago", s / 3600, (s % 3600) / 60),
        _ => format!("{} days ago", s / 86400),
    }
}

pub fn log_path(name: &str) -> PathBuf {
    Path::new(LOG_DIR).join(format!("{name}.log"))
}

fn log(name: &str, line: &str) {
    let p = log_path(name);
    let _ = fs::create_dir_all(LOG_DIR);
    if fs::metadata(&p).is_ok_and(|m| m.len() > 2 << 20) {
        let _ = fs::rename(&p, p.with_extension("log.1"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{} {line}", stamp(SystemTime::now(), "%b %d %H:%M:%S"));
    }
}

fn enabled_file() -> PathBuf {
    favor_config::favor_root().join("system").join("services-enabled")
}

pub fn enabled_set() -> Vec<String> {
    fs::read_to_string(enabled_file())
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

/// enabled (our list or a *.wants symlink in /etc), static (no [Install]) or disabled.
pub fn enable_state(u: &Unit) -> &'static str {
    if u.is_builtin() {
        return "static";
    }
    if enabled_set().iter().any(|n| *n == u.name) {
        return "enabled";
    }
    if let Some(root) = box_root(u) {
        if unit::wanted_in(&root).iter().any(|n| *n == u.name) {
            return "enabled";
        }
    }
    let file = format!("{}.service", u.name);
    for d in ["/etc/systemd/system"] {
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().ends_with(".wants") && e.path().join(&file).exists() {
                    return "enabled";
                }
            }
        }
    }
    if u.wanted_by.is_empty() {
        "static"
    } else {
        "disabled"
    }
}

fn set_enabled(u: &Unit, on: bool) -> std::io::Result<()> {
    let name = u.name.as_str();
    if !on {
        // What the package itself enabled (nginx, openssh-server) is turned off as well.
        let root = box_root(u).unwrap_or_else(|| PathBuf::from("/"));
        drop_wants(&root.join("etc/systemd/system"), name)?;
    }
    let mut v = enabled_set();
    v.retain(|n| n != name);
    if on {
        v.push(name.to_string());
    }
    v.sort();
    let p = enabled_file();
    fs::create_dir_all(p.parent().unwrap_or(Path::new("/")))?;
    fs::write(p, v.join("\n") + "\n")
}

/// Removes the links to a service from the `*.wants` folders.
fn drop_wants(dir: &Path, name: &str) -> std::io::Result<()> {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let l = e.path().join(format!("{name}.service"));
        if e.file_name().to_string_lossy().ends_with(".wants") && fs::symlink_metadata(&l).is_ok_and(|m| m.is_symlink()) {
            fs::remove_file(l)?;
        }
    }
    Ok(())
}

/// What is known of a service at run time: main process, its start, last result.
pub fn runtime(sh: &Shared, name: &str) -> (u32, u64, String) {
    with_svc(sh, name, |s| {
        let t = s.since.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0);
        (s.main_pid.unwrap_or(0) as u32, t, s.result.clone())
    })
    .unwrap_or_default()
}

/// Root file system of the box a unit belongs to.
fn box_root(u: &Unit) -> Option<PathBuf> {
    u.box_name.as_ref().map(|b| unit::boxes_root().join(b).join("rootfs"))
}

/// A path as seen by the service (inside its box, if any) translated for the host.
fn in_box(u: &Unit, p: &Path) -> PathBuf {
    match box_root(u) {
        Some(root) => root.join(p.strip_prefix("/").unwrap_or(p)),
        None => p.to_path_buf(),
    }
}

/// A box's `/run` lives on disk, not in memory as on a real system: sockets and pid files of
/// its services survive a reboot, and daemons refuse to start over them ("socket already
/// exists", LACT). Once per boot, empty it before the first service of the box starts.
/// `user` and `dbus` stay: they are mount points for programs run from the box.
fn fresh_box_run(run: &Path, boot_id: &str) {
    let mark = run.join(".favor-boot");
    let boot_id = boot_id.trim();
    if boot_id.is_empty() || fs::read_to_string(&mark).is_ok_and(|m| m.trim() == boot_id) {
        return;
    }
    for e in fs::read_dir(run).into_iter().flatten().flatten() {
        let n = e.file_name();
        // Mount points of what the box gets from the system.
        if n == "user" || n == "dbus" || n == "favor-svc.sock" {
            continue;
        }
        let p = e.path();
        if fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            let _ = fs::remove_dir_all(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
    let _ = fs::create_dir_all(run);
    let _ = fs::write(&mark, boot_id);
}

/// uid, gid of a user (and of an optional group) from /etc/passwd and /etc/group.
fn lookup_ids(user: &str, group: Option<&str>) -> Option<(u32, u32)> {
    lookup_ids_in(Path::new("/"), user, group)
}

/// Same, in the account files of another root (a box).
fn lookup_ids_in(root: &Path, user: &str, group: Option<&str>) -> Option<(u32, u32)> {
    let (uid, mut gid) = if let Ok(n) = user.parse::<u32>() {
        (n, n)
    } else {
        let pw = fs::read_to_string(root.join("etc/passwd")).ok()?;
        let l = pw.lines().find(|l| l.split(':').next() == Some(user))?;
        let f: Vec<&str> = l.split(':').collect();
        (f.get(2)?.parse().ok()?, f.get(3)?.parse().ok()?)
    };
    if let Some(g) = group {
        gid = g.parse().ok().or_else(|| {
            let gr = fs::read_to_string(root.join("etc/group")).ok()?;
            let l = gr.lines().find(|l| l.split(':').next() == Some(g))?;
            l.split(':').nth(2)?.parse().ok()
        })?;
    }
    Some((uid, gid))
}

fn cgroup_dir(name: &str) -> PathBuf {
    Path::new(CG_ROOT).join("services").join(format!("{name}.service"))
}

pub fn cgroup_pids(name: &str) -> Vec<i32> {
    fs::read_to_string(cgroup_dir(name).join("cgroup.procs"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

fn alive(pid: i32) -> bool {
    // A zombie still has /proc/<pid>; treat it as gone.
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|s| !s.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'))
        .unwrap_or(false)
}

pub fn cmdline(pid: i32) -> String {
    fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " ").trim().to_string())
        .unwrap_or_default()
}

pub fn comm(pid: i32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Processes whose name is `name` (for the built-in services).
pub fn pids_named(name: &str) -> Vec<i32> {
    let short: String = name.chars().take(15).collect();
    let mut v: Vec<i32> = fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|p| comm(*p) == short)
        .collect();
    v.sort();
    v
}

pub fn rss_bytes(pids: &[i32]) -> u64 {
    pids.iter()
        .filter_map(|p| {
            let s = fs::read_to_string(format!("/proc/{p}/status")).ok()?;
            let l = s.lines().find(|l| l.starts_with("VmRSS:"))?;
            l.split_whitespace().nth(1)?.parse::<u64>().ok().map(|k| k * 1024)
        })
        .sum()
}

pub fn human(b: u64) -> String {
    match b {
        0..=1023 => format!("{b}B"),
        1024..=1048575 => format!("{:.1}K", b as f64 / 1024.0),
        1048576..=1073741823 => format!("{:.1}M", b as f64 / 1048576.0),
        _ => format!("{:.1}G", b as f64 / 1073741824.0),
    }
}

fn describe_status(st: i32) -> (bool, String, &'static str) {
    if libc::WIFEXITED(st) {
        let c = libc::WEXITSTATUS(st);
        (c == 0, format!("code=exited, status={c}/{}", if c == 0 { "SUCCESS" } else { "FAILURE" }), "exit-code")
    } else if libc::WIFSIGNALED(st) {
        (false, format!("code=killed, signal={}", libc::WTERMSIG(st)), "signal")
    } else {
        (false, "code=unknown".into(), "exit-code")
    }
}

// ---------------------------------------------------------------- process start

struct Prepared {
    env: Vec<(String, String)>,
    ids: Option<(u32, u32)>,
}

fn prepare(u: &Unit) -> Result<Prepared, String> {
    let mut env: Vec<(String, String)> = vec![
        ("PATH".into(), "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()),
        ("LANG".into(), std::env::var("LANG").unwrap_or_else(|_| "C.UTF-8".into())),
        ("INVOCATION_ID".into(), format!("{:x}", SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0))),
    ];
    // Box services switch user inside the box (favor-box run --user); ids only for chown.
    let box_ids = match (&u.user, box_root(u)) {
        (Some(user), Some(root)) if user != "root" && user != "0" => Some(
            lookup_ids_in(&root, user, u.group.as_deref()).ok_or_else(|| tr!("пользователь «{0}» не найден", "user \"{0}\" not found", "користувача «{0}» не знайдено", user))?,
        ),
        _ => None,
    };
    let ids = match &u.user {
        _ if u.box_name.is_some() => None,
        Some(user) if user != "root" && user != "0" => Some(
            lookup_ids(user, u.group.as_deref()).ok_or_else(|| tr!("пользователь «{0}» не найден в /etc/passwd", "user \"{0}\" not found in /etc/passwd", "користувача «{0}» не знайдено в /etc/passwd", user))?,
        ),
        _ => u.group.as_deref().and_then(|g| lookup_ids("0", Some(g))),
    };
    let home = if ids.is_some() { "/var/empty".to_string() } else { "/root".to_string() };
    env.push(("HOME".into(), home));
    env.push(("USER".into(), u.user.clone().unwrap_or_else(|| "root".into())));
    for (p, optional) in &u.env_files {
        match unit::read_env_file(&in_box(u, p)) {
            Some(kv) => env.extend(kv),
            None if *optional => {}
            None => return Err(tr!("не найден EnvironmentFile {}", "EnvironmentFile {} not found", "не знайдено EnvironmentFile {}", p.display())),
        }
    }
    env.extend(u.env.iter().cloned());
    for d in &u.dirs {
        let d = &in_box(u, d);
        let _ = fs::create_dir_all(d);
        if let Some((uid, gid)) = ids.or(box_ids) {
            if let Ok(c) = CString::new(d.as_os_str().to_string_lossy().as_bytes()) {
                // SAFETY: valid C string.
                unsafe { libc::chown(c.as_ptr(), uid, gid) };
            }
        }
    }
    Ok(Prepared { env, ids })
}

/// Starts one command of a service in its cgroup, output piped into the service log.
fn spawn(sh: &Shared, u: &Unit, cmd: &Cmd, p: &Prepared, extra_env: &[(String, String)]) -> Result<i32, String> {
    let mut env = p.env.clone();
    env.extend(extra_env.iter().cloned());
    let mut argv = unit::expand(&cmd.argv, &env);
    // Package services of a distro box run inside it (same pid: favor-box execs in place).
    if let Some(b) = &u.box_name {
        let mut wrapped = vec!["favor-box".to_string(), "run".to_string(), b.clone()];
        if let Some(user) = u.user.as_ref().filter(|x| *x != "root" && *x != "0") {
            wrapped.push("--user".into());
            wrapped.push(match &u.group {
                Some(g) => format!("{user}:{g}"),
                None => user.clone(),
            });
        }
        if let Some(w) = &u.workdir {
            wrapped.push("--cwd".into());
            wrapped.push(w.to_string_lossy().into_owned());
        }
        wrapped.push("--".into());
        wrapped.extend(argv);
        argv = wrapped;
    }
    let Some(prog) = argv.first() else { return Err(pick("пустая команда", "empty command", "порожня команда").into()) };
    let label_prog = cmd.argv.first().cloned().unwrap_or_else(|| prog.clone());
    let mut c = Command::new(prog);
    c.args(&argv[1..]).env_clear().envs(env.iter().map(|(a, b)| (a, b))).stdin(Stdio::null());
    if u.box_name.is_some() {
        c.env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin");
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    if let (Some(w), None) = (&u.workdir, &u.box_name) {
        c.current_dir(w);
    }
    let cg = sh.lock().map(|m| m.cgroups).unwrap_or(false);
    let procs = CString::new(cgroup_dir(&u.name).join("cgroup.procs").to_string_lossy().as_bytes()).unwrap_or_default();
    let ids = p.ids;
    // SAFETY: only async-signal-safe calls (setsid, open/write/close, setgroups/setgid/setuid).
    unsafe {
        c.pre_exec(move || {
            libc::setsid();
            if cg {
                let fd = libc::open(procs.as_ptr(), libc::O_WRONLY);
                if fd >= 0 {
                    libc::write(fd, b"0".as_ptr() as *const libc::c_void, 1);
                    libc::close(fd);
                }
            }
            if let Some((uid, gid)) = ids {
                if libc::setgroups(0, std::ptr::null()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = c.spawn().map_err(|e| format!("{prog}: {e}"))?;
    let pid = child.id() as i32;
    let label = format!("{}[{pid}]:", label_prog.rsplit('/').next().unwrap_or(&label_prog));
    for out in [child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>), child.stderr.take().map(|o| Box::new(o) as Box<dyn Read + Send>)]
        .into_iter()
        .flatten()
    {
        let name = u.name.clone();
        let label = label.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                log(&name, &format!("{label} {line}"));
            }
        });
    }
    drop(child); // reaped by the subreaper loop, never by Child::wait
    Ok(pid)
}

fn wait_exit(sh: &Shared, pid: i32, timeout: Duration) -> Option<i32> {
    let t = Instant::now();
    while t.elapsed() < timeout {
        if let Some((st, _)) = sh.lock().ok()?.exits.remove(&pid) {
            return Some(st);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    None
}

/// Runs commands one after another, waiting for each (ExecStartPre=, oneshot ExecStart=, ExecStop=).
fn run_sync(sh: &Shared, u: &Unit, cmds: &[Cmd], p: &Prepared, extra: &[(String, String)], timeout: Duration) -> Result<(), String> {
    for c in cmds {
        let pid = spawn(sh, u, c, p, extra)?;
        match wait_exit(sh, pid, timeout) {
            Some(st) => {
                let (ok, how, _) = describe_status(st);
                if !ok && !c.ignore_failure {
                    return Err(tr!("{} завершилась: {1}", "{} exited: {1}", "{} завершилася: {1}", c.argv[0], how));
                }
            }
            None => {
                // SAFETY: plain kill.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                if !c.ignore_failure {
                    return Err(tr!("{}: превышено время ожидания", "{}: timed out", "{}: перевищено час очікування", c.argv[0]));
                }
            }
        }
    }
    Ok(())
}

fn kill_all(sh: &Shared, name: &str, main: Option<i32>, sig: i32) -> usize {
    let cg = sh.lock().map(|m| m.cgroups).unwrap_or(false);
    let mut pids = if cg { cgroup_pids(name) } else { vec![] };
    if let Some(m) = main {
        if alive(m) && !pids.contains(&m) {
            pids.push(m);
        }
    }
    for p in &pids {
        // SAFETY: plain kill.
        unsafe {
            libc::kill(*p, sig);
            if sig == libc::SIGTERM {
                libc::kill(*p, libc::SIGCONT);
            }
        }
    }
    pids.iter().filter(|p| alive(**p)).count()
}

// ---------------------------------------------------------------- operations

fn get_unit(sh: &Shared, name: &str) -> Result<Unit, String> {
    let mut m = sh.lock().map_err(|_| pick("внутренняя ошибка", "internal error", "внутрішня помилка"))?;
    if let Some(s) = m.svcs.get(name) {
        return Ok(s.unit.clone());
    }
    let u = unit::load(name).ok_or_else(|| format!("Unit {name}.service not found."))?;
    m.svcs.insert(name.to_string(), Svc::new(u.clone()));
    Ok(u)
}

fn with_svc<R>(sh: &Shared, name: &str, f: impl FnOnce(&mut Svc) -> R) -> Option<R> {
    sh.lock().ok()?.svcs.get_mut(name).map(f)
}

fn fail(sh: &Shared, name: &str, why: &str, result: &str) -> String {
    log(name, &format!("favor-svc: {why}"));
    log(name, &format!("favor-svc: Failed to start {name}.service."));
    with_svc(sh, name, |s| {
        s.set(State::Failed, "failed");
        s.result = result.to_string();
        s.main_pid = None;
    });
    let _ = kill_all(sh, name, None, libc::SIGKILL);
    tr!(
        "Job for {0}.service failed: {1}\nПодробности: systemctl status {0} или journalctl -u {0}",
        "Job for {0}.service failed: {1}\nSee: systemctl status {0} or journalctl -u {0}",
        "Job for {0}.service failed: {1}\nПодробиці: systemctl status {0} або journalctl -u {0}"
    , name, why)
}

fn start(sh: &Shared, name: &str) -> Result<String, String> {
    let u = get_unit(sh, name)?;
    if u.is_builtin() {
        return Err(tr!("{0}: встроенная служба FavorOS, её запускает система.", "{0}: a built-in FavorOS service, started by the system.", "{0}: вбудована служба FavorOS, її запускає система.", name));
    }
    let limited = with_svc(sh, name, |s| {
        if matches!(s.state, State::Active | State::Deactivating) || (s.state == State::Activating && s.sub != "auto-restart") {
            return Some(false);
        }
        let now = Instant::now();
        s.starts.retain(|t| now.duration_since(*t) < Duration::from_secs(10));
        s.starts.push(now);
        if s.starts.len() > 5 {
            return Some(true);
        }
        s.set(State::Activating, "start");
        s.stopping = false;
        s.next_restart = None;
        s.result.clear();
        None
    })
    .flatten();
    match limited {
        Some(false) => return Ok(String::new()), // already running
        Some(true) => return Err(fail(sh, name, pick("слишком частые перезапуски (start-limit-hit)", "restarted too often (start-limit-hit)", "занадто часті перезапуски (start-limit-hit)"), "start-limit-hit")),
        None => {}
    }
    log(name, &format!("favor-svc: Starting {}...", u.description));
    if let Some(root) = box_root(&u) {
        fresh_box_run(&root.join("run"), &fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default());
    }
    // Unit file may have changed since the last start.
    let u = unit::load(name).unwrap_or(u);
    with_svc(sh, name, |s| s.unit = u.clone());
    let p = match prepare(&u) {
        Ok(p) => p,
        Err(e) => return Err(fail(sh, name, &e, "resources")),
    };
    if sh.lock().map(|m| m.cgroups).unwrap_or(false) {
        let d = cgroup_dir(name);
        let _ = fs::create_dir_all(&d);
        if kill_all(sh, name, None, libc::SIGKILL) > 0 {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    if let Err(e) = run_sync(sh, &u, &u.exec_start_pre, &p, &[], SYNC_TIMEOUT) {
        return Err(fail(sh, name, &e, "exit-code"));
    }
    match u.kind {
        Kind::Oneshot => {
            if let Err(e) = run_sync(sh, &u, &u.exec_start, &p, &[], SYNC_TIMEOUT) {
                return Err(fail(sh, name, &e, "exit-code"));
            }
            with_svc(sh, name, |s| {
                if u.remain_after_exit {
                    s.set(State::Active, "exited");
                } else {
                    s.set(State::Inactive, "dead");
                }
                s.result = "success".into();
            });
        }
        Kind::Simple => {
            let Some(cmd) = u.exec_start.first() else {
                return Err(fail(sh, name, pick("нет ExecStart=", "no ExecStart=", "немає ExecStart="), "resources"));
            };
            let pid = match spawn(sh, &u, cmd, &p, &[]) {
                Ok(pid) => pid,
                Err(e) => return Err(fail(sh, name, &e, "resources")),
            };
            with_svc(sh, name, |s| {
                s.main_pid = Some(pid);
                s.set(State::Active, "running");
            });
        }
        Kind::Forking => {
            let Some(cmd) = u.exec_start.first() else {
                return Err(fail(sh, name, pick("нет ExecStart=", "no ExecStart=", "немає ExecStart="), "resources"));
            };
            let pid = match spawn(sh, &u, cmd, &p, &[]) {
                Ok(pid) => pid,
                Err(e) => return Err(fail(sh, name, &e, "resources")),
            };
            match wait_exit(sh, pid, SYNC_TIMEOUT) {
                Some(st) if describe_status(st).0 => {}
                Some(st) => return Err(fail(sh, name, &tr!("процесс запуска завершился: {}", "start process exited: {}", "процес запуску завершився: {}", describe_status(st).1), "exit-code")),
                None => return Err(fail(sh, name, pick("процесс запуска не завершился вовремя", "start process did not finish in time", "процес запуску не завершився вчасно"), "timeout")),
            }
            let mut main = None;
            for _ in 0..30 {
                main = u
                    .pid_file
                    .as_ref()
                    .and_then(|f| fs::read_to_string(in_box(&u, f)).ok())
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .filter(|p| alive(*p))
                    .or_else(|| cgroup_pids(name).into_iter().find(|p| alive(*p)));
                if main.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let Some(main) = main else {
                return Err(fail(sh, name, pick("демон завершился сразу после запуска", "the daemon exited right after starting", "демон завершився одразу після запуску"), "protocol"));
            };
            with_svc(sh, name, |s| {
                s.main_pid = Some(main);
                s.set(State::Active, "running");
            });
        }
    }
    let main = with_svc(sh, name, |s| s.main_pid).flatten();
    let extra: Vec<(String, String)> = main.map(|m| vec![("MAINPID".to_string(), m.to_string())]).unwrap_or_default();
    if let Err(e) = run_sync(sh, &u, &u.exec_start_post, &p, &extra, SYNC_TIMEOUT) {
        let _ = kill_all(sh, name, main, libc::SIGTERM);
        return Err(fail(sh, name, &e, "exit-code"));
    }
    log(name, &format!("favor-svc: Started {}.", u.description));
    Ok(String::new())
}

fn stop(sh: &Shared, name: &str) -> Result<String, String> {
    let u = get_unit(sh, name)?;
    if u.is_builtin() {
        return Err(tr!("{0}: встроенная служба FavorOS, ею управляет система.", "{0}: a built-in FavorOS service, managed by the system.", "{0}: вбудована служба FavorOS, нею керує система.", name));
    }
    let main = with_svc(sh, name, |s| {
        s.next_restart = None;
        if matches!(s.state, State::Inactive | State::Failed) {
            s.set(State::Inactive, "dead");
            return None;
        }
        s.stopping = true;
        s.set(State::Deactivating, "stop");
        Some(s.main_pid)
    })
    .flatten();
    let Some(main) = main else { return Ok(String::new()) };
    log(name, &format!("favor-svc: Stopping {}...", u.description));
    if !u.exec_stop.is_empty() {
        if let Ok(p) = prepare(&u) {
            let extra: Vec<(String, String)> = main.map(|m| vec![("MAINPID".to_string(), m.to_string())]).unwrap_or_default();
            let _ = run_sync(sh, &u, &u.exec_stop, &p, &extra, STOP_TIMEOUT);
        }
    }
    let t = Instant::now();
    let mut left = kill_all(sh, name, main, libc::SIGTERM);
    while left > 0 && t.elapsed() < STOP_TIMEOUT {
        std::thread::sleep(Duration::from_millis(100));
        left = kill_all(sh, name, main, 0);
    }
    if left > 0 {
        log(name, "favor-svc: State 'stop-sigterm' timed out. Killing.");
        kill_all(sh, name, main, libc::SIGKILL);
    }
    with_svc(sh, name, |s| {
        s.set(State::Inactive, "dead");
        s.main_pid = None;
        s.stopping = false;
    });
    log(name, &format!("favor-svc: Stopped {}.", u.description));
    Ok(String::new())
}

fn reload(sh: &Shared, name: &str) -> Result<String, String> {
    let u = get_unit(sh, name)?;
    if u.exec_reload.is_empty() {
        return Err(format!("Failed to reload {name}.service: Job type reload is not applicable for unit {name}.service."));
    }
    let main = with_svc(sh, name, |s| s.main_pid).flatten();
    let p = prepare(&u)?;
    let extra: Vec<(String, String)> = main.map(|m| vec![("MAINPID".to_string(), m.to_string())]).unwrap_or_default();
    run_sync(sh, &u, &u.exec_reload, &p, &extra, SYNC_TIMEOUT)?;
    log(name, &format!("favor-svc: Reloaded {}.", u.description));
    Ok(String::new())
}

/// Reaper + restart policy, every 200 ms.
fn supervise(sh: Shared) {
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let mut reaped = vec![];
        loop {
            let mut st = 0;
            // SAFETY: plain waitpid.
            let pid = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
            if pid <= 0 {
                break;
            }
            reaped.push((pid, st));
        }
        let mut to_start = vec![];
        let mut events: Vec<(String, String)> = vec![];
        {
            let Ok(mut m) = sh.lock() else { continue };
            let now = Instant::now();
            for (pid, st) in reaped {
                m.exits.insert(pid, (st, now));
            }
            m.exits.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(120));
            let names: Vec<String> = m.svcs.keys().cloned().collect();
            for name in names {
                let (main, state, stopping) = {
                    let s = &m.svcs[&name];
                    (s.main_pid, s.state, s.stopping)
                };
                if state == State::Activating {
                    let s = m.svcs.get_mut(&name).unwrap();
                    if s.sub == "auto-restart" && s.next_restart.is_some_and(|t| t <= now) {
                        s.next_restart = None;
                        to_start.push(name.clone());
                    }
                    continue;
                }
                if state != State::Active || stopping {
                    continue;
                }
                let Some(pid) = main else { continue };
                let status = match m.exits.remove(&pid) {
                    Some((st, _)) => st,
                    None if !alive(pid) => 0,
                    None => continue,
                };
                let s = m.svcs.get_mut(&name).unwrap();
                let (ok, how, result) = describe_status(status);
                events.push((name.clone(), format!("favor-svc: {name}.service: Main process exited, {how}")));
                s.main_pid = None;
                let restart = match s.unit.restart {
                    Restart::Always => true,
                    Restart::OnFailure => !ok,
                    Restart::No => false,
                };
                if restart {
                    s.set(State::Activating, "auto-restart");
                    s.result = result.to_string();
                    s.next_restart = Some(now + Duration::from_secs_f64(s.unit.restart_sec.max(0.2)));
                    events.push((name.clone(), format!("favor-svc: {name}.service: Scheduled restart job.")));
                } else if ok {
                    s.set(State::Inactive, "dead");
                    s.result = "success".into();
                } else {
                    s.set(State::Failed, "failed");
                    s.result = result.to_string();
                    events.push((name.clone(), format!("favor-svc: {name}.service: Failed with result '{result}'.")));
                }
            }
        }
        for (n, e) in events {
            log(&n, &e);
            // Leftover processes of a finished service (KillMode=control-group).
            let sh2 = sh.clone();
            std::thread::spawn(move || {
                let st = with_svc(&sh2, &n, |s| s.state);
                if st != Some(State::Active) {
                    kill_all(&sh2, &n, None, libc::SIGTERM);
                }
            });
        }
        for n in to_start {
            let sh2 = sh.clone();
            std::thread::spawn(move || {
                let _ = start(&sh2, &n);
            });
        }
    }
}

// ---------------------------------------------------------------- status / lists

fn dot(state: State, tty: bool) -> String {
    let (c, g) = match state {
        State::Active => ("\x1b[0;1;32m", "●"),
        State::Failed => ("\x1b[0;1;31m", "×"),
        State::Activating | State::Deactivating => ("\x1b[0;1;33m", "●"),
        State::Inactive => ("", "○"),
    };
    if tty && !c.is_empty() {
        format!("{c}{g}\x1b[0m")
    } else {
        g.to_string()
    }
}

fn status_text(sh: &Shared, name: &str, tty: bool) -> (String, i32) {
    let u = match get_unit(sh, name) {
        Ok(u) => u,
        Err(e) => return (e + "\n", 4),
    };
    let (state, sub, since, main, result) = if let Some(proc_) = &u.builtin_proc {
        let pids = pids_named(proc_);
        let since = pids
            .first()
            .and_then(|p| fs::metadata(format!("/proc/{p}")).ok())
            .and_then(|m| m.modified().ok())
            .unwrap_or_else(SystemTime::now);
        if pids.is_empty() {
            (State::Inactive, "dead", since, None, String::new())
        } else {
            (State::Active, "running", since, pids.first().copied(), String::new())
        }
    } else {
        with_svc(sh, name, |s| (s.state, s.sub, s.since, s.main_pid, s.result.clone())).unwrap_or((State::Inactive, "dead", SystemTime::now(), None, String::new()))
    };
    let mut o = String::new();
    o += &format!("{} {name}.service - {}\n", dot(state, tty), u.description);
    o += &format!("     Loaded: loaded ({}; {})\n", u.path.display(), enable_state(&u));
    let active = match state {
        State::Active => format!("active ({sub})"),
        State::Failed => format!("failed (Result: {result})"),
        _ => format!("{} ({sub})", state.word()),
    };
    let active = if tty && state == State::Active {
        format!("\x1b[0;1;32m{active}\x1b[0m")
    } else if tty && state == State::Failed {
        format!("\x1b[0;1;31m{active}\x1b[0m")
    } else {
        active
    };
    o += &format!("     Active: {active} since {}; {}\n", stamp(since, "%a %Y-%m-%d %H:%M:%S %Z"), ago(since));
    let pids = match &u.builtin_proc {
        Some(p) => pids_named(p),
        None => cgroup_pids(name),
    };
    if let Some(m) = main {
        o += &format!("   Main PID: {m} ({})\n", comm(m));
    }
    if !pids.is_empty() {
        o += &format!("      Tasks: {}\n", pids.len());
        o += &format!("     Memory: {}\n", human(rss_bytes(&pids)));
        if u.builtin_proc.is_none() {
            o += &format!("     CGroup: /services/{name}.service\n");
        }
        for (i, p) in pids.iter().enumerate() {
            let tree = if i + 1 == pids.len() { "└─" } else { "├─" };
            let mut cl = cmdline(*p);
            if cl.chars().count() > 100 {
                cl = cl.chars().take(100).collect::<String>() + "…";
            }
            o += &format!("             {tree}{p} {cl}\n");
        }
    }
    let lines = tail(&log_path(name), 10);
    if !lines.is_empty() {
        o += "\n";
        for l in lines {
            o += &l;
            o += "\n";
        }
    }
    let code = match state {
        State::Active => 0,
        _ => 3,
    };
    (o, code)
}

pub fn tail(p: &Path, n: usize) -> Vec<String> {
    let text = fs::read_to_string(p).unwrap_or_default();
    let v: Vec<&str> = text.lines().collect();
    v[v.len().saturating_sub(n)..].iter().map(|s| s.to_string()).collect()
}

pub fn state_of(sh: &Shared, name: &str) -> Option<(Unit, State, &'static str)> {
    let u = get_unit(sh, name).ok()?;
    if let Some(p) = &u.builtin_proc {
        let on = !pids_named(p).is_empty();
        return Some((u, if on { State::Active } else { State::Inactive }, if on { "running" } else { "dead" }));
    }
    let (st, sub) = with_svc(sh, name, |s| (s.state, s.sub))?;
    Some((u, st, sub))
}

fn list_units(sh: &Shared, all: bool, tty: bool) -> String {
    let mut names: HashSet<String> = sh.lock().map(|m| m.svcs.keys().cloned().collect()).unwrap_or_default();
    names.extend(unit::BUILTIN.iter().map(|(n, _, _)| n.to_string()));
    names.extend(enabled_set());
    if all {
        names.extend(unit::list_all());
    }
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort();
    let mut rows = vec![];
    for n in names {
        if let Some((u, st, sub)) = state_of(sh, &n) {
            if !all && st == State::Inactive {
                continue;
            }
            rows.push((format!("{n}.service"), st, sub, u.description));
        }
    }
    let w = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(4).max(4) + 2;
    let mut o = format!("  {:<w$}LOAD   ACTIVE     SUB          DESCRIPTION\n", "UNIT");
    for (n, st, sub, d) in &rows {
        let mark = if *st == State::Failed { dot(*st, tty) } else { " ".into() };
        o += &format!("{mark} {n:<w$}loaded {:<10} {sub:<12} {d}\n", st.word());
    }
    o += &format!("\n{} loaded units listed.\n", rows.len());
    o
}

pub fn unit_files() -> Vec<String> {
    let mut v = unit::list_all();
    v.extend(unit::box_unit_files());
    v.sort();
    v.dedup();
    v
}

fn list_unit_files(sh: &Shared) -> String {
    let mut o = format!("{:<40} {}\n", "UNIT FILE", "STATE");
    let names = unit_files();
    for n in &names {
        if let Ok(u) = get_unit(sh, n) {
            o += &format!("{:<40} {}\n", format!("{n}.service"), enable_state(&u));
        }
    }
    o += &format!("\n{} unit files listed.\n", names.len());
    o
}

// ---------------------------------------------------------------- control socket

fn handle(sh: &Shared, req: &str) -> (String, i32) {
    let parts: Vec<&str> = req.trim_end_matches('\n').split(SEP).collect();
    let flags: HashSet<&str> = parts.first().map(|f| f.split(',').collect()).unwrap_or_default();
    let tty = flags.contains("tty");
    let verb = parts.get(1).copied().unwrap_or("");
    let names: Vec<String> = parts.iter().skip(2).map(|n| unit::normalize(n)).collect();
    let mut out = String::new();
    let mut code = 0;
    let each = |out: &mut String, code: &mut i32, f: &dyn Fn(&str) -> Result<String, String>| {
        for n in &names {
            match f(n) {
                Ok(s) => out.push_str(&s),
                Err(e) => {
                    out.push_str(&e);
                    out.push('\n');
                    *code = if e.contains("not found") { 5 } else { 1 };
                }
            }
        }
    };
    match verb {
        "start" => each(&mut out, &mut code, &|n| start(sh, n)),
        "stop" => each(&mut out, &mut code, &|n| stop(sh, n)),
        "restart" | "force-reload" => each(&mut out, &mut code, &|n| {
            stop(sh, n)?;
            start(sh, n)
        }),
        "try-restart" | "condrestart" => each(&mut out, &mut code, &|n| match state_of(sh, n) {
            Some((_, State::Active, _)) => {
                stop(sh, n)?;
                start(sh, n)
            }
            _ => Ok(String::new()),
        }),
        "reload" => each(&mut out, &mut code, &|n| reload(sh, n)),
        "reload-or-restart" => each(&mut out, &mut code, &|n| {
            reload(sh, n).or_else(|_| {
                stop(sh, n)?;
                start(sh, n)
            })
        }),
        "enable" | "disable" => {
            let on = verb == "enable";
            let now = flags.contains("now");
            for n in &names {
                match get_unit(sh, n) {
                    Ok(u) if u.is_builtin() => out += &tr!("{0}: встроенная служба FavorOS, включена всегда.\n", "{0}: a built-in FavorOS service, always enabled.\n", "{0}: вбудована служба FavorOS, завжди увімкнена.\n", n),
                    Ok(u) => {
                        if on && u.wanted_by.is_empty() {
                            out += &format!("The unit file {n}.service has no [Install] section; it is started on boot anyway.\n");
                        }
                        if let Err(e) = set_enabled(&u, on) {
                            out += &format!("{n}: {e}\n");
                            code = 1;
                            continue;
                        }
                        out += &format!(
                            "{} {n}.service.\n",
                            if on { "Created autostart entry for" } else { "Removed autostart entry for" }
                        );
                        if now {
                            let r = if on { start(sh, n) } else { stop(sh, n) };
                            if let Err(e) = r {
                                out += &e;
                                out.push('\n');
                                code = 1;
                            }
                        }
                    }
                    Err(e) => {
                        out += &e;
                        out.push('\n');
                        code = 5;
                    }
                }
            }
        }
        "status" => {
            if names.is_empty() {
                out = list_units(sh, false, tty);
            }
            for (i, n) in names.iter().enumerate() {
                let (t, c) = status_text(sh, n, tty);
                if i > 0 {
                    out.push('\n');
                }
                out += &t;
                code = code.max(c);
            }
        }
        "is-active" | "is-failed" => {
            code = if verb == "is-active" { 3 } else { 1 };
            let mut any = false;
            for n in &names {
                let st = state_of(sh, n).map(|s| s.1);
                let w = st.map(|s| s.word()).unwrap_or("inactive");
                if !flags.contains("quiet") {
                    out += w;
                    out.push('\n');
                }
                if (verb == "is-active" && st == Some(State::Active)) || (verb == "is-failed" && st == Some(State::Failed)) {
                    any = true;
                }
            }
            if any {
                code = 0;
            }
        }
        "is-enabled" => {
            code = 1;
            for n in &names {
                let w = get_unit(sh, n).map(|u| enable_state(&u)).unwrap_or("not-found");
                if !flags.contains("quiet") {
                    out += w;
                    out.push('\n');
                }
                if w == "enabled" || w == "static" {
                    code = 0;
                }
            }
        }
        "list-units" => out = list_units(sh, flags.contains("all"), tty),
        "list-unit-files" => out = list_unit_files(sh),
        "daemon-reload" | "daemon-reexec" => {
            let mut gone = vec![];
            if let Ok(mut m) = sh.lock() {
                for (n, s) in m.svcs.iter_mut() {
                    if let Some(u) = unit::load(n) {
                        s.unit = u;
                    } else if !s.unit.is_builtin() && !s.unit.path.exists() && matches!(s.state, State::Active | State::Activating) {
                        // The package that brought this service was removed.
                        gone.push(n.clone());
                    }
                }
            }
            for n in gone {
                let _ = stop(sh, &n);
                out += &format!("Stopped {n}.service (unit file removed).\n");
            }
            if let Ok(mut m) = sh.lock() {
                m.svcs.retain(|_, s| s.state != State::Inactive || s.unit.is_builtin() || s.unit.path.exists());
            }
        }
        "reset-failed" => {
            if let Ok(mut m) = sh.lock() {
                for s in m.svcs.values_mut() {
                    if s.state == State::Failed && (names.is_empty() || names.contains(&s.unit.name)) {
                        s.set(State::Inactive, "dead");
                        s.starts.clear();
                    }
                }
            }
        }
        "show-environment" => {
            for (k, v) in std::env::vars() {
                out += &format!("{k}={v}\n");
            }
        }
        _ => {
            out = format!("Unknown command verb '{verb}'.\n");
            code = 1;
        }
    }
    (out, code)
}

/// The same for callers inside this process (bus.rs).
pub fn call(sh: &Shared, flags: &str, verb: &str, names: &[String]) -> (String, i32) {
    let mut req = format!("{flags}{SEP}{verb}");
    for n in names {
        req.push(SEP);
        req.push_str(n);
    }
    handle(sh, &req)
}

pub fn denied() -> &'static str {
    pick("Нужны права администратора.", "Administrator rights are needed.", "Потрібні права адміністратора.")
}

fn peer(s: &UnixStream) -> Option<auth::Caller> {
    // SAFETY: a zeroed ucred of the size passed along.
    unsafe {
        let mut c: libc::ucred = std::mem::zeroed();
        let mut n = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let fd = std::os::fd::AsRawFd::as_raw_fd(s);
        let r = libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, std::ptr::addr_of_mut!(c).cast(), &mut n);
        (r == 0).then_some(auth::Caller { uid: c.uid, pid: c.pid as u32 })
    }
}

fn serve_client(sh: Shared, mut s: UnixStream) {
    let mut req = String::new();
    let mut r = BufReader::new(match s.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    });
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    if (&mut r).take(64 * 1024).read_line(&mut req).is_err() {
        return;
    }
    let mut parts = req.trim_end_matches('\n').split(SEP);
    let may_ask = !parts.next().unwrap_or("").split(',').any(|f| f == "noask");
    let verb = parts.next().unwrap_or("").to_string();
    let names: Vec<String> = parts.map(unit::normalize).collect();
    // Nobody is asked about services that are not there; the answer says so.
    let nothing = auth::need(&verb) == auth::Need::Consent && !names.is_empty() && names.iter().all(|n| get_unit(&sh, n).is_err());
    let ok = nothing || peer(&s).is_some_and(|who| auth::allowed(who, &verb, &names, may_ask));
    let (out, code) = if ok { handle(&sh, &req) } else { (format!("{}\n", denied()), 4) };
    let _ = s.write_all(out.as_bytes());
    let _ = write!(s, "{SEP}EXIT {code}\n");
}

fn setup_cgroups() -> bool {
    if !Path::new(CG_ROOT).join("cgroup.controllers").exists() {
        let _ = fs::create_dir_all(CG_ROOT);
        let (src, tgt, ty) = (CString::new("cgroup2").unwrap(), CString::new(CG_ROOT).unwrap(), CString::new("cgroup2").unwrap());
        // SAFETY: valid C strings.
        let rc = unsafe { libc::mount(src.as_ptr(), tgt.as_ptr(), ty.as_ptr(), libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, std::ptr::null()) };
        if rc != 0 {
            eprintln!("[favor-svc] cgroup2 недоступна: {}", std::io::Error::last_os_error());
            return false;
        }
    }
    let services = Path::new(CG_ROOT).join("services");
    let _ = fs::create_dir_all(&services);
    for d in [Path::new(CG_ROOT), services.as_path()] {
        let _ = fs::write(d.join("cgroup.subtree_control"), "+memory +pids");
    }
    services.join("cgroup.procs").exists()
}

/// Starts a hardware service once its device nodes and files exist. On a machine without that
/// hardware they never appear and the service stays off.
fn start_device_unit(sh: &Shared, u: &Unit) {
    let until = Instant::now() + Duration::from_secs(90);
    while !u.need_paths.iter().all(|p| p.exists()) {
        if Instant::now() >= until {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if let Err(e) = start(sh, &u.name) {
        eprintln!("[favor-svc] {e}");
    }
}

pub fn run() -> ! {
    // SAFETY: plain prctl.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    let sh: Shared = Arc::new(Mutex::new(Mgr { cgroups: setup_cgroups(), ..Default::default() }));
    let _ = fs::create_dir_all(LOG_DIR);
    let _ = fs::remove_file(sock());
    let bound = favor_config::sock::bind_private(&sock());
    let listener = match bound {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[favor-svc] {}: {e}", sock().display());
            std::process::exit(1);
        }
    };
    // Everybody may look; who may change what is decided per request (auth.rs).
    let _ = fs::set_permissions(sock(), fs::Permissions::from_mode(0o666));
    let sup = sh.clone();
    std::thread::spawn(move || supervise(sup));
    crate::bus::serve(sh.clone());
    // Enabled services, in parallel.
    let mut boot: Vec<String> = enabled_set();
    boot.extend(unit::box_wanted_units());
    boot.sort();
    boot.dedup();
    for n in boot {
        let sh2 = sh.clone();
        std::thread::spawn(move || {
            if let Err(e) = start(&sh2, &n) {
                eprintln!("[favor-svc] {e}");
            }
        });
    }
    for u in unit::device_units() {
        let sh2 = sh.clone();
        std::thread::spawn(move || start_device_unit(&sh2, &u));
    }
    println!("[favor-svc] менеджер служб запущен (cgroups: {})", sh.lock().map(|m| m.cgroups).unwrap_or(false));
    for s in listener.incoming().flatten() {
        let sh2 = sh.clone();
        std::thread::spawn(move || serve_client(sh2, s));
    }
    std::process::exit(0)
}

pub fn request(flags: &[&str], verb: &str, names: &[String]) -> std::io::Result<(String, i32)> {
    let mut s = UnixStream::connect(sock())?;
    let mut line = flags.join(",");
    line.push(SEP);
    line.push_str(verb);
    for n in names {
        line.push(SEP);
        line.push_str(n);
    }
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    let (body, code) = match out.rfind(&format!("{SEP}EXIT ")) {
        Some(i) => (out[..i].to_string(), out[i + 6..].trim().parse().unwrap_or(1)),
        None => (out, 1),
    };
    Ok((body, code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_status_words() {
        assert!(describe_status(0).0);
        assert_eq!(describe_status(1 << 8).1, "code=exited, status=1/FAILURE");
        assert_eq!(describe_status(9).2, "signal");
        assert_eq!(human(5 * 1048576), "5.0M");
    }
}

#[cfg(test)]
mod fresh_run_tests {
    use super::*;

    #[test]
    fn box_run_is_emptied_once_per_boot() {
        let d = std::env::temp_dir().join(format!("fsvc-run-{}", std::process::id()));
        fs::create_dir_all(d.join("user/1000")).unwrap();
        fs::create_dir_all(d.join("lock")).unwrap();
        fs::write(d.join("lactd.sock"), "").unwrap();
        fs::write(d.join("favor-svc.sock"), "").unwrap();
        fresh_box_run(&d, "boot-a\n");
        assert!(d.join("favor-svc.sock").exists());
        assert!(!d.join("lactd.sock").exists() && !d.join("lock").exists());
        assert!(d.join("user/1000").is_dir());
        // Same boot: a socket of a running service is left alone.
        fs::write(d.join("lactd.sock"), "").unwrap();
        fresh_box_run(&d, "boot-a");
        assert!(d.join("lactd.sock").exists());
        fresh_box_run(&d, "boot-b");
        assert!(!d.join("lactd.sock").exists());
        let _ = fs::remove_dir_all(&d);
    }
}
