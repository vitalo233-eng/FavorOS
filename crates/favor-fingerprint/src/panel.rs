//! What a reader under the screen needs of the screen: the lit spot over it, and whether a
//! finger lies there.

use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::Duration;

use crate::board::Spot;

pub trait Panel: Send {
    /// Lights the spot, or puts it out. The kernel puts it out by itself after 5 s.
    fn light(&mut self, on: bool) -> Result<()>;
    /// Whether a finger lies on the spot, after at most `wait` for a change.
    fn finger(&mut self, wait: Duration) -> Result<bool>;
}

/// `struct input_event`.
const EVENT: usize = 24;
const EV_SYN: u16 = 0;
const SYN_DROPPED: u16 = 3;
const EV_ABS: u16 = 3;
const SLOT: u16 = 0x2f;
const X: u16 = 0x35;
const Y: u16 = 0x36;
const TRACKING: u16 = 0x39;
const SLOTS: usize = 16;

const fn evio(nr: u64, size: usize) -> u64 {
    2 << 30 | (size as u64) << 16 | 0x45 << 8 | nr
}

/// One finger: its place, while it is there.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Touch {
    down: bool,
    x: i32,
    y: i32,
}

/// The fingers on the screen, from the events of the kernel.
#[derive(Debug, Default)]
struct Fingers {
    /// The last number the touch screen gives for each side: it may count finer than the panel.
    most: (i32, i32),
    slot: usize,
    touches: [Touch; SLOTS],
}

impl Fingers {
    /// `false`: events were lost, the state has to be read anew.
    fn event(&mut self, kind: u16, code: u16, value: i32) -> bool {
        if (kind, code) == (EV_SYN, SYN_DROPPED) {
            return false;
        }
        if (kind, code) == (EV_ABS, SLOT) {
            self.slot = usize::try_from(value).unwrap_or(SLOTS);
        } else if let (EV_ABS, Some(t)) = (kind, self.touches.get_mut(self.slot)) {
            match code {
                X => t.x = value,
                Y => t.y = value,
                TRACKING => t.down = value >= 0,
                _ => {}
            }
        }
        true
    }

    fn on(&self, s: &Spot) -> bool {
        let near = |at: i32, most: i32, points: i32, b: i32| {
            let at = i64::from(at) * i64::from(points) / (i64::from(most) + 1).max(1);
            at.abs_diff(b.into()) <= s.reach.into()
        };
        self.touches.iter().any(|t| t.down && near(t.x, self.most.0, s.panel.0, s.x) && near(t.y, self.most.1, s.panel.1, s.y))
    }
}

/// The panel and the touch screen of a device.
pub struct Screen {
    spot: &'static Spot,
    light: PathBuf,
    events: File,
    fingers: Fingers,
}

fn touch_screen(name: &str) -> Result<File> {
    for n in 0..64 {
        let Ok(f) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(format!("/dev/input/event{n}")) else { continue };
        let mut its = [0u8; 64];
        // SAFETY: the kernel writes at most the size in the request.
        let got = unsafe { libc::ioctl(f.as_raw_fd(), evio(0x06, its.len()) as _, its.as_mut_ptr()) };
        if got > 0 && its.split(|b| *b == 0).next() == Some(name.as_bytes()) {
            return Ok(f);
        }
    }
    Err(Error::new(ErrorKind::NotFound, format!("no touch screen {name}")))
}

impl Screen {
    pub fn open(spot: &'static Spot) -> Result<Self> {
        let light = std::fs::read_dir("/sys/class/backlight")?
            .flatten()
            .map(|d| d.path().join("device/local_hbm"))
            .find(|p| p.is_file())
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "the panel has no spot for the reader"))?;
        let mut s = Self { spot, light, events: touch_screen(spot.touch)?, fingers: Fingers::default() };
        s.fingers.most = (s.info(X)?[2], s.info(Y)?[2]);
        s.look()?;
        Ok(s)
    }

    /// `struct input_absinfo`: the value now, the least, the most, and three more.
    fn info(&self, code: u16) -> Result<[i32; 6]> {
        let mut i = [0i32; 6];
        // SAFETY: the kernel writes at most the size in the request.
        let r = unsafe { libc::ioctl(self.events.as_raw_fd(), evio(0x40 + u64::from(code), size_of_val(&i)) as _, i.as_mut_ptr()) };
        if r < 0 { Err(Error::last_os_error()) } else { Ok(i) }
    }

    /// The fingers that lie there already, or after lost events.
    fn look(&mut self) -> Result<()> {
        for code in [TRACKING, X, Y] {
            // A screen with fewer slots leaves the rest as they are: nobody there.
            let mut row = [-1i32; SLOTS + 1];
            row[0] = code.into();
            // SAFETY: the kernel writes at most the size in the request.
            if unsafe { libc::ioctl(self.events.as_raw_fd(), evio(0x0a, size_of_val(&row)) as _, row.as_mut_ptr()) } < 0 {
                return Err(Error::last_os_error());
            }
            for (t, v) in self.fingers.touches.iter_mut().zip(&row[1..]) {
                match code {
                    TRACKING => t.down = *v >= 0,
                    X => t.x = *v,
                    _ => t.y = *v,
                }
            }
        }
        self.fingers.slot = usize::try_from(self.info(SLOT)?[0]).unwrap_or(SLOTS);
        Ok(())
    }

    fn take(&mut self) -> Result<()> {
        let mut b = [0u8; EVENT * 64];
        loop {
            let n = match self.events.read(&mut b) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                n => n?,
            };
            if n < EVENT {
                return Err(Error::other("the touch screen is gone"));
            }
            for e in b[..n].chunks_exact(EVENT) {
                let half = |at: usize| u16::from_le_bytes([e[at], e[at + 1]]);
                if !self.fingers.event(half(16), half(18), i32::from_le_bytes([e[20], e[21], e[22], e[23]])) {
                    self.look()?;
                }
            }
        }
    }
}

impl Panel for Screen {
    fn light(&mut self, on: bool) -> Result<()> {
        std::fs::write(&self.light, if on { "1" } else { "0" })
    }

    fn finger(&mut self, wait: Duration) -> Result<bool> {
        self.take()?;
        let before = self.fingers.on(self.spot);
        let mut p = libc::pollfd { fd: self.events.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        if !before && !wait.is_zero() && unsafe { libc::poll(&mut p, 1, wait.as_millis().min(60_000) as i32) } > 0 {
            self.take()?;
        }
        Ok(self.fingers.on(self.spot))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.light(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_the_kernel() {
        assert_eq!([evio(0x06, 64), evio(0x0a, 68), evio(0x40 + 0x2f, 24)], [0x8040_4506, 0x8044_450a, 0x8018_456f]);
    }

    #[test]
    fn a_finger_on_the_spot() {
        let s = Spot { panel: (1080, 2400), x: 540, y: 2163, reach: 107, touch: "fts" };
        // Ten times finer than the panel, as on the Xiaomi 12.
        let mut fine = Fingers { most: (10799, 23999), ..Fingers::default() };
        for (code, v) in [(TRACKING, 1), (X, 5400), (Y, 21630)] {
            fine.event(EV_ABS, code, v);
        }
        assert!(fine.on(&s));
        fine.event(EV_ABS, X, 540);
        assert!(!fine.on(&s));
        let mut f = Fingers { most: (1079, 2399), ..Fingers::default() };
        let mut e = |code, v| {
            assert!(f.event(EV_ABS, code, v));
            f.on(&s)
        };
        // A thumb elsewhere, then a second finger on the reader.
        assert!(!e(TRACKING, 7) && !e(X, 100) && !e(Y, 2163));
        assert!(!e(SLOT, 1) && !e(TRACKING, 8) && !e(X, 600));
        assert!(e(Y, 2100));
        // The thumb goes, then the finger slides off.
        assert!(e(SLOT, 0) && e(TRACKING, -1) && e(SLOT, 1));
        assert!(!e(X, 700));
        assert!(e(X, 640));
        assert!(!e(TRACKING, -1));
        // More slots than are known change nothing.
        assert!(!e(SLOT, 40) && !e(TRACKING, 1));
        assert!(!f.event(EV_SYN, SYN_DROPPED, 0));
    }
}
