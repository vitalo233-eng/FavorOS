//! `favor-power --gpu`, run by favor-init as root: the tuning of graphics cards behind Settings →
//! Graphics. It takes only the requests below, checks every value against what the driver
//! offers, and brings a card back by itself:
//!
//! * a change that can hang the card is tried first: not confirmed in [`TRIAL`], it is undone;
//! * it is written down only after that, so a computer that hung starts as it was;
//! * a computer that stops within [`SETTLED`] after a start with a tuning starts without it; with
//!   a tuning that can hang the card, whenever it stops without being turned off;
//! * a card that hung and was reset, or was lost, gets its factory settings at once ([`hangs`]).
//!
//! A card is read only when somebody asks; a fan that follows our curve is the only exception.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use favor_config::i18n::pick;
use favor_sys::gpuctl::store::{self, CardConfig, Config, LONGEST_NAME, MOST_PROFILES};
use favor_sys::gpuctl::{self, Caps, Card, Env, Info, Live, Tuning};
use serde::{Deserialize, Serialize};

pub const SOCKET: &str = "/run/favor-gpud.sock";
pub const TRIAL: Duration = Duration::from_secs(20);
const SETTLED: Duration = Duration::from_secs(180);
/// Drivers may come up after the service.
const LATE: Duration = Duration::from_secs(120);
const FAN_EVERY: Duration = Duration::from_secs(3);
/// Nobody has asked for so long: NVIDIA's library is let go.
const QUIET: Duration = Duration::from_secs(30);

mod hangs;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Cards,
    Look(String),
    /// Sets the card like this and writes it into the profile (a new one, if there is none of
    /// that name), at once or after [`Request::Keep`].
    Apply { card: String, profile: String, tuning: Tuning },
    /// The change on trial stays.
    Keep,
    /// It does not.
    Undo,
    /// An empty name: factory settings.
    Choose { card: String, profile: String },
    Rename { card: String, from: String, to: String },
    Delete { card: String, profile: String },
    AtStart { card: String, on: bool },
    /// Tries the tuning that was left out after an unlucky start.
    Resume { card: String },
    /// The tuning of Radeons, from the next start on.
    Unlock(bool),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Cards(Vec<Info>),
    View(Box<View>),
    Done,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub info: Info,
    pub live: Live,
    pub caps: Caps,
    pub config: CardConfig,
    /// What the card is set to now; on trial or not.
    pub tuning: Tuning,
    /// Seconds until the change on trial is undone.
    pub trial: Option<u32>,
    /// The profile is not in force: the card or the computer failed with it.
    pub held: bool,
    pub may_change: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    NoService,
    /// Not an administrator, or not Settings.
    Denied,
    /// Not a request, or a value the card does not offer.
    BadRequest,
    /// No such card any more.
    Gone,
    /// In the words of the driver.
    Refused(String),
    NotSaved,
}

/// Asks the service. Waits for seconds: not for the thread of a window.
pub fn ask(req: &Request) -> Result<Answer, Failure> {
    ask_at(SOCKET, req)
}

fn ask_at(socket: &str, req: &Request) -> Result<Answer, Failure> {
    let talk = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(socket)?;
        // Writing the boot settings of several disks takes a while.
        s.set_read_timeout(Some(Duration::from_secs(if matches!(req, Request::Unlock(_)) { 60 } else { 8 })))?;
        s.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        s.write_all(line.as_bytes())?;
        let mut answer = String::new();
        BufReader::new(s.take(256 * 1024)).read_line(&mut answer)?;
        Ok(answer)
    };
    let answer = talk().map_err(|_| Failure::NoService)?;
    serde_json::from_str::<Result<Answer, Failure>>(&answer).unwrap_or(Err(Failure::NoService))
}

struct Trial {
    card: String,
    profile: String,
    tuning: Tuning,
    until: Instant,
}

pub struct Service {
    root: PathBuf,
    env: Arc<Env>,
    cards: Vec<Box<dyn Card>>,
    config: Config,
    trial: Option<Trial>,
    /// Cards whose profile is still to be set after the start, and until when it is tried.
    waiting: BTreeSet<String>,
    late: Instant,
    /// Since when the mark is on the disk that the next start finds after a failure.
    marked: Option<Instant>,
    /// Cards that are set to something that can hang them.
    risky: BTreeSet<String>,
    /// How often in a row a tuned card was found without enough voltage; after [`TOLD`] the
    /// person was told and is not told again until another tuning is set.
    starved: BTreeMap<String, u32>,
    /// Title and text for the person at the desktop.
    tell: fn(&str, &str),
}

/// One bad reading may be a moment in which the clock changes.
const TOLD: u32 = 2;

type Done = Result<(), Failure>;

fn good_name(n: &str) -> bool {
    !n.trim().is_empty() && n.trim() == n && n.chars().count() <= LONGEST_NAME && !n.chars().any(char::is_control)
}

impl Service {
    pub fn new(root: &Path, env: Env) -> Self {
        let env = Arc::new(env);
        let mut config = Config::load(root);
        if store::is_marked(root) {
            eprintln!("[gpu] the computer or the service failed with the tuning: it is left out");
            config.held = true;
            let _ = config.save(root).inspect_err(|e| eprintln!("[gpu] settings: {e}"));
            store::unmark(root);
        }
        let mut s = Service { root: root.into(), cards: gpuctl::find(&env, vec![]), env, config, trial: None, waiting: BTreeSet::new(), late: Instant::now() + LATE, marked: None, risky: BTreeSet::new(), starved: BTreeMap::new(), tell: tell_desktop };
        for c in &mut s.cards {
            // Left in the hands of a service that died.
            c.free_fan();
        }
        for (key, c) in &mut s.config.cards {
            if c.active.is_empty() {
                continue;
            }
            if !c.at_start {
                c.active.clear();
            }
            // Without a tuning in force there is nothing to do, except after a service that died.
            if !s.config.held && c.at_start || s.env.touched(key) {
                s.waiting.insert(key.clone());
            }
        }
        s
    }

    /// The tuning a card should have now.
    fn wanted(&self, card: &str) -> Tuning {
        match &self.trial {
            Some(t) if t.card == card => t.tuning.clone(),
            _ if self.config.held => Tuning::default(),
            _ => self.config.cards.get(card).map(CardConfig::tuning).unwrap_or_default(),
        }
    }

    fn card(&mut self, key: &str) -> Result<&mut Box<dyn Card>, Failure> {
        self.cards.iter_mut().find(|c| c.info().key == key).ok_or(Failure::Gone)
    }

    fn set(&mut self, key: &str, t: &Tuning) -> Done {
        let card = self.card(key)?;
        // The card may have changed since: another driver, another version of it.
        let caps = card.caps();
        if !t.fits(&caps) {
            return Err(Failure::BadRequest);
        }
        card.apply(t).map_err(|e| {
            eprintln!("[gpu] {key}: {e}");
            Failure::Refused(e)
        })?;
        self.starved.remove(key);
        if t.is_risky(&Tuning::default(), &caps) {
            self.risky.insert(key.into());
        } else {
            self.risky.remove(key);
        }
        Ok(())
    }

    /// The mark is on the disk before a tuning is in force that a failure must end.
    fn mark(&mut self, now: Instant) -> Done {
        if self.marked.is_none() {
            store::mark(&self.root).map_err(|e| {
                eprintln!("[gpu] no mark can be left on the disk: {e}");
                Failure::NotSaved
            })?;
        }
        self.marked = Some(now);
        Ok(())
    }

    /// The driver says that a card hung: with a tuning that may be the reason, all are left out
    /// until the person tries them again.
    fn hung(&mut self, slot: &str) {
        let Some(key) = self.cards.iter().map(|c| c.info()).find(|i| !slot.is_empty() && (i.slot == slot || i.slot.is_empty() && i.driver.starts_with(slot))).map(|i| i.key.clone()) else { return };
        if !self.risky.contains(&key) {
            return;
        }
        eprintln!("[gpu] {key} hung: back to its factory settings");
        self.trial = None;
        self.config.held = true;
        let _ = self.config.save(&self.root).inspect_err(|e| eprintln!("[gpu] settings: {e}"));
        // One that is not back yet is tried again for a while.
        self.waiting = self.cards.iter().map(|c| c.info().key.clone()).filter(|k| *k == key || self.env.touched(k)).collect();
        self.late = Instant::now() + LATE;
    }

    /// The card as it should be; what goes wrong is told only to the log.
    fn restore(&mut self, key: &str) {
        let t = self.wanted(key);
        if self.set(key, &t).is_err() && !t.is_factory() {
            let _ = self.set(key, &Tuning::default());
        }
    }

    fn save(&mut self, new: Config) -> Done {
        new.save(&self.root).map_err(|e| {
            eprintln!("[gpu] settings: {e}");
            Failure::NotSaved
        })?;
        self.config = new;
        Ok(())
    }

    fn undo(&mut self) {
        if let Some(t) = self.trial.take() {
            self.restore(&t.card);
        }
    }

    /// Sets a tuning and writes it down, or starts the trial.
    fn change(&mut self, key: &str, profile: &str, t: &Tuning, trusted: bool) -> Done {
        let was = self.wanted(key);
        let caps = self.card(key)?.caps();
        let t = t.clone().tidy(&caps);
        if !t.fits(&caps) {
            return Err(Failure::BadRequest);
        }
        let risky = !trusted && !t.is_factory() && (self.config.held || t.is_risky(&was, &caps));
        if let Err(e) = self.set(key, &t) {
            // Half of a change is not left behind.
            self.restore(key);
            return Err(e);
        }
        self.trial = Some(Trial { card: key.into(), profile: profile.into(), tuning: t, until: Instant::now() + TRIAL });
        if risky {
            return Ok(());
        }
        self.keep()
    }

    fn keep(&mut self) -> Done {
        let Some(t) = self.trial.take() else { return Err(Failure::BadRequest) };
        let mut new = self.config.clone();
        let c = new.cards.entry(t.card.clone()).or_default();
        c.active = t.profile.clone();
        if !t.profile.is_empty() {
            c.profiles.insert(t.profile, t.tuning.clone());
        }
        let was_held = new.held;
        if self.risky.contains(&t.card) {
            if let Err(e) = self.mark(Instant::now()) {
                self.restore(&t.card);
                return Err(e);
            }
        }
        // Good with a tuning again, or none is left that could be bad.
        if !t.tuning.is_factory() || new.cards.values().all(|c| c.active.is_empty()) {
            new.held = false;
        }
        if let Err(e) = self.save(new) {
            self.restore(&t.card);
            return Err(e);
        }
        if was_held && !self.config.held {
            let others: Vec<String> = self.config.cards.iter().filter(|(k, c)| **k != t.card && !c.active.is_empty()).map(|(k, _)| k.clone()).collect();
            others.iter().for_each(|k| self.restore(k));
        }
        Ok(())
    }

    fn find(&mut self) {
        self.cards = gpuctl::find(&self.env, std::mem::take(&mut self.cards));
    }

    pub fn answer(&mut self, req: &Request, may_change: bool) -> Result<Answer, Failure> {
        match req {
            Request::Cards => {
                self.find();
                return Ok(Answer::Cards(self.cards.iter().map(|c| c.info().clone()).collect()));
            }
            Request::Look(key) => {
                let (tuning, config) = (self.wanted(key), self.config.cards.get(key).cloned().unwrap_or_default());
                let held = self.config.held && !config.active.is_empty();
                let trial = self.trial.as_ref().filter(|t| t.card == *key).map(|t| t.until.saturating_duration_since(Instant::now()).as_secs_f32().ceil() as u32);
                let card = self.card(key)?;
                // Reading fills in what the driver tells only when it is awake.
                let live = card.live();
                let caps = if live.asleep { Caps::default() } else { card.caps() };
                return Ok(Answer::View(Box::new(View { info: card.info().clone(), live, caps, config, tuning, trial, held, may_change })));
            }
            _ if !may_change => return Err(Failure::Denied),
            Request::Keep => return self.keep().map(|()| Answer::Done),
            Request::Undo => {
                self.undo();
                return Ok(Answer::Done);
            }
            Request::Unlock(on) => {
                return favor_sys::boot_args::unlock_amd_tuning(*on).map(|_| Answer::Done).map_err(Failure::Refused);
            }
            _ => {}
        }
        self.undo();
        let mut new = self.config.clone();
        match req {
            Request::Apply { card, profile, tuning } => {
                let known = self.config.cards.get(card).map_or(0, |c| if c.profiles.contains_key(profile) { 0 } else { c.profiles.len() });
                if !good_name(profile) || known >= MOST_PROFILES {
                    return Err(Failure::BadRequest);
                }
                self.change(card, profile, tuning, false)?;
            }
            Request::Choose { card, profile } => {
                let t = match self.config.cards.get(card).and_then(|c| c.profiles.get(profile)) {
                    Some(t) => t.clone(),
                    None if profile.is_empty() => Tuning::default(),
                    None => return Err(Failure::BadRequest),
                };
                // It was kept once already; after an unlucky start that counts no more.
                let trusted = !self.config.held;
                self.change(card, profile, &t, trusted)?;
            }
            Request::Resume { card } => {
                let c = self.config.cards.get(card).filter(|c| self.config.held && !c.active.is_empty()).cloned().ok_or(Failure::BadRequest)?;
                self.change(card, &c.active, &c.tuning(), false)?;
            }
            Request::Rename { card, from, to } => {
                let c = new.cards.get_mut(card).ok_or(Failure::Gone)?;
                if !good_name(to) || c.profiles.contains_key(to) {
                    return Err(Failure::BadRequest);
                }
                let t = c.profiles.remove(from).ok_or(Failure::BadRequest)?;
                c.profiles.insert(to.clone(), t);
                if c.active == *from {
                    c.active.clone_from(to);
                }
                self.save(new)?;
            }
            Request::Delete { card, profile } => {
                if self.config.cards.get(card).is_some_and(|c| c.active == *profile) {
                    self.change(card, "", &Tuning::default(), true)?;
                    new = self.config.clone();
                }
                new.cards.get_mut(card).and_then(|c| c.profiles.remove(profile)).ok_or(Failure::BadRequest)?;
                self.save(new)?;
            }
            Request::AtStart { card, on } => {
                self.card(card)?;
                new.cards.entry(card.clone()).or_default().at_start = *on;
                self.save(new)?;
            }
            _ => return Err(Failure::BadRequest),
        }
        Ok(Answer::Done)
    }

    /// Everything that is due now.
    fn tick(&mut self, now: Instant) {
        if self.trial.as_ref().is_some_and(|t| now >= t.until) {
            eprintln!("[gpu] not confirmed: back as it was");
            self.undo();
        }
        if !self.waiting.is_empty() {
            self.find();
            for key in self.waiting.clone() {
                if self.card(&key).is_err() {
                    continue;
                }
                let t = self.wanted(&key);
                if !t.is_factory() && self.mark(now).is_err() {
                    self.waiting.clear();
                    return;
                }
                if self.set(&key, &t).is_ok() {
                    self.waiting.remove(&key);
                }
            }
            if now >= self.late {
                for key in std::mem::take(&mut self.waiting) {
                    if self.card(&key).is_ok() {
                        let _ = self.set(&key, &Tuning::default());
                    }
                }
            }
        }
        if self.risky.is_empty() && self.marked.is_some_and(|t| now >= t + SETTLED) {
            self.marked = None;
            store::unmark(&self.root);
        }
        self.look_for_starved();
        for c in &mut self.cards {
            let _ = c.turn_fan().inspect_err(|e| eprintln!("[gpu] fan: {e}"));
        }
    }

    /// With a voltage of the person's own a core can run at half its clock and show the whole.
    fn look_for_starved(&mut self) {
        // Settings is open and shows it during the trial.
        if self.trial.is_some() {
            return;
        }
        for i in 0..self.cards.len() {
            let key = self.cards[i].info().key.clone();
            let n = self.starved.get(&key).copied().unwrap_or(0);
            if n >= TOLD || !self.risky.contains(&key) {
                continue;
            }
            let n = if self.cards[i].starved() { n + 1 } else { 0 };
            self.starved.insert(key.clone(), n);
            if n == TOLD {
                eprintln!("[gpu] {key}: too little voltage, the core slows itself down");
                favor_config::i18n::init_from_settings();
                (self.tell)(
                    pick("Видеокарте не хватает напряжения", "The GPU lacks voltage", "Відеокарті не вистачає напруги"),
                    pick(
                        "Она работает медленнее, чем задано. Поднимите напряжение или верните заводские настройки: Настройки → Графика.",
                        "It runs slower than it is set to. Raise the voltage or go back to the factory settings: Settings → Graphics.",
                        "Вона працює повільніше, ніж задано. Підніміть напругу або поверніть заводські налаштування: Налаштування → Графіка.",
                    ),
                );
            }
        }
    }

    /// Some drivers forget it in sleep.
    fn woke(&mut self) {
        let keys: Vec<String> = self.cards.iter().map(|c| c.info().key.clone()).collect();
        for k in keys {
            if !self.wanted(&k).is_factory() {
                self.restore(&k);
            }
        }
    }

    fn leads_fan(&self) -> bool {
        self.cards.iter().any(|c| self.wanted(&c.info().key).fan.is_some())
    }

    /// How long nothing is due; `None`: until somebody asks.
    fn rest(&self, now: Instant) -> Option<Duration> {
        let tuned = self.cards.iter().any(|c| !self.wanted(&c.info().key).is_factory());
        [
            self.trial.as_ref().map(|t| t.until.saturating_duration_since(now)),
            (!self.waiting.is_empty()).then_some(Duration::from_secs(2)),
            self.leads_fan().then_some(FAN_EVERY),
            // The mark, and whether the computer has slept.
            (tuned || self.marked.is_some()).then_some(Duration::from_secs(10)),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The computer is turned off, or the service is stopped.
    fn leave(&mut self) {
        self.undo();
        self.cards.iter_mut().for_each(|c| c.free_fan());
        if self.marked.is_some() {
            store::unmark(&self.root);
        }
    }
}

/// As the person at the desktop: root has no session.
fn tell_desktop(title: &str, text: &str) {
    let uid = favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1);
    let child = std::process::Command::new("/usr/bin/favor-box")
        .args(["as-user", "--", "/usr/bin/favor-ctl", "notify", title, text])
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path=/run/user/{uid}/bus"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match child {
        Ok(mut c) => drop(std::thread::spawn(move || c.wait())),
        Err(e) => eprintln!("[gpu] notice: {e}"),
    }
}

/// Who asks: may look, may change.
fn rights(s: &UnixStream) -> (bool, bool) {
    // SAFETY: a zeroed ucred of the size passed along.
    let (uid, pid) = unsafe {
        let mut c: libc::ucred = std::mem::zeroed();
        let mut n = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        if libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, std::ptr::addr_of_mut!(c).cast(), &mut n) != 0 {
            return (false, false);
        }
        (c.uid, c.pid)
    };
    if uid == 0 {
        return (true, true);
    }
    if uid != favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1) {
        return (false, false);
    }
    let settings = std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|p| p == Path::new("/usr/bin/favor-settings"));
    (true, settings && is_admin(uid))
}

fn is_admin(uid: u32) -> bool {
    use favor_config::users;
    let root = favor_config::favor_root();
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    users::users_from_system(&read("/etc/passwd"), &read("/etc/group"), &users::load(&root), &users::primary_login(&root))
        .iter()
        .any(|u| u.uid == uid && u.admin)
}

fn talk(sv: &mut Service, mut s: UnixStream, rights: fn(&UnixStream) -> (bool, bool)) {
    // One after another: nobody may hold the others up for long.
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    let mut line = String::new();
    let read = BufReader::new((&s).take(16 * 1024)).read_line(&mut line);
    let req = read.ok().and_then(|_| serde_json::from_str::<Request>(&line).ok());
    let (look, change) = rights(&s);
    let answer = match req {
        _ if !look => Err(Failure::Denied),
        Some(req) => sv.answer(&req, change),
        None => Err(Failure::BadRequest),
    };
    if let Ok(mut line) = serde_json::to_string(&answer) {
        line.push('\n');
        let _ = s.write_all(line.as_bytes());
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// How long the computer has slept since it was started.
fn slept() -> Duration {
    let clock = |c| {
        // SAFETY: a zeroed timespec.
        unsafe {
            let mut t: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(c, &mut t);
            Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
        }
    };
    clock(libc::CLOCK_BOOTTIME).saturating_sub(clock(libc::CLOCK_MONOTONIC))
}

pub fn run() -> std::io::Result<()> {
    // SAFETY: always safe.
    if unsafe { libc::geteuid() } != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the service runs as root"));
    }
    // SAFETY: the handler only sets a flag.
    unsafe {
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
    }
    let _ = std::fs::remove_file(SOCKET);
    let socket = favor_config::sock::bind_private(Path::new(SOCKET))?;
    // Anyone may ask; the service looks who it is.
    std::fs::set_permissions(SOCKET, std::fs::Permissions::from_mode(0o666))?;
    let mut sv = Service::new(&favor_config::favor_root(), Env::default());
    let done = serve(&mut sv, &socket, rights);
    sv.leave();
    done
}

fn serve(sv: &mut Service, socket: &UnixListener, rights: fn(&UnixStream) -> (bool, bool)) -> std::io::Result<()> {
    socket.set_nonblocking(true)?;
    let mut asleep = slept();
    let mut asked = Some(Instant::now());
    let mut news = None;
    while !STOP.load(Ordering::Relaxed) {
        let now = Instant::now();
        sv.tick(now);
        if asked.is_some_and(|t| now >= t + QUIET) && !sv.leads_fan() {
            gpuctl::rest_nvidia();
            asked = None;
        }
        let wait = sv.rest(now).into_iter().chain(asked.map(|_| QUIET)).min();
        // Listened to only while it matters.
        if sv.risky.is_empty() {
            news = None;
        } else if news.is_none() {
            news = Some(hangs::News::open());
        }
        let fds = news.as_ref().map_or([-1; 2], hangs::News::fds);
        // One that is not there (-1) is passed over.
        let mut p = [socket.as_raw_fd(), fds[0], fds[1]].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        // SAFETY: three valid entries.
        if unsafe { libc::poll(p.as_mut_ptr(), 3, wait.map_or(-1, |w| w.as_millis() as i32 + 1)) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
            continue;
        }
        if let Some(n) = &mut news {
            n.hung().iter().for_each(|slot| sv.hung(slot));
        }
        let s = slept();
        if s > asleep + Duration::from_secs(1) {
            sv.woke();
        }
        asleep = s;
        while let Ok((s, _)) = socket.accept() {
            talk(sv, s, rights);
            asked = Some(Instant::now());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
