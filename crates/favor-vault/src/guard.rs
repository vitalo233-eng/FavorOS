//! What keeps the secrets of the running program from other programs of the same person.

/// No core dumps with passwords in them, and no debugger or `/proc/<pid>/mem` of another program
/// of the same person. Called first thing in `main`.
pub fn harden() {
    // SAFETY: plain system calls on this process.
    unsafe {
        let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::setrlimit(libc::RLIMIT_CORE, &none);
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
}

/// The compositor writes here `1` while the screen is locked and `0` otherwise.
pub const SCREEN_LOCK: &str = "/run/favor-screen-lock";

fn read_lock(path: &str) -> Option<bool> {
    let b = std::fs::read(path).ok()?;
    Some(b.first() == Some(&b'1'))
}

/// Whether the desktop tells about its lock at all; the window promises only what works.
pub fn knows_screen_lock() -> bool {
    read_lock(SCREEN_LOCK).is_some()
}

/// Tells when the vault has to lock: nobody is there, the screen was locked, the PC slept.
pub struct Watch {
    touched: std::time::Instant,
    /// Time without sleep and with it: they part when the PC slept.
    slept: i64,
}

fn clock(id: libc::clockid_t) -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid pointer to a structure of our own.
    unsafe { libc::clock_gettime(id, &mut t) };
    t.tv_sec
}

fn sleep_seconds() -> i64 {
    clock(libc::CLOCK_BOOTTIME) - clock(libc::CLOCK_MONOTONIC)
}

impl Default for Watch {
    fn default() -> Self {
        Self { touched: std::time::Instant::now(), slept: sleep_seconds() }
    }
}

impl Watch {
    /// A key, the mouse or a finger.
    pub fn touch(&mut self) {
        self.touched = std::time::Instant::now();
    }

    pub fn must_lock(&self, minutes: u32) -> bool {
        self.touched.elapsed().as_secs() >= u64::from(minutes) * 60 || sleep_seconds() - self.slept > 5 || read_lock(SCREEN_LOCK) == Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_after_the_time() {
        let mut w = Watch::default();
        assert!(!w.must_lock(1));
        let Some(before) = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(61)) else { return };
        w.touched = before;
        assert!(w.must_lock(1) && !w.must_lock(2));
        w.touch();
        assert!(!w.must_lock(1));
        w.slept -= 100;
        assert!(w.must_lock(60));
    }

    #[test]
    fn the_lock_of_the_screen_is_read() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("lock");
        let p = p.to_str().unwrap();
        assert_eq!(read_lock(p), None);
        for (text, want) in [("0\n", false), ("1\n", true), ("", false)] {
            std::fs::write(p, text).unwrap();
            assert_eq!(read_lock(p), Some(want));
        }
    }

    #[test]
    fn a_crash_writes_no_memory() {
        // In a child: the limits stay with the process.
        // SAFETY: the child only makes system calls and leaves.
        unsafe {
            let pid = libc::fork();
            if pid == 0 {
                harden();
                let mut l = libc::rlimit { rlim_cur: 1, rlim_max: 1 };
                libc::getrlimit(libc::RLIMIT_CORE, &mut l);
                let ok = libc::prctl(libc::PR_GET_DUMPABLE) == 0 && l.rlim_max == 0;
                libc::_exit(i32::from(!ok));
            }
            let mut st = 0;
            libc::waitpid(pid, &mut st, 0);
            assert_eq!(st, 0);
        }
    }
}
