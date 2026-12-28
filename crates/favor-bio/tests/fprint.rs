//! The client against a made-up `net.reactivated.Fprint` on a bus of its own. Without
//! `dbus-daemon` the tests pass empty.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use favor_bio::{reader, tries, BioError, Event, Hint, PasswordFirst};
use zbus::object_server::SignalEmitter;

const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct World {
    /// (person, finger)
    prints: Vec<(String, String)>,
    claimed: Option<String>,
    running: bool,
    /// The reading going on. One of an earlier test ends when it sees another.
    reading: u64,
    /// What the next readings come to.
    script: Vec<(&'static str, bool)>,
    /// How often the reader was let go.
    released: u32,
    no_reader: bool,
}

impl World {
    fn begins(&mut self) -> u64 {
        static LAST: AtomicU64 = AtomicU64::new(0);
        self.running = true;
        self.reading = LAST.fetch_add(1, Ordering::Relaxed) + 1;
        self.reading
    }
}

type Shared = Arc<Mutex<World>>;

/// Sessions that may still talk to the reader. A dropped one lets go of it a moment later, and
/// must not do so in the world of the next test.
static OPEN: (Mutex<u32>, Condvar) = (Mutex::new(0), Condvar::new());

/// Goes with the session's thread, after its last word to the reader.
struct Open;

impl Open {
    fn new() -> Self {
        *OPEN.0.lock().unwrap() += 1;
        Self
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        *OPEN.0.lock().unwrap() -= 1;
        OPEN.1.notify_all();
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "net.reactivated.Fprint.Error")]
enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    NoSuchDevice(String),
    AlreadyInUse(String),
    ClaimDevice(String),
    NoEnrolledPrints(String),
    NoActionInProgress(String),
}

struct Manager(Shared);

#[zbus::interface(name = "net.reactivated.Fprint.Manager")]
impl Manager {
    fn get_default_device(&self) -> Result<zbus::zvariant::OwnedObjectPath, Error> {
        if self.0.lock().unwrap().no_reader {
            return Err(Error::NoSuchDevice("none".into()));
        }
        Ok(zbus::zvariant::OwnedObjectPath::try_from("/net/reactivated/Fprint/Device/0").unwrap())
    }
}

struct Dev(Shared);

impl Dev {
    fn play(&self, emitter: SignalEmitter<'_>, reading: u64, enroll: bool) {
        let emitter = emitter.to_owned();
        let world = self.0.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(20));
                let mut w = world.lock().unwrap();
                if !w.running || w.reading != reading {
                    return;
                }
                if w.script.is_empty() {
                    continue;
                }
                let (what, done) = w.script.remove(0);
                drop(w);
                let _ = if enroll {
                    zbus::block_on(Dev::enroll_status(&emitter, what, done))
                } else {
                    zbus::block_on(Dev::verify_status(&emitter, what, done))
                };
                if done {
                    return;
                }
            }
        });
    }
}

#[zbus::interface(name = "net.reactivated.Fprint.Device")]
impl Dev {
    fn claim(&self, username: &str) -> Result<(), Error> {
        let mut w = self.0.lock().unwrap();
        if w.claimed.is_some() {
            return Err(Error::AlreadyInUse("claimed".into()));
        }
        w.claimed = Some(username.into());
        Ok(())
    }
    fn release(&self) -> Result<(), Error> {
        let mut w = self.0.lock().unwrap();
        w.released += 1;
        w.running = false;
        w.claimed.take().map(|_| ()).ok_or(Error::ClaimDevice("not claimed".into()))
    }
    fn list_enrolled_fingers(&self, username: &str) -> Result<Vec<String>, Error> {
        let w = self.0.lock().unwrap();
        let v: Vec<String> = w.prints.iter().filter(|p| p.0 == username).map(|p| p.1.clone()).collect();
        if v.is_empty() {
            return Err(Error::NoEnrolledPrints("none".into()));
        }
        Ok(v)
    }
    fn delete_enrolled_finger(&self, finger: &str) -> Result<(), Error> {
        let mut w = self.0.lock().unwrap();
        let who = w.claimed.clone().ok_or(Error::ClaimDevice("not claimed".into()))?;
        w.prints.retain(|p| !(p.0 == who && p.1 == finger));
        Ok(())
    }
    fn delete_enrolled_fingers2(&self) -> Result<(), Error> {
        let mut w = self.0.lock().unwrap();
        let who = w.claimed.clone().ok_or(Error::ClaimDevice("not claimed".into()))?;
        w.prints.retain(|p| p.0 != who);
        Ok(())
    }
    fn verify_start(&self, _finger: &str, #[zbus(signal_emitter)] e: SignalEmitter<'_>) -> Result<(), Error> {
        let mut w = self.0.lock().unwrap();
        let who = w.claimed.clone().ok_or(Error::ClaimDevice("not claimed".into()))?;
        if !w.prints.iter().any(|p| p.0 == who) {
            return Err(Error::NoEnrolledPrints("none".into()));
        }
        let reading = w.begins();
        drop(w);
        self.play(e, reading, false);
        Ok(())
    }
    fn verify_stop(&self) -> Result<(), Error> {
        let was = std::mem::take(&mut self.0.lock().unwrap().running);
        was.then_some(()).ok_or(Error::NoActionInProgress("no".into()))
    }
    fn enroll_start(&self, finger: &str, #[zbus(signal_emitter)] e: SignalEmitter<'_>) -> Result<(), Error> {
        let mut w = self.0.lock().unwrap();
        let who = w.claimed.clone().ok_or(Error::ClaimDevice("not claimed".into()))?;
        let reading = w.begins();
        if w.script.iter().any(|s| s.0 == "enroll-completed") {
            w.prints.push((who, finger.into()));
        }
        drop(w);
        self.play(e, reading, true);
        Ok(())
    }
    fn enroll_stop(&self) {
        self.0.lock().unwrap().running = false;
    }
    #[zbus(property, name = "name")]
    fn name(&self) -> String {
        "Test reader".into()
    }
    #[zbus(property, name = "scan-type")]
    fn scan_type(&self) -> String {
        "swipe".into()
    }
    #[zbus(property, name = "num-enroll-stages")]
    fn stages(&self) -> i32 {
        if self.0.lock().unwrap().claimed.is_some() { 3 } else { -1 }
    }
    #[zbus(property, name = "finger-present")]
    fn finger_present(&self) -> bool {
        false
    }
    #[zbus(signal)]
    async fn verify_status(e: &SignalEmitter<'_>, result: &str, done: bool) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn enroll_status(e: &SignalEmitter<'_>, result: &str, done: bool) -> zbus::Result<()>;
}

struct Bus {
    daemon: Child,
    world: Shared,
    _service: zbus::blocking::Connection,
}

/// One bus and one reader for all tests: they take turns.
fn turn() -> Option<std::sync::MutexGuard<'static, Bus>> {
    static BUS: OnceLock<Option<Mutex<Bus>>> = OnceLock::new();
    let bus = BUS.get_or_init(|| {
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        // The daemon goes with the tests.
        let mut addr = String::new();
        BufReader::new(daemon.stdout.take()?).read_line(&mut addr).ok()?;
        std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", addr.trim());
        let world = Shared::default();
        let service = zbus::blocking::connection::Builder::system()
            .ok()?
            .name("net.reactivated.Fprint")
            .ok()?
            .serve_at("/net/reactivated/Fprint/Manager", Manager(world.clone()))
            .ok()?
            .serve_at("/net/reactivated/Fprint/Device/0", Dev(world.clone()))
            .ok()?
            .build()
            .ok()?;
        let pid = daemon.id();
        AT_EXIT.set(pid).ok()?;
        // SAFETY: a plain function that only sends a signal to our own child.
        unsafe { libc::atexit(stop_bus) };
        Some(Mutex::new(Bus { daemon, world, _service: service }))
    });
    let g = bus.as_ref()?.lock().unwrap_or_else(|e| e.into_inner());
    drop(OPEN.1.wait_while(OPEN.0.lock().unwrap(), |n| *n > 0).unwrap());
    *g.world.lock().unwrap() = World::default();
    let _ = g.daemon.id();
    Some(g)
}

static AT_EXIT: OnceLock<u32> = OnceLock::new();
extern "C" fn stop_bus() {
    if let Some(pid) = AT_EXIT.get() {
        // SAFETY: a signal to the bus started above.
        unsafe { libc::kill(*pid as i32, libc::SIGTERM) };
    }
}

fn person(root: &std::path::Path, w: &Shared, login: &str) {
    tries::password_typed(root, login);
    w.lock().unwrap().prints.push((login.into(), "right-index-finger".into()));
}

fn listen(root: &std::path::Path, login: &str) -> (reader::Session, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let open = Open::new();
    let tell = move |e| {
        let _ = &open;
        drop(tx.send(e));
    };
    (reader::verify(root, login, tell), rx)
}

fn until_released(w: &Shared) {
    for _ in 0..200 {
        if w.lock().unwrap().claimed.is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the reader is still held");
}

#[test]
fn describes_the_reader() {
    let Some(b) = turn() else { return };
    let r = reader::reader().unwrap();
    assert_eq!((r.name.as_str(), r.swipe), ("Test reader", true));
    b.world.lock().unwrap().no_reader = true;
    assert_eq!(reader::reader(), Err(BioError::NoReader));
}

#[test]
fn lets_the_right_finger_in_after_hints_and_a_wrong_one() {
    let Some(b) = turn() else { return };
    let t = tempfile::tempdir().unwrap();
    person(t.path(), &b.world, "anna");
    b.world.lock().unwrap().script =
        vec![("verify-remove-and-retry", false), ("verify-no-match", true), ("verify-finger-not-centered", false), ("verify-match", true)];
    let (_s, rx) = listen(t.path(), "anna");
    let got: Vec<Event> = std::iter::from_fn(|| rx.recv_timeout(WAIT).ok()).take(6).collect();
    assert_eq!(
        got,
        [Event::Waiting, Event::Again(Hint::Lift), Event::Wrong, Event::Waiting, Event::Again(Hint::Centre), Event::Right]
    );
    until_released(&b.world);
}

#[test]
fn five_wrong_fingers_end_it_until_the_password() {
    let Some(b) = turn() else { return };
    let t = tempfile::tempdir().unwrap();
    person(t.path(), &b.world, "anna");
    b.world.lock().unwrap().script = vec![("verify-no-match", true); 9];
    let (_s, rx) = listen(t.path(), "anna");
    let got: Vec<Event> = rx.iter().take_while(|e| !matches!(e, Event::Ended(_))).collect();
    assert_eq!(got.iter().filter(|e| **e == Event::Wrong).count(), 5);
    let (_s, rx) = listen(t.path(), "anna");
    let used_up = Event::Ended(BioError::PasswordFirst(PasswordFirst::TriesUsedUp));
    assert_eq!(rx.recv_timeout(WAIT), Ok(used_up));
    tries::password_typed(t.path(), "anna");
    until_released(&b.world);
    b.world.lock().unwrap().script = vec![("verify-match", true)];
    let (_s, rx) = listen(t.path(), "anna");
    assert_eq!(rx.iter().find(|e| *e == Event::Right || matches!(e, Event::Ended(_))), Some(Event::Right));
}

#[test]
fn a_dropped_session_says_nothing_and_frees_the_reader() {
    let Some(b) = turn() else { return };
    let t = tempfile::tempdir().unwrap();
    person(t.path(), &b.world, "anna");
    let (s, rx) = listen(t.path(), "anna");
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Waiting));
    drop(s);
    until_released(&b.world);
    b.world.lock().unwrap().script = vec![("verify-match", true)];
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn nobody_gets_in_by_the_prints_of_another() {
    let Some(b) = turn() else { return };
    let t = tempfile::tempdir().unwrap();
    person(t.path(), &b.world, "anna");
    tries::password_typed(t.path(), "ivan");
    b.world.lock().unwrap().script = vec![("verify-match", true)];
    let (_s, rx) = listen(t.path(), "ivan");
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Ended(BioError::NoPrints)));
    // After too many wrong tries the reader is not even asked.
    while !tries::wrong(t.path(), "boris") {}
    let (_s, rx) = listen(t.path(), "boris");
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Ended(BioError::PasswordFirst(PasswordFirst::TriesUsedUp))));
}

#[test]
fn waits_for_a_reader_in_use() {
    let Some(b) = turn() else { return };
    let t = tempfile::tempdir().unwrap();
    person(t.path(), &b.world, "anna");
    b.world.lock().unwrap().claimed = Some("ivan".into());
    b.world.lock().unwrap().script = vec![("verify-match", true)];
    let (_s, rx) = listen(t.path(), "anna");
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Away));
    b.world.lock().unwrap().claimed = None;
    assert_eq!(rx.iter().find(|e| *e != Event::Away), Some(Event::Waiting));
    assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Right));
}

#[test]
fn adds_lists_and_removes_a_finger() {
    let Some(b) = turn() else { return };
    b.world.lock().unwrap().script = vec![
        ("enroll-stage-passed", false),
        ("enroll-swipe-too-short", false),
        ("enroll-stage-passed", false),
        ("enroll-completed", true),
    ];
    let (tx, rx) = mpsc::channel();
    let open = Open::new();
    let _s = reader::enroll("anna", "left-thumb", move |e| {
        let _ = &open;
        drop(tx.send(e));
    });
    let got: Vec<Event> = std::iter::from_fn(|| rx.recv_timeout(WAIT).ok()).take(5).collect();
    let stage = |done| Event::Stage { done, of: 3 };
    assert_eq!(got, [Event::Waiting, stage(1), Event::Again(Hint::TooShort), stage(2), Event::Added]);
    assert_eq!(reader::enrolled("anna").unwrap(), ["left-thumb"]);
    assert_eq!(reader::enrolled("ivan").unwrap(), [""; 0]);
    reader::remove("anna", "left-thumb").unwrap();
    assert_eq!(reader::enrolled("anna").unwrap(), [""; 0]);
    assert_eq!(b.world.lock().unwrap().claimed, None);
}

#[test]
fn a_removed_person_leaves_no_prints() {
    let Some(b) = turn() else { return };
    let t = tempfile::tempdir().unwrap();
    person(t.path(), &b.world, "anna");
    person(t.path(), &b.world, "ivan");
    let mut p = favor_bio::Policy::default();
    p.users.entry("anna".into()).or_default().fingerprint.add("right-index-finger", "a");
    p.save(t.path()).unwrap();
    let files = t.path().join("system/fprint/anna/driver");
    std::fs::create_dir_all(&files).unwrap();
    favor_bio::forget(t.path(), "anna").join().unwrap();
    assert!(!files.exists() && !t.path().join("system/fprint/anna").exists());
    assert!(t.path().join("system/fprint").exists());
    assert_eq!(reader::enrolled("anna").unwrap(), [""; 0]);
    assert_eq!(reader::enrolled("ivan").unwrap().len(), 1);
    assert!(favor_bio::Policy::load(t.path()).users.is_empty());
    assert!(tries::password_first(t.path(), "anna").is_some());
}

/// Against the real fprintd with a virtual reader of libfprint (`FP_VIRTUAL_DEVICE`), the bus,
/// polkitd and fprintd started by hand: `cargo test -p favor-bio -- --ignored real_service`.
/// `FAVOR_TEST_DENIED=1`: the bus says we are not root.
#[test]
#[ignore]
fn real_service() {
    let socket = std::env::var("FP_VIRTUAL_DEVICE").expect("FP_VIRTUAL_DEVICE");
    let say = |what: &str| {
        use std::io::Write;
        std::thread::sleep(Duration::from_millis(400));
        std::os::unix::net::UnixStream::connect(&socket).unwrap().write_all(what.as_bytes()).unwrap();
    };
    println!("{:?}", reader::reader());
    let (tx, rx) = mpsc::channel();
    let s = reader::enroll("root", "right-thumb", move |e| drop(tx.send(e)));
    if std::env::var("FAVOR_TEST_DENIED").is_ok() {
        assert_eq!(rx.recv_timeout(WAIT), Ok(Event::Ended(BioError::Denied)));
        return;
    }
    loop {
        match rx.recv_timeout(WAIT).expect("enrolling") {
            Event::Waiting | Event::Stage { .. } => say("SCAN anna-1"),
            Event::Added => break,
            Event::Ended(e) => panic!("{e}"),
            e => println!("{e:?}"),
        }
    }
    drop(s);
    assert_eq!(reader::enrolled("root").unwrap(), ["right-thumb"]);
    let t = tempfile::tempdir().unwrap();
    tries::password_typed(t.path(), "root");
    let (_s, rx) = listen(t.path(), "root");
    let mut wrong = 0;
    loop {
        match rx.recv_timeout(WAIT).expect("verifying") {
            Event::Waiting if wrong < 2 => say("SCAN another"),
            Event::Waiting => say("SCAN anna-1"),
            Event::Wrong => wrong += 1,
            Event::Right => break,
            Event::Ended(e) => panic!("{e}"),
            e => println!("{e:?}"),
        }
    }
    assert_eq!(wrong, 2);
    std::thread::sleep(Duration::from_millis(500));
    reader::remove("root", "right-thumb").unwrap();
    assert_eq!(reader::enrolled("root").unwrap(), [""; 0]);
}
