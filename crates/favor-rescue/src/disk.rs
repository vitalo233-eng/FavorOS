//! The partitions of the device: what is on them, and writing to its own three only.

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use favor_sys::phone_boot::{self, Board, Unsealed};

use crate::copies;
use crate::outside::{self, Target};

const BLOCKS: &str = "/sys/class/block";
/// Folders of the recovery itself.
const ROOT: &str = "/run/rescue/system";
const LOOK: &str = "/run/rescue/look";
/// The same for a system on a stick: both may be looked at at once.
const LOOK_OUTSIDE: &str = "/run/rescue/look-outside";
const PEEK_OUTSIDE: &str = "/run/rescue/outside";
pub const LABEL: &str = "favoros";

pub const IMAGE: &str = "favor-rootfs.sqsh";
pub const PREVIOUS: &str = "favor-rootfs.sqsh.prev";

pub struct Device {
    pub board: Board,
    /// The folder of this board among the files of the recovery.
    pub slot: Option<String>,
}

/// Mounted until it is dropped.
pub struct Mounted(PathBuf);

impl Mounted {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        // SAFETY: plain system calls with a valid string.
        unsafe {
            libc::sync();
            if let Ok(p) = CString::new(self.0.as_os_str().as_encoded_bytes()) {
                if libc::umount2(p.as_ptr(), 0) != 0 {
                    libc::umount2(p.as_ptr(), libc::MNT_DETACH);
                }
            }
        }
    }
}

fn mount(dev: &str, at: &str, kind: &str, options: &str) -> Result<Mounted, String> {
    fs::create_dir_all(at).map_err(|e| format!("{at}: {e}"))?;
    let done = Command::new("busybox").args(["mount", "-t", kind, "-o", options, dev, at]).stderr(Stdio::piped()).output().map_err(|e| format!("mount: {e}"))?;
    if done.status.success() {
        Ok(Mounted(at.into()))
    } else {
        Err(format!("{dev}: {}", String::from_utf8_lossy(&done.stderr).trim()))
    }
}

/// A system image opened for reading.
pub fn look_into(image: &Path) -> Result<Mounted, String> {
    mount(&image.to_string_lossy(), LOOK, "squashfs", "loop,ro")
}

pub fn look_into_outside(image: &Path) -> Result<Mounted, String> {
    mount(&image.to_string_lossy(), LOOK_OUTSIDE, "squashfs", "loop,ro")
}

/// Opens a drive with a file system of ours without changing a byte on it.
pub fn peek_drive(node: &str) -> Option<Mounted> {
    let dev = format!("/dev/{node}");
    let mut root = None;
    favor_sys::diskpeek::mount_untouched(&dev, || {
        root = mount(&dev, PEEK_OUTSIDE, "ext4", "ro,noload").ok();
        root.is_some()
    });
    root
}

pub fn size_of(node: &str) -> u64 {
    fs::read_to_string(format!("{BLOCKS}/{node}/size")).ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0) * 512
}

/// The version of the system in an opened image.
pub fn version_in(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join("etc/favor-release")).ok()?;
    text.lines().find_map(|l| l.strip_prefix("VERSION_ID=")).map(|v| v.trim_matches('"').to_string()).filter(|v| !v.is_empty())
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Found {
    /// The partition holds a file system of ours.
    pub ours: bool,
    pub version: Option<String>,
    pub previous: Option<String>,
    /// The language of the installed system.
    pub language: Option<String>,
    pub free: u64,
    pub size: u64,
    /// A copy was being put there and is not whole: nothing of it is to be started.
    pub unfinished: bool,
    /// What was there before it can come back.
    pub undo: bool,
    /// The drive whose system was started last, if it was not this one: its id and name.
    pub start_from: Option<(String, String)>,
    /// An update lies there that the next start puts in place.
    pub waiting: bool,
}

impl Device {
    pub fn find() -> Option<Self> {
        let (board, _) = Board::of_this_device(&Path::new("/").join(phone_boot::BOARDS), &phone_boot::compatible())?;
        let cmdline = phone_boot::told().unwrap_or_default();
        Some(Self { board, slot: phone_boot::slot(&cmdline).map(String::from) })
    }

    fn system(&self) -> Result<String, String> {
        phone_boot::partition(Path::new(BLOCKS), &self.board.system).ok_or_else(|| format!("no partition {}", self.board.system))
    }

    /// The boot partition of the slot this device started from; never the other one.
    fn slotted(&self, name: &str) -> Result<String, String> {
        let slot = self.slot.as_deref().ok_or("the boot loader did not tell the slot")?;
        let name = format!("{name}{slot}");
        phone_boot::partition(Path::new(BLOCKS), &name).ok_or_else(|| format!("no partition {name}"))
    }

    pub fn look(&self) -> Found {
        let Ok(part) = self.system() else { return Found::default() };
        let dev = format!("/dev/{part}");
        let mut found = Found { size: size_of(&part), ..Found::default() };
        if favor_sys::board_kernel::label(Path::new(&dev)).as_deref() != Some(LABEL) {
            return found;
        }
        found.ours = true;
        // The disk is closed for writing at this moment, its journal is not replayed.
        let Ok(root) = mount(&dev, ROOT, "ext4", "ro,noload") else { return found };
        found.free = free(root.path());
        found.start_from = fs::read_to_string(root.path().join("system/start-from")).ok().and_then(|t| {
            let (id, name) = t.split_once('\n')?;
            Some((id.to_string(), name.trim().to_string()))
        });
        found.waiting = root.path().join("system/favor-rootfs.sqsh.pending").is_file();
        found.unfinished = root.path().join(copies::UNFINISHED).exists();
        found.undo = found.unfinished && copies::can_undo(root.path());
        if found.unfinished {
            return found;
        }
        let version = |name: &str| look_into(&root.path().join("system").join(name)).ok().and_then(|m| version_in(m.path()));
        found.version = version(IMAGE);
        found.previous = version(PREVIOUS);
        if favor_config::settings_path(root.path()).is_file() {
            found.language = Some(favor_config::Settings::load(root.path()).locale.language);
        }
        found
    }

    /// Looks at the files of the system partition without changing any.
    pub fn peek<T>(&self, f: impl FnOnce(&Path) -> T) -> Option<T> {
        let dev = format!("/dev/{}", self.system().ok()?);
        if favor_sys::board_kernel::label(Path::new(&dev)).as_deref() != Some(LABEL) {
            return None;
        }
        let root = mount(&dev, ROOT, "ext4", "ro,noload").ok()?;
        Some(f(root.path()))
    }

    /// The boot partitions of the slot in use and their names, for reading; the one with the
    /// kernel first.
    pub fn boot_partitions(&self) -> Result<Vec<(String, PathBuf)>, String> {
        self.board.parts().into_iter().map(|n| Ok((n.to_string(), Path::new("/dev").join(self.slotted(n)?)))).collect()
    }

    /// Puts copies of the whole boot partitions back, in the order of `boot_partitions`.
    pub fn restore_boot(&self, copies: &[PathBuf]) -> Result<(), String> {
        self.with_boot(copies, phone_boot::restore)
    }

    /// `put` gets every file with the partition it is for, all of them open for writing.
    fn with_boot(&self, files: &[PathBuf], put: impl Fn(&[(PathBuf, PathBuf)]) -> Result<(), String>) -> Result<(), String> {
        let parts = self.boot_partitions()?;
        if parts.len() != files.len() {
            return Err("not one image for every boot partition".into());
        }
        let mut open = Vec::new();
        for (name, dev) in &parts {
            let node = dev.file_name().unwrap_or_default().to_string_lossy();
            open.push(Unsealed::new(&node).map_err(|e| format!("{name}: {e}"))?);
        }
        put(&files.iter().cloned().zip(parts.into_iter().map(|(_, dev)| dev)).collect::<Vec<_>>())
    }

    /// The partition a target means, with a file system of ours on it.
    fn volume(&self, target: &Target) -> Result<String, String> {
        match target {
            Target::Inside => self.system(),
            Target::Drive(d) => outside::volume_on(self, d).ok_or_else(|| format!("{d}: not a file system of FavorOS")),
        }
    }

    /// Opens the system partition for writing. The partition must hold our file system.
    pub fn open(&self) -> Result<(Mounted, Unsealed), String> {
        self.open_at(&Target::Inside)
    }

    pub fn open_at(&self, target: &Target) -> Result<(Mounted, Unsealed), String> {
        let part = self.volume(target)?;
        let dev = format!("/dev/{part}");
        if favor_sys::board_kernel::label(Path::new(&dev)).as_deref() != Some(LABEL) {
            return Err(format!("{part}: not a file system of FavorOS"));
        }
        let open = Unsealed::new(&part).map_err(|e| format!("{dev}: {e}"))?;
        // What the last switch-off left unfinished is put in order first.
        let _ = Command::new("e2fsck").args(["-p", &dev]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        Ok((mount(&dev, ROOT, "ext4", "rw,noatime")?, open))
    }

    /// Erases everything on the target: the system partition, or a whole stick or card.
    pub fn format(&self, target: &Target) -> Result<(), String> {
        let node = match target {
            Target::Inside => self.system()?,
            Target::Drive(d) if outside::is_drive(self, d) => d.clone(),
            Target::Drive(d) => return Err(format!("{d}: not there any more")),
        };
        let dev = format!("/dev/{node}");
        let _open = Unsealed::new(&node).map_err(|e| format!("{dev}: {e}"))?;
        let done = Command::new("mkfs.ext4").args(["-q", "-F", "-L", LABEL, "-O", "casefold", &dev]).output().map_err(|e| format!("mkfs.ext4: {e}"))?;
        if !done.status.success() {
            return Err(format!("mkfs.ext4: {}", String::from_utf8_lossy(&done.stderr).trim()));
        }
        if matches!(target, Target::Drive(_)) {
            forget_partitions(&dev)?;
        }
        Ok(())
    }

    /// `e2fsck`: `repair` says whether it may change anything. `true`: the disk is in order.
    pub fn check(&self, repair: bool) -> Result<bool, String> {
        let part = self.system()?;
        let dev = format!("/dev/{part}");
        let _open = if repair { Some(Unsealed::new(&part).map_err(|e| format!("{dev}: {e}"))?) } else { None };
        let code = Command::new("e2fsck").args(["-f", if repair { "-y" } else { "-n" }, &dev]).stdout(Stdio::null()).stderr(Stdio::null()).status().map_err(|e| format!("e2fsck: {e}"))?.code();
        match code {
            Some(0) => Ok(true),
            // Errors were found and corrected (1, 2) or left as they are (4).
            Some(1 | 2) if repair => Ok(true),
            Some(4) => Ok(false),
            c => Err(format!("e2fsck: {}", c.unwrap_or(-1))),
        }
    }

    /// Puts the boot images of the opened system into the boot partitions.
    pub fn write_boot(&self, system: &Path) -> Result<(), String> {
        let images = self.boot_images(system).ok_or("the system has no boot image for this device")?;
        self.with_boot(&images, phone_boot::write)
    }

    /// The boot partitions begin with exactly the images of this system.
    pub fn boot_is_of(&self, system: &Path) -> bool {
        let (Some(images), Ok(parts)) = (self.boot_images(system), self.boot_partitions()) else { return false };
        images.len() == parts.len() && images.iter().zip(&parts).all(|(i, (_, dev))| phone_boot::same_head(i, dev) && phone_boot::same(i, dev).unwrap_or(false))
    }

    pub fn has_recovery_partition(&self) -> bool {
        !self.board.recovery.is_empty() && self.slotted(&self.board.recovery).is_ok()
    }

    /// The same image, told to open the recovery whenever the boot loader takes it from there.
    pub fn write_recovery(&self, system: &Path) -> Result<(), String> {
        if self.board.recovery.is_empty() {
            return Err("this device keeps the recovery of its maker".into());
        }
        let images = self.boot_images(system).ok_or("the system has no boot image for this device")?;
        let part = self.slotted(&self.board.recovery)?;
        let _open = Unsealed::new(&part).map_err(|e| format!("{part}: {e}"))?;
        phone_boot::write_recovery(&images[0], &Path::new("/dev").join(&part))
    }

    /// `boards/NAME/PARTITION.img` of an opened system, if the system knows this device and starts
    /// from the same partitions as the one this recovery came with.
    pub fn boot_images(&self, system: &Path) -> Option<Vec<PathBuf>> {
        let (board, dir) = Board::of_this_device(&system.join(phone_boot::BOARDS), std::slice::from_ref(&self.board.compatible))?;
        let images: Vec<PathBuf> = board.parts().iter().map(|n| dir.join(format!("{n}.img"))).collect();
        (board.parts() == self.board.parts() && images.iter().all(|p| p.is_file())).then_some(images)
    }
}

/// A drive that was erased as a whole has no partitions any more.
fn forget_partitions(dev: &str) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(dev).map_err(|e| format!("{dev}: {e}"))?;
    let mut last = std::io::Error::from(std::io::ErrorKind::Other);
    for _ in 0..20 {
        // SAFETY: BLKRRPART takes no argument.
        if unsafe { libc::ioctl(f.as_raw_fd(), 0x125f as _) } == 0 {
            return Ok(());
        }
        last = std::io::Error::last_os_error();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(format!("{dev}: {last}"))
}

fn room(at: &Path) -> (u64, u64) {
    let Ok(p) = CString::new(at.as_os_str().as_encoded_bytes()) else { return (0, 0) };
    // SAFETY: statvfs fills the zeroed structure.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(p.as_ptr(), &mut s) != 0 {
            return (0, 0);
        }
        let unit = s.f_frsize as u64;
        (s.f_bavail as u64 * unit, (s.f_blocks as u64).saturating_sub(s.f_bfree as u64) * unit)
    }
}

pub fn free(at: &Path) -> u64 {
    room(at).0
}

pub fn used(at: &Path) -> u64 {
    room(at).1
}

/// What the maker calls the drive this partition is on: "SanDisk Ultra".
pub fn name_of(partition: &str) -> String {
    let Ok(at) = fs::canonicalize(format!("{BLOCKS}/{partition}")) else { return String::new() };
    let disk = if at.join("partition").exists() { at.parent().map(Path::to_path_buf).unwrap_or(at) } else { at };
    let say = |f: &str| fs::read_to_string(disk.join("device").join(f)).unwrap_or_default().trim().to_string();
    // A card tells a name, a stick its maker and its model.
    [say("vendor"), say("model"), say("name")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Partitions of USB sticks and cards, for reading files from them.
pub fn plugged() -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(BLOCKS)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| fs::canonicalize(e.path()).is_ok_and(|p| p.components().any(|c| { let c = c.as_os_str().to_string_lossy(); c.starts_with("usb") || c.starts_with("mmc") })))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("sd") || n.starts_with("mmcblk"))
        .collect();
    all.sort();
    // A disk with partitions is not a volume itself.
    let whole: Vec<String> = all.iter().filter(|n| all.iter().any(|o| o != *n && o.starts_with(n.as_str()))).cloned().collect();
    all.retain(|n| !whole.contains(n));
    all
}

pub fn mount_plugged(name: &str, write: bool) -> Result<Mounted, String> {
    let (dev, at) = (format!("/dev/{name}"), format!("/run/rescue/usb-{name}"));
    let how = if write { "rw" } else { "ro" };
    let mut last = String::new();
    for kind in ["vfat", "exfat", "ntfs3", "ext4"] {
        match mount(&dev, &at, kind, how) {
            Ok(m) => return Ok(m),
            Err(e) => last = e,
        }
    }
    Err(last)
}
