//! Phones and players connected over USB in file transfer mode (MTP): listed with the drives,
//! opened as a folder through `go-mtpfs` (FUSE, run as the person) in
//! `/run/media/<name>` like other drives (Files runs as the system; the person's programs reach
//! it too) or, started by the person, `$XDG_RUNTIME_DIR/favor-phones/<name>`; ejected with
//! `fusermount -u`.

use crate::disks::DiskItem;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// File system type shown for a phone (the sidebar draws a phone for it).
pub const FS_TYPE: &str = "mtp";
const ID_PREFIX: &str = "phone:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phone {
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
}

impl Phone {
    pub fn id(&self) -> String {
        format!("{ID_PREFIX}{}", if self.serial.is_empty() { &self.product } else { &self.serial })
    }

    fn folder(&self) -> String {
        let name: String = self
            .product
            .chars()
            .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ') { c } else { '_' })
            .collect();
        let name = name.trim().trim_matches('.').to_string();
        if name.is_empty() { "Phone".into() } else { name }
    }

    pub fn mount_point(&self) -> PathBuf {
        mount_root().join(self.folder())
    }

    /// go-mtpfs matches a regular expression against "manufacturer/product/serial", with the
    /// names the phone gives over MTP (not always those of USB); the USB serial number is in it.
    fn dev_filter(&self) -> String {
        let q = |s: &str| {
            s.chars().map(|c| if "\\.+*?()|[]{}^$".contains(c) { format!("\\{c}") } else { c.to_string() }).collect::<String>()
        };
        if self.serial.is_empty() { q(&self.product) } else { q(&self.serial) }
    }
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

fn mount_root() -> PathBuf {
    if is_root() { PathBuf::from("/run/media") } else { runtime_dir().join("favor-phones") }
}

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })))
}

/// Connected USB devices with an MTP interface (class 6/1/1 or named "MTP").
pub fn list_phones() -> Vec<Phone> {
    list_phones_in(Path::new("/sys/bus/usb/devices"))
}

fn list_phones_in(root: &Path) -> Vec<Phone> {
    let read = |p: PathBuf| fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default();
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(root) else { return out };
    let mut devs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    devs.sort();
    for dev in devs {
        let name = dev.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Devices ("1-4"), not their interfaces ("1-4:1.0") or the root hubs ("usb1").
        if name.contains(':') || name.starts_with("usb") || !dev.join("idVendor").exists() {
            continue;
        }
        let mtp = fs::read_dir(&dev).into_iter().flatten().flatten().any(|e| {
            let f = e.file_name().to_string_lossy().into_owned();
            let i = e.path();
            f.starts_with(&format!("{name}:"))
                && ((read(i.join("bInterfaceClass")) == "06"
                    && read(i.join("bInterfaceSubClass")) == "01"
                    && read(i.join("bInterfaceProtocol")) == "01")
                    || read(i.join("interface")) == "MTP")
        });
        if mtp {
            out.push(Phone {
                manufacturer: read(dev.join("manufacturer")),
                product: read(dev.join("product")),
                serial: read(dev.join("serial")),
            });
        }
    }
    out
}

/// Mount points of go-mtpfs (go-fuse names its file system "rawBridge") in `mount_root()`.
fn phone_mounts(mounts: &str, root: &Path) -> Vec<PathBuf> {
    mounts
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (_, mp, fs) = (it.next()?, it.next()?, it.next()?);
            let mp = PathBuf::from(mp.replace("\\040", " "));
            (fs == "fuse.rawBridge" && mp.parent() == Some(root)).then_some(mp)
        })
        .collect()
}

fn mounted(mp: &Path) -> bool {
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    phone_mounts(&mounts, &mount_root()).iter().any(|m| m == mp)
}

fn unmount_lazy(mp: &Path) {
    let _ = Command::new("fusermount").arg("-uz").arg(mp).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let _ = fs::remove_dir(mp);
}

/// A phone pulled out without «Eject» leaves a dead folder: it goes.
fn drop_unplugged(phones: &[Phone]) {
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    for mp in phone_mounts(&mounts, &mount_root()) {
        if !phones.iter().any(|p| p.mount_point() == mp) {
            unmount_lazy(&mp);
        }
    }
}

/// The phones as drives of the sidebar.
pub fn disk_items() -> Vec<DiskItem> {
    let phones = list_phones();
    drop_unplugged(&phones);
    phones
        .into_iter()
        .map(|p| {
            let mp = p.mount_point();
            let on = mounted(&mp);
            let (total, free) = if on { crate::fsops::space(&mp).unwrap_or((0, 0)) } else { (0, 0) };
            DiskItem {
                id: p.id(),
                label: if p.product.is_empty() { "Phone".into() } else { p.product.clone() },
                device: None,
                parent_device: None,
                mount_point: on.then_some(mp),
                fs_type: FS_TYPE.into(),
                total,
                free,
                removable: true,
                is_system: false,
            }
        })
        .collect()
}

pub fn is_phone(disk: &DiskItem) -> bool {
    disk.id.starts_with(ID_PREFIX)
}

/// Opens the phone as a folder. The phone must be unlocked: Android shows no files before.
pub fn mount(disk: &DiskItem) -> Result<PathBuf, String> {
    let phone = list_phones().into_iter().find(|p| p.id() == disk.id).ok_or("The phone is not connected")?;
    let mp = phone.mount_point();
    if mounted(&mp) {
        // Plugged in again after being pulled out: the old connection is dead.
        if fs::read_dir(&mp).is_ok() {
            return Ok(mp);
        }
        unmount_lazy(&mp);
    }
    fs::create_dir_all(&mp).map_err(|e| format!("{}: {e}", mp.display()))?;
    let log = std::env::temp_dir().join(format!("favor-phone-{}.log", unsafe { libc::geteuid() }));
    let err = fs::File::create(&log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let mut cmd = Command::new("go-mtpfs");
    if is_root() {
        cmd.arg("-allow-other");
    }
    // Its own process group: the phone stays open when Files is closed.
    use std::os::unix::process::CommandExt;
    let mut child = cmd
        .process_group(0)
        .arg("-dev")
        .arg(phone.dev_filter())
        .arg(&mp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err)
        .spawn()
        .map_err(|e| format!("go-mtpfs: {e}"))?;
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until {
        if mounted(&mp) {
            // go-mtpfs stays as the file system: reaped by a thread when it ends.
            std::thread::spawn(move || child.wait());
            return Ok(mp);
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_dir(&mp);
    let text = fs::read_to_string(&log).unwrap_or_default();
    Err(if text.contains("LIBUSB_ERROR_ACCESS") || text.contains("permission") {
        "No access to the phone".into()
    } else {
        "Unlock the phone and choose «File transfer» in its USB notification".into()
    })
}

pub fn eject(mount_point: &Path) -> Result<(), String> {
    // SAFETY: POSIX sync; no arguments.
    unsafe { libc::sync() };
    let out = Command::new("fusermount").arg("-u").arg(mount_point).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        let _ = fs::remove_dir(mount_point);
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_phones_by_their_mtp_interface() {
        let t = tempfile::tempdir().unwrap();
        let w = |rel: &str, text: &str| {
            let p = t.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        w("1-4/idVendor", "2717\n");
        w("1-4/manufacturer", "Xiaomi\n");
        w("1-4/product", "POCO F9 Ultra\n");
        w("1-4/serial", "93a5851e\n");
        w("1-4/1-4:1.0/bInterfaceClass", "06\n");
        w("1-4/1-4:1.0/bInterfaceSubClass", "01\n");
        w("1-4/1-4:1.0/bInterfaceProtocol", "01\n");
        w("1-4/1-4:1.1/interface", "ADB Interface\n");
        // A keyboard.
        w("1-5/idVendor", "046d\n");
        w("1-5/1-5:1.0/bInterfaceClass", "03\n");
        let phones = list_phones_in(t.path());
        assert_eq!(phones.len(), 1);
        assert_eq!(phones[0].id(), "phone:93a5851e");
        assert_eq!(phones[0].dev_filter(), "93a5851e");
        assert!(phones[0].mount_point().ends_with("POCO F9 Ultra"));
    }

    #[test]
    fn only_go_mtpfs_mounts_in_the_phone_folder_count() {
        let mounts = "rawBridge /run/media/POCO\\040F9\\040Ultra fuse.rawBridge rw,nosuid 0 0\n\
                      rclone: /run/media/sftp fuse.rclone rw 0 0\n\
                      rawBridge /home/a/x fuse.rawBridge rw 0 0\n";
        assert_eq!(phone_mounts(mounts, Path::new("/run/media")), [PathBuf::from("/run/media/POCO F9 Ultra")]);
    }
}
