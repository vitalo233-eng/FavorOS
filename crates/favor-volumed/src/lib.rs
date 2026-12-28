//! Windows drive-letter volume manager for FavorOS.
//!
//! Discovers Linux mounted filesystems and block devices from `/proc/mounts`
//! and `/sys/block`, then assigns clean Windows drive letters (`C:`, `D:`, `E:`, ...)
//! while hiding Linux pseudo-filesystems and system partitions from Windows apps.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::os::fd::AsRawFd;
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

/// Letters given so far, one per mount point. A disk keeps its letter for good: programs remember
/// where they were installed (`D:\Games`), and a disk that is mounted later must not shift it.
type Letters = BTreeMap<char, PathBuf>;

fn letters_file(sysroot: &WinSysroot) -> PathBuf {
    sysroot.root_dir().join("drive-letters")
}

fn read_letters(sysroot: &WinSysroot) -> Letters {
    if let Ok(t) = fs::read_to_string(letters_file(sysroot)) {
        return t
            .lines()
            .filter_map(|l| {
                let (c, p) = l.split_once(' ')?;
                Some((c.chars().next().filter(|c| is_volume_letter(*c))?, PathBuf::from(p)))
            })
            .collect();
    }
    // Before this list existed the links themselves were all there was.
    (b'D'..b'Z')
        .map(char::from)
        .filter(|c| is_volume_letter(*c))
        .filter_map(|c| Some((c, fs::read_link(link_of(sysroot, c)).ok()?)))
        .collect()
}

/// D: to Y: without H:, the home folders ([`favor_sysroot::HOME_DRIVE`]); C: is the system, Z: hidden.
fn is_volume_letter(c: char) -> bool {
    ('D'..'Z').contains(&c) && c != favor_sysroot::HOME_DRIVE
}

fn link_of(sysroot: &WinSysroot, letter: char) -> PathBuf {
    sysroot.dosdevices_dir().join(format!("{}:", letter.to_ascii_lowercase()))
}

/// Discovers real storage volumes currently mounted on the Linux kernel.
pub fn discover_drives(sysroot: &WinSysroot) -> Result<Vec<WindowsDrive>, VolumeError> {
    let raw = fs::read_to_string("/proc/mounts")?;
    Ok(assign_drive_letters(sysroot, &parse_proc_mounts(&raw), &read_letters(sysroot), is_device_removable))
}

/// Discovers volumes and synchronizes them into `WinSysroot`'s `dosdevices/`.
pub fn sync_drives(sysroot: &WinSysroot) -> Result<Vec<WindowsDrive>, VolumeError> {
    let drives = discover_drives(sysroot)?;
    link_drives(sysroot, &drives)?;
    Ok(drives)
}

/// Links that are right already are not touched: programs may be running from them.
fn link_drives(sysroot: &WinSysroot, drives: &[WindowsDrive]) -> std::io::Result<()> {
    let before = read_letters(sysroot);
    let mut letters = before.clone();
    fs::create_dir_all(sysroot.dosdevices_dir())?;
    for d in drives.iter().filter(|d| d.letter != 'C') {
        letters.insert(d.letter, d.mount_point.clone());
        let link = link_of(sysroot, d.letter);
        if fs::read_link(&link).is_ok_and(|t| t == d.mount_point) {
            continue;
        }
        let new = link.with_extension("new");
        let _ = fs::remove_file(&new);
        std::os::unix::fs::symlink(&d.mount_point, &new)?;
        fs::rename(&new, &link)?;
    }
    for (c, target) in &letters {
        let link = link_of(sysroot, *c);
        if !drives.iter().any(|d| d.letter == *c) && fs::read_link(&link).is_ok_and(|t| t == *target) {
            fs::remove_file(&link)?;
        }
    }
    if letters != before || !letters_file(sysroot).exists() {
        let text: String = letters.iter().map(|(c, p)| format!("{c} {}\n", p.display())).collect();
        let new = sysroot.root_dir().join("drive-letters.new");
        fs::write(&new, text)?;
        fs::rename(&new, letters_file(sysroot))?;
    }
    Ok(())
}

/// Keeps the letters in step with the disks: most are mounted after the system has started, by
/// the desktop or when they are plugged in. The kernel wakes us at every change of the mounts.
pub fn watch_drives(sysroot: &WinSysroot) -> std::io::Result<()> {
    let mounts = fs::File::open("/proc/self/mounts")?;
    let mut known = Vec::new();
    loop {
        match sync_drives(sysroot) {
            Ok(d) if d != known => {
                let list: Vec<String> = d.iter().map(|d| format!("{}: {}", d.letter, d.mount_point.display())).collect();
                println!("[favor-volumed] {}", list.join(", "));
                known = d;
                // Programs and folders that live on a disk which came or went.
                std::thread::spawn(|| {
                    let _ = std::process::Command::new("/usr/bin/favor-place").arg("reconcile").status();
                });
            }
            Ok(_) => {}
            Err(e) => eprintln!("[favor-volumed] {e}"),
        }
        let mut p = libc::pollfd { fd: mounts.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
        // SAFETY: one valid pollfd, the file outlives the call.
        if unsafe { libc::poll(&mut p, 1, -1) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        // A disk being mounted is several changes in a row.
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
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
    kept: &Letters,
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

    let mounts: Vec<&MountEntry> = mounts.iter().filter(|m| is_user_visible_mount(m, sysroot)).collect();
    let is_mounted = |p: &Path| mounts.iter().any(|m| m.mount_point == p);
    for m in &mounts {
        if drives.iter().any(|d| d.mount_point == m.mount_point) {
            continue; // Mounted over itself.
        }
        let free = |c: &char| is_volume_letter(*c) && !drives.iter().any(|d| d.letter == *c);
        let all = || (b'D'..b'Z').map(char::from);
        let letter = kept
            .iter()
            .find(|(_, p)| **p == m.mount_point)
            .map(|(c, _)| *c)
            .filter(|c| free(c))
            .or_else(|| all().find(|c| free(c) && !kept.contains_key(c)))
            // No letter was never used: take one of a disk that is not here.
            .or_else(|| all().find(|c| free(c) && kept.get(c).is_none_or(|p| !is_mounted(p))));
        let Some(letter) = letter else { break };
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
            letter,
            label,
            kind,
            fs_type: m.fs_type.clone(),
            device: m.device.clone(),
            mount_point: m.mount_point.clone(),
        });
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
        // H: already.
        || mp == "/home"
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
        let drives = assign_drive_letters(&sys, &parsed, &Letters::new(), |dev| dev.starts_with("/dev/sda"));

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

    fn at(paths: &[&str]) -> Vec<MountEntry> {
        paths
            .iter()
            .map(|p| MountEntry { device: "/dev/sdb1".into(), mount_point: p.into(), fs_type: "ext4".into() })
            .collect()
    }

    #[test]
    fn a_disk_keeps_its_letter() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path(), "User");
        let sync = |paths: &[&str]| {
            let d = assign_drive_letters(&sys, &at(paths), &read_letters(&sys), |_| false);
            link_drives(&sys, &d).unwrap();
            d.iter().skip(1).map(|d| format!("{}{}", d.letter, d.mount_point.display())).collect::<Vec<_>>()
        };
        let target = |c: &str| fs::read_link(sys.dosdevices_dir().join(c)).ok();
        assert_eq!(sync(&["/home", "/run/media/Games"]), ["D/run/media/Games"]);
        // Another disk, found first this time.
        assert_eq!(sync(&["/run/media/A", "/run/media/Games"]), ["E/run/media/A", "D/run/media/Games"]);
        assert_eq!(target("d:"), Some("/run/media/Games".into()));
        // Pulled out: no letter that leads nowhere, and nobody takes it over.
        assert_eq!(sync(&["/run/media/A", "/run/media/B"]), ["E/run/media/A", "F/run/media/B"]);
        assert_eq!(target("d:"), None);
        assert_eq!(sync(&["/run/media/Games"]), ["D/run/media/Games"]);
        assert_eq!((target("d:"), target("e:")), (Some("/run/media/Games".into()), None));
        // Every letter was used once: those of absent disks are given again, never H:.
        let many: Vec<String> = (0..30).map(|i| format!("/run/media/n{i}")).collect();
        let many = sync(&many.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(many.len(), 21);
        assert!(!many.iter().any(|d| d.starts_with('H')));
    }

    #[test]
    fn letters_of_an_older_version_stay() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path(), "User");
        fs::create_dir_all(sys.dosdevices_dir()).unwrap();
        std::os::unix::fs::symlink("/run/media/Old", sys.dosdevices_dir().join("f:")).unwrap();
        let d = assign_drive_letters(&sys, &at(&["/run/media/New", "/run/media/Old"]), &read_letters(&sys), |_| false);
        assert_eq!(d.iter().map(|d| d.letter).collect::<String>(), "CDF");
    }
}
