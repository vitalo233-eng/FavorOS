//! Drive speed test in the manner of CrystalDiskMark / KDiskMark.
//!
//! Four profiles, each read and write: SEQ1M Q8T1, SEQ1M Q1T1, RND4K Q32T1, RND4K Q1T1.
//! Requests bypass the page cache (`O_DIRECT`); a queue depth of N is N requests in flight,
//! one thread each. Writes go to a temporary file in the chosen folder only; a raw device is
//! tested read-only. Every profile runs `runs` times for `seconds`; the best run counts.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub block: u64,
    pub queue: u32,
    pub random: bool,
}

pub const PROFILES: [Profile; 4] = [
    Profile { block: 1 << 20, queue: 8, random: false },
    Profile { block: 1 << 20, queue: 1, random: false },
    Profile { block: 4096, queue: 32, random: true },
    Profile { block: 4096, queue: 1, random: true },
];

impl Profile {
    pub fn title(&self) -> String {
        format!(
            "{}{} Q{}T1",
            if self.random { "RND" } else { "SEQ" },
            if self.block >= 1 << 20 { format!("{}M", self.block >> 20) } else { format!("{}K", self.block >> 10) },
            self.queue
        )
    }
}

#[derive(Debug, Clone)]
pub enum Target {
    /// A folder on a mounted filesystem: a temporary file is written there.
    Folder(PathBuf),
    /// A block device, read-only.
    Device(PathBuf),
}

#[derive(Debug, Clone)]
pub struct Config {
    pub target: Target,
    pub size: u64,
    pub runs: u32,
    pub seconds: f64,
    /// Also test writing (folders only).
    pub write: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// Preparing the test file, `0..=1`.
    Preparing(f32),
    /// Live speed of profile `idx` (read or write) while it runs, and the best so far.
    Measure { idx: usize, write: bool, mbps: f64, iops: f64, best_mbps: f64, best_iops: f64 },
    /// Profile finished with its best result.
    Done { idx: usize, write: bool, mbps: f64, iops: f64 },
    Finished,
}

/// 4 KiB-aligned buffer for `O_DIRECT`.
struct AlignedBuf {
    ptr: *mut u8,
    len: usize,
    layout: std::alloc::Layout,
}

unsafe impl Send for AlignedBuf {}

impl AlignedBuf {
    fn new(len: usize) -> Self {
        let layout = std::alloc::Layout::from_size_align(len.max(4096), 4096).expect("layout");
        // SAFETY: non-zero size; freed in Drop with the same layout.
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        assert!(!ptr.is_null(), "out of memory");
        let mut b = Self { ptr, len, layout };
        // Data that does not compress, so drives that compress do not look faster.
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15 ^ len as u64;
        for chunk in b.as_mut().chunks_mut(8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let bytes = x.to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        b
    }

    fn as_ref(&self) -> &[u8] {
        // SAFETY: `ptr` is valid for `len` bytes for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    fn as_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, exclusive borrow.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with this layout.
        unsafe { std::alloc::dealloc(self.ptr, self.layout) }
    }
}

fn open(path: &Path, write: bool, direct: bool) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true);
    if write {
        o.write(true);
    }
    if direct {
        o.custom_flags(libc::O_DIRECT);
    }
    o.open(path)
}

/// Size of a block device in bytes.
fn device_size(f: &File) -> u64 {
    use std::os::fd::AsRawFd;
    let mut size: u64 = 0;
    // BLKGETSIZE64 = _IOR(0x12, 114, size_t)
    const BLKGETSIZE64: libc::c_ulong = 0x8008_1272;
    // SAFETY: valid fd and a u64 out-parameter, as the ioctl expects.
    let r = unsafe { libc::ioctl(f.as_raw_fd(), BLKGETSIZE64 as _, &mut size as *mut u64) };
    if r == 0 {
        size
    } else {
        f.metadata().map(|m| m.len()).unwrap_or(0)
    }
}

fn drop_cache(f: &File) {
    use std::os::fd::AsRawFd;
    // SAFETY: plain advice call on a valid fd.
    unsafe {
        libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
    }
}

/// Free bytes on the filesystem holding `dir`.
pub fn free_space(dir: &Path) -> u64 {
    use std::ffi::CString;
    let Ok(c) = CString::new(dir.as_os_str().as_encoded_bytes()) else { return 0 };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid C string and out-parameter.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return 0;
    }
    st.f_bavail as u64 * st.f_frsize as u64
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Runs the whole test, reporting through `report`. Stops early when `stop` is set.
pub fn run(cfg: Config, stop: Arc<AtomicBool>, report: impl Fn(Event) + Send + Sync + 'static) -> Result<(), String> {
    let report = Arc::new(report);
    let (path, size, can_write, _guard) = match &cfg.target {
        Target::Device(dev) => {
            let f = open(dev, false, true).or_else(|_| open(dev, false, false)).map_err(|e| e.to_string())?;
            let size = cfg.size.min(device_size(&f));
            (dev.clone(), size, false, None)
        }
        Target::Folder(dir) => {
            let need = cfg.size + 64 * 1024 * 1024;
            if free_space(dir) < need {
                return Err("space".into());
            }
            let path = dir.join(format!(".favor-diskmark-{}.tmp", std::process::id()));
            let guard = TempFile(path.clone());
            prepare_file(&path, cfg.size, &stop, &*report)?;
            (path, cfg.size, cfg.write, Some(guard))
        }
    };
    if size < 1 << 20 {
        return Err("small".into());
    }
    let direct = open(&path, false, true).is_ok();
    for (idx, prof) in PROFILES.iter().enumerate() {
        for write in [false, true] {
            if write && !can_write {
                continue;
            }
            if stop.load(Ordering::Relaxed) {
                report(Event::Finished);
                return Ok(());
            }
            let (mut best_mbps, mut best_iops) = (0.0f64, 0.0f64);
            for _ in 0..cfg.runs.max(1) {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let r = Arc::clone(&report);
                let (mbps, iops) = one_run(&path, size, *prof, write, direct, cfg.seconds, &stop, move |mbps, iops, bm, bi| {
                    r(Event::Measure { idx, write, mbps, iops, best_mbps: bm, best_iops: bi });
                }, best_mbps, best_iops)?;
                if mbps > best_mbps {
                    best_mbps = mbps;
                    best_iops = iops;
                }
            }
            report(Event::Done { idx, write, mbps: best_mbps, iops: best_iops });
        }
    }
    report(Event::Finished);
    Ok(())
}

/// Fills the test file once (the write test overwrites it; the read test reads real data).
fn prepare_file(path: &Path, size: u64, stop: &AtomicBool, report: &dyn Fn(Event)) -> Result<(), String> {
    // A new file of our own: never one (or a link) someone left at this name on the disk.
    let _ = std::fs::remove_file(path);
    let f = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT | libc::O_NOFOLLOW)
        .open(path)
        .or_else(|_| OpenOptions::new().create_new(true).read(true).write(true).custom_flags(libc::O_NOFOLLOW).open(path))
        .map_err(|e| e.to_string())?;
    let buf = AlignedBuf::new(4 << 20);
    let mut off = 0u64;
    while off < size {
        if stop.load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        let n = (size - off).min(buf.len as u64) as usize;
        let n = n / 4096 * 4096;
        if n == 0 {
            break;
        }
        f.write_all_at(&buf.as_ref()[..n], off).map_err(|e| e.to_string())?;
        off += n as u64;
        report(Event::Preparing(off as f32 / size as f32));
    }
    f.sync_all().map_err(|e| e.to_string())?;
    drop_cache(&f);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn one_run(
    path: &Path,
    size: u64,
    prof: Profile,
    write: bool,
    direct: bool,
    seconds: f64,
    stop: &Arc<AtomicBool>,
    live: impl Fn(f64, f64, f64, f64),
    best_mbps: f64,
    best_iops: f64,
) -> Result<(f64, f64), String> {
    let blocks = (size / prof.block).max(1);
    let bytes = Arc::new(AtomicU64::new(0));
    let ops = Arc::new(AtomicU64::new(0));
    let cursor = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let error: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    {
        let f = open(path, false, false).map_err(|e| e.to_string())?;
        drop_cache(&f);
    }
    let mut handles = Vec::new();
    for t in 0..prof.queue {
        let f = open(path, write, direct).map_err(|e| e.to_string())?;
        let (bytes, ops, cursor, done, stop, error) =
            (bytes.clone(), ops.clone(), cursor.clone(), done.clone(), stop.clone(), error.clone());
        handles.push(std::thread::spawn(move || {
            let mut buf = AlignedBuf::new(prof.block as usize);
            let mut rng: u64 = 0x2545_F491_4F6C_DD1D ^ (u64::from(t) + 1).wrapping_mul(0x9E37_79B9);
            while !done.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                let blk = if prof.random {
                    rng ^= rng << 13;
                    rng ^= rng >> 7;
                    rng ^= rng << 17;
                    rng % blocks
                } else {
                    cursor.fetch_add(1, Ordering::Relaxed) % blocks
                };
                let off = blk * prof.block;
                let r = if write {
                    f.write_all_at(buf.as_ref(), off)
                } else {
                    f.read_exact_at(buf.as_mut(), off)
                };
                if let Err(e) = r {
                    *error.lock().unwrap() = Some(e.to_string());
                    done.store(true, Ordering::Relaxed);
                    break;
                }
                bytes.fetch_add(prof.block, Ordering::Relaxed);
                ops.fetch_add(1, Ordering::Relaxed);
            }
            if write && !direct {
                let _ = f.sync_data();
            }
        }));
    }
    let start = Instant::now();
    let total = Duration::from_secs_f64(seconds.max(0.5));
    let mut last = (start, 0u64, 0u64);
    while start.elapsed() < total && !stop.load(Ordering::Relaxed) && !done.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        let now = Instant::now();
        let (b, o) = (bytes.load(Ordering::Relaxed), ops.load(Ordering::Relaxed));
        let dt = now.duration_since(last.0).as_secs_f64().max(1e-3);
        let mbps = (b - last.1) as f64 / dt / 1e6;
        let iops = (o - last.2) as f64 / dt;
        live(mbps, iops, best_mbps.max(b as f64 / start.elapsed().as_secs_f64() / 1e6), best_iops);
        last = (now, b, o);
    }
    done.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }
    let elapsed = start.elapsed().as_secs_f64().max(1e-3);
    if let Some(e) = error.lock().unwrap().take() {
        return Err(e);
    }
    let b = bytes.load(Ordering::Relaxed) as f64;
    let o = ops.load(Ordering::Relaxed) as f64;
    Ok((b / elapsed / 1e6, o / elapsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_titles() {
        let t: Vec<String> = PROFILES.iter().map(Profile::title).collect();
        assert_eq!(t, ["SEQ1M Q8T1", "SEQ1M Q1T1", "RND4K Q32T1", "RND4K Q1T1"]);
    }

    #[test]
    fn short_run_in_a_temp_folder() {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev = events.clone();
        run(
            Config { target: Target::Folder(dir.path().into()), size: 8 << 20, runs: 1, seconds: 0.3, write: true },
            Arc::new(AtomicBool::new(false)),
            move |e| ev.lock().unwrap().push(e),
        )
        .unwrap();
        let ev = events.lock().unwrap();
        let done = ev.iter().filter(|e| matches!(e, Event::Done { .. })).count();
        assert_eq!(done, 8);
        assert!(matches!(ev.last(), Some(Event::Finished)));
        // The test file is gone.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
