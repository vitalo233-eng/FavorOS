//! The fingerprint reader: `net.reactivated.Fprint` on the system bus.
//!
//! The service is started on demand (there is no systemd to do it) and leaves by itself when
//! nobody uses it. [`verify`] and [`enroll`] run in a thread of their own and report through a
//! callback; dropping the [`Session`] stops them and frees the reader. The other functions block
//! and belong in a background thread too.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_lite::{future, StreamExt};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

use crate::tries::{self, PasswordFirst};

const SERVICE: &str = "net.reactivated.Fprint";
const MANAGER: &str = "/net/reactivated/Fprint/Manager";
const DAEMON: &str = "/usr/libexec/fprintd";
/// The service for readers behind the secure world of phones and tablets.
const SECURE_WORLD: &str = "/usr/bin/favor-fingerprint";
/// An answer of the service to anything but a finger.
const ANSWER: Duration = Duration::from_secs(20);
/// The rest after a wrong finger; half as much again when it still lies there.
const AFTER_WRONG: Duration = Duration::from_millis(250);
/// Nobody has touched the reader for so long while a finger is being added.
const ENROLL_IDLE: Duration = Duration::from_secs(60);

/// Where a finger is laid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Place {
    /// A reader of its own, or nobody says.
    #[default]
    Pad,
    /// The power button.
    Button,
    /// Under the screen.
    Screen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reader {
    pub name: String,
    /// The finger is drawn across the reader, not laid on it.
    pub swipe: bool,
    pub place: Place,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BioError {
    /// No service on this computer.
    NoService,
    NoReader,
    /// Another program holds the reader.
    Busy,
    /// Nothing to compare with.
    NoPrints,
    /// Only root may use the reader.
    Denied,
    /// This finger is known already.
    Known,
    /// The reader's own memory is full.
    Full,
    /// Only the password is accepted now.
    PasswordFirst(PasswordFirst),
    /// Nobody touched the reader.
    Idle,
    /// The reader or the service went away or failed.
    Failed,
}

impl std::fmt::Display for BioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoService => "no fingerprint service",
            Self::NoReader => "no fingerprint reader",
            Self::Busy => "the fingerprint reader is in use",
            Self::NoPrints => "no fingerprints of this person",
            Self::Denied => "not allowed to use the fingerprint reader",
            Self::Known => "this finger is known already",
            Self::Full => "the fingerprint reader has no room",
            Self::PasswordFirst(_) => "the password comes first",
            Self::Idle => "nobody touched the fingerprint reader",
            Self::Failed => "the fingerprint reader failed",
        })
    }
}

impl std::error::Error for BioError {}

/// Why the reader wants the finger once more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Again,
    Lift,
    Centre,
    TooShort,
    TooFast,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Ready for a finger.
    Waiting,
    /// A finger is on the reader.
    Reading,
    Again(Hint),
    /// Not a finger of this person; the reader waits for the next one.
    Wrong,
    /// A finger of this person. The session is over.
    Right,
    /// Adding: so many readings of so many are done.
    Stage { done: u32, of: u32 },
    /// Adding: the finger is kept. The session is over.
    Added,
    /// The reader does not answer; the session tries again by itself.
    Away,
    /// The session is over.
    Ended(BioError),
}

/// A running [`verify`] or [`enroll`]. Dropped: stopped, and nothing more is reported.
pub struct Session {
    live: Arc<AtomicBool>,
    _stop: async_channel::Sender<()>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}

struct Report {
    live: Arc<AtomicBool>,
    sink: Box<dyn FnMut(Event) + Send>,
}

impl Report {
    fn tell(&mut self, e: Event) {
        if self.live.load(Ordering::Acquire) {
            (self.sink)(e);
        }
    }
}

fn run<F, Fut>(name: &str, sink: impl FnMut(Event) + Send + 'static, work: F) -> Session
where
    F: FnOnce(Report, async_channel::Receiver<()>) -> Fut + Send + 'static,
    Fut: Future<Output = ()>,
{
    let live = Arc::new(AtomicBool::new(true));
    let (stop, stopped) = async_channel::bounded(1);
    let report = Report { live: live.clone(), sink: Box::new(sink) };
    let _ = std::thread::Builder::new().name(name.into()).spawn(move || async_io::block_on(work(report, stopped)));
    Session { live, _stop: stop }
}

fn error(e: &zbus::Error) -> BioError {
    let zbus::Error::MethodError(name, ..) = e else { return BioError::Failed };
    match name.as_str().rsplit('.').next().unwrap_or_default() {
        "NoSuchDevice" => BioError::NoReader,
        "AlreadyInUse" => BioError::Busy,
        "NoEnrolledPrints" => BioError::NoPrints,
        "PermissionDenied" | "AccessDenied" => BioError::Denied,
        "ServiceUnknown" | "NameHasNoOwner" => BioError::NoService,
        _ => BioError::Failed,
    }
}

async fn within<T>(time: Duration, work: impl Future<Output = Result<T, BioError>>) -> Result<T, BioError> {
    future::or(work, async {
        async_io::Timer::after(time).await;
        Err(BioError::Failed)
    })
    .await
}

/// The service this device needs: `special` says itself whether its reader is here.
fn daemon<'a>(special: &'a str, usual: &'a str) -> Option<&'a str> {
    let present = || {
        let mut c = Command::new(special);
        c.arg("present").env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        c.status().is_ok_and(|s| s.success())
    };
    if Path::new(special).is_file() && present() {
        return Some(special);
    }
    Path::new(usual).is_file().then_some(usual)
}

/// Starts the service. It leaves by itself; the thread only collects it.
fn start_daemon() -> bool {
    // SAFETY: geteuid is always safe.
    if unsafe { libc::geteuid() } != 0 {
        return false;
    }
    let Some(program) = daemon(SECURE_WORLD, DAEMON) else { return false };
    let mut c = Command::new(program);
    c.env_clear().env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin").current_dir("/");
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    let Ok(mut child) = c.spawn() else { return false };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    true
}

struct Device {
    /// Holds the claim: the service frees the reader when the connection goes.
    _bus: Connection,
    proxy: Proxy<'static>,
}

impl Device {
    async fn find() -> Result<Self, BioError> {
        let bus = Connection::system().await.map_err(|_| BioError::NoService)?;
        let dbus = zbus::fdo::DBusProxy::new(&bus).await.map_err(|_| BioError::NoService)?;
        let name = zbus::names::BusName::try_from(SERVICE).map_err(|_| BioError::NoService)?;
        let there = || async { dbus.name_has_owner(name.as_ref()).await.unwrap_or(false) };
        if !there().await {
            let until = Instant::now() + Duration::from_secs(8);
            // Not started here: the bus may know how (another service with this interface).
            if !start_daemon() && !there().await {
                let w = zbus::names::WellKnownName::try_from(SERVICE).map_err(|_| BioError::NoService)?;
                dbus.start_service_by_name(w, 0).await.map_err(|_| BioError::NoService)?;
            }
            while !there().await {
                if Instant::now() > until {
                    return Err(BioError::NoService);
                }
                async_io::Timer::after(Duration::from_millis(40)).await;
            }
        }
        let manager = Proxy::new(&bus, SERVICE, MANAGER, "net.reactivated.Fprint.Manager").await.map_err(|e| error(&e))?;
        let path: OwnedObjectPath = manager.call("GetDefaultDevice", &()).await.map_err(|e| error(&e))?;
        let proxy = Proxy::new(&bus, SERVICE, path, "net.reactivated.Fprint.Device").await.map_err(|e| error(&e))?;
        Ok(Self { _bus: bus, proxy })
    }

    async fn call(&self, method: &str, arg: Option<&str>) -> Result<(), BioError> {
        let r = match arg {
            Some(a) => self.proxy.call_method(method, &(a,)).await,
            None => self.proxy.call_method(method, &()).await,
        };
        r.map(|_| ()).map_err(|e| error(&e))
    }

    /// The reader, held for this person.
    async fn claim(login: &str) -> Result<Self, BioError> {
        let d = Self::find().await?;
        d.call("Claim", Some(login)).await?;
        Ok(d)
    }

    async fn info(&self) -> Reader {
        let swipe = self.proxy.get_property::<String>("scan-type").await.is_ok_and(|t| t == "swipe");
        Reader { name: self.proxy.get_property("name").await.unwrap_or_default(), swipe, place: self.place().await }
    }

    /// Only our own service says it.
    async fn place(&self) -> Place {
        let own = Proxy::new(&self._bus, SERVICE, self.proxy.path().to_owned(), "org.favoros.Fingerprint").await;
        let Ok(own) = own else { return Place::Pad };
        match own.get_property::<String>("Place").await.as_deref() {
            Ok("button") => Place::Button,
            Ok("screen") => Place::Screen,
            _ => Place::Pad,
        }
    }

    async fn touched(&self) -> bool {
        self.proxy.get_property("finger-present").await.unwrap_or(false)
    }

    async fn release(&self, stop: &str) {
        let _ = within(Duration::from_secs(5), async {
            let _ = self.call(stop, None).await;
            self.call("Release", None).await
        })
        .await;
    }
}

/// The reader of this computer. Starts the service, so ask only when it is of use.
pub fn reader() -> Result<Reader, BioError> {
    async_io::block_on(within(ANSWER, async { Ok(Device::find().await?.info().await) }))
}

/// The fingers the service has for `login` (names as in [`crate::policy::SLOTS`]).
pub fn enrolled(login: &str) -> Result<Vec<String>, BioError> {
    async_io::block_on(within(ANSWER, async {
        let d = Device::find().await?;
        match d.proxy.call("ListEnrolledFingers", &(login,)).await {
            Ok(v) => Ok(v),
            Err(e) if error(&e) == BioError::NoPrints => Ok(Vec::new()),
            Err(e) => Err(error(&e)),
        }
    }))
}

/// Whether the reader of this device lets nobody add a finger without the password
/// ([`prove`]). It is a program that is asked, so not for the thread of a window.
pub fn wants_password() -> bool {
    Path::new(SECURE_WORLD).is_file() && daemon(SECURE_WORLD, DAEMON) == Some(SECURE_WORLD)
}

/// Gives the reader the password of `login`, which the caller has just checked. Fingers can be
/// added for five minutes then.
pub fn prove(login: &str, password: &str) -> Result<(), BioError> {
    use std::io::Write;
    let (from, mut to) = std::io::pipe().map_err(|_| BioError::Failed)?;
    // Fits into the pipe: nobody has to read meanwhile.
    if password.len() > 1024 {
        return Err(BioError::Failed);
    }
    to.write_all(password.as_bytes()).map_err(|_| BioError::Failed)?;
    drop(to);
    async_io::block_on(within(ANSWER, async {
        let d = Device::find().await?;
        let fd = zbus::zvariant::Fd::from(std::os::fd::OwnedFd::from(from));
        let i = Proxy::new(&d._bus, SERVICE, d.proxy.path().to_owned(), "org.favoros.Fingerprint").await.map_err(|e| error(&e))?;
        i.call_method("Prove", &(login, fd)).await.map(|_| ()).map_err(|e| error(&e))
    }))
}

/// Deletes one finger, from the reader's own memory too.
pub fn remove(login: &str, slot: &str) -> Result<(), BioError> {
    delete(login, "DeleteEnrolledFinger", Some(slot))
}

pub fn remove_all(login: &str) -> Result<(), BioError> {
    delete(login, "DeleteEnrolledFingers2", None)
}

fn delete(login: &str, method: &str, arg: Option<&str>) -> Result<(), BioError> {
    async_io::block_on(within(ANSWER, async {
        let d = Device::claim(login).await?;
        let r = d.call(method, arg).await;
        let _ = d.call("Release", None).await;
        match r {
            Err(BioError::NoPrints) => Ok(()),
            r => r,
        }
    }))
}

/// What one round with the reader came to.
enum Round {
    Stopped,
    Failed(BioError),
    Done(String),
}

/// One `VerifyStart` or `EnrollStart` until its last status. `status` gets every status that is
/// not the last, and `None` when a finger touches the reader.
async fn round(
    d: &Device,
    (start, stop, signal): (&'static str, &'static str, &'static str),
    slot: &str,
    stopped: &async_channel::Receiver<()>,
    idle: Option<Duration>,
    mut status: impl FnMut(Option<&str>),
) -> Round {
    enum Next {
        Stopped,
        Gone,
        Idle,
        Touch(bool),
        Status(String, bool),
    }
    let (Ok(mut results), Ok(mut owner)) = (d.proxy.receive_signal(signal).await, d.proxy.receive_owner_changed().await) else {
        return Round::Failed(BioError::Failed);
    };
    let mut touch = d.proxy.receive_property_changed::<bool>("finger-present").await;
    if let Err(e) = within(ANSWER, d.call(start, Some(slot))).await {
        return Round::Failed(e);
    }
    status(Some(""));
    let mut down = false;
    let end = loop {
        let next = async {
            match results.next().await.map(|m| m.body().deserialize::<(String, bool)>()) {
                Some(Ok((what, done))) => Next::Status(what, done),
                _ => Next::Gone,
            }
        };
        let next = future::or(next, async {
            let _ = stopped.recv().await;
            Next::Stopped
        });
        let next = future::or(next, async {
            loop {
                match owner.next().await {
                    Some(Some(_)) => {}
                    _ => return Next::Gone,
                }
            }
        });
        let next = future::or(next, async {
            match touch.next().await {
                Some(p) => Next::Touch(p.get().await.unwrap_or(false)),
                None => future::pending().await,
            }
        });
        let next = future::or(next, async {
            match idle {
                Some(t) => async_io::Timer::after(t).await,
                None => future::pending().await,
            };
            Next::Idle
        });
        match next.await {
            Next::Stopped => break Round::Stopped,
            Next::Gone => return Round::Failed(BioError::Failed),
            Next::Idle => break Round::Failed(BioError::Idle),
            Next::Touch(on) => {
                if on != down {
                    status(if on { None } else { Some("") });
                }
                down = on;
            }
            Next::Status(what, true) => break Round::Done(what),
            Next::Status(what, false) => status(Some(&what)),
        }
    };
    let _ = within(Duration::from_secs(5), d.call(stop, None)).await;
    end
}

fn hint(status: &str) -> Hint {
    match status.split_once('-').map_or("", |(_, s)| s) {
        "remove-and-retry" => Hint::Lift,
        "finger-not-centered" => Hint::Centre,
        "swipe-too-short" => Hint::TooShort,
        "too-fast" => Hint::TooFast,
        _ => Hint::Again,
    }
}

/// Sleeps; `false` when the session was stopped meanwhile.
async fn rest(stopped: &async_channel::Receiver<()>, time: Duration) -> bool {
    future::or(
        async {
            let _ = stopped.recv().await;
            false
        },
        async {
            async_io::Timer::after(time).await;
            true
        },
    )
    .await
}

/// Waits for a finger of `login`, also right after a start of the computer (who wants the password
/// first asks [`crate::ready`]), until it comes, the tries are used up or the session is
/// dropped. Wrong fingers are counted in `root`; a failing reader is tried again ever more
/// rarely, so this can stay on for as long as the screen is locked.
pub fn verify(root: &Path, login: &str, sink: impl FnMut(Event) + Send + 'static) -> Session {
    let (root, login) = (root.to_path_buf(), login.to_string());
    run("favor-finger", sink, move |report, stopped| verifying(root, login, report, stopped))
}

async fn verifying(root: PathBuf, login: String, mut report: Report, stopped: async_channel::Receiver<()>) {
    let mut failures = 0u32;
    loop {
        if tries::used_up(&root, &login) {
            return report.tell(Event::Ended(BioError::PasswordFirst(PasswordFirst::TriesUsedUp)));
        }
        let claimed = future::or(async { Some(within(ANSWER, Device::claim(&login)).await) }, async {
            let _ = stopped.recv().await;
            None
        })
        .await;
        let failed = match claimed {
            None => return,
            Some(Err(e)) => e,
            Some(Ok(d)) => {
                let end = with_claim(&d, &root, &login, &mut report, &stopped, &mut failures).await;
                d.release("VerifyStop").await;
                match end {
                    Some(e) => e,
                    None => return,
                }
            }
        };
        match failed {
            BioError::Busy | BioError::Failed => {
                report.tell(Event::Away);
                failures += 1;
                let wait = Duration::from_millis(500 << failures.min(7));
                if !rest(&stopped, wait).await {
                    return;
                }
            }
            e => return report.tell(Event::Ended(e)),
        }
    }
}

/// Verifies with the reader held. `None`: the session is over and has said so.
async fn with_claim(
    d: &Device,
    root: &Path,
    login: &str,
    report: &mut Report,
    stopped: &async_channel::Receiver<()>,
    failures: &mut u32,
) -> Option<BioError> {
    loop {
        let started = Instant::now();
        let r = round(d, ("VerifyStart", "VerifyStop", "VerifyStatus"), "any", stopped, None, |s| {
            report.tell(match s {
                Some("") => Event::Waiting,
                Some(s) => Event::Again(hint(s)),
                None => Event::Reading,
            });
        })
        .await;
        match r {
            Round::Stopped => return None,
            Round::Failed(e) => {
                // It had worked for a while (a sleep of the computer ends it): soon again.
                if started.elapsed() > Duration::from_secs(30) {
                    *failures = 0;
                }
                return Some(e);
            }
            Round::Done(s) => match s.as_str() {
                "verify-match" => {
                    // Stopped meanwhile (another person was picked, the password was right): the
                    // finger counts for nothing.
                    if report.live.load(Ordering::Acquire) {
                        tries::right(root, login);
                    }
                    report.tell(Event::Right);
                    return None;
                }
                "verify-no-match" => {
                    *failures = 0;
                    let last = tries::wrong(root, login);
                    report.tell(Event::Wrong);
                    if last {
                        report.tell(Event::Ended(BioError::PasswordFirst(PasswordFirst::TriesUsedUp)));
                        return None;
                    }
                    // One touch is one try: the finger has to leave the reader. Not every reader says
                    // that it has, and nobody waits longer than half a second to try again.
                    if !rest(stopped, AFTER_WRONG).await {
                        return None;
                    }
                    let until = Instant::now() + AFTER_WRONG / 2;
                    loop {
                        if !d.touched().await || Instant::now() > until {
                            break;
                        }
                        if !rest(stopped, Duration::from_millis(50)).await {
                            return None;
                        }
                    }
                }
                _ => return Some(BioError::Failed),
            },
        }
    }
}

/// Adds a finger of `login` as `slot`. The caller has checked the password, and [`prove`]d it to
/// a reader that [`wants_password`].
pub fn enroll(login: &str, slot: &str, sink: impl FnMut(Event) + Send + 'static) -> Session {
    let (login, slot) = (login.to_string(), slot.to_string());
    run("favor-finger-add", sink, move |report, stopped| enrolling(login, slot, report, stopped))
}

async fn enrolling(login: String, slot: String, mut report: Report, stopped: async_channel::Receiver<()>) {
    // The lock screen may still be letting go of the reader.
    let mut d = Err(BioError::Busy);
    for _ in 0..6 {
        d = within(ANSWER, Device::claim(&login)).await;
        if !matches!(d, Err(BioError::Busy)) || !rest(&stopped, Duration::from_millis(500)).await {
            break;
        }
    }
    let d = match d {
        Ok(d) => d,
        Err(e) => return report.tell(Event::Ended(e)),
    };
    // Known only while the reader is held.
    let of = d.proxy.get_property::<i32>("num-enroll-stages").await.unwrap_or(1).clamp(1, 100) as u32;
    let mut done = 0;
    let r = round(&d, ("EnrollStart", "EnrollStop", "EnrollStatus"), &slot, &stopped, Some(ENROLL_IDLE), |s| {
        report.tell(match s {
            Some("") => Event::Waiting,
            Some("enroll-stage-passed") => {
                // Some readers ask for more readings than they said; the last one is the end.
                done = (done + 1).min(of.saturating_sub(1));
                Event::Stage { done, of }
            }
            Some(s) => Event::Again(hint(s)),
            None => Event::Reading,
        });
    })
    .await;
    let _ = within(Duration::from_secs(5), d.call("Release", None)).await;
    report.tell(match r {
        Round::Stopped => return,
        Round::Failed(e) => Event::Ended(e),
        Round::Done(s) => match s.as_str() {
            "enroll-completed" => Event::Added,
            "enroll-duplicate" => Event::Ended(BioError::Known),
            "enroll-data-full" => Event::Ended(BioError::Full),
            _ => Event::Ended(BioError::Failed),
        },
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_of_this_device() {
        let d = tempfile::tempdir().unwrap();
        let program = |name: &str, code: u8| {
            let p = d.path().join(name);
            // Written by another process: a file open for writing here, in a child of another test, is
            // "busy" and does not run.
            let text = format!("printf '#!/bin/sh\\n[ \"$1\" = present ] && exit {code}\\n' > \"$0\"; chmod 755 \"$0\"");
            assert!(std::process::Command::new("sh").arg("-c").arg(text).arg(&p).status().unwrap().success());
            p.to_string_lossy().into_owned()
        };
        let (yes, no, usual) = (program("yes", 0), program("no", 1), program("usual", 1));
        assert_eq!(daemon(&yes, &usual), Some(yes.as_str()));
        assert_eq!(daemon(&no, &usual), Some(usual.as_str()));
        assert_eq!(daemon("/nowhere", &usual), Some(usual.as_str()));
        assert_eq!(daemon(&no, "/nowhere"), None);
    }
}
