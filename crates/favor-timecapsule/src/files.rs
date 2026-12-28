//! Copying one file with its hash, holes kept as holes.

use crate::{Error, Progress};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::Ordering;

const BLOCK: usize = 128 * 1024;

/// What tells that a file is still the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub modified: i64,
    pub touched: i64,
    pub inode: u64,
}

impl Stamp {
    pub fn of(m: &std::fs::Metadata) -> Self {
        let ns = |s: i64, n: i64| s.saturating_mul(1_000_000_000).saturating_add(n);
        Self { size: m.size(), modified: ns(m.mtime(), m.mtime_nsec()), touched: ns(m.ctime(), m.ctime_nsec()), inode: m.ino() }
    }
}

/// Opens a plain file for reading; a pipe or a device in its place does not hang the program, a
/// link is not followed.
pub fn open_plain(p: &Path) -> std::io::Result<(File, std::fs::Metadata)> {
    let f = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p)?;
    let m = f.metadata()?;
    if m.is_file() {
        Ok((f, m))
    } else {
        Err(ErrorKind::InvalidInput.into())
    }
}

/// Copies all of `from` into the empty file `to`; returns the hash and the length.
pub fn copy(from: &mut File, to: &mut File, progress: &Progress) -> Result<(String, u64), Error> {
    let mut buf = vec![0u8; BLOCK];
    let (mut hash, mut len, mut hole) = (blake3::Hasher::new(), 0u64, false);
    loop {
        progress.check()?;
        let mut n = 0;
        while n < BLOCK {
            match from.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        hole = n == BLOCK && buf.iter().all(|b| *b == 0);
        if hole {
            to.seek(SeekFrom::Current(n as i64))?;
        } else {
            to.write_all(&buf[..n])?;
        }
        len += n as u64;
        progress.bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    if hole {
        to.set_len(len)?;
    }
    Ok((hash.finalize().to_hex().to_string(), len))
}

pub fn hash(p: &Path, progress: &Progress) -> Result<String, Error> {
    let (mut f, _) = open_plain(p)?;
    let (mut h, mut buf) = (blake3::Hasher::new(), vec![0u8; BLOCK]);
    loop {
        progress.check()?;
        match f.read(&mut buf) {
            Ok(0) => return Ok(h.finalize().to_hex().to_string()),
            Ok(n) => drop(h.update(&buf[..n])),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}
