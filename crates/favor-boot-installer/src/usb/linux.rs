//! Linux: descriptors from /sys, the talk through /dev/bus/usb.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::{Found, Link, Reach};

const SYS: &str = "/sys/bus/usb/devices";
/// The most in one call; halved when the kernel has no such piece of memory.
const PIECE: usize = 256 << 10;

#[repr(C)]
struct Bulk {
    endpoint: u32,
    len: u32,
    timeout: u32,
    data: *mut libc::c_void,
}

const fn io_number(dir: u64, number: u64, size: usize) -> u64 {
    dir << 30 | (size as u64) << 16 | (b'U' as u64) << 8 | number
}
const BULK: u64 = io_number(3, 2, std::mem::size_of::<Bulk>());
const CLAIM: u64 = io_number(2, 15, 4);
const RELEASE: u64 = io_number(2, 16, 4);

/// Interface and the addresses of its pipes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Ends {
    interface: u8,
    input: u8,
    output: u8,
}

/// Looks for the interface of a boot loader in the descriptors of a device.
fn ends(mut d: &[u8]) -> Option<Ends> {
    let (mut ours, mut input, mut output) = (None, None, None);
    while d.len() >= 2 && d[0] >= 2 && d.len() >= d[0] as usize {
        let (one, rest) = d.split_at(d[0] as usize);
        d = rest;
        match (one[1], one.len()) {
            (4, 9..) => {
                (input, output) = (None, None);
                ours = (one[3] == 0 && one[5..8] == [0xff, 0x42, 0x03]).then_some(one[2]);
            }
            (5, 7..) if one[3] & 3 == 2 => {
                if one[2] & 0x80 != 0 { input.get_or_insert(one[2]) } else { output.get_or_insert(one[2]) };
            }
            _ => {}
        }
        if let (Some(interface), Some(input), Some(output)) = (ours, input, output) {
            return Some(Ends { interface, input, output });
        }
    }
    None
}

fn number(dir: &Path, name: &str) -> Option<u16> {
    fs::read_to_string(dir.join(name)).ok()?.trim().parse().ok()
}

fn node(id: &str) -> PathBuf {
    Path::new("/dev/bus/usb").join(id)
}

fn devices() -> impl Iterator<Item = PathBuf> {
    fs::read_dir(SYS).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("descriptors").exists())
}

pub fn list() -> Vec<Found> {
    let mut out: Vec<Found> = devices()
        .filter(|p| fs::read(p.join("descriptors")).is_ok_and(|d| ends(&d).is_some()))
        .filter_map(|p| {
            let id = format!("{:03}/{:03}", number(&p, "busnum")?, number(&p, "devnum")?);
            let reach = match OpenOptions::new().read(true).write(true).open(node(&id)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
                Err(_) => Reach::Denied,
                Ok(_) => Reach::Open,
            };
            Some(Found { id, reach })
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// A phone with Android running is on the cable (files, debugging or only charging).
pub fn near() -> bool {
    devices().any(|p| matches!(fs::read_to_string(p.join("idVendor")).unwrap_or_default().trim(), "2717" | "18d1" | "05c6"))
}

/// Asks the person's system for this one device, until it is unplugged.
pub fn give_access(found: &Found) -> Result<(), String> {
    let exact = found.id.len() == 7 && found.id.bytes().enumerate().all(|(i, b)| if i == 3 { b == b'/' } else { b.is_ascii_digit() });
    if !exact {
        return Err("not a USB device".into());
    }
    let me = unsafe { libc::getuid() }.to_string();
    let out = Command::new("pkexec").arg("chown").arg(me).arg(node(&found.id)).output().map_err(|e| format!("pkexec: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

pub struct Pipes {
    file: File,
    ends: Ends,
    piece: usize,
}

pub fn open(id: &str) -> io::Result<Pipes> {
    let mut file = OpenOptions::new().read(true).write(true).open(node(id))?;
    let mut d = Vec::new();
    io::Read::read_to_end(&mut file, &mut d)?;
    let ends = ends(&d).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let mut n = ends.interface as u32;
    if unsafe { libc::ioctl(file.as_raw_fd(), CLAIM as _, &mut n) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Pipes { file, ends, piece: PIECE })
}

impl Pipes {
    fn bulk(&self, endpoint: u8, data: *mut u8, len: usize, wait: Duration) -> io::Result<usize> {
        let mut b = Bulk { endpoint: endpoint as u32, len: len as u32, timeout: wait.as_millis() as u32, data: data.cast() };
        let n = unsafe { libc::ioctl(self.file.as_raw_fd(), BULK as _, &mut b) };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
    }
}

/// One call of at most `piece` bytes. The kernel takes the whole piece in one run of memory and
/// refuses before anything moves when it has none: then a smaller piece is asked for.
fn fitting(piece: &mut usize, want: usize, mut call: impl FnMut(usize) -> io::Result<usize>) -> io::Result<usize> {
    loop {
        match call(want.min(*piece)) {
            Err(e) if e.raw_os_error() == Some(libc::ENOMEM) && *piece > 4096 => *piece /= 2,
            r => return r,
        }
    }
}

impl Link for Pipes {
    fn send(&mut self, mut data: &[u8], wait: Duration) -> io::Result<()> {
        let mut piece = self.piece;
        while !data.is_empty() {
            match fitting(&mut piece, data.len(), |n| self.bulk(self.ends.output, data.as_ptr() as *mut u8, n, wait))? {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                done => data = &data[done..],
            }
        }
        self.piece = piece;
        Ok(())
    }

    fn receive(&mut self, into: &mut [u8], wait: Duration) -> io::Result<usize> {
        let mut piece = self.piece;
        let r = fitting(&mut piece, into.len(), |n| self.bulk(self.ends.input, into.as_mut_ptr(), n, wait));
        self.piece = piece;
        r
    }
}

impl Drop for Pipes {
    fn drop(&mut self) {
        let mut n = self.ends.interface as u32;
        unsafe { libc::ioctl(self.file.as_raw_fd(), RELEASE as _, &mut n) };
    }
}

/// Opens a page in the browser of the person.
pub fn browse(url: &str) {
    let _ = Command::new("xdg-open").arg(url).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: [u8; 27] = [18, 1, 0, 2, 0, 0, 0, 64, 0xd1, 0x18, 0x0d, 0xd0, 0, 1, 1, 2, 3, 1, 9, 2, 32, 0, 1, 1, 0, 0x80, 250];

    #[test]
    fn a_boot_loader_is_told_by_its_interface() {
        let mut d = HEAD.to_vec();
        d.extend([9, 4, 0, 0, 2, 0xff, 0x42, 0x03, 4]);
        d.extend([7, 5, 0x81, 2, 0, 2, 0, 7, 5, 0x01, 2, 0, 2, 1]);
        assert_eq!(ends(&d), Some(Ends { interface: 0, input: 0x81, output: 1 }));
        // Debugging of a running Android is the same class with another protocol.
        d[27 + 7] = 0x01;
        assert_eq!(ends(&d), None);
        assert_eq!(ends(&d[..30]), None, "cut short");
        assert_eq!(ends(&[0, 0, 0]), None);
    }

    #[test]
    fn pipes_of_another_interface_are_not_taken() {
        let mut d = HEAD.to_vec();
        d.extend([9, 4, 0, 0, 2, 8, 6, 0x50, 0, 7, 5, 0x82, 2, 0, 2, 0, 7, 5, 0x02, 2, 0, 2, 0]);
        d.extend([9, 4, 1, 0, 2, 0xff, 0x42, 0x03, 0, 7, 5, 0x83, 2, 0, 2, 0, 7, 5, 0x03, 2, 0, 2, 0]);
        assert_eq!(ends(&d), Some(Ends { interface: 1, input: 0x83, output: 3 }));
    }

    #[test]
    fn a_kernel_short_of_memory_is_asked_for_less() {
        let short = |most: usize| move |n: usize| if n > most { Err(io::Error::from_raw_os_error(libc::ENOMEM)) } else { Ok(n) };
        let mut piece = PIECE;
        assert_eq!(fitting(&mut piece, 1 << 20, short(PIECE)).unwrap(), PIECE);
        assert_eq!(fitting(&mut piece, 1 << 20, short(40_000)).unwrap(), 32 << 10);
        assert_eq!(piece, 32 << 10, "the next call does not try in vain");
        assert_eq!(fitting(&mut piece, 5, short(40_000)).unwrap(), 5);
        assert_eq!(fitting(&mut piece, 1 << 20, short(0)).unwrap_err().raw_os_error(), Some(libc::ENOMEM));
        let gone = fitting(&mut piece, 5, |_| Err(io::Error::from_raw_os_error(libc::ENODEV)));
        assert_eq!(gone.unwrap_err().raw_os_error(), Some(libc::ENODEV));
    }

    #[test]
    fn the_numbers_of_the_kernel() {
        assert_eq!((BULK, CLAIM, RELEASE), (0xc018_5502, 0x8004_550f, 0x8004_5510));
    }

    #[test]
    fn access_is_asked_for_a_usb_device_only() {
        for id in ["../../sda", "001/00a", "001/0011", ""] {
            assert!(give_access(&Found { id: id.into(), reach: Reach::Denied }).is_err(), "{id}");
        }
    }
}
