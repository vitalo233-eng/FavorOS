//! Real Linux `/sys/block` hardware drive detection for FavorOS Installer.
//!
//! Identifies NVMe SSDs, SATA/AHCI SSDs, HDDs, VirtIO disks, and USB drives,
//! automatically protects live boot media from accidental erasure, and supplies
//! realistic multi-NVMe demo drives when running in safe host preview mode.

use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskBus {
    Nvme,
    SataSsd,
    Hdd,
    Virtio,
    Usb,
}

impl DiskBus {
    pub fn badge(self) -> &'static str {
        match self {
            DiskBus::Nvme => "NVMe SSD",
            DiskBus::SataSsd => "SATA SSD",
            DiskBus::Hdd => "HDD",
            DiskBus::Virtio => "VirtIO SSD",
            DiskBus::Usb => "USB",
        }
    }

}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalDisk {
    pub name: String,
    pub dev_path: String,
    pub model: String,
    pub serial: String,
    pub size_bytes: u64,
    pub bus: DiskBus,
    pub removable: bool,
    pub is_live_media: bool,
    pub existing_partitions: usize,
}

/// Returns true when running inside standalone Live FavorOS (safe to write real target disks).
pub fn is_live_favor_environment() -> bool {
    Path::new("/etc/favor-release").exists()
}

/// Formats a byte count into friendly storage units in the current language (`ГБ` / `ТБ` / `МБ`).
pub fn format_capacity(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        favor_config::tr!("{:.2} ТБ", "{:.2} TB", "{:.2} ТБ", b / TB)
    } else if b >= GB {
        favor_config::tr!("{:.1} ГБ", "{:.1} GB", "{:.1} ГБ", b / GB)
    } else if b >= MB {
        favor_config::tr!("{:.0} МБ", "{:.0} MB", "{:.0} МБ", b / MB)
    } else {
        favor_config::tr!("{0} Б", "{0} B", "{0} Б", bytes)
    }
}

/// Computes the exact Linux partition device path (`nvme0n1` -> `nvme0n1p1`, `sda` -> `sda1`).
pub fn partition_path(dev_path: &str, part_num: u8) -> String {
    let needs_p = dev_path
        .chars()
        .last()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false);
    if needs_p {
        format!("{dev_path}p{part_num}")
    } else {
        format!("{dev_path}{part_num}")
    }
}

/// Probes real physical disks from `/sys/block`, filtering out loop/ram/md/dm devices
/// and marking the currently mounted live boot device as protected.
pub fn probe_physical_disks() -> Vec<PhysicalDisk> {
    let mounted_sources = read_mounted_block_sources();
    let live_disks = live_media_disks();
    let mut disks = Vec::new();

    let Ok(entries) = fs::read_dir("/sys/block") else {
        return disks;
    };

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("loop")
            || name.starts_with("ram")
            || name.starts_with("sr")
            || name.starts_with("dm-")
            || name.starts_with("md")
            || name.starts_with("zram")
            || name.starts_with("fd")
        {
            continue;
        }

        let sys_path = entry.path();
        let sectors: u64 = fs::read_to_string(sys_path.join("size"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        let size_bytes = sectors.saturating_mul(512);
        // Sealed against writing (a trial start next to another system): nothing to install on.
        if fs::read_to_string(sys_path.join("ro")).is_ok_and(|r| r.trim() == "1") {
            continue;
        }
        // Skip empty / tiny devices (< 256 MiB)
        if size_bytes < 256 * 1024 * 1024 {
            continue;
        }

        let dev_path = format!("/dev/{name}");
        let removable = fs::read_to_string(sys_path.join("removable"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        let rotational = fs::read_to_string(sys_path.join("queue/rotational"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);

        let bus = if name.starts_with("nvme") {
            DiskBus::Nvme
        } else if name.starts_with("vd") {
            DiskBus::Virtio
        } else if removable {
            DiskBus::Usb
        } else if rotational {
            DiskBus::Hdd
        } else {
            DiskBus::SataSsd
        };

        let raw_model = fs::read_to_string(sys_path.join("device/model"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let model = if raw_model.is_empty() {
            match bus {
                DiskBus::Nvme => favor_config::tr!(
                    "NVMe накопитель ({0})",
                    "NVMe drive ({0})",
                    "NVMe накопичувач ({0})"
                , name),
                DiskBus::Virtio => favor_config::tr!(
                    "Виртуальный диск VirtIO ({0})",
                    "VirtIO virtual disk ({0})",
                    "Віртуальний диск VirtIO ({0})"
                , name),
                DiskBus::SataSsd => favor_config::tr!(
                    "SSD накопитель ({0})",
                    "SSD drive ({0})",
                    "SSD накопичувач ({0})"
                , name),
                DiskBus::Hdd => favor_config::tr!(
                    "Жёсткий диск ({0})",
                    "Hard disk ({0})",
                    "Жорсткий диск ({0})"
                , name),
                DiskBus::Usb => favor_config::tr!(
                    "USB накопитель ({0})",
                    "USB drive ({0})",
                    "USB накопичувач ({0})"
                , name),
            }
        } else {
            raw_model
        };

        let serial = fs::read_to_string(sys_path.join("device/serial"))
            .unwrap_or_default()
            .trim()
            .to_string();

        // Count existing partitions under /sys/block/<name>/<name>*
        let existing_partitions = fs::read_dir(&sys_path)
            .ok()
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        let en = e.file_name().to_string_lossy().into_owned();
                        en.starts_with(&name) && en.len() > name.len()
                    })
                    .count()
            })
            .unwrap_or(0);

        // Protect the disk the live system runs from. It is known by its device number, which
        // stays right when the kernel renames disks after start-up (a USB stick that re-attaches
        // takes a new letter, and its old one can go to an internal drive). Names recorded at
        // start-up are used only when the numbers lead nowhere.
        let is_live_media = match &live_disks {
            Some(set) => set.contains(&name),
            None => {
                mounted_sources.iter().any(|src| {
                    src == &dev_path
                        || src.starts_with(&format!("{dev_path}p"))
                        || (src.starts_with(&dev_path) && src.len() > dev_path.len())
                }) || (is_live_favor_environment() && name == "vda")
            }
        };

        disks.push(PhysicalDisk {
            name,
            dev_path,
            model,
            serial,
            size_bytes,
            bus,
            removable,
            is_live_media,
            existing_partitions,
        });
    }

    // Sort NVMe first, then VirtIO/SSD, then HDD, then by name
    disks.sort_by(|a, b| {
        let rank = |d: &PhysicalDisk| match (d.is_live_media, d.bus) {
            (true, _) => 9,
            (false, DiskBus::Nvme) => 0,
            (false, DiskBus::Virtio) => 1,
            (false, DiskBus::SataSsd) => 2,
            (false, DiskBus::Hdd) => 3,
            (false, DiskBus::Usb) => 4,
        };
        rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
    });
    disks
}

/// Realistic multi-NVMe + SATA hardware topology used ONLY in safe host preview mode
/// so users can evaluate RAID 0 / 1 / 5 / 10 UX without touching their host OS disks.
pub fn preview_demo_disks() -> Vec<PhysicalDisk> {
    const GIB: u64 = 1024 * 1024 * 1024;
    vec![
        PhysicalDisk {
            name: "nvme0n1".into(),
            dev_path: "/dev/nvme0n1".into(),
            model: "Samsung SSD 990 PRO 1TB".into(),
            serial: "S73WNJ0X100421A".into(),
            size_bytes: 953 * GIB,
            bus: DiskBus::Nvme,
            removable: false,
            is_live_media: false,
            existing_partitions: 0,
        },
        PhysicalDisk {
            name: "nvme1n1".into(),
            dev_path: "/dev/nvme1n1".into(),
            model: "Samsung SSD 990 PRO 1TB".into(),
            serial: "S73WNJ0X100422B".into(),
            size_bytes: 953 * GIB,
            bus: DiskBus::Nvme,
            removable: false,
            is_live_media: false,
            existing_partitions: 0,
        },
        PhysicalDisk {
            name: "nvme2n1".into(),
            dev_path: "/dev/nvme2n1".into(),
            model: "WD_BLACK SN850X 1TB".into(),
            serial: "WDS100T2X0E-00BCA0".into(),
            size_bytes: 931 * GIB,
            bus: DiskBus::Nvme,
            removable: false,
            is_live_media: false,
            existing_partitions: 1,
        },
        PhysicalDisk {
            name: "sda".into(),
            dev_path: "/dev/sda".into(),
            model: "Crucial MX500 2TB SSD".into(),
            serial: "CT2000MX500SSD1".into(),
            size_bytes: 1863 * GIB,
            bus: DiskBus::SataSsd,
            removable: false,
            is_live_media: false,
            existing_partitions: 2,
        },
    ]
}

/// Mount points that belong to the running live system.
const LIVE_MOUNTS: &[&str] = &["/", "/mnt/ro", "/boot", "/boot/live", "/mnt/live", "/mnt/ventoy"];

/// Device numbers (`8:17`) behind the live system's mount points, from `/proc/self/mountinfo`.
pub fn live_device_numbers(mountinfo: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in mountinfo.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        // id parent major:minor root mount-point …
        if f.len() > 4 && LIVE_MOUNTS.contains(&f[4]) && !f[2].starts_with("0:") && !out.iter().any(|x| x == f[2]) {
            out.push(f[2].to_string());
        }
    }
    out
}

/// The whole disk a block device number belongs to (`8:17` → `sdb`), through partitions and,
/// for an ISO file mounted as a loop device, through the file system that holds the file.
fn disk_of_device(sys: &Path, devnum: &str, depth: u8) -> Option<String> {
    let dir = fs::canonicalize(sys.join("dev/block").join(devnum)).ok()?;
    let name = dir.file_name()?.to_string_lossy().into_owned();
    if name.starts_with("loop") {
        if depth > 3 {
            return None;
        }
        let backing = fs::read_to_string(dir.join("loop/backing_file")).ok()?;
        let meta = fs::metadata(backing.trim()).ok()?;
        use std::os::unix::fs::MetadataExt;
        let dev = meta.dev();
        // SAFETY: major/minor only split the number.
        let (maj, min) = unsafe { (libc::major(dev), libc::minor(dev)) };
        return disk_of_device(sys, &format!("{maj}:{min}"), depth + 1);
    }
    if dir.join("partition").exists() {
        return dir.parent()?.file_name().map(|n| n.to_string_lossy().into_owned());
    }
    Some(name)
}

/// Disks the live system runs from, by device number. `None` when nothing could be traced
/// (an installed system, or a start-up without block devices behind it): the caller falls back
/// to the names recorded at start-up.
fn live_media_disks() -> Option<Vec<String>> {
    let info = fs::read_to_string("/proc/self/mountinfo").ok()?;
    let disks: Vec<String> = live_device_numbers(&info).iter().filter_map(|n| disk_of_device(Path::new("/sys"), n, 0)).collect();
    (!disks.is_empty()).then_some(disks)
}

fn read_mounted_block_sources() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(live_dev) = fs::read_to_string("/etc/favor-live-dev") {
        let trimmed = live_dev.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(src), Some(target)) = (parts.next(), parts.next()) {
                if src.starts_with("/dev/")
                    && (target == "/"
                        || target == "/mnt/ro"
                        || target == "/boot"
                        || target == "/boot/live")
                {
                    out.push(src.to_string());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_media_is_found_by_device_number_not_by_name() {
        let info = "22 1 0:20 / / rw - overlay overlay rw\n\
                    30 22 7:0 / /mnt/ro ro - squashfs /dev/loop0 ro\n\
                    31 22 8:33 / /boot/live ro - vfat /dev/sdb1 ro\n\
                    40 22 8:17 / /run/media/Windows rw - ntfs3 /dev/sdb2 rw\n\
                    41 22 8:33 / /mnt/live ro - vfat /dev/sdb1 ro\n";
        // The stick is 8:33 (now sdc1) although the mount table still says sdb1; the Windows
        // partition mounted by the person is not part of the live system.
        assert_eq!(live_device_numbers(info), vec!["7:0", "8:33"]);

        let t = tempfile::tempdir().unwrap();
        let sys = t.path();
        fs::create_dir_all(sys.join("devices/usb/sdc/sdc1")).unwrap();
        fs::write(sys.join("devices/usb/sdc/sdc1/partition"), "1").unwrap();
        fs::create_dir_all(sys.join("devices/ata/sdb")).unwrap();
        fs::create_dir_all(sys.join("dev/block")).unwrap();
        std::os::unix::fs::symlink(sys.join("devices/usb/sdc/sdc1"), sys.join("dev/block/8:33")).unwrap();
        std::os::unix::fs::symlink(sys.join("devices/ata/sdb"), sys.join("dev/block/8:16")).unwrap();
        assert_eq!(disk_of_device(sys, "8:33", 0).as_deref(), Some("sdc"));
        assert_eq!(disk_of_device(sys, "8:16", 0).as_deref(), Some("sdb"));
        assert_eq!(disk_of_device(sys, "9:9", 0), None);
    }

    #[test]
    fn computes_partition_paths_for_nvme_and_sata() {
        assert_eq!(partition_path("/dev/nvme0n1", 1), "/dev/nvme0n1p1");
        assert_eq!(partition_path("/dev/nvme1n1", 2), "/dev/nvme1n1p2");
        assert_eq!(partition_path("/dev/sda", 1), "/dev/sda1");
        assert_eq!(partition_path("/dev/vdb", 2), "/dev/vdb2");
    }

    #[test]
    fn formats_capacities_in_human_ru_units() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert_eq!(format_capacity(512 * 1024 * 1024), "512 МБ");
        assert_eq!(format_capacity(256 * GIB), "256.0 ГБ");
        assert_eq!(format_capacity(2048 * GIB), "2.00 ТБ");
    }
}
