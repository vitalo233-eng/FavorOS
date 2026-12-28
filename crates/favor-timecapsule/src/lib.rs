//! Copies of a person's files over time.
//!
//! A capsule is a folder: `objects/` holds every content once, named by its BLAKE3 hash, and
//! `copies/` one list per copy (a line about the copy, then a line per file). A copy costs only
//! what changed. Contents are checked against their names before anything is put back, nothing is
//! written over before the present state is in the capsule too, and nothing is ever deleted from
//! the person's folders.

pub mod config;
mod files;
pub mod list;
pub mod names;
pub mod restore;
pub mod save;

pub use config::Config;
pub use list::{Entry, Head, Kind, List, Type};

use favor_config::tr;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The chosen disk is not there, or another one is in its place.
    NoPlace,
    InUse,
    Newer,
    /// Bytes needed and free.
    NoSpace(u64, u64),
    Damaged,
    Stopped,
    TooMany,
    NothingChosen,
    /// Made on another computer: only into a folder of its own.
    Foreign,
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub fn human(b: u64) -> String {
    favor_ui::picker::human(b)
}

impl Error {
    pub fn message(&self) -> String {
        match self {
            Self::Io(e) => match e.raw_os_error() {
                Some(libc::EACCES | libc::EPERM) => tr!("Нет прав на эту папку.", "No rights for this folder.", "Немає прав на цю теку."),
                Some(libc::EROFS) => tr!("Диск только для чтения.", "The disk is read-only.", "Диск лише для читання."),
                Some(libc::ENOSPC | libc::EDQUOT) => tr!("На диске кончилось место.", "The disk is full.", "На диску скінчилося місце."),
                _ => tr!("Ошибка диска: {}", "Disk error: {}", "Помилка диска: {}", e),
            },
            Self::NoPlace => tr!("Диск с копиями не подключён.", "The disk with the copies is not connected.", "Диск із копіями не підключено."),
            Self::InUse => tr!("Копия уже делается.", "A copy is being made already.", "Копія вже робиться."),
            Self::Newer => tr!("Копии сделаны более новой версией. Обновите систему.", "The copies were made by a newer version. Update the system.", "Копії зроблено новішою версією. Оновіть систему."),
            Self::NoSpace(need, free) => tr!("Не хватает места: нужно {}, свободно {}.", "Not enough space: {} needed, {} free.", "Не вистачає місця: потрібно {}, вільно {}.", human(*need), human(*free)),
            Self::Damaged => tr!("Эта копия повреждена.", "This copy is damaged.", "Цю копію пошкоджено."),
            Self::Stopped => tr!("Остановлено.", "Stopped.", "Зупинено."),
            Self::TooMany => tr!("Слишком много файлов. Выберите папки поменьше.", "Too many files. Choose smaller folders.", "Забагато файлів. Виберіть менші теки."),
            Self::NothingChosen => tr!("Не выбрано ни одной папки.", "No folder is chosen.", "Не вибрано жодної теки."),
            Self::Foreign => tr!("Эта копия с другого компьютера. Верните файлы в отдельную папку.", "This copy is from another computer. Put the files into a folder of their own.", "Ця копія з іншого комп'ютера. Поверніть файли в окрему теку."),
        }
    }
}

/// The folder made on a chosen disk.
pub const FOLDER: &str = "FavorOS Time Capsule";
const MARK: &str = "capsule.toml";
const VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
struct Mark {
    version: u32,
    id: String,
}

/// An open capsule.
pub struct Capsule {
    dir: PathBuf,
    pub id: String,
}

/// Held while something is written; it ends with the program.
pub struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: a descriptor of our own. A program being started may hold a copy of it for a
        // moment, so it is let go by name.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn private_dir(p: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
}

static COUNT: AtomicU64 = AtomicU64::new(0);

/// A name nobody else uses, for a file being written.
fn temporary(prefix: &str) -> String {
    format!("{prefix}{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed))
}

fn write_atomic(path: &Path, parts: &[&[u8]]) -> std::io::Result<()> {
    let tmp = path.with_file_name(temporary(".new-"));
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let done = parts.iter().try_for_each(|p| f.write_all(p)).and_then(|()| f.sync_all()).and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    } else if let Some(d) = path.parent().and_then(|d| File::open(d).ok()) {
        let _ = d.sync_all();
    }
    done
}

/// Free bytes for a person on the disk of `p`.
pub fn free(p: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: a valid string and a structure of our own.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| (s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
    }
}

/// Left free on the disk: a full one breaks other programs.
fn reserve() -> u64 {
    if cfg!(test) { 0 } else { 512 << 20 }
}

impl Capsule {
    /// Opens the capsule at the place, or makes one where there never was one. `known` is the one
    /// used last: when it is not there, the disk is another or not mounted, and nothing is made.
    pub fn open(place: Option<&Path>, home_store: &Path, known: Option<&str>) -> Result<Self, Error> {
        let dir = match place {
            Some(p) if !p.is_dir() => return Err(Error::NoPlace),
            Some(p) => p.join(FOLDER),
            None => home_store.to_path_buf(),
        };
        let mark = dir.join(MARK);
        match std::fs::read_to_string(&mark) {
            Ok(t) => {
                let m: Mark = toml::from_str(&t).map_err(|_| Error::Damaged)?;
                if m.version > VERSION {
                    return Err(Error::Newer);
                }
                Ok(Self { dir, id: m.id })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if known.is_some() {
                    return Err(Error::NoPlace);
                }
                private_dir(&dir)?;
                for d in ["objects", "copies", "tmp"] {
                    private_dir(&dir.join(d))?;
                }
                let id = format!("{:x}-{}", now_ns(), std::process::id());
                let text = toml::to_string(&Mark { version: VERSION, id: id.clone() }).unwrap_or_default();
                write_atomic(&mark, &[text.as_bytes()])?;
                Ok(Self { dir, id })
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn lock(&self) -> Result<Lock, Error> {
        let f = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(self.dir.join("lock"))?;
        // SAFETY: a descriptor of our own.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(Error::InUse);
        }
        Ok(Lock(f))
    }

    fn object(&self, hash: &str) -> PathBuf {
        self.dir.join("objects").join(hash.get(..2).unwrap_or("__")).join(hash)
    }

    fn copy_path(&self, id: &str) -> PathBuf {
        self.dir.join("copies").join(format!("{id}.list"))
    }

    /// All copies, the newest first. Of each only the first line is read.
    pub fn copies(&self) -> Vec<Head> {
        let mut v: Vec<Head> = std::fs::read_dir(self.dir.join("copies"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let id = e.file_name().to_str()?.strip_suffix(".list")?.to_string();
                Some(list::read_head(&e.path()).map_or_else(|_| Head::broken(&id), |h| Head { id: id.clone(), ..h }))
            })
            .collect();
        v.sort_by(|a, b| (b.created, &b.id).cmp(&(a.created, &a.id)));
        v
    }

    pub fn read(&self, id: &str) -> Result<List, Error> {
        if id.contains('/') {
            return Err(Error::Damaged);
        }
        let mut l = list::read(&self.copy_path(id))?;
        l.head.id = id.to_string();
        Ok(l)
    }

    fn write(&self, head: Head, entries: &[Entry]) -> Result<Head, Error> {
        let mut head = head;
        let mut n = 0;
        loop {
            head.id = if n == 0 { head.created.to_string() } else { format!("{}-{n}", head.created) };
            if !self.copy_path(&head.id).exists() {
                break;
            }
            n += 1;
        }
        let (first, body) = list::write(&mut head, entries)?;
        write_atomic(&self.copy_path(&head.id), &[&first, &body])?;
        Ok(head)
    }

    /// Deletes one copy and what only it used.
    pub fn delete(&self, id: &str, _lock: &Lock) -> Result<(), Error> {
        if id.contains('/') {
            return Err(Error::Damaged);
        }
        std::fs::remove_file(self.copy_path(id))?;
        self.sweep(_lock)
    }

    /// Deletes the oldest copies made by themselves until `keep` of them are left. Copies made by
    /// hand stay until the person deletes them.
    pub fn thin(&self, keep: usize, lock: &Lock) -> Result<usize, Error> {
        let old: Vec<Head> = self.copies().into_iter().filter(|h| !h.damaged && h.kind != Kind::Hand).skip(keep.max(1)).collect();
        for h in &old {
            std::fs::remove_file(self.copy_path(&h.id))?;
        }
        if !old.is_empty() {
            self.sweep(lock)?;
        }
        Ok(old.len())
    }

    /// Removes contents no copy uses. With one unreadable list nobody knows what it used, so then
    /// everything stays.
    pub fn sweep(&self, _lock: &Lock) -> Result<(), Error> {
        for e in std::fs::read_dir(self.dir.join("tmp")).into_iter().flatten().flatten() {
            let _ = std::fs::remove_file(e.path());
        }
        let mut used = std::collections::HashSet::new();
        for h in self.copies() {
            let Ok(l) = self.read(&h.id) else { return Ok(()) };
            used.extend(l.entries.into_iter().map(|e| e.hash).filter(|h| !h.is_empty()));
        }
        for d in std::fs::read_dir(self.dir.join("objects"))?.flatten() {
            for o in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                if o.file_name().to_str().is_some_and(|n| n.len() == 64 && !used.contains(n)) {
                    let _ = std::fs::remove_file(o.path());
                }
            }
        }
        Ok(())
    }
}

fn now_ns() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())
}

pub fn now() -> u64 {
    (now_ns() / 1_000_000_000) as u64
}

/// This computer and this person, without naming either.
pub fn device() -> String {
    let id = std::fs::read("/etc/machine-id").unwrap_or_default();
    // SAFETY: always safe.
    let uid = unsafe { libc::geteuid() };
    let mut h = blake3::Hasher::new();
    h.update(b"favor-timecapsule");
    h.update(&id);
    h.update(&uid.to_le_bytes());
    h.finalize().to_hex()[..16].to_string()
}

/// How far a long work has come; `stop` ends it.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub of: AtomicU64,
    pub bytes: AtomicU64,
    pub stop: std::sync::atomic::AtomicBool,
}

impl Progress {
    fn check(&self) -> Result<(), Error> {
        if self.stop.load(Ordering::Relaxed) { Err(Error::Stopped) } else { Ok(()) }
    }
}
