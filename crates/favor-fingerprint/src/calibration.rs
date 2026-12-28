//! Factory calibration of a reader that keeps it in files on `persist`. It is copied once into
//! the folder of the applications ([`crate::files`]) and lives there from then on: the
//! application changes its copy, `persist` is only read.

use std::ffi::CString;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const PARTITION: &str = "/dev/disk/by-partlabel/persist";
/// All files together; there are 4 MB of them.
const MOST: u64 = 32 << 20;
const BLKROSET: libc::c_ulong = 0x125d;
const BLKROGET: libc::c_ulong = 0x125e;

fn other(e: &str) -> Error {
    Error::other(e.to_string())
}

/// Where the copy of `folder` is kept.
pub fn place(root: &Path, folder: &str) -> PathBuf {
    root.join("persist").join(folder)
}

/// Copies the files of `from`, all or none.
fn copy_all(from: &Path, to: &Path) -> Result<usize> {
    let part = to.with_extension("part");
    match std::fs::remove_dir_all(&part) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    DirBuilder::new().recursive(true).mode(0o700).create(&part)?;
    let (mut files, mut left) = (0, MOST);
    for f in std::fs::read_dir(from)? {
        let f = f?;
        if !f.file_type()?.is_file() {
            continue;
        }
        let mut out = OpenOptions::new().write(true).create_new(true).mode(0o600).open(part.join(f.file_name()))?;
        let n = std::io::copy(&mut File::open(f.path())?.take(left + 1), &mut out)?;
        left = left.checked_sub(n).ok_or_else(|| other("the calibration is too large"))?;
        out.flush()?;
        out.sync_all()?;
        files += 1;
    }
    if files == 0 {
        std::fs::remove_dir(&part)?;
        return Err(other("no calibration on this device"));
    }
    File::open(&part)?.sync_all()?;
    std::fs::rename(&part, to)?;
    if let Some(d) = to.parent() {
        File::open(d)?.sync_all()?;
    }
    Ok(files)
}

/// `persist` for reading. The kernel refuses every write to the partition meanwhile: even
/// `ro,noload` alone would clean up on it.
struct Persist {
    device: File,
    was: libc::c_int,
    at: Option<CString>,
}

impl Persist {
    fn open(at: &Path) -> Result<Self> {
        let device = File::open(PARTITION)?;
        let m = device.metadata()?;
        if !m.file_type().is_block_device() {
            return Err(other("persist is not a partition"));
        }
        // Locked under somebody who writes there, it would lose what he writes.
        let id = format!("{}:{}", libc::major(m.rdev()), libc::minor(m.rdev()));
        if std::fs::read_to_string("/proc/self/mountinfo")?.lines().any(|l| l.split(' ').nth(2) == Some(&id)) {
            return Err(other("persist is mounted by another program"));
        }
        let mut was: libc::c_int = 0;
        // SAFETY: writes one int.
        if unsafe { libc::ioctl(device.as_raw_fd(), BLKROGET as _, &mut was) } != 0 {
            return Err(Error::last_os_error());
        }
        let on: libc::c_int = 1;
        // SAFETY: reads one int.
        if unsafe { libc::ioctl(device.as_raw_fd(), BLKROSET as _, &on) } != 0 {
            return Err(Error::last_os_error());
        }
        let mut p = Self { device, was, at: None };
        DirBuilder::new().recursive(true).mode(0o700).create(at)?;
        let c = |s: &[u8]| CString::new(s).map_err(|_| other("name"));
        let (src, dst) = (c(PARTITION.as_bytes())?, c(at.as_os_str().as_encoded_bytes())?);
        let flags = libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        // SAFETY: valid strings.
        if unsafe { libc::mount(src.as_ptr(), dst.as_ptr(), c"ext4".as_ptr(), flags, c"noload".as_ptr().cast()) } != 0 {
            return Err(Error::last_os_error());
        }
        p.at = Some(dst);
        Ok(p)
    }
}

impl Drop for Persist {
    fn drop(&mut self) {
        if let Some(at) = &self.at {
            // SAFETY: a valid string. Not detached: the partition is opened for writing below.
            if unsafe { libc::umount2(at.as_ptr(), 0) } != 0 {
                return;
            }
        }
        // SAFETY: reads one int.
        unsafe { libc::ioctl(self.device.as_raw_fd(), BLKROSET as _, &self.was) };
    }
}

/// Copies `folder` of `persist`, unless there is a copy already. Returns how many files.
pub fn copy(root: &Path, folder: &str) -> Result<Option<usize>> {
    if folder.is_empty() || folder.starts_with('.') || folder.contains('/') {
        return Err(other("name of the folder"));
    }
    let to = place(root, folder);
    if to.is_dir() {
        return Ok(None);
    }
    let at = Path::new("/run/favor-fingerprint/persist");
    let _persist = Persist::open(at)?;
    copy_all(&at.join(folder), &to).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn all_or_nothing_and_once() {
        let d = tempfile::tempdir().unwrap();
        let (from, root) = (d.path().join("goodix"), d.path().join("root"));
        let to = place(&root, "goodix");
        std::fs::create_dir_all(from.join("inner")).unwrap();
        assert!(copy_all(&from, &to).is_err());
        assert!(!to.exists());
        std::fs::write(from.join("cali_data.so"), "abc").unwrap();
        std::fs::write(from.join("cali_data.so.bak"), "ab").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", from.join("link")).unwrap();
        // Left over from a copy that was cut off.
        std::fs::create_dir_all(to.with_extension("part")).unwrap();
        std::fs::write(to.with_extension("part").join("cali_data.so"), "a").unwrap();
        assert_eq!(copy_all(&from, &to).unwrap(), 2);
        assert_eq!(std::fs::read(to.join("cali_data.so")).unwrap(), b"abc");
        assert_eq!(std::fs::metadata(to.join("cali_data.so")).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!to.join("link").exists() && !to.with_extension("part").exists());
        // The copy is there: `persist` is not opened at all.
        assert_eq!(copy(&root, "goodix").unwrap(), None);
        for bad in ["", "..", "a/b", ".x"] {
            assert!(copy(&root, bad).is_err(), "{bad}");
        }
    }
}
