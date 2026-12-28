//! What works from the first start without internet: the Ubuntu, Fedora and Arch boxes.
//!
//! They lie on the installation media next to the system image, not inside it: they belong to the
//! person, who changes them. The installer unpacks them, a live session uses them from the media,
//! and an installed system that lacks them downloads them in the background (`favor-box fill`).
//! Android is a part of the system image.

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The boxes every FavorOS has. They stay when their last program is removed.
pub const BOXES: [&str; 3] = ["ubuntu", "fedora", "arch"];
/// Left free on the disk whatever is unpacked or downloaded without a question.
pub const KEEP_FREE: u64 = 12 << 30;

const MEDIA: &str = "/boot/live/live";
const BOX_IMAGE: &str = "favor-boxes.sqsh";
const LIVE_MOUNT: &str = "/run/favor-extras";

pub fn free_bytes(dir: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = CString::new(dir.as_os_str().as_bytes()) else { return 0 };
    // SAFETY: a valid path and a zeroed struct for the answer.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut s) != 0 {
            return 0;
        }
        s.f_bavail as u64 * s.f_frsize as u64
    }
}

/// Turns off «A and a are one name» for a new, empty folder: Linux systems have files that differ
/// only in the case of a letter, and folders inside inherit it.
pub fn clear_casefold(dir: &Path) {
    const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
    const FS_IOC_SETFLAGS: libc::c_ulong = 0x4008_6602;
    const FS_CASEFOLD_FL: libc::c_long = 0x4000_0000;
    let Ok(f) = fs::File::open(dir) else { return };
    use std::os::unix::io::AsRawFd;
    let mut flags: libc::c_long = 0;
    // SAFETY: ioctl on an open directory with a valid pointer.
    unsafe {
        if libc::ioctl(f.as_raw_fd(), FS_IOC_GETFLAGS, &mut flags) == 0 && flags & FS_CASEFOLD_FL != 0 {
            flags &= !FS_CASEFOLD_FL;
            libc::ioctl(f.as_raw_fd(), FS_IOC_SETFLAGS, &flags);
        }
    }
}

/// Unpacks one folder of `image` into `tmp`, owners and holes kept.
fn unpack(image: &Path, inside: &str, tmp: &Path) -> Result<PathBuf, String> {
    let _ = fs::remove_dir_all(tmp);
    fs::create_dir_all(tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    clear_casefold(tmp);
    let out = Command::new("unsquashfs")
        .args(["-no-progress", "-quiet", "-force", "-d"])
        .arg(tmp)
        .arg(image)
        .arg(inside)
        .output()
        .map_err(|e| format!("unsquashfs: {e}"))?;
    if !out.status.success() {
        return Err(format!("{inside}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let dir = tmp.join(inside);
    if dir.is_dir() { Ok(dir) } else { Err(format!("{inside} is not on the media")) }
}

fn rename(from: &Path, to: &Path) -> Result<(), String> {
    fs::rename(from, to).map_err(|e| format!("{}: {e}", to.display()))
}

fn put_box(image: &Path, root: &Path, tmp: &Path, id: &str) -> Result<(), String> {
    let boxes = root.join("boxes");
    let to = boxes.join(id);
    if to.join("rootfs/etc/os-release").exists() && !to.join(".partial").exists() {
        return Ok(());
    }
    let from = unpack(image, &format!("boxes/{id}"), tmp)?;
    fs::create_dir_all(&boxes).map_err(|e| format!("{}: {e}", boxes.display()))?;
    if to.exists() {
        fs::remove_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
    }
    rename(&from, &to)
}

/// Puts what the media has and the FavorOS drive mounted at `root` lacks. Returns what did not
/// work out: the system is complete without it and gets it over the network later.
pub fn install(root: &Path, on_box: impl FnMut(&str)) -> Vec<String> {
    install_from(Path::new(MEDIA), root, on_box)
}

fn install_from(media: &Path, root: &Path, mut on_box: impl FnMut(&str)) -> Vec<String> {
    let tmp = root.join(".favor-extras");
    let image = media.join(BOX_IMAGE);
    let Ok(size) = fs::metadata(&image).map(|m| m.len()) else { return vec![] };
    let mut failed = vec![];
    for id in BOXES {
        if free_bytes(root) < size.saturating_mul(4) + KEEP_FREE {
            failed.push(format!("{id}: too little room"));
            continue;
        }
        on_box(id);
        failed.extend(put_box(&image, root, &tmp, id).err());
    }
    let _ = fs::remove_dir_all(&tmp);
    failed
}

/// A live session: the boxes straight from the media, changes in memory.
pub fn attach_live(root: &Path) {
    let run = |cmd: &mut Command| cmd.status().is_ok_and(|s| s.success());
    let mount = |name: &str, to: &Path| {
        let image = Path::new(MEDIA).join(name);
        image.is_file()
            && fs::create_dir_all(to).is_ok()
            && run(Command::new("mount").args(["-t", "squashfs", "-o", "loop,ro"]).arg(&image).arg(to))
    };
    let boxes = Path::new(LIVE_MOUNT).join("boxes");
    if mount(BOX_IMAGE, &boxes) {
        for id in BOXES {
            let lower = boxes.join("boxes").join(id);
            let to = root.join("boxes").join(id);
            let rw = root.join("boxes/.live").join(id);
            let (upper, work) = (rw.join("upper"), rw.join("work"));
            if !lower.is_dir() || [&to, &upper, &work].iter().any(|d| fs::create_dir_all(d).is_err()) {
                continue;
            }
            let options = format!("lowerdir={},upperdir={},workdir={}", lower.display(), upper.display(), work.display());
            if !run(Command::new("mount").args(["-t", "overlay", "overlay", "-o", &options]).arg(&to)) {
                let _ = fs::remove_dir(&to);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: PathBuf, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn pack(from: &Path, to: &Path) -> bool {
        Command::new("mksquashfs").arg(from).arg(to).args(["-noappend", "-quiet", "-no-progress"]).output().is_ok_and(|o| o.status.success())
    }

    #[test]
    fn media_gives_what_is_missing_and_keeps_what_is_there() {
        let t = tempfile::tempdir().unwrap();
        let (media, src, root) = (t.path().join("media"), t.path().join("src"), t.path().join("root"));
        fs::create_dir_all(&media).unwrap();
        fs::create_dir_all(&root).unwrap();
        for id in BOXES {
            write(src.join("b/boxes").join(id).join("rootfs/etc/os-release"), "fresh");
        }
        if !pack(&src.join("b"), &media.join(BOX_IMAGE)) || free_bytes(&root) < KEEP_FREE * 2 {
            return; // no squashfs-tools or no room here
        }
        write(root.join("boxes/arch/rootfs/etc/os-release"), "mine");
        let read = |p: &str| fs::read_to_string(root.join(p)).unwrap();

        assert_eq!(install_from(&media, &root, |_| ()), Vec::<String>::new());
        assert_eq!(read("boxes/arch/rootfs/etc/os-release"), "mine");
        assert_eq!(read("boxes/ubuntu/rootfs/etc/os-release"), "fresh");
        assert!(!root.join(".favor-extras").exists());
    }

    /// The real files, as the installer puts them on a disk (as root):
    /// `FAVOR_MEDIA=… FAVOR_TARGET=… <test program> real_media --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_media() {
        let dir = |v: &str| PathBuf::from(std::env::var(v).expect(v));
        let failed = install_from(&dir("FAVOR_MEDIA"), &dir("FAVOR_TARGET"), |id| println!("{id}"));
        assert!(failed.is_empty(), "{failed:?}");
    }
}
