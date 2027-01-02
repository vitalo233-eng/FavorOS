//! Lets the desktop and the programs of the person run at full speed from the first moment of their
//! work, where the cores speed up by their load. The load is known only some dozens of milliseconds
//! later: what a finger has asked for after a rest would take twice as long. At rest and between two
//! pictures the cores still slow down.
//!
//! On the tablet with the Adreno 840 short work after a rest takes 10.6 ms this way, 20.3 ms by the
//! load alone, 10.5 ms at a constant maximum; a 3D scene takes 0.5 W more, not 2.5 W.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const DESKTOP: &str = "favor-comp";
/// Of the kernel's measure of load, 1024: from about 80 % up it asks for the highest frequency.
const FULL: u32 = 1024;

/// For `util_min`: as if nothing had been set.
const FREE: u32 = u32::MAX;

const RESET_ON_FORK: u64 = 0x01;
const KEEP_PARAMS: u64 = 0x10;
const CLAMP_MIN: u64 = 0x20;

/// `struct sched_attr` of the kernel.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct Attr {
    size: u32,
    policy: u32,
    flags: u64,
    nice: i32,
    priority: u32,
    runtime: u64,
    deadline: u64,
    period: u64,
    util_min: u32,
    util_max: u32,
}

fn attr(tid: i32) -> io::Result<Attr> {
    let mut a = Attr::default();
    // SAFETY: the structure and its size.
    let r = unsafe { libc::syscall(libc::SYS_sched_getattr, tid, std::ptr::addr_of_mut!(a), std::mem::size_of::<Attr>(), 0) };
    if r == 0 { Ok(a) } else { Err(io::Error::last_os_error()) }
}

/// What it starts later inherits it.
fn set(tid: i32, least: u32) -> io::Result<()> {
    let now = attr(tid)?;
    let size = std::mem::size_of::<Attr>() as u32;
    let a = Attr { size, flags: (now.flags & RESET_ON_FORK) | KEEP_PARAMS | CLAMP_MIN, util_min: least, ..now };
    // SAFETY: the structure carries its size.
    let r = unsafe { libc::syscall(libc::SYS_sched_setattr, tid, std::ptr::addr_of!(a), 0) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[derive(Default)]
pub struct Eager {
    /// What was set, and for which desktop: one started anew has lost it.
    done: Option<(bool, Vec<i32>)>,
}

impl Eager {
    pub fn set(&mut self, on: bool) {
        android(Path::new("/sys/fs/cgroup"), on);
        // Asked every few seconds: as long as the desktop is the same there is nothing to look for.
        let same = match &self.done {
            Some((was, desktop)) => *was == on && !desktop.is_empty() && desktop.iter().all(|p| is_desktop(&Path::new("/proc").join(p.to_string()))),
            // Nothing was set yet, and nothing has to be.
            None => !on,
        };
        if same {
            return;
        }
        let all: Vec<(i32, bool)> = fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|p| Some((p.file_name().to_str()?.parse().ok()?, is_desktop(&p.path())))).collect();
        let now = (on, all.iter().filter(|p| p.1).map(|p| p.0).collect());
        for (pid, desktop) in all {
            let dir = Path::new("/proc").join(pid.to_string());
            if desktop || of_a_person(&dir) {
                threads(&dir, on);
            }
        }
        self.done = Some(now);
    }
}

fn is_desktop(process: &Path) -> bool {
    fs::read_to_string(process.join("comm")).is_ok_and(|c| c.trim() == DESKTOP)
}

/// Programs of Android have a group of their own.
fn of_a_person(process: &Path) -> bool {
    fs::metadata(process).is_ok_and(|m| (1000..60_000).contains(&m.uid())) && fs::read_to_string(process.join("cgroup")).is_ok_and(|g| !g.contains("favor-droid"))
}

fn threads(process: &Path, on: bool) {
    for t in fs::read_dir(process.join("task")).into_iter().flatten().flatten() {
        let Some(tid) = t.file_name().to_str().and_then(|n| n.parse().ok()) else { continue };
        // A program may have set a value of its own.
        let wants = attr(tid).is_ok_and(|a| if on { a.util_min == 0 || a.util_min == FULL } else { a.util_min == FULL });
        if wants {
            // A kernel without this, or a thread that has just ended: nothing is lost.
            let _ = set(tid, if on { FULL } else { FREE });
        }
    }
}

fn android(groups: &Path, on: bool) {
    for g in fs::read_dir(groups).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("favor-droid")) {
        let file = g.path().join("cpu.uclamp.min");
        let now = fs::read_to_string(&file).unwrap_or_default();
        let (is, want) = (now.trim(), if on { "max" } else { "0" });
        if !is.is_empty() && is != want && !(want == "0" && is == "0.00") {
            if let Err(e) = fs::write(&file, want) {
                eprintln!("[favor-power] Android: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_is_eager_and_so_is_what_it_starts() {
        std::thread::spawn(|| {
            // SAFETY: always safe.
            let me = || unsafe { libc::gettid() };
            match set(me(), 100) {
                Ok(()) => {
                    assert_eq!(attr(me()).unwrap().util_min, 100);
                    assert_eq!(std::thread::spawn(move || attr(me()).unwrap().util_min).join().unwrap(), 100);
                    set(me(), FREE).unwrap();
                    assert_eq!(attr(me()).unwrap().util_min, 0);
                }
                // Not built into this kernel, or not allowed here.
                Err(e) => assert!([libc::EOPNOTSUPP, libc::EPERM, libc::EINVAL, libc::E2BIG].contains(&e.raw_os_error().unwrap_or(0)), "{e}"),
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn only_the_group_of_android() {
        let t = tempfile::tempdir().unwrap();
        for g in ["favor-droid-me", "services"] {
            fs::create_dir(t.path().join(g)).unwrap();
            fs::write(t.path().join(g).join("cpu.uclamp.min"), "0.00\n").unwrap();
        }
        let read = |g: &str| fs::read_to_string(t.path().join(g).join("cpu.uclamp.min")).unwrap();
        android(t.path(), false);
        assert_eq!(read("favor-droid-me"), "0.00\n");
        android(t.path(), true);
        assert_eq!((read("favor-droid-me"), read("services")), ("max".into(), "0.00\n".into()));
        android(t.path(), false);
        assert_eq!(read("favor-droid-me"), "0");
    }
}
