//! The part of the reader that belongs to Linux: supply, reset and interrupt.

use std::fs::{File, OpenOptions};
use std::io::{self, Error, ErrorKind, Read, Result};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::PathBuf;
use std::time::Duration;

use crate::board::Board;

/// What a [`crate::sensor::Sensor`] needs of the wiring.
pub trait Wiring: Send {
    /// Switches the supply on and lets the chip out of reset.
    fn on(&mut self) -> Result<()>;
    fn off(&mut self);
    /// Restarts the chip.
    fn reset(&mut self) -> Result<()>;
    /// Waits for the interrupt; `false` when the time is over.
    fn interrupt(&mut self, wait: Duration) -> Result<bool>;
}

const SETTLE: Duration = Duration::from_millis(1);
const RESET: Duration = Duration::from_millis(10);

/// `struct gpio_v2_line_request`, in words.
#[repr(C, align(8))]
struct LineRequest {
    offsets: [u32; 64],
    consumer: [u8; 32],
    flags: u64,
    num_attrs: u32,
    pad: [u32; 5],
    attrs: [[u64; 3]; 10],
    num_lines: u32,
    event_buffer: u32,
    pad2: [u32; 5],
    fd: i32,
}

#[repr(C)]
struct LineValues {
    bits: u64,
    mask: u64,
}

const _: () = assert!(std::mem::size_of::<LineRequest>() == 592);

const fn gpio(dir: u64, nr: u64, size: u64) -> u64 {
    dir << 30 | size << 16 | 0xb4 << 8 | nr
}
const CHIP_INFO: u64 = gpio(2, 1, 68);
const GET_LINE: u64 = gpio(3, 7, 592);
const SET_VALUES: u64 = gpio(3, 0xf, 16);

const INPUT: u64 = 1 << 2;
const OUTPUT: u64 = 1 << 3;
const EDGE_RISING: u64 = 1 << 4;
/// `struct gpio_v2_line_event`.
const EVENT: usize = 48;

fn ioctl<T>(f: &File, request: u64, arg: &mut T) -> Result<()> {
    // SAFETY: every request is called with the structure the kernel defines for it.
    if unsafe { libc::ioctl(f.as_raw_fd(), request as _, arg as *mut T) } < 0 { Err(Error::last_os_error()) } else { Ok(()) }
}

fn chip(label: &str) -> Result<File> {
    for n in 0..64 {
        let Ok(f) = OpenOptions::new().read(true).write(true).open(format!("/dev/gpiochip{n}")) else { continue };
        let mut info = [0u8; 68];
        ioctl(&f, CHIP_INFO, &mut info)?;
        if info[32..64].split(|b| *b == 0).next() == Some(label.as_bytes()) {
            return Ok(f);
        }
    }
    Err(Error::new(ErrorKind::NotFound, format!("no GPIO controller {label}")))
}

fn line(chip: &File, offset: u32, flags: u64) -> Result<File> {
    // SAFETY: plain numbers, all zero is valid. An output starts low.
    let mut r: LineRequest = unsafe { std::mem::zeroed() };
    r.offsets[0] = offset;
    r.consumer[..11].copy_from_slice(b"fingerprint");
    r.flags = flags;
    r.num_lines = 1;
    ioctl(chip, GET_LINE, &mut r)?;
    // SAFETY: the kernel has just returned this descriptor to us.
    Ok(unsafe { File::from_raw_fd(r.fd) })
}

/// The wiring of a [`Board`]. Off when it goes.
pub struct Lines {
    supply: Option<PathBuf>,
    reset: File,
    interrupt: File,
}

impl Lines {
    /// The chip is in reset until [`Wiring::on`].
    pub fn open(b: &Board) -> Result<Self> {
        let named = |what: &str| {
            let what = what.to_string();
            move |e: Error| Error::new(e.kind(), format!("{what}: {e}"))
        };
        let supply = b.supply.map(|s| PathBuf::from(format!("/sys/bus/platform/devices/{s}/state")));
        if let Some(s) = supply.iter().find(|s| !s.is_file()) {
            return Err(Error::new(ErrorKind::NotFound, format!("no supply switch {}", s.display())));
        }
        let c = chip(b.gpio)?;
        Ok(Self {
            supply,
            reset: line(&c, b.reset, OUTPUT).map_err(named("reset line"))?,
            interrupt: line(&c, b.interrupt, INPUT | EDGE_RISING).map_err(named("interrupt line"))?,
        })
    }

    fn set_reset(&self, high: bool) -> Result<()> {
        ioctl(&self.reset, SET_VALUES, &mut LineValues { bits: u64::from(high), mask: 1 })
    }

    fn supply(&self, on: bool) -> Result<()> {
        let Some(supply) = &self.supply else { return Ok(()) };
        let state = if on { "enabled" } else { "disabled" };
        std::fs::write(supply, state)?;
        // The kernel reports a failure only by not changing the state.
        if std::fs::read_to_string(supply)?.trim() == state { Ok(()) } else { Err(Error::other("the supply does not switch")) }
    }

    fn drain(&mut self) {
        while matches!(self.interrupt(Duration::ZERO), Ok(true)) {}
    }
}

impl Wiring for Lines {
    fn on(&mut self) -> Result<()> {
        self.set_reset(false)?;
        self.supply(true)?;
        std::thread::sleep(SETTLE);
        self.reset()
    }

    fn off(&mut self) {
        let _ = self.set_reset(false);
        if let Err(e) = self.supply(false) {
            eprintln!("fingerprint: supply stays on: {e}");
        }
    }

    fn reset(&mut self) -> Result<()> {
        self.set_reset(false)?;
        std::thread::sleep(RESET);
        self.drain();
        self.set_reset(true)?;
        std::thread::sleep(RESET);
        Ok(())
    }

    fn interrupt(&mut self, wait: Duration) -> Result<bool> {
        let mut p = libc::pollfd { fd: self.interrupt.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&mut p, 1, wait.as_millis().min(60_000) as i32) } {
            0 => Ok(false),
            n if n < 0 => match io::Error::last_os_error() {
                e if e.kind() == ErrorKind::Interrupted => Ok(false),
                e => Err(e),
            },
            _ => {
                // One event at a time would do; whatever has gathered is the same news.
                let mut events = [0u8; EVENT * 16];
                self.interrupt.read(&mut events).map(|n| n >= EVENT)
            }
        }
    }
}

impl Drop for Lines {
    fn drop(&mut self) {
        self.off();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_the_kernel() {
        assert_eq!([CHIP_INFO, GET_LINE, SET_VALUES], [0x8044_b401, 0xc250_b407, 0xc010_b40f]);
        assert_eq!(std::mem::offset_of!(LineRequest, num_lines), 560);
        assert_eq!(std::mem::offset_of!(LineRequest, fd), 588);
    }
}
