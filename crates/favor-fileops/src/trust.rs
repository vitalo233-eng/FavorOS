//! What a person decided about programs: allowed or blocked files, blocked programs, and the
//! journal of it. One place for everything that starts programs: scripts, Windows programs,
//! AppImage and other Linux programs.
//!
//! `~/.local/share/favoros/trust/decisions.json` holds what counts now, `journal.jsonl` beside it
//! only grows (up to [`JOURNAL_LINES`] and [`JOURNAL_DAYS`]). What the administrator blocked for
//! everybody is in `<system>/system/trust.json`, which only root writes.
//!
//! Files are known by SHA-256. A file that has not changed since (device, inode, size, ctime) is
//! not read again.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use favor_config::i18n::pick;
use favor_config::tr;
use serde::{Deserialize, Serialize};

pub use crate::scripts::Origin;
use crate::scripts;

/// Allowed files that are kept; the oldest go first. Blocks are never dropped.
const ALLOWED: usize = 4000;
pub const JOURNAL_LINES: usize = 1000;
pub const JOURNAL_DAYS: i64 = 90;
/// Nothing of ours grows beyond this: a larger file is not read.
const LARGEST: u64 = 16 << 20;

/// One state of one file: another file at the path, or a write to this one, changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub changed: (i64, i64),
}

impl FileId {
    pub fn of(m: &fs::Metadata) -> Self {
        Self { dev: m.dev(), ino: m.ino(), size: m.size(), changed: (m.ctime(), m.ctime_nsec()) }
    }

    pub fn at(path: &Path) -> io::Result<Self> {
        fs::metadata(path).map(|m| Self::of(&m))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum System {
    Windows,
    Linux,
    Android,
    Script,
}

/// Who decided. `Other` is a value of a later version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    User,
    Admin,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Allowed,
    Blocked,
}

/// What the signature said when the person decided.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Signature {
    None,
    Valid,
    /// There is one, but it does not confirm the publisher.
    Unconfirmed,
    Damaged,
    Revoked,
    /// Not looked at: scripts, packages without a check.
    #[default]
    #[serde(other)]
    Unchecked,
}

/// What is remembered about a file or a program, for the lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    pub name: String,
    pub system: System,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Origin>,
    /// Confirmed by the signature, else empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    #[serde(default)]
    pub signature: Signature,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    File {
        sha256: String,
        /// Where it was then, without links. Empty for lists of older versions.
        #[serde(default)]
        path: PathBuf,
        /// Of the contents; 0 when it is not known.
        #[serde(default)]
        size: u64,
        /// Places where these contents were seen unchanged.
        #[serde(default)]
        places: Vec<FileId>,
    },
    /// An installed program by its names: menu entry, package, folder. See [`crate::trust_apps`].
    App { ids: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub answer: Answer,
    pub what: What,
    pub about: About,
    pub by: By,
    /// Login of who decided.
    #[serde(default)]
    pub who: String,
    pub when: i64,
}

impl Entry {
    pub fn sha256(&self) -> Option<&str> {
        match &self.what {
            What::File { sha256, .. } => Some(sha256),
            What::App { .. } => None,
        }
    }

    /// Where the file was; empty for a program.
    pub fn path(&self) -> &Path {
        match &self.what {
            What::File { path, .. } => path,
            What::App { .. } => Path::new(""),
        }
    }

    fn same_thing(&self, other: &What) -> bool {
        match (&self.what, other) {
            (What::File { sha256: a, .. }, What::File { sha256: b, .. }) => a == b,
            (What::App { ids: a }, What::App { ids: b }) => a == b,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decisions {
    #[serde(default)]
    pub entries: Vec<Entry>,
}

// ───────────────────────────── Places ─────────────────────────────

/// The folders of one person and of the administrator.
#[derive(Debug, Clone)]
pub struct Store {
    /// `~/.local/share/favoros`
    pub own: PathBuf,
    /// `<system>/system/trust.json`
    pub admin: PathBuf,
}

impl Store {
    pub fn system() -> Self {
        Self { own: favor_config::user_home().join(".local/share/favoros"), admin: favor_config::favor_root().join("system/trust.json") }
    }

    #[cfg(test)]
    pub(crate) fn at(dir: &Path) -> Self {
        Self { own: dir.join("own"), admin: dir.join("admin.json") }
    }

    fn dir(&self) -> PathBuf {
        self.own.join("trust")
    }

    fn decisions(&self) -> PathBuf {
        self.dir().join("decisions.json")
    }

    fn journal(&self) -> PathBuf {
        self.dir().join("journal.jsonl")
    }

    /// There while the person blocks anything.
    pub fn marker(&self) -> PathBuf {
        self.dir().join("blocked")
    }

    fn blocks_anything(&self) -> bool {
        self.marker().exists() || self.admin.exists()
    }

    /// Hashes of scripts allowed in 0.6.99 and before.
    fn old_scripts(&self) -> PathBuf {
        self.own.join("scripts-allowed")
    }
}

/// A plain file of a sane size. Programs of the person can put anything at these names, and the
/// desktop itself reads them: a pipe there must not hold it up.
pub(crate) fn read(path: &Path) -> Option<String> {
    let f = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path).ok()?;
    if !f.metadata().is_ok_and(|m| m.is_file() && m.len() <= LARGEST) {
        return None;
    }
    let mut s = Vec::new();
    f.take(LARGEST).read_to_end(&mut s).ok()?;
    Some(String::from_utf8_lossy(&s).into_owned())
}

/// Runs `f` with the rights of the owner of `home` when this process is root: a link the person's
/// programs left in the folder leads root nowhere, and new files are the person's.
pub(crate) fn as_owner<R: Send>(home: &Path, f: impl FnOnce() -> R + Send) -> io::Result<R> {
    // SAFETY: geteuid is always safe.
    if unsafe { libc::geteuid() } != 0 {
        return Ok(f());
    }
    let mut dir = home;
    let owner = loop {
        match fs::metadata(dir) {
            Ok(m) => break (m.uid(), m.gid()),
            Err(e) => dir = dir.parent().ok_or(e)?,
        }
    };
    if owner.0 == 0 {
        return Ok(f());
    }
    std::thread::scope(|s| {
        s.spawn(move || {
            let (uid, gid) = (owner.0 as libc::c_long, owner.1 as libc::c_long);
            // SAFETY: the bare calls change this one thread, which ends with the work.
            let ok = unsafe {
                libc::syscall(libc::SYS_setgroups, 0 as libc::c_long, std::ptr::null::<libc::gid_t>()) == 0
                    && libc::syscall(libc::SYS_setresgid, gid, gid, gid) == 0
                    && libc::syscall(libc::SYS_setresuid, uid, uid, uid) == 0
            };
            if ok { Ok(f()) } else { Err(io::Error::last_os_error()) }
        })
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("trust: writing failed")))
    })
}

pub(crate) fn replace(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let new = path.with_extension(format!("new-{}", std::process::id()));
    let _ = fs::remove_file(&new);
    let done = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&new)
        .and_then(|mut f| {
            f.write_all(data)?;
            f.sync_all()
        })
        .and_then(|()| fs::rename(&new, path));
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
}

/// Held while the file beside it is read and written again.
pub(crate) struct Lock(#[allow(dead_code)] File);

impl Lock {
    pub(crate) fn take(path: &Path) -> io::Result<Self> {
        let f = fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
        // Nobody holds it for longer than a write; something stuck must not stop the desktop.
        for _ in 0..100 {
            // SAFETY: a descriptor of our own.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Self(f));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "trust: busy"))
    }
}

/// `26.12.2026 07:05`, in the time of this computer.
pub fn date(unix: i64) -> String {
    // SAFETY: a plain C structure filled by the call.
    let t = unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(unix as libc::time_t), &mut t);
        t
    };
    format!("{:02}.{:02}.{} {:02}:{:02}", t.tm_mday, t.tm_mon + 1, t.tm_year + 1900, t.tm_hour, t.tm_min)
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

// ───────────────────────────── Decisions ─────────────────────────────

impl Decisions {
    fn load(path: &Path) -> Self {
        read(path).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// The person's own decisions.
    pub fn own(store: &Store) -> Self {
        let mut d = Self::load(&store.decisions());
        d.take_old_scripts(store);
        d
    }

    /// What the administrator blocked for everybody.
    pub fn admin(store: &Store) -> Self {
        let mut d = Self::load(&store.admin);
        d.entries.retain(|e| e.answer == Answer::Blocked);
        for e in &mut d.entries {
            e.by = By::Admin;
        }
        d
    }

    fn take_old_scripts(&mut self, store: &Store) {
        let Some(text) = read(&store.old_scripts()) else { return };
        for h in text.lines().filter(|l| l.len() == 64 && l.bytes().all(|b| b.is_ascii_hexdigit())) {
            if self.entries.iter().any(|e| e.sha256() == Some(h)) {
                continue;
            }
            let about = About { name: String::new(), system: System::Script, from: None, publisher: String::new(), signature: Signature::Unchecked };
            let what = What::File { sha256: h.into(), path: PathBuf::new(), size: 0, places: vec![] };
            self.entries.push(Entry { answer: Answer::Allowed, what, about, by: By::User, who: String::new(), when: 0 });
        }
    }

    fn put(&mut self, mut e: Entry) {
        if let What::File { sha256, places, .. } = &mut e.what {
            for old in &self.entries {
                match &old.what {
                    What::File { sha256: h, places: seen, .. } if h == sha256 => {
                        for p in seen {
                            if !places.contains(p) {
                                places.push(*p);
                            }
                        }
                    }
                    _ => {}
                }
            }
            // The newest first; a file cannot have been in very many places.
            places.truncate(16);
        }
        // One place holds one file: whatever else was there is gone.
        if let What::File { places, .. } = &e.what {
            for old in &mut self.entries {
                if let What::File { places: p, .. } = &mut old.what {
                    p.retain(|x| !places.iter().any(|n| (n.dev, n.ino) == (x.dev, x.ino) && n != x));
                }
            }
        }
        self.entries.retain(|o| !o.same_thing(&e.what));
        self.entries.push(e);
        let allowed = self.entries.iter().filter(|e| e.answer == Answer::Allowed).count();
        let mut extra = allowed.saturating_sub(ALLOWED);
        self.entries.retain(|e| {
            let old = extra > 0 && e.answer == Answer::Allowed;
            extra -= old as usize;
            !old
        });
    }

    /// These very contents were allowed at this place and nothing was written since.
    fn allows(&self, id: &FileId) -> bool {
        self.entries.iter().any(|e| e.answer == Answer::Allowed && matches!(&e.what, What::File { places, .. } if places.contains(id)))
    }

    fn of_contents(&self, hash: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.sha256() == Some(hash))
    }
}

/// Changes the person's decisions under a lock.
fn change<R: Send>(store: &Store, f: impl FnOnce(&mut Decisions) -> R + Send) -> io::Result<R> {
    as_owner(&store.own, || {
        make_dir(&store.dir())?;
        let _lock = Lock::take(&store.dir().join("lock"))?;
        // Written by a later version, or damaged: it is not thrown away for one answer.
        if let Some(t) = read(&store.decisions()) {
            if serde_json::from_str::<Decisions>(&t).is_err() {
                let _ = fs::rename(store.decisions(), store.dir().join("decisions.unreadable.json"));
            }
        }
        let mut d = Decisions::own(store);
        let r = f(&mut d);
        replace(&store.decisions(), &serde_json::to_vec(&d).map_err(io::Error::other)?, 0o600)?;
        let _ = fs::remove_file(store.old_scripts());
        // For those who only need to know whether anything is blocked at all: the Windows layer
        // looks before every new process, and xdg-open.
        if d.entries.iter().any(|e| e.answer == Answer::Blocked) {
            replace(&store.marker(), b"", 0o600)?;
        } else {
            let _ = fs::remove_file(store.marker());
        }
        Ok(r)
    })?
}

/// Changes what the administrator blocked for everybody; only root can.
fn change_admin<R>(store: &Store, f: impl FnOnce(&mut Decisions) -> R) -> io::Result<R> {
    if let Some(dir) = store.admin.parent() {
        fs::create_dir_all(dir)?;
    }
    let _lock = Lock::take(&store.admin.with_extension("lock"))?;
    let mut d = Decisions::admin(store);
    let r = f(&mut d);
    // Its presence says that something is blocked.
    if d.entries.is_empty() {
        match fs::remove_file(&store.admin) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    } else {
        replace(&store.admin, &serde_json::to_vec(&d).map_err(io::Error::other)?, 0o644)?;
    }
    Ok(r)
}

fn make_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Login of the person at the screen.
fn login() -> String {
    favor_config::user_home().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Remembers the answer "run" for these contents, seen as `id`.
pub fn allow(store: &Store, path: &Path, sha256: &str, id: FileId, about: About) -> io::Result<()> {
    let e = Entry {
        answer: Answer::Allowed,
        what: What::File { sha256: sha256.into(), path: real(path), size: id.size, places: vec![id] },
        about,
        by: By::User,
        who: login(),
        when: now(),
    };
    note(store, Event::Allowed, &e.about, path);
    change(store, |d| d.put(e))
}

// ───────────────────────────── Blocks ─────────────────────────────

/// Names of a program or one file, to block it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// See [`crate::trust_apps`].
    App(Vec<String>),
    File(PathBuf),
}

/// Blocks a program or a file; `for_all` is a decision of the administrator (needs root).
pub fn block(store: &Store, subject: &Subject, about: About, for_all: bool) -> io::Result<()> {
    let (what, path) = match subject {
        Subject::App(ids) if ids.is_empty() => return Err(io::Error::new(io::ErrorKind::InvalidInput, "no name of the program")),
        Subject::App(ids) => (What::App { ids: ids.clone() }, PathBuf::new()),
        Subject::File(path) => {
            let file = open_plain(path)?;
            let id = FileId::of(&file.metadata()?);
            let sha256 = hash(&file)?;
            (What::File { sha256, path: real(path), size: id.size, places: vec![id] }, path.clone())
        }
    };
    let by = if for_all { By::Admin } else { By::User };
    let e = Entry { answer: Answer::Blocked, what, about: about.clone(), by, who: login(), when: now() };
    if for_all {
        change_admin(store, |d| d.put(e))?;
    } else {
        change(store, |d| d.put(e))?;
    }
    note_by(store, Event::Blocked, by, &about, &path);
    Ok(())
}

/// Blocks what was allowed before, as it was then: the file may be gone.
pub fn block_known(store: &Store, entry: &Entry) -> io::Result<()> {
    let e = Entry { answer: Answer::Blocked, by: By::User, who: login(), when: now(), ..entry.clone() };
    change(store, |d| d.put(e))?;
    note(store, Event::Blocked, &entry.about, entry.path());
    Ok(())
}

/// What counts now, the administrator's word first, then the newest.
pub fn decisions(store: &Store) -> Vec<Entry> {
    let mut own = Decisions::own(store).entries;
    let mut all = Decisions::admin(store).entries;
    all.sort_by_key(|e| std::cmp::Reverse(e.when));
    own.sort_by_key(|e| std::cmp::Reverse(e.when));
    all.extend(own);
    all
}

/// Forgets a decision: a blocked program starts again, an allowed file is asked about again.
pub fn forget(store: &Store, entry: &Entry) -> io::Result<()> {
    let drop = |d: &mut Decisions| d.entries.retain(|e| !(e.answer == entry.answer && e.same_thing(&entry.what)));
    if entry.by == By::Admin {
        change_admin(store, drop)?;
    } else {
        change(store, drop)?;
    }
    let event = if entry.answer == Answer::Blocked { Event::Unblocked } else { Event::Forgotten };
    note_by(store, event, entry.by, &entry.about, entry.path());
    Ok(())
}

/// What blocks a start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub entry: Entry,
    /// The contents are new, but the administrator blocked the former file at this place: they
    /// decide about this one too.
    pub replaced: bool,
}

fn open_plain(path: &Path) -> io::Result<File> {
    let f = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    if f.metadata()?.is_file() { Ok(f) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file")) }
}

/// Is a program with one of these names, or one of these files, blocked? The administrator's
/// word comes first.
pub fn stop(store: &Store, ids: &[String], files: &[PathBuf]) -> Option<Stop> {
    if !store.blocks_anything() {
        return None;
    }
    let (admin, own) = (Decisions::admin(store), Decisions::own(store));
    let blocked = || admin.entries.iter().chain(&own.entries).filter(|e| e.answer == Answer::Blocked);
    let app = blocked().find(|e| matches!(&e.what, What::App { ids: b } if b.iter().any(|b| crate::trust_apps::covers(b, ids, files))));
    if let Some(e) = app {
        return Some(Stop { entry: e.clone(), replaced: false });
    }
    files.iter().find_map(|f| stop_file(&admin, &own, f))
}

fn stop_file(admin: &Decisions, own: &Decisions, path: &Path) -> Option<Stop> {
    let blocked = || {
        admin.entries.iter().chain(&own.entries).filter(|e| e.answer == Answer::Blocked).filter_map(|e| match &e.what {
            What::File { sha256, path, size, places } => Some((e, sha256, path, *size, places)),
            What::App { .. } => None,
        })
    };
    blocked().next()?;
    // The file itself, whatever link leads to it.
    let file = open_plain(path).ok()?;
    let id = FileId::of(&file.metadata().ok()?);
    let found = blocked().find(|(.., places)| places.contains(&id)).or_else(|| {
        // Its contents are read only when they can be the blocked ones.
        blocked().any(|(.., size, _)| size == 0 || size == id.size).then(|| hash(&file).ok()).flatten().and_then(|h| blocked().find(|(_, sha256, ..)| **sha256 == h))
    });
    if let Some((e, ..)) = found {
        return Some(Stop { entry: e.clone(), replaced: false });
    }
    let here = real(path);
    blocked().find(|(e, _, path, ..)| e.by == By::Admin && **path == here).map(|(e, ..)| Stop { entry: e.clone(), replaced: true })
}

/// The person blocked another file that had this name: the new one is asked about, and told so.
pub fn blocked_before(store: &Store, path: &Path) -> bool {
    if !store.marker().exists() {
        return false;
    }
    let here = real(path);
    Decisions::own(store).entries.iter().any(|e| e.answer == Answer::Blocked && matches!(&e.what, What::File { path, .. } if *path == here))
}

/// The same contents at another place: nothing new was decided.
pub fn seen_again(store: &Store, sha256: &str, id: FileId) -> io::Result<()> {
    change(store, |d| {
        for e in &mut d.entries {
            match &mut e.what {
                What::File { sha256: h, places, .. } if h == sha256 => {
                    places.retain(|p| (p.dev, p.ino) != (id.dev, id.ino));
                    places.insert(0, id);
                    places.truncate(16);
                }
                _ => {}
            }
        }
    })
}

/// Allowed and untouched since: starts at once.
pub fn is_known(store: &Store, id: &FileId) -> bool {
    Decisions::own(store).allows(id)
}

/// These contents were allowed, whatever the file is called now.
pub fn is_allowed(store: &Store, sha256: &str) -> bool {
    Decisions::own(store).of_contents(sha256).is_some_and(|e| e.answer == Answer::Allowed)
}

pub(crate) fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// Seconds a check may stand still before the alarm ends its process (`favor-win may-run`); zero:
/// no limit. A large file on a slow disk takes longer, but it does not stand still.
static STILL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn limit_standstill(seconds: u32) {
    STILL.store(seconds, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: always safe.
    unsafe { libc::alarm(seconds) };
}

fn not_still() {
    let s = STILL.load(std::sync::atomic::Ordering::Relaxed);
    if s > 0 {
        // SAFETY: always safe.
        unsafe { libc::alarm(s) };
    }
}

/// SHA-256 of an open file from its start.
pub fn hash(file: &File) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::FileExt;
    let (mut h, mut at, mut buf) = (Sha256::new(), 0u64, vec![0u8; 1 << 20]);
    loop {
        match file.read_at(&mut buf, at)? {
            0 => break,
            n => {
                not_still();
                h.update(&buf[..n]);
                at += n as u64;
            }
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

// ───────────────────────────── Where a file came from ─────────────────────────────

/// Why the first start of `path` is asked about; `None` for what was made or installed here,
/// unless the person blocked another file at this place.
pub fn asks(path: &Path) -> Option<Origin> {
    match scripts::origin(path) {
        Origin::Own if !blocked_before(&Store::system(), path) => None,
        o => Some(o),
    }
}

/// A shortcut (`.lnk`, `.desktop`) runs a command. One that came from elsewhere is asked about;
/// one of unknown origin only outside of the places where programs put theirs.
pub fn asks_shortcut(path: &Path) -> Option<Origin> {
    match asks(path)? {
        Origin::Unknown if is_menu_place(path) => None,
        o => Some(o),
    }
}

fn is_menu_place(path: &Path) -> bool {
    let dir = path.parent().map(real).unwrap_or_default();
    let text = dir.to_string_lossy().to_lowercase();
    text.ends_with("/desktop")
        || text.contains("/start menu")
        || text.contains("/share/applications")
        || text.contains("/quick launch")
        || text.contains("/autostart")
}

/// A program behind a shortcut of one's own is one that was installed: only what is known to
/// come from elsewhere is asked about.
pub fn asks_behind_shortcut(path: &Path) -> Option<Origin> {
    asks(path).filter(|o| matches!(o, Origin::Internet(_) | Origin::Archive(_) | Origin::Device | Origin::Own))
}

/// The source for a line of a window.
pub fn origin_text(o: &Origin) -> String {
    match o {
        Origin::Internet(s) if s.is_empty() => pick("Интернет", "The internet", "Інтернет").into(),
        Origin::Internet(s) => scripts::visible(s),
        Origin::Archive(n) => tr!("Архив «{0}»", "Archive “{0}”", "Архів «{0}»", scripts::visible(n)),
        Origin::Device => pick("Другое устройство", "Another device", "Інший пристрій").into(),
        Origin::Medium(d) => tr!("Съёмный диск «{0}»", "Removable disk “{0}”", "Знімний диск «{0}»", scripts::visible(d)),
        Origin::Network(d) => tr!("Сетевая папка «{0}»", "Network folder “{0}”", "Мережева папка «{0}»", scripts::visible(d)),
        Origin::Unknown => pick("Нет сведений", "No information", "Немає відомостей").into(),
        Origin::Own => pick("Этот компьютер", "This computer", "Цей комп'ютер").into(),
    }
}

// ───────────────────────────── Journal ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    /// The question was shown.
    Asked,
    /// The person did not want to run it.
    Refused,
    Allowed,
    Blocked,
    Unblocked,
    /// "Ask again".
    Forgotten,
    /// Not started: blocked.
    Stopped,
    /// Not started: it was written to while it was checked.
    Changed,
    /// Not started: there was no screen to ask on.
    Unasked,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub when: i64,
    pub event: Event,
    pub by: By,
    pub about: About,
    /// The file; never the arguments it was started with.
    #[serde(default)]
    pub path: PathBuf,
}

/// Adds to the journal. A journal that cannot be written stops nothing.
pub fn note(store: &Store, event: Event, about: &About, path: &Path) {
    note_by(store, event, By::User, about, path);
}

pub fn note_by(store: &Store, event: Event, by: By, about: &About, path: &Path) {
    let line = Line { when: now(), event, by, about: about.clone(), path: path.to_path_buf() };
    if let Err(e) = write_journal(store, |all| all.push(line)) {
        eprintln!("favor-trust: journal: {e}");
    }
}

fn write_journal(store: &Store, f: impl FnOnce(&mut Vec<Line>) + Send) -> io::Result<()> {
    as_owner(&store.own, || {
        make_dir(&store.dir())?;
        let _lock = Lock::take(&store.dir().join("journal.lock"))?;
        let mut all = journal(store);
        f(&mut all);
        let from = all.len().saturating_sub(JOURNAL_LINES);
        let mut text = Vec::new();
        for l in &all[from..] {
            serde_json::to_writer(&mut text, l).map_err(io::Error::other)?;
            text.push(b'\n');
        }
        replace(&store.journal(), &text, 0o600)
    })?
}

/// Writes a file of the person into a folder they picked; never over another one. Its path.
pub fn save_for_person(dir: &Path, stem: &str, extension: &str, text: &[u8]) -> io::Result<PathBuf> {
    as_owner(&favor_config::user_home(), || {
        for n in 1..1000 {
            let name = if n == 1 { format!("{stem}.{extension}") } else { format!("{stem} ({n}).{extension}") };
            let path = dir.join(name);
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => return f.write_all(text).map(|()| path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    })?
}

/// Oldest first, without what is older than [`JOURNAL_DAYS`].
pub fn journal(store: &Store) -> Vec<Line> {
    let since = now() - JOURNAL_DAYS * 86_400;
    let text = read(&store.journal()).unwrap_or_default();
    text.lines().filter_map(|l| serde_json::from_str::<Line>(l).ok()).filter(|l| l.when >= since).collect()
}

/// Decisions stay as they are.
pub fn clear_journal(store: &Store) -> io::Result<()> {
    write_journal(store, |all| all.clear())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn about(name: &str) -> About {
        About { name: name.into(), system: System::Windows, from: Some(Origin::Internet("a.com".into())), publisher: String::new(), signature: Signature::None }
    }

    #[test]
    fn allowed_by_contents() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        let exe = d.path().join("a.exe");
        let sum = |p: &Path| hash(&File::open(p).unwrap()).unwrap();
        fs::write(&exe, "one").unwrap();
        assert_eq!(sum(&exe), scripts::hash(&exe).unwrap());
        assert!(!is_known(&store, &FileId::at(&exe).unwrap()) && !is_allowed(&store, &sum(&exe)));
        allow(&store, &exe, &sum(&exe), FileId::at(&exe).unwrap(), about("a.exe")).unwrap();
        assert!(is_known(&store, &FileId::at(&exe).unwrap()) && is_allowed(&store, &sum(&exe)));
        for f in ["decisions.json", "journal.jsonl"] {
            assert_eq!(fs::metadata(store.dir().join(f)).unwrap().mode() & 0o777, 0o600, "{f}");
        }

        // Another name and a copy are the same program; the copy is only read again.
        let copy = d.path().join("b.exe");
        fs::copy(&exe, &copy).unwrap();
        let id = FileId::at(&copy).unwrap();
        assert!(!is_known(&store, &id) && is_allowed(&store, &sum(&copy)));
        seen_again(&store, &sum(&copy), id).unwrap();
        assert!(is_known(&store, &id) && is_known(&store, &FileId::at(&exe).unwrap()));

        // The same name with other contents is another one, of the same length too.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&exe, "two").unwrap();
        assert!(!is_known(&store, &FileId::at(&exe).unwrap()) && !is_allowed(&store, &sum(&exe)));
        allow(&store, &exe, &sum(&exe), FileId::at(&exe).unwrap(), about("a.exe")).unwrap();
        assert_eq!(Decisions::own(&store).entries.len(), 2);
        assert!(!is_allowed(&store, ""));
    }

    #[test]
    fn the_old_list_of_scripts_moves_in() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        fs::create_dir_all(&store.own).unwrap();
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        fs::write(store.old_scripts(), format!("{a}\nrubbish\n{b}\n")).unwrap();
        assert!(is_allowed(&store, &a) && is_allowed(&store, &b));
        seen_again(&store, &a, FileId { dev: 1, ino: 2, size: 3, changed: (4, 5) }).unwrap();
        assert!(!store.old_scripts().exists());
        assert!(is_allowed(&store, &a) && is_allowed(&store, &b));
        assert!(Decisions::own(&store).entries.iter().all(|e| e.about.system == System::Script));
    }

    #[test]
    fn a_list_that_cannot_be_read() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        fs::create_dir_all(store.dir()).unwrap();
        fs::write(store.decisions(), "{ not json").unwrap();
        assert!(Decisions::own(&store).entries.is_empty());
        change(&store, |_| ()).unwrap();
        assert!(store.dir().join("decisions.unreadable.json").exists());
        // A pipe or a link at the name does not hold anybody up.
        fs::remove_file(store.decisions()).unwrap();
        let name = std::ffi::CString::new(store.decisions().to_str().unwrap()).unwrap();
        // SAFETY: a valid C string.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(Decisions::own(&store).entries.is_empty());
        fs::remove_file(store.decisions()).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", store.decisions()).unwrap();
        assert!(read(&store.decisions()).is_none());
        // Words of a later version are read as well as they can be.
        let line = r#"{"when":1,"event":"dreamt","by":"policy","about":{"name":"x","system":"linux","signature":"golden"}}"#;
        let l: Line = serde_json::from_str(line).unwrap();
        assert_eq!((l.event, l.by, l.about.signature), (Event::Other, By::Other, Signature::Unchecked));
    }

    #[test]
    fn reading_a_large_file_is_not_a_standstill() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a");
        fs::write(&p, b"x").unwrap();
        limit_standstill(1000);
        // SAFETY: always safe; nothing else in these tests uses the alarm.
        unsafe { libc::alarm(500) };
        hash(&File::open(&p).unwrap()).unwrap();
        let left = unsafe { libc::alarm(0) };
        limit_standstill(0);
        assert!(left > 900, "{left}");
    }

    fn file(p: &Path) -> Subject {
        Subject::File(p.to_path_buf())
    }

    fn stops(store: &Store, p: &Path) -> Option<bool> {
        stop(store, &[], &[p.to_path_buf()]).map(|s| s.replaced)
    }

    #[test]
    fn a_blocked_file_under_other_names() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        let put = |n: &str, t: &str| {
            let p = d.path().join(n);
            fs::write(&p, t).unwrap();
            p
        };
        let (bad, good) = (put("bad", "evil"), put("good", "nice"));
        assert_eq!(stops(&store, &bad), None);
        block(&store, &file(&bad), about("bad"), false).unwrap();
        assert!(store.marker().exists());
        assert_eq!((stops(&store, &bad), stops(&store, &good)), (Some(false), None));
        // A copy, a link and a new name are the same file.
        let (copy, link, hard, moved) = (d.path().join("copy"), d.path().join("link"), d.path().join("hard"), d.path().join("moved"));
        fs::copy(&bad, &copy).unwrap();
        std::os::unix::fs::symlink(&bad, &link).unwrap();
        fs::hard_link(&bad, &hard).unwrap();
        for p in [&copy, &link, &hard] {
            assert_eq!(stops(&store, p), Some(false), "{}", p.display());
        }
        fs::remove_file(&hard).unwrap();
        fs::rename(&bad, &moved).unwrap();
        assert_eq!(stops(&store, &moved), Some(false));

        // Another file with that name is another file: asked about, and told so.
        put("bad", "other");
        assert_eq!(stops(&store, &bad), None);
        assert!(blocked_before(&store, &bad) && !blocked_before(&store, &good));

        let e = Decisions::own(&store).entries[0].clone();
        forget(&store, &e).unwrap();
        assert_eq!(stops(&store, &moved), None);
        assert!(!store.marker().exists() && !blocked_before(&store, &bad));
    }

    #[test]
    fn a_block_of_the_administrator_holds_the_place() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        let p = d.path().join("game");
        fs::write(&p, "one").unwrap();
        block(&store, &file(&p), about("game"), true).unwrap();
        assert!(Decisions::own(&store).entries.is_empty());
        let s = stop(&store, &[], &[p.clone()]).unwrap();
        assert_eq!((s.replaced, s.entry.by), (false, By::Admin));
        fs::write(&p, "another").unwrap();
        assert_eq!(stops(&store, &p), Some(true));
        // The person's own word does not lift it.
        allow(&store, &p, &hash(&File::open(&p).unwrap()).unwrap(), FileId::at(&p).unwrap(), about("game")).unwrap();
        assert_eq!(stops(&store, &p), Some(true));
        forget(&store, &s.entry).unwrap();
        assert_eq!(stops(&store, &p), None);
        assert!(!store.admin.exists());
        // An entry of the person cannot pass for one of the administrator, nor the reverse.
        block(&store, &file(&p), about("game"), true).unwrap();
        let text = fs::read_to_string(&store.admin).unwrap().replace("\"admin\"", "\"user\"");
        fs::write(&store.admin, text).unwrap();
        assert_eq!(stop(&store, &[], &[p]).unwrap().entry.by, By::Admin);
    }

    #[test]
    fn every_decision_is_a_line_and_the_last_one_counts() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        let p = d.path().join("a");
        fs::write(&p, "a").unwrap();
        let yes = || allow(&store, &p, &hash(&File::open(&p).unwrap()).unwrap(), FileId::at(&p).unwrap(), about("a")).unwrap();
        yes();
        block(&store, &file(&p), about("a"), false).unwrap();
        assert!(!is_known(&store, &FileId::at(&p).unwrap()) && stops(&store, &p).is_some());
        yes();
        assert!(is_known(&store, &FileId::at(&p).unwrap()) && stops(&store, &p).is_none());
        let events: Vec<Event> = journal(&store).iter().map(|l| l.event).collect();
        assert_eq!(events, [Event::Allowed, Event::Blocked, Event::Allowed]);
        assert_eq!(Decisions::own(&store).entries.len(), 1);
        clear_journal(&store).unwrap();
        assert!(journal(&store).is_empty() && is_known(&store, &FileId::at(&p).unwrap()));
    }

    #[test]
    fn the_journal_only_grows_and_has_an_end() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        for i in 0..3 {
            note(&store, Event::Asked, &about(&format!("{i}")), Path::new("/x"));
        }
        let names = || journal(&store).iter().map(|l| l.about.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(), ["0", "1", "2"]);
        write_journal(&store, |all| {
            let old = Line { when: now() - (JOURNAL_DAYS + 1) * 86_400, ..all[0].clone() };
            all.insert(0, old);
            for i in 0..JOURNAL_LINES {
                all.push(Line { about: about(&format!("n{i}")), ..all[1].clone() });
            }
        })
        .unwrap();
        assert_eq!(names().len(), JOURNAL_LINES);
        assert_eq!(names()[0], "n0");
        clear_journal(&store).unwrap();
        assert!(names().is_empty());
    }
}
