//! The disks things can be moved to, and why some cannot take them.

use std::ffi::CString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use favor_config::{i18n::size, tr};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    /// Where it is connected; for the system disk the folder of FavorOS.
    pub mount: PathBuf,
    /// Empty for the system disk.
    pub name: String,
    pub fs: String,
    pub uuid: String,
    pub removable: bool,
    pub read_only: bool,
    pub system: bool,
    pub total: u64,
    pub free: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mount {
    pub dev: String,
    pub at: PathBuf,
    pub fs: String,
    pub source: String,
    pub read_only: bool,
}

pub(crate) fn unescape(s: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..b'8').contains(c)) {
            out.push((b[i + 1] - b'0').wrapping_mul(64) + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    std::ffi::OsString::from_vec(out).into()
}

/// `/proc/self/mountinfo`.
pub fn mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|l| {
            let (a, b) = l.split_once(" - ")?;
            let a: Vec<&str> = a.split(' ').collect();
            let b: Vec<&str> = b.split(' ').collect();
            let ro = |o: &str| o.split(',').any(|x| x == "ro");
            Some(Mount {
                dev: a.get(2)?.to_string(),
                at: unescape(a.get(4)?),
                fs: b.first()?.to_string(),
                source: b.get(1)?.to_string(),
                read_only: ro(a.get(5)?) || b.get(2).is_some_and(|o| ro(o)),
            })
        })
        .collect()
}

/// (all, free) bytes of the file system `path` is on.
pub fn space(path: &Path) -> (u64, u64) {
    favor_fileops::fsops::space(path).unwrap_or((0, 0))
}

/// A USB drive or a memory card: it is pulled out without asking.
fn removable(dev: &str) -> bool {
    let block = Path::new("/sys/dev/block").join(dev);
    let Ok(real) = fs::canonicalize(&block) else { return false };
    if real.to_string_lossy().contains("/usb") {
        return true;
    }
    let disk = if real.join("partition").exists() { real.parent().map(Path::to_path_buf).unwrap_or(real) } else { real };
    let is = |f: &str, v: &str| fs::read_to_string(disk.join(f)).is_ok_and(|t| t.trim() == v);
    is("removable", "1") || is("device/type", "SD")
}

fn uuid_of(source: &str) -> String {
    let Ok(dev) = fs::metadata(source).map(|m| m.rdev()) else { return String::new() };
    let all = fs::read_dir("/dev/disk/by-uuid").into_iter().flatten().flatten();
    all.filter(|e| fs::metadata(e.path()).is_ok_and(|m| m.rdev() == dev)).map(|e| e.file_name().to_string_lossy().into_owned()).next().unwrap_or_default()
}

/// The system disk first, then those connected for the person. `root`: the folder of FavorOS.
pub fn list(root: &Path) -> Vec<Disk> {
    from(&mounts(&fs::read_to_string("/proc/self/mountinfo").unwrap_or_default()), root)
}

fn from(mounts: &[Mount], root: &Path) -> Vec<Disk> {
    let real = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let own = mounts.iter().filter(|m| real.starts_with(&m.at)).max_by_key(|m| m.at.components().count());
    let mut out = Vec::new();
    if let Some(m) = own {
        let (total, free) = space(&real);
        out.push(Disk { mount: real.clone(), fs: m.fs.clone(), uuid: uuid_of(&m.source), read_only: m.read_only, system: true, total, free, ..Default::default() });
    }
    for m in mounts {
        let person = ["/run/media/", "/media/", "/mnt/"].iter().any(|d| m.at.to_string_lossy().starts_with(d));
        // Network folders, phones and images are not places for programs.
        let disk = m.source.starts_with("/dev/") && !matches!(m.fs.as_str(), "iso9660" | "udf" | "squashfs" | "erofs");
        let again = own.is_some_and(|o| o.dev == m.dev) || out.iter().any(|d: &Disk| d.mount == m.at);
        if !person || !disk || again {
            continue;
        }
        let (total, free) = space(&m.at);
        out.push(Disk {
            name: m.at.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            mount: m.at.clone(),
            fs: m.fs.clone(),
            uuid: uuid_of(&m.source),
            removable: removable(&m.dev),
            read_only: m.read_only,
            system: false,
            total,
            free,
        });
    }
    out
}

/// The disk a path is on, through links.
pub fn of<'a>(disks: &'a [Disk], path: &Path) -> Option<&'a Disk> {
    let real = fs::canonicalize(path).ok()?;
    let other = disks.iter().filter(|d| !d.system && real.starts_with(&d.mount)).max_by_key(|d| d.mount.components().count());
    other.or_else(|| disks.iter().find(|d| d.system))
}

/// File systems that keep owners, rights, links and names as programs need them.
const GOOD: [&str; 5] = ["ext4", "btrfs", "xfs", "f2fs", "ext3"];

/// Room that must be left over.
const SPARE: u64 = 256 * 1024 * 1024;

impl Disk {
    pub fn title(&self) -> String {
        if self.system { tr!("Системный диск", "System disk", "Системний диск") } else { self.name.clone() }
    }

    pub fn good_fs(&self) -> bool {
        self.system || GOOD.contains(&self.fs.as_str())
    }

    /// Why nothing of `need` bytes can move here; `shared`: a store many programs live in.
    pub fn refuses(&self, need: u64, shared: bool) -> Option<String> {
        if self.read_only {
            return Some(tr!("Диск открыт только для чтения", "The disk can only be read", "Диск відкрито лише для читання"));
        }
        if !self.good_fs() {
            let fs = match self.fs.as_str() {
                "vfat" => "FAT32",
                "exfat" => "exFAT",
                "ntfs" | "ntfs3" | "fuseblk" => "NTFS",
                other => other,
            };
            return Some(tr!(
                "{} не хранит права и ссылки, без которых программы не работают. Подойдёт диск с ext4, Btrfs, XFS или F2FS",
                "{} does not keep the rights and links programs need. A disk with ext4, Btrfs, XFS or F2FS will do",
                "{} не зберігає права й посилання, без яких програми не працюють. Підійде диск з ext4, Btrfs, XFS або F2FS",
                fs
            ));
        }
        if shared && self.removable {
            return Some(tr!("Здесь живёт сразу много программ, а флешку или карту могут вынуть", "Many programs live here at once, and a USB drive or card may be pulled out", "Тут живе одразу багато програм, а флешку чи картку можуть вийняти"));
        }
        let want = need + SPARE;
        (self.free < want).then(|| tr!("Не хватает места: нужно {}, свободно {}.", "Not enough space: {} needed, {} free.", "Не вистачає місця: потрібно {}, вільно {}.", size(want), size(self.free)))
    }
}

pub fn cstr(p: &Path) -> std::io::Result<CString> {
    CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks_of_the_person_and_what_they_can_take() {
        let t = tempfile::tempdir().unwrap();
        let all = mounts(
            "22 1 259:3 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
             40 22 8:17 / /run/media/My\\040Disk rw,nosuid - ext4 /dev/sdb1 rw\n\
             41 22 8:33 / /run/media/STICK rw,nosuid - vfat /dev/sdc1 rw\n\
             42 22 8:49 / /run/media/Old rw - ext4 /dev/sdd1 ro\n\
             43 22 0:50 / /run/media/nas rw - fuse.rclone nas: rw\n\
             44 22 259:3 /x /mnt/bind rw - ext4 /dev/nvme0n1p2 rw\n\
             45 22 7:1 / /run/media/dvd ro - iso9660 /dev/loop1 ro\n",
        );
        assert_eq!(all[1].at, Path::new("/run/media/My Disk"));
        let d = from(&all, t.path());
        assert_eq!(d.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["", "My Disk", "STICK", "Old"]);
        assert!(d[0].system && d[0].mount == t.path().canonicalize().unwrap());
        assert!(d[3].read_only && d[3].refuses(0, false).is_some());
        let mut big = Disk { free: 10 << 30, ..d[1].clone() };
        assert_eq!(big.refuses(1 << 30, true), None);
        assert!(big.refuses(10 << 30, false).is_some(), "some room is left");
        big.removable = true;
        assert!(big.refuses(1, true).is_some() && big.refuses(1, false).is_none());
        assert!(Disk { free: 10 << 30, ..d[2].clone() }.refuses(1, false).unwrap().contains("FAT32"));
    }
}
