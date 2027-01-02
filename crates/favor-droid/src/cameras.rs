//! The PC's cameras inside Android: nodes of its own there, made at the start and whenever a camera
//! is plugged in. Bare sensors of a tablet or a phone give no picture of their own: for each there
//! is a socket in place of a node, and behind it our camera program, which makes the picture and
//! wakes the sensor only while someone looks. Which programs may look through them, Android itself asks and remembers.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{chown, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::access;
use crate::config::UserPaths;

/// Android's number for the group of its camera service.
const AID_CAMERA: u32 = 1006;

/// Numbers of the sockets in Android: far from those of nodes.
const FIRST_SENSOR: u32 = 1000;

/// `video0`, `video1`… of a folder of devices.
fn cameras(dev: &Path) -> BTreeSet<String> {
    let names = fs::read_dir(dev).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    names.filter(|n| n.strip_prefix("video").is_some_and(|d| d.parse::<u32>().is_ok_and(|n| n < FIRST_SENSOR))).collect()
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

/// How many cameras of the case there are. Only a machine with bare sensors is asked.
fn sensors(paths: &UserPaths) -> usize {
    let bare = |e: fs::DirEntry| e.file_name().to_string_lossy().starts_with("v4l-subdev");
    if !fs::read_dir("/dev").into_iter().flatten().flatten().any(bare) {
        return 0;
    }
    let out = access::user_command(paths, "favor-camera").arg("feed").stdin(Stdio::null()).stderr(Stdio::null()).output();
    out.map_or(0, |o| String::from_utf8_lossy(&o.stdout).lines().count())
}

/// Serves one camera of the case until the bridge ends.
fn serve(paths: &UserPaths, dev: &Path, number: usize) -> std::io::Result<()> {
    let path = dev.join(format!("video{}", FIRST_SENSOR + number as u32));
    let _ = fs::remove_file(&path);
    // Made aside and moved in: Android opens it at once, and it must be its own by then.
    let aside = dev.join(format!(".camera{number}"));
    let _ = fs::remove_file(&aside);
    let l = UnixListener::bind(&aside)?;
    chown(&aside, None, Some(AID_CAMERA))?;
    fs::set_permissions(&aside, fs::Permissions::from_mode(0o660))?;
    fs::rename(&aside, &path)?;
    let p = paths.clone();
    std::thread::spawn(move || {
        for link in l.incoming().flatten() {
            // Only the camera service of Android, never a program: it is what asks for permission.
            if crate::daemon::peer_uid(&link).is_none_or(|u| u >= 10_000) {
                continue;
            }
            let p = p.clone();
            std::thread::spawn(move || {
                let child = access::ends_with_us(&mut access::user_command(&p, "favor-camera")).args(["feed", &number.to_string()]).stdin(OwnedFd::from(link)).stdout(Stdio::null()).spawn();
                match child {
                    Ok(mut c) => drop(c.wait()),
                    Err(e) => eprintln!("[favor-droid] camera: {e}"),
                }
            });
        }
    });
    Ok(())
}

/// Follows cameras plugged in and out for as long as the bridge runs.
pub fn follow(paths: UserPaths) {
    let inside = paths.rootfs_dir.join("dev");
    std::thread::spawn(move || {
        for n in 0..sensors(&paths) {
            if let Err(e) = serve(&paths, &inside, n) {
                eprintln!("[favor-droid] camera {n}: {e}");
            }
        }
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
        for name in ["video0", "video12", "video1000", "video", "videocard", "sda"] {
            fs::write(tmp.path().join(name), "").unwrap();
        }
        assert_eq!(cameras(tmp.path()), BTreeSet::from(["video0".to_string(), "video12".into()]));
        // What the PC has no longer goes away inside.
        let dev = tempfile::tempdir().unwrap();
        sync(dev.path(), tmp.path());
        assert!(cameras(tmp.path()).is_empty());
        assert!(tmp.path().join("videocard").exists() && tmp.path().join("video1000").exists());
    }
}
