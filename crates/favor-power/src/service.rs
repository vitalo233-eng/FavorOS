//! `favor-power --service`, run by favor-init as root: keeps the charge limit (firmware forgets it
//! in sleep, and a battery may be changed) and switches the power mode with the charger.
//!
//! The mode the person chose stays saved. What the service sets is temporary: it is set once
//! when the charger or the charge changes, so a choice made after that is not fought.
//!
//! It also keeps what was chosen for the processor (see `cpu`), and lets a tablet get as warm as the game
//! mode of its maker does (see `heat`).
//!
//! With the battery empty it turns the device off properly, whoever is signed in or nobody.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use favor_config::cpu_tuning::Priority;
use favor_config::power_tuning::{PowerTuningConfig, EMPTY_BATTERY_PCT, LOW_BATTERY_PCT};
use favor_config::PowerProfile;
use favor_sys::power::{self, BatteryState, PowerBackend, PowerMode};

use crate::cpu::Processor;
use crate::heat::{self, Heat};
use crate::share::{First, Seen, Share};
use crate::hw::{LimitError, LimitKind, Sys};
use crate::{Failure, Request, State, LIMITS};

/// Between the battery found empty and the end: a charger can still be plugged in, and a gauge that
/// was wrong for a moment does no harm.
const LAST_CALL: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// Somebody changes the files of the processor one after another: not fought at every one.
const SETTLED: Duration = Duration::from_secs(1);
/// How the processor was before the first change since the start.
const CPU_BEFORE: &str = "/run/favor-powerd-cpu.json";
/// The everyday temperature thresholds of the board.
const HEAT_BEFORE: &str = "/run/favor-powerd-heat.json";

/// The power modes of the computer, or made-up ones in tests.
pub trait Modes {
    fn exist(&self) -> bool;
    fn now(&self) -> PowerMode;
    /// The mode the person chose.
    fn saved(&self) -> Option<PowerMode>;
    /// Sets a mode without saving it.
    fn set(&mut self, m: PowerMode) -> bool;
    /// Sets a mode and saves it: the choice of the person.
    fn choose(&mut self, m: PowerMode) -> bool;
}

struct Real;

impl Modes for Real {
    fn exist(&self) -> bool {
        power::probe_power_profile().1 != PowerBackend::None
    }
    fn now(&self) -> PowerMode {
        power::probe_power_profile().0
    }
    fn saved(&self) -> Option<PowerMode> {
        power::saved_power_mode()
    }
    fn set(&mut self, m: PowerMode) -> bool {
        // The governor does not tell every mode: programs read it here.
        let told = if self.saved() == Some(m) { std::fs::remove_file(power::PASSING_MODE).or(Ok(())) } else { std::fs::write(power::PASSING_MODE, power::saved_mode_name(m)) };
        if let Err::<(), std::io::Error>(e) = told {
            eprintln!("[favor-power] the mode: {e}");
        }
        power::apply_power_mode(m).inspect_err(|e| eprintln!("[favor-power] {e}")).is_ok()
    }
    fn choose(&mut self, m: PowerMode) -> bool {
        power::set_power_mode(m).inspect_err(|e| eprintln!("[favor-power] {e}")).is_ok()
    }
}

fn mode(p: PowerProfile) -> PowerMode {
    match p {
        PowerProfile::PowerSaver => PowerMode::PowerSaver,
        PowerProfile::Balanced => PowerMode::Balanced,
        PowerProfile::Performance => PowerMode::Performance,
    }
}

pub struct Service<M> {
    root: PathBuf,
    sys: Sys,
    modes: M,
    config: PowerTuningConfig,
    /// The mode set by the service and the one before it.
    ours: Option<(PowerMode, PowerMode)>,
    low: bool,
    /// The firmware refused this limit: it is not asked again and again.
    refused: Option<u8>,
    /// The highest charge seen.
    top: u8,
    /// Since when the battery is empty, by a clock that goes on in sleep.
    empty_since: Option<Duration>,
    cpu: Processor,
    heat: Heat,
    eager: crate::eager::Eager,
    share: Share,
}

impl<M: Modes> Service<M> {
    pub fn new(root: &Path, sys: Sys, modes: M, cpu: Processor, heat: Heat) -> Self {
        Self { cpu, heat, eager: Default::default(), share: Share::default(), root: root.into(), sys, modes, config: PowerTuningConfig::load(root), ours: None, low: false, refused: None, top: 0, empty_since: None }
    }

    fn wanted(&mut self) -> Option<PowerMode> {
        let bat = self.sys.battery()?;
        if self.sys.on_ac() {
            self.low = false;
            return None;
        }
        // Left again only a little above, or it would switch back and forth at the border.
        self.low = bat.percent <= LOW_BATTERY_PCT || (self.low && bat.percent <= LOW_BATTERY_PCT + 5);
        if self.low && self.config.low_battery_saver {
            return Some(PowerMode::PowerSaver);
        }
        self.config.auto_ac_battery_switch.then(|| mode(self.config.battery_profile))
    }

    /// Is it time to turn off? `now` counts sleep too.
    fn runs_out(&mut self, now: Duration) -> bool {
        let empty = self.sys.battery().is_some_and(|b| {
            self.top = self.top.max(b.percent);
            // A charger too weak for the device does not save it. A dead battery that has shown
            // nothing all along is no reason to turn off a computer on the mains.
            let drains = !self.sys.on_ac() || (b.state == BatteryState::Discharging && self.top > b.percent);
            b.percent <= EMPTY_BATTERY_PCT && drains
        });
        if !empty {
            self.empty_since = None;
            return false;
        }
        now.saturating_sub(*self.empty_since.get_or_insert(now)) >= LAST_CALL
    }

    /// Something may have changed: the charger, the charge, the settings.
    pub fn look(&mut self) {
        let wanted = self.wanted();
        if wanted != self.ours.map(|(m, _)| m) {
            let before = self.ours.map_or_else(|| self.modes.now(), |(_, b)| b);
            match wanted {
                Some(m) => {
                    self.modes.set(m);
                    self.ours = Some((m, before));
                }
                None => {
                    let back = self.modes.saved().unwrap_or(before);
                    self.modes.set(back);
                    self.ours = None;
                }
            }
        }
        let pct = self.config.charge_limit_pct;
        if self.config.charge_limit_chosen && self.refused != Some(pct) && !self.sys.keeps(pct) && self.sys.limit_kind() != LimitKind::None {
            self.refused = self.sys.set_limit(pct).is_err().then_some(pct);
        }
        // After the mode: it may have written over a choice made for the processor.
        self.follow_mode();
    }

    fn follow_mode(&mut self) {
        let by_load = power::by_load() != power::ByLoad::No;
        let mode = if by_load || self.heat.exists() { self.modes.now() } else { PowerMode::Balanced };
        let strength = self.cpu.strength(mode);
        let first = match self.cpu.priority() {
            _ if !by_load || strength == PowerMode::PowerSaver => None,
            Some(Priority::Graphics) => Some(First::Graphics),
            Some(Priority::Processor) => Some(First::Processor),
            // In the middle mode the processor is calm as it is.
            None => (strength == PowerMode::Performance).then_some(First::Auto),
        };
        let mut seen = |f| if f == First::Processor { self.cpu.hottest() } else { self.cpu.graphics() }.map(|(is, limit, top)| (f, Seen::of(is, limit, top)));
        match first.and_then(&mut seen) {
            Some((f, seen)) => self.share.look(f, seen, clock(libc::CLOCK_BOOTTIME)),
            None => self.share.forget(),
        }
        let cap = self.share.cap();
        self.cpu.caps = if first == Some(First::Processor) { (None, cap) } else { (cap, None) };
        self.cpu.look(mode);
        if self.heat.exists() {
            self.heat.look(strength);
        }
        if by_load {
            // A processor that has to yield does not run ahead of its load.
            self.eager.set(first == Some(First::Processor) || (strength == PowerMode::Performance && self.cpu.caps.0.is_none()));
        }
    }

    /// The files that tell of a change made by another program.
    fn watched(&self) -> Vec<PathBuf> {
        let mut files = self.cpu.watched();
        // The power mode is switched past the service.
        if self.heat.exists() || power::by_load() != power::ByLoad::No {
            files.extend(self.cpu.governors().into_iter().filter(|g| !files.contains(g)).collect::<Vec<_>>());
        }
        files
    }

    pub fn answer_cpu(&mut self, req: &crate::cpu::CpuRequest) -> Result<crate::cpu::CpuState, Failure> {
        let (answer, mode_decides) = self.cpu.answer(req);
        if mode_decides {
            if let Some(m) = self.ours.map(|(m, _)| m).or_else(|| self.modes.saved()) {
                self.modes.set(m);
            }
        }
        if answer.is_ok() && !matches!(req, crate::cpu::CpuRequest::State | crate::cpu::CpuRequest::Live) {
            self.follow_mode();
        }
        answer
    }

    /// After sleep, or with another battery: a refused limit is worth another try.
    pub fn look_anew(&mut self) {
        self.refused = None;
        self.look();
    }

    pub fn state(&self) -> State {
        State {
            limit_kind: self.sys.limit_kind(),
            limit: self.sys.limit(),
            protects: self.sys.protects(),
            modes: self.modes.exist(),
            config: self.config.clone(),
        }
    }

    pub fn answer(&mut self, req: &Request) -> Result<State, Failure> {
        let mut new = self.config.clone();
        match req {
            Request::State => return Ok(self.state()),
            Request::Limit(pct) => {
                if !LIMITS.contains(pct) {
                    return Err(Failure::BadRequest);
                }
                let was = self.sys.limit();
                if let Err(e) = self.sys.set_limit(*pct) {
                    // Half of a refused change is not left behind.
                    if let Some(was) = was {
                        let _ = self.sys.set_limit(was);
                    }
                    return Err(match e {
                        LimitError::Unsupported => Failure::Unsupported,
                        LimitError::Refused => Failure::Refused,
                    });
                }
                self.refused = None;
                new.charge_limit_pct = *pct;
                new.charge_limit_chosen = true;
            }
            Request::OnBattery(p) => {
                new.auto_ac_battery_switch = p.is_some();
                new.battery_profile = p.unwrap_or(new.battery_profile);
            }
            Request::LowSaver(on) => new.low_battery_saver = *on,
            Request::Mode(p) => {
                if !self.modes.choose(mode(*p)) {
                    return Err(Failure::Refused);
                }
            }
            // Has an answer of its own.
            Request::Cpu(_) => return Err(Failure::BadRequest),
        }
        if new != self.config {
            if let Err(e) = new.save(&self.root) {
                eprintln!("[favor-power] settings: {e}");
                self.look();
                return Err(Failure::NotSaved);
            }
            self.config = new;
        }
        self.look();
        Ok(self.state())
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

fn talk<M: Modes>(sv: &mut Service<M>, mut s: UnixStream, allowed: fn(u32) -> bool) {
    // Requests are answered one after another: nobody may hold the others up for long.
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    // Read in any case: closing with something unread would lose the answer.
    let mut line = String::new();
    let read = BufReader::new((&s).take(4096)).read_line(&mut line);
    let req = read.ok().and_then(|_| serde_json::from_str::<Request>(&line).ok());
    let answer = match req {
        _ if !peer(&s).is_some_and(allowed) => serde_json::to_string(&Err::<State, _>(Failure::Denied)),
        Some(Request::Cpu(req)) => serde_json::to_string(&sv.answer_cpu(&req)),
        Some(req) => serde_json::to_string(&sv.answer(&req)),
        None => serde_json::to_string(&Err::<State, _>(Failure::BadRequest)),
    };
    if let Ok(mut line) = answer {
        line.push('\n');
        let _ = s.write_all(line.as_bytes());
    }
}

/// Messages of the kernel about devices.
pub(crate) fn uevents() -> Option<OwnedFd> {
    // SAFETY: plain libc calls on a descriptor owned here and a zeroed address.
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, libc::NETLINK_KOBJECT_UEVENT);
        if fd < 0 {
            return None;
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mut a: libc::sockaddr_nl = std::mem::zeroed();
        a.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        a.nl_groups = 1;
        let ok = libc::bind(fd.as_raw_fd(), std::ptr::addr_of!(a).cast(), std::mem::size_of_val(&a) as libc::socklen_t) == 0;
        ok.then_some(fd)
    }
}

/// Reads all waiting messages: is one about a power supply or a core of the processor, and is one
/// of those a new device?
fn power_news(fd: &OwnedFd) -> (bool, bool) {
    let (mut any, mut new) = (false, false);
    let mut buf = [0u8; 8192];
    loop {
        // SAFETY: the buffer and its length.
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            // Too many at once: some were lost.
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOBUFS) {
                any = true;
                continue;
            }
            return (any, new);
        }
        let m = &buf[..n as usize];
        if m.split(|b| *b == 0).any(|f| f == b"SUBSYSTEM=power_supply" || f == b"SUBSYSTEM=cpu") {
            any = true;
            new |= m.starts_with(b"add@") || m.starts_with(b"online@");
        }
    }
}

/// Tells when another program has written to one of these files.
#[derive(Default)]
struct Writes {
    fd: Option<OwnedFd>,
    files: Vec<PathBuf>,
}

impl Writes {
    /// `anew`: the files may be others by the same names (a core that was away).
    fn follow(&mut self, files: Vec<PathBuf>, anew: bool) {
        if files == self.files && !anew {
            return;
        }
        self.fd = None;
        self.files = files;
        if self.files.is_empty() {
            return;
        }
        // SAFETY: a new descriptor is owned here; the names end with a zero.
        unsafe {
            let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
            if fd < 0 {
                return;
            }
            let fd = OwnedFd::from_raw_fd(fd);
            for f in &self.files {
                if let Ok(name) = std::ffi::CString::new(f.as_os_str().as_encoded_bytes()) {
                    libc::inotify_add_watch(fd.as_raw_fd(), name.as_ptr(), libc::IN_CLOSE_WRITE);
                }
            }
            self.fd = Some(fd);
        }
    }

    fn any(&self) -> bool {
        let Some(fd) = &self.fd else { return false };
        let mut any = false;
        let mut buf = [0u8; 4096];
        // SAFETY: the buffer and its length.
        while unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {
            any = true;
        }
        any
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

/// A timer that goes on in sleep: due then, it rings at once after it, or ends the sleep.
struct Timer(Option<OwnedFd>);

impl Timer {
    fn new(wakes: bool) -> Self {
        let c = if wakes { libc::CLOCK_BOOTTIME_ALARM } else { libc::CLOCK_BOOTTIME };
        // SAFETY: a new descriptor is owned here.
        unsafe {
            let fd = libc::timerfd_create(c, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK);
            Self((fd >= 0).then(|| OwnedFd::from_raw_fd(fd)))
        }
    }

    /// Rings once after `time`; a ring that nobody has heard is forgotten.
    fn set(&self, time: Option<Duration>) {
        let Some(fd) = &self.0 else { return };
        // SAFETY: a zeroed value stops the timer.
        unsafe {
            let mut t: libc::itimerspec = std::mem::zeroed();
            t.it_value.tv_sec = time.map_or(0, |t| t.as_secs() as _);
            libc::timerfd_settime(fd.as_raw_fd(), 0, &t, std::ptr::null_mut());
        }
    }

    fn poll(&self) -> libc::pollfd {
        libc::pollfd { fd: self.0.as_ref().map_or(-1, |f| f.as_raw_fd()), events: libc::POLLIN, revents: 0 }
    }
}

pub fn run() -> std::io::Result<()> {
    // SAFETY: always safe.
    if unsafe { libc::geteuid() } != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the service runs as root"));
    }
    let _ = std::fs::remove_file(crate::SOCKET);
    let socket = favor_config::sock::bind_private(Path::new(crate::SOCKET))?;
    // Anyone may ask; the service looks who it is.
    std::fs::set_permissions(crate::SOCKET, std::fs::Permissions::from_mode(0o666))?;
    let root = favor_config::favor_root();
    let mut cpu = Processor::new(&root, favor_sys::cpu::Root::default(), Path::new(CPU_BEFORE));
    cpu.start();
    let heat = Heat::new(&Sys::default(), &favor_sys::phone_boot::compatible(), Path::new(HEAT_BEFORE));
    let mut sv = Service::new(&root, Sys::default(), Real, cpu, heat);
    let news = uevents();
    serve(&mut sv, &socket, news.as_ref())
}

fn serve<M: Modes>(sv: &mut Service<M>, socket: &UnixListener, news: Option<&OwnedFd>) -> std::io::Result<()> {
    socket.set_nonblocking(true)?;
    let mut asleep = slept();
    let (look, last_call) = (Timer::new(false), Timer::new(true));
    let mut writes = Writes::default();
    sv.look();
    // Another program wrote to a file of the processor, and it was not looked at yet.
    let mut written = false;
    let mut anew = false;
    loop {
        writes.follow(sv.watched(), std::mem::take(&mut anew));
        sv.cpu.meter.close_if_left();
        let empty = sv.empty_since;
        if sv.runs_out(clock(libc::CLOCK_BOOTTIME)) {
            eprintln!("[favor-power] the battery is empty: turning off");
            // SAFETY: the first process turns the device off properly at this signal.
            unsafe { libc::kill(1, libc::SIGUSR2) };
            // Asked again, should it still run then.
            sv.empty_since = None;
        }
        if sv.empty_since != empty {
            if sv.empty_since.is_some() {
                eprintln!("[favor-power] the battery is empty: turning off in {} s", LAST_CALL.as_secs());
            }
            last_call.set(sv.empty_since.map(|_| LAST_CALL));
        }
        // The charge goes down without a message on some computers. No battery: nothing to look at.
        // Frequencies chosen by a person: the end of sleep is noticed by this timer alone.
        let watched = sv.sys.battery().is_some() || news.is_none() || sv.cpu.is_set();
        let next = if written {
            Some(SETTLED)
        } else if sv.cpu.meter.is_open() {
            Some(crate::cpu_live::LEFT)
        } else if sv.heat.raised() {
            Some(heat::WATCH)
        } else {
            watched.then_some(LOOK_EVERY)
        };
        let next = match sv.share.next() {
            Some(t) => Some(next.map_or(t, |n| n.min(t))),
            None => next,
        };
        look.set(next);
        let wait = next.map_or(-1, |t| t.as_millis() as i32);
        let mut p = [
            look.poll(),
            last_call.poll(),
            libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: news.map_or(-1, |n| n.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: writes.fd.as_ref().map_or(-1, |n| n.as_raw_fd()), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: valid entries; a descriptor below zero is skipped.
        if unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, wait) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
            continue;
        }
        let (_, new) = news.map_or((false, false), power_news);
        let now = slept();
        let only_written = p[4].revents != 0 && p[..4].iter().all(|e| e.revents == 0);
        written = writes.any() && only_written;
        if new || now > asleep + Duration::from_secs(1) {
            anew = true;
            sv.look_anew();
        } else if !written {
            sv.look();
        }
        asleep = now;
        if let Ok((s, _)) = socket.accept() {
            talk(sv, s, may_ask);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::tests::Fake;
    use PowerMode::*;

    struct Pretend {
        now: PowerMode,
        saved: Option<PowerMode>,
        sets: usize,
    }

    impl Modes for Pretend {
        fn exist(&self) -> bool {
            true
        }
        fn now(&self) -> PowerMode {
            self.now
        }
        fn saved(&self) -> Option<PowerMode> {
            self.saved
        }
        fn set(&mut self, m: PowerMode) -> bool {
            self.now = m;
            self.sets += 1;
            true
        }
        fn choose(&mut self, m: PowerMode) -> bool {
            self.saved = Some(m);
            self.set(m)
        }
    }

    fn charge(f: &Fake, pct: &str, plugged: &str) {
        f.supply("BAT0", &[("type", "Battery"), ("capacity", pct), ("status", "Discharging")]);
        f.supply("AC", &[("type", "Mains"), ("online", plugged)]);
    }

    fn service(f: &Fake, saved: Option<PowerMode>) -> Service<Pretend> {
        let cpu = Processor::new(f.0.path(), favor_sys::cpu::Root(f.0.path().join("cpu")), &f.0.path().join("before"));
        let heat = Heat::new(&f.sys(), &[], &f.0.path().join("heat"));
        Service::new(f.0.path(), f.sys(), Pretend { now: saved.unwrap_or(Balanced), saved, sets: 0 }, cpu, heat)
    }

    #[test]
    fn the_mode_goes_with_the_charger_and_comes_back() {
        let f = Fake::new();
        charge(&f, "90", "1");
        let mut s = service(&f, Some(Performance));
        s.answer(&Request::OnBattery(Some(PowerProfile::PowerSaver))).unwrap();
        assert_eq!((s.modes.now, s.modes.sets), (Performance, 0));
        charge(&f, "90", "0");
        s.look();
        s.look();
        assert_eq!((s.modes.now, s.modes.sets), (PowerSaver, 1));
        // The person wants it otherwise now: that is kept.
        (s.modes.now, s.modes.saved) = (Balanced, Some(Balanced));
        s.look();
        assert_eq!(s.modes.now, Balanced);
        charge(&f, "90", "1");
        s.look();
        assert_eq!((s.modes.now, s.ours), (Balanced, None));
    }

    #[test]
    fn a_low_battery_saves_power_unless_switched_off() {
        let f = Fake::new();
        charge(&f, "21", "0");
        let mut s = service(&f, None);
        s.look();
        assert_eq!(s.modes.now, Balanced);
        charge(&f, "20", "0");
        s.look();
        assert_eq!(s.modes.now, PowerSaver);
        // The gauge jumps back a little.
        charge(&f, "22", "0");
        s.look();
        assert_eq!(s.modes.sets, 1);
        s.answer(&Request::LowSaver(false)).unwrap();
        assert_eq!(s.modes.now, Balanced);
        assert!(!PowerTuningConfig::load(f.0.path()).low_battery_saver);
    }

    #[test]
    fn an_empty_battery_turns_the_device_off() {
        let at = Duration::from_secs;
        let f = Fake::new();
        charge(&f, "3", "0");
        let mut s = service(&f, None);
        assert!(!s.runs_out(at(0)));
        charge(&f, "2", "0");
        assert!(!s.runs_out(at(100)) && !s.runs_out(at(130)));
        assert!(s.runs_out(at(160)));
        // The charger came in time.
        charge(&f, "2", "1");
        f.supply("BAT0", &[("status", "Charging")]);
        assert!(!s.runs_out(at(170)));
        // It is too weak, and the charge goes on falling.
        charge(&f, "1", "1");
        assert!(!s.runs_out(at(200)) && s.runs_out(at(260)));
        // A dead battery in a computer on the mains.
        charge(&f, "0", "1");
        let mut s = service(&f, None);
        assert!(!s.runs_out(at(0)) && !s.runs_out(at(1000)));
        // None at all.
        let mut s = service(&Fake::new(), None);
        assert!(!s.runs_out(at(0)) && !s.runs_out(at(1000)));
    }

    #[test]
    fn a_computer_without_a_battery_keeps_its_mode() {
        let f = Fake::new();
        let mut s = service(&f, Some(Performance));
        s.answer(&Request::OnBattery(Some(PowerProfile::PowerSaver))).unwrap();
        assert_eq!(s.modes.sets, 0);
        assert_eq!(s.answer(&Request::Limit(80)), Err(Failure::Unsupported));
    }

    #[test]
    fn the_limit_is_kept_only_once_chosen() {
        let f = Fake::new();
        f.supply("BAT0", &[("type", "Battery"), ("capacity", "50"), ("charge_control_end_threshold", "75")]);
        let mut s = service(&f, None);
        s.look();
        assert_eq!(f.sys().limit(), Some(75));
        assert_eq!(s.answer(&Request::Limit(10)), Err(Failure::BadRequest));
        let st = s.answer(&Request::Limit(80)).unwrap();
        assert_eq!((st.limit, st.limit_kind), (Some(80), LimitKind::Percent));
        // Forgotten in sleep.
        f.supply("BAT0", &[("charge_control_end_threshold", "100")]);
        s.look();
        assert_eq!(f.sys().limit(), Some(80));
        // And after a new start.
        f.supply("BAT0", &[("charge_control_end_threshold", "100")]);
        service(&f, None).look();
        assert_eq!(f.sys().limit(), Some(80));
    }

    #[test]
    fn only_requests_it_knows_from_people_it_knows() {
        let f = Fake::new();
        charge(&f, "50", "1");
        let mut s = service(&f, None);
        let mut say = |text: &str, allowed: fn(u32) -> bool| {
            let (mut a, b) = UnixStream::pair().unwrap();
            a.write_all(text.as_bytes()).unwrap();
            talk(&mut s, b, allowed);
            let mut out = String::new();
            a.read_to_string(&mut out).unwrap();
            serde_json::from_str::<Result<State, Failure>>(&out).unwrap()
        };
        assert_eq!(say("\"state\"\n", |_| false), Err(Failure::Denied));
        assert_eq!(say("{\"limit\":\"/etc/passwd\"}\n", |_| true), Err(Failure::BadRequest));
        assert_eq!(say(&"x".repeat(3000), |_| true), Err(Failure::BadRequest));
        assert!(say("\"state\"\n", |_| true).unwrap().modes);
        assert!(say("{\"on_battery\":null}\n", |_| true).is_ok());
    }

    #[test]
    fn the_window_gets_its_answer_through_the_socket() {
        let f = Fake::new();
        f.supply("BAT0", &[("type", "Battery"), ("capacity", "50"), ("charge_control_end_threshold", "100")]);
        let path = f.0.path().join("s.sock");
        let socket = favor_config::sock::bind_private(&path).unwrap();
        // SAFETY: always safe.
        if !may_ask(unsafe { libc::geteuid() }) {
            return; // built by somebody who is not the person of a session
        }
        let mut s = service(&f, None);
        std::thread::spawn(move || serve(&mut s, &socket, uevents().as_ref()));
        let at = path.to_str().unwrap();
        assert_eq!(crate::ask_at::<State>(at, &Request::Limit(60)).unwrap().limit, Some(60));
        assert_eq!(crate::ask_at::<State>(at, &Request::State).unwrap().config.charge_limit_pct, 60);
        assert_eq!(crate::ask_at::<State>(at, &Request::Limit(61)), Err(Failure::BadRequest));
    }

    #[test]
    fn a_choice_for_the_processor_holds_over_another_program() {
        use crate::cpu::{CpuRequest, CpuState};
        // SAFETY: always safe.
        if !may_ask(unsafe { libc::geteuid() }) {
            return;
        }
        let f = Fake::new();
        let sys = favor_sys::cpu::fake::intel(&f.0.path().join("cpu"));
        let file = sys.cpu_dir().join("cpufreq/policy3/energy_performance_preference");
        let path = f.0.path().join("s.sock");
        let socket = favor_config::sock::bind_private(&path).unwrap();
        let mut s = service(&f, Some(Balanced));
        std::thread::spawn(move || serve(&mut s, &socket, uevents().as_ref()));
        let ask = |r| crate::ask_at::<CpuState>(path.to_str().unwrap(), &Request::Cpu(r));
        assert_eq!(ask(CpuRequest::Limits { cpus: vec![], min: None, max: Some(900_000), sure: false }), Err(Failure::TooLow));
        ask(CpuRequest::Preference(Some("power".into()))).unwrap();
        let becomes = |want: &str| {
            (0..60).any(|_| {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::read_to_string(&file).unwrap() == want
            })
        };
        assert!(becomes("power"));
        std::thread::sleep(Duration::from_millis(1500));
        std::fs::write(&file, "performance").unwrap();
        assert!(becomes("power"), "taken back without anybody asking");
        ask(CpuRequest::Reset).unwrap();
        std::fs::write(&file, "performance").unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "performance");
    }

    #[test]
    fn no_service_is_told_apart() {
        assert_eq!(crate::ask_at::<State>("/nonexistent/socket", &Request::State), Err(Failure::NoService));
    }
}
