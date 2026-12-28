//! Files of the applications in the secure world. They are encrypted and signed there; here they
//! are kept in a folder of our own, whatever path the application names. The partitions of
//! Android (`persist` too) are not touched: a file that is only there does not exist here. What
//! an application looks for on `persist` is in the folder `persist`, by whichever way it asks.
//! Both listeners know a file under one name: an application may look for it with one and read
//! it with the other.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::listen::{put, word, Listen};

/// Whole files: read or written in one request.
pub const WHOLE: u32 = 0x7000;
pub const WHOLE_BLOCK: usize = 504 * 1024;
const WHOLE_DATA: usize = 500 * 1024;
/// Files that are opened, read, written and closed.
pub const OPENED: u32 = 0xa;
pub const OPENED_BLOCK: usize = 20 * 1024;
const OPENED_DATA: usize = 20_000;

const NAME: usize = 256;
const MINUS: u32 = u32::MAX;
/// Begins the notes of what was to be kept and is not.
pub const FAILED: &str = "NOT KEPT: ";

/// Every request with its answer, without contents.
pub type Log = Arc<Mutex<Vec<String>>>;

struct Folder {
    root: PathBuf,
    log: Log,
}

type Errno = i32;

fn errno(e: &std::io::Error) -> Errno {
    e.raw_os_error().unwrap_or(match e.kind() {
        ErrorKind::NotFound => libc::ENOENT,
        _ => libc::EIO,
    })
}

fn name(b: &[u8], at: usize) -> &[u8] {
    b[at..at + NAME].split(|c| *c == 0).next().unwrap_or(&[])
}

fn shown(b: &[u8], at: usize) -> String {
    name(b, at).escape_ascii().to_string()
}

fn outcome(r: Result<u32, Errno>) -> String {
    match r {
        Ok(n) => n.to_string(),
        Err(e) => format!("error {e}, {}", std::io::Error::from_raw_os_error(e)),
    }
}

impl Folder {
    fn note(&self, text: String) {
        let mut l = self.log.lock().unwrap_or_else(|e| e.into_inner());
        if l.len() < 4000 {
            l.push(text);
        }
    }

    /// The place of the name at `at`, always inside the folder.
    fn place(&self, part: &str, b: &[u8], at: usize) -> Result<PathBuf, Errno> {
        let name = std::str::from_utf8(name(b, at)).map_err(|_| libc::EINVAL)?;
        let bare = name.trim_start_matches('/');
        let (part, name) = [("mnt/vendor/persist/", "persist"), ("persist/", "persist"), ("data/vendor/tzstorage/", "data")]
            .iter()
            .find_map(|(p, part)| bare.strip_prefix(p).map(|rest| (*part, rest)))
            .unwrap_or((part, name));
        let mut p = self.root.join(part);
        let mut any = false;
        for c in Path::new(name).components() {
            match c {
                Component::Normal(c) => (p, any) = (p.join(c), true),
                Component::RootDir | Component::CurDir => {}
                _ => return Err(libc::EACCES),
            }
        }
        if any { Ok(p) } else { Err(libc::EINVAL) }
    }

    fn parents(&self, p: &Path) -> std::io::Result<()> {
        p.parent().map_or(Ok(()), |d| std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d))
    }
}

pub struct Whole(Folder);

impl Whole {
    pub fn new(root: &Path, log: Log) -> Self {
        Self(Folder { root: root.into(), log })
    }

    fn run(&self, b: &mut [u8]) -> Result<u32, Errno> {
        // 0 to 3 name the file in full, 4 to 7 are for the data partition, 8 to 11 for `persist`.
        let part = match word(b, 0) {
            0..=3 => "files",
            4..=7 => "data",
            8..=11 => "persist/data",
            _ => return Err(-1),
        };
        let p = self.0.place(part, b, 4)?;
        // More than fits is cut, and the rest asked for again.
        let (offset, count) = (u64::from(word(b, 260)), (word(b, 264) as usize).min(WHOLE_DATA));
        let e = |e: std::io::Error| errno(&e);
        match word(b, 0) % 4 {
            0 => {
                let mut f = File::open(&p).map_err(e)?;
                f.seek(SeekFrom::Start(offset)).map_err(e)?;
                let mut data = Vec::new();
                f.take(count as u64).read_to_end(&mut data).map_err(e)?;
                b[12..12 + data.len()].copy_from_slice(&data);
                Ok(data.len() as u32)
            }
            1 => {
                self.0.parents(&p).map_err(e)?;
                if word(b, 268) != 0 && p.exists() {
                    let mut bak = p.clone().into_os_string();
                    bak.push(".bak");
                    std::fs::copy(&p, bak).map_err(e)?;
                }
                // Not cut: only a part of the file may be written.
                let f = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(&p).map_err(e)?;
                f.write_all_at(&b[272..272 + count], offset).map_err(e)?;
                f.sync_all().map_err(e)?;
                Ok(count as u32)
            }
            2 => std::fs::remove_file(&p).map(|()| 0).map_err(e),
            _ => {
                let to = self.0.place(part, b, 260)?;
                self.0.parents(&to).map_err(e)?;
                std::fs::rename(&p, &to).map(|()| 0).map_err(e)
            }
        }
    }
}

impl Listen for Whole {
    fn answer(&mut self, b: &mut [u8]) {
        // The version of the format of these files.
        if word(b, 0) == 12 {
            put(b, 4, 2);
            put(b, 8, 0);
            self.0.note("whole 12 version -> 2".into());
            return;
        }
        let c = word(b, 0);
        let what = match c % 4 {
            _ if c > 11 => format!("whole {c:#x}, not known"),
            2 => format!("whole {c} remove {}", shown(b, 4)),
            3 => format!("whole {c} rename {} to {}", shown(b, 4), shown(b, 260)),
            n => {
                let backup = if n == 1 { format!(" backup {}", word(b, 268)) } else { String::new() };
                format!("whole {c} {} {} at {} count {}{backup}", ["read", "write"][n as usize], shown(b, 4), word(b, 260), word(b, 264))
            }
        };
        let r = self.run(b);
        // A file that is not there is an answer like others; a write that fails loses something.
        let failed = r.is_err() && (c > 11 || c % 4 == 1);
        self.0.note(format!("{}{what} -> {}", if failed { FAILED } else { "" }, outcome(r)));
        put(b, 4, r.err().unwrap_or(0) as u32);
        put(b, 8, r.unwrap_or(0));
    }
}

pub struct Opened {
    folder: Folder,
    open: HashMap<u32, File>,
    next: u32,
    last: Errno,
}

impl Opened {
    pub fn new(root: &Path, log: Log) -> Self {
        Self { folder: Folder { root: root.into(), log }, open: HashMap::new(), next: 3, last: 0 }
    }

    fn file(&mut self, b: &[u8]) -> Result<&mut File, Errno> {
        self.open.get_mut(&word(b, 4)).ok_or(libc::EBADF)
    }

    fn open_at(&mut self, b: &[u8], at: usize, flags: u32) -> Result<u32, Errno> {
        let p = self.folder.place("files", b, at)?;
        let has = |f: i32| flags & f as u32 != 0;
        let write = flags & 3 != 0;
        if self.open.len() >= 64 {
            return Err(libc::EMFILE);
        }
        if has(libc::O_CREAT) {
            self.folder.parents(&p).map_err(|e| errno(&e))?;
        }
        let f = OpenOptions::new()
            .read(flags & 3 != 1)
            .write(write)
            .append(write && has(libc::O_APPEND))
            .create(write && has(libc::O_CREAT) && !has(libc::O_EXCL))
            .create_new(write && has(libc::O_CREAT) && has(libc::O_EXCL))
            .truncate(write && has(libc::O_TRUNC) && !has(libc::O_APPEND))
            .mode(0o600)
            .open(&p)
            .map_err(|e| errno(&e))?;
        let n = self.next;
        self.next = self.next.checked_add(1).filter(|n| *n < i32::MAX as u32).unwrap_or(3);
        self.open.insert(n, f);
        Ok(n)
    }

    /// The result and where it goes in the answer.
    fn run(&mut self, b: &mut [u8]) -> (usize, Result<u32, Errno>) {
        let e = |e: std::io::Error| errno(&e);
        let named = |me: &Self, b: &[u8], work: &dyn Fn(&Path) -> std::io::Result<()>| {
            let p = me.folder.place("files", b, 4)?;
            work(&p).map(|()| 0).map_err(e)
        };
        let r = match word(b, 0) {
            0x202 => self.open_at(b, 4, word(b, 260)),
            0x203 => self.open_at(b, 8, word(b, 264)),
            0x206 => self.open_at(b, 4, (libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC) as u32),
            0x207 => {
                let mut data = vec![0; (word(b, 8) as usize).min(OPENED_DATA)];
                let r = self.file(b).and_then(|f| f.read(&mut data).map_err(e));
                if let Ok(n) = r {
                    b[4..4 + n].copy_from_slice(&data[..n]);
                }
                return (4 + OPENED_DATA, r.map(|n| n as u32));
            }
            0x208 => {
                let n = (word(b, 8 + OPENED_DATA) as usize).min(OPENED_DATA);
                self.file(b).and_then(|f| f.write_all(&b[8..8 + n]).map_err(e)).map(|()| n as u32)
            }
            0x209 => self.open.remove(&word(b, 4)).map(|_| 0).ok_or(libc::EBADF),
            0x20a => {
                let offset = i64::from(word(b, 8) as i32);
                let to = match word(b, 12) {
                    0 => u64::try_from(offset).map(SeekFrom::Start).map_err(|_| libc::EINVAL),
                    1 => Ok(SeekFrom::Current(offset)),
                    2 => Ok(SeekFrom::End(offset)),
                    _ => Err(libc::EINVAL),
                };
                to.and_then(|to| self.file(b)?.seek(to).map_err(e)).and_then(|n| u32::try_from(n).map_err(|_| libc::EOVERFLOW))
            }
            0x20c | 0x213 => named(self, b, &|p| std::fs::remove_file(p)),
            0x20d => named(self, b, &|p| std::fs::remove_dir(p)),
            0x20e | 0x20f => {
                let m = if word(b, 0) == 0x20e {
                    self.file(b).and_then(|f| f.metadata().map_err(e))
                } else {
                    self.folder.place("files", b, 4).and_then(|p| std::fs::symlink_metadata(p).map_err(e))
                };
                let r = m.map(|m| {
                    let s = &mut b[4..100];
                    s.fill(0);
                    put(s, 12, m.ino() as u32);
                    put(s, 16, m.mode());
                    put(s, 20, m.nlink() as u32);
                    s[44..52].copy_from_slice(&m.size().to_le_bytes());
                    put(s, 52, 4096);
                    s[56..64].copy_from_slice(&m.blocks().to_le_bytes());
                    s[88..96].copy_from_slice(&m.ino().to_le_bytes());
                    0
                });
                return (100, r);
            }
            0x210 => named(self, b, &|p| std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)),
            0x211 => named(self, b, &|p| std::fs::read_dir(p).map(|_| ())),
            0x216 => self.file(b).and_then(|f| f.sync_all().map_err(e)).map(|()| 0),
            0x217 => self.folder.place("files", b, 4).and_then(|p| {
                let to = self.folder.place("files", b, 260)?;
                std::fs::rename(&p, &to).map(|()| 0).map_err(e)
            }),
            0x21c => Ok(self.last as u32),
            0x21d => Ok(0),
            _ => Err(libc::ENOSYS),
        };
        (4, r)
    }
}

impl Listen for Opened {
    fn answer(&mut self, b: &mut [u8]) {
        let c = word(b, 0);
        let what = match c {
            0x202 => format!("open {} flags {:#x}", shown(b, 4), word(b, 260)),
            0x203 => format!("openat {} flags {:#x}", shown(b, 8), word(b, 264)),
            0x206 => format!("creat {} mode {:#o}", shown(b, 4), word(b, 260)),
            0x207 => format!("read file {} count {}", word(b, 4), word(b, 8)),
            0x208 => format!("write file {} count {}", word(b, 4), word(b, 8 + OPENED_DATA)),
            0x209 => format!("close file {}", word(b, 4)),
            0x20a => format!("lseek file {} to {} from {}", word(b, 4), word(b, 8) as i32, word(b, 12)),
            0x20c | 0x213 => format!("remove {}", shown(b, 4)),
            0x20d => format!("rmdir {}", shown(b, 4)),
            0x20e => format!("fstat file {}", word(b, 4)),
            0x20f => format!("lstat {}", shown(b, 4)),
            0x210 => format!("mkdir {}", shown(b, 4)),
            0x211 => format!("testdir {}", shown(b, 4)),
            0x216 => format!("sync file {}", word(b, 4)),
            0x217 => format!("rename {} to {}", shown(b, 4), shown(b, 260)),
            0x21c => "errno".into(),
            0x21d => "end".into(),
            _ => "not known".into(),
        };
        let (at, r) = self.run(b);
        let failed = r.is_err() && matches!(c, 0x206 | 0x208 | 0x216);
        self.folder.note(format!("{}{c:#x} {what} -> {}", if failed { FAILED } else { "" }, outcome(r)));
        if let Err(e) = r {
            self.last = e;
        }
        put(b, at, r.unwrap_or(MINUS));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn named(size: usize, command: u32, names: &[&str]) -> Vec<u8> {
        let mut b = vec![0; size];
        put(&mut b, 0, command);
        for (n, name) in names.iter().enumerate() {
            b[4 + n * NAME..][..name.len()].copy_from_slice(name.as_bytes());
        }
        b
    }

    fn write(l: &mut Whole, name: &str, data: &[u8]) -> (u32, u32) {
        let mut b = named(WHOLE_BLOCK, 5, &[name]);
        put(&mut b, 264, data.len() as u32);
        put(&mut b, 268, 1);
        b[272..272 + data.len()].copy_from_slice(data);
        l.answer(&mut b);
        (word(&b, 4), word(&b, 8))
    }

    fn read(l: &mut Whole, name: &str) -> Result<Vec<u8>, u32> {
        let mut b = named(WHOLE_BLOCK, 4, &[name]);
        put(&mut b, 264, 100);
        l.answer(&mut b);
        if word(&b, 4) == 0 { Ok(b[12..12 + word(&b, 8) as usize].to_vec()) } else { Err(word(&b, 4)) }
    }

    #[test]
    fn whole_files() {
        let d = tempfile::tempdir().unwrap();
        let log = Log::default();
        let mut l = Whole::new(d.path(), log.clone());
        assert_eq!(read(&mut l, "/a/b"), Err(libc::ENOENT as u32));
        assert_eq!(write(&mut l, "/a/b", b"one"), (0, 3));
        assert_eq!(write(&mut l, "a/b", b"two!"), (0, 4));
        assert_eq!(read(&mut l, "/a/b").unwrap(), b"two!");
        assert_eq!(read(&mut l, "/a/b.bak").unwrap(), b"one");
        let mode = |p: &str| std::fs::metadata(d.path().join(p)).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode("data/a"), mode("data/a/b")), (0o700, 0o600));
        let mut b = named(WHOLE_BLOCK, 7, &["/a/b", "/c"]);
        l.answer(&mut b);
        assert_eq!((word(&b, 4), read(&mut l, "/c").unwrap()), (0, b"two!".to_vec()));
        let mut b = named(WHOLE_BLOCK, 6, &["/c"]);
        l.answer(&mut b);
        assert_eq!((word(&b, 4), read(&mut l, "/c")), (0, Err(libc::ENOENT as u32)));
        let mut b = named(WHOLE_BLOCK, 12, &[]);
        l.answer(&mut b);
        assert_eq!([word(&b, 4), word(&b, 8)], [2, 0]);
        assert!(log.lock().unwrap().contains(&"whole 5 write /a/b at 0 count 3 backup 1 -> 3".to_string()));
    }

    #[test]
    fn nothing_outside_the_folder() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("secret"), "x").unwrap();
        let mut l = Whole::new(&d.path().join("in"), Log::default());
        for name in ["../../secret", "/a/../../../secret", "", "/", "/a/.."] {
            assert!(read(&mut l, name).is_err(), "{name}");
            assert_ne!(write(&mut l, name, b"y").0, 0, "{name}");
        }
        let full = "n".repeat(NAME);
        assert_ne!(write(&mut l, &full, b"y").0, 0);
        let mut b = named(WHOLE_BLOCK, 5, &["/big"]);
        put(&mut b, 264, u32::MAX);
        l.answer(&mut b);
        assert_eq!((word(&b, 4), word(&b, 8)), (0, WHOLE_DATA as u32));
        assert_eq!(std::fs::read(d.path().join("secret")).unwrap(), b"x");
    }

    #[test]
    fn calibration_is_one_by_every_way() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("persist/goodix")).unwrap();
        std::fs::write(d.path().join("persist/goodix/c.so"), "abc").unwrap();
        let mut l = Whole::new(d.path(), Log::default());
        assert_eq!(read(&mut l, "/mnt/vendor/persist/goodix/c.so").unwrap(), b"abc");
        let mut b = named(WHOLE_BLOCK, 8, &["/../goodix/c.so"]);
        put(&mut b, 264, 100);
        l.answer(&mut b);
        assert_ne!(word(&b, 4), 0);
        std::fs::create_dir_all(d.path().join("persist/data")).unwrap();
        std::fs::write(d.path().join("persist/data/d.so"), "abc").unwrap();
        let mut b = named(WHOLE_BLOCK, 8, &["/d.so"]);
        put(&mut b, 264, 100);
        l.answer(&mut b);
        assert_eq!((word(&b, 4), word(&b, 8)), (0, 3));
        let mut l = Opened::new(d.path(), Log::default());
        let mut b = named(OPENED_BLOCK, 0x202, &["/mnt/vendor/persist/goodix/c.so"]);
        l.answer(&mut b);
        assert_eq!(word(&b, 4), 3);
        let mut b = named(OPENED_BLOCK, 0x202, &["/mnt/vendor/persist/../../x"]);
        put(&mut b, 260, (libc::O_RDWR | libc::O_CREAT) as u32);
        l.answer(&mut b);
        assert_eq!(word(&b, 4), MINUS);
    }

    /// As `fts_open` and `fts_write` of the application of the reader: looked for with one
    /// listener, removed, written in parts and read with the other.
    #[test]
    fn a_file_is_one_for_both_listeners() {
        const PRINT: &str = "/data/vendor_de/0/fpdata/finger_2_0.so";
        let d = tempfile::tempdir().unwrap();
        let log = Log::default();
        let (mut whole, mut opened) = (Whole::new(d.path(), log.clone()), Opened::new(d.path(), log.clone()));
        let mut there = || {
            let mut b = named(OPENED_BLOCK, 0x202, &[PRINT]);
            opened.answer(&mut b);
            word(&b, 4) != MINUS
        };
        assert!(!there());
        let data: Vec<u8> = (0..1_300_000u32).map(|n| (n % 251) as u8).collect();
        let mut done = 0;
        let mut parts = 0;
        while done < data.len() {
            let n = (data.len() - done).min(WHOLE_BLOCK - 0x110);
            let mut b = named(WHOLE_BLOCK, 1, &[PRINT]);
            put(&mut b, 260, done as u32);
            put(&mut b, 264, n as u32);
            b[272..272 + n].copy_from_slice(&data[done..done + n]);
            whole.answer(&mut b);
            assert_eq!(word(&b, 4), 0);
            done += word(&b, 8) as usize;
            parts += 1;
        }
        assert_eq!((done, parts), (data.len(), 3));
        assert!(there());
        assert!(std::fs::read(d.path().join("files").join(&PRINT[1..])).unwrap() == data);
        let mut b = named(WHOLE_BLOCK, 0, &[PRINT]);
        put(&mut b, 264, 4);
        whole.answer(&mut b);
        assert_eq!((word(&b, 4), word(&b, 8), &b[12..16]), (0, 4, &data[..4]));
        let mut b = named(WHOLE_BLOCK, 2, &[PRINT]);
        whole.answer(&mut b);
        assert_eq!(word(&b, 4), 0);
        assert!(!there());
        let mut b = named(WHOLE_BLOCK, 13, &[PRINT]);
        whole.answer(&mut b);
        assert_eq!(word(&b, 4), MINUS);
        let l = log.lock().unwrap();
        assert!(l[0].starts_with(&format!("0x202 open {PRINT} flags 0x0 -> error 2,")), "{}", l[0]);
        assert_eq!(l.iter().filter(|l| l.starts_with(FAILED)).count(), 1);
    }

    #[test]
    fn opened_files() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Opened::new(d.path(), Log::default());
        let open = |l: &mut Opened, flags: i32| {
            let mut b = named(OPENED_BLOCK, 0x202, &["/persist/data/x"]);
            put(&mut b, 260, flags as u32);
            l.answer(&mut b);
            word(&b, 4)
        };
        assert_eq!(open(&mut l, libc::O_RDONLY), MINUS);
        let mut b = named(OPENED_BLOCK, 0x21c, &[]);
        l.answer(&mut b);
        assert_eq!(word(&b, 4), libc::ENOENT as u32);
        let fd = open(&mut l, libc::O_RDWR | libc::O_CREAT);
        assert_eq!(fd, 3);
        let mut b = named(OPENED_BLOCK, 0x208, &[]);
        put(&mut b, 4, fd);
        b[8..12].copy_from_slice(b"data");
        put(&mut b, 20_008, 4);
        l.answer(&mut b);
        assert_eq!(word(&b, 4), 4);
        let mut b = named(OPENED_BLOCK, 0x20a, &[]);
        put(&mut b, 4, fd);
        put(&mut b, 8, 1);
        l.answer(&mut b);
        assert_eq!(word(&b, 4), 1);
        let mut b = named(OPENED_BLOCK, 0x207, &[]);
        put(&mut b, 4, fd);
        put(&mut b, 8, 100);
        l.answer(&mut b);
        assert_eq!((word(&b, 20_004), &b[4..7]), (3, &b"ata"[..]));
        let mut b = named(OPENED_BLOCK, 0x20e, &[]);
        put(&mut b, 4, fd);
        l.answer(&mut b);
        assert_eq!((word(&b, 100), word(&b, 4 + 44)), (0, 4));
        for left in [0, MINUS] {
            let mut b = named(OPENED_BLOCK, 0x209, &[]);
            put(&mut b, 4, fd);
            l.answer(&mut b);
            assert_eq!(word(&b, 4), left);
        }
        assert!(d.path().join("persist/data/x").exists());
        let mut b = named(OPENED_BLOCK, 0x999, &[]);
        l.answer(&mut b);
        assert_eq!(word(&b, 4), MINUS);
    }
}
