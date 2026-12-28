//! The video encoder of a chip: pictures go in at one end, H.264 comes out at the other.

use super::ioctl::{self, Arg};
use super::v4l::{fourcc, Knobs};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

const IN: u32 = 10;
const OUT: u32 = 9;
const MMAP: u32 = 1;
const M2M_MULTI: u32 = 0x4000;
const LAST: u32 = 0x0010_0000;
const CODEC: u32 = 0x0099_0900;

/// An encoder for H.264 that takes NV12, if the machine has one.
pub fn find() -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir("/dev").ok()?.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().starts_with("/dev/video")).collect();
    v.sort();
    v.into_iter().find(|p| {
        let Ok(f) = ioctl::open(p) else { return false };
        let mut c = Arg::<104>::default();
        if ioctl::call(&f, ioctl::QUERYCAP, &mut c).is_err() || c.u32(88) & M2M_MULTI == 0 {
            return false;
        }
        let has = |kind, what: &[u8; 4]| {
            (0..64).any(|i| {
                let mut a = Arg::<64>::default().set(0, i).set(4, kind);
                ioctl::call(&f, ioctl::ENUM_FMT, &mut a).is_ok() && a.u32(44) == fourcc(what)
            })
        };
        has(OUT, b"H264") && has(IN, b"NV12")
    })
}

struct Buf {
    p: *mut u8,
    len: usize,
}

pub struct Encoder {
    file: File,
    ins: Vec<Buf>,
    outs: Vec<Buf>,
    free: Vec<usize>,
    size: (u32, u32),
    stride: usize,
    rows: usize,
}

// SAFETY: the mappings belong to the encoder alone.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn open(path: &Path, size: (u32, u32), fps: u32, bits: u32) -> io::Result<Self> {
        let file = ioctl::open(path)?;
        let format = |kind: u32, what: &[u8; 4], bytes: u32| {
            let mut a = Arg::<208>::default().set(0, kind).set(8, size.0).set(12, size.1).set(16, fourcc(what)).set(20, 1).set(24, 3).set(28, bytes);
            a.0[8 + 180] = 1;
            // Limited range of the wide standard, as televisions have it.
            a.0[8 + 182] = 2;
            a.0[8 + 183] = 2;
            a.0[8 + 184] = 1;
            ioctl::call(&file, ioctl::S_FMT, &mut a).map(|_| a)
        };
        format(OUT, b"H264", (size.0 * size.1).max(1 << 20))?;
        let a = format(IN, b"NV12", 0)?;
        let (rows, stride) = (a.u32(12) as usize, a.u32(32) as usize);
        let mut p = Arg::<204>::default().set(0, IN).set(12, 1).set(16, fps);
        let _ = ioctl::call(&file, ioctl::S_PARM, &mut p);
        let knobs = Knobs::open(path)?;
        for (id, v) in [(206, 0), (207, bits as i32), (208, bits as i32 * 3 / 2), (203, fps as i32), (358, fps as i32), (202, 0), (363, 4), (216, 1), (644, 1)] {
            knobs.set(CODEC + id, v);
        }
        let mut e = Self { file, ins: Vec::new(), outs: Vec::new(), free: Vec::new(), size, stride, rows };
        e.ins = e.buffers(IN, 6)?;
        e.outs = e.buffers(OUT, 6)?;
        e.free = (0..e.ins.len()).collect();
        for i in 0..e.outs.len() {
            e.queue(OUT, i, 0, Duration::ZERO)?;
        }
        for kind in [IN, OUT] {
            let mut k = Arg::<4>::default().set(0, kind);
            ioctl::call(&e.file, ioctl::STREAMON, &mut k)?;
        }
        Ok(e)
    }

    fn buffers(&self, kind: u32, n: u32) -> io::Result<Vec<Buf>> {
        let mut r = Arg::<20>::default().set(0, n).set(4, kind).set(8, MMAP);
        ioctl::call(&self.file, ioctl::REQBUFS, &mut r)?;
        (0..r.u32(0))
            .map(|i| {
                let mut p = Arg::<64>::default();
                let mut a = Arg::<88>::default().set(0, i).set(4, kind).set(60, MMAP).set(72, 1);
                a.put64(64, p.0.as_mut_ptr() as u64);
                ioctl::call(&self.file, ioctl::QUERYBUF, &mut a)?;
                let len = p.u32(4) as usize;
                // SAFETY: place and length are those of the kernel; unmapped in `Drop`.
                let m = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, self.file.as_raw_fd(), p.u32(8) as _) };
                if m == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(Buf { p: m as *mut u8, len }) }
            })
            .collect()
    }

    fn queue(&self, kind: u32, i: usize, used: u32, time: Duration) -> io::Result<()> {
        let len = if kind == IN { self.ins[i].len } else { self.outs[i].len };
        let mut p = Arg::<64>::default().set(0, used).set(4, len as u32);
        let mut a = Arg::<88>::default().set(0, i as u32).set(4, kind).set(60, MMAP).set(72, 1).set(20, 1);
        a.put64(24, time.as_secs());
        a.put64(32, time.subsec_micros() as u64);
        a.put64(64, p.0.as_mut_ptr() as u64);
        ioctl::call(&self.file, ioctl::QBUF, &mut a)
    }

    fn take(&self, kind: u32) -> io::Result<Option<(usize, usize, Duration, bool)>> {
        let mut p = Arg::<64>::default();
        let mut a = Arg::<88>::default().set(4, kind).set(60, MMAP).set(72, 1);
        a.put64(64, p.0.as_mut_ptr() as u64);
        match ioctl::call(&self.file, ioctl::DQBUF, &mut a) {
            Ok(()) => Ok(Some((a.u32(0) as usize, p.u32(0) as usize, Duration::from_secs(a.u64(24)) + Duration::from_micros(a.u64(32)), a.u32(12) & LAST != 0))),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            // The end was read.
            Err(e) if e.raw_os_error() == Some(libc::EPIPE) => Ok(Some((usize::MAX, 0, Duration::ZERO, true))),
            Err(e) => Err(e),
        }
    }

    fn wait(&self, ms: i32) {
        let mut p = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN | libc::POLLOUT, revents: 0 };
        // SAFETY: one valid entry.
        unsafe { libc::poll(&mut p, 1, ms) };
    }

    /// Hands out what is ready. Returns true at the end of the stream.
    fn collect(&mut self, out: &mut dyn FnMut(&[u8], Duration) -> io::Result<()>) -> io::Result<bool> {
        while let Some((i, _, _, _)) = self.take(IN)? {
            if i < self.ins.len() {
                self.free.push(i);
            } else {
                break;
            }
        }
        while let Some((i, used, time, last)) = self.take(OUT)? {
            if i < self.outs.len() {
                if used > 0 {
                    // SAFETY: the kernel wrote this many bytes into the mapping.
                    out(unsafe { std::slice::from_raw_parts(self.outs[i].p, used.min(self.outs[i].len)) }, time)?;
                }
                if !last {
                    self.queue(OUT, i, 0, Duration::ZERO)?;
                }
            }
            if last {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Takes a picture (NV12 without gaps).
    pub fn picture(&mut self, nv12: &[u8], time: Duration, out: &mut dyn FnMut(&[u8], Duration) -> io::Result<()>) -> io::Result<()> {
        for _ in 0..50 {
            self.collect(out)?;
            if !self.free.is_empty() {
                break;
            }
            self.wait(40);
        }
        let i = self.free.pop().ok_or(io::ErrorKind::TimedOut)?;
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let b = &self.ins[i];
        let need = self.stride * self.rows + self.stride * h / 2;
        assert!(nv12.len() >= w * h * 3 / 2);
        if b.len < self.stride * self.rows + self.stride * (h / 2 - 1) + w {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the encoder has too little room"));
        }
        // SAFETY: the mapping is this long and nobody else writes it now.
        let to = unsafe { std::slice::from_raw_parts_mut(b.p, b.len) };
        for y in 0..h {
            to[y * self.stride..][..w].copy_from_slice(&nv12[y * w..][..w]);
        }
        for y in 0..h / 2 {
            to[(self.rows + y) * self.stride..][..w].copy_from_slice(&nv12[(h + y) * w..][..w]);
        }
        self.queue(IN, i, need.min(b.len) as u32, time)
    }

    pub fn finish(&mut self, out: &mut dyn FnMut(&[u8], Duration) -> io::Result<()>) -> io::Result<()> {
        let mut c = Arg::<40>::default().set(0, 1);
        ioctl::call(&self.file, ioctl::ENCODER_CMD, &mut c)?;
        for _ in 0..50 {
            if self.collect(out)? {
                break;
            }
            self.wait(40);
        }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        for kind in [IN, OUT] {
            let mut k = Arg::<4>::default().set(0, kind);
            let _ = ioctl::call(&self.file, ioctl::STREAMOFF, &mut k);
        }
        for b in self.ins.iter().chain(&self.outs) {
            // SAFETY: mapped in `buffers`, unmapped once.
            unsafe { libc::munmap(b.p as _, b.len) };
        }
    }
}
