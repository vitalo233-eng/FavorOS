//! Counting and copying. Everything is opened for reading only on the old disk; here a file
//! appears whole or not at all, and one that exists is never replaced.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::find::Tree;
use crate::rights::reading;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub from: PathBuf,
    pub to: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// From a Mac: nothing but zeros means its contents are only in iCloud.
    pub hollow: bool,
}

#[derive(Debug, Default)]
pub struct Found {
    pub items: Vec<Item>,
    pub bytes: u64,
    /// Folders the old system does not let read.
    pub closed: usize,
    /// Files with only a mark of iCloud in their place.
    pub in_cloud: usize,
}

/// Files the systems make for themselves.
fn rubbish(name: &OsStr) -> bool {
    let n = name.to_string_lossy().to_lowercase();
    matches!(
        n.as_str(),
        "desktop.ini" | "thumbs.db" | "$recycle.bin" | "system volume information" | ".ds_store" | ".localized" | ".trash" | ".trashes" | ".fseventsd" | ".spotlight-v100" | ".directory"
    ) || ["~$", "ntuser.", "._"].iter().any(|p| n.starts_with(p))
}

/// Folders a Mac shows as one file: libraries of its programs, full of their own data.
fn library(name: &OsStr) -> bool {
    let n = name.to_string_lossy().to_lowercase();
    [".photoslibrary", ".musiclibrary", ".tvlibrary", ".photolibrary", ".aplibrary"].iter().any(|e| n.ends_with(e))
}

/// Windows allows 255 letters, Linux 255 bytes: a long name in Cyrillic is cut, its ending stays.
pub fn fitting(name: &OsStr, room: usize) -> OsString {
    let max = 255 - room;
    if name.len() <= max {
        return name.to_os_string();
    }
    let (stem, ext) = split(name);
    let ext = if ext.len() > 40 { &[][..] } else { ext };
    let mut cut = max - ext.len();
    while cut > 0 && stem.get(cut).is_some_and(|b| b & 0xC0 == 0x80) {
        cut -= 1;
    }
    let mut out = stem[..cut.min(stem.len())].to_vec();
    out.extend_from_slice(ext);
    OsString::from_vec(out)
}

/// The name and its ending with the dot.
fn split(name: &OsStr) -> (&[u8], &[u8]) {
    let b = name.as_bytes();
    match b.iter().rposition(|c| *c == b'.') {
        Some(i) if i > 0 => b.split_at(i),
        _ => (b, &[]),
    }
}

/// Every file below the tree. Links are left out: in Windows folders they lead back up.
pub fn look(tree: &Tree, stop: &AtomicBool) -> Found {
    let mut out = Found::default();
    let mut todo = vec![(tree.from.clone(), tree.to.clone(), true)];
    while let Some((from, to, top)) = todo.pop() {
        let Ok(rd) = fs::read_dir(&from) else {
            out.closed += 1;
            continue;
        };
        for e in rd.flatten() {
            if stop.load(Ordering::Relaxed) {
                return out;
            }
            let name = e.file_name();
            if rubbish(&name) || (top && (tree.without.contains(&name) || (tree.only_visible && name.as_bytes().starts_with(b".")))) {
                continue;
            }
            // Older macOS leaves ".name.pdf.icloud" for a file that is only in iCloud.
            if tree.mac && name.as_bytes().starts_with(b".") && name.as_bytes().ends_with(b".icloud") {
                out.in_cloud += 1;
                continue;
            }
            let Ok(m) = fs::symlink_metadata(e.path()) else { continue };
            let to = to.join(fitting(&name, 0));
            if m.is_dir() {
                if library(&name) {
                    continue;
                }
                todo.push((e.path(), to, false));
            } else if m.is_file() {
                let ext = split(&name).1.to_ascii_lowercase();
                // A shortcut points at a program or a place of that Windows.
                if ext == b".lnk" || (tree.only_fonts && ![&b".ttf"[..], b".otf", b".ttc"].contains(&&ext[..])) {
                    continue;
                }
                out.bytes += m.len();
                out.items.push(Item { from: e.path(), to, size: m.len(), modified: m.modified().ok(), hollow: tree.mac });
            }
        }
    }
    out
}

fn open_source(p: &Path) -> io::Result<File> {
    // Without O_NOATIME even reading may note the time of it on that disk; only the owner of a
    // file may ask for it.
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let open = |f| OpenOptions::new().read(true).custom_flags(f).open(p);
    open(flags | libc::O_NOATIME).or_else(|_| open(flags))
}

/// The same time (NTFS and FAT round it) and size, or the same contents.
fn same(item: &Item, there: &Path) -> bool {
    let Ok(m) = fs::symlink_metadata(there) else { return false };
    if !m.is_file() || m.len() != item.size {
        return false;
    }
    let near = |a: SystemTime, b: SystemTime| a.duration_since(b).unwrap_or_else(|e| e.duration()) <= Duration::from_secs(2);
    if item.modified.zip(m.modified().ok()).is_some_and(|(a, b)| near(a, b)) {
        return true;
    }
    let (Ok(mut a), Ok(mut b)) = (reading(|| open_source(&item.from)), File::open(there)) else { return false };
    let (mut x, mut y) = (vec![0u8; 1 << 18], vec![0u8; 1 << 18]);
    loop {
        let (Ok(n), Ok(k)) = (fill(&mut a, &mut x), fill(&mut b, &mut y)) else { return false };
        if n != k || x[..n] != y[..k] {
            return false;
        }
        if n == 0 {
            return true;
        }
    }
}

fn fill(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// What is needed on this disk and how many files are here already with other contents.
pub fn compare(items: &[Item], stop: &AtomicBool) -> (u64, usize) {
    let (mut bytes, mut other) = (0, 0);
    for i in items {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match fs::symlink_metadata(&i.to) {
            Ok(_) if same(i, &i.to) => {}
            Ok(_) => {
                other += 1;
                bytes += i.size;
            }
            Err(_) => bytes += i.size,
        }
    }
    (bytes, other)
}

/// Free space where `path` will be.
pub fn free(path: &Path) -> Option<u64> {
    let there = path.ancestors().find(|p| p.exists())?;
    let c = std::ffi::CString::new(there.as_os_str().as_bytes()).ok()?;
    // SAFETY: a valid path and a zeroed structure of the right type.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then_some(s.f_bavail as u64 * s.f_frsize as u64)
    }
}

/// Left free for the system itself.
pub const RESERVE: u64 = 1 << 30;

/// For a file that is here already with other contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    /// The one from Windows comes beside it under another name.
    KeepBoth,
    /// Only the one here stays.
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Asked,
    DiskFull,
}

#[derive(Debug, Default)]
pub struct Report {
    pub copied: usize,
    pub bytes: u64,
    /// Here already, the same.
    pub same: usize,
    pub skipped: usize,
    pub beside: usize,
    pub failed: Vec<(PathBuf, io::Error)>,
    pub stopped: Option<Stop>,
}

/// How far it is, read by the window from another thread.
#[derive(Default)]
pub struct Progress {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
    pub name: std::sync::Mutex<String>,
}

enum Fail {
    Stop(Stop),
    /// Reading or writing this one file.
    One(io::Error),
    /// The place was taken meanwhile.
    Taken,
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        match e.raw_os_error() {
            Some(libc::ENOSPC | libc::EDQUOT) => Fail::Stop(Stop::DiskFull),
            _ => Fail::One(e),
        }
    }
}

/// Copies everything; `mark` is the word put behind names of [`Existing::KeepBoth`].
pub fn copy(items: &[Item], existing: Existing, mark: &str, stop: &AtomicBool, progress: &Progress) -> Report {
    let mut r = Report::default();
    let mut buf = vec![0u8; 1 << 20];
    for (n, item) in items.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            r.stopped = Some(Stop::Asked);
            break;
        }
        if let Ok(mut name) = progress.name.lock() {
            *name = item.from.file_name().unwrap_or_default().to_string_lossy().into_owned();
        }
        let before = progress.bytes.load(Ordering::Relaxed);
        match copy_one(item, existing, mark, stop, progress, &mut buf, &mut r) {
            Ok(()) => {}
            Err(Fail::Stop(s)) => {
                r.stopped = Some(s);
                break;
            }
            Err(Fail::One(e)) => r.failed.push((item.from.clone(), e)),
            Err(Fail::Taken) => r.failed.push((item.from.clone(), io::Error::from_raw_os_error(libc::EEXIST))),
        }
        progress.bytes.store(before + item.size, Ordering::Relaxed);
        progress.files.store(n as u64 + 1, Ordering::Relaxed);
    }
    r
}

fn copy_one(item: &Item, existing: Existing, mark: &str, stop: &AtomicBool, p: &Progress, buf: &mut [u8], r: &mut Report) -> Result<(), Fail> {
    // A few tries: another program may take a name while the file is copied.
    for _ in 0..5 {
        let mut to = item.to.clone();
        let mut beside = false;
        if fs::symlink_metadata(&to).is_ok() {
            if same(item, &to) {
                r.same += 1;
                return Ok(());
            }
            if existing == Existing::Skip {
                r.skipped += 1;
                return Ok(());
            }
            match free_name(item, mark) {
                Some(n) => to = n,
                // Brought over the last time.
                None => {
                    r.same += 1;
                    return Ok(());
                }
            }
            beside = true;
        }
        match write_new(item, &to, stop, p, buf) {
            Ok(bytes) => {
                r.copied += 1;
                r.bytes += bytes;
                r.beside += usize::from(beside);
                return Ok(());
            }
            Err(Fail::Taken) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(Fail::Taken)
}

/// "name (Windows).txt", "name (Windows 2).txt"…; `None` when one of them is this very file.
fn free_name(item: &Item, mark: &str) -> Option<PathBuf> {
    let name = fitting(item.to.file_name().unwrap_or_default(), mark.len() + 12);
    let (stem, ext) = split(&name);
    for n in 1u32.. {
        let mut out = stem.to_vec();
        out.extend_from_slice(if n == 1 { format!(" ({mark})") } else { format!(" ({mark} {n})") }.as_bytes());
        out.extend_from_slice(ext);
        let p = item.to.with_file_name(OsString::from_vec(out));
        if fs::symlink_metadata(&p).is_err() {
            return Some(p);
        }
        if same(item, &p) {
            return None;
        }
    }
    None
}

/// Removes the unfinished file whatever happens.
/// What a file of zeros from a Mac is reported as.
pub const ONLY_IN_CLOUD: i32 = libc::ENODATA;

struct Unfinished(PathBuf);

impl Drop for Unfinished {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn write_new(item: &Item, to: &Path, stop: &AtomicBool, p: &Progress, buf: &mut [u8]) -> Result<u64, Fail> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let mut from = reading(|| open_source(&item.from))?;
    let meta = from.metadata()?;
    if !meta.is_file() {
        return Err(Fail::One(io::ErrorKind::InvalidInput.into()));
    }
    let dir = to.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(dir)?;
    let part = Unfinished(dir.join(format!(".favor-migrate-{}-{}.part", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed))));
    let mut out = OpenOptions::new().write(true).create_new(true).custom_flags(libc::O_NOFOLLOW).open(&part.0)?;
    let (mut done, mut empty) = (0, item.hollow);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Fail::Stop(Stop::Asked));
        }
        let n = fill(&mut from, buf)?;
        if n == 0 {
            break;
        }
        empty = empty && buf[..n].iter().all(|b| *b == 0);
        out.write_all(&buf[..n])?;
        done += n as u64;
        p.bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    if done != meta.size() {
        return Err(Fail::One(io::ErrorKind::UnexpectedEof.into()));
    }
    if empty && done > 0 {
        return Err(Fail::One(io::Error::from_raw_os_error(ONLY_IN_CLOUD)));
    }
    if let Some(t) = item.modified {
        let _ = out.set_modified(t);
    }
    drop(out);
    place(&part.0, to)?;
    Ok(done)
}

/// Gives the finished file its name unless somebody has it.
fn place(part: &Path, to: &Path) -> Result<(), Fail> {
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| Fail::One(io::ErrorKind::InvalidInput.into()));
    let (a, b) = (c(part)?, c(to)?);
    // SAFETY: two valid paths.
    if unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EEXIST) => Err(Fail::Taken),
        // The file system does not know that way: a second name does not replace anything either.
        Some(libc::EINVAL | libc::ENOSYS) => fs::hard_link(part, to).map_err(|e| if e.kind() == io::ErrorKind::AlreadyExists { Fail::Taken } else { e.into() }),
        _ => Err(e.into()),
    }
}

/// Writes out what was copied, so a power cut after "done" loses nothing.
pub fn settle(home: &Path) {
    if let Ok(d) = File::open(home) {
        // SAFETY: an open descriptor.
        unsafe { libc::syncfs(d.as_raw_fd()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::tests::{put, windows};
    use crate::find::{sources, trees, Part};

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// Names, sizes, times and rights of a whole tree.
    fn picture(dir: &Path) -> Vec<(PathBuf, u64, i64, u32)> {
        let mut v = vec![];
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(d).unwrap().flatten() {
                let m = fs::symlink_metadata(e.path()).unwrap();
                v.push((e.path(), m.len(), m.mtime_nsec() + m.mtime() * 1_000_000_000, m.mode()));
                if m.is_dir() {
                    todo.push(e.path());
                }
            }
        }
        v.sort();
        v
    }

    fn all(win: &Path, home: &Path) -> Vec<Item> {
        let s = sources(&[win.to_path_buf()], Path::new("/nonexistent")).pop().unwrap_or_else(|| windows(win));
        trees(&s, Part::Documents, home).iter().flat_map(|t| look(t, &never()).items).collect()
    }

    #[test]
    fn everything_comes_over_once_and_windows_stays_as_it_was() {
        let (win, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let s = windows(win.path());
        let docs = s.home.join("Documents");
        put(docs.join("a 'b'\nc/\"q\".txt"), b"strange");
        put(docs.join(OsStr::from_bytes(b"bad-\xff-name.bin")), b"bytes");
        put(docs.join("empty"), b"");
        put(docs.join("Game.lnk"), b"x");
        // The old names of Windows: links that go round in circles.
        std::os::unix::fs::symlink(&docs, docs.join("My Documents")).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        File::options().write(true).open(docs.join("empty")).unwrap().set_modified(old).unwrap();
        let before = picture(win.path());

        let items = all(win.path(), home.path());
        assert_eq!(items.len(), 4);
        let r = copy(&items, Existing::KeepBoth, "Windows", &never(), &Progress::default());
        assert_eq!((r.copied, r.same, r.failed.len(), r.stopped), (4, 0, 0, None));
        assert_eq!(fs::read(home.path().join("Documents/a 'b'\nc/\"q\".txt")).unwrap(), b"strange");
        assert_eq!(fs::read(home.path().join("Documents").join(OsStr::from_bytes(b"bad-\xff-name.bin"))).unwrap(), b"bytes");
        assert_eq!(fs::metadata(home.path().join("Documents/empty")).unwrap().modified().unwrap(), old);
        assert_eq!(picture(win.path()), before);

        let after = picture(home.path());
        assert_eq!(compare(&items, &never()), (0, 0));
        let r = copy(&items, Existing::KeepBoth, "Windows", &never(), &Progress::default());
        assert_eq!((r.copied, r.same), (0, 4));
        assert_eq!(picture(home.path()), after);
    }

    #[test]
    fn a_file_that_is_here_is_never_replaced() {
        let (win, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let items = all(win.path(), home.path());
        let mine = home.path().join("Documents/resume.docx");
        put(mine.clone(), b"mine!");
        File::options().write(true).open(&mine).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(compare(&items, &never()), (5, 1));
        let r = copy(&items, Existing::Skip, "Windows", &never(), &Progress::default());
        assert_eq!((r.copied, r.skipped), (0, 1));
        let r = copy(&items, Existing::KeepBoth, "Windows", &never(), &Progress::default());
        assert_eq!((r.copied, r.beside), (1, 1));
        assert_eq!(fs::read(&mine).unwrap(), b"mine!");
        assert_eq!(fs::read(home.path().join("Documents/resume (Windows).docx")).unwrap(), b"hello");
        // Again: it is known already. Another one gets a number.
        assert_eq!(copy(&items, Existing::KeepBoth, "Windows", &never(), &Progress::default()).same, 1);
        put(home.path().join("Documents/resume (Windows).docx"), b"other text");
        copy(&items, Existing::KeepBoth, "Windows", &never(), &Progress::default());
        assert_eq!(fs::read(home.path().join("Documents/resume (Windows 2).docx")).unwrap(), b"hello");
        // The same text with another date is the same file.
        put(mine.clone(), b"hello");
        assert_eq!(copy(&items, Existing::KeepBoth, "Windows", &never(), &Progress::default()).same, 1);
    }

    #[test]
    fn stopping_leaves_no_half_files() {
        let (win, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let items = all(win.path(), home.path());
        let r = copy(&items, Existing::Skip, "Windows", &AtomicBool::new(true), &Progress::default());
        assert_eq!((r.copied, r.stopped), (0, Some(Stop::Asked)));
        // In the middle of a file.
        let to = home.path().join("x/y");
        let e = write_new(&items[0], &to, &AtomicBool::new(true), &Progress::default(), &mut [0; 8]);
        assert!(matches!(e, Err(Fail::Stop(Stop::Asked))));
        assert_eq!(fs::read_dir(home.path().join("x")).unwrap().count(), 0);
    }

    #[test]
    fn one_bad_file_does_not_stop_the_others() {
        let (win, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut items = all(win.path(), home.path());
        items.insert(0, Item { from: "/nonexistent/a".into(), to: home.path().join("a"), size: 7, modified: None, hollow: false });
        // A folder is wanted where a file is.
        put(home.path().join("f"), b"file");
        items.insert(0, Item { from: items[1].from.clone(), to: home.path().join("f/b"), size: 5, modified: None, hollow: false });
        let p = Progress::default();
        let r = copy(&items, Existing::KeepBoth, "Windows", &never(), &p);
        assert_eq!((r.copied, r.failed.len()), (1, 2));
        assert_eq!((p.files.load(Ordering::Relaxed), p.bytes.load(Ordering::Relaxed)), (3, 17));
    }

    #[test]
    fn a_full_disk_stops_everything() {
        assert!(matches!(Fail::from(io::Error::from_raw_os_error(libc::ENOSPC)), Fail::Stop(Stop::DiskFull)));
        assert!(free(Path::new("/nonexistent/deep/path")).is_some_and(|f| f > 0));
    }

    #[test]
    fn long_names_of_windows_fit() {
        let long = OsString::from("я".repeat(240) + ".docx");
        let f = fitting(&long, 0);
        assert!(f.len() <= 255 && f.to_str().unwrap().ends_with("я.docx"));
        assert_eq!(fitting(OsStr::new("short.txt"), 30), "short.txt");
        let (win, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        put(win.path().join("src"), b"1");
        let item = Item { from: win.path().join("src"), to: home.path().join(&f), size: 1, modified: None, hollow: false };
        put(item.to.clone(), b"22");
        assert_eq!(copy(&[item], Existing::KeepBoth, "Windows", &never(), &Progress::default()).beside, 1);
    }
}
