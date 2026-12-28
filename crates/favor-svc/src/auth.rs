//! Who may manage services. Root may; anybody may look. A program of the person at this desktop
//! may too, once they agreed in the administrator's prompt (`favor-admin confirm-service`):
//! what polkit does on other systems. The consent is for one program and one service.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const KEEP: Duration = Duration::from_secs(300);
/// After a refusal the same program does not bring the prompt back at once.
const REFUSED: Duration = Duration::from_secs(20);
const ANSWER: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caller {
    pub uid: u32,
    pub pid: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Need {
    Nothing,
    /// The person at this desktop or root (logs, rereading unit files).
    Person,
    Consent,
    Root,
}

pub fn need(verb: &str) -> Need {
    match verb {
        "is-active" | "is-failed" | "is-enabled" | "list-units" | "list-unit-files" => Need::Nothing,
        "status" | "daemon-reload" | "daemon-reexec" => Need::Person,
        "start" | "stop" | "restart" | "force-reload" | "try-restart" | "condrestart" | "reload" | "reload-or-restart" | "enable"
        | "disable" | "reset-failed" => Need::Consent,
        _ => Need::Root,
    }
}

type Key = (u32, u64, String);
static ANSWERS: Mutex<Option<HashMap<Key, (bool, Instant)>>> = Mutex::new(None);
/// One prompt at a time.
static PROMPT: Mutex<()> = Mutex::new(());

/// Start time of a process: a reused process id is another program.
fn started(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    s.rsplit(')').next().and_then(|r| r.split_whitespace().nth(19)).and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn remembered(m: &HashMap<Key, (bool, Instant)>, pid: u32, start: u64, names: &[String], now: Instant) -> Option<bool> {
    let one = |n: &String| {
        let (yes, at) = m.get(&(pid, start, n.clone()))?;
        (now.duration_since(*at) < if *yes { KEEP } else { REFUSED }).then_some(*yes)
    };
    let all: Vec<Option<bool>> = names.iter().map(one).collect();
    if all.contains(&Some(false)) {
        return Some(false);
    }
    (!all.is_empty() && all.iter().all(|a| *a == Some(true))).then_some(true)
}

/// May `who` run `verb` on the services? Waits for the person's answer when it is needed.
pub fn allowed(who: Caller, verb: &str, names: &[String], may_ask: bool) -> bool {
    let person = who.uid == favor_config::SESSION_UID;
    match need(verb) {
        _ if who.uid == 0 => return true,
        Need::Nothing => return true,
        Need::Person => return person,
        Need::Root => return false,
        Need::Consent if !person || names.is_empty() => return false,
        Need::Consent => {}
    }
    let start = started(who.pid);
    let known = || ANSWERS.lock().ok().and_then(|a| remembered(a.as_ref()?, who.pid, start, names, Instant::now()));
    if let Some(a) = known() {
        return a;
    }
    if !may_ask || start == 0 {
        return false;
    }
    let Ok(_one) = PROMPT.lock() else { return false };
    if let Some(a) = known() {
        return a;
    }
    let yes = ask(who, verb, names);
    if let Ok(mut a) = ANSWERS.lock() {
        let m = a.get_or_insert_with(HashMap::new);
        m.retain(|_, (_, at)| at.elapsed() < KEEP);
        for n in names {
            m.insert((who.pid, start, n.clone()), (yes, Instant::now()));
        }
    }
    yes
}

fn ask(who: Caller, verb: &str, names: &[String]) -> bool {
    // The file a program runs from, as seen by it; its own idea of its name is not trusted.
    let exe = std::fs::read_link(format!("/proc/{}/exe", who.pid)).map(|p| p.display().to_string()).unwrap_or_default();
    let mut c = Command::new("/usr/bin/favor-admin");
    if let Some(p) = std::env::var_os("FAVOR_ADMIN") {
        c = Command::new(p);
    }
    c.args(["confirm-service", &who.uid.to_string(), &exe, verb, "--"]).args(names);
    for (k, v) in [("XDG_RUNTIME_DIR", "/run/user/0"), ("WAYLAND_DISPLAY", "favor-0")] {
        if std::env::var_os(k).is_none() {
            c.env(k, v);
        }
    }
    // The answer comes as text: the supervisor collects every child of this process, its exit
    // code may be gone before it is read here.
    let Ok(mut child) = c.env_remove("DISPLAY").stdin(Stdio::null()).stdout(Stdio::piped()).spawn() else { return false };
    let Some(mut out) = child.stdout.take() else { return false };
    let mut p = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&out), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd, the descriptor is open for as long as `out`.
    if unsafe { libc::poll(&mut p, 1, ANSWER.as_millis() as i32) } <= 0 {
        let _ = child.kill();
        return false;
    }
    let mut said = [0u8; 4];
    std::io::Read::read(&mut out, &mut said).is_ok_and(|n| &said[..n] == b"yes\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looking_is_free_changing_is_not() {
        let nobody = Caller { uid: 65534, pid: 1 };
        let person = Caller { uid: favor_config::SESSION_UID, pid: std::process::id() };
        let n = ["x".to_string()];
        assert!(allowed(nobody, "is-active", &n, true));
        assert!(!allowed(nobody, "start", &n, true));
        assert!(!allowed(nobody, "status", &n, true));
        assert!(allowed(person, "status", &n, true));
        assert!(!allowed(person, "start", &n, false));
        assert!(!allowed(person, "show-environment", &[], true));
        assert!(!allowed(person, "reset-failed", &[], true));
        assert!(allowed(Caller { uid: 0, pid: 1 }, "start", &n, false));
    }

    #[test]
    fn consent_is_for_one_program_and_service() {
        let t = Instant::now();
        let (a, b) = ("a".to_string(), "b".to_string());
        let m = HashMap::from([((5, 7, a.clone()), (true, t)), ((5, 7, b.clone()), (false, t))]);
        assert_eq!(remembered(&m, 5, 7, &[a.clone()], t), Some(true));
        assert_eq!(remembered(&m, 5, 8, &[a.clone()], t), None);
        assert_eq!(remembered(&m, 6, 7, &[a.clone()], t), None);
        assert_eq!(remembered(&m, 5, 7, &[a.clone(), b.clone()], t), Some(false));
        assert_eq!(remembered(&m, 5, 7, &[a.clone(), "c".into()], t), None);
        assert_eq!(remembered(&m, 5, 7, &[b], t + REFUSED), None);
        assert_eq!(remembered(&m, 5, 7, &[a], t + KEEP), None);
    }
}
