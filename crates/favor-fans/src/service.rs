//! `favor-fans --service`, run by favor-init as root: two processes. The worker steers the fans.
//! The guard does nothing but watch it: when the worker dies or hangs, the guard gives every fan
//! back to the board, from the note the worker writes before it takes one.
//!
//! In a profile of the board's own nothing is polled and nothing is written. In sleep the fans
//! are the board's matter: it stops them or keeps the last speed, and after it they are set anew.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use favor_sys::power::{self, PowerBackend, PowerMode};

use crate::engine::{Engine, Note, Outside};
use crate::hw::{Fan, Reading, Sensor, Sys};
use crate::{Ability, Failure, Request, State, SOCKET};

const NOTE: &str = "/run/favor-fansd.note";
/// A worker that holds fans and says nothing for so long hangs.
const HANGS: Duration = Duration::from_secs(15);

fn root_only() -> std::io::Result<()> {
    // SAFETY: always safe.
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the service runs as root"))
}

/// Gives back what the note names. `well`: the service was stopped on purpose, and everything
/// becomes as it was; else what is safest with nobody watching.
fn give_back(note: &Path, well: bool) {
    let Ok(text) = std::fs::read(note) else { return };
    for (as_was, safest) in serde_json::from_slice::<Note>(&text).unwrap_or_default() {
        if !(if well { &as_was } else { &safest }).give() {
            safest.give();
        }
    }
    let _ = std::fs::remove_file(note);
}

/// Signals that stop the guard, as something to poll.
fn stops() -> std::io::Result<OwnedFd> {
    // SAFETY: a zeroed set, filled before use; the new descriptor is owned here.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC);
        if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(OwnedFd::from_raw_fd(fd)) }
    }
}

pub fn guard() -> std::io::Result<()> {
    root_only()?;
    // Left by a guard that was killed.
    give_back(Path::new(NOTE), false);
    let me = std::env::current_exe()?;
    guard_over(|| {
        let mut c = Command::new(&me);
        c.arg("--worker");
        c
    }, Path::new(NOTE), &stops()?, HANGS)
}

fn guard_over(worker: impl Fn() -> Command, note: &Path, stop: &OwnedFd, hangs: Duration) -> std::io::Result<()> {
    let mut pause = Duration::from_secs(1);
    loop {
        let mut child = worker().stdin(Stdio::null()).stdout(Stdio::piped()).spawn()?;
        let mut beats = child.stdout.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
        let started = Instant::now();
        let mut holds = false;
        loop {
            let mut p = [
                libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: beats.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            // This clock stands still in sleep: waking is no hang.
            // SAFETY: two valid entries.
            let n = unsafe { libc::poll(p.as_mut_ptr(), 2, if holds { hangs.as_millis() as i32 } else { -1 }) };
            if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if p[0].revents != 0 {
                let _ = child.kill();
                let _ = child.wait();
                give_back(note, true);
                return Ok(());
            }
            let mut buf = [0u8; 256];
            if n > 0 {
                if let Ok(n @ 1..) = beats.read(&mut buf) {
                    holds = buf[n - 1] == b'h';
                    continue;
                }
            }
            eprintln!("[favor-fans] the worker {}: fans go back to the board", if n == 0 { "hangs" } else { "is gone" });
            let _ = child.kill();
            // First the fans: a worker stuck in the kernel may take its time to die.
            give_back(note, false);
            let _ = child.wait();
            // What it still wrote at the end.
            give_back(note, false);
            break;
        }
        pause = if started.elapsed() > Duration::from_secs(60) { Duration::from_secs(1) } else { (pause * 2).min(Duration::from_secs(60)) };
        let mut p = libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid entry.
        if unsafe { libc::poll(&mut p, 1, pause.as_millis() as i32) } > 0 {
            return Ok(());
        }
    }
}

/// What `nvidia-smi` tells, asked only while somebody wants to know.
#[derive(Default)]
struct Nvidia {
    known: HashMap<String, (Instant, f32)>,
    wanted: HashMap<String, Instant>,
    runs: bool,
}

struct Real {
    nvidia: Arc<Mutex<Nvidia>>,
}

fn nvidia_smi(place: &str) -> Option<f32> {
    let out = Command::new("nvidia-smi")
        .args(["-i", place, "--query-gpu=temperature.gpu", "--format=csv,noheader,nounits"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok().filter(|t| (1.0..130.0).contains(t))
}

fn ask_nvidia(shared: &Mutex<Nvidia>) {
    loop {
        let places: Vec<String> = {
            let Ok(mut n) = shared.lock() else { return };
            n.wanted.retain(|_, at| at.elapsed() < Duration::from_secs(10));
            if n.wanted.is_empty() {
                n.runs = false;
                return;
            }
            n.wanted.keys().cloned().collect()
        };
        for p in places {
            let told = nvidia_smi(&p);
            if let (Some(t), Ok(mut n)) = (told, shared.lock()) {
                n.known.insert(p, (Instant::now(), t));
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

impl Outside for Real {
    fn mode(&self) -> Option<PowerMode> {
        let (mode, backend, _) = power::probe_power_profile();
        (backend != PowerBackend::None).then_some(mode)
    }

    fn nvidia(&self, s: &Sensor) -> Reading {
        let place = s.id.trim_start_matches("nvidia@").to_string();
        let Ok(mut n) = self.nvidia.lock() else { return Reading::Lost };
        let known = n.known.get(&place).filter(|k| k.0.elapsed() < Duration::from_secs(10)).map_or(Reading::Lost, |k| Reading::Hot(k.1));
        n.wanted.insert(place, Instant::now());
        if !std::mem::replace(&mut n.runs, true) {
            let shared = self.nvidia.clone();
            std::thread::spawn(move || ask_nvidia(&shared));
        }
        known
    }
}

/// The chips of boards that steer fans, from the most common. They sit on a bus that cannot be
/// asked what is there, so no driver is loaded by itself: each looks for its own chips and leaves
/// when there are none.
const BOARD_CHIPS: [&str; 13] = ["nct6775", "it87", "nct6683", "f71882fg", "w83627ehf", "f71805f", "sch5627", "sch5636", "w83627hf", "dme1737", "smsc47m1", "pc87427", "vt1211"];

/// Laptops have fans of their firmware and drivers that are found by the model.
fn portable(sys: &Sys) -> bool {
    let kind = crate::hw::number(&sys.0.join("class/dmi/id/chassis_type"));
    matches!(kind, None | Some(8..=11 | 14 | 30..=32))
}

fn load_drivers(sys: &Sys) {
    let steered = |f: &Fan| f.control.ability() == Ability::Speed;
    if cfg!(not(target_arch = "x86_64")) || portable(sys) || crate::hw::scan(sys).fans.iter().any(steered) {
        return;
    }
    for name in BOARD_CHIPS {
        let ok = Command::new("modprobe").args(["-q", name]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        // A driver may stay loaded without a chip: only a fan counts.
        if ok && crate::hw::scan(sys).fans.iter().any(steered) {
            eprintln!("[favor-fans] {name}");
            return;
        }
    }
}

/// Root and the person this session belongs to.
fn may_ask(uid: u32) -> bool {
    uid == 0 || uid == favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1)
}

fn peer(s: &UnixStream) -> Option<u32> {
    // SAFETY: a zeroed ucred of the size passed along.
    unsafe {
        let mut c: libc::ucred = std::mem::zeroed();
        let mut n = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, std::ptr::addr_of_mut!(c).cast(), &mut n);
        (r == 0).then_some(c.uid)
    }
}

fn clock(c: libc::clockid_t) -> Duration {
    // SAFETY: a zeroed timespec.
    unsafe {
        let mut t: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(c, &mut t);
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    }
}

/// How long the computer has slept since it was started.
fn slept() -> Duration {
    clock(libc::CLOCK_BOOTTIME).saturating_sub(clock(libc::CLOCK_MONOTONIC))
}

fn now() -> Duration {
    clock(libc::CLOCK_MONOTONIC)
}

fn talk<O: Outside>(e: &mut Engine<O>, mut s: UnixStream, allowed: fn(u32) -> bool) {
    // Requests are answered one after another: nobody may hold the fans up for long.
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    // Read in any case: closing with something unread would lose the answer.
    let mut line = String::new();
    let read = BufReader::new((&s).take(64 * 1024)).read_line(&mut line);
    let req = read.ok().and_then(|_| serde_json::from_str::<Request>(&line).ok());
    let answer: Result<State, Failure> = match req {
        _ if !peer(&s).is_some_and(allowed) => Err(Failure::Denied),
        Some(req) => e.answer(req, now()),
        None => Err(Failure::BadRequest),
    };
    if let Ok(mut line) = serde_json::to_string(&answer) {
        line.push('\n');
        let _ = s.write_all(line.as_bytes());
    }
}

pub fn work() -> std::io::Result<()> {
    root_only()?;
    let sys = Sys::default();
    load_drivers(&sys);
    let _ = std::fs::remove_file(SOCKET);
    let socket = favor_config::sock::bind_private(Path::new(SOCKET))?;
    // Anyone may ask; the service looks who it is.
    std::fs::set_permissions(SOCKET, std::fs::Permissions::from_mode(0o666))?;
    let mut e = Engine::new(&favor_config::favor_root(), sys, Path::new(NOTE), Real { nvidia: Arc::default() });
    serve(&mut e, &socket, std::io::stdout())
}

/// `beats` tells the guard that all is well: `h` while fans are held, `i` before resting.
fn serve<O: Outside>(e: &mut Engine<O>, socket: &UnixListener, mut beats: impl Write) -> std::io::Result<()> {
    socket.set_nonblocking(true)?;
    let mut asleep = slept();
    let (mut ticked, mut followed) = (Duration::ZERO, Duration::ZERO);
    let second = Duration::from_secs(1);
    loop {
        let woke = slept();
        if woke > asleep + second {
            e.woke();
        }
        asleep = woke;
        let t = now();
        if t.saturating_sub(followed) >= 5 * second {
            followed = t;
            e.follow();
        }
        if e.works() && t.saturating_sub(ticked) >= second {
            ticked = t;
            // Said before the first fan is taken.
            if beats.write_all(b"h").and_then(|()| beats.flush()).is_err() {
                e.give_all();
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            e.tick(t);
        }
        let wait = if e.works() {
            (ticked + second).saturating_sub(now()).as_millis() as i32 + 1
        } else {
            if beats.write_all(b"i").and_then(|()| beats.flush()).is_err() {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            if e.config.follow_power { 5000 } else { -1 }
        };
        let mut p = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid entry.
        if unsafe { libc::poll(&mut p, 1, wait) } < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                e.give_all();
                return Err(err);
            }
        }
        if let Ok((s, _)) = socket.accept() {
            // A request may take fans, too.
            let _ = beats.write_all(b"h").and_then(|()| beats.flush());
            talk(e, s, may_ask);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::Desk;
    use crate::hw::Back;
    use crate::AUTO;

    fn note(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let (note, pwm) = (dir.join("note"), dir.join("pwm1_enable"));
        std::fs::write(&pwm, "1").unwrap();
        let back = |v: &str| Back { automatic: true, writes: vec![(pwm.clone(), v.into())] };
        std::fs::write(&note, serde_json::to_vec(&vec![(back("5"), back("2"))]).unwrap()).unwrap();
        (note, pwm)
    }

    fn sh(script: &str) -> impl Fn() -> Command + '_ {
        move || {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c
        }
    }

    /// Runs the guard until it was `done`, then stops it as favor-init does.
    fn guarded(script: &'static str, note: std::path::PathBuf, done: impl Fn() -> bool) {
        let (stop, end) = UnixStream::pair().unwrap();
        let g = std::thread::spawn(move || guard_over(sh(script), &note, &OwnedFd::from(stop), Duration::from_millis(400)));
        let start = Instant::now();
        while !done() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(end);
        g.join().unwrap().unwrap();
    }

    #[test]
    fn the_guard_gives_the_fans_back() {
        let value = |p: &Path| std::fs::read_to_string(p).unwrap();
        // The worker dies, hangs, or is stopped on purpose.
        for (script, want) in [("printf h; exec sleep 0.1", "2"), ("printf h; exec sleep 100", "2"), ("while printf h; do sleep 0.1; done", "5")] {
            let t = tempfile::tempdir().unwrap();
            let (note, pwm) = note(t.path());
            let (seen, start) = (pwm.clone(), Instant::now());
            guarded(script, note.clone(), move || value(&seen) != "1" || (want == "5" && start.elapsed() > Duration::from_secs(1)));
            assert_eq!(value(&pwm), want, "{script}");
            assert!(!note.exists());
        }
    }

    #[test]
    fn the_window_gets_its_answer_through_the_socket() {
        // SAFETY: always safe.
        if !may_ask(unsafe { libc::geteuid() }) {
            return; // built by somebody who is not the person of a session
        }
        let mut d = Desk::new();
        let path = d.f.0.path().join("s.sock");
        let socket = favor_config::sock::bind_private(&path).unwrap();
        let at = path.to_str().unwrap().to_string();
        std::thread::spawn(move || serve(&mut d.e, &socket, std::io::sink()));
        let s = crate::ask_at(&at, &Request::State).unwrap();
        assert_eq!((s.config.active.as_str(), s.fans.len(), s.cpu), (AUTO, 2, Some(40.0)));
        assert!(crate::ask_at(&at, &Request::Use("quiet".into())).unwrap().fans.iter().all(|f| f.held));
        assert_eq!(crate::ask_at(&at, &Request::Use("no".into())), Err(Failure::BadRequest));
        assert_eq!(crate::ask_at("/nonexistent/socket", &Request::State), Err(Failure::NoService));
    }

    #[test]
    fn only_people_it_knows() {
        let mut d = Desk::new();
        let mut say = |text: &str, allowed: fn(u32) -> bool| {
            let (mut a, b) = UnixStream::pair().unwrap();
            a.write_all(text.as_bytes()).unwrap();
            talk(&mut d.e, b, allowed);
            let mut out = String::new();
            a.read_to_string(&mut out).unwrap();
            serde_json::from_str::<Result<State, Failure>>(&out).unwrap()
        };
        assert_eq!(say("{\"use\":\"quiet\"}\n", |_| false), Err(Failure::Denied));
        assert_eq!(say("{\"set\":{\"fan\":\"/etc/passwd\"}}\n", |_| true), Err(Failure::BadRequest));
        assert!(say("\"state\"\n", |_| true).unwrap().fans.iter().all(|f| !f.held));
    }

    #[test]
    fn a_worker_whose_guard_is_gone_lets_go() {
        struct Gone;
        impl Write for Gone {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut d = Desk::new();
        d.e.answer(Request::Use("normal".into()), Duration::from_secs(1)).unwrap();
        let socket = favor_config::sock::bind_private(&d.f.0.path().join("s")).unwrap();
        assert!(serve(&mut d.e, &socket, Gone).is_err());
        assert!(d.e.config.active == "normal" && !d.f.0.path().join("note").exists());
    }
}
