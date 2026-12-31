//! Kernel calls of the media and V4L2 interfaces. A structure of the kernel is a block of bytes
//! with fields at fixed places, so the sizes and places below are the whole binding.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// A structure of `N` bytes, all zero at first, aligned as the kernel wants it.
#[repr(C, align(8))]
pub struct Arg<const N: usize>(pub [u8; N]);

impl<const N: usize> Default for Arg<N> {
    fn default() -> Self {
        Self([0; N])
    }
}

impl<const N: usize> Arg<N> {
    pub fn u32(&self, at: usize) -> u32 {
        u32::from_ne_bytes(self.0[at..at + 4].try_into().unwrap())
    }
    pub fn i32(&self, at: usize) -> i32 {
        self.u32(at) as i32
    }
    pub fn u64(&self, at: usize) -> u64 {
        u64::from_ne_bytes(self.0[at..at + 8].try_into().unwrap())
    }
    pub fn set(mut self, at: usize, v: u32) -> Self {
        self.put(at, v);
        self
    }
    pub fn put(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_ne_bytes());
    }
    pub fn put64(&mut self, at: usize, v: u64) {
        self.0[at..at + 8].copy_from_slice(&v.to_ne_bytes());
    }
    pub fn text(&self, at: usize, len: usize) -> String {
        text(&self.0[at..at + len])
    }
}

pub fn text(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

const fn code(dir: u32, kind: u8, nr: u32, size: usize) -> u32 {
    dir << 30 | (size as u32) << 16 | (kind as u32) << 8 | nr
}
const RW: u32 = 3;
const R: u32 = 2;
const W: u32 = 1;

pub const MEDIA_INFO: u32 = code(RW, b'|', 0, 256);
pub const MEDIA_LINK: u32 = code(RW, b'|', 3, 52);
pub const MEDIA_TOPOLOGY: u32 = code(RW, b'|', 4, 72);

pub const QUERYCAP: u32 = code(R, b'V', 0, 104);
pub const ENUM_FMT: u32 = code(RW, b'V', 2, 64);
pub const G_FMT: u32 = code(RW, b'V', 4, 208);
pub const S_FMT: u32 = code(RW, b'V', 5, 208);
pub const REQBUFS: u32 = code(RW, b'V', 8, 20);
pub const QUERYBUF: u32 = code(RW, b'V', 9, 88);
pub const QBUF: u32 = code(RW, b'V', 15, 88);
pub const EXPBUF: u32 = code(RW, b'V', 16, 64);
pub const DQBUF: u32 = code(RW, b'V', 17, 88);
pub const STREAMON: u32 = code(W, b'V', 18, 4);
pub const STREAMOFF: u32 = code(W, b'V', 19, 4);
pub const S_PARM: u32 = code(RW, b'V', 22, 204);
pub const G_CTRL: u32 = code(RW, b'V', 27, 8);
pub const S_CTRL: u32 = code(RW, b'V', 28, 8);
pub const QUERYCTRL: u32 = code(RW, b'V', 36, 68);
pub const QUERYMENU: u32 = code(RW, b'V', 37, 44);
pub const ENUM_FRAMESIZES: u32 = code(RW, b'V', 74, 44);
pub const ENUM_FRAMEINTERVALS: u32 = code(RW, b'V', 75, 52);
pub const ENCODER_CMD: u32 = code(RW, b'V', 77, 40);

pub const EVA_INFO: u32 = code(R, b'E', 0x60, 16);
pub const EVA_ALLOC: u32 = code(RW, b'E', 0x61, 24);
pub const EVA_IMPORT: u32 = code(RW, b'E', 0x62, 24);
pub const EVA_RUN: u32 = code(RW, b'E', 0x64, 40);

pub const SUB_ENUM_CODE: u32 = code(RW, b'V', 2, 48);
pub const SUB_G_FMT: u32 = code(RW, b'V', 4, 88);
pub const SUB_S_FMT: u32 = code(RW, b'V', 5, 88);
pub const SUB_ENUM_SIZE: u32 = code(RW, b'V', 74, 64);
pub const SUB_S_SELECTION: u32 = code(RW, b'V', 62, 64);

pub fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(path)
}

pub fn call<const N: usize>(f: &File, code: u32, arg: &mut Arg<N>) -> io::Result<()> {
    debug_assert_eq!((code >> 16 & 0x3fff) as usize, N);
    loop {
        // SAFETY: `arg` has exactly the size the call names; pointers inside it are set by the
        // callers to buffers that outlive the call.
        if unsafe { libc::ioctl(f.as_raw_fd(), code as _, arg.0.as_mut_ptr()) } >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_codes_are_those_of_the_kernel_headers() {
        assert_eq!(MEDIA_TOPOLOGY, 0xc0487c04);
        assert_eq!(MEDIA_LINK, 0xc0347c03);
        assert_eq!(QUERYCAP, 0x80685600);
        assert_eq!(S_FMT, 0xc0d05605);
        assert_eq!(DQBUF, 0xc0585611);
        assert_eq!(STREAMON, 0x40045612);
        assert_eq!(QUERYCTRL, 0xc0445624);
        assert_eq!(SUB_S_FMT, 0xc0585605);
        assert_eq!(SUB_ENUM_SIZE, 0xc040564a);
        assert_eq!(ENCODER_CMD, 0xc028564d);
        assert_eq!(SUB_S_SELECTION, 0xc040563e);
    }
}
