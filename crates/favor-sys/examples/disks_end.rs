//! A trial for a device: ends everything as favor-init does, closes the disks with the same code and
//! restarts. The next start tells: `dmesg | grep "recovery complete"` finds nothing.
//! `disks_end restart`, as root. Process 1 is frozen so that it starts nothing again.

use std::time::Duration;
use std::{fs, thread};

fn main() {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("restart"), "disks_end restart");
    // SAFETY: plain system calls.
    unsafe {
        assert_eq!(libc::geteuid(), 0, "not root");
        libc::setsid();
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    // Whatever goes wrong, the device does not stay as it is.
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(25));
        // SAFETY: a plain system call.
        unsafe { libc::reboot(libc::RB_AUTOBOOT) };
    });
    let (own, init) = ("/sys/fs/cgroup/disks-end", "/sys/fs/cgroup/disks-end-init");
    let _ = (fs::create_dir(own), fs::create_dir(init));
    fs::write(format!("{own}/cgroup.procs"), std::process::id().to_string()).expect("a group of its own");
    fs::write(format!("{init}/cgroup.procs"), "1").expect("a group for process 1");
    fs::write(format!("{init}/cgroup.freeze"), "1").expect("process 1 is frozen");
    // SAFETY: plain system calls.
    unsafe {
        libc::kill(-1, libc::SIGTERM);
        thread::sleep(Duration::from_secs(4));
        libc::kill(-1, libc::SIGKILL);
        thread::sleep(Duration::from_millis(500));
        libc::sync();
    }
    let open = favor_sys::disks_end::close();
    let _ = fs::write("/dev/kmsg", format!("disks_end: still open: {open:?}"));
    // SAFETY: a plain system call.
    unsafe { libc::reboot(libc::RB_AUTOBOOT) };
}
