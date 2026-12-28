//! Backup copies: the boot partition and everything on the partition of the system, as a folder on
//! a USB stick, a memory card or the device itself.
//!
//!   about.json      what it is a copy of, and the length and BLAKE3 of every file below; written last
//!   boot.000        the whole boot partition; NAME.000 the others a device starts from
//!   system.000 …    the system with its settings and accounts (`system/`): tar, compressed by zstd
//!   files.000 …     everything else, the same way
//!
//! In pieces, as FAT takes no file of 4 GB. A copy is read back before it counts as made, and read
//! through before anything on the device changes for it.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use favor_config::{i18n::pick, tr};
use serde::{Deserialize, Serialize};

use crate::disk::{self, Device, Mounted, IMAGE};
use crate::work::{battery, stopped, Meter, Say, Tell, LOW, SPARE};

/// On a stick.
const FOLDER: &str = "FavorOS-backups";
/// On the partition of the system, next to `system`.
const INSIDE: &str = "copies";
const ABOUT: &str = "about.json";
/// Lies on the partition while a copy is being put there: such a system is not started.
pub const UNFINISHED: &str = "restore-unfinished";
/// The system that was there, until the one of the copy is in its place.
const BEFORE: &str = "system.before";
const PIECE: u64 = 2 << 30;

/// Not worth a place in a copy, or wrong on another disk: the swap file, and where on the disk it was.
const LEFT_OUT: [&str; 11] = [
    "lost+found", INSIDE, UNFINISHED, BEFORE, "system/swapfile", "system/hibernate-resume", "system/favor-rootfs.sqsh.new",
    "system/favor-rootfs.sqsh.raw", "system/favor-rootfs.sqsh.tmp", "system/favor-rootfs.sqsh.pending", "system/update-pending.toml",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Piece {
    name: String,
    size: u64,
    blake3: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Stream {
    /// What it takes on the disk again.
    bytes: u64,
    pieces: Vec<Piece>,
    /// Folders in which "A" and "a" are the same name, and those inside them where they are not:
    /// `+path` and `-path` in hexadecimal. The setting goes on to folders made inside later.
    folds: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct About {
    format: u32,
    pub device: String,
    compatible: String,
    pub version: String,
    /// Seconds since 1970.
    pub made: u64,
    boot: Piece,
    /// The partitions besides that one the device starts from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    more_boot: Vec<Piece>,
    /// The boot partition held FavorOS, not Android next to a system started from memory.
    boot_ours: bool,
    system: Stream,
    files: Stream,
}

impl About {
    pub fn size(&self) -> u64 {
        [&self.system, &self.files].iter().flat_map(|s| &s.pieces).chain([&self.boot]).chain(&self.more_boot).map(|p| p.size).sum()
    }

    fn sound(&self) -> bool {
        let plain = |p: &Piece| !p.name.is_empty() && p.name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) && !p.name.starts_with('.');
        self.format == 1 && !self.system.pieces.is_empty() && [&self.system, &self.files].iter().flat_map(|s| &s.pieces).chain([&self.boot]).chain(&self.more_boot).all(plain)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The partition of the system itself: helps against a broken system, not a broken device.
    Inside,
    Volume(String),
}

#[derive(Debug, Clone)]
pub struct Copy {
    pub place: Place,
    /// The name of its folder.
    name: String,
    pub about: About,
}

impl Copy {
    pub fn is_of(&self, compatible: &str) -> bool {
        self.about.compatible == compatible
    }
}

/// Where a copy may go.
#[derive(Debug, Clone)]
pub struct Room {
    pub place: Place,
    pub free: u64,
    pub label: String,
}

fn io_error(what: &str) -> impl Fn(io::Error) -> String + '_ {
    move |e| match e.raw_os_error() {
        Some(libc::ENOSPC) => pick("Не хватило места", "There was not enough room", "Не вистачило місця").into(),
        Some(libc::EROFS) => pick("Накопитель закрыт для записи", "The drive is closed for writing", "Накопичувач закритий для запису").into(),
        Some(libc::EIO | libc::ENODEV | libc::ENXIO) => pick("Накопитель отключился или повреждён", "The drive went away or is damaged", "Накопичувач від'єднався або пошкоджений").into(),
        _ => format!("{what}: {e}"),
    }
}

fn damaged() -> String {
    pick("Копия повреждена", "The copy is damaged", "Копія пошкоджена").into()
}

fn sync(dir: &Path) {
    let _ = File::open(dir).and_then(|d| d.sync_all());
}

/// The date of `t` in UTC: year, month, day, hour, minute.
fn date(t: u64) -> (i64, u32, u32, u32, u32) {
    let (days, rest) = ((t / 86400) as i64 + 719_468, (t % 86400) as u32);
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month as u32, (doy - (153 * mp + 2) / 5 + 1) as u32, rest / 3600, rest / 60 % 60)
}

pub fn when(t: u64) -> String {
    let (y, m, d, h, min) = date(t);
    format!("{d:02}.{m:02}.{y} {h:02}:{min:02}")
}

fn read_list(base: &Path, place: &Place) -> Vec<Copy> {
    let folders = fs::read_dir(base).into_iter().flatten().flatten();
    folders
        .filter_map(|e| {
            let f = e.path().join(ABOUT);
            let text = fs::metadata(&f).ok().filter(|m| m.len() < 4 << 20).and_then(|_| fs::read_to_string(&f).ok())?;
            let about: About = serde_json::from_str(&text).ok()?;
            about.sound().then(|| Copy { place: place.clone(), name: e.file_name().to_string_lossy().into_owned(), about })
        })
        .collect()
}

/// Every copy that can be read right now, the newest first.
pub fn all(device: &Device) -> Vec<Copy> {
    let mut out = device.peek(|root| read_list(&root.join(INSIDE), &Place::Inside)).unwrap_or_default();
    for v in disk::plugged() {
        if let Ok(m) = disk::mount_plugged(&v, false) {
            out.extend(read_list(&m.path().join(FOLDER), &Place::Volume(v)));
        }
    }
    out.sort_by(|a, b| b.about.made.cmp(&a.about.made));
    out
}

/// How much a copy may need, and the places for it.
pub fn rooms(device: &Device) -> (u64, Vec<Room>) {
    let mut out = Vec::new();
    for v in disk::plugged() {
        if let Ok(m) = disk::mount_plugged(&v, false) {
            out.push(Room { free: disk::free(m.path()), label: disk::name_of(&v), place: Place::Volume(v) });
        }
    }
    let own = device.peek(|root| (disk::used(root), disk::free(root)));
    let (used, free) = own.unwrap_or_default();
    out.push(Room { place: Place::Inside, free: free.saturating_sub(SPARE), label: String::new() });
    (used, out)
}

// ---- What is copied

/// The length on the disk of what is under `root` without `skip`, a file of many names once.
struct Walk<'a> {
    root: &'a Path,
    skip: &'a dyn Fn(&Path) -> bool,
    seen: HashSet<(u64, u64)>,
    bytes: u64,
    folds: Vec<String>,
}

const FOLD: libc::c_long = 0x4000_0000;

/// `None`: this file system has no such setting.
fn folds(dir: &Path) -> Option<bool> {
    let f = File::open(dir).ok()?;
    let mut flags: libc::c_long = 0;
    // SAFETY: FS_IOC_GETFLAGS writes one number.
    (unsafe { libc::ioctl(f.as_raw_fd(), 0x8008_6601u32 as _, &mut flags) } == 0).then_some(flags & FOLD != 0)
}

/// Only an empty folder can be changed.
fn set_folds(dir: &Path, on: bool) -> io::Result<()> {
    let f = File::open(dir)?;
    let mut flags: libc::c_long = 0;
    // SAFETY: the first call writes one number, the second one reads it.
    let done = unsafe {
        libc::ioctl(f.as_raw_fd(), 0x8008_6601u32 as _, &mut flags) == 0 && {
            flags = if on { flags | FOLD } else { flags & !FOLD };
            libc::ioctl(f.as_raw_fd(), 0x4008_6602u32 as _, &flags) == 0
        }
    };
    if done { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.is_ascii() && s.len() % 2 == 0).then(|| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect())?
}

impl Walk<'_> {
    fn go(&mut self, dir: &Path, above: bool) {
        let here = folds(dir).unwrap_or(false);
        if here != above {
            let name = dir.strip_prefix(self.root).unwrap_or(Path::new(""));
            self.folds.push(format!("{}{}", if here { '+' } else { '-' }, hex(name.as_os_str().as_bytes())));
        }
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if (self.skip)(path.strip_prefix(self.root).unwrap_or(&path)) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            // The head tar puts before every file.
            self.bytes += 1024;
            if m.is_dir() {
                self.go(&path, here);
            } else if m.nlink() < 2 || self.seen.insert((m.dev(), m.ino())) {
                self.bytes += m.len().min(m.blocks() * 512);
            }
        }
    }
}

/// `system/`, or everything but that.
fn measure(root: &Path, system: bool) -> Stream {
    let skip = |p: &Path| LEFT_OUT.iter().any(|l| p == Path::new(l)) || (p.components().count() == 1 && (p == Path::new("system")) != system);
    let mut w = Walk { root, skip: &skip, seen: HashSet::new(), bytes: 0, folds: Vec::new() };
    w.go(root, false);
    // The folder of all: made by the formatting, never empty after it.
    w.folds.retain(|f| f.len() > 1);
    Stream { bytes: w.bytes, pieces: Vec::new(), folds: w.folds }
}

// ---- Pieces

/// Writes one after another, never more than `piece` into a file, and keeps their sums. What was
/// written goes to the drive at once: how far it is on the screen is then true.
struct Pieces<'a> {
    dir: &'a Path,
    name: &'a str,
    piece: u64,
    now: Option<(File, blake3::Hasher, u64, u64)>,
    done: Vec<Piece>,
}

impl Pieces<'_> {
    fn end(&mut self) -> io::Result<()> {
        if let Some((f, sum, size, _)) = self.now.take() {
            f.sync_all()?;
            self.done.push(Piece { name: self.next(), size, blake3: sum.finalize().to_hex().to_string() });
        }
        Ok(())
    }

    fn next(&self) -> String {
        format!("{}.{:03}", self.name, self.done.len())
    }

    fn put(&mut self, mut b: &[u8]) -> io::Result<()> {
        while !b.is_empty() {
            if self.now.is_none() {
                self.now = Some((File::create(self.dir.join(self.next()))?, blake3::Hasher::new(), 0, 0));
            }
            let Some((f, sum, size, synced)) = &mut self.now else { continue };
            let n = b.len().min(usize::try_from(self.piece - *size).unwrap_or(usize::MAX));
            f.write_all(&b[..n])?;
            sum.update(&b[..n]);
            *size += n as u64;
            if *size - *synced >= 64 << 20 {
                f.sync_data()?;
                *synced = *size;
            }
            b = &b[n..];
            if *size == self.piece {
                self.end()?;
            }
        }
        Ok(())
    }
}

/// The pieces read as one.
struct Joined {
    files: Vec<PathBuf>,
    now: Option<File>,
}

impl Read for Joined {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.now.is_none() {
                if self.files.is_empty() {
                    return Ok(0);
                }
                self.now = Some(File::open(self.files.remove(0))?);
            }
            match self.now.as_mut().map(|f| f.read(b)).transpose()? {
                Some(n) if n > 0 => return Ok(n),
                _ => self.now = None,
            }
        }
    }
}

/// Reads all these files from the drive itself and compares their sums.
fn verify(dir: &Path, pieces: &[&Piece], stop: &AtomicBool, meter: &mut Meter) -> Result<(), String> {
    let total = pieces.iter().map(|p| p.size).sum();
    let (mut done, mut buf) = (0, vec![0u8; 1 << 20]);
    for p in pieces {
        let mut f = File::open(dir.join(&p.name)).map_err(|_| damaged())?;
        // SAFETY: only drops clean pages of this file, so that the drive itself is read.
        unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        let (mut sum, mut size) = (blake3::Hasher::new(), 0);
        loop {
            stopped(stop)?;
            let n = f.read(&mut buf).map_err(io_error(&p.name))?;
            if n == 0 {
                break;
            }
            sum.update(&buf[..n]);
            size += n as u64;
            done += n as u64;
            meter.at(done, total);
        }
        if size != p.size || sum.finalize().to_hex().as_str() != p.blake3 {
            return Err(damaged());
        }
    }
    Ok(())
}

// ---- The two programs in between

/// Ends with whoever holds it.
struct Runs(Child, &'static str);

impl Runs {
    fn start(name: &'static str, c: &mut Command) -> Result<Self, String> {
        c.stderr(Stdio::piped()).env("LC_ALL", "C").spawn().map(|c| Self(c, name)).map_err(|e| format!("{name}: {e}"))
    }

    fn end(mut self) -> Result<(), String> {
        let mut said = String::new();
        if let Some(mut e) = self.0.stderr.take() {
            let _ = e.read_to_string(&mut said);
        }
        let status = self.0.wait().map_err(|e| format!("{}: {e}", self.1))?;
        if status.success() {
            return Ok(());
        }
        if said.contains("No space left") {
            return Err(io_error("")(io::Error::from_raw_os_error(libc::ENOSPC)));
        }
        Err(format!("{}: {}", self.1, said.lines().next().unwrap_or("?")))
    }
}

impl Drop for Runs {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

const TAR: [&str; 5] = ["--numeric-owner", "--xattrs", "--xattrs-include=*", "--acls", "--file=-"];

/// `root` → tar → zstd → pieces. `at` gets the bytes of tar.
fn pack(root: &Path, system: bool, to: &mut Pieces, stop: &AtomicBool, mut at: impl FnMut(u64)) -> Result<(), String> {
    let mut c = Command::new("tar");
    c.args(["--create", "--format=posix", "--sparse", "--anchored", "--no-wildcards"]).args(TAR).arg("--directory").arg(root);
    c.args(LEFT_OUT.iter().map(|l| format!("--exclude=./{l}")));
    if system {
        c.arg("./system");
    } else {
        c.args(["--exclude=./system", "."]);
    }
    let mut tar = Runs::start("tar", c.stdin(Stdio::null()).stdout(Stdio::piped()))?;
    let mut zstd = Runs::start("zstd", Command::new("zstd").args(["-q", "-c", "-3", "-T0"]).stdin(Stdio::piped()).stdout(Stdio::piped()))?;
    let (mut from, mut into) = (tar.0.stdout.take().ok_or("tar")?, zstd.0.stdin.take().ok_or("zstd")?);
    let mut packed = zstd.0.stdout.take().ok_or("zstd")?;
    let read = std::thread::scope(|s| {
        let writer = s.spawn(move || -> Result<(), String> {
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = packed.read(&mut buf).map_err(|e| format!("zstd: {e}"))?;
                if n == 0 {
                    return to.end().map_err(io_error("copy"));
                }
                to.put(&buf[..n]).map_err(io_error("copy"))?;
            }
        });
        let read = (|| {
            let (mut buf, mut done) = (vec![0u8; 1 << 20], 0);
            loop {
                stopped(stop)?;
                let n = from.read(&mut buf).map_err(|e| format!("tar: {e}"))?;
                if n == 0 {
                    return Ok(());
                }
                into.write_all(&buf[..n]).map_err(|e| format!("zstd: {e}"))?;
                done += n as u64;
                at(done);
            }
        })();
        drop(into);
        // When the drive is full, zstd only sees that nobody reads any more.
        let wrote = writer.join().unwrap_or_else(|_| Err("copy".into()));
        match read {
            Err(e) if String::is_empty(&e) => Err(e),
            r => wrote.and(r),
        }
    });
    read?;
    tar.end()?;
    zstd.end()
}

/// Pieces → zstd → tar → `root`. Folders with a setting of their own are made first, while empty.
fn unpack(dir: &Path, stream: &Stream, root: &Path, mut at: impl FnMut(u64)) -> Result<(), String> {
    for f in &stream.folds {
        let (on, name) = (f.starts_with('+'), f.get(1..).and_then(unhex).ok_or_else(damaged)?);
        let name = PathBuf::from(std::ffi::OsString::from_vec(name));
        if !name.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            return Err(damaged());
        }
        let d = root.join(name);
        fs::create_dir_all(&d).map_err(io_error("folder"))?;
        if folds(&d).is_some_and(|now| now != on) {
            set_folds(&d, on).map_err(io_error("folder"))?;
        }
    }
    let mut from = Joined { files: stream.pieces.iter().map(|p| dir.join(&p.name)).collect(), now: None };
    let mut zstd = Runs::start("zstd", Command::new("zstd").args(["-q", "-d", "-c"]).stdin(Stdio::piped()).stdout(Stdio::piped()))?;
    let mut c = Command::new("tar");
    c.args(["--extract", "--preserve-permissions", "--same-owner", "--delay-directory-restore"]).args(TAR).arg("--directory").arg(root);
    let mut tar = Runs::start("tar", c.stdin(Stdio::piped()).stdout(Stdio::null()))?;
    let (mut into, mut raw, mut out) = (zstd.0.stdin.take().ok_or("zstd")?, zstd.0.stdout.take().ok_or("zstd")?, tar.0.stdin.take().ok_or("tar")?);
    let moved = std::thread::scope(|s| {
        let reader = s.spawn(move || io::copy(&mut from, &mut into).map(|_| ()).map_err(io_error("copy")));
        let moved = (|| -> io::Result<()> {
            let (mut buf, mut done) = (vec![0u8; 1 << 20], 0);
            loop {
                let n = raw.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                out.write_all(&buf[..n])?;
                done += n as u64;
                at(done);
            }
        })();
        drop((raw, out));
        (reader.join().unwrap_or_else(|_| Err("copy".into())), moved)
    });
    // Whoever stopped first knows why.
    tar.end()?;
    moved.0?;
    moved.1.map_err(io_error("copy"))?;
    zstd.end()
}

// ---- The work

pub const MAKING: [fn() -> &'static str; 4] = [
    || pick("Смотрю, что копировать", "Looking what there is to copy", "Дивлюся, що копіювати"),
    || pick("Копирую ядро и загрузку", "Copying the kernel and the start", "Копіюю ядро й завантаження"),
    || pick("Копирую систему и файлы", "Copying the system and the files", "Копіюю систему й файли"),
    || pick("Проверяю копию", "Checking the copy", "Перевіряю копію"),
];

pub const RESTORING: [fn() -> &'static str; 5] = [
    || pick("Открываю копию", "Opening the copy", "Відкриваю копію"),
    || pick("Проверяю копию", "Checking the copy", "Перевіряю копію"),
    || pick("Возвращаю систему", "Bringing the system back", "Повертаю систему"),
    || pick("Возвращаю файлы", "Bringing the files back", "Повертаю файли"),
    || pick("Записываю ядро", "Writing the kernel", "Записую ядро"),
];

fn enough_battery() -> Result<(), String> {
    match battery() {
        (Some(level @ 0..LOW), false) => Err(tr!("Заряд {0} %. Подключите зарядку и попробуйте снова", "The battery is at {0} %. Connect a charger and try again", "Заряд {0} %. Під'єднайте зарядку і спробуйте знову", level)),
        _ => Ok(()),
    }
}

pub fn make(device: &Device, place: &Place, tell: &Tell, stop: &AtomicBool) {
    tell(Say::Over(make_inner(device, place, tell, stop)));
}

fn make_inner(device: &Device, place: &Place, tell: &Tell, stop: &AtomicBool) -> Result<String, String> {
    let step = |n: usize| tell(Say::Step { number: n as i32, name: MAKING[n](), stoppable: true });
    step(0);
    enough_battery()?;
    let (root, _open) = device.open()?;
    let version = disk::look_into(&root.path().join("system").join(IMAGE)).ok().and_then(|m| disk::version_in(m.path())).ok_or_else(|| pick("На устройстве нет исправной системы", "There is no working system on the device", "На пристрої немає справної системи").to_string())?;
    let stick = match place {
        Place::Volume(v) => Some(disk::mount_plugged(v, true)?),
        Place::Inside => None,
    };
    let base = stick.as_ref().map_or_else(|| root.path().join(INSIDE), |m| m.path().join(FOLDER));
    let room = |m: &Path| disk::free(m).saturating_sub(if stick.is_some() { 0 } else { SPARE });
    let made = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let what = What { root: root.path(), boot: &device.boot_partitions()?, version, device: device.board.name.clone(), compatible: device.board.compatible.clone(), made };
    let dir = save(&what, &base, PIECE, room, &step, tell, stop)?;
    let size = read_list(&base, place).into_iter().find(|c| Some(OsStr::new(&c.name)) == dir.file_name()).map_or(0, |c| c.about.size());
    Ok(tr!("Копия FavorOS {0} готова и проверена: {1}", "The copy of FavorOS {0} is made and checked: {1}", "Копія FavorOS {0} готова й перевірена: {1}", what.version, crate::mb(size)))
}

struct What<'a> {
    root: &'a Path,
    /// The one with the kernel first.
    boot: &'a [(String, PathBuf)],
    version: String,
    device: String,
    compatible: String,
    made: u64,
}

fn save(what: &What, base: &Path, piece: u64, room: impl Fn(&Path) -> u64, step: &dyn Fn(usize), tell: &Tell, stop: &AtomicBool) -> Result<PathBuf, String> {
    let (mut system, mut files) = (measure(what.root, true), measure(what.root, false));
    let total = system.bytes + files.bytes;
    // It is the persons' everything: on a file system with owners nobody else opens it.
    fs::DirBuilder::new().recursive(true).mode(0o700).create(base).map_err(io_error("copy"))?;
    // How far it can be compressed shows only later; photos and films hardly.
    if room(base) < total / 3 {
        return Err(tr!("Мало места: свободно {0}, нужно до {1}", "Too little room: {0} free, up to {1} needed", "Замало місця: вільно {0}, потрібно до {1}", crate::mb(room(base)), crate::mb(total)));
    }
    let (y, m, d, h, min) = date(what.made);
    let plain: String = what.device.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let name = format!("{plain}_{y}-{m:02}-{d:02}_{h:02}-{min:02}");
    let dir = (1..100).map(|n| base.join(if n == 1 { name.clone() } else { format!("{name}_{n}") })).find(|d| !d.exists()).ok_or("copy")?;
    fs::DirBuilder::new().mode(0o700).create(&dir).map_err(io_error("copy"))?;
    let done = (|| {
        step(1);
        let mut meter = Meter::new(tell);
        let (mut open, mut whole) = (Vec::new(), 0);
        for (name, path) in what.boot {
            let mut f = File::open(path).map_err(io_error("boot"))?;
            whole += io::Seek::seek(&mut f, io::SeekFrom::End(0)).and_then(|n| io::Seek::seek(&mut f, io::SeekFrom::Start(0)).map(|_| n)).map_err(io_error("boot"))?;
            open.push((name, f));
        }
        let (mut buf, mut read, mut boot) = (vec![0u8; 1 << 20], 0, Vec::new());
        for (name, mut f) in open {
            let mut to = Pieces { dir: &dir, name, piece: u64::MAX, now: None, done: Vec::new() };
            loop {
                stopped(stop)?;
                let n = f.read(&mut buf).map_err(io_error("boot"))?;
                if n == 0 {
                    break;
                }
                to.put(&buf[..n]).map_err(io_error("copy"))?;
                read += n as u64;
                meter.at(read, whole);
            }
            to.end().map_err(io_error("copy"))?;
            boot.push(to.done.pop().ok_or("the boot partition is empty")?);
        }
        let more_boot = boot.split_off(1.min(boot.len()));
        let boot = boot.pop().ok_or("no boot partition")?;

        step(2);
        let (mut meter, mut before) = (Meter::new(tell), 0);
        for (name, stream, first) in [("system", &mut system, true), ("files", &mut files, false)] {
            let mut to = Pieces { dir: &dir, name, piece, now: None, done: Vec::new() };
            pack(what.root, first, &mut to, stop, |n| meter.at((before + n).min(total), total))?;
            stream.pieces = to.done;
            before += stream.bytes;
        }

        step(3);
        let about = About {
            format: 1, device: what.device.clone(), compatible: what.compatible.clone(), version: what.version.clone(), made: what.made,
            boot_ours: what.boot.first().is_some_and(|(_, p)| favor_sys::phone_boot::ours(p)), boot, more_boot, system: system.clone(), files: files.clone(),
        };
        let pieces: Vec<&Piece> = about.pieces(true);
        verify(&dir, &pieces, stop, &mut Meter::new(tell))?;
        let text = serde_json::to_string_pretty(&about).map_err(|e| e.to_string())?;
        let tmp = dir.join("about.tmp");
        File::create(&tmp).and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all())).map_err(io_error(ABOUT))?;
        fs::rename(&tmp, dir.join(ABOUT)).map_err(io_error(ABOUT))?;
        sync(&dir);
        sync(base);
        Ok(())
    })();
    // Half a copy is none, and only takes the room.
    done.inspect_err(|_: &String| { let _ = fs::remove_dir_all(&dir); }).map(|()| dir)
}

impl About {
    fn pieces(&self, files: bool) -> Vec<&Piece> {
        let files = if files { self.files.pieces.as_slice() } else { &[] };
        [&self.boot].into_iter().chain(&self.more_boot).chain(&self.system.pieces).chain(files).collect()
    }
}

/// `anew`: the partition is erased and becomes what it was when the copy was made. Otherwise only
/// the system with its settings, accounts and kernel comes back, files and programs stay.
pub fn restore(device: &Device, copy: &Copy, anew: bool, tell: &Tell, stop: &AtomicBool) {
    tell(Say::Over(restore_inner(device, copy, anew, tell, stop)));
}

fn restore_inner(device: &Device, copy: &Copy, anew: bool, tell: &Tell, stop: &AtomicBool) -> Result<String, String> {
    let step = |n: usize| tell(Say::Step { number: n as i32, name: RESTORING[n](), stoppable: n < 2 });
    step(0);
    enough_battery()?;
    let about = &copy.about;
    if about.compatible != device.board.compatible {
        return Err(tr!("Это копия с другого устройства: {0}", "This copy is of another device: {0}", "Це копія з іншого пристрою: {0}", about.device));
    }
    let (stick, own): (Option<Mounted>, _) = match &copy.place {
        Place::Volume(v) => (Some(disk::mount_plugged(v, false)?), None),
        Place::Inside => (None, Some(device.open()?)),
    };
    let dir = match (&stick, &own) {
        (Some(m), _) => m.path().join(FOLDER),
        (_, Some((r, _))) => r.path().join(INSIDE),
        _ => return Err(damaged()),
    }
    .join(&copy.name);
    // Everything is read before anything is erased.
    step(1);
    verify(&dir, &about.pieces(anew), stop, &mut Meter::new(tell))?;
    let needed = if anew { about.system.bytes + about.files.bytes } else { about.system.bytes };
    let size = device.look().size;
    if anew && stick.is_some() && size > 0 && size < needed + SPARE {
        return Err(tr!("Мало места: свободно {0}, нужно до {1}", "Too little room: {0} free, up to {1} needed", "Замало місця: вільно {0}, потрібно до {1}", crate::mb(size), crate::mb(needed)));
    }
    stopped(stop)?;
    step(2);
    if anew && stick.is_some() {
        device.format(&crate::outside::Target::Inside)?;
    }
    let (root, _open) = match own { Some(o) => o, None => device.open()? };
    let root = root.path();
    put(&dir, about, root, anew, &step, tell, |inside_boot| match inside_boot {
        Some(copies) if copies.len() == device.board.parts().len() => device.restore_boot(copies),
        _ => {
            let inside = disk::look_into(&root.join("system").join(IMAGE))?;
            device.write_boot(inside.path())
        }
    })?;
    Ok(tr!("FavorOS {0} из копии стоит на устройстве", "FavorOS {0} from the copy is on the device", "FavorOS {0} з копії стоїть на пристрої", about.version))
}

/// `boot` gets the copies of the boot partitions, or nothing when the one in the system is to be taken.
fn put(dir: &Path, about: &About, root: &Path, anew: bool, step: &dyn Fn(usize), tell: &Tell, boot: impl FnOnce(Option<&[PathBuf]>) -> Result<(), String>) -> Result<(), String> {
    let (system, before, mark) = (root.join("system"), root.join(BEFORE), root.join(UNFINISHED));
    // A restoring that was cut short before: what it left is not a system.
    if before.exists() {
        undo_in(root)?;
    }
    File::create(&mark).and_then(|f| f.sync_all()).map_err(io_error(UNFINISHED))?;
    sync(root);
    if anew {
        // On an empty partition there is nothing to clear; next to its own copies there is.
        for e in fs::read_dir(root).map_err(io_error("disk"))?.flatten() {
            if [INSIDE, UNFINISHED, "lost+found"].iter().any(|k| e.file_name() == *k) {
                continue;
            }
            let gone = if e.file_type().is_ok_and(|t| t.is_dir()) { fs::remove_dir_all(e.path()) } else { fs::remove_file(e.path()) };
            gone.map_err(io_error("disk"))?;
        }
    } else {
        let free = disk::free(root);
        if free < about.system.bytes + (64 << 20) {
            let _ = fs::remove_file(&mark);
            return Err(tr!("Мало места: свободно {0}, нужно до {1}", "Too little room: {0} free, up to {1} needed", "Замало місця: вільно {0}, потрібно до {1}", crate::mb(free), crate::mb(about.system.bytes)));
        }
        if system.exists() {
            fs::rename(&system, &before).map_err(io_error("system"))?;
            sync(root);
        }
    }
    let done = (|| {
        let mut meter = Meter::new(tell);
        unpack(dir, &about.system, root, |n| meter.at(n.min(about.system.bytes), about.system.bytes))?;
        if anew {
            step(3);
            let mut meter = Meter::new(tell);
            unpack(dir, &about.files, root, |n| meter.at(n.min(about.files.bytes), about.files.bytes))?;
        }
        if !system.join(IMAGE).is_file() {
            return Err(damaged());
        }
        // SAFETY: no arguments; everything is on the disk before the kernel changes.
        unsafe { libc::sync() };
        step(4);
        let own: Vec<PathBuf> = [&about.boot].into_iter().chain(&about.more_boot).map(|p| dir.join(&p.name)).collect();
        boot(about.boot_ours.then_some(own.as_slice()))
    })();
    if let Err(e) = done {
        if !anew {
            // The files and the kernel as they were.
            undo_in(root)?;
        }
        return Err(e);
    }
    let _ = fs::remove_file(&mark);
    sync(root);
    let _ = fs::remove_dir_all(&before);
    Ok(())
}

/// The system that was there before an unfinished restoring over it comes back.
fn undo_in(root: &Path) -> Result<(), String> {
    let (system, before) = (root.join("system"), root.join(BEFORE));
    if before.is_dir() {
        if system.exists() {
            fs::remove_dir_all(&system).map_err(io_error("system"))?;
        }
        fs::rename(&before, &system).map_err(io_error("system"))?;
    }
    let _ = fs::remove_file(root.join(UNFINISHED));
    sync(root);
    Ok(())
}

/// Whether an unfinished restoring can be taken back.
pub fn can_undo(root: &Path) -> bool {
    root.join(BEFORE).join(IMAGE).is_file()
}

pub fn undo(device: &Device) -> Result<String, String> {
    let (root, _open) = device.open()?;
    undo_in(root.path())?;
    Ok(pick("Прежняя система вернулась", "The system from before is back", "Попередня система повернулася").into())
}

pub fn delete(device: &Device, copy: &Copy) -> Result<(), String> {
    let gone = |base: PathBuf| {
        let dir = base.join(&copy.name);
        // First what makes it a copy: half of one must not look like a whole one.
        fs::remove_file(dir.join(ABOUT)).and_then(|()| fs::remove_dir_all(&dir)).map_err(io_error("copy"))
    };
    match &copy.place {
        Place::Volume(v) => gone(disk::mount_plugged(v, true)?.path().join(FOLDER)),
        Place::Inside => { let (root, _open) = device.open()?; gone(root.path().join(INSIDE)) }
    }
}

/// For the pictures of the pages.
pub fn made_up() -> Vec<Copy> {
    let one = |place, version: &str, made, gb: u64, compatible: &str, device: &str| Copy {
        place,
        name: String::new(),
        about: About {
            format: 1, device: device.into(), compatible: compatible.into(), version: version.into(), made,
            boot: Piece { name: "boot.000".into(), size: gb << 30, blake3: String::new() }, more_boot: Vec::new(), boot_ours: true, system: Stream::default(), files: Stream::default(),
        },
    };
    vec![
        one(Place::Volume("sda1".into()), "0.6.99", 1_798_300_000, 19, "xiaomi,cupid", "Xiaomi 12"),
        one(Place::Inside, "0.6.97", 1_797_900_000, 17, "xiaomi,cupid", "Xiaomi 12"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    fn quiet() -> Tell {
        Arc::new(|_| {})
    }

    fn write(root: &Path, name: &str, text: &[u8]) {
        let p = root.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    /// Next to the build: there the setting for the case of letters can be tried, in /tmp not.
    fn folder() -> tempfile::TempDir {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        // As after the formatting.
        let _ = set_folds(d.path(), false);
        d
    }

    fn device(root: &Path) -> Vec<u8> {
        write(root, "system/favor-rootfs.sqsh", b"hsqs system one");
        write(root, "system/favor-install.toml", b"user = \"anna\"");
        write(root, "system/swapfile", &[1; 5000]);
        write(root, "system/hibernate-resume", b"259:1 77");
        write(root, "copies/old/x", b"x");
        write(root, "users/anna/Photo.jpg", &(0..3_000_000u32).flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()).collect::<Vec<u8>>());
        write(root, "users/anna/имя с пробелом", b"text");
        fs::set_permissions(root.join("users/anna/Photo.jpg"), fs::Permissions::from_mode(0o640)).unwrap();
        fs::hard_link(root.join("users/anna/Photo.jpg"), root.join("users/anna/same")).unwrap();
        std::os::unix::fs::symlink("/nowhere", root.join("users/anna/link")).unwrap();
        let hole = File::create(root.join("users/anna/hole")).unwrap();
        hole.set_len(1 << 30).unwrap();
        let mut boot = vec![0u8; 3 << 20];
        boot[..8].copy_from_slice(b"ANDROID!");
        boot[40] = 2;
        boot[64..64 + 31].copy_from_slice(b"favoros.installed=name:userdata");
        boot
    }

    fn save_there(root: &Path, boot: &Path, base: &Path) -> Result<PathBuf, String> {
        let other = boot.with_file_name("other");
        fs::write(&other, b"the rest of the start").unwrap();
        let boot = [("boot".to_string(), boot.to_path_buf()), ("vendor_boot".to_string(), other)];
        let what = What { root, boot: &boot, version: "0.7.2".into(), device: "Xiaomi 12".into(), compatible: "xiaomi,cupid".into(), made: 1_798_329_600 };
        save(&what, base, 1 << 20, |_| u64::MAX, &|_| {}, &quiet(), &AtomicBool::new(false))
    }

    #[test]
    fn a_copy_holds_everything_and_brings_it_back() {
        let (a, b, s) = (folder(), folder(), folder());
        let boot = s.path().join("part");
        fs::write(&boot, device(a.path())).unwrap();
        let drive = a.path().join("drive_c");
        fs::create_dir(&drive).unwrap();
        let folding = set_folds(&drive, true).is_ok();
        write(&drive, "Games/A.txt", b"a");
        fs::create_dir_all(drive.join("Games/linux")).unwrap();
        let _ = set_folds(&drive.join("Games/linux"), false);
        write(&drive, "Games/linux/a", b"small");
        let dir = save_there(a.path(), &boot, s.path()).unwrap();
        assert!(dir.ends_with("Xiaomi-12_2026-12-27_00-00"), "{}", dir.display());
        let list = read_list(s.path(), &Place::Inside);
        let about = &list[0].about;
        assert!(about.boot_ours && about.files.pieces.len() > 3, "{about:?}");
        assert!(about.files.pieces.iter().all(|p| p.size <= 1 << 20));

        write(b.path(), "users/anna/stranger", b"gone after it");
        let mut given = None;
        put(&dir, about, b.path(), true, &|_| {}, &quiet(), |b| { given = b.map(|p| p.iter().map(|p| fs::read(p).unwrap()).collect::<Vec<_>>()); Ok(()) }).unwrap();
        assert_eq!(given, Some(vec![fs::read(&boot).unwrap(), b"the rest of the start".to_vec()]), "the boot partitions, byte by byte");
        let u = b.path().join("users/anna");
        assert_eq!(fs::read(u.join("Photo.jpg")).unwrap(), fs::read(a.path().join("users/anna/Photo.jpg")).unwrap());
        assert_eq!(fs::metadata(u.join("Photo.jpg")).unwrap().mode() & 0o777, 0o640);
        assert_eq!(fs::metadata(u.join("Photo.jpg")).unwrap().ino(), fs::metadata(u.join("same")).unwrap().ino());
        assert_eq!(fs::read_link(u.join("link")).unwrap(), Path::new("/nowhere"));
        assert_eq!(fs::read(u.join("имя с пробелом")).unwrap(), b"text");
        let hole = fs::metadata(u.join("hole")).unwrap();
        assert!(hole.len() == 1 << 30 && hole.blocks() < 1000, "holes stay holes");
        for gone in ["users/anna/stranger", "system/swapfile", "system/hibernate-resume", "copies", UNFINISHED, BEFORE] {
            assert!(!b.path().join(gone).exists(), "{gone}");
        }
        assert!(b.path().join("system/favor-rootfs.sqsh").is_file());
        if folding {
            assert!(b.path().join("drive_c/games/a.TXT").is_file(), "the case of letters does not matter there");
            assert!(!b.path().join("USERS").exists() && !b.path().join("drive_c/Games/linux/A").exists());
        } else {
            eprintln!("this file system knows no folders without case");
        }
    }

    #[test]
    fn over_the_system_files_stay_and_a_failure_changes_nothing() {
        let (a, s) = (folder(), folder());
        let boot = s.path().join("part");
        fs::write(&boot, device(a.path())).unwrap();
        let dir = save_there(a.path(), &boot, s.path()).unwrap();
        let about = read_list(s.path(), &Place::Inside).remove(0).about;
        write(a.path(), "system/favor-rootfs.sqsh", b"hsqs broken");
        write(a.path(), "system/later.toml", b"1");
        write(a.path(), "users/anna/new", b"new");
        let system = |n: &str| fs::read(a.path().join("system").join(n)).ok();
        assert!(put(&dir, &about, a.path(), false, &|_| {}, &quiet(), |_| Err("the disk is gone".into())).is_err());
        assert!(system("favor-rootfs.sqsh").unwrap() == b"hsqs broken" && system("later.toml").is_some());
        assert!(!a.path().join(UNFINISHED).exists() && !a.path().join(BEFORE).exists());
        put(&dir, &about, a.path(), false, &|_| {}, &quiet(), |_| Ok(())).unwrap();
        assert!(system("favor-rootfs.sqsh").unwrap() == b"hsqs system one" && system("later.toml").is_none());
        assert_eq!(fs::read(a.path().join("users/anna/new")).unwrap(), b"new");
    }

    #[test]
    fn a_restoring_cut_short_is_taken_back() {
        let a = folder();
        device(a.path());
        fs::rename(a.path().join("system"), a.path().join(BEFORE)).unwrap();
        write(a.path(), "system/half", b"h");
        write(a.path(), UNFINISHED, b"");
        assert!(can_undo(a.path()));
        undo_in(a.path()).unwrap();
        assert!(a.path().join("system/favor-install.toml").is_file() && !a.path().join("system/half").exists() && !a.path().join(UNFINISHED).exists());
    }

    #[test]
    fn a_damaged_copy_is_noticed_and_half_a_copy_goes_away() {
        let (a, s) = (folder(), folder());
        let boot = s.path().join("part");
        fs::write(&boot, device(a.path())).unwrap();
        let (go, halt) = (AtomicBool::new(false), AtomicBool::new(true));
        let what = What { root: a.path(), boot: &[("boot".into(), boot.clone())], version: "1".into(), device: "X".into(), compatible: "x".into(), made: 0 };
        let base = s.path().join("base");
        assert_eq!(save(&what, &base, 1 << 20, |_| u64::MAX, &|_| {}, &quiet(), &halt), Err(String::new()));
        assert_eq!(fs::read_dir(&base).unwrap().count(), 0);
        assert!(save(&what, &base, 1 << 20, |_| 10, &|_| {}, &quiet(), &go).is_err(), "no room");
        let dir = save_there(a.path(), &boot, &base).unwrap();
        let about = read_list(&base, &Place::Inside).remove(0).about;
        let all = about.pieces(true);
        verify(&dir, &all, &go, &mut Meter::new(&quiet())).unwrap();
        let one = dir.join(&about.files.pieces[1].name);
        let mut b = fs::read(&one).unwrap();
        b[1000] ^= 1;
        fs::write(&one, b).unwrap();
        assert_eq!(verify(&dir, &all, &go, &mut Meter::new(&quiet())), Err(damaged()));
        verify(&dir, &about.pieces(false), &go, &mut Meter::new(&quiet())).unwrap();
    }

    /// On loop devices, as root: FAVOR_DISKS="SYSTEM_NAME BOOT_NAME_WITHOUT_SLOT STICK_PARTITION",
    /// the first two by their GPT names, a system image with a version and a boot image inside.
    #[test]
    #[ignore]
    fn on_real_disks() {
        use favor_sys::phone_boot::Board;
        let names = std::env::var("FAVOR_DISKS").unwrap();
        let n: Vec<&str> = names.split(' ').collect();
        let board = Board { name: "Test".into(), compatible: "favoros,test".into(), system: n[0].into(), boot: n[1].into(), with: String::new(), recovery: String::new() };
        let d = Device { board, slot: Some("_a".into()) };
        let tell: Tell = Arc::new(|s| if let Say::Step { name, .. } = s { eprintln!("{name}") });
        let go = AtomicBool::new(false);
        let boot = d.boot_partitions().unwrap().remove(0).1;
        let state = |d: &Device| {
            let (root, _open) = d.open().unwrap();
            let out = Command::new("sh").arg("-c").arg("cd $0; find . -path ./copies -prune -o -path ./lost+found -prune -o ! -name swapfile -printf '%p %m %U:%G %s %l %n\\n' | grep -v '^\\. ' | sort; getfattr -R -d -m - . 2>/dev/null; getcap -r . ; find . -type f ! -path './copies/*' ! -name swapfile -print0 | sort -z | xargs -0 sha256sum").arg(root.path()).output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let (before, kernel) = (state(&d), fs::read(&boot).unwrap());
        assert!(before.lines().count() > 5);
        for place in [Place::Volume(n[2].into()), Place::Inside] {
            eprintln!("{}", make_inner(&d, &place, &tell, &go).unwrap());
            let list = match &place {
                Place::Volume(v) => read_list(&disk::mount_plugged(v, false).unwrap().path().join(FOLDER), &place),
                Place::Inside => all(&d),
            };
            let copy = list.into_iter().find(|c| c.place == place).unwrap();
            for anew in [false, true] {
                {
                    let (root, _open) = d.open().unwrap();
                    fs::write(root.path().join("system/favor-install.toml"), "changed").unwrap();
                    if anew {
                        fs::write(root.path().join("stranger"), "x").unwrap();
                    }
                }
                {
                    let part = d.boot_partitions().unwrap().remove(0).1;
                    let _open = favor_sys::phone_boot::Unsealed::new(&part.file_name().unwrap().to_string_lossy()).unwrap();
                    fs::OpenOptions::new().write(true).open(&part).unwrap().write_all(&[9; 9000]).unwrap();
                }
                eprintln!("{}", restore_inner(&d, &copy, anew, &tell, &go).unwrap());
                assert!(state(&d) == before, "{place:?} {anew}");
                assert!(fs::read(&boot).unwrap() == kernel, "{place:?} {anew}");
                assert_eq!(d.look().version.as_deref(), Some("0.7.9"));
            }
            delete(&d, &copy).unwrap();
        }
    }

    #[test]
    fn names_from_outside_stay_in_their_folder() {
        let p = |name: &str| Piece { name: name.into(), size: 1, blake3: String::new() };
        let mut about = About { format: 1, device: String::new(), compatible: String::new(), version: String::new(), made: 0, boot: p("boot.000"), more_boot: vec![p("vendor_boot.000")], boot_ours: true, system: Stream { pieces: vec![p("system.000")], ..Stream::default() }, files: Stream::default() };
        assert!(about.sound());
        about.files.pieces.push(p("../../etc/x"));
        assert!(!about.sound());
        let d = folder();
        for bad in [hex(b"../out"), hex(b"/etc"), "zz".into()] {
            assert_eq!(unpack(d.path(), &Stream { folds: vec![format!("+{bad}")], ..Stream::default() }, d.path(), |_| {}), Err(damaged()), "{bad}");
        }
        assert_eq!(when(1_798_243_260), "26.12.2026 00:01");
    }
}
