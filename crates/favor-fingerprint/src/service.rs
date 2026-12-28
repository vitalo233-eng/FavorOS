//! `net.reactivated.Fprint` as `fprintd` offers it, over a [`Reader`].
//!
//! While no finger can be added and none is known, there is no reader for the clients: Settings
//! would offer a button that always fails. The reason is in the error and in the log.
//!
//! `org.favoros.Fingerprint` at the same place takes the password some readers need.

use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use zbus::blocking::Connection;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedObjectPath;

use crate::pass::{read_password, PROOF};
use crate::prints::{Print, Prints};
use crate::sensor::{Failure, Hint, News, Reader, Sensor};

pub const NAME: &str = "net.reactivated.Fprint";
const MANAGER: &str = "/net/reactivated/Fprint/Manager";
const DEVICE: &str = "/net/reactivated/Fprint/Device/0";
const FINGERS: [&str; 10] = [
    "left-thumb",
    "left-index-finger",
    "left-middle-finger",
    "left-ring-finger",
    "left-little-finger",
    "right-thumb",
    "right-index-finger",
    "right-middle-finger",
    "right-ring-finger",
    "right-little-finger",
];

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "net.reactivated.Fprint.Error")]
pub enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    NoSuchDevice(String),
    PermissionDenied(String),
    AlreadyInUse(String),
    ClaimDevice(String),
    NoActionInProgress(String),
    InvalidFingername(String),
    NoEnrolledPrints(String),
    PrintsNotDeleted(String),
    Internal(String),
}

struct Claim {
    /// The connection that holds the reader.
    owner: String,
    login: String,
}

/// Work for the thread that owns the reader, done one after another.
enum Job {
    Verify { prints: Vec<Print>, wanted: Option<u32>, stop: Arc<AtomicBool> },
    Enroll { login: String, person: u32, slot: String, stop: Arc<AtomicBool> },
    Remove { prints: Vec<Print>, done: Sender<Result<(), String>> },
    Close,
}

struct State {
    claim: Option<Claim>,
    /// The reading going on; it lasts until it is stopped, as with `fprintd`.
    action: Option<Arc<AtomicBool>>,
    used: Instant,
    /// Until then a password is held; it would go with the service.
    proved: Option<Instant>,
}

struct Shared {
    reader: Box<dyn Reader>,
    prints: Mutex<Prints>,
    state: Mutex<State>,
    jobs: Mutex<Sender<Job>>,
    touched: AtomicBool,
    /// Who may use the reader besides root: the person running the tests.
    user: u32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// Why there is no reader for the clients.
    fn hidden(&self) -> Option<String> {
        let why = self.reader.can_enroll().err()?;
        lock(&self.prints).is_empty().then_some(why)
    }

    fn send(&self, job: Job) {
        let _ = lock(&self.jobs).send(job);
    }

    fn stop(&self, s: &mut State) -> bool {
        s.used = Instant::now();
        s.action.take().map(|a| a.store(true, Ordering::Release)).is_some()
    }

    fn free(&self, s: &mut State) {
        self.stop(s);
        s.claim = None;
        self.send(Job::Close);
    }

    async fn allowed(&self, header: &Header<'_>, bus: &zbus::Connection) -> Result<String, Error> {
        let denied = || Error::PermissionDenied("only root may use the fingerprint reader".into());
        let sender = header.sender().ok_or_else(denied)?.to_owned();
        let dbus = zbus::fdo::DBusProxy::new(bus).await?;
        match dbus.get_connection_unix_user(sender.clone().into()).await {
            Ok(u) if u == 0 || u == self.user => Ok(sender.to_string()),
            _ => Err(denied()),
        }
    }

    /// The state, for the one who holds the reader.
    fn claimed(&self, sender: &str) -> Result<(MutexGuard<'_, State>, String), Error> {
        let s = lock(&self.state);
        match &s.claim {
            Some(c) if c.owner == sender => {
                let login = c.login.clone();
                Ok((s, login))
            }
            Some(_) => Err(Error::AlreadyInUse("another program holds the reader".into())),
            None => Err(Error::ClaimDevice("the reader is not claimed".into())),
        }
    }

    fn begin(&self, s: &mut State) -> Result<Arc<AtomicBool>, Error> {
        if s.action.is_some() {
            return Err(Error::AlreadyInUse("a reading is going on".into()));
        }
        let stop = Arc::new(AtomicBool::new(false));
        (s.action, s.used) = (Some(stop.clone()), Instant::now());
        Ok(stop)
    }

    async fn delete(&self, header: &Header<'_>, bus: &zbus::Connection, slot: Option<&str>) -> Result<(), Error> {
        let sender = self.allowed(header, bus).await?;
        let rx = {
            let (s, login) = self.claimed(&sender)?;
            if s.action.is_some() {
                return Err(Error::AlreadyInUse("a reading is going on".into()));
            }
            let mut prints = lock(&self.prints).of(&login);
            prints.retain(|p| slot.is_none_or(|s| s == p.slot));
            if prints.is_empty() {
                return Err(Error::NoEnrolledPrints("no such finger".into()));
            }
            let (done, rx) = channel();
            self.send(Job::Remove { prints, done });
            rx
        };
        rx.recv().unwrap_or_else(|_| Err("the service ends".into())).map_err(Error::PrintsNotDeleted)
    }
}

struct Manager(Arc<Shared>);

#[zbus::interface(name = "net.reactivated.Fprint.Manager")]
impl Manager {
    fn get_devices(&self) -> Vec<OwnedObjectPath> {
        self.get_default_device().into_iter().collect()
    }

    fn get_default_device(&self) -> Result<OwnedObjectPath, Error> {
        match self.0.hidden() {
            Some(why) => Err(Error::NoSuchDevice(why)),
            None => OwnedObjectPath::try_from(DEVICE).map_err(|e| Error::Internal(e.to_string())),
        }
    }
}

struct Device(Arc<Shared>);

#[zbus::interface(name = "net.reactivated.Fprint.Device")]
impl Device {
    async fn claim(
        &self,
        username: &str,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> Result<(), Error> {
        let owner = self.0.allowed(&h, bus).await?;
        if username.is_empty() {
            return Err(Error::PermissionDenied("a person is needed".into()));
        }
        let mut s = lock(&self.0.state);
        if s.claim.is_some() {
            return Err(Error::AlreadyInUse("another program holds the reader".into()));
        }
        (s.claim, s.used) = (Some(Claim { owner, login: username.into() }), Instant::now());
        Ok(())
    }

    async fn release(&self, #[zbus(header)] h: Header<'_>, #[zbus(connection)] bus: &zbus::Connection) -> Result<(), Error> {
        let sender = self.0.allowed(&h, bus).await?;
        let (mut s, _) = self.0.claimed(&sender)?;
        self.0.free(&mut s);
        Ok(())
    }

    async fn list_enrolled_fingers(
        &self,
        username: &str,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> Result<Vec<String>, Error> {
        self.0.allowed(&h, bus).await?;
        let v = lock(&self.0.prints).of(username);
        if v.is_empty() {
            return Err(Error::NoEnrolledPrints("no fingers of this person".into()));
        }
        Ok(v.into_iter().map(|p| p.slot).collect())
    }

    async fn delete_enrolled_finger(
        &self,
        finger: &str,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> Result<(), Error> {
        self.0.delete(&h, bus, Some(finger)).await
    }

    async fn delete_enrolled_fingers2(&self, #[zbus(header)] h: Header<'_>, #[zbus(connection)] bus: &zbus::Connection) -> Result<(), Error> {
        self.0.delete(&h, bus, None).await
    }

    async fn verify_start(
        &self,
        finger: &str,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let sender = self.0.allowed(&h, bus).await?;
        {
            let (mut s, login) = self.0.claimed(&sender)?;
            let prints = lock(&self.0.prints).of(&login);
            let wanted = match finger {
                "any" | "" => None,
                f => Some(prints.iter().find(|p| p.slot == f).ok_or_else(|| Error::NoEnrolledPrints("no such finger".into()))?.finger),
            };
            if prints.is_empty() {
                return Err(Error::NoEnrolledPrints("no fingers of this person".into()));
            }
            let stop = self.0.begin(&mut s)?;
            self.0.send(Job::Verify { prints, wanted, stop });
        }
        let _ = Self::verify_finger_selected(&e, if finger.is_empty() { "any" } else { finger }).await;
        Ok(())
    }

    async fn verify_stop(&self, #[zbus(header)] h: Header<'_>, #[zbus(connection)] bus: &zbus::Connection) -> Result<(), Error> {
        self.end(&h, bus).await
    }

    async fn enroll_start(
        &self,
        finger: &str,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> Result<(), Error> {
        let sender = self.0.allowed(&h, bus).await?;
        if !FINGERS.contains(&finger) {
            return Err(Error::InvalidFingername(finger.into()));
        }
        let (mut s, login) = self.0.claimed(&sender)?;
        self.0.reader.can_enroll().map_err(Error::PermissionDenied)?;
        if !self.0.reader.proved(&login) {
            return Err(Error::PermissionDenied("the password of the account is needed first".into()));
        }
        let person = lock(&self.0.prints).person(&login).map_err(|e| Error::Internal(e.to_string()))?;
        let stop = self.0.begin(&mut s)?;
        self.0.send(Job::Enroll { login, person, slot: finger.into(), stop });
        Ok(())
    }

    async fn enroll_stop(&self, #[zbus(header)] h: Header<'_>, #[zbus(connection)] bus: &zbus::Connection) -> Result<(), Error> {
        self.end(&h, bus).await
    }

    #[zbus(property, name = "name")]
    fn name(&self) -> String {
        self.0.reader.name()
    }

    #[zbus(property, name = "scan-type")]
    fn scan_type(&self) -> String {
        "press".into()
    }

    /// As with `fprintd`, known only while the reader is held.
    #[zbus(property, name = "num-enroll-stages")]
    fn num_enroll_stages(&self) -> i32 {
        if lock(&self.0.state).claim.is_some() { self.0.reader.stages() as i32 } else { -1 }
    }

    #[zbus(property, name = "finger-present")]
    fn finger_present(&self) -> bool {
        self.0.touched.load(Ordering::Acquire)
    }

    #[zbus(property, name = "finger-needed")]
    fn finger_needed(&self) -> bool {
        lock(&self.0.state).action.is_some()
    }

    #[zbus(signal)]
    async fn verify_finger_selected(e: &SignalEmitter<'_>, finger: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn verify_status(e: &SignalEmitter<'_>, result: &str, done: bool) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn enroll_status(e: &SignalEmitter<'_>, result: &str, done: bool) -> zbus::Result<()>;
}

impl Device {
    async fn end(&self, h: &Header<'_>, bus: &zbus::Connection) -> Result<(), Error> {
        let sender = self.0.allowed(h, bus).await?;
        let (mut s, _) = self.0.claimed(&sender)?;
        if self.0.stop(&mut s) { Ok(()) } else { Err(Error::NoActionInProgress("no reading is going on".into())) }
    }
}

/// What `fprintd` has no word for.
struct Password(Arc<Shared>);

#[zbus::interface(name = "org.favoros.Fingerprint")]
impl Password {
    /// Where a finger is laid; Settings show it.
    #[zbus(property)]
    fn place(&self) -> String {
        self.0.reader.place().into()
    }

    /// The password of the account, already checked by the caller, through a pipe: messages of
    /// the bus stay in memory of other programs. Fingers can be added for five minutes then.
    async fn prove(
        &self,
        username: &str,
        password: zbus::zvariant::Fd<'_>,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> Result<(), Error> {
        self.0.allowed(&h, bus).await?;
        let pipe = password.as_fd().try_clone_to_owned().map_err(|e| Error::Internal(e.to_string()))?;
        // All of it is there already; a caller that keeps the pipe open must not stop the service.
        // SAFETY: a valid descriptor; only its flags are changed.
        if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
            return Err(Error::Internal(std::io::Error::last_os_error().to_string()));
        }
        let p = read_password(std::fs::File::from(pipe)).map_err(Error::Internal)?;
        lock(&self.0.state).proved = Some(Instant::now() + PROOF);
        self.0.reader.prove(username, p);
        Ok(())
    }
}

fn hint(h: Hint) -> &'static str {
    match h {
        Hint::Again => "retry-scan",
        Hint::Centre => "finger-not-centered",
        Hint::TooFast => "too-fast",
        Hint::Lift => "remove-and-retry",
    }
}

/// The thread that owns the reader. It is on from the first reading until the reader is released.
struct Worker {
    shared: Arc<Shared>,
    emitter: SignalEmitter<'static>,
    sensor: Option<Box<dyn Sensor>>,
}

impl Worker {
    fn run(mut self, jobs: Receiver<Job>) {
        for job in jobs {
            match job {
                Job::Close => {
                    self.sensor = None;
                    self.touch(false);
                }
                Job::Verify { prints, wanted, stop } => self.verify(&prints, wanted, &stop),
                Job::Enroll { login, person, slot, stop } => self.enroll(login, person, slot, &stop),
                Job::Remove { prints, done } => {
                    let _ = done.send(self.remove(&prints));
                }
            }
        }
    }

    fn touch(&self, on: bool) {
        if self.shared.touched.swap(on, Ordering::AcqRel) != on {
            let device = Device(self.shared.clone());
            let _ = zbus::block_on(device.finger_present_changed(&self.emitter));
        }
    }

    fn say(&self, enroll: bool, what: &str, done: bool, stop: &AtomicBool) {
        if !stop.load(Ordering::Acquire) {
            let _ = if enroll {
                zbus::block_on(Device::enroll_status(&self.emitter, what, done))
            } else {
                zbus::block_on(Device::verify_status(&self.emitter, what, done))
            };
        }
    }

    /// Work with the reader switched on. One that failed is started anew next time.
    fn with<T>(&mut self, work: impl FnOnce(&Self, &mut dyn Sensor) -> Result<T, Failure>) -> Result<T, Failure> {
        let mut sensor = match self.sensor.take() {
            Some(s) => s,
            None => self.shared.reader.open()?,
        };
        let r = work(self, sensor.as_mut());
        // Nobody watches the finger from here on: it must not seem to lie there for ever.
        self.touch(false);
        if !matches!(r, Err(Failure::Broken(_))) {
            self.sensor = Some(sensor);
        }
        if let Err(e @ (Failure::Broken(_) | Failure::Blocked(_))) = &r {
            eprintln!("fingerprint: {e}");
        }
        r
    }

    fn news(&self, enroll: bool, n: News, stop: &AtomicBool) {
        match n {
            News::Down => self.touch(true),
            News::Up => self.touch(false),
            News::Stage => self.say(true, "enroll-stage-passed", false, stop),
            News::Hint(h) => self.say(enroll, &format!("{}-{}", if enroll { "enroll" } else { "verify" }, hint(h)), false, stop),
        }
    }

    fn verify(&mut self, prints: &[Print], wanted: Option<u32>, stop: &AtomicBool) {
        let Some(person) = prints.first().map(|p| p.person) else { return };
        if stop.load(Ordering::Acquire) {
            return;
        }
        let r = self.with(|me, s| s.verify(person, stop, &mut |n| me.news(false, n, stop)));
        let what = match r {
            Ok(Some(f)) if prints.iter().any(|p| p.finger == f) && wanted.is_none_or(|w| w == f) => "verify-match",
            Ok(_) => "verify-no-match",
            Err(Failure::Stopped) => return,
            Err(_) => "verify-unknown-error",
        };
        self.say(false, what, true, stop);
    }

    fn enroll(&mut self, login: String, person: u32, slot: String, stop: &AtomicBool) {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let r = self.with(|me, s| {
            let finger = s.enroll(person, stop, &mut |n| me.news(true, n, stop))?;
            // Given up at the last touch: nobody would know where the finger comes from.
            if stop.load(Ordering::Acquire) {
                let _ = s.remove(person, finger);
                return Err(Failure::Stopped);
            }
            let mut prints = lock(&me.shared.prints);
            // The finger that had this name goes from the secure world too.
            let old = prints.of(&login).into_iter().find(|p| p.slot == slot);
            if let Err(e) = prints.add(Print { login, person, slot, finger }) {
                let _ = s.remove(person, finger);
                return Err(Failure::Broken(format!("the finger is not kept: {e}")));
            }
            if let Some(old) = old.filter(|o| o.finger != finger) {
                let _ = s.remove(old.person, old.finger);
            }
            Ok(())
        });
        let what = match r {
            Ok(()) => "enroll-completed",
            Err(Failure::Stopped) => return,
            Err(Failure::Full) => "enroll-data-full",
            Err(Failure::Known) => "enroll-duplicate",
            Err(_) => "enroll-failed",
        };
        self.say(true, what, true, stop);
    }

    fn remove(&mut self, prints: &[Print]) -> Result<(), String> {
        self.with(|me, s| {
            for p in prints {
                s.remove(p.person, p.finger)?;
                lock(&me.shared.prints).remove(p).map_err(|e| Failure::Broken(e.to_string()))?;
            }
            Ok(())
        })
        .map_err(|e| e.to_string())
    }
}

pub struct Service {
    shared: Arc<Shared>,
    _bus: Connection,
}

impl Service {
    /// Takes the name on the system bus. Root may use the reader, and `user`.
    pub fn start(reader: Box<dyn Reader>, prints: PathBuf, user: u32) -> Result<Self, Box<dyn std::error::Error>> {
        let (tx, jobs) = channel();
        let shared = Arc::new(Shared {
            reader,
            prints: Mutex::new(Prints::load(&prints)?),
            state: Mutex::new(State { claim: None, action: None, used: Instant::now(), proved: None }),
            jobs: Mutex::new(tx),
            touched: AtomicBool::new(false),
            user,
        });
        if let Some(why) = shared.hidden() {
            eprintln!("fingerprint: the reader is not offered: {why}");
        }
        let bus = zbus::blocking::connection::Builder::system()?
            .serve_at(MANAGER, Manager(shared.clone()))?
            .serve_at(DEVICE, Device(shared.clone()))?
            .serve_at(DEVICE, Password(shared.clone()))?
            .build()?;
        let emitter = SignalEmitter::new(bus.inner(), DEVICE)?.into_owned();
        let worker = Worker { shared: shared.clone(), emitter, sensor: None };
        std::thread::Builder::new().name("reader".into()).spawn(move || worker.run(jobs))?;
        // A program that ends lets go of the reader.
        let gone = zbus::blocking::fdo::DBusProxy::new(&bus)?.receive_name_owner_changed()?;
        let s = shared.clone();
        std::thread::Builder::new().name("clients".into()).spawn(move || {
            for change in gone {
                let Ok(a) = change.args() else { continue };
                let mut state = lock(&s.state);
                if a.new_owner.is_none() && state.claim.as_ref().is_some_and(|c| c.owner == a.name.as_str()) {
                    s.free(&mut state);
                }
            }
        })?;
        bus.request_name(NAME)?;
        Ok(Self { shared, _bus: bus })
    }

    /// Returns when nobody has held the reader for `idle` and no password is held.
    pub fn wait(&self, idle: Duration) {
        loop {
            std::thread::sleep(idle.min(Duration::from_secs(1)));
            let s = lock(&self.shared.state);
            if s.claim.is_none() && s.used.elapsed() >= idle && s.proved.is_none_or(|t| t <= Instant::now()) {
                return;
            }
        }
    }
}
