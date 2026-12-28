//! Remote storage (QMI service 14): the modem keeps its settings and calibration in partitions of
//! the disk that only it understands, and asks this processor to read and write them through a
//! shared piece of memory. Here the partitions are read once and never written: what the modem
//! changes lives in memory until the next start, and the phone's own system finds them untouched.

use crate::qrtr::Socket;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Error, Read, Result};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

const SERVICE: u32 = 14;
const SECTOR: usize = 512;
const OPEN: u16 = 1;
const CLOSE: u16 = 2;
const IOVEC: u16 = 3;
const ALLOC: u16 = 4;
const DEV_ERROR: u16 = 5;
/// The largest of these partitions is a few megabytes.
const PARTITION_MAX: u64 = 64 << 20;

/// QMI errors.
const MALFORMED: u16 = 1;
const INTERNAL: u16 = 3;

/// The names the modem uses, and the partitions.
const FILES: [(&str, &str); 4] =
    [("/boot/modem_fs1", "modemst1"), ("/boot/modem_fs2", "modemst2"), ("/boot/modem_fsc", "fsc"), ("/boot/modem_fsg", "fsg")];

/// The memory both processors see.
pub trait Window {
    fn address(&self) -> u64;
    fn size(&self) -> u64;
    fn read(&self, buf: &mut [u8], at: u64) -> Result<()>;
    fn write(&self, buf: &[u8], at: u64) -> Result<()>;
}

struct Shared {
    file: File,
    address: u64,
    size: u64,
}

impl Shared {
    fn open() -> Result<Shared> {
        let get = |f: &str| {
            let t = std::fs::read_to_string(format!("/sys/class/rmtfs/qcom_rmtfs_mem1/{f}"))?;
            u64::from_str_radix(t.trim().trim_start_matches("0x"), 16).map_err(Error::other)
        };
        let file = File::options().read(true).write(true).open("/dev/qcom_rmtfs_mem1")?;
        Ok(Shared { file, address: get("phys_addr")?, size: get("size")? })
    }
}

impl Window for Shared {
    fn address(&self) -> u64 {
        self.address
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&self, buf: &mut [u8], at: u64) -> Result<()> {
        self.file.read_exact_at(buf, at)
    }
    fn write(&self, buf: &[u8], at: u64) -> Result<()> {
        self.file.write_all_at(buf, at)
    }
}

/// The fields of a QMI message by their numbers.
pub fn fields(m: &[u8]) -> HashMap<u8, &[u8]> {
    let mut out = HashMap::new();
    let mut rest = m.get(7..).unwrap_or_default();
    while rest.len() >= 3 {
        let n = usize::from(u16::from_le_bytes([rest[1], rest[2]]));
        let Some(v) = rest.get(3..3 + n) else { break };
        out.insert(rest[0], v);
        rest = &rest[3 + n..];
    }
    out
}

fn u32_of(v: Option<&&[u8]>) -> Option<u32> {
    v.and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)))
}

fn answer(txn: u16, id: u16, error: Option<u16>, extra: &[(u8, &[u8])]) -> Vec<u8> {
    let mut body = vec![2, 4, 0];
    body.extend_from_slice(&u16::from(error.is_some()).to_le_bytes());
    body.extend_from_slice(&error.unwrap_or(0).to_le_bytes());
    for (t, v) in extra {
        body.push(*t);
        body.extend_from_slice(&(v.len() as u16).to_le_bytes());
        body.extend_from_slice(v);
    }
    let mut m = vec![2];
    m.extend_from_slice(&txn.to_le_bytes());
    m.extend_from_slice(&id.to_le_bytes());
    m.extend_from_slice(&(body.len() as u16).to_le_bytes());
    m.extend(body);
    m
}

pub struct Storage<W> {
    window: W,
    /// What was read of each partition, with the modem's changes.
    files: Vec<(&'static str, Vec<u8>)>,
}

impl<W: Window> Storage<W> {
    fn io(&mut self, f: &HashMap<u8, &[u8]>) -> std::result::Result<(), u16> {
        let caller = u32_of(f.get(&1)).ok_or(MALFORMED)? as usize;
        let write = *f.get(&2).and_then(|b| b.first()).ok_or(MALFORMED)? != 0;
        let (&count, list) = f.get(&3).and_then(|b| b.split_first()).ok_or(MALFORMED)?;
        let list = list.get(..usize::from(count) * 12).ok_or(MALFORMED)?;
        let (base, size) = (self.window.address(), self.window.size());
        let data = &mut self.files.get_mut(caller).ok_or(INTERNAL)?.1;
        for e in list.chunks_exact(12) {
            let w = |i: usize| u32::from_le_bytes([e[i], e[i + 1], e[i + 2], e[i + 3]]);
            let (at, phys, len) = (w(0) as usize * SECTOR, u64::from(w(4)), w(8) as usize * SECTOR);
            // Older firmware counts from the start of the window.
            let there = if phys >= base { phys - base } else { phys };
            if there + len as u64 > size {
                return Err(INTERNAL);
            }
            let part = data.get_mut(at..at + len).ok_or(INTERNAL)?;
            let done = if write { self.window.read(part, there) } else { self.window.write(part, there) };
            done.map_err(|_| INTERNAL)?;
        }
        Ok(())
    }

    fn handle(&mut self, m: &[u8]) -> Option<Vec<u8>> {
        let word = |at: usize| Some(u16::from_le_bytes([*m.get(at)?, *m.get(at + 1)?]));
        let (txn, id) = (word(1)?, word(3)?);
        if m[0] != 0 {
            return None;
        }
        let f = fields(m);
        Some(match id {
            OPEN => {
                let path = f.get(&1).map(|b| String::from_utf8_lossy(b).trim_end_matches('\0').to_string()).unwrap_or_default();
                match FILES.iter().position(|(n, _)| *n == path).filter(|&i| !self.files[i].1.is_empty()) {
                    Some(i) => answer(txn, id, None, &[(0x10, &(i as u32).to_le_bytes())]),
                    None => {
                        eprintln!("favor-modem: storage: no {path}");
                        answer(txn, id, Some(INTERNAL), &[])
                    }
                }
            }
            CLOSE => answer(txn, id, None, &[]),
            IOVEC => answer(txn, id, self.io(&f).err(), &[]),
            ALLOC => match u32_of(f.get(&2)) {
                Some(n) if u64::from(n) <= self.window.size() => answer(txn, id, None, &[(0x10, &self.window.address().to_le_bytes())]),
                Some(_) => answer(txn, id, Some(INTERNAL), &[]),
                None => answer(txn, id, Some(MALFORMED), &[]),
            },
            DEV_ERROR => answer(txn, id, None, &[(0x10, &[0])]),
            _ => answer(txn, id, Some(MALFORMED), &[]),
        })
    }
}

fn partition(name: &str) -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/block").ok()?.flatten().find_map(|e| {
        let t = std::fs::read_to_string(e.path().join("uevent")).ok()?;
        t.lines().any(|l| l.strip_prefix("PARTNAME=") == Some(name)).then(|| PathBuf::from("/dev").join(e.file_name()))
    })
}

fn read_partition(name: &str) -> Vec<u8> {
    let mut data = Vec::new();
    let read = partition(name).ok_or_else(|| Error::other("no such partition")).and_then(|p| File::open(p)?.take(PARTITION_MAX).read_to_end(&mut data));
    if let Err(e) = read {
        eprintln!("favor-modem: {name}: {e}");
        data.clear();
    }
    data
}

/// Announces the service and returns what runs it.
pub fn start() -> Result<impl FnOnce() -> Error + Send> {
    let mut storage = Storage { window: Shared::open()?, files: FILES.iter().map(|(_, p)| (*p, read_partition(p))).collect() };
    if storage.files.iter().all(|f| f.1.is_empty()) {
        return Err(Error::other("no partitions of a modem"));
    }
    let socket = Socket::serve(SERVICE, 1)?;
    Ok(move || {
        let mut buf = vec![0; 65536];
        loop {
            match socket.receive(&mut buf) {
                Err(e) => return e,
                Ok((_, from)) if from.is_control() => {}
                Ok((m, from)) => {
                    if let Some(a) = storage.handle(m) {
                        if let Err(e) = socket.send(&a, &from) {
                            eprintln!("favor-modem: storage: {e}");
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake(RefCell<Vec<u8>>);

    impl Window for Fake {
        fn address(&self) -> u64 {
            0xfe20_0000
        }
        fn size(&self) -> u64 {
            self.0.borrow().len() as u64
        }
        fn read(&self, buf: &mut [u8], at: u64) -> Result<()> {
            buf.copy_from_slice(&self.0.borrow()[at as usize..][..buf.len()]);
            Ok(())
        }
        fn write(&self, buf: &[u8], at: u64) -> Result<()> {
            self.0.borrow_mut()[at as usize..][..buf.len()].copy_from_slice(buf);
            Ok(())
        }
    }

    fn storage() -> Storage<Fake> {
        let mut first = vec![0; 8 * SECTOR];
        first[2 * SECTOR] = 7;
        Storage {
            window: Fake(RefCell::new(vec![0; 16 * SECTOR])),
            files: vec![("modemst1", first), ("modemst2", vec![]), ("fsc", vec![0; SECTOR]), ("fsg", vec![0; SECTOR])],
        }
    }

    fn ask(id: u16, parts: &[(u8, &[u8])]) -> Vec<u8> {
        let mut m = vec![0, 5, 0];
        m.extend_from_slice(&id.to_le_bytes());
        m.extend_from_slice(&[0, 0]);
        for (t, v) in parts {
            m.push(*t);
            m.extend_from_slice(&(v.len() as u16).to_le_bytes());
            m.extend_from_slice(v);
        }
        m
    }

    fn vector(write: u8, sector: u32, at: u32, count: u32) -> Vec<u8> {
        let mut v = vec![1];
        for n in [sector, at, count] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        ask(IOVEC, &[(1, &[0; 4]), (2, &[write]), (3, &v), (4, &[0])])
    }

    fn failed(a: &[u8]) -> bool {
        a[10] != 0
    }

    #[test]
    fn a_known_file_opens_and_others_do_not() {
        let mut s = storage();
        let a = s.handle(&ask(OPEN, &[(1, b"/boot/modem_fsc")])).unwrap();
        assert_eq!((a[0], a[1], a[3]), (2, 5, 1));
        assert_eq!(u32_of(fields(&a).get(&0x10)), Some(2));
        assert!(failed(&s.handle(&ask(OPEN, &[(1, b"/boot/other")])).unwrap()));
        // Present, but it could not be read.
        assert!(failed(&s.handle(&ask(OPEN, &[(1, b"/boot/modem_fs2")])).unwrap()));
    }

    #[test]
    fn sectors_go_both_ways() {
        let mut s = storage();
        assert!(!failed(&s.handle(&vector(0, 2, 0xfe20_0000 + 512, 1)).unwrap()));
        assert_eq!(s.window.0.borrow()[SECTOR], 7);
        s.window.0.borrow_mut()[0] = 9;
        assert!(!failed(&s.handle(&vector(1, 5, 0, 1)).unwrap()));
        assert_eq!(s.files[0].1[5 * SECTOR], 9);
    }

    #[test]
    fn nothing_outside_is_touched() {
        let mut s = storage();
        assert!(failed(&s.handle(&vector(0, 8, 0, 1)).unwrap()));
        assert!(failed(&s.handle(&vector(0, 0, 0xfe20_0000 + 15 * 512, 2)).unwrap()));
        assert!(failed(&s.handle(&vector(1, u32::MAX, 0, u32::MAX)).unwrap()));
        assert!(failed(&s.handle(&ask(IOVEC, &[(1, &[0; 4])])).unwrap()));
        assert_eq!(s.handle(&[0, 1]), None);
    }
}
