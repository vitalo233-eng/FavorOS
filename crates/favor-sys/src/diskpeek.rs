//! Looking into a disk without changing a byte on it.

use std::fs::File;
use std::os::fd::AsRawFd;

const BLKROSET: libc::c_ulong = 0x125d;
const BLKROGET: libc::c_ulong = 0x125e;

fn set_read_only(dev: &File, on: bool) -> bool {
    let v: libc::c_int = on.into();
    // SAFETY: BLKROSET reads one int.
    unsafe { libc::ioctl(dev.as_raw_fd(), BLKROSET as _, &v) == 0 }
}

/// Runs `mount` (which opens an ext4 disk with `ro,noload`) while the kernel refuses every write
/// to `dev`; `false` when the disk could not be locked.
///
/// `ro,noload` alone is not enough: the kernel still removes deleted files that were in use at
/// the last shutdown (after an update that is the old system image), past the journal. The next
/// ordinary mount replays the journal over that, and the disk is damaged.
pub fn mount_untouched(dev: &str, mount: impl FnOnce() -> bool) -> bool {
    let Ok(f) = File::open(dev) else { return false };
    let mut before: libc::c_int = 0;
    // SAFETY: BLKROGET writes one int.
    let known = unsafe { libc::ioctl(f.as_raw_fd(), BLKROGET as _, &mut before) } == 0;
    if known && before != 0 {
        return mount();
    }
    if !set_read_only(&f, true) {
        return false;
    }
    let ok = mount();
    set_read_only(&f, false);
    ok
}
