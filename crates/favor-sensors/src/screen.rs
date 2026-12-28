//! The brightness of the built-in screen, for a light sensor that lies behind it.

use std::io::{Read, Seek};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// Sensors behind a screen, by the start of their names, that take the light of the screen away
/// when they are told of it.
const BEHIND: [&str; 1] = ["TMD3719"];

pub fn is_behind(name: &str) -> bool {
    BEHIND.iter().any(|b| name.starts_with(b))
}

pub struct Screen {
    file: PathBuf,
}

impl Screen {
    /// The panel itself (`raw`) before anything else that dims it.
    pub fn find() -> Option<Self> {
        let all = std::fs::read_dir("/sys/class/backlight").ok()?.flatten().map(|e| e.path());
        let raw = |p: &Path| std::fs::read_to_string(p.join("type")).is_ok_and(|t| t.trim() == "raw");
        let dir = all.max_by_key(|p| raw(p))?;
        Some(Self { file: dir.join("actual_brightness") })
    }

    pub fn brightness(&self) -> Option<u32> {
        std::fs::read_to_string(&self.file).ok()?.trim().parse().ok()
    }

    /// Calls `f` after every change, which the kernel announces on the file.
    pub fn each_change(&self, mut f: impl FnMut()) {
        let Ok(mut file) = std::fs::File::open(&self.file) else { return };
        loop {
            // The news counts from the latest reading.
            if file.rewind().and_then(|()| file.read(&mut [0; 16])).is_err() {
                return;
            }
            let mut fd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
            // SAFETY: one valid entry.
            if unsafe { libc::poll(&mut fd, 1, -1) } > 0 {
                f();
            }
        }
    }
}
