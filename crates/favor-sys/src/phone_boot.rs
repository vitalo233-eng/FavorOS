//! Phones whose boot loader starts FavorOS from an Android boot image with everything inside
//! (header 2: kernel, first stage with the recovery, description of the device), or from a set of
//! images that belong together (header 4: the kernel in one partition, the rest in others).
//!
//! The system image carries them for every such device, `boards/NAME/PARTITION.img`, next to
//! `board.toml`. Kernel and drivers belong together, so whoever changes the system changes the
//! boot partition too: the recovery after an installation, the first stage after an update.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Inside a system image.
pub const BOARDS: &str = "usr/share/favoros/boot/boards";
const BLKROSET: libc::c_ulong = 0x125d;
const BLKROGET: libc::c_ulong = 0x125e;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Board {
    /// For people: "Xiaomi 12".
    pub name: String,
    /// One of the names the device calls itself by (`/proc/device-tree/compatible`).
    pub compatible: String,
    /// The partition the system takes, where Android had its data.
    pub system: String,
    /// Partitions of the boot image, without the letter of the slot.
    pub boot: String,
    /// Partitions the boot loader needs besides that one, with a space between: they are written
    /// together and all come back when one fails.
    #[serde(default)]
    pub with: String,
    /// The partition the boot loader starts for "volume up and power"; empty: it is not touched.
    #[serde(default)]
    pub recovery: String,
}

impl Board {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut found = std::collections::BTreeMap::new();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let (k, v) = line.split_once('=').ok_or_else(|| format!("board: {line}"))?;
            found.insert(k.trim().to_string(), serde_json::Value::from(v.trim().trim_matches('"')));
        }
        let board: Self = serde_json::from_value(serde_json::Value::Object(found.into_iter().collect())).map_err(|e| format!("board: {e}"))?;
        let plain = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if [&board.system, &board.boot].iter().any(|s| s.is_empty()) || ![&board.system, &board.boot, &board.recovery].into_iter().map(String::as_str).chain(board.parts()).all(plain) {
            return Err("board: names of partitions".into());
        }
        if !board.with.is_empty() && !board.recovery.is_empty() {
            return Err("board: a recovery partition takes one image with everything inside".into());
        }
        Ok(board)
    }

    /// The partitions that start the device, the one with the kernel first.
    pub fn parts(&self) -> Vec<&str> {
        [self.boot.as_str()].into_iter().chain(self.with.split_whitespace()).collect()
    }

    /// The board among `dir/NAME/board.toml` this device is, and its folder.
    pub fn of_this_device(dir: &Path, compatible: &[String]) -> Option<(Self, PathBuf)> {
        let mut all: Vec<PathBuf> = fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
        all.sort();
        all.into_iter().find_map(|d| {
            let b = Self::parse(&fs::read_to_string(d.join("board.toml")).ok()?).ok()?;
            compatible.contains(&b.compatible).then_some((b, d))
        })
    }
}

/// What the device calls itself.
pub fn compatible() -> Vec<String> {
    let raw = fs::read("/proc/device-tree/compatible").unwrap_or_default();
    raw.split(|b| *b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

/// What the boot loader told: the command line, and what it put into the boot configuration, as
/// words `androidboot.x=y`. With images of header 4 the slot is only there. A loader that tells no
/// slot at all (Lenovo's on the TB323FU) has it read from the partition table.
pub fn told() -> io::Result<String> {
    let more = fs::read_to_string("/proc/bootconfig").unwrap_or_default();
    let mut all = format!("{} {}", fs::read_to_string("/proc/cmdline")?.trim(), words(&more));
    if slot(&all).is_none() {
        if let Some(s) = active_slot(Path::new("/sys/class/block"), Path::new("/dev")) {
            all.push_str(&format!(" androidboot.slot_suffix={s}"));
        }
    }
    Ok(all)
}

/// `_a` or `_b`: the one of `boot_a` and `boot_b` the partition table marks active (bit 50 of the
/// attributes, as Qualcomm's loaders set it); none when both or neither are.
pub fn active_slot(sys: &Path, dev: &Path) -> Option<&'static str> {
    let active = |name: &str| -> Option<bool> {
        let part = partition(sys, name)?;
        let number: u64 = fs::read_to_string(sys.join(&part).join("uevent")).ok()?.lines().find_map(|l| l.strip_prefix("PARTN="))?.trim().parse().ok()?;
        let disk = fs::canonicalize(sys.join(&part)).ok()?.parent()?.to_path_buf();
        let block: u64 = fs::read_to_string(disk.join("queue/logical_block_size")).ok()?.trim().parse().ok()?;
        let mut f = File::open(dev.join(disk.file_name()?)).ok()?;
        let mut head = [0u8; 92];
        f.seek(SeekFrom::Start(block)).ok()?;
        f.read_exact(&mut head).ok()?;
        if &head[..8] != b"EFI PART" {
            return None;
        }
        let entries = u64::from_le_bytes(head[72..80].try_into().ok()?);
        let size = u64::from(u32::from_le_bytes(head[84..88].try_into().ok()?));
        let mut attributes = [0u8; 8];
        f.seek(SeekFrom::Start(entries * block + (number.checked_sub(1)?) * size + 48)).ok()?;
        f.read_exact(&mut attributes).ok()?;
        Some(u64::from_le_bytes(attributes) >> 50 & 1 == 1)
    };
    match (active("boot_a")?, active("boot_b")?) {
        (true, false) => Some("_a"),
        (false, true) => Some("_b"),
        _ => None,
    }
}

fn words(bootconfig: &str) -> String {
    let word = |l: &str| {
        let (k, v) = l.split_once('=')?;
        let (k, v) = (k.trim(), v.trim().trim_matches('"'));
        (k.starts_with("androidboot.") && !v.contains([' ', '"'])).then(|| format!("{k}={v}"))
    };
    bootconfig.lines().filter_map(word).collect::<Vec<_>>().join(" ")
}

/// `_a` or `_b`: the slot the boot loader started.
pub fn slot(cmdline: &str) -> Option<&str> {
    cmdline.split_whitespace().filter_map(|t| t.strip_prefix("androidboot.slot_suffix=")).last().filter(|s| matches!(*s, "_a" | "_b"))
}

/// The partition with exactly this GPT name; two of a name are none.
pub fn partition(sys: &Path, name: &str) -> Option<String> {
    let mut found = fs::read_dir(sys).ok()?.flatten().filter_map(|e| {
        let u = fs::read_to_string(e.path().join("uevent")).ok()?;
        u.lines().any(|l| l.strip_prefix("PARTNAME=") == Some(name)).then(|| e.file_name().to_string_lossy().into_owned())
    });
    let one = found.next()?;
    found.next().is_none().then_some(one)
}

/// A partition open for writing together with the disk it is on; at the end both are as before.
pub struct Unsealed(Vec<(File, bool)>);

/// On the command line of an image for trying the recovery: every partition stays closed.
const LOOK: &str = "favoros.look";

pub fn only_looks(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|w| w == LOOK)
}

impl Unsealed {
    pub fn new(name: &str) -> io::Result<Self> {
        if only_looks(&fs::read_to_string("/proc/cmdline")?) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "this start only looks, nothing is written"));
        }
        let whole = fs::canonicalize(format!("/sys/class/block/{name}"))?;
        let disk = whole.parent().filter(|_| whole.join("partition").exists()).and_then(Path::file_name).map(|d| d.to_string_lossy().into_owned());
        let mut open = Vec::new();
        for n in disk.as_deref().into_iter().chain([name]) {
            let f = File::open(format!("/dev/{n}"))?;
            let mut closed: libc::c_int = 0;
            // SAFETY: BLKROGET writes one int.
            unsafe { libc::ioctl(f.as_raw_fd(), BLKROGET as _, &mut closed) };
            set_read_only(&f, false)?;
            open.push((f, closed != 0));
        }
        Ok(Self(open))
    }
}

impl Drop for Unsealed {
    fn drop(&mut self) {
        for (f, _) in self.0.iter().rev().filter(|(_, closed)| *closed) {
            let _ = set_read_only(f, true);
        }
    }
}

fn set_read_only(f: &File, on: bool) -> io::Result<()> {
    let on = libc::c_int::from(on);
    // SAFETY: BLKROSET reads one int.
    if unsafe { libc::ioctl(f.as_raw_fd(), BLKROSET as _, &on) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

const HEAD: usize = 1660;

/// On the command line of the image in the recovery partition: it never starts the system by itself.
pub const RECOVERY: &str = "favoros.recovery";

/// The command line in the header of a boot image of this kind.
fn command_line(head: &[u8]) -> Option<String> {
    if head.len() < HEAD || !head.starts_with(b"ANDROID!") {
        return None;
    }
    let text = |r: std::ops::Range<usize>| head[r].iter().take_while(|b| **b != 0).copied().collect::<Vec<u8>>();
    let all = match head[40] {
        2 => [text(64..576), text(608..1632)].concat(),
        4 => text(44..1580),
        _ => return None,
    };
    Some(String::from_utf8_lossy(&all).into_owned())
}

fn head(path: &Path) -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; HEAD];
    File::open(path)?.read_exact(&mut b)?;
    Ok(b)
}

/// The command line in a boot image, or in a partition with one.
pub fn line_of(path: &Path) -> Option<String> {
    command_line(&head(path).ok()?)
}

/// Whether it is a boot image of FavorOS that starts an installed system.
pub fn ours(path: &Path) -> bool {
    head(path).ok().and_then(|h| command_line(&h)).is_some_and(|c| c.split_whitespace().any(|t| t.starts_with("favoros.installed=name:")))
}

/// Whether the partition is ours to write: it holds an image of FavorOS, or one of our writings
/// that the power cut short.
pub fn ours_or_torn(partition: &Path) -> bool {
    ours(partition) || head(partition).is_ok_and(|h| h.starts_with(TORN))
}

/// Whether the partition holds our recovery, which starts without the system and its kernel.
pub fn holds_recovery(partition: &Path) -> bool {
    head(partition).ok().and_then(|h| command_line(&h)).is_some_and(|c| c.split_whitespace().any(|t| t == RECOVERY))
}

/// Whether the partition begins with exactly this image.
pub fn same(image: &Path, partition: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(image)?, File::open(partition)?);
    let mut left = a.metadata()?.len();
    let (mut x, mut y) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    while left > 0 {
        let n = x.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        a.read_exact(&mut x[..n])?;
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    Ok(true)
}

/// Whether both have the same header: it holds the checksum of everything after it (header 4 has
/// no place for one: there `favoros.set=` on the command line is that of the whole set, and on the
/// Legion Y700, whose image is one, `favoros.sum=` that of what follows the header), and
/// `write` puts it there last.
pub fn same_head(image: &Path, partition: &Path) -> bool {
    matches!((head(image), head(partition)), (Ok(a), Ok(b)) if a == b)
}

const FIRST: usize = 4096;
/// Stands in place of the header while the rest is written. No boot loader starts it, and the
/// first stage knows by it that the writing was ours.
const TORN: &[u8] = b"FAVOROS IS WRITING ITS BOOT IMAGE";

/// What is written to: a partition, or a test.
pub(crate) trait Disk: Read + Write + Seek {
    /// Everything written is on the disk, and what is read next comes from there.
    fn settle(&mut self) -> io::Result<()>;
}

impl Disk for File {
    fn settle(&mut self) -> io::Result<()> {
        self.sync_all()?;
        // SAFETY: only drops clean pages of this file, so that the disk itself is read.
        unsafe { libc::posix_fadvise(self.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        Ok(())
    }
}

/// The header goes last: an interrupted writing leaves something the boot loader refuses, not a
/// kernel cut in half.
fn put(disk: &mut dyn Disk, image: &[u8], end: &[u8]) -> io::Result<()> {
    let (first, rest) = image.split_at(FIRST.min(image.len()));
    let mut torn = vec![0u8; first.len()];
    let n = TORN.len().min(torn.len());
    torn[..n].copy_from_slice(&TORN[..n]);
    disk.seek(SeekFrom::Start(0))?;
    disk.write_all(&torn)?;
    disk.settle()?;
    disk.write_all(rest)?;
    let at_end = -i64::try_from(end.len()).unwrap_or(0);
    disk.seek(SeekFrom::End(at_end))?;
    disk.write_all(end)?;
    disk.settle()?;
    disk.seek(SeekFrom::Start(0))?;
    disk.write_all(first)?;
    disk.settle()?;
    disk.seek(SeekFrom::Start(0))?;
    let mut there = vec![0u8; 1 << 20];
    for part in image.chunks(there.len()) {
        disk.read_exact(&mut there[..part.len()])?;
        if there[..part.len()] != *part {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "it reads back differently"));
        }
    }
    disk.seek(SeekFrom::End(at_end))?;
    let mut last = vec![0u8; end.len()];
    disk.read_exact(&mut last)?;
    if last != end {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "its end reads back differently"));
    }
    Ok(())
}

/// What goes to one partition: from its start, and to its end.
struct Part<D> {
    disk: D,
    image: Vec<u8>,
    end: Vec<u8>,
}

/// The first disk has the kernel: it is marked before the others change and gets its header when
/// they are done, so the boot loader never starts half of a set.
fn put_all<D: Disk>(parts: &mut [Part<D>]) -> io::Result<()> {
    let Some((first, rest)) = parts.split_first_mut() else { return Ok(()) };
    if !rest.is_empty() {
        first.disk.seek(SeekFrom::Start(0))?;
        first.disk.write_all(TORN)?;
        first.disk.settle()?;
        for p in rest {
            put(&mut p.disk, &p.image, &p.end)?;
        }
    }
    put(&mut first.disk, &first.image, &first.end)
}

/// Puts every image on its disk, or on all of them what was there before when one does not work out.
fn replace<D: Disk>(parts: &mut [Part<D>]) -> Result<(), String> {
    let say = |e: io::Error| format!("boot partition: {e}");
    // In memory before the first byte changes: only then is there a way back.
    let mut before = Vec::new();
    for p in &mut *parts {
        if p.disk.seek(SeekFrom::End(0)).map_err(say)? < (p.image.len() + p.end.len()) as u64 {
            return Err("the boot image is larger than its partition".into());
        }
        let (mut image, mut end) = (vec![0u8; p.image.len()], vec![0u8; p.end.len()]);
        p.disk.seek(SeekFrom::Start(0)).and_then(|_| p.disk.read_exact(&mut image)).map_err(say)?;
        p.disk.seek(SeekFrom::End(-(end.len() as i64))).and_then(|_| p.disk.read_exact(&mut end)).map_err(say)?;
        before.push((image, end));
    }
    let Err(e) = put_all(parts) else { return Ok(()) };
    for (p, (image, end)) in parts.iter_mut().zip(before) {
        (p.image, p.end) = (image, end);
    }
    let back = (0..3).any(|_| put_all(parts).is_ok());
    Err(format!("{}; {}", say(e), if back { "what was there before is back" } else { "what was there before could not be put back" }))
}

fn open(partition: &Path) -> Result<File, String> {
    OpenOptions::new().read(true).write(true).open(partition).map_err(|e| format!("boot partition: {e}"))
}

/// Writes images to their partitions, the one with the kernel first, and reads them back from the
/// disk. After an error all partitions are as they were.
pub fn write(set: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    if !set.first().is_some_and(|(image, _)| ours(image)) {
        return Err("not a boot image of an installed FavorOS".into());
    }
    let mut parts = Vec::new();
    for (image, partition) in set {
        let whole = fs::read(image).map_err(|e| format!("boot image: {e}"))?;
        parts.push(with_record(whole, &image.with_extension("avb"), open(partition)?)?);
    }
    replace(&mut parts)
}

/// Puts back what copies of whole partitions hold, the records at their ends with it. After an
/// error the partitions are as they were.
pub fn restore(set: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    if !set.first().is_some_and(|(copy, _)| ours(copy)) {
        return Err("not a boot image of an installed FavorOS".into());
    }
    let mut parts = Vec::new();
    for (copy, partition) in set {
        let image = fs::read(copy).map_err(|e| format!("boot image: {e}"))?;
        let mut disk = open(partition)?;
        if disk.seek(SeekFrom::End(0)).map_err(|e| format!("boot partition: {e}"))? != image.len() as u64 {
            return Err("the copy is of a boot partition of another size".into());
        }
        parts.push(Part { disk, image, end: Vec::new() });
    }
    replace(&mut parts)
}

fn with_record(mut image: Vec<u8>, record: &Path, disk: File) -> Result<Part<File>, String> {
    if image.len() < FIRST {
        return Err("the boot image is cut short".into());
    }
    let end = match fs::read(record) {
        Ok(record) => add_record(&mut image, record)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("record of the boot image: {e}")),
    };
    Ok(Part { disk, image, end })
}

/// The image with everything inside, told to open the recovery, for the recovery partition.
pub fn write_recovery(image: &Path, partition: &Path) -> Result<(), String> {
    let mut whole = fs::read(image).map_err(|e| format!("boot image: {e}"))?;
    if !ours(image) || whole.len() < FIRST || whole[40] != 2 {
        return Err("not a boot image of an installed FavorOS with everything inside".into());
    }
    // The checksum in the header is of what follows it.
    let end = whole[64..576].iter().position(|b| *b == 0).unwrap_or(512);
    if end + 1 + RECOVERY.len() >= 512 {
        return Err("no room on the command line of the boot image".into());
    }
    whole[64 + end] = b' ';
    whole[65 + end..65 + end + RECOVERY.len()].copy_from_slice(RECOVERY.as_bytes());
    replace(&mut [with_record(whole, &image.with_file_name("recovery.avb"), open(partition)?)?])
}

const FOOTER: usize = 64;

/// Boot loaders that verify every partition look at its end for a record of the image, and refuse
/// the whole slot, unlocked too, when the maker's one is left there and leads into our image
/// (os-builder/arm64/avb.py makes the record). Puts it after the image, gives what goes to the end
/// of the partition.
fn add_record(whole: &mut Vec<u8>, mut record: Vec<u8>) -> Result<Vec<u8>, String> {
    let at = whole.len().next_multiple_of(4096);
    let footer = record.split_off(record.len().saturating_sub(FOOTER));
    let number = |r: std::ops::Range<usize>| footer.get(r).and_then(|b| b.try_into().ok()).map(u64::from_be_bytes);
    if !footer.starts_with(b"AVBf") || !record.starts_with(b"AVB0") || number(12..20) != Some(whole.len() as u64) || number(20..28) != Some(at as u64) {
        return Err("the record of the boot image is of another image".into());
    }
    whole.resize(at, 0);
    whole.append(&mut record);
    Ok(footer)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_slot_comes_from_the_partition_table_when_the_loader_tells_none() {
        let d = tempfile::tempdir().unwrap();
        let (sys, dev) = (d.path().join("class"), d.path().join("dev"));
        let disk = d.path().join("block/sda");
        fs::create_dir_all(disk.join("queue")).unwrap();
        fs::create_dir_all(&sys).unwrap();
        fs::create_dir_all(&dev).unwrap();
        fs::write(disk.join("queue/logical_block_size"), "4096\n").unwrap();
        for (n, name) in [(3, "boot_a"), (7, "boot_b")] {
            let p = disk.join(format!("sda{n}"));
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("uevent"), format!("MAJOR=8\nPARTN={n}\nPARTNAME={name}\n")).unwrap();
            std::os::unix::fs::symlink(&p, sys.join(format!("sda{n}"))).unwrap();
        }
        let table = |a: bool, b: bool| {
            let mut t = vec![0u8; 4 * 4096];
            t[4096..4104].copy_from_slice(b"EFI PART");
            t[4096 + 72..4096 + 80].copy_from_slice(&2u64.to_le_bytes());
            t[4096 + 84..4096 + 88].copy_from_slice(&128u32.to_le_bytes());
            for (n, on) in [(3usize, a), (7, b)] {
                t[2 * 4096 + (n - 1) * 128 + 48 + 6] = if on { 0x04 } else { 0x40 };
            }
            fs::write(dev.join("sda"), t).unwrap();
        };
        table(true, false);
        assert_eq!(active_slot(&sys, &dev), Some("_a"));
        table(false, true);
        assert_eq!(active_slot(&sys, &dev), Some("_b"));
        table(true, true);
        assert_eq!(active_slot(&sys, &dev), None);
        table(false, false);
        assert_eq!(active_slot(&sys, &dev), None);
        fs::write(dev.join("sda"), vec![0u8; 4 * 4096]).unwrap();
        assert_eq!(active_slot(&sys, &dev), None);
    }

    use super::*;

    const CUPID: &str = "# a phone\nname = \"Xiaomi 12\"\ncompatible = \"xiaomi,cupid\"\nsystem = \"userdata\"\nboot = \"boot\"\nrecovery = \"recovery\"\n";

    fn image(cmdline: &str, body: usize) -> Vec<u8> {
        let mut v = vec![0u8; 4096];
        v[..8].copy_from_slice(b"ANDROID!");
        v[40] = 2;
        let (a, b) = cmdline.as_bytes().split_at(cmdline.len().min(512));
        v[64..64 + a.len()].copy_from_slice(a);
        v[608..608 + b.len()].copy_from_slice(b);
        v.extend((0..body).map(|i| (i % 251) as u8));
        v
    }

    #[test]
    fn a_board_says_which_partitions_are_its_own() {
        let b = Board::parse(CUPID).unwrap();
        assert_eq!((b.system.as_str(), b.boot.as_str(), b.recovery.as_str()), ("userdata", "boot", "recovery"));
        assert!(Board::parse(&CUPID.replace("recovery = \"recovery\"\n", "")).unwrap().recovery.is_empty());
        for wrong in [CUPID.replace("userdata", ""), CUPID.replace("\"boot\"", "\"../sda\""), CUPID.replace("system", "sistem"), format!("{CUPID}extra = 1\n")] {
            assert!(Board::parse(&wrong).is_err(), "{wrong}");
        }
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("cupid")).unwrap();
        fs::write(d.path().join("cupid/board.toml"), CUPID).unwrap();
        assert!(Board::of_this_device(d.path(), &["xiaomi,cupid".into(), "qcom,sm8450".into()]).is_some());
        assert!(Board::of_this_device(d.path(), &["xiaomi,zeus".into(), "qcom,sm8450".into()]).is_none());
    }

    #[test]
    fn a_board_may_need_several_partitions() {
        let text = CUPID.replace("recovery = \"recovery\"", "with = \"init_boot vendor_boot\"");
        assert_eq!(Board::parse(&text).unwrap().parts(), ["boot", "init_boot", "vendor_boot"]);
        assert_eq!(Board::parse(CUPID).unwrap().parts(), ["boot"]);
        assert!(Board::parse(&text.replace("init_boot", "../sda")).is_err());
        assert!(Board::parse(&format!("{CUPID}with = \"vendor_boot\"\n")).is_err());
    }

    #[test]
    fn the_slot_is_also_found_in_the_boot_configuration() {
        let w = words("androidboot.hardware = \"qcom\"\nandroidboot.slot_suffix = \"_a\"\nkernel.x = 1\nandroidboot.list = \"a\", \"b\"\n");
        assert_eq!(w, "androidboot.hardware=qcom androidboot.slot_suffix=_a");
        assert_eq!(slot(&w), Some("_a"));
    }

    #[test]
    fn a_set_is_written_together() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        let mut kernel = vec![0u8; 9000];
        kernel[..8].copy_from_slice(b"ANDROID!");
        kernel[40] = 4;
        let line = b"favoros.installed=name:userdata favoros.set=1";
        kernel[44..44 + line.len()].copy_from_slice(line);
        fs::write(p("boot.img"), &kernel).unwrap();
        fs::write(p("vendor.img"), vec![5u8; 20_000]).unwrap();
        fs::write(p("a"), vec![7u8; 1 << 20]).unwrap();
        fs::write(p("b"), vec![8u8; 1 << 20]).unwrap();
        let set = [(p("boot.img"), p("a")), (p("vendor.img"), p("b"))];
        write(&set).unwrap();
        assert!(ours(&p("a")) && same_head(&p("boot.img"), &p("a")) && same(&p("vendor.img"), &p("b")).unwrap());
        assert!(write_recovery(&p("boot.img"), &p("a")).is_err(), "not one with everything inside");
        // One that does not fit: neither changes.
        let (a, b) = (fs::read(p("a")).unwrap(), fs::read(p("b")).unwrap());
        fs::write(p("vendor.img"), vec![6u8; 2 << 20]).unwrap();
        assert!(write(&set).is_err());
        assert!(fs::read(p("a")).unwrap() == a && fs::read(p("b")).unwrap() == b);
        fs::write(p("copy"), &a).unwrap();
        fs::write(p("short"), &b[1..]).unwrap();
        assert!(restore(&[(p("copy"), p("a")), (p("short"), p("b"))]).is_err());
        assert!(fs::read(p("b")).unwrap() == b);
    }

    #[test]
    fn a_set_that_fails_midway_comes_back_whole() {
        let old = [vec![1u8; 300_000], vec![2u8; 300_000], vec![3u8; 300_000]];
        let set = |bad: usize, at: usize, for_good: bool| -> Vec<Part<Failing>> {
            old.iter().enumerate().map(|(i, o)| Part {
                disk: Failing { data: io::Cursor::new(o.clone()), writes: 0, fails_at: if i == bad { at } else { usize::MAX }, for_good, lies: false },
                image: vec![9 + i as u8; 250_000],
                end: END.to_vec(),
            }).collect()
        };
        let mut whole = set(9, 0, false);
        replace(&mut whole).unwrap();
        let writes: Vec<usize> = whole.iter().map(|p| p.disk.writes).collect();
        for (bad, n) in writes.into_iter().enumerate() {
            for at in 1..=n {
                let mut s = set(bad, at, false);
                assert!(replace(&mut s).unwrap_err().ends_with("is back"), "{bad} {at}");
                assert!(s.iter().zip(&old).all(|(p, o)| p.disk.data.get_ref() == o), "{bad} {at}");
            }
        }
        // One is gone for good: the kernel's stays marked, so nothing half starts.
        let mut s = set(2, 2, true);
        assert!(replace(&mut s).unwrap_err().ends_with("could not be put back"));
        assert!(s[0].disk.data.get_ref().starts_with(TORN));
    }

    #[test]
    fn a_start_that_only_looks_says_so() {
        assert!(only_looks("quiet favoros.installed=name:userdata favoros.look androidboot.slot_suffix=_a"));
        assert!(!only_looks("quiet favoros.installed=name:userdata"));
    }

    #[test]
    fn a_partition_is_found_by_its_whole_name_only() {
        let d = tempfile::tempdir().unwrap();
        for (dev, name) in [("sda38", "userdata"), ("sde14", "boot_a"), ("sde40", "vendor_boot_a"), ("sdb1", "xbl"), ("sdc1", "xbl")] {
            fs::create_dir(d.path().join(dev)).unwrap();
            fs::write(d.path().join(dev).join("uevent"), format!("DEVNAME={dev}\nPARTNAME={name}\n")).unwrap();
        }
        assert_eq!(partition(d.path(), "boot_a").as_deref(), Some("sde14"));
        assert_eq!(partition(d.path(), "boot"), None);
        assert_eq!(partition(d.path(), "xbl"), None, "two of a name");
        assert_eq!(slot("a androidboot.slot_suffix=_a b"), Some("_a"));
        assert_eq!(slot("androidboot.slot_suffix=_c"), None);
        assert_eq!(slot(""), None);
    }

    #[test]
    fn the_boot_image_is_written_whole_and_read_back() {
        let d = tempfile::tempdir().unwrap();
        let (img, part) = (d.path().join("boot.img"), d.path().join("part"));
        let long = format!("{}favoros.installed=name:userdata", "x=y ".repeat(140));
        fs::write(&img, image(&long, 3 << 20)).unwrap();
        fs::write(&part, vec![7u8; 8 << 20]).unwrap();
        assert!(ours(&img) && !ours(&part));
        assert!(!same(&img, &part).unwrap());
        write(&[(img.clone(), part.clone())]).unwrap();
        assert!(same(&img, &part).unwrap() && ours(&part));
        assert_eq!(fs::metadata(&part).unwrap().len(), 8 << 20);
        // The recovery partition gets the same image with a word more.
        assert!(write_recovery(&img, &part).is_err(), "no room");
        fs::write(&img, image("a=b favoros.installed=name:userdata", 2 << 20)).unwrap();
        write_recovery(&img, &part).unwrap();
        assert_eq!(command_line(&head(&part).unwrap()).as_deref(), Some("a=b favoros.installed=name:userdata favoros.recovery"));
        assert!(holds_recovery(&part) && !holds_recovery(&img));
        assert!(!same(&img, &part).unwrap() && fs::read(&part).unwrap()[4096..2 << 20] == fs::read(&img).unwrap()[4096..2 << 20]);
        // Another system's image, or one that does not fit, changes nothing.
        let before = fs::read(&part).unwrap();
        // A copy of the whole partition goes back as it is, onto one of the same size.
        let copy = d.path().join("copy");
        fs::write(&copy, &before).unwrap();
        fs::write(&part, vec![7u8; 8 << 20]).unwrap();
        restore(&[(copy.clone(), part.clone())]).unwrap();
        assert_eq!(fs::read(&part).unwrap(), before);
        fs::write(&copy, &before[..7 << 20]).unwrap();
        assert!(restore(&[(copy.clone(), part.clone())]).is_err());
        fs::write(&img, image("androidboot.x=1", 100)).unwrap();
        assert!(write(&[(img.clone(), part.clone())]).is_err());
        fs::write(&img, image("favoros.installed=name:userdata", 9 << 20)).unwrap();
        assert!(write(&[(img.clone(), part.clone())]).is_err());
        assert_eq!(fs::read(&part).unwrap(), before);
    }

    /// A disk that fails at its Nth writing, that time only or from then on.
    struct Failing {
        data: io::Cursor<Vec<u8>>,
        writes: usize,
        fails_at: usize,
        for_good: bool,
        /// It says that it wrote, and did not.
        lies: bool,
    }

    impl Read for Failing {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.data.read(b)
        }
    }

    impl Seek for Failing {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.data.seek(to)
        }
    }

    impl Write for Failing {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            // In pieces, as a disk takes them.
            let b = &b[..b.len().min(100_000)];
            self.writes += 1;
            if self.writes == self.fails_at || (self.for_good && self.writes > self.fails_at) {
                if self.lies {
                    let n = self.data.position() + b.len() as u64;
                    self.data.set_position(n);
                    return Ok(b.len());
                }
                return Err(io::Error::other("the disk is gone"));
            }
            self.data.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Disk for Failing {
        fn settle(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    const END: &[u8] = b"the end of the partition";

    #[test]
    fn the_record_for_a_verifying_boot_loader_goes_along() {
        let d = tempfile::tempdir().unwrap();
        let (img, part) = (d.path().join("boot.img"), d.path().join("part"));
        let made = image("favoros.installed=name:userdata", 10_000);
        let at = made.len().next_multiple_of(4096);
        let mut footer = [&b"AVBf"[..], &[0; 8], &(made.len() as u64).to_be_bytes(), &(at as u64).to_be_bytes(), &[0, 0, 0, 0, 0, 0, 16, 0]].concat();
        footer.resize(FOOTER, 0);
        let mut record = b"AVB0".to_vec();
        record.resize(4096, 9);
        fs::write(&img, &made).unwrap();
        fs::write(d.path().join("recovery.avb"), [&record[..], &footer].concat()).unwrap();
        fs::write(&part, vec![7u8; 1 << 20]).unwrap();
        // One record for one use of the image.
        write(&[(img.clone(), part.clone())]).unwrap();
        assert_eq!(fs::read(&part).unwrap()[at..], vec![7u8; (1 << 20) - at]);
        write_recovery(&img, &part).unwrap();
        let there = fs::read(&part).unwrap();
        assert!(there[at..at + 4096] == record[..] && there[(1 << 20) - FOOTER..] == footer[..]);
        // The record of another image is not written.
        fs::write(&img, image("favoros.installed=name:userdata", 20_000)).unwrap();
        assert!(write_recovery(&img, &part).is_err());
        assert!(fs::read(&part).unwrap() == there);
    }

    #[test]
    fn a_writing_that_fails_midway_leaves_what_was_there() {
        let (new, old) = (image("favoros.installed=name:userdata b", 1 << 20), image("favoros.installed=name:userdata a", 3 << 20));
        let old: Vec<u8> = old.iter().enumerate().map(|(i, b)| if i < FIRST { *b } else { !b }).collect();
        let disk = |fails_at, for_good, lies| Part { disk: Failing { data: io::Cursor::new(old.clone()), writes: 0, fails_at, for_good, lies }, image: new.clone(), end: END.to_vec() };
        let mut whole = disk(usize::MAX, false, false);
        replace(std::slice::from_mut(&mut whole)).unwrap();
        let writes = whole.disk.writes;
        let (all, tail) = whole.disk.data.get_ref().split_at(old.len() - END.len());
        assert!(writes > 10 && all[..new.len()] == new[..] && all[new.len()..] == old[new.len()..all.len()] && tail == END);
        for at in 1..=writes {
            for lies in [false, true] {
                let mut d = disk(at, false, lies);
                let e = replace(std::slice::from_mut(&mut d));
                // Only the marker may be lost without harm: the header replaces it.
                if !(lies && at == 1) {
                    assert!(e.unwrap_err().ends_with("is back"), "writing {at}");
                    assert!(*d.disk.data.get_ref() == old, "writing {at}");
                }
            }
        }
        // A disk that is gone for good, or a power cut: the marker says whose work it was.
        let mut d = disk(5, true, false);
        assert!(replace(std::slice::from_mut(&mut d)).unwrap_err().ends_with("could not be put back"));
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        fs::write(&part, d.disk.data.get_ref()).unwrap();
        assert!(!ours(&part) && ours_or_torn(&part));
        fs::write(&part, vec![0u8; 8192]).unwrap();
        assert!(!ours_or_torn(&part), "an empty partition is not ours");
        fs::write(&part, image("androidboot.x=1", 100)).unwrap();
        assert!(!ours_or_torn(&part), "nor is Android's");
    }
}
