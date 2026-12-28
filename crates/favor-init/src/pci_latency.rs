//! How long the devices on PCI Express may be kept waiting for the memory.
//!
//! A device tells the port how much it can wait, and the link goes into its deepest rest (L1.2)
//! only when that is long enough. What a device may tell at most is written into it by the BIOS of
//! a PC. A board with a device tree has none: the limit stays 0, and the link hardly rests.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;

/// 3 × 1048576 ns for both kinds of access, what PCs have.
const LIMIT: u32 = 0x1003_1003;

const CAP_LTR: u16 = 0x18;
const CAP_EXPRESS: u8 = 0x10;

/// Devices appear late on such boards: the power of a Wi-Fi adapter is a driver of its own.
pub fn allow_rest() {
    let root = Path::new("/");
    if !needed(root) {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..30 {
            for name in allow_rest_in(&root.join("sys/bus/pci/devices")) {
                println!("[favor-init] PCI Express {name}: глубокий сон канала разрешён");
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn needed(root: &Path) -> bool {
    root.join("proc/device-tree/compatible").exists() && !root.join("sys/firmware/acpi/tables").exists()
}

fn allow_rest_in(devices: &Path) -> Vec<String> {
    let mut done = Vec::new();
    for e in fs::read_dir(devices).into_iter().flatten().flatten() {
        let path = e.path().join("config");
        let Some(at) = fs::read(&path).ok().and_then(|c| unset_limit(&c)) else { continue };
        let Ok(f) = OpenOptions::new().write(true).open(&path) else { continue };
        if f.write_all_at(&LIMIT.to_le_bytes(), at as u64).is_ok() {
            done.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    done
}

fn word(c: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(c.get(at..at + 4)?.try_into().ok()?))
}

/// Where the limit of this device is, when it reports what it can wait and nobody has set one.
fn unset_limit(c: &[u8]) -> Option<usize> {
    let express = (0..48).try_fold(*c.get(0x34)? as usize & !3, |at, _| match (at, c.get(at)) {
        (0, _) | (_, None) => Err(None),
        (_, Some(&CAP_EXPRESS)) => Err(Some(at)),
        _ => Ok(c.get(at + 1).copied().unwrap_or(0) as usize & !3),
    });
    let reports = word(c, express.err()?? + 0x28)? & (1 << 10) != 0;
    let mut at = 0x100;
    for _ in 0..64 {
        let head = word(c, at)?;
        if head as u16 == CAP_LTR {
            return (reports && word(c, at + 4)? == 0).then_some(at + 4);
        }
        at = (head >> 20) as usize & !3;
        if at < 0x100 {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device with the capabilities at the places of the adapter of TB323FU.
    fn device(reports: bool, limit: u32) -> Vec<u8> {
        let mut c = vec![0u8; 4096];
        let mut put = |at: usize, v: u32| c[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(0x34, 0x40);
        put(0x40, 0x0000_7001);
        put(0x70, 0x0002_0010);
        put(0x98, if reports { 0x400 } else { 0 });
        put(0x100, 0x1f41_0001);
        put(0x1f4, 0x1fc1_0018);
        put(0x1f8, limit);
        put(0x1fc, 0x0001_001e);
        c
    }

    #[test]
    fn only_a_missing_limit_is_set() {
        assert_eq!(unset_limit(&device(true, 0)), Some(0x1f8));
        assert_eq!(unset_limit(&device(true, 0x1001_1001)), None);
        assert_eq!(unset_limit(&device(false, 0)), None);
        // Cut short, as an ordinary user sees it, or empty.
        assert_eq!(unset_limit(&device(true, 0)[..64]), None);
        assert_eq!(unset_limit(&[]), None);
        // Capabilities that point at themselves.
        let mut ring = device(true, 0);
        ring[0x1f4..0x1f8].copy_from_slice(&0x1f41_0001u32.to_le_bytes());
        assert_eq!(unset_limit(&ring), None);
    }

    #[test]
    fn devices_get_the_limit_once() {
        let d = std::env::temp_dir().join(format!("favor-pci-latency-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let dev = d.join("sys/bus/pci/devices/0000:01:00.0");
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join("config"), device(true, 0)).unwrap();
        let all = d.join("sys/bus/pci/devices");
        assert_eq!(allow_rest_in(&all), ["0000:01:00.0"]);
        assert_eq!(fs::read(dev.join("config")).unwrap(), device(true, LIMIT));
        assert!(allow_rest_in(&all).is_empty());
        // Not on a PC: its BIOS has decided.
        assert!(!needed(&d));
        fs::create_dir_all(d.join("proc/device-tree")).unwrap();
        fs::write(d.join("proc/device-tree/compatible"), "x\0").unwrap();
        assert!(needed(&d));
        fs::create_dir_all(d.join("sys/firmware/acpi/tables")).unwrap();
        assert!(!needed(&d));
        fs::remove_dir_all(d).unwrap();
    }
}
