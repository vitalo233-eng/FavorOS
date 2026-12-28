//! What the application of a Goodix reader compares with to tell a living finger and a palm. The
//! maker keeps these tables in the library that drives the reader under Android; they are read
//! from the factory partition of the device itself and kept nowhere.

use std::io::{Error, Result};
use std::sync::{Arc, Mutex};

use crate::side::Chip;

/// Goes to the application as one block with this head of a command.
const HEAD: usize = 0x70;
const WHICH: usize = 0x6c;
const LIVE_SIZE: usize = 0x12_48b8;
const PALM_SIZE: usize = 0x12_4ff0;
pub const TOTAL: usize = 0x12_4ff4;

fn other(e: String) -> Error {
    Error::other(e)
}

/// The library, read once for as long as the program runs.
pub fn library(path: &str) -> Result<Arc<Vec<u8>>> {
    static READ: Mutex<Option<Arc<Vec<u8>>>> = Mutex::new(None);
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(l) = &*read {
        return Ok(l.clone());
    }
    let disk = favor_sys::maker_partition::named("super").ok_or_else(|| other("no partition super".into()))?;
    let l = Arc::new(favor_sys::android_super::with_partition(&disk, "odm", |odm| std::fs::read(odm.join(path)))?);
    *read = Some(l.clone());
    Ok(l)
}

/// The data named `name` in a 64-bit ELF library.
fn data<'a>(elf: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let n = |b: &[u8], at: usize, len: usize| -> Option<usize> {
        let v = b.get(at..at.checked_add(len)?)?.iter().rev().fold(0u64, |n, b| n << 8 | u64::from(*b));
        usize::try_from(v).ok()
    };
    let part = |at: usize, len: usize| elf.get(at..at.checked_add(len)?);
    if !elf.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let table = |at: usize, size: usize, count: usize| -> Option<Vec<&'a [u8]>> {
        part(at, size.checked_mul(count)?)?;
        Some(if size == 0 { Vec::new() } else { (0..count).filter_map(|i| part(at + i * size, size)).collect() })
    };
    let segments = table(n(elf, 32, 8)?, n(elf, 54, 2)?, n(elf, 56, 2)?)?;
    let sections = table(n(elf, 40, 8)?, n(elf, 58, 2)?, n(elf, 60, 2)?)?;
    let content = |s: &[u8]| part(n(s, 24, 8)?, n(s, 32, 8)?);
    let symbols = *sections.iter().find(|s| n(s, 4, 4) == Some(11))?;
    let names = content(sections.get(n(symbols, 40, 4)?)?)?;
    let symbol = content(symbols)?.as_chunks::<24>().0.iter().map(|s| &s[..]).find(|s| {
        n(s, 0, 4).and_then(|at| names.get(at..)).is_some_and(|r| r.strip_prefix(name.as_bytes()).is_some_and(|r| r.first() == Some(&0)))
    })?;
    let (at, size) = (n(symbol, 8, 8)?, n(symbol, 16, 8)?);
    segments.iter().find_map(|s| {
        let (offset, from, long) = (n(s, 8, 8)?, n(s, 16, 8)?, n(s, 32, 8)?);
        let inside = at.checked_sub(from).filter(|i| n(s, 0, 4) == Some(1) && i.checked_add(size).is_some_and(|e| e <= long))?;
        part(offset.checked_add(inside)?, size)
    })
}

/// Name, size in bytes, and the size as the application is told it.
type Table = (&'static str, usize, usize);

/// Which tables the library gives to which chip.
fn live(c: &Chip) -> Option<Table> {
    match c.kind {
        0x2d => Some(("DLWeightLightDubaiAFilter", 0x4_8c84, 0x1_2321)),
        0x2b | 0x2c | 0x2e | 0x30..=0x32 if c.second => Some(("__asp_CAP_T_2_bin", 0x4_b540, 0x4_b540)),
        0x2b | 0x2c | 0x2e | 0x30..=0x32 => Some(("__asp_CAP_S_2_bin", 0x4_b540, 0x4_b540)),
        _ => None,
    }
}

fn palm(c: &Chip) -> Option<Table> {
    let name = match c.kind {
        0x32 => return Some(("DLWeightLightHoustonX5_13_00_04MisTouchF16", 0x2_4650, 0x9194)),
        0x2b => "DLWeightLightGF3626_4_0_0_2MisTouch",
        0x2c => "DLWeightLightCHICAGOS4_1_0_3MisTouch",
        0x2e => "DLWeightLightDubaiB4_4_4_0MisTouch",
        0x30 => "DLWeightLightDubaiU4_8_0_3MisTouch",
        0x31 => "DLWeightLightDubaiU4_12_10_14MisTouch",
        _ => return None,
    };
    Some((name, 0x4_8c88, 0x1_2322))
}

/// The blocks this chip needs, in order.
pub fn blocks(library: &[u8], c: &Chip) -> Result<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    for (needed, table, which, size_at) in [(c.live, live(c), 0, LIVE_SIZE), (c.palm, palm(c), 1, PALM_SIZE)] {
        if !needed {
            continue;
        }
        let (name, size, told) = table.ok_or_else(|| other(format!("no table for a reader of kind {:#x}", c.kind)))?;
        let d = data(library, name).filter(|d| d.len() == size).ok_or_else(|| other(format!("{name} is not in the library of the reader")))?;
        let mut b = vec![0; TOTAL];
        b[WHICH..WHICH + 4].copy_from_slice(&u32::to_le_bytes(which));
        b[HEAD..HEAD + size].copy_from_slice(d);
        b[size_at..size_at + 4].copy_from_slice(&(told as u32).to_le_bytes());
        out.push(b);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A library with one table, `name`, of `size` bytes of 7.
    fn library(name: &str, size: usize) -> Vec<u8> {
        let mut e = vec![0u8; 0x400];
        let mut put = |at: usize, v: u64, len: usize| e[at..at + len].copy_from_slice(&v.to_le_bytes()[..len]);
        // Header: segments at 0x40, sections at 0x100.
        for (at, v, len) in [(32, 0x40, 8), (54, 56, 2), (56, 1, 2), (40, 0x100, 8), (58, 64, 2), (60, 3, 2)] {
            put(at, v, len);
        }
        // Its data is at 0x400 in the file and at 0x9400 in memory.
        for (at, v, len) in [(0, 1, 4), (8, 0x400, 8), (16, 0x9400, 8), (32, size as u64, 8)] {
            put(0x40 + at, v, len);
        }
        // Section 1: symbols at 0x200, names in section 2 at 0x300.
        for (at, v, len) in [(4, 11, 4), (24, 0x200, 8), (32, 48, 8), (40, 2, 4)] {
            put(0x140 + at, v, len);
        }
        for (at, v, len) in [(4, 3, 4), (24, 0x300, 8), (32, 0x100, 8)] {
            put(0x180 + at, v, len);
        }
        for (at, v, len) in [(0, 1, 4), (8, 0x9400, 8), (16, size as u64, 8)] {
            put(0x218 + at, v, len);
        }
        e[..6].copy_from_slice(b"\x7fELF\x02\x01");
        e[0x301..0x301 + name.len()].copy_from_slice(name.as_bytes());
        e.resize(0x400 + size, 7);
        e
    }

    fn chip(kind: u32, live: bool, palm: bool) -> Chip {
        Chip { kind, series: 0, fingers: 5, live, palm, second: false }
    }

    #[test]
    fn a_table_goes_where_the_application_looks_for_it() {
        let l = library("__asp_CAP_S_2_bin", 0x4_b540);
        let b = blocks(&l, &chip(0x31, true, false)).unwrap();
        assert_eq!((b.len(), b[0].len()), (1, TOTAL));
        let word = |at: usize| u32::from_le_bytes(b[0][at..at + 4].try_into().unwrap());
        assert_eq!((word(WHICH), word(LIVE_SIZE), word(PALM_SIZE)), (0, 0x4_b540, 0));
        assert!(b[0][HEAD..HEAD + 0x4_b540].iter().all(|b| *b == 7) && b[0][HEAD + 0x4_b540] == 0);
        let l = library("DLWeightLightHoustonX5_13_00_04MisTouchF16", 0x2_4650);
        let b = blocks(&l, &chip(0x32, false, true)).unwrap();
        assert_eq!((b[0][WHICH], b[0][PALM_SIZE], b[0][PALM_SIZE + 1]), (1, 0x94, 0x91));
    }

    #[test]
    fn nothing_is_made_up() {
        let l = library("__asp_CAP_S_2_bin", 0x4_b540);
        assert!(blocks(&l, &chip(0x31, true, true)).is_err());
        assert!(blocks(&l, &chip(0x99, true, false)).is_err());
        assert!(blocks(&library("__asp_CAP_S_2_bin", 100), &chip(0x31, true, false)).is_err());
        assert!(blocks(&l, &chip(0x99, false, false)).unwrap().is_empty());
        for cut in [0, 5, 60, 0x120, 0x1f0, 0x310, 0x500] {
            assert!(data(&l[..cut], "__asp_CAP_S_2_bin").is_none(), "{cut}");
        }
        assert!(data(&l, "__asp_CAP").is_none());
    }

    /// `GF_LIBRARY=…/libgf_hal.so cargo test -- --ignored real_library`
    #[test]
    #[ignore]
    fn real_library() {
        let l = std::fs::read(std::env::var("GF_LIBRARY").unwrap()).unwrap();
        for kind in [0x2b, 0x2c, 0x2e, 0x30, 0x31, 0x32] {
            for second in [false, true] {
                assert_eq!(blocks(&l, &Chip { second, ..chip(kind, true, true) }).unwrap().len(), 2, "{kind:#x}");
            }
        }
        assert_eq!(blocks(&l, &chip(0x2d, true, false)).unwrap().len(), 1);
    }
}
