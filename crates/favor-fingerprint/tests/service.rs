//! The service with a made-up reader, used by the client of the lock screen and Settings
//! (`favor-bio`) on a bus of its own. Without `dbus-daemon` the tests pass empty.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use favor_bio::{reader, tries, BioError, Event, Hint as Seen, Session};
use favor_fingerprint::keymaster::Secret;
use favor_fingerprint::sensor::{Failure, Hint, News, Reader, Sensor};
use favor_fingerprint::service::Service;

const WAIT: Duration = Duration::from_secs(10);

/// What the reader comes to next.
enum Next {
    News(News),
    Verified(Option<u32>),
    Added(u32),
    /// Added while the person gives up.
    AddedLate(u32),
    Fails(Failure),
}

#[derive(Default)]
struct World {
    script: VecDeque<Next>,
    /// (person, finger) in the "secure world".
    known: Vec<(u32, u32)>,
    on: bool,
    starts: u32,
    no_pass: bool,
    /// The reader wants a password; the one it got.
    wants: bool,
    proof: Option<(String, Vec<u8>)>,
}

type Shared = Arc<Mutex<World>>;
struct Fake(Shared);
struct On(Shared);

impl Reader for Fake {
    fn name(&self) -> String {
        "Made-up reader".into()
    }
    fn can_enroll(&self) -> Result<(), String> {
        if self.0.lock().unwrap().no_pass { Err("no permission can be signed".into()) } else { Ok(()) }
    }
    fn prove(&self, login: &str, password: Secret) {
        self.0.lock().unwrap().proof = Some((login.into(), password.0.clone()));
    }
    fn proved(&self, login: &str) -> bool {
        let w = self.0.lock().unwrap();
        !w.wants || w.proof.as_ref().is_some_and(|p| p.0 == login)
    }
    fn place(&self) -> &'static str {
        "screen"
    }
    fn stages(&self) -> u32 {
        2
    }
    fn open(&self) -> Result<Box<dyn Sensor>, Failure> {
        let mut w = self.0.lock().unwrap();
        assert!(!w.on, "switched on twice");
        (w.on, w.starts) = (true, w.starts + 1);
        Ok(Box::new(On(self.0.clone())))
    }
}

impl Drop for On {
    fn drop(&mut self) {
        self.0.lock().unwrap().on = false;
    }
}

impl On {
    fn next(&self, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<Next, Failure> {
        loop {
            if stop.load(Ordering::Acquire) {
                return Err(Failure::Stopped);
            }
            let next = self.0.lock().unwrap().script.pop_front();
            match next {
                None => std::thread::sleep(Duration::from_millis(5)),
                Some(Next::News(n)) => {
                    std::thread::sleep(Duration::from_millis(30));
                    news(n);
                }
                Some(Next::Fails(f)) => return Err(f),
                Some(n) => return Ok(n),
            }
        }
    }
}

impl Sensor for On {
    fn verify(&mut self, person: u32, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<Option<u32>, Failure> {
        match self.next(stop, news)? {
            Next::Verified(f) => Ok(f.filter(|f| self.0.lock().unwrap().known.contains(&(person, *f)))),
            _ => panic!("the script is for something else"),
        }
    }
    fn enroll(&mut self, person: u32, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<u32, Failure> {
        match self.next(stop, news)? {
            Next::Added(f) => {
                self.0.lock().unwrap().known.push((person, f));
                Ok(f)
            }
            Next::AddedLate(f) => {
                self.0.lock().unwrap().known.push((person, f));
                while !stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(f)
            }
            _ => panic!("the script is for something else"),
        }
    }
    fn remove(&mut self, person: u32, finger: u32) -> Result<(), Failure> {
        self.0.lock().unwrap().known.retain(|k| *k != (person, finger));
        Ok(())
    }
}

static BUS: OnceLock<u32> = OnceLock::new();
extern "C" fn stop_bus() {
    if let Some(pid) = BUS.get() {
        // SAFETY: a signal to the bus started below.
        unsafe { libc::kill(*pid as i32, libc::SIGTERM) };
    }
}

struct Turn {
    world: Shared,
    dir: tempfile::TempDir,
    service: Option<Service>,
    _turn: MutexGuard<'static, ()>,
}

/// A service of its own for every test, on one bus: they take turns.
fn turn() -> Option<Turn> {
    static TURN: Mutex<()> = Mutex::new(());
    let g = TURN.lock().unwrap_or_else(|e| e.into_inner());
    if BUS.get().is_none() {
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut addr = String::new();
        BufReader::new(daemon.stdout.take()?).read_line(&mut addr).ok()?;
        std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", addr.trim());
        BUS.set(daemon.id()).ok()?;
        // SAFETY: a plain function that only sends a signal to our own child.
        unsafe { libc::atexit(stop_bus) };
    }
    let mut t = Turn { world: Shared::default(), dir: tempfile::tempdir().unwrap(), service: None, _turn: g };
    t.restart(me());
    Some(t)
}

fn me() -> u32 {
    // SAFETY: always safe.
    unsafe { libc::geteuid() }
}

impl Turn {
    fn restart(&mut self, user: u32) {
        self.service = None;
        self.service =
            Some(Service::start(Box::new(Fake(self.world.clone())), self.dir.path().join("prints.toml"), user).unwrap());
    }

    fn script(&self, s: impl IntoIterator<Item = Next>) {
        self.world.lock().unwrap().script.extend(s);
    }

    fn off(&self) {
        for _ in 0..500 {
            if !self.world.lock().unwrap().on {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the reader stays on");
    }
}

fn events(start: impl FnOnce(Box<dyn FnMut(Event) + Send>) -> Session) -> (Session, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    (start(Box::new(move |e| drop(tx.send(e)))), rx)
}

fn add(t: &Turn, login: &str, slot: &str, finger: u32) -> Vec<Event> {
    t.script([Next::News(News::Stage), Next::News(News::Hint(Hint::Lift)), Next::Added(finger)]);
    let (_s, rx) = events(|e| reader::enroll(login, slot, e));
    let mut got = Vec::new();
    while let Ok(e) = rx.recv_timeout(WAIT) {
        let last = matches!(e, Event::Added | Event::Ended(_));
        got.push(e);
        if last {
            break;
        }
    }
    t.off();
    got
}

#[test]
fn adds_lists_and_removes() {
    let Some(mut t) = turn() else { return };
    let r = reader::reader().unwrap();
    assert_eq!((r.name.as_str(), r.place), ("Made-up reader", reader::Place::Screen));
    assert_eq!(
        add(&t, "anna", "left-thumb", 7),
        [Event::Waiting, Event::Stage { done: 1, of: 2 }, Event::Again(Seen::Lift), Event::Added]
    );
    add(&t, "anna", "right-thumb", 8);
    add(&t, "bob", "right-thumb", 9);
    // The same name again: the finger before goes.
    add(&t, "anna", "left-thumb", 10);
    assert_eq!(t.world.lock().unwrap().known, [(1, 8), (2, 9), (1, 10)]);
    t.restart(me());
    let mut fingers = reader::enrolled("anna").unwrap();
    fingers.sort();
    assert_eq!(fingers, ["left-thumb", "right-thumb"]);
    reader::remove("anna", "left-thumb").unwrap();
    assert_eq!(reader::enrolled("anna").unwrap(), ["right-thumb"]);
    reader::remove_all("anna").unwrap();
    assert_eq!((reader::enrolled("anna").unwrap().len(), reader::enrolled("bob").unwrap().len()), (0, 1));
    assert_eq!(t.world.lock().unwrap().known, [(2, 9)]);
    t.off();
}

#[test]
fn verifies_and_switches_off() {
    let Some(t) = turn() else { return };
    let root = t.dir.path().join("root");
    tries::password_typed(&root, "anna");
    add(&t, "anna", "left-thumb", 7);
    add(&t, "bob", "left-thumb", 8);
    let before = t.world.lock().unwrap().starts;
    t.script([
        Next::News(News::Down),
        Next::News(News::Hint(Hint::Centre)),
        Next::News(News::Up),
        // A finger of somebody else, then a failure of the reader, then the right one.
        Next::Verified(Some(8)),
        Next::Fails(Failure::Broken("test".into())),
        Next::Verified(Some(7)),
    ]);
    let (_s, rx) = events(|e| reader::verify(&root, "anna", e));
    let got: Vec<Event> = std::iter::from_fn(|| rx.recv_timeout(WAIT).ok().filter(|e| *e != Event::Right)).collect();
    for e in [Event::Reading, Event::Again(Seen::Centre), Event::Wrong, Event::Away] {
        assert_eq!(got.iter().filter(|g| **g == e).count(), 1, "{e:?} in {got:?}");
    }
    t.off();
    // One start for the readings in a row, one more after the failure.
    assert_eq!(t.world.lock().unwrap().starts - before, 2);
}

#[test]
fn a_dropped_session_switches_the_reader_off() {
    let Some(t) = turn() else { return };
    let root = t.dir.path().join("root");
    tries::password_typed(&root, "anna");
    add(&t, "anna", "left-thumb", 7);
    let (s, rx) = events(|e| reader::verify(&root, "anna", e));
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Waiting));
    drop(s);
    t.off();
    assert_eq!(reader::enrolled("anna").unwrap().len(), 1);
}

#[test]
fn adding_is_given_up() {
    let Some(t) = turn() else { return };
    // While a touch is waited for, and right at the last one.
    for script in [vec![Next::News(News::Stage)], vec![Next::News(News::Stage), Next::AddedLate(7)]] {
        t.script(script);
        let (s, rx) = events(|e| reader::enroll("anna", "left-thumb", e));
        assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Waiting));
        assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Stage { done: 1, of: 2 }));
        drop(s);
        t.off();
        assert!(rx.try_recv().is_err(), "nothing is said after the end");
        assert_eq!((reader::enrolled("anna").unwrap().len(), t.world.lock().unwrap().known.len()), (0, 0));
    }
    assert_eq!(add(&t, "anna", "left-thumb", 8).last(), Some(&Event::Added));
}

#[test]
fn why_a_finger_is_not_added() {
    let Some(t) = turn() else { return };
    for (f, e) in [(Failure::Known, BioError::Known), (Failure::Full, BioError::Full), (Failure::Blocked("test".into()), BioError::Failed)] {
        t.script([Next::Fails(f)]);
        let (_s, rx) = events(|e| reader::enroll("anna", "left-thumb", e));
        assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Waiting));
        assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Ended(e)));
        t.off();
    }
    assert!(reader::enrolled("anna").unwrap().is_empty());
}

#[test]
fn a_program_that_ends_lets_go() {
    let Some(t) = turn() else { return };
    add(&t, "anna", "left-thumb", 7);
    let bus = zbus::blocking::connection::Builder::system().unwrap().build().unwrap();
    let call = |method: &str, arg: &str| {
        bus.call_method(
            Some("net.reactivated.Fprint"),
            "/net/reactivated/Fprint/Device/0",
            Some("net.reactivated.Fprint.Device"),
            method,
            &(arg,),
        )
        .map(|_| ())
    };
    call("Claim", "anna").unwrap();
    call("VerifyStart", "any").unwrap();
    assert!(call("VerifyStart", "any").is_err(), "one reading at a time");
    assert_eq!(reader::remove("anna", "left-thumb"), Err(BioError::Busy));
    bus.close().unwrap();
    t.off();
    reader::remove("anna", "left-thumb").unwrap();
}

#[test]
fn without_a_permission_no_finger_and_no_reader() {
    let Some(t) = turn() else { return };
    add(&t, "anna", "left-thumb", 7);
    t.world.lock().unwrap().no_pass = true;
    // A known finger keeps working, a new one is refused before the reader is even on.
    assert!(reader::reader().is_ok());
    let (_s, rx) = events(|e| reader::enroll("anna", "right-thumb", e));
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Ended(BioError::Denied)));
    assert_eq!(t.world.lock().unwrap().known.len(), 1);
    reader::remove_all("anna").unwrap();
    assert_eq!(reader::reader(), Err(BioError::NoReader));
}

#[test]
fn a_reader_that_wants_the_password() {
    let Some(t) = turn() else { return };
    t.world.lock().unwrap().wants = true;
    let (_s, rx) = events(|e| reader::enroll("anna", "left-thumb", e));
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Ended(BioError::Denied)));
    assert_eq!(reader::prove("anna", ""), Err(BioError::Failed));
    reader::prove("bob", "other").unwrap();
    let (_s, rx) = events(|e| reader::enroll("anna", "left-thumb", e));
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Ended(BioError::Denied)));
    let long = "п".repeat(512);
    reader::prove("anna", &long).unwrap();
    assert_eq!(t.world.lock().unwrap().proof, Some(("anna".into(), long.into_bytes())));
    assert_eq!(add(&t, "anna", "left-thumb", 7).last(), Some(&Event::Added));
}

#[test]
fn other_people_are_refused() {
    let Some(mut t) = turn() else { return };
    if me() == 0 {
        return;
    }
    add(&t, "anna", "left-thumb", 7);
    t.restart(0);
    assert_eq!(reader::enrolled("anna"), Err(BioError::Denied));
    assert_eq!(reader::remove_all("anna"), Err(BioError::Denied));
    assert_eq!(reader::prove("anna", "x"), Err(BioError::Denied));
    let (_s, rx) = events(|e| reader::enroll("anna", "right-thumb", e));
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Ended(BioError::Denied)));
}
