//! Readings of a running chain for Settings → Sound: a small file (in /run, that is, in
//! memory) the plugin maps when it starts and writes into as it plays: numbers, and for the
//! output the last moments of the sound before and after the effects. Writing is a few stores,
//! so the sound never waits; reading is reading a file.

use std::fs::{OpenOptions, Permissions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

/// The plugin writes its readings into the file this variable names (set by favor-soundd).
pub const VARIABLE: &str = "FAVOR_DSP_METERS";
/// Samples of each of the two sounds.
pub const RING: usize = 4096;
/// First a counter that grows with every writing, then the values, last the place in the rings.
const HEAD: usize = 64;
const PLACE: usize = HEAD - 1;
const WORDS: usize = HEAD + 2 * RING;
const BYTES: usize = WORDS * 4;

extern "C" {
    fn mmap(addr: *mut std::ffi::c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut std::ffi::c_void;
    fn munmap(addr: *mut std::ffi::c_void, len: usize) -> i32;
}

pub struct Board {
    words: *mut AtomicU32,
    place: usize,
}

// SAFETY: the mapping belongs to the board and is only touched through atomics.
unsafe impl Send for Board {}

impl Board {
    pub fn open(path: &Path) -> Option<Board> {
        let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path).ok()?;
        // What plays is nobody's business but the owner's, an older file included.
        f.set_permissions(Permissions::from_mode(0o600)).ok()?;
        f.set_len(BYTES as u64).ok()?;
        // PROT_READ | PROT_WRITE, MAP_SHARED.
        // SAFETY: a new shared mapping of a file that is at least this long.
        let p = unsafe { mmap(std::ptr::null_mut(), BYTES, 3, 1, f.as_raw_fd(), 0) };
        (p as isize != -1).then_some(Board { words: p as *mut AtomicU32, place: 0 })
    }

    fn word(&self, i: usize) -> &AtomicU32 {
        debug_assert!(i < WORDS);
        // SAFETY: `i` is under WORDS at every call, and the mapping lives as long as the board.
        unsafe { &*self.words.add(i) }
    }

    pub fn write(&self, values: &[f32]) {
        for (i, v) in values.iter().take(PLACE - 1).enumerate() {
            self.word(i + 1).store(v.to_bits(), Ordering::Relaxed);
        }
        self.word(0).fetch_add(1, Ordering::Release);
    }

    fn sound(&self, ring: usize, l: &[f32], r: &[f32]) {
        for (i, (l, r)) in l.iter().zip(r).enumerate() {
            let at = HEAD + ring * RING + (self.place + i) % RING;
            self.word(at).store((0.5 * (l + r)).to_bits(), Ordering::Relaxed);
        }
    }

    /// The block before the effects; then [`Board::after`] with the same block after them.
    pub fn before(&self, l: &[f32], r: &[f32]) {
        self.sound(0, l, r);
    }

    pub fn after(&mut self, l: &[f32], r: &[f32]) {
        self.sound(1, l, r);
        self.place = (self.place + l.len().min(r.len())) % RING;
        self.word(PLACE).store(self.place as u32, Ordering::Release);
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        // SAFETY: mapped by `open` with this length.
        unsafe {
            munmap(self.words as *mut _, BYTES);
        }
    }
}

/// A board another process writes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    /// Grows while the chain plays.
    pub count: u32,
    pub values: Vec<f32>,
    /// The last [`RING`] samples (mono), oldest first.
    pub before: Vec<f32>,
    pub after: Vec<f32>,
}

pub fn read(path: &Path) -> Option<Reading> {
    let b = std::fs::read(path).ok().filter(|b| b.len() == BYTES)?;
    let words: Vec<u32> = b.chunks_exact(4).map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])).collect();
    let float = |w: &u32| Some(f32::from_bits(*w)).filter(|v| v.is_finite()).unwrap_or(0.0);
    let place = words[PLACE] as usize % RING;
    let ring = |n: usize| {
        let r = &words[HEAD + n * RING..HEAD + (n + 1) * RING];
        r[place..].iter().chain(&r[..place]).map(float).collect()
    };
    Some(Reading { count: words[0], values: words[1..PLACE].iter().map(float).collect(), before: ring(0), after: ring(1) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("favor-dsp-{name}-{}", std::process::id()))
    }

    #[test]
    fn what_is_written_is_read() {
        let p = file("meters");
        let b = Board::open(&p).unwrap();
        b.write(&[1.5, -3.0, f32::NAN]);
        let r = read(&p).unwrap();
        assert_eq!((r.count, r.values[0], r.values[1], r.values[2]), (1, 1.5, -3.0, 0.0));
        b.write(&[2.0]);
        assert_eq!(read(&p).unwrap().count, 2);
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_file(&p).unwrap();
        // The file is gone; writing goes on harmlessly.
        b.write(&[2.0]);
        assert!(read(&p).is_none());
    }

    #[test]
    fn the_sound_comes_in_order() {
        let p = file("rings");
        let mut b = Board::open(&p).unwrap();
        // More than the ring holds, in blocks that do not divide it.
        let all: Vec<f32> = (0..RING + 1500).map(|i| i as f32).collect();
        for c in all.chunks(700) {
            b.before(c, c);
            let half: Vec<f32> = c.iter().map(|x| x * 0.5).collect();
            b.after(&half, &half);
        }
        let r = read(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(r.before, &all[1500..]);
        assert_eq!(r.after[RING - 1], all[RING + 1499] * 0.5);
    }
}
