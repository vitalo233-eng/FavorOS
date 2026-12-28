//! The PC's cameras inside Android: nodes of its own there, made at the start and whenever a camera
//! is plugged in. Which programs may look through them, Android itself asks and remembers.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Android's number for the group of its camera service.
const AID_CAMERA: u32 = 1006;

/// `video0`, `video1`… of a folder of devices.
fn cameras(dev: &Path) -> BTreeSet<String> {
    let names = fs::read_dir(dev).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    names.filter(|n| n.strip_prefix("video").is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))).collect()
}

/// A node for the same device. Its group is right from the first moment: Android opens it at once.
pub fn make(src: &Path, dst: &Path, group: u32) {
    let Ok(meta) = fs::metadata(src) else { return };
    let Ok(path) = CString::new(dst.as_os_str().as_bytes()) else { return };
    if !meta.file_type().is_char_device() {
        return;
    }
    // SAFETY: plain system calls with a valid path; the thread returns to the group it had.
    unsafe {
        let old = libc::setfsgid(group) as u32;
        let mask = libc::umask(0);
        libc::mknod(path.as_ptr(), libc::S_IFCHR | 0o660, meta.rdev() as libc::dev_t);
        libc::umask(mask);
        libc::setfsgid(old);
    }
}

/// Makes the cameras of `inside` the same as those of `dev`.
pub fn sync(dev: &Path, inside: &Path) {
    let (have, there) = (cameras(dev), cameras(inside));
    let number = |p: PathBuf| fs::metadata(p).map(|m| m.rdev()).ok();
    for gone in there.iter().filter(|n| !have.contains(*n) || number(dev.join(n)) != number(inside.join(n))) {
        let _ = fs::remove_file(inside.join(gone));
    }
    for new in have.iter().filter(|n| !inside.join(n).exists()) {
        make(&dev.join(new), &inside.join(new), AID_CAMERA);
    }
}

/// Follows cameras plugged in and out for as long as the bridge runs.
pub fn follow(inside: PathBuf) {
    std::thread::spawn(move || {
        let dev = Path::new("/dev");
        // SAFETY: a descriptor of our own, a constant path, a buffer of the length said.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 || unsafe { libc::inotify_add_watch(fd, c"/dev".as_ptr(), libc::IN_CREATE | libc::IN_DELETE) } < 0 {
            return;
        }
        sync(dev, &inside);
        let mut buf = [0u8; 4096];
        while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {
            // A camera makes several nodes, one after another.
            std::thread::sleep(Duration::from_millis(300));
            sync(dev, &inside);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_cameras_are_taken() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["video0", "video12", "video", "videocard", "sda"] {
            fs::write(tmp.path().join(name), "").unwrap();
        }
        assert_eq!(cameras(tmp.path()), BTreeSet::from(["video0".to_string(), "video12".into()]));
        // What the PC has no longer goes away inside.
        let dev = tempfile::tempdir().unwrap();
        sync(dev.path(), tmp.path());
        assert!(cameras(tmp.path()).is_empty());
        assert!(tmp.path().join("videocard").exists());
    }
}
