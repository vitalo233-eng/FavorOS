//! Systems and room on sticks and memory cards.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use favor_sys::phone_boot::Board;

use crate::disk::{self, Device, IMAGE, LABEL};

/// Drivers, one a line, without which the device sees no stick: they start the processor that
/// looks after its USB socket.
const DRIVERS: &str = "/etc/favor-rescue/usb-modules";
const SYS: &str = "/sys/class/block";
/// The first stage reads here what is to start (favor-init, rescue.rs).
const CHOSEN: &str = "/run/start-from";

/// A system of FavorOS that is not in the memory of the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    /// The partition, below `/dev`.
    pub node: String,
    pub id: String,
    pub version: String,
    /// What the drive calls itself.
    pub name: String,
}

/// A whole stick or card, for an installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    pub node: String,
    pub name: String,
    pub size: u64,
    /// There is a file system of ours on it, with files that can stay.
    pub ours: bool,
}

/// Where a system is put.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Target {
    #[default]
    Inside,
    Drive(String),
}

/// Sticks are opened by one at a time: a look closes a drive for writing for a moment.
static HANDS: Mutex<()> = Mutex::new(());
static AGAIN: AtomicBool = AtomicBool::new(false);

pub fn hands() -> MutexGuard<'static, ()> {
    HANDS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Before the program ends: nobody opens a drive any more, and none stays closed for writing. A
/// drive that does not answer does not hold the start for long.
pub fn end() {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        match HANDS.try_lock() {
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            held => return std::mem::forget(held),
        }
    }
}

/// Something was written: the next look does not wait for a drive to come or go.
pub fn look_again() {
    AGAIN.store(true, Ordering::SeqCst);
}

/// The disk a partition is on; a disk without partitions is itself.
pub fn disk_of(sys: &Path, node: &str) -> String {
    let at = fs::canonicalize(sys.join(node)).unwrap_or_default();
    let disk = if at.join("partition").exists() { at.parent().and_then(Path::file_name) } else { None };
    disk.map_or_else(|| node.to_string(), |d| d.to_string_lossy().into_owned())
}

fn names(sys: &Path) -> Vec<String> {
    fs::read_dir(sys).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

fn partition_name(sys: &Path, node: &str) -> Option<String> {
    let text = fs::read_to_string(sys.join(node).join("uevent")).ok()?;
    text.lines().find_map(|l| l.strip_prefix("PARTNAME=")).map(String::from)
}

/// Whether the device itself lives on this disk: memory soldered in shows up like a card, and
/// nothing here may ever take it for one.
fn is_of_the_device(sys: &Path, board: &Board, disk: &str) -> bool {
    let kind = fs::read_to_string(sys.join(disk).join("device/type")).unwrap_or_default();
    if disk.starts_with("mmcblk") && kind.trim() != "SD" {
        return true;
    }
    let slotted = |n: &str, part: &str| n.strip_prefix(part).is_some_and(|rest| matches!(rest, "" | "_a" | "_b"));
    names(sys).iter().filter(|n| disk_of(sys, n) == disk).filter_map(|n| partition_name(sys, n)).any(|n| n == board.system || board.parts().iter().any(|p| slotted(&n, p)))
}

fn drives_among(sys: &Path, board: &Board, plugged: &[String]) -> Vec<String> {
    let all: BTreeSet<String> = plugged.iter().map(|n| disk_of(sys, n)).collect();
    all.into_iter().filter(|d| !is_of_the_device(sys, board, d)).collect()
}

/// What is plugged in and is not the device itself.
fn plugged(device: &Device) -> Vec<String> {
    let sys = Path::new(SYS);
    let all = disk::plugged();
    let drives = drives_among(sys, &device.board, &all);
    all.into_iter().filter(|n| drives.contains(&disk_of(sys, n))).collect()
}

fn is_ours(node: &str) -> bool {
    favor_sys::board_kernel::label(&Path::new("/dev").join(node)).as_deref() == Some(LABEL)
}

/// The partition of `disk` that holds a file system of ours.
pub fn volume_on(device: &Device, disk: &str) -> Option<String> {
    plugged(device).into_iter().find(|n| disk_of(Path::new(SYS), n) == disk && is_ours(n))
}

pub fn drives(device: &Device) -> Vec<Drive> {
    let all = plugged(device);
    drives_among(Path::new(SYS), &device.board, &all)
        .into_iter()
        .map(|node| Drive {
            name: disk::name_of(&node),
            size: disk::size_of(&node),
            ours: volume_on(device, &node).is_some(),
            node,
        })
        .filter(|d| d.size > 0)
        .collect()
}

/// Whether `node` is a drive that may be erased, asked again right before it is.
pub fn is_drive(device: &Device, node: &str) -> bool {
    drives(device).iter().any(|d| d.node == node)
}

/// The systems this device can start.
fn systems(device: &Device) -> Vec<System> {
    plugged(device).into_iter().filter(|n| is_ours(n)).filter_map(|node| {
        let id = favor_sys::board_kernel::id(&Path::new("/dev").join(&node))?;
        let root = disk::peek_drive(&node)?;
        let inside = disk::look_into_outside(&root.path().join("system").join(IMAGE)).ok()?;
        device.boot_images(inside.path())?;
        let version = disk::version_in(inside.path())?;
        Some(System { name: disk::name_of(&node), node, id, version })
    }).collect()
}

/// Tells what is plugged in, at once and after every change; never comes back.
pub fn watch(device: &Device, mut tell: impl FnMut(Vec<System>, Vec<Drive>)) {
    let mut before = None;
    loop {
        let now = disk::plugged();
        if before.as_ref() != Some(&now) || AGAIN.swap(false, Ordering::SeqCst) {
            let (systems, drives) = {
                let _hands = hands();
                (systems(device), drives(device))
            };
            tell(systems, drives);
            before = Some(now);
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// Makes the USB socket of the device see sticks; `true`: it did not before. The recovery has these
/// drivers anyway.
pub fn wake_usb() -> bool {
    let list = fs::read_to_string(DRIVERS).unwrap_or_default();
    let names: Vec<String> = list.lines().filter(|l| !l.is_empty()).map(String::from).collect();
    if names.is_empty() {
        return false;
    }
    std::thread::spawn(move || {
        for name in names {
            let _ = Command::new("busybox").args(["modprobe", "-q", "-b", &name]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    });
    true
}

/// Tells the first stage what starts. `None`: the memory of the device.
pub fn choose(system: Option<&System>, by_hand: bool) {
    let _ = fs::write(CHOSEN, line(system, by_hand));
}

fn line(system: Option<&System>, by_hand: bool) -> String {
    let who = if by_hand { "by-hand" } else { "by-itself" };
    match system {
        Some(s) => format!("{who} {} {} {}\n", s.node, s.id, s.name.replace(char::is_control, " ")),
        None => format!("{who}\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `partition` of `disk` is a folder in it, as in the kernel.
    fn block(sys: &Path, disk: &str, kind: &str, parts: &[(&str, &str)]) {
        let real = sys.parent().unwrap().join("devices").join(disk);
        fs::create_dir_all(real.join("device")).unwrap();
        fs::write(real.join("device/type"), kind).unwrap();
        fs::write(real.join("uevent"), "DEVTYPE=disk\n").unwrap();
        std::os::unix::fs::symlink(&real, sys.join(disk)).unwrap();
        for (n, label) in parts {
            fs::create_dir_all(real.join(n)).unwrap();
            fs::write(real.join(n).join("partition"), "1").unwrap();
            fs::write(real.join(n).join("uevent"), format!("DEVTYPE=partition\nPARTNAME={label}\n")).unwrap();
            std::os::unix::fs::symlink(real.join(n), sys.join(n)).unwrap();
        }
    }

    #[test]
    fn the_memory_of_the_device_is_never_a_drive() {
        let d = tempfile::tempdir().unwrap();
        let sys = d.path().join("class");
        fs::create_dir_all(&sys).unwrap();
        block(&sys, "sda", "0", &[("sda1", "boot_a"), ("sda2", "userdata")]);
        block(&sys, "sdb", "0", &[("sdb1", "Ventoy")]);
        block(&sys, "sdc", "0", &[]);
        block(&sys, "sdd", "0", &[("sdd1", "boot_b")]);
        block(&sys, "mmcblk0", "MMC\n", &[("mmcblk0p1", "files")]);
        block(&sys, "mmcblk1", "SD\n", &[("mmcblk1p1", "files")]);
        let board = Board::parse("name = \"X\"\ncompatible = \"x,y\"\nsystem = \"userdata\"\nboot = \"boot\"").unwrap();
        let all: Vec<String> = ["sda1", "sda2", "sdb1", "sdc", "sdd1", "mmcblk0p1", "mmcblk1p1"].map(String::from).into();
        assert_eq!(drives_among(&sys, &board, &all), ["mmcblk1", "sdb", "sdc"]);
        assert_eq!((disk_of(&sys, "sdb1"), disk_of(&sys, "sdc")), ("sdb".into(), "sdc".into()));
    }

    #[test]
    fn the_first_stage_is_told_one_line() {
        let s = System { node: "sda1".into(), id: "00ff".into(), version: "0.7.3".into(), name: "SanDisk\nUltra".into() };
        assert_eq!(line(Some(&s), true), "by-hand sda1 00ff SanDisk Ultra\n");
        assert_eq!(line(None, false), "by-itself\n");
    }
}
