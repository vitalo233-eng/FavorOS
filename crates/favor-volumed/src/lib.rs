//! Windows drive-letter volume manager for FavorOS.
//!
//! Discovers Linux mounted filesystems and block devices from `/proc/mounts`
//! and `/sys/block`, then assigns clean Windows drive letters (`C:`, `D:`, `E:`, ...)
//! while hiding Linux pseudo-filesystems and system partitions from Windows apps.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;
use favor_config::i18n::pick;
use favor_sysroot::WinSysroot;

#[derive(Debug, Error)]
pub enum VolumeError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("sysroot error: {0}")]
    Sysroot(#[from] favor_sysroot::SysrootError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DriveKind {
    SystemFixed,
    FixedData,
    Removable,
    Optical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsDrive {
    pub letter: char,
    pub label: String,
    pub kind: DriveKind,
    pub fs_type: String,
    pub device: String,
    pub mount_point: PathBuf,
}

#[derive(Debug, Clone)]
pub struct MountEntry {
    pub device: String,
    pub mount_point: PathBuf,
    pub fs_type: String,
}

/// Discovers real storage volumes currently mounted on the Linux kernel.
pub fn discover_drives(sysroot: &WinSysroot) -> Result<Vec<WindowsDrive>, VolumeError> {
    let raw = fs::read_to_string("/proc/mounts")?;
    let mounts = parse_proc_mounts(&raw);
    Ok(assign_drive_letters(sysroot, &mounts, is_device_removable))
}

/// Discovers volumes and synchronizes them into `WinSysroot`'s `dosdevices/`.
pub fn sync_drives(sysroot: &mut WinSysroot) -> Result<Vec<WindowsDrive>, VolumeError> {
    let drives = discover_drives(sysroot)?;
    for d in &drives {
        if d.letter != 'C' {
            sysroot.register_drive(d.letter, &d.mount_point);
        }
    }
    sysroot.initialize()?;
    Ok(drives)
}

pub fn parse_proc_mounts(contents: &str) -> Vec<MountEntry> {
    let mut out = Vec::new();
    for line in contents.lines() {
        let mut cols = line.split_whitespace();
        let Some(dev) = cols.next() else { continue };
        let Some(mp) = cols.next() else { continue };
        let Some(fstype) = cols.next() else { continue };
        out.push(MountEntry {
            device: dev.to_string(),
            mount_point: PathBuf::from(unescape_mount_path(mp)),
            fs_type: fstype.to_string(),
        });
    }
    out
}

fn local_disk() -> &'static str {
    pick("Локальный диск", "Local disk", "Локальний диск")
}

pub fn assign_drive_letters<F>(
    sysroot: &WinSysroot,
    mounts: &[MountEntry],
    removable_check: F,
) -> Vec<WindowsDrive>
where
    F: Fn(&str) -> bool,
{
    let mut drives = vec![WindowsDrive {
        letter: 'C',
        label: local_disk().to_string(),
        kind: DriveKind::SystemFixed,
        fs_type: "ext4-casefold".to_string(),
        device: "favor-system".to_string(),
        mount_point: sysroot.drive_c(),
    }];

    // Reserve letters D..Y for user/data/removable volumes (never Z:).
    let mut next_letter = b'D';

    for m in mounts {
        if next_letter >= b'Z' {
            break;
        }
        if !is_user_visible_mount(m, sysroot) {
            continue;
        }
        let kind = if m.fs_type == "iso9660" || m.fs_type == "udf" {
            DriveKind::Optical
        } else if removable_check(&m.device) || is_removable_mount_path(&m.mount_point) {
            DriveKind::Removable
        } else {
            DriveKind::FixedData
        };

        let label = match kind {
            DriveKind::Optical => pick("DVD/ISO дисковод", "DVD/ISO drive", "DVD/ISO дисковод").to_string(),
            DriveKind::Removable => m
                .mount_point
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| pick("Съёмный диск", "Removable disk", "Знімний диск").to_string()),
            _ => m
                .mount_point
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| local_disk().to_string()),
        };

        drives.push(WindowsDrive {
            letter: next_letter as char,
            label,
            kind,
            fs_type: m.fs_type.clone(),
            device: m.device.clone(),
            mount_point: m.mount_point.clone(),
        });
        next_letter += 1;
    }

    drives
}

fn is_user_visible_mount(m: &MountEntry, sysroot: &WinSysroot) -> bool {
    const ALLOWED_FS: &[&str] = &[
        "ext4", "ext3", "btrfs", "xfs", "f2fs", "ntfs", "ntfs3", "fuseblk", "vfat", "exfat",
        "iso9660", "udf", "9p", "virtiofs",
    ];
    if !ALLOWED_FS.contains(&m.fs_type.as_str()) {
        return false;
    }
    if m.device.starts_with("/dev/loop") {
        return false;
    }
    let mp = m.mount_point.to_string_lossy();
    // Hide Linux OS system mounts so Windows users never see Linux internals.
    if mp == "/"
        || mp.starts_with("/boot")
        || mp.starts_with("/efi")
        || mp.starts_with("/snap")
        || mp.starts_with("/var")
        || mp.starts_with("/usr")
        || mp.starts_with("/etc")
        || mp.starts_with("/sys")
        || mp.starts_with("/proc")
        || mp.starts_with("/dev")
    {
        return false;
    }
    if m.mount_point == sysroot.drive_c() || m.mount_point == sysroot.root_dir() {
        return false;
    }
    true
}

fn is_removable_mount_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.starts_with("/media/") || s.starts_with("/run/media/") || s.starts_with("/mnt/usb")
}

fn is_device_removable(device: &str) -> bool {
    let Some(name) = device.strip_prefix("/dev/") else {
        return false;
    };
    let base = strip_partition_suffix(name);
    let sys_path = format!("/sys/block/{base}/removable");
    fs::read_to_string(sys_path)
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

fn strip_partition_suffix(dev: &str) -> String {
    if dev.starts_with("nvme") || dev.starts_with("mmcblk") {
        if let Some(pos) = dev.rfind('p') {
            if dev[pos + 1..].chars().all(|c| c.is_ascii_digit()) {
                return dev[..pos].to_string();
            }
        }
        return dev.to_string();
    }
    dev.trim_end_matches(|c: char| c.is_ascii_digit())
        .to_string()
}

fn unescape_mount_path(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_linux_system_mounts_and_maps_usb_and_data_drives() {
        let sys = WinSysroot::new("/var/lib/favoros", "User");
        let proc_mounts = "\
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
/dev/nvme0n1p1 /boot/efi vfat rw 0 0
tmpfs /run tmpfs rw 0 0
/dev/loop0 /snap/core/1 squashfs ro 0 0
/dev/sda1 /media/user/My\\040USB exfat rw 0 0
/dev/vdb1 /mnt/games ext4 rw 0 0
/dev/sr0 /mnt/cdrom iso9660 ro 0 0
";
        let parsed = parse_proc_mounts(proc_mounts);
        let drives = assign_drive_letters(&sys, &parsed, |dev| dev.starts_with("/dev/sda"));

        assert_eq!(drives.len(), 4);
        assert_eq!(drives[0].letter, 'C');
        assert_eq!(drives[1].letter, 'D');
        assert_eq!(drives[1].kind, DriveKind::Removable);
        assert_eq!(drives[1].label, "My USB");
        assert_eq!(drives[2].letter, 'E');
        assert_eq!(drives[2].kind, DriveKind::FixedData);
        assert_eq!(drives[2].label, "games");
        assert_eq!(drives[3].letter, 'F');
        assert_eq!(drives[3].kind, DriveKind::Optical);
    }
}
