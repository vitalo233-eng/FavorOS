//! The machine-vision block of a Snapdragon (/dev/eva): makes a frame small and tells where every
//! part of the picture went since the last one. The processor only waits meanwhile. One program
//! at a time has it; without it everything here is `None` and the processor does the work.

use super::ioctl::{self, Arg};
use super::v4l::{fourcc, Layout};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;

/// Pictures the motion is looked for in are so wide; places of the field are two of their pixels.
const WIDE: usize = 640;
/// A row of a picture begins at a multiple of this.
const ROW: usize = 128;
/// Large pictures have to be so many rows high, or a multiple of it: a few of the last ones are
/// left out.
const BLOCK: u32 = 32;
/// Memory the motion search keeps for itself.
const KEEP: usize = 0x59b000;
const WORK: usize = 0x18000;

/// Memory both sides see.
struct Mem {
    handle: u32,
    map: *mut u8,
    len: usize,
}

impl Drop for Mem {
    fn drop(&mut self) {
        // SAFETY: mapped with this length in `Block::mem` and used by nobody else. The driver
        // keeps the memory itself until the file is closed.
        unsafe { libc::munmap(self.map as *mut _, self.len) };
    }
}

impl Mem {
    fn bytes(&self) -> &[u8] {
        // SAFETY: mapped while `self` lives; the block writes only while `Block::run` waits.
        unsafe { std::slice::from_raw_parts(self.map, self.len) }
    }

    fn put(&mut self, words: &[u32]) {
        assert!(words.len() * 4 <= self.len);
        // SAFETY: the length was just looked at; the mapping begins at a page.
        unsafe { std::slice::from_raw_parts_mut(self.map as *mut u32, words.len()) }.copy_from_slice(words);
    }
}

struct Block(File);

impl Block {
    fn open() -> io::Result<Self> {
        let f = ioctl::open(Path::new("/dev/eva"))?;
        let mut i = Arg::<16>::default();
        ioctl::call(&f, ioctl::EVA_INFO, &mut i)?;
        // The commands below are those of this chip.
        if (i.u32(0), i.u32(4)) != (1, 8450) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(Self(f))
    }

    fn mem(&self, len: usize) -> io::Result<Mem> {
        let mut a = Arg::<24>::default().set(0, len as u32);
        ioctl::call(&self.0, ioctl::EVA_ALLOC, &mut a)?;
        let len = a.u32(0) as usize;
        // SAFETY: place and length come from the driver; the mapping goes in `Drop`.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, self.0.as_raw_fd(), a.u64(16) as _) };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Mem { handle: a.u32(8), map: p as *mut u8, len })
    }

    /// Memory of another device.
    fn bring(&self, dma: RawFd) -> io::Result<u32> {
        let mut a = Arg::<24>::default().set(4, dma as u32);
        ioctl::call(&self.0, ioctl::EVA_IMPORT, &mut a)?;
        Ok(a.u32(8))
    }

    /// Runs one command; `places` are words of it and the memory that belongs there.
    fn run(&self, words: &[u32], places: &[(u32, u32)]) -> io::Result<()> {
        let places: Vec<u32> = places.iter().flat_map(|p| [p.0, p.1]).collect();
        let mut answer = [0u32; 256];
        let mut a = Arg::<40>::default().set(24, words.len() as u32).set(28, places.len() as u32 / 2).set(32, 256).set(36, 300);
        a.put64(0, words.as_ptr() as u64);
        a.put64(8, places.as_ptr() as u64);
        a.put64(16, answer.as_mut_ptr() as u64);
        ioctl::call(&self.0, ioctl::EVA_RUN, &mut a)?;
        if a.u32(32) < 4 || answer[3] != 0 {
            return Err(io::Error::other(format!("the block refused {:#x}: {:#x}", words[1], answer[3])));
        }
        Ok(())
    }
}

/// An empty command of so many words.
fn command<const N: usize>(kind: u32) -> [u32; N] {
    let mut p = [0; N];
    (p[0], p[1]) = (N as u32 * 4, kind);
    p
}

/// A frame made smaller. Colours lie behind the brightness, in the same memory.
fn shrink(from: Layout, to: Layout) -> [u32; 82] {
    let mut p = command::<82>(0x401_1003);
    (p[11], p[12], p[13]) = (2, from.width, from.height & !(BLOCK - 1));
    (p[23], p[25], p[27]) = (2, to.width, to.height);
    for (at, l) in [(15, from), (30, to)] {
        let area = l.stride * l.height;
        (p[at], p[at + 2], p[at + 4], p[at + 6]) = (l.stride, l.stride, area, area / 2);
    }
    p[45] = 1;
    for at in [47, 55] {
        p[at..at + 8].copy_from_slice(&[0, 0x40000, 0x80_0000, 0xc00_0001, 0x14, 0x180, 0x1c00, 0x20000]);
    }
    p
}

/// How the motion search weighs what it finds.
fn weights() -> [u32; 92] {
    let mut t = [0; 92];
    // By likeness: little up to a point, then ever more, then all.
    for i in 1..=10 {
        t[i] = (205.0 + 819.0 * ((i - 1) as f32 / 9.0).powi(4)).round() as u32;
    }
    t[11..18].fill(1024);
    // A picture between pixels: the four parts of a cubic curve in sixteenths.
    let near = |x: f32| ((1.5 * x - 2.5) * x * x + 1.0) * 4096.0;
    let far = |x: f32| (((-0.5 * x + 2.5) * x - 4.0) * x + 2.0) * 4096.0;
    for i in 0..16 {
        let x = i as f32 / 16.0;
        t[18 + i] = (far(1.0 + x).round() as i32 & 0x3fff) as u32;
        t[34 + i] = near(x).round() as u32;
        t[50 + i] = near(1.0 - x).round() as u32 ;
        t[66 + i] = (far(2.0 - x).round() as i32 & 0x3fff) as u32;
    }
    // Weights of five steps of smoothing, and one through 1, 3, 5, 7 and 9 for averages.
    for (i, (a, b)) in [(5, 10), (10, 10), (15, 10), (20, 10), (25, 100)].into_iter().enumerate() {
        t[82 + i] = a << 8 | b;
        let n = 2 * i as u32 + 1;
        t[87 + i] = (0x8000 + n / 2) / n * 0x1_0001;
    }
    t
}

/// Where the parts of the picture went between the last two frames.
pub struct Flow {
    block: Block,
    from: Layout,
    /// The block shrinks to a quarter at most: large frames take two steps.
    half: Option<(Mem, Layout)>,
    w: usize,
    h: usize,
    row: usize,
    keep: Mem,
    tables: [Mem; 3],
    work: [Mem; 2],
    small: [Mem; 2],
    field: Mem,
    sure: Mem,
    /// Memory of the camera's frames by their numbers.
    frames: Vec<Option<u32>>,
    /// The small picture of now is `small[turn]`; how many there have been.
    turn: usize,
    seen: u32,
}

// SAFETY: the mappings belong to the value and are only read through `&self`.
unsafe impl Send for Flow {}

impl Flow {
    /// `None` when there is no such block, another program has it, or it does not read these
    /// frames.
    pub fn open(from: Layout) -> Option<Self> {
        match Self::try_open(from) {
            Ok(f) => Some(f),
            Err(e) => {
                if !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::ResourceBusy | io::ErrorKind::Unsupported) {
                    eprintln!("camera: machine vision: {e}");
                }
                None
            }
        }
    }

    fn try_open(from: Layout) -> io::Result<Self> {
        let (w, h) = (WIDE, (WIDE * from.height as usize / from.width.max(1) as usize + 8) & !15);
        let fits = (WIDE..=WIDE * 8).contains(&(from.width as usize)) && (240..=WIDE).contains(&h);
        if from.format != fourcc(b"NV12") || from.stride as usize % ROW != 0 || !fits {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let block = Block::open()?;
        let row = w.next_multiple_of(ROW);
        // The search counts whole blocks of 32 rows.
        let area = row * h.next_multiple_of(32);
        let picture = area * 3 / 2;
        let [keep, a, b, c, d, e, f, g, field, sure] =
            [KEEP, 0x58, 0x730, 0x18, WORK, WORK, picture, picture, w * h, w * h / 4].map(|n| block.mem(n));
        let half = if from.width as usize > WIDE * 3 {
            let (w, h) = (WIDE * 2, h * 2);
            let row = w.next_multiple_of(ROW);
            let l = Layout { width: w as u32, height: h as u32, stride: row as u32, format: from.format };
            Some((block.mem(row * h * 3 / 2)?, l))
        } else {
            None
        };
        let mut s = Self { half, keep: keep?, tables: [a?, b?, c?], work: [d?, e?], small: [f?, g?], field: field?, sure: sure?, block, from, w, h, row, frames: Vec::new(), turn: 0, seen: 0 };
        let size = (w as u32) << 16 | h as u32;
        // Reach of the search and its patience.
        s.tables[0].put(&[0x4d5ef, 0, 0x230_1040, 0x121f_9643, 0x242_c517, 0, 0x820_8008, 0x14, 0x1b496, 0x35c8, 0, 0, 0, 0, 0, size, 0x78_0020, 0xf0_0040, 0x20]);
        s.tables[1].put(&weights());
        s.tables[2].put(&[1]);
        let mut p = command::<23>(0x401_104d);
        p[10] = 0x40;
        s.block.run(&p, &[(17, s.keep.handle)])?;
        let mut p = command::<31>(0x401_1059);
        let (r, area) = (row as u32, area as u32);
        (p[11], p[20]) = (1, 1);
        (p[13], p[17], p[22], p[26]) = (r, area, r, area);
        (p[29], p[30]) = (w as u32, h as u32);
        s.block.run(&p, &[])?;
        Ok(s)
    }

    /// Takes a frame. True when there was one before it, so that there is a motion.
    pub fn next(&mut self, index: usize, dma: RawFd) -> io::Result<bool> {
        if self.frames.len() <= index {
            self.frames.resize(index + 1, None);
        }
        let frame = match self.frames[index] {
            Some(f) => f,
            None => *self.frames[index].insert(self.block.bring(dma)?),
        };
        self.take(frame)
    }

    /// Frames were passed over: the next one has none before it.
    pub fn rest(&mut self) {
        self.seen = 0;
    }

    fn take(&mut self, frame: u32) -> io::Result<bool> {
        let (now, last) = (1 - self.turn, self.turn);
        let (from, l) = match &self.half {
            Some((m, l)) => {
                self.block.run(&shrink(self.from, *l), &[(64, m.handle), (76, frame)])?;
                (m.handle, *l)
            }
            None => (frame, self.from),
        };
        let to = Layout { width: self.w as u32, height: self.h as u32, stride: self.row as u32, format: l.format };
        self.block.run(&shrink(l, to), &[(64, self.small[now].handle), (76, from)])?;
        let first = self.seen == 0;
        let mut p = command::<81>(0x401_105a);
        (p[11], p[12], p[13]) = (1, first as u32, 1);
        let mut at = vec![
            (15, self.tables[0].handle),
            (21, self.tables[1].handle),
            (27, self.tables[2].handle),
            (33, self.work[now].handle),
            (39, self.work[last].handle),
            (51, self.small[now].handle),
            (63, self.field.handle),
            (69, self.sure.handle),
        ];
        if !first {
            at.push((45, self.small[last].handle));
        }
        self.block.run(&p, &at)?;
        (self.turn, self.seen) = (now, self.seen.saturating_add(1));
        Ok(!first)
    }

    /// Where a point of the picture of now was in the last one, in pixels of the small picture.
    fn at(&self, x: usize, y: usize) -> [f32; 2] {
        let (f, across) = (self.field.bytes(), self.w / 2);
        let v = |plane: usize| {
            let i = ((plane * self.h / 2 + y) * across + x) * 2;
            i16::from_ne_bytes([f[i], f[i + 1]]) as f32 / 256.0
        };
        [v(0), v(1)]
    }

    /// What became of the thing at a place (of one), `wide` of the longer side: how far it went,
    /// of one, and how much larger it is. `None` where most of it went nowhere in common.
    pub fn went(&self, at: [f32; 2], wide: f32) -> Option<([f32; 2], f32)> {
        if self.seen < 2 {
            return None;
        }
        // The field ends where the rows that were left out begin.
        let tall = self.from.height as f32 / (self.from.height & !(BLOCK - 1)) as f32;
        let (w, h) = (self.w as f32 / 2.0, self.h as f32 / 2.0);
        let (cx, cy, half) = (at[0] * w, at[1] * tall * h, (wide * w.max(h) / 2.0).max(3.0));
        // As far as the block looks, in places of the field.
        let span = |c: f32, reach: f32, most: f32| ((c - half - reach).max(0.0) as usize, (c + half + reach).min(most - 1.0).max(0.0) as usize);
        let ((x0, x1), (y0, y1)) = (span(cx, 60.0, w), span(cy, 32.0, h));
        let step = ((half / 10.0) as usize).max(1);
        let mut all = Vec::new();
        for y in (y0..=y1).step_by(step) {
            for x in (x0..=x1).step_by(step) {
                // What is there now, and was in the thing.
                let v = self.at(x, y);
                let from = [x as f32 + v[0] / 2.0 - cx, y as f32 + v[1] / 2.0 - cy];
                if from[0].abs() <= half && from[1].abs() <= half {
                    all.push((from, [-v[0], -v[1]]));
                }
            }
        }
        let m = common(&all)?;
        // Two pixels of the small picture are one place of the field.
        Some(([m.0[0] / self.w as f32, m.0[1] / self.h as f32 / tall], m.1))
    }

}

/// The motion most of the places share, and how much larger it makes what they belong to. Places
/// are given from the middle, in twos of pixels, motions in pixels.
fn common(all: &[([f32; 2], [f32; 2])]) -> Option<([f32; 2], f32)> {
    if all.len() < 9 {
        return None;
    }
    let middle = |i: usize| {
        let mut v: Vec<f32> = all.iter().map(|a| a.1[i]).collect();
        let n = v.len() / 2;
        *v.select_nth_unstable_by(n, |a, b| a.total_cmp(b)).1
    };
    let m = [middle(0), middle(1)];
    let far = all.iter().map(|a| a.0[0].hypot(a.0[1])).fold(1.0, f32::max);
    // Turning and coming nearer spread the motions; what is behind the thing goes its own way.
    let good: Vec<_> = all.iter().filter(|(p, v)| (v[0] - m[0]).hypot(v[1] - m[1]) < 0.75 + 0.2 * p[0].hypot(p[1]).min(far)).collect();
    if good.len() * 2 < all.len() {
        return None;
    }
    let n = good.len() as f32;
    let mean = |f: &dyn Fn(&([f32; 2], [f32; 2])) -> f32| good.iter().map(|g| f(g)).sum::<f32>() / n;
    let (p, v) = ([mean(&|g| g.0[0]), mean(&|g| g.0[1])], [mean(&|g| g.1[0]), mean(&|g| g.1[1])]);
    let (mut along, mut size) = (0.0, 0.0);
    for (q, u) in &good {
        let (x, y) = (q[0] - p[0], q[1] - p[1]);
        along += x * (u[0] - v[0]) + y * (u[1] - v[1]);
        size += 2.0 * (x * x + y * y);
    }
    let k = if size > 0.0 { along / size } else { 0.0 };
    Some(([v[0] - 2.0 * k * p[0], v[1] - 2.0 * k * p[1]], (1.0 + k).clamp(0.8, 1.25)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thing_comes_nearer_before_a_still_wall() {
        let mut all = Vec::new();
        for y in -10..=10 {
            for x in -10..=10 {
                let p = [x as f32, y as f32];
                let wall = x > 6;
                all.push((p, if wall { [0.0, 0.0] } else { [5.0 + 2.0 * p[0] * 0.04, -3.0 + 2.0 * p[1] * 0.04] }));
            }
        }
        let (m, k) = common(&all).unwrap();
        assert!((m[0] - 5.0).abs() < 0.2 && (m[1] + 3.0).abs() < 0.2 && (k - 1.04).abs() < 0.01, "{m:?} {k}");
    }

    #[test]
    fn no_common_way_is_none() {
        let mut dice = crate::sim::Dice(3);
        let all: Vec<_> = (0..100).map(|i| ([(i % 10) as f32 - 5.0, (i / 10) as f32 - 5.0], [dice.next() * 60.0, dice.next() * 60.0])).collect();
        assert!(common(&all).is_none());
        assert!(common(&all[..4]).is_none());
    }

    #[test]
    #[ignore]
    fn print_weights() {
        println!("W {:?}", weights());
    }

    #[test]
    fn the_curve_keeps_the_brightness() {
        let t = weights();
        assert_eq!((t[1], t[6], t[10], t[11]), (205, 283, 1024, 1024));
        assert_eq!((t[17], t[18], t[19], t[34], t[50], t[51], t[82], t[86], t[88]), (1024, 0, 16271, 4096, 0, 159, 1290, 6500, 0x2aab_2aab));
        let part = |v: u32| if v > 0x2000 { v as i32 - 0x4000 } else { v as i32 };
        for i in 0..16 {
            let sum: i32 = [18, 34, 50, 66].iter().map(|k| part(t[k + i])).sum();
            assert!((sum - 4096).abs() <= 2, "{i}: {sum}");
        }
    }

    /// Only where there is the block: `cargo test -- --ignored eva`.
    #[test]
    #[ignore]
    fn the_block_sees_what_moved() {
        for (w, h, quick) in [(1280u32, 960u32, 6.0), (1920, 1080, 6.0), (1280, 960, 40.0), (3264, 2448, 6.0), (4096, 3072, 6.0), (3840, 2160, 6.0)] {
            let l = Layout { width: w, height: h, stride: w.next_multiple_of(256), format: fourcc(b"NV12") };
            let mut f = Flow::try_open(l).unwrap();
            let k = w as f32 / WIDE as f32;
            let bytes = (l.stride * h * 3 / 2) as usize;
            let frames = [f.block.mem(bytes).unwrap(), f.block.mem(bytes).unwrap()];
            let mut cost = std::time::Duration::ZERO;
            for i in 0..12 {
                let m = &frames[i % 2];
                // SAFETY: the block is not at work now.
                let px = unsafe { std::slice::from_raw_parts_mut(m.map, m.len) };
                for y in 0..h as usize {
                    for x in 0..w as usize {
                        // Everything goes right by so many small pixels and up by two.
                        let (u, v) = (x as f32 / k - quick * i as f32, y as f32 / k + 2.0 * i as f32);
                        let s = (u * 0.21 + (v * 0.07).sin()).sin() * (v * 0.17).cos() + (u * 0.043 + v * 0.031).sin() + (u * 0.087).cos() * (v * 0.05).sin();
                        px[y * l.stride as usize + x] = (128.0 + 40.0 * s) as u8;
                    }
                }
                let t = std::time::Instant::now();
                let some = f.take(m.handle).unwrap();
                cost += t.elapsed();
                assert_eq!(some, i > 0);
                if some {
                    let (d, z) = f.went([0.5, 0.5], 0.15).unwrap();
                    let d = [d[0] * f.w as f32, d[1] * h as f32 / k];
                    println!("{w}x{h} {i}: {d:.2?} {z:.4}");
                    assert!((d[0] - quick).abs() < 0.3 && (d[1] + 2.0).abs() < 0.3 && (z - 1.0).abs() < 0.01, "{d:?} {z}");
                }
            }
            println!("{w}x{h}: {:?} a frame", cost / 12);
        }
    }
}
