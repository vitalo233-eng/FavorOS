//! "This slot starts": the word a boot loader with two slots waits for.
//!
//! Qualcomm's boot loader keeps the state of a slot in the attributes of its boot partition in the
//! partition table (bits 48-55: priority, active, tries left, successful, unbootable). Every start
//! of a slot that is not called successful takes one of its seven tries, and after the last one
//! the slot is not started any more. Android says it after each start; writing a boot image over
//! the cable takes it back. So the system says it too, once its desktop has stood for a while.
//! One bit in both copies of the table, the spare one first; anything unusual and nothing is written.
//! Usual is that Xiaomi's boot loader counts the tries in the first copy alone, or in the spare one
//! without its checksum: then the spare one is brought in line with the first.

use std::fs::{self, OpenOptions};
use std::io::SeekFrom;
use std::path::Path;

use crate::phone_boot::{self, Board, Disk, Unsealed};

const ACTIVE: u64 = 1 << 50;
const SUCCESSFUL: u64 = 1 << 54;
const UNBOOTABLE: u64 = 1 << 55;
const ENTRY: usize = 128;

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, b| (0..8).fold(crc ^ u32::from(*b), |c, _| if c & 1 == 1 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 }))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).and_then(|b| b.try_into().ok()).map_or(0, u32::from_le_bytes)
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).and_then(|b| b.try_into().ok()).map_or(0, u64::from_le_bytes)
}

#[derive(Clone, PartialEq)]
struct Table {
    at: u64,
    header: Vec<u8>,
    entries_at: u64,
    entries: Vec<u8>,
    /// The checksum of the entries is right.
    whole: bool,
}

/// The same partitions; the states of the slots may be of different age.
fn alike(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.chunks_exact(ENTRY).zip(b.chunks_exact(ENTRY)).all(|(a, b)| a[..54] == b[..54] && a[55..] == b[55..])
}

impl Table {
    fn read(disk: &mut dyn Disk, block: usize, at: u64, other: u64) -> Result<Self, String> {
        let mut get = |lba: u64, len: usize| -> Result<Vec<u8>, String> {
            let mut b = vec![0u8; len];
            let from = lba.checked_mul(block as u64).ok_or("partition table: out of range")?;
            disk.seek(SeekFrom::Start(from)).and_then(|_| disk.read_exact(&mut b)).map_err(|e| format!("partition table: {e}"))?;
            Ok(b)
        };
        let header = get(at, block)?;
        let size = u32_at(&header, 12) as usize;
        if !header.starts_with(b"EFI PART") || !(92..=block).contains(&size) || Self::sum(&header, size) != u32_at(&header, 16) {
            return Err("partition table: a header is damaged".into());
        }
        let (entries_at, count) = (u64_at(&header, 72), u32_at(&header, 80) as usize);
        let room = (count * ENTRY).div_ceil(block) as u64;
        let last = at.max(other);
        let free = if at < other { 2..=u64_at(&header, 40) } else { u64_at(&header, 48) + 1..=last };
        if u64_at(&header, 24) != at || u64_at(&header, 32) != other || u32_at(&header, 84) as usize != ENTRY
            || !(1..=1024).contains(&count) || !free.contains(&entries_at) || !entries_at.checked_add(room).is_some_and(|e| free.contains(&e)) {
            return Err("partition table: not of the usual kind".into());
        }
        let entries = get(entries_at, count * ENTRY)?;
        let whole = crc32(&entries) == u32_at(&header, 88);
        Ok(Self { at, header, entries_at, entries, whole })
    }

    fn sum(header: &[u8], size: usize) -> u32 {
        let mut h = header[..size].to_vec();
        h[16..20].fill(0);
        crc32(&h)
    }

    /// This copy with `entries` in it and one attribute changed.
    fn with(&self, entries: &[u8], entry: usize, attributes: u64) -> Self {
        let mut new = Self { entries: entries.to_vec(), whole: true, ..self.clone() };
        new.entries[entry * ENTRY + 48..entry * ENTRY + 56].copy_from_slice(&attributes.to_le_bytes());
        let sum = crc32(&new.entries);
        new.header[88..92].copy_from_slice(&sum.to_le_bytes());
        let sum = Self::sum(&new.header, u32_at(&new.header, 12) as usize);
        new.header[16..20].copy_from_slice(&sum.to_le_bytes());
        new
    }

    /// Only the blocks where `old` has something else, and the header.
    fn write(&self, disk: &mut dyn Disk, block: usize, old: &Self) -> std::io::Result<()> {
        for (n, (new, was)) in self.entries.chunks(block).zip(old.entries.chunks(block)).enumerate() {
            if new != was {
                disk.seek(SeekFrom::Start((self.entries_at + n as u64) * block as u64))?;
                disk.write_all(new)?;
            }
        }
        disk.seek(SeekFrom::Start(self.at * block as u64))?;
        disk.write_all(&self.header)?;
        disk.settle()
    }
}

/// `true`: the mark was missing and is there now.
fn mark(disk: &mut dyn Disk, block: usize, name: &str) -> Result<bool, String> {
    let size = disk.seek(SeekFrom::End(0)).map_err(|e| format!("partition table: {e}"))?;
    let last = (size / block as u64).checked_sub(1).filter(|l| *l > 4).ok_or("partition table: no room for one")?;
    let first = Table::read(disk, block, 1, last)?;
    let spare = Table::read(disk, block, last, 1)?;
    if !first.whole {
        return Err("partition table: the entries are damaged".into());
    }
    if !alike(&first.entries, &spare.entries) {
        return Err("partition table: its two copies differ".into());
    }
    let named = |e: &[u8]| {
        let text: Vec<u16> = e[56..ENTRY].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
        e[..16] != [0; 16] && String::from_utf16_lossy(&text) == name
    };
    let mut found = first.entries.chunks_exact(ENTRY).enumerate().filter(|(_, e)| named(e));
    let (Some((n, entry)), None) = (found.next(), found.next()) else { return Err(format!("partition table: not one {name}")) };
    let now = u64_at(entry, 48);
    if now & SUCCESSFUL != 0 {
        return Ok(false);
    }
    if now & ACTIVE == 0 || now & UNBOOTABLE != 0 {
        return Err(format!("partition table: {name} is not the slot in use"));
    }
    for (table, other) in [(&spare, 1), (&first, last)] {
        let new = table.with(&first.entries, n, now | SUCCESSFUL);
        let done = new.write(disk, block, table).map_err(|e| format!("partition table: {e}"));
        if done.is_err() || Table::read(disk, block, table.at, other).ok().as_ref() != Some(&new) {
            let _ = table.write(disk, block, &new);
            return Err(done.err().unwrap_or_else(|| "partition table: it reads back differently".into()));
        }
    }
    Ok(true)
}

/// Whether this start came from the boot partition that `partition` is, not from memory over the
/// cable, as far as the image can tell.
fn from_there(partition: &Path, told: &str) -> bool {
    let set = |t: &str| t.split_whitespace().find_map(|w| w.strip_prefix("favoros.set=").map(String::from));
    phone_boot::line_of(partition).is_some_and(|line| set(&line).is_none_or(|s| set(told) == Some(s)))
}

/// Tells the boot loader that this slot starts. `false`: it knows, or nobody waits for it.
pub fn started() -> Result<bool, String> {
    let told = phone_boot::told().map_err(|e| e.to_string())?;
    let (Some(slot), Some((board, _))) = (phone_boot::slot(&told), Board::of_this_device(&Path::new("/").join(phone_boot::BOARDS), &phone_boot::compatible())) else { return Ok(false) };
    if !told.split_whitespace().any(|w| w.starts_with("favoros.installed=name:")) {
        return Ok(false);
    }
    let name = format!("{}{slot}", board.boot);
    let part = phone_boot::partition(Path::new("/sys/class/block"), &name).ok_or_else(|| format!("no partition {name}"))?;
    let node = Path::new("/dev").join(&part);
    if !phone_boot::ours(&node) || !from_there(&node, &told) {
        return Ok(false);
    }
    let whole = fs::canonicalize(format!("/sys/class/block/{part}")).map_err(|e| e.to_string())?;
    let disk = whole.parent().and_then(Path::file_name).ok_or("no disk")?.to_string_lossy().into_owned();
    let block: usize = fs::read_to_string(format!("/sys/class/block/{disk}/queue/logical_block_size")).ok().and_then(|t| t.trim().parse().ok()).ok_or("no block size")?;
    if !matches!(block, 512 | 4096) {
        return Err(format!("blocks of {block}"));
    }
    // Most starts end here, with the disk still closed for writing.
    let dev = Path::new("/dev").join(&disk);
    let read = OpenOptions::new().read(true).open(&dev).map_err(|e| e.to_string())?;
    if marked(read, block, &name) {
        return Ok(false);
    }
    let _open = Unsealed::new(&part).map_err(|e| e.to_string())?;
    let mut f = OpenOptions::new().read(true).write(true).open(&dev).map_err(|e| e.to_string())?;
    mark(&mut f, block, &name)
}

/// Opened for reading only: `mark` gets no further than its first writing, which fails.
fn marked(mut disk: fs::File, block: usize, name: &str) -> bool {
    mark(&mut disk, block, name) == Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};

    const LAST: u64 = 255;

    /// A disk of 256 blocks with `boot_a` as the 33rd entry.
    fn disk(block: usize, attributes: u64) -> fs::File {
        let mut entries = vec![0u8; 64 * ENTRY];
        for (n, name, a) in [(0, "xbl_a", 0), (32, "boot_a", attributes), (33, "boot_b", 0u64)] {
            let e = &mut entries[n * ENTRY..(n + 1) * ENTRY];
            e[..16].fill(7);
            e[48..56].copy_from_slice(&a.to_le_bytes());
            for (i, c) in name.encode_utf16().enumerate() {
                e[56 + 2 * i..58 + 2 * i].copy_from_slice(&c.to_le_bytes());
            }
        }
        let room = (entries.len() / block) as u64;
        let mut f = tempfile::tempfile().unwrap();
        f.set_len((LAST + 1) * block as u64).unwrap();
        for (at, other, entries_at) in [(1, LAST, 2), (LAST, 1, LAST - room)] {
            let mut h = vec![0u8; block];
            h[..8].copy_from_slice(b"EFI PART");
            h[8..12].copy_from_slice(&0x10000u32.to_le_bytes());
            h[12..16].copy_from_slice(&92u32.to_le_bytes());
            for (i, v) in [(24, at), (32, other), (40, 40), (48, 200), (72, entries_at)] {
                h[i..i + 8].copy_from_slice(&v.to_le_bytes());
            }
            for (i, v) in [(80, 64), (84, ENTRY as u32), (88, crc32(&entries))] {
                h[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
            let sum = Table::sum(&h, 92);
            h[16..20].copy_from_slice(&sum.to_le_bytes());
            for (lba, b) in [(at, &h), (entries_at, &entries)] {
                f.seek(SeekFrom::Start(lba * block as u64)).unwrap();
                f.write_all(b).unwrap();
            }
        }
        f
    }

    fn all(f: &mut fs::File) -> Vec<u8> {
        let mut b = Vec::new();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.read_to_end(&mut b).unwrap();
        b
    }

    #[test]
    fn the_checksum_is_the_usual_one() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn a_start_from_the_partition_is_told_by_its_words() {
        let there = |words: &str, told: &str| {
            let mut head = vec![0u8; 4096];
            head[..8].copy_from_slice(b"ANDROID!");
            head[40] = 4;
            head[44..44 + words.len()].copy_from_slice(words.as_bytes());
            let mut f = tempfile::NamedTempFile::new().unwrap();
            f.write_all(&head).unwrap();
            from_there(f.path(), told)
        };
        let told = "quiet favoros.installed=name:userdata androidboot.slot_suffix=_a";
        // Legion Y700: the kernel has a command line of its own, nothing of the header comes there.
        assert!(there("favoros.installed=name:userdata favoros.sum=00112233445566778899aabbccddeeff", told));
        // Xiaomi: it does come, and another one is of a start over the cable.
        assert!(there("favoros.installed=name:userdata favoros.set=01", &format!("{told} favoros.set=01")));
        assert!(!there("favoros.installed=name:userdata favoros.set=01", &format!("{told} favoros.set=02")));
        assert!(!there("favoros.installed=name:userdata favoros.set=01", told));
    }

    #[test]
    fn one_bit_changes_in_both_copies() {
        for block in [512, 4096] {
            let before = ACTIVE | 3 << 48 | 7 << 51;
            let mut f = disk(block, before);
            assert_eq!(mark(&mut f, block, "boot_a"), Ok(true));
            assert!(all(&mut f) == all(&mut disk(block, before | SUCCESSFUL)));
            assert_eq!(mark(&mut f, block, "boot_a"), Ok(false));
        }
    }

    /// Xiaomi 12: the boot loader has counted the last start in the first copy only, and an earlier one
    /// in the spare copy without its checksum.
    #[test]
    fn a_spare_copy_left_behind_is_brought_in_line() {
        for block in [512, 4096] {
            let now = ACTIVE | 3 << 48 | 3 << 51;
            let mut f = disk(block, now);
            let spare = (LAST as usize - 64 * ENTRY / block) * block + 32 * ENTRY + 48;
            f.seek(SeekFrom::Start(spare as u64)).unwrap();
            f.write_all(&(now | 7 << 51).to_le_bytes()).unwrap();
            assert_eq!(mark(&mut f, block, "boot_a"), Ok(true));
            assert!(all(&mut f) == all(&mut disk(block, now | SUCCESSFUL)));
        }
    }

    #[test]
    fn anything_unusual_changes_nothing() {
        let good = ACTIVE | 7 << 51;
        for (what, attributes, name, spoil) in [
            ("not in use", 7 << 51, "boot_a", None),
            ("given up", good | UNBOOTABLE, "boot_a", None),
            ("another name", good, "boot", None),
            ("damaged entries", good, "boot_a", Some(2 * 512 + 5)),
            ("damaged header", good, "boot_a", Some(512 + 40)),
            ("damaged spare", good, "boot_a", Some(LAST as usize * 512 + 40)),
            ("other partitions in the spare", good, "boot_a", Some((LAST as usize - 16) * 512 + 32 * ENTRY + 33)),
        ] {
            let mut f = disk(512, attributes);
            if let Some(at) = spoil {
                f.seek(SeekFrom::Start(at as u64)).unwrap();
                f.write_all(&[0x55]).unwrap();
            }
            let before = all(&mut f);
            assert!(mark(&mut f, 512, name).is_err(), "{what}");
            assert!(all(&mut f) == before, "{what}");
        }
    }

    /// FAVOR_TABLE: a copy of the disk of a device with its boot partitions, or of its two ends in a
    /// file of the same size. Takes the mark away in memory only, and wants it back.
    #[test]
    #[ignore]
    fn on_a_real_table() {
        let mut from = fs::File::open(std::env::var("FAVOR_TABLE").unwrap()).unwrap();
        let mut f = tempfile::tempfile().unwrap();
        let size = from.metadata().unwrap().len();
        f.set_len(size).unwrap();
        for at in [0, size - 64 * 4096] {
            let mut b = vec![0u8; 64 * 4096];
            from.seek(SeekFrom::Start(at)).unwrap();
            from.read_exact(&mut b).unwrap();
            f.seek(SeekFrom::Start(at)).unwrap();
            f.write_all(&b).unwrap();
        }
        let last = size / 4096 - 1;
        let both = |f: &mut fs::File| [Table::read(f, 4096, 1, last).unwrap(), Table::read(f, 4096, last, 1).unwrap()];
        let first = both(&mut f)[0].clone();
        let n = (0..64).find(|n| first.entries[n * ENTRY + 56..].starts_with(b"b\0o\0o\0t\0_\0a\0\0\0")).unwrap();
        let now = u64_at(&first.entries, n * ENTRY + 48);
        for t in both(&mut f) {
            t.with(&t.entries, n, now & !SUCCESSFUL).write(&mut f, 4096, &t).unwrap();
        }
        assert_eq!(mark(&mut f, 4096, "boot_a"), Ok(true));
        let after = both(&mut f);
        assert!(after[0] == first.with(&first.entries, n, now | SUCCESSFUL) && after[1].entries == after[0].entries && after[1].whole);
        assert_eq!(mark(&mut f, 4096, "boot_a"), Ok(false));
    }
}
