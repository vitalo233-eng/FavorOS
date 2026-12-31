//! Nodes of the kernel that give frames, and the parts of a camera that take orders: exposure,
//! gain, the motor of the lens.

use super::ioctl::{self, Arg};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::Duration;

pub mod cid {
    pub const BRIGHTNESS: u32 = 0x0098_0900;
    pub const AUTO_WHITE: u32 = 0x0098_090c;
    pub const SATURATION: u32 = 0x0098_0902;
    pub const CONTRAST: u32 = 0x0098_0901;
    pub const RED_BALANCE: u32 = 0x0098_090e;
    pub const BLUE_BALANCE: u32 = 0x0098_090f;
    pub const EXPOSURE: u32 = 0x0098_0911;
    pub const GAIN: u32 = 0x0098_0913;
    pub const HFLIP: u32 = 0x0098_0914;
    pub const VFLIP: u32 = 0x0098_0915;
    pub const WHITE_KELVIN: u32 = 0x0098_091a;
    pub const EXPOSURE_AUTO: u32 = 0x009a_0901;
    pub const EXPOSURE_ABSOLUTE: u32 = 0x009a_0902;
    pub const FOCUS_ABSOLUTE: u32 = 0x009a_090a;
    pub const FOCUS_AUTO: u32 = 0x009a_090c;
    pub const ZOOM_ABSOLUTE: u32 = 0x009a_090d;
    pub const ORIENTATION: u32 = 0x009a_0922;
    pub const ROTATION: u32 = 0x009a_0923;
    pub const VBLANK: u32 = 0x009e_0901;
    pub const HBLANK: u32 = 0x009e_0902;
    pub const ANALOGUE_GAIN: u32 = 0x009e_0903;
    pub const PIXEL_RATE: u32 = 0x009f_0902;
    pub const DIGITAL_GAIN: u32 = 0x009f_0905;
    /// Nine numbers row by row, 1024 is one: the colour matrix of a Qualcomm receiver.
    pub const COLOUR_MATRIX: u32 = 0x0098_1ff0;
}

const CAPTURE: u32 = 1;
const CAPTURE_MULTI: u32 = 9;
const MMAP: u32 = 1;
const CAP_CAPTURE: u32 = 0x1;
const CAP_CAPTURE_MULTI: u32 = 0x1000;
const CAP_META: u32 = 0x0080_0000;
const CAP_IO_MC: u32 = 0x2000_0000;

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

pub fn fourcc_name(v: u32) -> String {
    String::from_utf8_lossy(&v.to_le_bytes()).trim_end().to_string()
}

/// Which colour the top left pixel of a sensor has, and its neighbours with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Bayer {
    Rggb,
    Grbg,
    Gbrg,
    Bggr,
}

impl Bayer {
    /// Where the red pixel lies in a block of two by two.
    pub fn red(self) -> (u32, u32) {
        match self {
            Bayer::Rggb => (0, 0),
            Bayer::Grbg => (1, 0),
            Bayer::Gbrg => (0, 1),
            Bayer::Bggr => (1, 1),
        }
    }
}

/// A raw frame of a sensor as it lies in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Raw {
    pub bayer: Bayer,
    pub bits: u8,
    /// Four pixels in five bytes (or two in three), and not two bytes each.
    pub packed: bool,
}

const BAYERS: [Bayer; 4] = [Bayer::Bggr, Bayer::Gbrg, Bayer::Grbg, Bayer::Rggb];

/// Codes on the wire and the formats in memory that fit them, the best first.
const RAW: [(u8, [u32; 4], [[u8; 4]; 4], [[u8; 4]; 4]); 4] = [
    (10, [0x3007, 0x300e, 0x300a, 0x300f], [*b"pBAA", *b"pGAA", *b"pgAA", *b"pRAA"], [*b"BG10", *b"GB10", *b"BA10", *b"RG10"]),
    (12, [0x3008, 0x3010, 0x3011, 0x3012], [*b"pBCC", *b"pGCC", *b"pgCC", *b"pRCC"], [*b"BG12", *b"GB12", *b"BA12", *b"RG12"]),
    (14, [0x3019, 0x301a, 0x301b, 0x301c], [*b"pBEE", *b"pGEE", *b"pgEE", *b"pREE"], [*b"BG14", *b"GB14", *b"GR14", *b"RG14"]),
    (8, [0x3001, 0x3013, 0x3002, 0x3014], [*b"BA81", *b"GBRG", *b"GRBG", *b"RGGB"], [*b"BA81", *b"GBRG", *b"GRBG", *b"RGGB"]),
];

/// What a code of the sensor means, and the formats in memory to ask for.
pub fn raw_of_code(code: u32) -> Option<(Raw, [u32; 2])> {
    RAW.iter().find_map(|(bits, codes, packed, plain)| {
        let i = codes.iter().position(|&c| c == code)?;
        Some((Raw { bayer: BAYERS[i], bits: *bits, packed: *bits != 8 }, [fourcc(&packed[i]), fourcc(&plain[i])]))
    })
}

pub fn raw_of_format(f: u32) -> Option<Raw> {
    RAW.iter().find_map(|(bits, _, packed, plain)| {
        let at = |l: &[[u8; 4]; 4]| l.iter().position(|c| fourcc(c) == f);
        at(packed)
            .map(|i| Raw { bayer: BAYERS[i], bits: *bits, packed: *bits != 8 })
            .or_else(|| at(plain).map(|i| Raw { bayer: BAYERS[i], bits: *bits, packed: false }))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub min: i32,
    pub max: i32,
    pub step: i32,
    pub default: i32,
    pub writable: bool,
}

impl Range {
    pub fn fit(&self, v: i32) -> i32 {
        let v = v.clamp(self.min, self.max);
        let s = self.step.max(1);
        self.min + (v - self.min) / s * s
    }
}

/// The controls of one device.
pub struct Knobs {
    file: File,
    ranges: HashMap<u32, Range>,
}

impl Knobs {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut k = Self { file: ioctl::open(path)?, ranges: HashMap::new() };
        k.refresh();
        Ok(k)
    }

    /// The limits change with the mode: the exposure ends where the frame ends.
    pub fn refresh(&mut self) {
        self.ranges.clear();
        let mut id = 0;
        loop {
            let mut a = Arg::<68>::default().set(0, id | 0x8000_0000);
            if ioctl::call(&self.file, ioctl::QUERYCTRL, &mut a).is_err() || a.u32(0) <= id {
                break;
            }
            id = a.u32(0);
            let flags = a.u32(56);
            if flags & 1 == 0 {
                let r = Range { min: a.i32(40), max: a.i32(44), step: a.i32(48), default: a.i32(52), writable: flags & 4 == 0 };
                self.ranges.insert(id, r);
            }
        }
    }

    pub fn range(&self, id: u32) -> Option<Range> {
        self.ranges.get(&id).copied()
    }

    pub fn get(&self, id: u32) -> Option<i32> {
        self.range(id)?;
        let mut a = Arg::<8>::default().set(0, id);
        ioctl::call(&self.file, ioctl::G_CTRL, &mut a).ok()?;
        Some(a.i32(4))
    }

    /// Sets a control as near as it goes; returns what was set.
    pub fn set(&self, id: u32, v: i32) -> Option<i32> {
        let v = self.range(id).filter(|r| r.writable)?.fit(v);
        let mut a = Arg::<8>::default().set(0, id).set(4, v as u32);
        ioctl::call(&self.file, ioctl::S_CTRL, &mut a).ok()?;
        Some(v)
    }

    pub fn list(&self) -> Vec<(u32, Range)> {
        let mut v: Vec<_> = self.ranges.iter().map(|(a, b)| (*a, *b)).collect();
        v.sort_by_key(|k| k.0);
        v
    }

    /// The number of a 64-bit control of the kernel, which has a call of its own: the rate of pixels.
    pub fn get64(&self, id: u32) -> Option<i64> {
        // struct v4l2_ext_control (20 bytes, packed) and struct v4l2_ext_controls (32 bytes).
        let mut c = [0u8; 20];
        c[0..4].copy_from_slice(&id.to_ne_bytes());
        let mut a = Arg::<32>::default().set(4, 1);
        a.put64(24, c.as_mut_ptr() as u64);
        const G_EXT: u32 = 3 << 30 | 32 << 16 | (b'V' as u32) << 8 | 71;
        ioctl::call(&self.file, G_EXT, &mut a).ok()?;
        Some(i64::from_ne_bytes(c[12..20].try_into().unwrap()))
    }

    /// Sets a control made of several numbers.
    pub fn set_all(&self, id: u32, v: &[i32]) -> io::Result<()> {
        let bytes: Vec<u8> = v.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let mut c = [0u8; 20];
        c[0..4].copy_from_slice(&id.to_ne_bytes());
        c[4..8].copy_from_slice(&(bytes.len() as u32).to_ne_bytes());
        c[12..20].copy_from_slice(&(bytes.as_ptr() as u64).to_ne_bytes());
        let mut a = Arg::<32>::default().set(4, 1);
        a.put64(24, c.as_mut_ptr() as u64);
        const S_EXT: u32 = 3 << 30 | 32 << 16 | (b'V' as u32) << 8 | 72;
        ioctl::call(&self.file, S_EXT, &mut a)
    }

    pub fn file(&self) -> &File {
        &self.file
    }
}

/// The format on one end of a link.
pub fn sub_format(f: &File, pad: u32, set: Option<(u32, u32, u32)>) -> io::Result<(u32, u32, u32)> {
    let mut a = Arg::<88>::default().set(0, 1).set(4, pad);
    if let Some((w, h, code)) = set {
        a.put(8, w);
        a.put(12, h);
        a.put(16, code);
        a.put(20, 1);
        ioctl::call(f, ioctl::SUB_S_FMT, &mut a)?;
    } else {
        ioctl::call(f, ioctl::SUB_G_FMT, &mut a)?;
    }
    Ok((a.u32(8), a.u32(12), a.u32(16)))
}

/// Asks a part of the way to make the picture smaller; returns the size it took.
pub fn sub_scale(f: &File, pad: u32, to: (u32, u32)) -> io::Result<(u32, u32)> {
    let mut a = Arg::<64>::default().set(0, 1).set(4, pad).set(8, 0x100).set(24, to.0).set(28, to.1);
    ioctl::call(f, ioctl::SUB_S_SELECTION, &mut a)?;
    Ok((a.u32(24), a.u32(28)))
}

/// All modes of a sensor: width, height, code.
pub fn sub_modes(f: &File) -> Vec<(u32, u32, u32)> {
    let mut out = Vec::new();
    for i in 0..64 {
        let mut c = Arg::<48>::default().set(4, i).set(12, 1);
        if ioctl::call(f, ioctl::SUB_ENUM_CODE, &mut c).is_err() {
            break;
        }
        let code = c.u32(8);
        for j in 0..64 {
            let mut s = Arg::<64>::default().set(0, j).set(8, code).set(28, 1);
            if ioctl::call(f, ioctl::SUB_ENUM_SIZE, &mut s).is_err() {
                break;
            }
            out.push((s.u32(16), s.u32(24), code));
        }
    }
    out
}

/// A size a camera gives by itself, with its rates.
#[derive(Debug, Clone, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    /// Frames per second, the highest.
    pub fps: f32,
}

pub struct Node {
    file: File,
    kind: u32,
    /// Formats follow the links in front of it.
    pub by_links: bool,
    pub driver: String,
    pub card: String,
    pub bus: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
}

impl Node {
    /// `None` when the node gives no pictures.
    pub fn open(path: &Path) -> Option<Self> {
        let file = ioctl::open(path).ok()?;
        let mut c = Arg::<104>::default();
        ioctl::call(&file, ioctl::QUERYCAP, &mut c).ok()?;
        let caps = if c.u32(84) & 0x8000_0000 != 0 { c.u32(88) } else { c.u32(84) };
        let kind = if caps & CAP_META != 0 && caps & CAP_CAPTURE == 0 {
            return None;
        } else if caps & CAP_CAPTURE_MULTI != 0 {
            CAPTURE_MULTI
        } else if caps & CAP_CAPTURE != 0 {
            CAPTURE
        } else {
            return None;
        };
        Some(Self { file, kind, by_links: caps & CAP_IO_MC != 0, driver: c.text(0, 16), card: c.text(16, 32), bus: c.text(48, 32) })
    }

    pub fn formats(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for i in 0..128 {
            let mut a = Arg::<64>::default().set(0, i).set(4, self.kind);
            if ioctl::call(&self.file, ioctl::ENUM_FMT, &mut a).is_err() {
                break;
            }
            if !out.contains(&a.u32(44)) {
                out.push(a.u32(44));
            }
        }
        out
    }

    pub fn modes(&self) -> Vec<Mode> {
        let mut out = Vec::new();
        for format in self.formats() {
            for i in 0..128 {
                let mut a = Arg::<44>::default().set(0, i).set(4, format);
                if ioctl::call(&self.file, ioctl::ENUM_FRAMESIZES, &mut a).is_err() || a.u32(8) != 1 {
                    break;
                }
                let (width, height) = (a.u32(12), a.u32(16));
                let mut fps = 0f32;
                for j in 0..64 {
                    let mut t = Arg::<52>::default().set(0, j).set(4, format).set(8, width).set(12, height);
                    if ioctl::call(&self.file, ioctl::ENUM_FRAMEINTERVALS, &mut t).is_err() || t.u32(16) != 1 {
                        break;
                    }
                    fps = fps.max(t.u32(24) as f32 / t.u32(20).max(1) as f32);
                }
                out.push(Mode { width, height, format, fps });
            }
        }
        out
    }

    pub fn set(&self, width: u32, height: u32, format: u32) -> io::Result<Layout> {
        self.set_wide(width, height, format, 0)
    }

    /// The same with lines at least `stride` bytes apart, where the node takes such a wish.
    pub fn set_wide(&self, width: u32, height: u32, format: u32, stride: u32) -> io::Result<Layout> {
        let multi = self.kind == CAPTURE_MULTI;
        let mut a = Arg::<208>::default().set(0, self.kind).set(8, width).set(12, height).set(16, format);
        if multi {
            a.put(20, 1);
            a.0[8 + 180] = 1;
            a.put(8 + 20 + 4, stride);
        } else {
            a.put(20, 1);
        }
        ioctl::call(&self.file, ioctl::S_FMT, &mut a)?;
        let stride = if multi { a.u32(8 + 20 + 4) } else { a.u32(8 + 16) };
        let l = Layout { width: a.u32(8), height: a.u32(12), stride, format: a.u32(16) };
        if l.format != format {
            return Err(io::Error::new(io::ErrorKind::Unsupported, format!("the node gives {}", fourcc_name(l.format))));
        }
        Ok(l)
    }

    pub fn set_rate(&self, fps: u32) {
        let mut a = Arg::<204>::default().set(0, self.kind).set(12, 1).set(16, fps);
        let _ = ioctl::call(&self.file, ioctl::S_PARM, &mut a);
    }

    /// Starts the frames.
    pub fn start(self, layout: Layout, count: u32) -> io::Result<Stream> {
        let mut r = Arg::<20>::default().set(0, count).set(4, self.kind).set(8, MMAP);
        ioctl::call(&self.file, ioctl::REQBUFS, &mut r)?;
        let mut s = Stream { bufs: Vec::new(), node: self, layout };
        for i in 0..r.u32(0) {
            let (at, len) = s.place(i)?;
            let mut e = Arg::<64>::default().set(0, s.node.kind).set(4, i).set(12, libc::O_CLOEXEC as u32);
            // SAFETY: the kernel just gave us this file, and nobody else knows its number.
            let dma = ioctl::call(&s.node.file, ioctl::EXPBUF, &mut e)
                .ok()
                .map(|_| unsafe { OwnedFd::from_raw_fd(e.i32(16)) });
            // SAFETY: place and length come from the kernel; the mapping goes in `Drop`.
            let p = unsafe {
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, s.node.file.as_raw_fd(), at as _)
            };
            if p == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            s.bufs.push(Buf { map: p as *mut u8, len, dma });
            s.give_back(i as usize)?;
        }
        let mut k = Arg::<4>::default().set(0, s.node.kind);
        ioctl::call(&s.node.file, ioctl::STREAMON, &mut k)?;
        Ok(s)
    }
}

struct Buf {
    map: *mut u8,
    len: usize,
    dma: Option<OwnedFd>,
}

pub struct Stream {
    bufs: Vec<Buf>,
    node: Node,
    pub layout: Layout,
}

// SAFETY: the mappings belong to the stream and are only read through `&self`.
unsafe impl Send for Stream {}

#[derive(Debug, Clone, Copy)]
pub struct Taken {
    pub index: usize,
    pub sequence: u32,
    /// Of the monotonic clock.
    pub time: Duration,
    pub used: usize,
    pub damaged: bool,
}

impl Stream {
    fn arg(&self, plane: &mut Arg<64>) -> Arg<88> {
        let mut a = Arg::<88>::default().set(4, self.node.kind).set(60, MMAP);
        if self.node.kind == CAPTURE_MULTI {
            a.put64(64, plane.0.as_mut_ptr() as u64);
            a.put(72, 1);
        }
        a
    }

    fn place(&self, i: u32) -> io::Result<(u32, usize)> {
        let mut p = Arg::<64>::default();
        let mut a = self.arg(&mut p).set(0, i);
        ioctl::call(&self.node.file, ioctl::QUERYBUF, &mut a)?;
        Ok(if self.node.kind == CAPTURE_MULTI { (p.u32(8), p.u32(4) as usize) } else { (a.u32(64), a.u32(72) as usize) })
    }

    pub fn give_back(&self, index: usize) -> io::Result<()> {
        let mut p = Arg::<64>::default();
        let mut a = self.arg(&mut p).set(0, index as u32);
        ioctl::call(&self.node.file, ioctl::QBUF, &mut a)
    }

    /// The next frame, or `None` when none came in time.
    pub fn next(&self, wait: Duration) -> io::Result<Option<Taken>> {
        let mut pfd = libc::pollfd { fd: self.node.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid entry.
        if unsafe { libc::poll(&mut pfd, 1, wait.as_millis() as i32) } <= 0 {
            return Ok(None);
        }
        let mut p = Arg::<64>::default();
        let mut a = self.arg(&mut p);
        match ioctl::call(&self.node.file, ioctl::DQBUF, &mut a) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
        }
        Ok(Some(Taken {
            index: a.u32(0) as usize,
            sequence: a.u32(56),
            time: Duration::from_secs(a.u64(24)) + Duration::from_micros(a.u64(32)),
            used: if self.node.kind == CAPTURE_MULTI { p.u32(0) as usize } else { a.u32(8) as usize },
            damaged: a.u32(12) & 0x40 != 0,
        }))
    }

    pub fn data(&self, index: usize) -> &[u8] {
        let b = &self.bufs[index];
        // SAFETY: mapped with this length until the stream is dropped.
        unsafe { std::slice::from_raw_parts(b.map, b.len) }
    }

    /// The memory of a frame for the video card.
    pub fn dma(&self, index: usize) -> Option<std::os::fd::RawFd> {
        self.bufs[index].dma.as_ref().map(|d| d.as_raw_fd())
    }

    pub fn len(&self) -> usize {
        self.bufs.len()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut k = Arg::<4>::default().set(0, self.node.kind);
        let _ = ioctl::call(&self.node.file, ioctl::STREAMOFF, &mut k);
        for b in &self.bufs {
            // SAFETY: mapped in `start`, unmapped once.
            unsafe { libc::munmap(b.map as _, b.len) };
        }
        let mut r = Arg::<20>::default().set(4, self.node.kind).set(8, MMAP);
        let _ = ioctl::call(&self.node.file, ioctl::REQBUFS, &mut r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_of_a_sensor_names_its_colours_and_formats() {
        let (r, f) = raw_of_code(0x300f).unwrap();
        assert_eq!(r, Raw { bayer: Bayer::Rggb, bits: 10, packed: true });
        assert_eq!(f.map(fourcc_name), ["pRAA", "RG10"]);
        assert_eq!(raw_of_format(fourcc(b"GB12")), Some(Raw { bayer: Bayer::Gbrg, bits: 12, packed: false }));
        assert!(!raw_of_code(0x3001).unwrap().0.packed);
        assert!(raw_of_format(fourcc(b"MJPG")).is_none());
        assert_eq!(Bayer::Gbrg.red(), (0, 1));
    }

    #[test]
    fn a_value_is_brought_to_a_step_of_its_control() {
        let r = Range { min: 4, max: 100, step: 8, default: 4, writable: true };
        assert_eq!((r.fit(0), r.fit(21), r.fit(999)), (4, 20, 100));
    }
}
