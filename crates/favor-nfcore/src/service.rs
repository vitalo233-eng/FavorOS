//! The service. One thread owns the adapter; every window that follows has a thread that reads
//! what it says.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::adapter::{Adapter, Event, Kernel, Link, Target};
use crate::tag::{self, Protocol, Radio, Trouble};
use crate::{Answer, Ask, Failure, News, Say, State, Tag, MAX_LINE};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    on: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { on: true }
    }
}

fn config_file(root: &Path) -> PathBuf {
    root.join("system/nfc.toml")
}

fn load(root: &Path) -> Config {
    toml::from_str(&std::fs::read_to_string(config_file(root)).unwrap_or_default()).unwrap_or_default()
}

fn save(root: &Path, c: Config) -> Result<(), Failure> {
    let text = toml::to_string(&c).map_err(|_| Failure::NotSaved)?;
    let (file, new) = (config_file(root), root.join("system/.nfc.toml.new"));
    let _ = std::fs::create_dir_all(root.join("system"));
    std::fs::write(&new, text).and_then(|()| std::fs::rename(&new, &file)).map_err(|e| {
        eprintln!("[favor-nfcd] settings: {e}");
        Failure::NotSaved
    })
}

/// The adapter, or a pretended one in the tests.
pub trait Hardware {
    /// Readable when something happened; −1: nothing to wait for.
    fn fd(&self) -> i32;
    fn adapter(&mut self) -> Option<Adapter>;
    fn power(&mut self, a: &Adapter, on: bool) -> std::io::Result<()>;
    fn look(&mut self, a: &Adapter) -> std::io::Result<()>;
    fn stop(&mut self, a: &Adapter);
    fn events(&mut self) -> std::io::Result<Vec<Event>>;
    fn target(&mut self, a: &Adapter) -> Option<Target>;
    fn link(&mut self, a: &Adapter, t: &Target) -> std::io::Result<Box<dyn Radio>>;
}

impl Hardware for Kernel {
    fn fd(&self) -> i32 {
        Kernel::fd(self)
    }

    fn adapter(&mut self) -> Option<Adapter> {
        Kernel::adapter(self)
    }

    fn power(&mut self, a: &Adapter, on: bool) -> std::io::Result<()> {
        Kernel::power(self, a, on)
    }

    fn look(&mut self, a: &Adapter) -> std::io::Result<()> {
        Kernel::look(self, a)
    }

    fn stop(&mut self, a: &Adapter) {
        let _ = Kernel::stop(self, a);
    }

    fn events(&mut self) -> std::io::Result<Vec<Event>> {
        Kernel::events(self)
    }

    fn target(&mut self, a: &Adapter) -> Option<Target> {
        Kernel::target(self, a)
    }

    fn link(&mut self, a: &Adapter, t: &Target) -> std::io::Result<Box<dyn Radio>> {
        Ok(Box::new(Link::open(a, t)?))
    }
}

struct Client {
    id: u64,
    out: UnixStream,
    desktop: bool,
    root: bool,
}

enum Word {
    Ask { ask: Ask, back: UnixStream },
    Joined(Client),
    Said(u64, Say),
    Left(u64),
    Quit,
}

/// What the window in front wants of the next tag.
enum Task {
    Write { message: Vec<u8>, over: Option<String> },
    Lock { only: String },
}

/// The tag in the field.
struct Held {
    protocol: Protocol,
    link: Option<Box<dyn Radio>>,
    id: Vec<u8>,
    tag: Tag,
    since: Instant,
    /// The task was tried on it and is not tried again by itself.
    tried: bool,
}

struct Worker<H> {
    hardware: Option<H>,
    adapter: Option<Adapter>,
    root: PathBuf,
    config: Config,
    clients: Vec<Client>,
    watched: bool,
    looking: bool,
    trouble: bool,
    /// Not before: the adapter did not start.
    again: Option<Instant>,
    looking_since: Instant,
    held: Option<Held>,
    task: Option<Task>,
    /// A tag only the desktop heard of; the window it opens gets it.
    left_for_window: Option<(Instant, Tag)>,
    /// The tag that was here last, and when.
    last: Option<(Vec<u8>, Instant)>,
    salt: RandomState,
    told: State,
}

const RETRY: Duration = Duration::from_secs(5);
/// Looking is begun anew after this time: a card the kernel has no word for ends it silently.
const ANEW: Duration = Duration::from_secs(5);
/// A tag that shows up again so soon was never away.
const SAME: Duration = Duration::from_secs(2);

impl<H: Hardware> Worker<H> {
    fn new(hardware: Option<H>, root: PathBuf) -> Self {
        Self {
            hardware,
            adapter: None,
            config: load(&root),
            root,
            clients: Vec::new(),
            watched: false,
            looking: false,
            trouble: false,
            again: None,
            looking_since: Instant::now(),
            held: None,
            task: None,
            left_for_window: None,
            last: None,
            salt: RandomState::new(),
            told: State::default(),
        }
    }

    fn state(&self) -> State {
        State { present: self.adapter.is_some(), on: self.config.on, looking: self.looking || self.held.is_some(), trouble: self.trouble }
    }

    fn tell(&mut self, to: impl Fn(&Client) -> bool, news: &News) {
        self.clients.retain_mut(|c| !to(c) || crate::send(&mut c.out, news).is_ok());
    }

    fn tell_state(&mut self) {
        let s = self.state();
        if s != self.told {
            self.told = s;
            self.tell(|_| true, &News::State(s));
        }
    }

    /// The window that hears of tags: the one that came last. Without one it is the desktop.
    fn front(&self) -> Option<&Client> {
        self.clients.iter().rfind(|c| !c.desktop).or_else(|| self.clients.iter().rfind(|c| c.desktop))
    }

    fn tell_front(&mut self, news: &News) {
        if let Some(id) = self.front().map(|c| c.id) {
            self.tell(|c| c.id == id, news);
        }
    }

    fn is_wanted(&self) -> bool {
        self.config.on && self.front().is_some_and(|c| self.watched || c.root && !c.desktop)
    }

    fn find_adapter(&mut self) {
        self.adapter = self.hardware.as_mut().and_then(Hardware::adapter);
        if self.adapter.is_some() {
            favor_config::board::found("nfc");
        } else {
            (self.looking, self.held, self.trouble) = (false, None, false);
        }
    }

    /// Brings the adapter to where it should be.
    fn settle(&mut self) {
        let wanted = self.is_wanted();
        let (Some(h), Some(a)) = (self.hardware.as_mut(), self.adapter.as_mut()) else { return };
        if !wanted {
            self.held = None;
            if self.looking {
                h.stop(a);
            }
            self.looking = false;
            if a.powered {
                if let Err(e) = h.power(a, false) {
                    eprintln!("[favor-nfcd] off: {e}");
                }
                a.powered = false;
            }
            (self.again, self.trouble) = (None, false);
            return;
        }
        if self.held.is_some() || self.again.is_some_and(|t| Instant::now() < t) {
            return;
        }
        if self.looking {
            if self.looking_since.elapsed() < ANEW {
                return;
            }
            h.stop(a);
        }
        let begun = (|| {
            if !a.powered {
                h.power(a, true)?;
                a.powered = true;
            }
            h.look(a)
        })();
        self.looking = begun.is_ok();
        self.looking_since = Instant::now();
        match begun {
            Ok(()) => (self.trouble, self.again) = (false, None),
            Err(e) => {
                if !self.trouble {
                    eprintln!("[favor-nfcd] the adapter does not look for tags: {e}");
                }
                // From the beginning next time.
                let _ = h.power(a, false);
                a.powered = false;
                (self.trouble, self.again) = (true, Some(Instant::now() + RETRY));
            }
        }
    }

    fn token(&self, id: &[u8], message: &[u8]) -> String {
        format!("{:016x}", self.salt.hash_one((id, message)))
    }

    fn seen(&self, id: &[u8], f: tag::Found) -> Tag {
        Tag { kind: f.kind, room: f.room, writable: f.writable, lockable: f.lockable, broken: f.broken, token: self.token(id, &f.message), message: f.message }
    }

    /// A tag came into the field.
    fn arrived(&mut self) {
        self.looking = false;
        let (Some(h), Some(a)) = (self.hardware.as_mut(), self.adapter.as_ref()) else { return };
        let Some(t) = h.target(a) else { return };
        let mut link = if t.protocol == Protocol::Other { None } else { h.link(a, &t).ok() };
        let found = match &mut link {
            Some(l) => tag::read(l.as_mut(), &t.protocol),
            None if t.protocol == Protocol::Other => Ok(tag::Found::card()),
            None => Err(Trouble::Gone),
        };
        let known = self.last.as_ref().is_some_and(|(id, at)| *id == t.id && at.elapsed() < SAME);
        let found = match found {
            Ok(f) => f,
            // Brushed past: it will be read when it is held.
            Err(Trouble::Gone) => {
                if self.task.is_some() {
                    self.tell_front(&News::Failed(Trouble::Gone));
                }
                return;
            }
            Err(e) => {
                if !known {
                    eprintln!("[favor-nfcd] a tag is not readable: {e:?}");
                }
                self.last = Some((t.id, Instant::now()));
                self.tell_front(&News::Failed(Trouble::Broken));
                return;
            }
        };
        let seen = self.seen(&t.id, found);
        self.last = Some((t.id.clone(), Instant::now()));
        self.held = Some(Held { protocol: t.protocol, link, id: t.id, tag: seen.clone(), since: Instant::now(), tried: false });
        if self.task.is_some() {
            self.work();
        } else if !known {
            let window = self.front().filter(|c| !c.desktop).map(|c| c.id);
            if window.is_none() {
                self.left_for_window = Some((Instant::now(), seen.clone()));
            }
            // The desktop hears of it as well: the window may lie under others.
            self.tell(|c| c.desktop || Some(c.id) == window, &News::Tag(seen));
        }
    }

    /// Does what the window asked for with the tag in the field.
    fn work(&mut self) {
        let Some(held) = self.held.as_mut().filter(|h| !h.tried) else { return };
        let Some(task) = &self.task else { return };
        held.tried = true;
        let done = match (task, held.link.as_mut()) {
            (_, None) => Err(Trouble::Unable),
            (Task::Write { message, over }, Some(l)) => {
                if held.tag.writable && !held.tag.is_empty() && over.as_ref() != Some(&held.tag.token) && held.tag.message != *message {
                    let t = held.tag.clone();
                    return self.tell_front(&News::Occupied(t));
                }
                tag::write(l.as_mut(), &held.protocol, message)
            }
            // Another tag than the one the person was asked about.
            (Task::Lock { only }, Some(_)) if *only != held.tag.token => Err(Trouble::Unable),
            (Task::Lock { .. }, Some(l)) => tag::lock(l.as_mut(), &held.protocol),
        };
        let locked = matches!(task, Task::Lock { .. });
        match done {
            Ok(found) => {
                let id = held.id.clone();
                let t = self.seen(&id, found);
                if let Some(h) = self.held.as_mut() {
                    h.tag = t.clone();
                }
                self.task = None;
                self.tell_front(&if locked { News::Locked(t) } else { News::Written(t) });
            }
            Err(e) => {
                if e == Trouble::Gone {
                    self.held = None;
                }
                if locked {
                    // Never tried on the next tag by itself.
                    self.task = None;
                }
                self.tell_front(&News::Failed(e));
            }
        }
    }

    /// Is the tag still there?
    fn check(&mut self) {
        let Some(h) = self.held.as_mut() else { return };
        let there = h.link.as_mut().is_some_and(|l| tag::is_there(l.as_mut(), &h.protocol));
        self.last = Some((h.id.clone(), Instant::now()));
        if !there {
            let silent = h.link.is_none();
            self.held = None;
            if !silent {
                self.tell_front(&News::Gone);
            }
        }
    }

    fn said(&mut self, id: u64, what: Say) {
        let Some(c) = self.clients.iter().find(|c| c.id == id) else { return };
        if let Say::Watched { yes } = what {
            if c.desktop {
                self.watched = yes;
            }
            return;
        }
        if c.desktop || self.front().is_none_or(|f| f.id != id) {
            return;
        }
        self.task = match what {
            Say::Write { message, over } if message.len() <= crate::ndef::MAX_MESSAGE && crate::ndef::parse(&message).is_ok() => Some(Task::Write { message, over }),
            Say::Lock { only } => Some(Task::Lock { only }),
            _ => None,
        };
        if let Some(h) = &mut self.held {
            h.tried = false;
        }
        self.work();
    }

    fn left(&mut self, id: u64) {
        let front = self.front().map(|c| c.id);
        self.clients.retain(|c| c.id != id);
        if front == Some(id) {
            self.task = None;
        }
        if !self.clients.iter().any(|c| c.desktop) {
            self.watched = false;
        }
    }

    /// False: time to go.
    fn hear(&mut self, w: Word) -> bool {
        match w {
            Word::Quit => return false,
            Word::Ask { ask, mut back } => {
                let answer: Answer = match ask {
                    Ask::Set { on } if on != self.config.on => save(&self.root, Config { on }).map(|()| {
                        self.config.on = on;
                        self.settle();
                        self.state()
                    }),
                    _ => Ok(self.state()),
                };
                let _ = crate::send(&mut back, &answer);
            }
            Word::Joined(mut c) => {
                if crate::send(&mut c.out, &News::State(self.state())).is_err() {
                    return true;
                }
                if !c.desktop {
                    self.task = None;
                    // The window the desktop opened for this very tag.
                    if let Some((_, t)) = self.left_for_window.take().filter(|(at, _)| at.elapsed() < Duration::from_secs(20)) {
                        let _ = crate::send(&mut c.out, &News::Tag(t));
                    }
                }
                self.clients.push(c);
            }
            Word::Said(id, what) => self.said(id, what),
            Word::Left(id) => self.left(id),
        }
        true
    }

    /// How long nothing needs to be done by itself.
    fn rest(&self) -> Option<Duration> {
        if let Some(h) = &self.held {
            // A card without a link is looked for anew; a tag that stays is asked less often.
            return Some(Duration::from_millis(if h.link.is_none() || h.since.elapsed() > Duration::from_secs(10) { 1000 } else { 250 }));
        }
        if self.looking {
            return Some(ANEW.saturating_sub(self.looking_since.elapsed()));
        }
        self.again.map(|t| t.saturating_duration_since(Instant::now()))
    }

    /// One turn: waits, hears, acts. False: time to go.
    fn turn(&mut self, words: &Receiver<Word>, bell: &mut UnixStream) -> bool {
        self.settle();
        self.tell_state();
        let mut fds = vec![bell.as_raw_fd()];
        fds.extend(self.hardware.as_ref().map(Hardware::fd).filter(|fd| *fd >= 0));
        let limit = self.rest();
        let ready = crate::adapter::wait(&fds, limit);
        if ready[0] {
            let _ = bell.read(&mut [0; 64]);
        }
        while let Ok(w) = words.try_recv() {
            if !self.hear(w) {
                return false;
            }
        }
        if let Some(events) = self.hardware.as_mut().map(Hardware::events) {
            for e in events.unwrap_or_else(|_| vec![Event::Adapters]) {
                match e {
                    Event::Adapters => self.find_adapter(),
                    Event::Found(index) if self.looking && self.adapter.as_ref().is_some_and(|a| a.index == index) => self.arrived(),
                    Event::Found(_) => {}
                }
            }
        }
        if self.held.is_some() && !ready.iter().any(|r| *r) {
            self.check();
        }
        true
    }
}

/// Root, or our own windows of the person this session belongs to: not every program they run.
fn may_ask(uid: u32, program: &Path) -> bool {
    let session = favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1);
    uid == 0 || uid == session && ["/usr/bin/favor-settings", "/usr/bin/favor-comp", "/usr/bin/favor-nfc"].iter().any(|p| program == Path::new(p))
}

fn is_desktop(program: &Path) -> bool {
    program == Path::new("/usr/bin/favor-comp")
}

fn peer(s: &UnixStream) -> Option<(u32, PathBuf)> {
    // SAFETY: a zeroed ucred of the size passed along.
    let c = unsafe {
        let mut c: libc::ucred = std::mem::zeroed();
        let mut n = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, std::ptr::addr_of_mut!(c).cast(), &mut n);
        (r == 0).then_some(c)?
    };
    Some((c.uid, std::fs::read_link(format!("/proc/{}/exe", c.pid)).unwrap_or_default()))
}

/// Speaks with one connection until it ends.
fn attend(mut s: UnixStream, id: u64, post: &Post) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    let Ok(copy) = s.try_clone() else { return };
    let mut hear = BufReader::new(copy);
    let mut line = String::new();
    // Read in any case: closing with something unread would lose the answer.
    let read = (&mut hear).take(4096).read_line(&mut line);
    let ask = read.ok().and_then(|_| serde_json::from_str::<Ask>(&line).ok());
    let who = peer(&s).filter(|(uid, program)| may_ask(*uid, program));
    let refused = match (&ask, &who) {
        (_, None) => Failure::Denied,
        (Some(Ask::Follow { desktop: true }), Some((_, program))) if !is_desktop(program) => Failure::Denied,
        (Some(Ask::Follow { desktop }), Some((uid, _))) => {
            let Ok(out) = s.try_clone() else { return };
            let _ = s.set_read_timeout(None);
            post.send(Word::Joined(Client { id, out, desktop: *desktop, root: *uid == 0 }));
            loop {
                line.clear();
                match (&mut hear).take(MAX_LINE).read_line(&mut line) {
                    Ok(n) if n > 0 => {}
                    _ => break,
                }
                if let Ok(what) = serde_json::from_str(&line) {
                    post.send(Word::Said(id, what));
                }
            }
            return post.send(Word::Left(id));
        }
        (Some(_), Some(_)) => return post.send(Word::Ask { ask: ask.unwrap_or(Ask::State), back: s }),
        (None, _) => Failure::BadRequest,
    };
    let _ = crate::send(&mut s, &Answer::Err(refused));
}

/// Words for the thread that owns the adapter, and the bell that wakes it.
struct Post {
    words: Sender<Word>,
    bell: UnixStream,
}

impl Post {
    fn send(&self, w: Word) {
        let _ = self.words.send(w);
        let _ = (&self.bell).write(&[1]);
    }

    fn copy(&self) -> std::io::Result<Self> {
        Ok(Self { words: self.words.clone(), bell: self.bell.try_clone()? })
    }
}

fn accept(socket: &UnixListener, post: &Post) {
    for (id, s) in (1..).zip(socket.incoming().flatten()) {
        if let Ok(post) = post.copy() {
            let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || attend(s, id, &post));
        }
    }
}

static BELL: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    // SAFETY: write(2) is async-signal-safe; the socket stays open as long as the process.
    unsafe { libc::write(BELL.load(Ordering::Relaxed), [1u8].as_ptr().cast(), 1) };
}

pub fn run() -> std::io::Result<()> {
    // SAFETY: always safe.
    if unsafe { libc::geteuid() } != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the service runs as root"));
    }
    let path = crate::socket();
    let dir = path.parent().unwrap_or(Path::new("/run")).to_path_buf();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
    let _ = std::fs::remove_file(&path);
    let socket = favor_config::sock::bind_private(&path)?;
    // Anyone may ask; the service looks who it is.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
    let (words, heard) = std::sync::mpsc::channel();
    let (mut bell, ring) = UnixStream::pair()?;
    bell.set_nonblocking(true)?;
    ring.set_nonblocking(true)?;
    let post = Post { words, bell: ring };
    let (mut stop, stopped) = UnixStream::pair()?;
    BELL.store(stopped.into_raw_fd(), Ordering::Relaxed);
    for s in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only writes to the socket above.
        unsafe { libc::signal(s, on_signal as *const () as libc::sighandler_t) };
    }
    let end = post.copy()?;
    std::thread::spawn(move || {
        let _ = stop.read_exact(&mut [0]);
        end.send(Word::Quit);
    });
    std::thread::spawn(move || accept(&socket, &post));
    let mut w = Worker::new(None::<Kernel>, favor_config::favor_root());
    loop {
        // The driver may load later than the service, or never: looked for when somebody talks.
        // Without it the kernel is not asked: that would load its NFC part for nothing.
        if w.hardware.is_none() && Path::new("/sys/class/nfc").is_dir() {
            if let Ok(k) = Kernel::open() {
                w.hardware = Some(k);
                w.find_adapter();
            }
        }
        if !w.turn(&heard, &mut bell) {
            break;
        }
    }
    w.clients.clear();
    w.settle();
    let _ = std::fs::remove_file(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tag::pretend;
    use crate::Kind;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct Field {
        tag: Option<Rc<RefCell<pretend::Type2>>>,
        card: bool,
        id: Vec<u8>,
        powered: bool,
        looking: bool,
        broken: bool,
    }

    #[derive(Clone, Default)]
    struct Pretend(Rc<RefCell<Field>>);

    struct Touch(Rc<RefCell<Field>>, Rc<RefCell<pretend::Type2>>);

    impl Radio for Touch {
        fn ask(&mut self, c: &[u8]) -> Result<Vec<u8>, Trouble> {
            if self.0.borrow().tag.is_none() { Err(Trouble::Gone) } else { self.1.borrow_mut().ask(c) }
        }
    }

    impl Hardware for Pretend {
        fn fd(&self) -> i32 {
            -1
        }
        fn adapter(&mut self) -> Option<Adapter> {
            Some(crate::adapter::pretend_adapter())
        }
        fn power(&mut self, _: &Adapter, on: bool) -> std::io::Result<()> {
            let mut f = self.0.borrow_mut();
            if on && f.broken {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            f.powered = on;
            Ok(())
        }
        fn look(&mut self, _: &Adapter) -> std::io::Result<()> {
            self.0.borrow_mut().looking = true;
            Ok(())
        }
        fn stop(&mut self, _: &Adapter) {
            self.0.borrow_mut().looking = false;
        }
        fn events(&mut self) -> std::io::Result<Vec<Event>> {
            let f = self.0.borrow();
            Ok(if f.looking && (f.tag.is_some() || f.card) { vec![Event::Found(0)] } else { vec![] })
        }
        fn target(&mut self, _: &Adapter) -> Option<Target> {
            let mut f = self.0.borrow_mut();
            f.looking = false;
            Some(crate::adapter::pretend_target(if f.card { Protocol::Other } else { Protocol::Type2 }, &f.id))
        }
        fn link(&mut self, _: &Adapter, _: &Target) -> std::io::Result<Box<dyn Radio>> {
            let t = self.0.borrow().tag.clone().ok_or(std::io::ErrorKind::NotFound)?;
            Ok(Box::new(Touch(self.0.clone(), t)))
        }
    }

    struct Test {
        w: Worker<Pretend>,
        field: Rc<RefCell<Field>>,
        words: Sender<Word>,
        heard: Receiver<Word>,
        bell: UnixStream,
        ring: UnixStream,
        _root: tempfile::TempDir,
    }

    impl Test {
        fn new() -> Self {
            let hardware = Pretend::default();
            let field = hardware.0.clone();
            let root = tempfile::tempdir().unwrap();
            let mut w = Worker::new(Some(hardware), root.path().into());
            w.find_adapter();
            let (words, heard) = std::sync::mpsc::channel();
            let (bell, ring) = UnixStream::pair().unwrap();
            bell.set_nonblocking(true).unwrap();
            Self { w, field, words, heard, bell, ring, _root: root }
        }

        fn say(&mut self, w: Word) {
            self.words.send(w).unwrap();
            self.turn();
        }

        fn turn(&mut self) {
            self.ring.write_all(&[1]).unwrap();
            assert!(self.w.turn(&self.heard, &mut self.bell));
        }

        fn join(&mut self, id: u64, desktop: bool) -> BufReader<UnixStream> {
            let (a, b) = UnixStream::pair().unwrap();
            b.set_nonblocking(true).unwrap();
            self.say(Word::Joined(Client { id, out: a, desktop, root: false }));
            BufReader::new(b)
        }

        fn put(&mut self, id: u8, t: pretend::Type2) -> Rc<RefCell<pretend::Type2>> {
            let t = Rc::new(RefCell::new(t));
            (self.field.borrow_mut().tag, self.field.borrow_mut().id) = (Some(t.clone()), vec![4, id]);
            self.turn();
            t
        }

        fn take(&mut self) {
            self.field.borrow_mut().tag = None;
            self.w.check();
            self.w.last = None;
            self.turn();
        }
    }

    fn news(b: &mut BufReader<UnixStream>) -> Vec<News> {
        let mut out = Vec::new();
        let mut line = String::new();
        while b.read_line(&mut line).is_ok_and(|n| n > 0) {
            out.push(serde_json::from_str(&line).unwrap());
            line.clear();
        }
        out.retain(|n| !matches!(n, News::State(_)));
        out
    }

    fn text(s: &str) -> Vec<u8> {
        crate::ndef::build(&[crate::content::write(&crate::content::Content::Text { text: s.into() }).unwrap()])
    }

    fn written(s: &str) -> pretend::Type2 {
        let mut t = pretend::Type2::ntag213();
        tag::write(&mut t, &Protocol::Type2, &text(s)).unwrap();
        t
    }

    #[test]
    fn the_chip_has_power_only_while_somebody_looks() {
        let mut t = Test::new();
        t.turn();
        assert!(!t.field.borrow().powered, "nobody follows");
        let _desk = t.join(1, true);
        assert!(!t.field.borrow().powered, "the screen is dark or locked");
        t.say(Word::Said(1, Say::Watched { yes: true }));
        t.turn();
        assert!(t.field.borrow().powered && t.field.borrow().looking && t.w.state().looking);
        t.say(Word::Said(1, Say::Watched { yes: false }));
        t.turn();
        assert!(!t.field.borrow().powered);
        t.say(Word::Said(1, Say::Watched { yes: true }));
        let (a, _b) = UnixStream::pair().unwrap();
        t.say(Word::Ask { ask: Ask::Set { on: false }, back: a });
        assert!(!t.field.borrow().powered && !load(&t.w.root).on);
        // A window cannot say that somebody is at the screen.
        t.say(Word::Left(1));
        t.w.config.on = true;
        let _window = t.join(2, false);
        t.say(Word::Said(2, Say::Watched { yes: true }));
        t.turn();
        assert!(!t.field.borrow().powered);
    }

    #[test]
    fn a_tag_goes_to_the_window_and_else_to_the_desktop() {
        let mut t = Test::new();
        let mut desk = t.join(1, true);
        t.say(Word::Said(1, Say::Watched { yes: true }));
        t.turn();
        t.put(1, written("hi"));
        let [News::Tag(tag)] = &news(&mut desk)[..] else { panic!("no tag") };
        assert_eq!((tag.kind, tag.writable, &tag.message), (Kind::Type2, true, &text("hi")));
        // The window that is opened for it hears of it too, once.
        let mut window = t.join(2, false);
        assert!(matches!(&news(&mut window)[..], [News::Tag(_)]));
        t.take();
        assert!(matches!(&news(&mut window)[..], [News::Gone]));
        t.put(2, written("ho"));
        assert!(matches!(&news(&mut window)[..], [News::Tag(_)]));
        assert!(matches!(&news(&mut desk)[..], [News::Tag(_)]), "the window may lie under others");
        assert!(news(&mut t.join(3, false)).is_empty());
    }

    #[test]
    fn a_tag_that_flickers_is_told_once() {
        let mut t = Test::new();
        let mut desk = t.join(1, true);
        t.say(Word::Said(1, Say::Watched { yes: true }));
        t.turn();
        t.put(1, written("hi"));
        assert_eq!(news(&mut desk).len(), 1);
        t.w.held = None;
        t.turn();
        t.turn();
        assert!(t.w.held.is_some() && news(&mut desk).is_empty());
    }

    #[test]
    fn what_is_on_a_tag_is_not_lost_without_a_question() {
        let mut t = Test::new();
        let _desk = t.join(1, true);
        t.say(Word::Said(1, Say::Watched { yes: true }));
        let mut window = t.join(2, false);
        t.say(Word::Said(2, Say::Write { message: text("new"), over: None }));
        let tag = t.put(1, written("old"));
        let [News::Occupied(on)] = &news(&mut window)[..] else { panic!("no question") };
        t.turn();
        assert!(news(&mut window).is_empty(), "asked once");
        // Another tag with other words on it is not the one that was asked about.
        t.take();
        news(&mut window);
        t.say(Word::Said(2, Say::Write { message: text("new"), over: Some(on.token.clone()) }));
        t.put(2, written("precious"));
        assert!(matches!(&news(&mut window)[..], [News::Occupied(_)]));
        t.take();
        news(&mut window);
        let tag = t.put(1, Rc::into_inner(tag).unwrap().into_inner());
        let [News::Written(w)] = &news(&mut window)[..] else { panic!("not written") };
        assert_eq!(w.message, text("new"));
        // An empty one is written at once, and only the next one.
        t.take();
        news(&mut window);
        t.say(Word::Said(2, Say::Write { message: text("new"), over: None }));
        t.put(3, pretend::Type2::ntag213());
        assert!(matches!(&news(&mut window)[..], [News::Written(_)]));
        t.take();
        news(&mut window);
        t.put(4, pretend::Type2::ntag213());
        assert!(matches!(&news(&mut window)[..], [News::Tag(_)]));
        drop(tag);
    }

    #[test]
    fn only_the_tag_that_was_asked_about_is_locked() {
        let mut t = Test::new();
        let _desk = t.join(1, true);
        t.say(Word::Said(1, Say::Watched { yes: true }));
        let mut window = t.join(2, false);
        t.turn();
        t.put(1, written("a"));
        let [News::Tag(a)] = &news(&mut window)[..] else { panic!("no tag") };
        t.take();
        news(&mut window);
        t.say(Word::Said(2, Say::Lock { only: a.token.clone() }));
        let b = t.put(2, written("b"));
        assert!(matches!(&news(&mut window)[..], [News::Failed(Trouble::Unable)]));
        t.take();
        let c = t.put(1, written("a"));
        assert_eq!(c.borrow().memory[15], 0, "it was asked for once and not for whatever comes");
        assert_eq!(b.borrow().memory[15], 0);
        t.say(Word::Said(2, Say::Lock { only: a.token.clone() }));
        assert!(matches!(news(&mut window).last(), Some(News::Locked(_))));
        assert_eq!(c.borrow().memory[15], 0x0f);
    }

    #[test]
    fn an_adapter_that_does_not_start_is_told() {
        let mut t = Test::new();
        t.field.borrow_mut().broken = true;
        let _desk = t.join(1, true);
        t.say(Word::Said(1, Say::Watched { yes: true }));
        t.turn();
        assert!(t.w.state().trouble && !t.w.state().looking);
        t.field.borrow_mut().broken = false;
        t.w.again = None;
        t.turn();
        assert!(!t.w.state().trouble && t.w.state().looking);
    }

    #[test]
    fn a_card_of_a_door_has_no_number() {
        let mut t = Test::new();
        let mut desk = t.join(1, true);
        t.say(Word::Said(1, Say::Watched { yes: true }));
        t.turn();
        (t.field.borrow_mut().card, t.field.borrow_mut().id) = (true, vec![0xde, 0xad, 0xbe, 0xef]);
        t.turn();
        let [News::Tag(c)] = &news(&mut desk)[..] else { panic!("no card") };
        assert_eq!((c.kind, c.writable, c.message.len()), (Kind::Card, false, 0));
        assert!(!serde_json::to_string(c).unwrap().contains("deadbeef"));
    }

    #[test]
    fn a_program_of_the_person_is_not_the_person() {
        let me = favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1);
        assert!(may_ask(0, Path::new("/usr/bin/anything")) && may_ask(me, Path::new("/usr/bin/favor-nfc")));
        assert!(!may_ask(me, Path::new("/home/me/game")) && !may_ask(me + 1, Path::new("/usr/bin/favor-nfc")));
    }
}
