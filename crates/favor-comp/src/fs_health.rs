//! File system health watcher.
//!
//! A background thread of `favor-comp` (root) that notices damaged file systems and failing
//! reads, so the user can repair them before data is lost:
//! - follows the kernel log (`/dev/kmsg`, from the start of the boot) for file system errors
//!   (ext4, FAT, exFAT, btrfs, XFS, NTFS) and for read errors of the drive itself;
//! - on start and every few hours reads the superblock of every ext2/3/4 file system
//!   (`tune2fs -l`), which keeps an error count and the "with errors" state across reboots,
//!   also for file systems that are not mounted.
//!
//! Each problem is reported once per device and kind per boot; a repair from Settings
//! (`/run/favor-fs-health/cleared`) lets the same device be reported again later.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use smithay::reexports::calloop::channel as calloop_channel;
use tracing::{debug, warn};

/// Where Settings writes the devices it repaired (one `/dev/…` path per line).
pub const CLEARED_FILE: &str = "/run/favor-fs-health/cleared";

const SUPERBLOCK_INTERVAL: Duration = Duration::from_secs(4 * 3600);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FsProblemKind {
    /// The file system has errors: it needs a check (`fsck`).
    FileSystem,
    /// The drive could not read some data back.
    Media,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsProblem {
    pub kind: FsProblemKind,
    /// `/dev/sdb1`, `/dev/md127`, `/dev/sdc`.
    pub device: String,
    /// Label or mount point, for the message (may be empty).
    pub place: String,
}

#[derive(Debug)]
pub struct FsHealthHandle {
    running: Arc<AtomicBool>,
}

impl Drop for FsHealthHandle {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

impl FsHealthHandle {
    pub fn spawn() -> (Self, calloop_channel::Channel<FsProblem>) {
        let (tx, rx) = calloop_channel::channel::<FsProblem>();
        let running = Arc::new(AtomicBool::new(true));
        let reported: Arc<Mutex<HashSet<(FsProblemKind, String)>>> = Arc::default();

        {
            let (tx, running, reported) = (tx.clone(), running.clone(), reported.clone());
            if let Err(err) = thread::Builder::new()
                .name("favor-fs-kmsg".into())
                .spawn(move || follow_kmsg(tx, running, reported))
            {
                warn!(%err, "fs-health: cannot start the kernel log watcher");
            }
        }
        {
            let flag = running.clone();
            if let Err(err) = thread::Builder::new()
                .name("favor-fs-super".into())
                .spawn(move || {
                    // Let the session settle first.
                    sleep_while(&flag, Duration::from_secs(45));
                    while flag.load(Ordering::SeqCst) {
                        take_cleared(&reported);
                        for p in scan_ext_superblocks() {
                            report(&tx, &reported, p);
                        }
                        sleep_while(&flag, SUPERBLOCK_INTERVAL);
                    }
                })
            {
                warn!(%err, "fs-health: cannot start the superblock watcher");
            }
        }
        (Self { running }, rx)
    }
}

fn sleep_while(flag: &AtomicBool, total: Duration) {
    let step = Duration::from_secs(5);
    let mut left = total;
    while flag.load(Ordering::SeqCst) && !left.is_zero() {
        let d = left.min(step);
        thread::sleep(d);
        left -= d;
    }
}

/// Forgets devices Settings has repaired, so new errors on them are reported again.
fn take_cleared(reported: &Mutex<HashSet<(FsProblemKind, String)>>) {
    let Ok(text) = fs::read_to_string(CLEARED_FILE) else { return };
    let _ = fs::remove_file(CLEARED_FILE);
    if let Ok(mut set) = reported.lock() {
        for dev in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            set.retain(|(_, d)| d != dev);
        }
    }
}

fn report(tx: &calloop_channel::Sender<FsProblem>, reported: &Mutex<HashSet<(FsProblemKind, String)>>, mut p: FsProblem) {
    let Ok(mut set) = reported.lock() else { return };
    if !set.insert((p.kind.clone(), p.device.clone())) {
        return;
    }
    drop(set);
    // An Android device checks its own partitions, and a repair from here could break it.
    if p.kind == FsProblemKind::FileSystem && favor_fileops::firmware::is_firmware(&p.device) {
        debug!(device = %p.device, "fs-health: left to the Android device");
        return;
    }
    if p.place.is_empty() {
        p.place = place_of(&p.device);
    }
    warn!(device = %p.device, kind = ?p.kind, "fs-health: problem found");
    let _ = tx.send(p);
}

fn follow_kmsg(
    tx: calloop_channel::Sender<FsProblem>,
    running: Arc<AtomicBool>,
    reported: Arc<Mutex<HashSet<(FsProblemKind, String)>>>,
) {
    // Reading /dev/kmsg starts at the oldest record still in the buffer, then blocks for new ones.
    let file = match fs::File::open("/dev/kmsg") {
        Ok(f) => f,
        Err(err) => {
            warn!(%err, "fs-health: /dev/kmsg unavailable");
            return;
        }
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    while running.load(Ordering::SeqCst) {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => thread::sleep(Duration::from_secs(1)),
            Ok(_) => {
                take_cleared(&reported);
                let text = String::from_utf8_lossy(&line);
                // "prio,seq,usec,flags;message"
                let msg = text.split_once(';').map(|(_, m)| m).unwrap_or(&text).trim_end();
                if let Some(p) = parse_kernel_line(msg) {
                    report(&tx, &reported, p);
                }
            }
            // EPIPE: records were overwritten before we read them; just go on.
            Err(err) if err.raw_os_error() == Some(32) => continue,
            Err(err) => {
                debug!(%err, "fs-health: kmsg read failed");
                thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

/// The device name between `start` and the first of `ends` in `msg`.
fn dev_between<'a>(msg: &'a str, start: &str, ends: &[char]) -> Option<&'a str> {
    let rest = &msg[msg.find(start)? + start.len()..];
    let end = rest.find(|c: char| ends.contains(&c)).unwrap_or(rest.len());
    let dev = rest[..end].trim();
    (!dev.is_empty() && dev.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))).then_some(dev)
}

fn fs_problem(dev: &str) -> Option<FsProblem> {
    // Loop devices are images the user mounted on purpose (and the system squashfs).
    if dev.starts_with("loop") || dev.starts_with("zram") || dev.starts_with("ram") {
        return None;
    }
    Some(FsProblem { kind: FsProblemKind::FileSystem, device: format!("/dev/{dev}"), place: String::new() })
}

/// Recognises a kernel message about a damaged file system or a failed read.
pub fn parse_kernel_line(msg: &str) -> Option<FsProblem> {
    // ext4: "EXT4-fs error (device sdb1): …", "EXT4-fs (sdb1): error count since last fsck: 3",
    // "EXT4-fs (sdb1): Remounting filesystem read-only", "… bitmap checksum …", "corrupted".
    if msg.starts_with("EXT4-fs error (device ") || msg.starts_with("EXT3-fs error (device ") || msg.starts_with("EXT2-fs error (device ") {
        return fs_problem(dev_between(msg, "(device ", &[')'])?);
    }
    if msg.starts_with("EXT4-fs (") {
        let dev = dev_between(msg, "EXT4-fs (", &[')'])?;
        let low = msg.to_ascii_lowercase();
        if low.contains("error count since last fsck")
            || low.contains("remounting filesystem read-only")
            || low.contains("warning: mounting fs with errors")
            || low.contains("checksum")
            || low.contains("corrupt")
        {
            return fs_problem(dev);
        }
        return None;
    }
    // FAT / exFAT: "FAT-fs (sdc1): error, …", "FAT-fs (sdc1): Filesystem has been set read-only".
    for tag in ["FAT-fs (", "exFAT-fs ("] {
        if msg.starts_with(tag) {
            let low = msg.to_ascii_lowercase();
            if low.contains("error") || low.contains("set read-only") || low.contains("corrupt") {
                return fs_problem(dev_between(msg, tag, &[')'])?);
            }
            return None;
        }
    }
    // btrfs: "BTRFS error (device sdb1): …", "BTRFS warning (device sdb1): csum failed …".
    if msg.starts_with("BTRFS error (device ") || (msg.starts_with("BTRFS warning (device ") && msg.contains("csum failed")) {
        let dev = dev_between(msg, "(device ", &[')', ' '])?;
        return fs_problem(dev);
    }
    // XFS: "XFS (sdb1): Corruption detected …", "XFS (sdb1): Metadata corruption …".
    if msg.starts_with("XFS (") && (msg.contains("orruption") || msg.contains("Filesystem has been shut down")) {
        return fs_problem(dev_between(msg, "XFS (", &[')'])?);
    }
    // ntfs3 driver: "ntfs3(sdb1): … error …" / "… volume is dirty …".
    if msg.starts_with("ntfs3(") && (msg.contains("error") || msg.contains("dirty") || msg.contains("corrupt")) {
        return fs_problem(dev_between(msg, "ntfs3(", &[')'])?);
    }
    // The drive itself: "I/O error, dev sdb, sector 7488 op 0x0:(READ) …" with a medium error,
    // and "Buffer I/O error on dev sdb1, logical block …".
    if let Some(dev) = msg.strip_prefix("I/O error, dev ").and_then(|r| r.split(|c| c == ',' || c == ' ').next()) {
        if msg.contains("(READ)") && !dev.starts_with("loop") && !dev.starts_with("sr") && !dev.is_empty() {
            return Some(FsProblem { kind: FsProblemKind::Media, device: format!("/dev/{dev}"), place: String::new() });
        }
        return None;
    }
    if let Some(rest) = msg.strip_prefix("Buffer I/O error on dev ") {
        let dev = rest.split(',').next().unwrap_or("").trim();
        if !dev.is_empty() && !dev.starts_with("loop") && !dev.starts_with("sr") {
            return Some(FsProblem { kind: FsProblemKind::Media, device: format!("/dev/{dev}"), place: String::new() });
        }
    }
    None
}

/// Every ext2/3/4 file system whose superblock says it has errors.
fn scan_ext_superblocks() -> Vec<FsProblem> {
    let Ok(out) = Command::new("lsblk").args(["-rno", "PATH,FSTYPE"]).output() else { return Vec::new() };
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut it = line.split_whitespace();
        let (Some(dev), Some(fs)) = (it.next(), it.next()) else { continue };
        if !matches!(fs, "ext2" | "ext3" | "ext4") || dev.starts_with("/dev/loop") {
            continue;
        }
        let Ok(o) = Command::new("tune2fs").args(["-l", dev]).output() else { continue };
        if superblock_has_errors(&String::from_utf8_lossy(&o.stdout)) {
            found.push(FsProblem { kind: FsProblemKind::FileSystem, device: dev.to_string(), place: String::new() });
        }
    }
    found
}

/// `tune2fs -l` output: "Filesystem state: clean with errors" or "FS Error count: N" (N > 0).
pub fn superblock_has_errors(text: &str) -> bool {
    text.lines().any(|l| {
        let l = l.trim();
        (l.starts_with("Filesystem state:") && l.contains("error"))
            || l
                .strip_prefix("FS Error count:")
                .and_then(|n| n.trim().parse::<u64>().ok())
                .is_some_and(|n| n > 0)
    })
}

/// A short human name for the device: its label or where it is mounted.
fn place_of(device: &str) -> String {
    let Ok(out) = Command::new("lsblk").args(["-no", "LABEL,MOUNTPOINT", device]).output() else { return String::new() };
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next().unwrap_or("").trim();
    if !first.is_empty() {
        return first.split_whitespace().next().unwrap_or("").to_string();
    }
    // A whole drive: its model.
    let name = Path::new(device).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    fs::read_to_string(format!("/sys/block/{name}/device/model")).map(|m| m.trim().to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fsp(d: &str) -> Option<FsProblem> {
        Some(FsProblem { kind: FsProblemKind::FileSystem, device: d.into(), place: String::new() })
    }

    #[test]
    fn kernel_lines() {
        assert_eq!(parse_kernel_line("EXT4-fs error (device sdb1): ext4_validate_block_bitmap:390: comm x: bg 3: bad block bitmap checksum"), fsp("/dev/sdb1"));
        assert_eq!(parse_kernel_line("EXT4-fs (md127): error count since last fsck: 12"), fsp("/dev/md127"));
        assert_eq!(parse_kernel_line("EXT4-fs (sda1): mounted filesystem 1234 r/w with ordered data mode."), None);
        assert_eq!(parse_kernel_line("FAT-fs (sdc1): error, fat_get_cluster: invalid cluster chain"), fsp("/dev/sdc1"));
        assert_eq!(parse_kernel_line("FAT-fs (sdc1): Volume was not properly unmounted. Some data may be corrupt. Please run fsck."), fsp("/dev/sdc1"));
        assert_eq!(parse_kernel_line("BTRFS error (device nvme0n1p3): bdev /dev/nvme0n1p3 errs: wr 0, rd 0, flush 0, corrupt 1, gen 0"), fsp("/dev/nvme0n1p3"));
        assert_eq!(parse_kernel_line("XFS (sdd1): Metadata corruption detected at xfs_inode_buf_verify"), fsp("/dev/sdd1"));
        assert_eq!(
            parse_kernel_line("I/O error, dev sdb, sector 7488 op 0x0:(READ) flags 0x0 phys_seg 88 prio class 3"),
            Some(FsProblem { kind: FsProblemKind::Media, device: "/dev/sdb".into(), place: String::new() })
        );
        assert_eq!(parse_kernel_line("I/O error, dev loop3, sector 0 op 0x0:(READ) flags 0x0"), None);
        assert_eq!(parse_kernel_line("I/O error, dev sr0, sector 0 op 0x0:(READ) flags 0x0"), None);
        assert_eq!(parse_kernel_line("EXT4-fs error (device loop1): oops"), None);
        assert_eq!(parse_kernel_line("usb 1-2: new high-speed USB device"), None);
    }

    #[test]
    fn superblock() {
        assert!(superblock_has_errors("Filesystem state:         clean with errors\n"));
        assert!(superblock_has_errors("Filesystem state:         clean\nFS Error count:           3\n"));
        assert!(!superblock_has_errors("Filesystem state:         clean\n"));
        assert!(!superblock_has_errors("FS Error count:           0\n"));
    }
}
