//! What is signed inside a file: a PE image without its checksum and signature, the streams of
//! an installer database (`.msi`).

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

use crate::Hashes;

pub(crate) struct Pe {
    /// Not part of the signed digest: checksum, entry of the signature, signature.
    pub skip: [(u64, u64); 3],
    pub signature: Vec<u8>,
}

pub(crate) enum Container {
    Pe(Pe),
    Msi(Msi),
    /// Neither, or without a signature.
    Plain,
    /// Says that it is signed, but the place is not there.
    Damaged,
}

fn bytes(f: &File, at: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut v = vec![0; len];
    f.read_exact_at(&mut v, at)?;
    Ok(v)
}

fn u16_at(d: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

/// A signature is some kilobytes; with pictures of the publisher some hundred.
const SIGNATURE_MAX: u64 = 64 << 20;

pub(crate) fn open(f: &File, size: u64) -> io::Result<Container> {
    let head = bytes(f, 0, size.min(4096) as usize)?;
    if head.starts_with(b"MZ") {
        return pe(f, size, &head);
    }
    if head.starts_with(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]) {
        return Ok(match Msi::open(f, &head, size) {
            Some(m) if m.signature.is_empty() => Container::Plain,
            Some(m) => Container::Msi(m),
            None => Container::Damaged,
        });
    }
    Ok(Container::Plain)
}

fn pe(f: &File, size: u64, head: &[u8]) -> io::Result<Container> {
    let Some(at) = u32_at(head, 60).map(u64::from).filter(|a| a + 24 + 240 <= size) else { return Ok(Container::Plain) };
    let h = bytes(f, at, 24 + 240)?;
    // PE32 and PE32+ differ in the place of the table of directories.
    let table = match u16_at(&h, 24) {
        Some(0x10b) => 24 + 96,
        Some(0x20b) => 24 + 112,
        _ => return Ok(Container::Plain),
    };
    if !h.starts_with(b"PE\0\0") || u32_at(&h, table - 4).unwrap_or(0) <= 4 {
        return Ok(Container::Plain);
    }
    let entry = table + 4 * 8;
    let (start, len) = (u32_at(&h, entry).unwrap_or(0) as u64, u32_at(&h, entry + 4).unwrap_or(0) as u64);
    if start == 0 || len == 0 {
        return Ok(Container::Plain);
    }
    if start < at + entry as u64 + 8 || start + len > size || !(8..=SIGNATURE_MAX).contains(&len) {
        return Ok(Container::Damaged);
    }
    let t = bytes(f, start, len as usize)?;
    let mut p = 0;
    while let (Some(n), Some(kind)) = (u32_at(&t, p), u16_at(&t, p + 6)) {
        let n = n as usize;
        if n < 8 || p + n > t.len() {
            break;
        }
        if kind == 2 {
            let sum = at + 24 + 64;
            let skip = [(sum, sum + 4), (at + entry as u64, at + entry as u64 + 8), (start, start + len)];
            return Ok(Container::Pe(Pe { skip, signature: t[p + 8..p + n].to_vec() }));
        }
        p += n.next_multiple_of(8);
    }
    Ok(Container::Damaged)
}

/// Compound file: a small file system of sectors.
pub(crate) struct Msi {
    sector: u64,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    /// Sectors of the stream that holds the small streams.
    mini: Vec<u32>,
    entries: Vec<Entry>,
    pub signature: Vec<u8>,
    /// `MsiDigitalSignatureEx`: names, sizes and times are signed as well.
    extended: Option<Vec<u8>>,
}

struct Entry {
    /// UTF-16 as stored, without the zero at the end.
    name: Vec<u8>,
    kind: u8,
    left: u32,
    right: u32,
    child: u32,
    raw: [u8; 128],
    start: u32,
    size: u64,
}

const NONE: u32 = 0xffff_ffff;
const MINI_BELOW: u64 = 4096;

impl Msi {
    fn open(f: &File, head: &[u8], size: u64) -> Option<Self> {
        let shift = u16_at(head, 30)?;
        if !matches!(shift, 9 | 12) || u16_at(head, 32)? != 6 {
            return None;
        }
        let sector = 1u64 << shift;
        let max = (size / sector) as usize + 1;
        let read = |n: u32| -> Option<Vec<u8>> {
            let at = (n as u64 + 1) * sector;
            let have = size.checked_sub(at)?.min(sector) as usize;
            // The last sector may be cut short.
            let mut v = bytes(f, at, have).ok()?;
            v.resize(sector as usize, 0);
            Some(v)
        };
        let words = |d: &[u8]| d.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect::<Vec<_>>();
        let mut lists = words(head.get(76..512)?);
        let mut next = u32_at(head, 68)?;
        let mut steps = 0;
        while next < 0xffff_fffa {
            let mut w = words(&read(next)?);
            next = w.pop()?;
            lists.extend(w);
            steps += 1;
            if steps > max {
                return None;
            }
        }
        let mut fat = Vec::new();
        for n in lists.into_iter().filter(|n| *n < 0xffff_fffa) {
            fat.extend(words(&read(n)?));
            if fat.len() > 2 * max + sector as usize {
                return None;
            }
        }
        let mut m = Msi { sector, fat, mini_fat: vec![], mini: vec![], entries: vec![], signature: vec![], extended: None };
        for n in m.chain(u32_at(head, 60)?, &m.fat)? {
            m.mini_fat.extend(words(&read(n)?));
        }
        for n in m.chain(u32_at(head, 48)?, &m.fat)? {
            for raw in read(n)?.chunks_exact(128) {
                let raw: [u8; 128] = raw.try_into().ok()?;
                let len = u16_at(&raw, 64)?.min(64);
                let high = if shift == 9 { 0 } else { u32_at(&raw, 124)? as u64 };
                m.entries.push(Entry {
                    name: raw[..len.saturating_sub(2)].to_vec(),
                    kind: raw[66],
                    left: u32_at(&raw, 68)?,
                    right: u32_at(&raw, 72)?,
                    child: u32_at(&raw, 76)?,
                    raw,
                    start: u32_at(&raw, 116)?,
                    size: high << 32 | u32_at(&raw, 120)? as u64,
                });
            }
        }
        let root = m.entries.first().filter(|e| e.kind == 5)?;
        m.mini = m.chain(root.start, &m.fat)?;
        let small = |m: &Msi, name: &str| -> Option<Option<Vec<u8>>> {
            let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let Some(e) = m.children(0)?.into_iter().find(|e| m.entries[*e].name == name) else { return Some(None) };
            let mut v = Vec::new();
            (m.entries[e].size <= SIGNATURE_MAX).then_some(())?;
            m.stream(f, e, &mut |b| v.extend_from_slice(b)).ok()?;
            Some(Some(v))
        };
        m.signature = small(&m, "\u{5}DigitalSignature")?.unwrap_or_default();
        m.extended = small(&m, "\u{5}MsiDigitalSignatureEx")?;
        Some(m)
    }

    fn chain(&self, mut n: u32, fat: &[u32]) -> Option<Vec<u32>> {
        let mut v = Vec::new();
        while n < 0xffff_fffa {
            v.push(n);
            if v.len() > fat.len() {
                return None;
            }
            n = *fat.get(n as usize)?;
        }
        Some(v)
    }

    /// Entries of a storage, in the order in which they are signed.
    fn children(&self, dir: usize) -> Option<Vec<usize>> {
        let (mut out, mut todo) = (Vec::new(), vec![self.entries[dir].child]);
        while let Some(n) = todo.pop() {
            if n == NONE {
                continue;
            }
            let e = self.entries.get(n as usize)?;
            out.push(n as usize);
            if out.len() > self.entries.len() {
                return None;
            }
            todo.extend([e.left, e.right]);
        }
        // With the zero at the end, as the names are stored.
        let key = |e: &usize| [&self.entries[*e].name[..], &[0, 0]].concat();
        out.sort_by_key(key);
        Some(out)
    }

    fn stream(&self, f: &File, e: usize, sink: &mut dyn FnMut(&[u8])) -> io::Result<()> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        let e = &self.entries[e];
        let mut left = e.size;
        if left < MINI_BELOW {
            for n in self.chain(e.start, &self.mini_fat).filter(|_| left > 0).unwrap_or_default() {
                let at = n as u64 * 64;
                let sector = *self.mini.get((at / self.sector) as usize).ok_or_else(bad)?;
                let n = left.min(64);
                sink(&bytes(f, (sector as u64 + 1) * self.sector + at % self.sector, n as usize)?);
                left -= n;
                if left == 0 {
                    break;
                }
            }
        } else {
            for n in self.chain(e.start, &self.fat).ok_or_else(bad)? {
                let n_bytes = left.min(self.sector);
                sink(&bytes(f, (n as u64 + 1) * self.sector, n_bytes as usize)?);
                left -= n_bytes;
                if left == 0 {
                    break;
                }
            }
        }
        if left == 0 { Ok(()) } else { Err(bad()) }
    }

    fn signed_children(&self, dir: usize) -> Option<Vec<usize>> {
        let ours = |e: &usize| dir == 0 && {
            let n: Vec<u16> = self.entries[*e].name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            matches!(String::from_utf16_lossy(&n).as_str(), "\u{5}DigitalSignature" | "\u{5}MsiDigitalSignatureEx")
        };
        Some(self.children(dir)?.into_iter().filter(|e| !ours(e)).collect())
    }

    fn walk(&self, f: &File, dir: usize, deep: usize, sink: &mut dyn FnMut(&[u8])) -> io::Result<()> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        if deep > 32 {
            return Err(bad());
        }
        for e in self.signed_children(dir).ok_or_else(bad)? {
            match self.entries[e].kind {
                1 => self.walk(f, e, deep + 1, sink)?,
                2 => self.stream(f, e, sink)?,
                _ => {}
            }
        }
        sink(&self.entries[dir].raw[80..96]);
        Ok(())
    }

    /// Names, classes, sizes and times, for the extended signature.
    fn properties(&self, dir: usize, deep: usize, sink: &mut dyn FnMut(&[u8])) -> io::Result<()> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        if deep > 32 {
            return Err(bad());
        }
        let one = |e: &Entry, sink: &mut dyn FnMut(&[u8])| {
            if e.kind != 5 {
                sink(&e.name);
            }
            sink(if e.kind == 2 { &e.raw[120..124] } else { &e.raw[80..96] });
            sink(&e.raw[96..100]);
            if e.kind != 5 {
                sink(&e.raw[100..116]);
            }
        };
        one(&self.entries[dir], sink);
        for e in self.signed_children(dir).ok_or_else(bad)? {
            match self.entries[e].kind {
                1 => self.properties(e, deep + 1, sink)?,
                2 => one(&self.entries[e], sink),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn digest(&self, f: &File, hashes: &mut Hashes) -> io::Result<()> {
        if let Some(stored) = &self.extended {
            let mut pre = hashes.fresh();
            self.properties(0, 0, &mut |b| pre.update(b))?;
            for (h, d) in hashes.0.iter_mut().zip(pre.finish()) {
                // What the stream holds and what is there must be the same.
                h.1.update(if d.1.as_ref() == &stored[..] { stored } else { b"changed" });
            }
        }
        self.walk(f, 0, 0, &mut |b| hashes.update(b))
    }
}
