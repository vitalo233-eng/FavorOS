//! A zip of files from different folders. `zip` takes names from one folder only, and two files
//! with one name would replace each other there.

use favor_fileops::fsops::{self, Kind};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// From here sizes and places are written in the long form (ZIP64).
const LONG: u64 = 0xF000_0000;

struct Entry {
    name: Vec<u8>,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    packed: u64,
    size: u64,
    mode: u32,
    at: u64,
}

/// `moved(bytes)` is told what was read and says whether to go on. Returns the number of entries
/// and what could not be read.
pub fn zip(sources: &[PathBuf], out: File, moved: &mut dyn FnMut(u64) -> bool) -> io::Result<(usize, Vec<String>)> {
    let mut z = Zip { out: BufWriter::with_capacity(1 << 17, out), at: 0, entries: vec![], problems: vec![], moved };
    let mut taken = HashSet::new();
    for s in sources {
        let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        z.add(s, &free_name(&mut taken, &name), true)?;
    }
    z.end()
}

/// `name`, or `name (2)` when a file from another folder is called the same.
fn free_name(taken: &mut HashSet<String>, name: &str) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    // Windows does not tell large letters from small ones.
    let mut free = name.to_string();
    for n in 2.. {
        if taken.insert(free.to_lowercase()) {
            break;
        }
        free = format!("{stem} ({n}){ext}");
    }
    free
}

struct Zip<'a> {
    out: BufWriter<File>,
    at: u64,
    entries: Vec<Entry>,
    problems: Vec<String>,
    moved: &'a mut dyn FnMut(u64) -> bool,
}

impl Zip<'_> {
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.at += b.len() as u64;
        self.out.write_all(b)
    }

    fn problem(&mut self, name: &str, e: io::Error) {
        self.problems.push(format!("{name}: {e}"));
    }

    /// `chosen`: put on the list by the person; a link there means what it leads to.
    fn add(&mut self, path: &Path, name: &str, chosen: bool) -> io::Result<()> {
        if !(self.moved)(0) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let meta = match if chosen { std::fs::metadata(path) } else { std::fs::symlink_metadata(path) } {
            Ok(m) => m,
            Err(e) => {
                self.problem(name, e);
                return Ok(());
            }
        };
        let (date, time) = dos_time(meta.mtime());
        let mut e = Entry { name: name.as_bytes().to_vec(), method: 0, time, date, crc: 0, packed: 0, size: 0, mode: meta.permissions().mode(), at: self.at };
        if meta.is_dir() {
            e.name.push(b'/');
            self.head(&e, false)?;
            self.entries.push(e);
            let mut inside: Vec<_> = match std::fs::read_dir(path) {
                Ok(d) => d.flatten().map(|d| d.path()).collect(),
                Err(e) => {
                    self.problem(name, e);
                    return Ok(());
                }
            };
            inside.sort();
            for p in inside {
                let n = format!("{name}/{}", p.file_name().unwrap_or_default().to_string_lossy());
                self.add(&p, &n, false)?;
            }
        } else if meta.is_symlink() {
            let to = std::fs::read_link(path)?;
            let to = to.as_os_str().as_bytes();
            let mut crc = flate2::Crc::new();
            crc.update(to);
            (e.crc, e.size, e.packed) = (crc.sum(), to.len() as u64, to.len() as u64);
            self.head(&e, false)?;
            self.put(to)?;
            self.entries.push(e);
        } else if meta.is_file() {
            match File::open(path) {
                Ok(f) => self.file(f, e, meta.len(), fsops::kind_of(path, false))?,
                Err(e) => self.problem(name, e),
            }
        } else {
            // A pipe or a device would never end.
            self.problem(name, io::Error::other(favor_config::tr!("это не обычный файл", "not an ordinary file", "це не звичайний файл")));
        }
        Ok(())
    }

    fn file(&mut self, f: File, mut e: Entry, len: u64, kind: Kind) -> io::Result<()> {
        let long = len >= LONG;
        // Pictures, films and archives are packed already.
        e.method = if matches!(kind, Kind::Image | Kind::Video | Kind::Audio | Kind::Archive) { 0 } else { 8 };
        self.head(&e, long)?;
        let mut from = Counting { f: f.take(len), crc: flate2::Crc::new(), moved: self.moved };
        let copied = if e.method == 0 {
            io::copy(&mut from, &mut self.out)
        } else {
            let mut d = flate2::write::DeflateEncoder::new(&mut self.out, flate2::Compression::default());
            io::copy(&mut from, &mut d).and_then(|_| d.try_finish()).map(|()| d.total_out())
        };
        let (crc, size) = (from.crc.sum(), from.f.limit());
        // An archive with half a file in it is worse than none.
        e.packed = copied?;
        (e.crc, e.size) = (crc, len - size);
        self.at += e.packed;
        // The sizes are known only now.
        self.out.seek(SeekFrom::Start(e.at + 14))?;
        self.out.write_all(&e.crc.to_le_bytes())?;
        if long {
            self.out.seek(SeekFrom::Start(e.at + 30 + e.name.len() as u64 + 4))?;
            self.out.write_all(&e.size.to_le_bytes())?;
            self.out.write_all(&e.packed.to_le_bytes())?;
        } else {
            self.out.write_all(&(e.packed as u32).to_le_bytes())?;
            self.out.write_all(&(e.size as u32).to_le_bytes())?;
        }
        self.out.seek(SeekFrom::Start(self.at))?;
        self.entries.push(e);
        Ok(())
    }

    fn head(&mut self, e: &Entry, long: bool) -> io::Result<()> {
        let mut h = Vec::with_capacity(64 + e.name.len());
        h.extend(0x0403_4b50u32.to_le_bytes());
        put16(&mut h, &[if long { 45 } else { 20 }, 0x0800, e.method, e.time, e.date]);
        h.extend(e.crc.to_le_bytes());
        let size = |v: u64| if long { u32::MAX } else { v as u32 };
        h.extend(size(e.packed).to_le_bytes());
        h.extend(size(e.size).to_le_bytes());
        put16(&mut h, &[name_len(&e.name)?, if long { 20 } else { 0 }]);
        h.extend(&e.name);
        if long {
            put16(&mut h, &[1, 16]);
            h.extend([0; 16]);
        }
        self.put(&h)
    }

    fn end(mut self) -> io::Result<(usize, Vec<String>)> {
        let list = std::mem::take(&mut self.entries);
        let begin = self.at;
        for e in &list {
            let long = e.size >= LONG || e.packed >= LONG || e.at >= LONG;
            let part = |v: u64| if long { u32::MAX } else { v as u32 };
            let mut c = Vec::with_capacity(80 + e.name.len());
            c.extend(0x0201_4b50u32.to_le_bytes());
            // Made on Unix: the rights and links are kept.
            put16(&mut c, &[(3 << 8) | 45, if long { 45 } else { 20 }, 0x0800, e.method, e.time, e.date]);
            c.extend(e.crc.to_le_bytes());
            c.extend(part(e.packed).to_le_bytes());
            c.extend(part(e.size).to_le_bytes());
            put16(&mut c, &[name_len(&e.name)?, if long { 28 } else { 0 }, 0, 0, 0]);
            c.extend((e.mode << 16 | u32::from(e.name.ends_with(b"/")) << 4).to_le_bytes());
            c.extend(part(e.at).to_le_bytes());
            c.extend(&e.name);
            if long {
                put16(&mut c, &[1, 24]);
                [e.size, e.packed, e.at].iter().for_each(|v| c.extend(v.to_le_bytes()));
            }
            self.put(&c)?;
        }
        let (size, n) = (self.at - begin, list.len() as u64);
        let mut t = Vec::new();
        if begin >= LONG || n >= 0xFFFF {
            let here = self.at;
            t.extend(0x0606_4b50u32.to_le_bytes());
            t.extend(44u64.to_le_bytes());
            put16(&mut t, &[45, 45]);
            t.extend([0; 8]);
            [n, n, size, begin].iter().for_each(|v| t.extend(v.to_le_bytes()));
            t.extend(0x0706_4b50u32.to_le_bytes());
            t.extend(0u32.to_le_bytes());
            t.extend(here.to_le_bytes());
            t.extend(1u32.to_le_bytes());
        }
        t.extend(0x0605_4b50u32.to_le_bytes());
        let n16 = n.min(0xFFFF) as u16;
        put16(&mut t, &[0, 0, n16, n16]);
        t.extend((size.min(u64::from(u32::MAX)) as u32).to_le_bytes());
        t.extend((if begin >= LONG { u32::MAX } else { begin as u32 }).to_le_bytes());
        put16(&mut t, &[0]);
        self.put(&t)?;
        self.out.flush()?;
        self.out.get_ref().sync_all()?;
        Ok((list.len(), self.problems))
    }
}

fn put16(to: &mut Vec<u8>, v: &[u16]) {
    v.iter().for_each(|v| to.extend(v.to_le_bytes()));
}

fn name_len(n: &[u8]) -> io::Result<u16> {
    u16::try_from(n.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidFilename))
}

struct Counting<'a> {
    f: io::Take<File>,
    crc: flate2::Crc,
    moved: &'a mut dyn FnMut(u64) -> bool,
}

impl Read for Counting<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.f.read(b)?;
        self.crc.update(&b[..n]);
        // Not `Interrupted`: copying would try again for ever.
        if (self.moved)(n as u64) { Ok(n) } else { Err(io::Error::other("cancelled")) }
    }
}

/// Local time, as zip has it: (date, time).
fn dos_time(unix: i64) -> (u16, u16) {
    // SAFETY: tm is plain data and both pointers are valid.
    let t = unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&unix, &mut t);
        t
    };
    if !(80..=207).contains(&t.tm_year) {
        return (0x21, 0);
    }
    ((((t.tm_year - 80) << 9) | ((t.tm_mon + 1) << 5) | t.tm_mday) as u16, ((t.tm_hour << 11) | (t.tm_min << 5) | (t.tm_sec / 2)) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_meet_get_numbers() {
        let mut t = HashSet::new();
        let mut n = |s| free_name(&mut t, s);
        assert_eq!([n("a.txt"), n("A.txt"), n("a.txt"), n(".x"), n(".x"), n("b")], ["a.txt", "A (2).txt", "a (3).txt", ".x", ".x (2)", "b"]);
    }

    /// Checked by another program when the computer has one.
    #[test]
    fn unzip_reads_what_was_packed() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::create_dir_all(a.join("папка/пусто")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("one.txt"), "первый ".repeat(5000)).unwrap();
        std::fs::write(b.join("one.txt"), "second").unwrap();
        std::fs::write(a.join("папка/-T x.jpg"), [7u8; 3000]).unwrap();
        std::os::unix::fs::symlink("/etc", a.join("папка/link")).unwrap();
        let out = d.path().join("out.zip");
        let mut read = 0;
        let sources = [a.join("one.txt"), b.join("one.txt"), a.join("папка"), d.path().join("gone")];
        let (n, problems) = zip(&sources, File::create(&out).unwrap(), &mut |b| {
            read += b;
            true
        })
        .unwrap();
        assert_eq!((n, problems.len()), (6, 1), "{problems:?}");
        assert_eq!(read, 13 * 5000 + 6 + 3000);
        assert!(std::fs::metadata(&out).unwrap().len() < 6000);
        let to = d.path().join("to");
        let Ok(o) = std::process::Command::new("unzip").arg("-q").arg(&out).arg("-d").arg(&to).output() else { return };
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(std::fs::read(to.join("one.txt")).unwrap(), std::fs::read(a.join("one.txt")).unwrap());
        assert_eq!(std::fs::read(to.join("one (2).txt")).unwrap(), b"second");
        assert_eq!(std::fs::read(to.join("папка/-T x.jpg")).unwrap(), [7u8; 3000]);
        assert!(to.join("папка/пусто").is_dir() && to.join("папка/link").is_symlink());
    }

    #[test]
    fn stops_when_told() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a"), vec![1; 1 << 20]).unwrap();
        assert!(zip(&[d.path().join("a")], File::create(d.path().join("z")).unwrap(), &mut |n| n == 0).is_err());
    }
}
