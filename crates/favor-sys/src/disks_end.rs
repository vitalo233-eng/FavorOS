//! The disks at the very end, when all programs are gone: everything written, every file system
//! closed. The image of the running system and the swap file lie on the data disk, so it stays in
//! use to the last moment and unmounting its folders does not close it: at the next start its
//! journal had to be replayed, and what was changed in its header behind it was lost.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

/// /proc/mounts and /proc/swaps write a space and the like as `\040`.
fn plain(field: &str) -> String {
    let b = field.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let code = b.get(i + 1..i + 4).filter(|_| b[i] == b'\\').and_then(|d| std::str::from_utf8(d).ok()).and_then(|d| u8::from_str_radix(d, 8).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 4 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Swap files. Partitions keep no file system open.
fn swap_files(swaps: &str) -> Vec<String> {
    swaps.lines().skip(1).filter_map(|l| { let mut f = l.split_whitespace(); Some((f.next()?, f.next()?)) }).filter(|(_, kind)| *kind == "file").map(|(name, _)| plain(name)).collect()
}

/// Where the disks open for writing are mounted: one place of each, the last one.
fn written(mounts: &str) -> Vec<String> {
    let mut seen = Vec::new();
    mounts.lines().rev().filter_map(|l| {
        let mut f = l.split(' ');
        let (dev, at, _, how) = (f.next()?, f.next()?, f.next()?, f.next()?);
        (dev.starts_with("/dev/") && how.split(',').any(|o| o == "rw") && !seen.contains(&dev)).then(|| {
            seen.push(dev);
            plain(at)
        })
    }).collect()
}

fn mounts() -> String {
    fs::read_to_string("/proc/mounts").unwrap_or_default()
}

fn read_only(at: &str) -> bool {
    let Ok(at) = CString::new(at) else { return false };
    // SAFETY: a plain system call, the string lives through it.
    unsafe { libc::mount(std::ptr::null(), at.as_ptr(), std::ptr::null(), libc::MS_REMOUNT | libc::MS_RDONLY, std::ptr::null()) == 0 }
}

/// Has the kernel make every file system read-only, those too that are mounted nowhere any more.
/// Its own thread does it: waits until it says so.
fn all_read_only(limit: Duration) -> bool {
    let mut log = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg").ok();
    if let Some(l) = &log {
        use std::os::fd::AsRawFd;
        // SAFETY: a plain system call; from here on only what comes after.
        unsafe { libc::lseek(l.as_raw_fd(), 0, libc::SEEK_END) };
    }
    if File::options().write(true).open("/proc/sysrq-trigger").and_then(|mut f| f.write_all(b"u")).is_err() {
        return false;
    }
    let (end, mut line) = (Instant::now() + limit, [0u8; 8192]);
    while Instant::now() < end {
        match log.as_mut().map(|l| l.read(&mut line)) {
            Some(Ok(n)) if String::from_utf8_lossy(&line[..n]).contains("Emergency Remount complete") => return true,
            // More of the log may be there already; a lost piece of it is an error, too.
            Some(Ok(n)) if n > 0 => {}
            Some(Err(e)) if e.raw_os_error() == Some(libc::EPIPE) => {}
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    false
}

/// Closes the disks. Gives what stayed open for writing.
pub fn close() -> Vec<String> {
    for f in swap_files(&fs::read_to_string("/proc/swaps").unwrap_or_default()) {
        if let Ok(f) = CString::new(f) {
            // SAFETY: a plain system call, the string lives through it.
            unsafe { libc::swapoff(f.as_ptr()) };
        }
    }
    // SAFETY: no arguments.
    unsafe { libc::sync() };
    for at in written(&mounts()) {
        read_only(&at);
    }
    all_read_only(Duration::from_secs(5));
    written(&mounts())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_is_closed_once_and_only_when_it_is_written_to() {
        let m = "overlay / overlay rw,relatime,upperdir=/mnt/rw/upper 0 0\n\
                 proc /proc proc rw 0 0\n\
                 /dev/sda34 /var/lib/favoros ext4 rw,relatime 0 0\n\
                 /dev/sda34 /home ext4 rw,relatime 0 0\n\
                 /dev/sdb1 /run/media/a\\040b exfat rw,nosuid 0 0\n\
                 /dev/loop0 /mnt/ro squashfs ro,relatime,errors=continue 0 0\n";
        assert_eq!(written(m), ["/run/media/a b", "/home"]);
    }

    #[test]
    fn only_swap_files_are_switched_off() {
        let s = "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n\
                 /dev/zram0                              partition\t11367752\t0\t\t100\n\
                 /var/lib/favoros/system/swap\\040file        file\t\t5683872\t\t0\t\t10\n";
        assert_eq!(swap_files(s), ["/var/lib/favoros/system/swap file"]);
        assert!(swap_files("").is_empty());
    }

    #[test]
    fn a_backslash_that_is_no_code_stays() {
        assert_eq!(plain("/a\\x\\04"), "/a\\x\\04");
    }
}
