//! An exact copy of a folder on another disk: owners, rights, times, attributes, links and holes.
//! Every file is read back from the disk and compared before anything relies on the copy.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::hash::Hasher;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::disk::cstr;
use crate::moving::{Control, Fail, Stage};

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Dir,
    File,
    Link(PathBuf),
    Fifo,
    Device(u64),
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    rel: PathBuf,
    kind: Kind,
    mode: u32,
    uid: u32,
    gid: u32,
    size: u64,
    blocks: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
    inode: u64,
    links: u64,
}

/// What there is to copy, as it was when it was looked at.
#[derive(Debug, Clone, PartialEq)]
pub struct Tree {
    entries: Vec<Entry>,
    /// Bytes to read.
    pub bytes: u64,
    /// Bytes it takes on a disk.
    pub needs: u64,
}

impl Tree {
    /// Nothing was written meanwhile. How many blocks a file takes changes by itself.
    pub fn same(&self, now: &Tree) -> bool {
        let plain = |e: &Entry| Entry { blocks: 0, ..e.clone() };
        self.entries.len() == now.entries.len() && self.entries.iter().zip(&now.entries).all(|(a, b)| plain(a) == plain(b))
    }
}

pub fn look(src: &Path, stop: &dyn Fn() -> bool) -> Result<Tree, Fail> {
    let dev = fs::symlink_metadata(src)?.dev();
    let mut tree = Tree { entries: Vec::new(), bytes: 0, needs: 0 };
    let mut seen = std::collections::HashSet::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        if stop() {
            return Err(Fail::Cancelled);
        }
        let at = if rel.as_os_str().is_empty() { src.to_path_buf() } else { src.join(&rel) };
        let m = fs::symlink_metadata(&at)?;
        if m.dev() != dev {
            return Err(Fail::OtherDisk(at));
        }
        let t = m.file_type();
        let kind = if t.is_dir() {
            Kind::Dir
        } else if t.is_symlink() {
            Kind::Link(fs::read_link(&at)?)
        } else if t.is_file() {
            Kind::File
        } else if t.is_fifo() {
            Kind::Fifo
        } else if t.is_socket() {
            // Belongs to a program that ran once; it makes a new one.
            continue;
        } else {
            Kind::Device(m.rdev())
        };
        if kind == Kind::Dir {
            let mut names: Vec<_> = fs::read_dir(&at)?.collect::<io::Result<Vec<_>>>()?.into_iter().map(|e| e.file_name()).collect();
            names.sort();
            todo.extend(names.into_iter().rev().map(|n| rel.join(n)));
        }
        let first = m.nlink() < 2 || t.is_dir() || seen.insert(m.ino());
        if kind == Kind::File && first {
            tree.bytes += m.len();
        }
        if first {
            tree.needs += (m.blocks() * 512).max(4096);
        }
        tree.entries.push(Entry {
            rel,
            kind,
            mode: m.mode() & 0o7777,
            uid: m.uid(),
            gid: m.gid(),
            size: m.len(),
            blocks: m.blocks(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
            inode: m.ino(),
            links: m.nlink(),
        });
    }
    Ok(tree)
}

/// Names in one folder that only differ in large and small letters.
pub fn clashes(tree: &Tree) -> Option<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    tree.entries.iter().find(|e| !seen.insert(e.rel.to_string_lossy().to_lowercase())).map(|e| e.rel.clone())
}

fn attributes(from: &Path, to: &Path, strict: bool) -> io::Result<()> {
    let (a, b) = (cstr(from)?, cstr(to)?);
    // SAFETY: valid C strings; a null buffer of length 0 asks for the size.
    let n = unsafe { libc::llistxattr(a.as_ptr(), std::ptr::null_mut(), 0) };
    if n <= 0 {
        return Ok(());
    }
    let mut names = vec![0u8; n as usize];
    // SAFETY: the buffer has the length given.
    let n = unsafe { libc::llistxattr(a.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    names.truncate(n.max(0) as usize);
    for name in names.split(|c| *c == 0).filter(|n| !n.is_empty()) {
        let name = std::ffi::CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        let mut value = vec![0u8; 65536];
        // SAFETY: valid strings, the buffer has the length given.
        let n = unsafe { libc::lgetxattr(a.as_ptr(), name.as_ptr(), value.as_mut_ptr().cast(), value.len()) };
        if n < 0 {
            continue;
        }
        // SAFETY: as above.
        if unsafe { libc::lsetxattr(b.as_ptr(), name.as_ptr(), value.as_ptr().cast(), n as usize, 0) } != 0 && strict {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn times(to: &Path, e: &Entry) -> io::Result<()> {
    let t = libc::timespec { tv_sec: e.mtime.0, tv_nsec: e.mtime.1 };
    let c = cstr(to)?;
    // SAFETY: a valid C string and two timespecs.
    match unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), [t, t].as_ptr(), libc::AT_SYMLINK_NOFOLLOW) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Owner, rights, attributes. As root everything has to come out the same; the person's own
/// copy is theirs, whoever a file belonged to.
fn dress(from: &Path, to: &Path, e: &Entry, root: bool) -> io::Result<()> {
    if root {
        std::os::unix::fs::lchown(to, Some(e.uid), Some(e.gid))?;
    }
    // While it may still be written to.
    attributes(from, to, root)?;
    if !matches!(e.kind, Kind::Link(_)) {
        // SAFETY: no preconditions.
        let mine = root || e.uid == unsafe { libc::geteuid() };
        // What was somebody else's is the person's now, and its owner can read and remove it.
        let mode = if mine { e.mode } else { e.mode | if e.kind == Kind::Dir { 0o700 } else { 0o600 } };
        fs::set_permissions(to, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

const CHUNK: usize = 1 << 20;

fn hash_of(h: std::collections::hash_map::DefaultHasher) -> u64 {
    h.finish()
}

/// Copies one file; its hash is made of what was read.
fn file(from: &Path, to: &Path, e: &Entry, buf: &mut [u8], tick: &mut dyn FnMut(u64) -> Result<(), Fail>) -> Result<u64, Fail> {
    let mut src = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(from)?;
    let mut dst = OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?;
    let holes = e.blocks * 512 + 4096 < e.size;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    let mut done = 0u64;
    loop {
        // Always whole pieces: the hash is made the same way when reading back.
        let n = fill(&mut src, buf)?;
        if n == 0 {
            break;
        }
        hash.write(&buf[..n]);
        if holes && buf[..n].iter().all(|b| *b == 0) {
            dst.seek(SeekFrom::Current(n as i64))?;
        } else {
            dst.write_all(&buf[..n])?;
        }
        done += n as u64;
        tick(n as u64)?;
    }
    if done != e.size {
        return Err(Fail::Changed);
    }
    if holes {
        dst.set_len(done)?;
    }
    Ok(hash_of(hash))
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

/// Copies `tree`, looked at in `src`, to `dst`, which must not exist, and reads it back.
/// `fold`: whether names there are the same in large and small letters; None as it comes.
pub fn copy(tree: &Tree, src: &Path, dst: &Path, fold: Option<bool>, c: &Control) -> Result<(), Fail> {
    // SAFETY: no preconditions. Changing owners needs root itself, not the rights of a thread.
    let root = c.as_root;
    let home = dst.parent().ok_or(Fail::Changed)?;
    let dev = fs::metadata(home)?.dev();
    let mut buf = vec![0u8; CHUNK];
    let mut hashes: HashMap<usize, u64> = HashMap::new();
    let mut firsts: HashMap<u64, PathBuf> = HashMap::new();
    let mut done = 0u64;
    let all = tree.bytes;
    for (i, e) in tree.entries.iter().enumerate() {
        if (c.stop)() {
            return Err(Fail::Cancelled);
        }
        let top = e.rel.as_os_str().is_empty();
        let (from, to) = if top { (src.to_path_buf(), dst.to_path_buf()) } else { (src.join(&e.rel), dst.join(&e.rel)) };
        // The disk was pulled out: its folder is now an empty one on the system disk.
        if to.parent().and_then(|p| fs::metadata(p).ok()).is_none_or(|m| m.dev() != dev) {
            return Err(Fail::DiskGone);
        }
        match &e.kind {
            Kind::Dir => {
                fs::create_dir(&to)?;
                fs::set_permissions(&to, fs::Permissions::from_mode(0o700))?;
                if let Some(on) = fold.filter(|_| top) {
                    set_fold(&to, on);
                }
                crate::moving::changed();
                continue;
            }
            Kind::File => {
                if e.links > 1 {
                    if let Some(first) = firsts.get(&e.inode) {
                        fs::hard_link(dst.join(first), &to)?;
                        continue;
                    }
                    firsts.insert(e.inode, e.rel.clone());
                }
                let mut tick = |n: u64| {
                    done += n;
                    (c.report)(Stage::Copying, done, all);
                    if (c.stop)() { Err(Fail::Cancelled) } else { Ok(()) }
                };
                hashes.insert(i, file(&from, &to, e, &mut buf, &mut tick)?);
            }
            Kind::Link(target) => std::os::unix::fs::symlink(target, &to)?,
            Kind::Fifo | Kind::Device(_) => {
                let (kind, dev) = match e.kind {
                    Kind::Device(d) => (fs::symlink_metadata(&from)?.mode() & libc::S_IFMT, d),
                    _ => (libc::S_IFIFO, 0),
                };
                let p = cstr(&to)?;
                // SAFETY: a valid C string.
                if unsafe { libc::mknod(p.as_ptr(), kind | 0o600, dev) } != 0 {
                    return Err(io::Error::last_os_error().into());
                }
            }
        }
        dress(&from, &to, e, root)?;
        times(&to, e)?;
        crate::moving::changed();
    }
    // Folders last, the innermost first: filling them changes their time.
    for e in tree.entries.iter().rev().filter(|e| e.kind == Kind::Dir) {
        let (from, to) = (src.join(&e.rel), dst.join(&e.rel));
        dress(&from, &to, e, root)?;
        times(&to, e)?;
    }
    sync(home)?;
    let mut done = 0u64;
    for (i, e) in tree.entries.iter().enumerate() {
        let to = if e.rel.as_os_str().is_empty() { dst.to_path_buf() } else { dst.join(&e.rel) };
        let m = fs::symlink_metadata(&to)?;
        if m.dev() != dev {
            return Err(Fail::DiskGone);
        }
        let same = match &e.kind {
            Kind::Dir => m.is_dir(),
            Kind::File => m.is_file() && m.len() == e.size,
            Kind::Link(t) => fs::read_link(&to)? == *t,
            Kind::Fifo => m.file_type().is_fifo(),
            Kind::Device(d) => m.rdev() == *d,
        };
        if !same {
            return Err(Fail::Different(e.rel.clone()));
        }
        let Some(want) = hashes.get(&i) else { continue };
        let mut f = File::open(&to)?;
        // From the disk, not from memory.
        // SAFETY: a valid descriptor.
        unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        loop {
            let n = fill(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            hash.write(&buf[..n]);
            done += n as u64;
            (c.report)(Stage::Checking, done, all);
            if (c.stop)() {
                return Err(Fail::Cancelled);
            }
        }
        if hash_of(hash) != *want {
            return Err(Fail::Different(e.rel.clone()));
        }
    }
    Ok(())
}

/// Everything that is still in `old` is in `new` too, under the same names, and no file in `old`
/// was written later.
pub fn covers(old: &Path, new: &Path) -> bool {
    let Ok(tree) = look(old, &|| false) else { return false };
    tree.entries.iter().all(|e| {
        let at = if e.rel.as_os_str().is_empty() { fs::metadata(new) } else { fs::symlink_metadata(new.join(&e.rel)) };
        let late = |m: &fs::Metadata| m.is_file() && fs::symlink_metadata(old.join(&e.rel)).is_ok_and(|o| o.mtime() > m.mtime());
        at.is_ok_and(|m| m.is_dir() == (e.kind == Kind::Dir) && !late(&m))
    })
}

/// No file in `dir` was written at `then` or later.
pub fn quiet_since(dir: &Path, then: std::time::SystemTime) -> bool {
    let Ok(tree) = look(dir, &|| false) else { return false };
    tree.entries.iter().all(|e| fs::symlink_metadata(dir.join(&e.rel)).is_ok_and(|m| !m.is_file() || m.modified().is_ok_and(|t| t < then)))
}

/// Everything written to the file system of `path` is on the disk.
pub fn sync(path: &Path) -> io::Result<()> {
    let f = File::open(path)?;
    // SAFETY: a valid descriptor.
    match unsafe { libc::syncfs(f.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

const GET_FLAGS: libc::c_ulong = 0x8008_6601;
const SET_FLAGS: libc::c_ulong = 0x4008_6602;
const FOLD: libc::c_long = 0x4000_0000;

/// Whether names in the folder are the same in large and small letters.
pub fn folds(dir: &Path) -> bool {
    let Ok(f) = File::open(dir) else { return false };
    let mut flags: libc::c_long = 0;
    // SAFETY: the ioctl fills one long.
    unsafe { libc::ioctl(f.as_raw_fd(), GET_FLAGS as _, &mut flags) == 0 && flags & FOLD != 0 }
}

/// For an empty folder; where the file system cannot do it, Windows programs still find their
/// files, only slower.
fn set_fold(dir: &Path, on: bool) {
    let Ok(f) = File::open(dir) else { return };
    let mut flags: libc::c_long = 0;
    // SAFETY: the ioctls read and fill one long.
    unsafe {
        if libc::ioctl(f.as_raw_fd(), GET_FLAGS as _, &mut flags) == 0 && (flags & FOLD != 0) != on {
            flags ^= FOLD;
            libc::ioctl(f.as_raw_fd(), SET_FLAGS as _, &flags);
        }
    }
}
