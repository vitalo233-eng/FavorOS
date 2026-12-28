//! FavorOS screen recording encoder: RGBA8 frames -> I420 -> H.264 (OpenH264) -> MP4.
//!
//! Encoding runs on a dedicated worker thread fed by a bounded drop-on-full [`FrameQueue`]
//! so the Wayland compositor never blocks or accumulates unbounded frame memory under load.

use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::BufWriter;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mp4::{AvcConfig, Bytes, FourCC, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType};
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod,
    RateControlMode, SpsPpsStrategy, UsageType, VuiConfig,
};
use openh264::formats::YUVSlices;
use openh264::{OpenH264API, Timestamp};

pub mod replay;
pub use replay::{ReplayClipSummary, ReplayConfig, ReplayRecorder};

/// Default bounded frame queue capacity (drops frames when full instead of stalling compositor).
pub const DEFAULT_QUEUE_CAPACITY: usize = 3;

/// Default minimum free disk space required while recording (100 MiB).
pub const DEFAULT_MIN_FREE_BYTES: u64 = 100 * 1024 * 1024;

/// Maximum width/height accepted by OpenH264 (level 5.2).
pub const MAX_LONG_SIDE: u32 = 3840;
pub const MAX_SHORT_SIDE: u32 = 2160;
pub const MIN_VIDEO_DIM: u32 = 16;

/// Configuration for a single screen recording session.
#[derive(Debug, Clone)]
pub struct RecordConfig {
    pub output_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: Option<u32>,
    pub queue_capacity: usize,
    pub min_free_bytes: u64,
}

impl RecordConfig {
    pub fn new(output_path: PathBuf, width: u32, height: u32, fps: u32) -> Self {
        Self {
            output_path,
            width,
            height,
            fps: fps.clamp(1, 60),
            bitrate_bps: None,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            min_free_bytes: DEFAULT_MIN_FREE_BYTES,
        }
    }
}

/// Reason a recording session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    UserRequested,
    LowDiskSpace,
    Error(String),
}

/// Final summary returned when a recording stops.
#[derive(Debug, Clone)]
pub struct RecordingSummary {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub frames_written: u64,
    pub frames_dropped: u64,
    pub duration: Duration,
    pub reason: StopReason,
}

/// One RGBA8 frame queued for background H.264 encoding.
#[derive(Debug)]
pub struct QueuedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub timestamp: Duration,
}

#[derive(Debug)]
struct QueueInner {
    items: VecDeque<QueuedFrame>,
    closed: bool,
    dropped: u64,
}

/// Bounded FIFO frame queue that drops new frames when full rather than blocking producers.
#[derive(Debug)]
pub struct FrameQueue {
    capacity: usize,
    inner: Mutex<QueueInner>,
    ready: Condvar,
}

impl FrameQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(QueueInner {
                items: VecDeque::with_capacity(capacity.max(1)),
                closed: false,
                dropped: 0,
            }),
            ready: Condvar::new(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Enqueue `frame` without blocking. Returns `false` and increments the drop counter if full
    /// or already closed.
    pub fn try_push(&self, frame: QueuedFrame) -> bool {
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        if guard.closed {
            return false;
        }
        if guard.items.len() >= self.capacity {
            guard.dropped = guard.dropped.saturating_add(1);
            return false;
        }
        guard.items.push_back(frame);
        self.ready.notify_one();
        true
    }

    /// Pop the next frame, blocking until a frame arrives or the queue is closed and drained.
    pub fn pop_blocking(&self) -> Option<QueuedFrame> {
        let mut guard = self.inner.lock().ok()?;
        loop {
            if let Some(frame) = guard.items.pop_front() {
                return Some(frame);
            }
            if guard.closed {
                return None;
            }
            guard = self.ready.wait(guard).ok()?;
        }
    }

    /// Close the queue so waiting consumers drain remaining frames and exit.
    pub fn close(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.closed = true;
            self.ready.notify_all();
        }
    }

    /// Total number of frames dropped due to backpressure.
    pub fn dropped_count(&self) -> u64 {
        self.inner.lock().map(|g| g.dropped).unwrap_or(0)
    }

    /// Current number of queued frames waiting for encoding.
    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.items.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Aligns arbitrary logical/physical dimensions to even values within OpenH264's limits.
pub fn align_even_dimensions(width: u32, height: u32) -> (u32, u32) {
    let mut w = (width & !1).max(MIN_VIDEO_DIM);
    let mut h = (height & !1).max(MIN_VIDEO_DIM);
    if w >= h {
        w = w.min(MAX_LONG_SIDE) & !1;
        h = h.min(MAX_SHORT_SIDE) & !1;
    } else {
        w = w.min(MAX_SHORT_SIDE) & !1;
        h = h.min(MAX_LONG_SIDE) & !1;
    }
    (w.max(MIN_VIDEO_DIM), h.max(MIN_VIDEO_DIM))
}

/// Converts tightly packed RGBA8 (`[R, G, B, A]`) into planar I420 (YUV 4:2:0, BT.709 limited range).
///
/// `dst_w` and `dst_h` must be even and non-zero. If `src_w`/`src_h` differ from `dst_w`/`dst_h`,
/// rows/columns are clamped or cropped cleanly without out-of-bounds access.
#[allow(clippy::too_many_arguments)]
pub fn rgba_to_i420(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    y_plane: &mut [u8],
    u_plane: &mut [u8],
    v_plane: &mut [u8],
) {
    let dw = (dst_w & !1) as usize;
    let dh = (dst_h & !1) as usize;
    if dw == 0 || dh == 0 || src_w == 0 || src_h == 0 {
        return;
    }
    let sw = src_w as usize;
    let sh = src_h as usize;
    let expected_src = sw.saturating_mul(sh).saturating_mul(4);
    let uv_w = dw / 2;
    let uv_h = dh / 2;
    if rgba.len() < expected_src
        || y_plane.len() < dw * dh
        || u_plane.len() < uv_w * uv_h
        || v_plane.len() < uv_w * uv_h
    {
        return;
    }

    // Fast path when source and destination dimensions match (common case).
    if sw == dw && sh == dh {
        let row_bytes = sw * 4;
        for by in 0..uv_h {
            let y0_idx = by * 2;
            let y1_idx = y0_idx + 1;
            let src_row0 = &rgba[y0_idx * row_bytes..(y0_idx + 1) * row_bytes];
            let src_row1 = &rgba[y1_idx * row_bytes..(y1_idx + 1) * row_bytes];
            let (dst_y0, dst_y1) = y_plane[y0_idx * dw..(y1_idx + 1) * dw].split_at_mut(dw);
            let uv_row_off = by * uv_w;

            for bx in 0..uv_w {
                let x0 = bx * 2;
                let x1 = x0 + 1;
                let o0 = x0 * 4;
                let o1 = x1 * 4;

                let r00 = i32::from(src_row0[o0]);
                let g00 = i32::from(src_row0[o0 + 1]);
                let b00 = i32::from(src_row0[o0 + 2]);

                let r01 = i32::from(src_row0[o1]);
                let g01 = i32::from(src_row0[o1 + 1]);
                let b01 = i32::from(src_row0[o1 + 2]);

                let r10 = i32::from(src_row1[o0]);
                let g10 = i32::from(src_row1[o0 + 1]);
                let b10 = i32::from(src_row1[o0 + 2]);

                let r11 = i32::from(src_row1[o1]);
                let g11 = i32::from(src_row1[o1 + 1]);
                let b11 = i32::from(src_row1[o1 + 2]);

                dst_y0[x0] = rgb_to_y_bt709(r00, g00, b00);
                dst_y0[x1] = rgb_to_y_bt709(r01, g01, b01);
                dst_y1[x0] = rgb_to_y_bt709(r10, g10, b10);
                dst_y1[x1] = rgb_to_y_bt709(r11, g11, b11);

                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

                u_plane[uv_row_off + bx] = rgb_to_u_bt709(r_avg, g_avg, b_avg);
                v_plane[uv_row_off + bx] = rgb_to_v_bt709(r_avg, g_avg, b_avg);
            }
        }
        return;
    }

    // General path supporting odd-dimension crop or edge-clamped pad.
    let sample = |x: usize, y: usize| -> (i32, i32, i32) {
        let sx = x.min(sw - 1);
        let sy = y.min(sh - 1);
        let off = (sy * sw + sx) * 4;
        (
            i32::from(rgba[off]),
            i32::from(rgba[off + 1]),
            i32::from(rgba[off + 2]),
        )
    };

    for by in 0..uv_h {
        let y0 = by * 2;
        let y1 = y0 + 1;
        let uv_off = by * uv_w;
        for bx in 0..uv_w {
            let x0 = bx * 2;
            let x1 = x0 + 1;
            let (r00, g00, b00) = sample(x0, y0);
            let (r01, g01, b01) = sample(x1, y0);
            let (r10, g10, b10) = sample(x0, y1);
            let (r11, g11, b11) = sample(x1, y1);

            y_plane[y0 * dw + x0] = rgb_to_y_bt709(r00, g00, b00);
            y_plane[y0 * dw + x1] = rgb_to_y_bt709(r01, g01, b01);
            y_plane[y1 * dw + x0] = rgb_to_y_bt709(r10, g10, b10);
            y_plane[y1 * dw + x1] = rgb_to_y_bt709(r11, g11, b11);

            let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
            let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
            let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;
            u_plane[uv_off + bx] = rgb_to_u_bt709(r_avg, g_avg, b_avg);
            v_plane[uv_off + bx] = rgb_to_v_bt709(r_avg, g_avg, b_avg);
        }
    }
}

#[inline]
fn rgb_to_y_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

#[inline]
fn rgb_to_u_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

#[inline]
fn rgb_to_v_bt709(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

/// Strips a leading Annex-B start code (`00 00 01` or `00 00 00 01`) from a NAL unit slice.
fn strip_annex_b_start_code(nal: &[u8]) -> &[u8] {
    if nal.len() >= 4 && nal[0] == 0 && nal[1] == 0 && nal[2] == 0 && nal[3] == 1 {
        &nal[4..]
    } else if nal.len() >= 3 && nal[0] == 0 && nal[1] == 0 && nal[2] == 1 {
        &nal[3..]
    } else {
        nal
    }
}

/// Queries available free bytes on the filesystem containing `path` (or its nearest existing parent).
pub fn available_disk_bytes(path: &Path) -> Option<u64> {
    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    let c_path = CString::new(probe.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe {
        // SAFETY: `statvfs` is a plain C struct safe to zero-initialize before `libc::statvfs`.
        std::mem::zeroed()
    };
    // SAFETY: `c_path` is a valid NUL-terminated path and `stat` is a valid mutable pointer.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

/// Resolves the localized recordings directory (`~/Видео/Записи экрана`, `~/Videos/Screencasts`,
/// `~/Відео/Записи екрана`) using `xdg-user-dirs` (`user-dirs.dirs`) and UI language.
pub fn resolve_recordings_dir(home: &Path, user_dirs_content: Option<&str>, lang: &str) -> PathBuf {
    let videos_dir = user_dirs_content.and_then(|raw| parse_xdg_videos_dir(home, raw));
    match videos_dir {
        Some(vid_dir) => {
            let folder_name = vid_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let sub = if folder_name == "Видео" || lang.starts_with("ru") {
                "Записи экрана"
            } else if folder_name == "Відео" || lang.starts_with("uk") {
                "Записи екрана"
            } else {
                "Screencasts"
            };
            vid_dir.join(sub)
        }
        None => {
            if lang.starts_with("ru") {
                home.join("Видео").join("Записи экрана")
            } else if lang.starts_with("uk") {
                home.join("Відео").join("Записи екрана")
            } else {
                home.join("Videos").join("Screencasts")
            }
        }
    }
}

fn parse_xdg_videos_dir(home: &Path, content: &str) -> Option<PathBuf> {
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "XDG_VIDEOS_DIR" {
            continue;
        }
        let val = val.trim().trim_matches('"').trim_matches('\'');
        if val.is_empty() {
            continue;
        }
        if let Some(rest) = val.strip_prefix("$HOME/") {
            return Some(home.join(rest));
        }
        if val == "$HOME" {
            return Some(home.to_path_buf());
        }
        if val.starts_with('/') {
            return Some(PathBuf::from(val));
        }
    }
    None
}

/// Formats a GNOME-style localized recording filename (e.g. `Запись экрана от 2026-12-07 20-15-03.mp4`).
pub fn format_recording_filename(
    lang: &str,
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    min: u32,
    sec: u32,
) -> String {
    let prefix = if lang.starts_with("ru") {
        "Запись экрана от"
    } else if lang.starts_with("uk") {
        "Запис екрана з"
    } else {
        "Screencast from"
    };
    format!("{prefix} {year:04}-{month:02}-{day:02} {hour:02}-{min:02}-{sec:02}.mp4")
}

/// Builds a unique timestamped MP4 path inside the user's localized recordings directory.
pub fn default_recording_path(lang: &str) -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let user_dirs = fs::read_to_string(config_dir.join("user-dirs.dirs")).ok();
    let dir = resolve_recordings_dir(&home, user_dirs.as_deref(), lang);

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (year, month, day, hour, min, sec) = local_datetime_from_unix(secs);
    let name = format_recording_filename(lang, year, month, day, hour, min, sec);
    let candidate = dir.join(&name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = name.strip_suffix(".mp4").unwrap_or(&name);
    for idx in 1..1000 {
        let alt = dir.join(format!("{stem}-{idx}.mp4"));
        if !alt.exists() {
            return alt;
        }
    }
    candidate
}

/// Converts a Unix timestamp (seconds) into local wall-clock `(year, month, day, hour, min, sec)`.
pub fn local_datetime_from_unix(secs: u64) -> (i32, u32, u32, u32, u32, u32) {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe {
        // SAFETY: `libc::tm` is a POD C struct safe to zero-initialize.
        std::mem::zeroed()
    };
    // SAFETY: `localtime_r` is thread-safe and writes into our stack-allocated `tm`.
    let ptr = unsafe { libc::localtime_r(&t, &mut tm) };
    if !ptr.is_null() {
        return (
            tm.tm_year + 1900,
            (tm.tm_mon + 1).max(1) as u32,
            tm.tm_mday.max(1) as u32,
            tm.tm_hour.max(0) as u32,
            tm.tm_min.max(0) as u32,
            tm.tm_sec.clamp(0, 59) as u32,
        );
    }
    // Fallback to UTC arithmetic if `localtime_r` fails.
    let sec = (secs % 60) as u32;
    let min = ((secs / 60) % 60) as u32;
    let hour = ((secs / 3600) % 24) as u32;
    let z = (secs / 86400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m as u32, d as u32, hour, min, sec)
}

struct SharedState {
    running: AtomicBool,
    frames_written: AtomicU64,
    stop_reason: Mutex<Option<StopReason>>,
}

/// Active background screen recording session writing H.264/MP4.
pub struct ScreenRecorder {
    path: PathBuf,
    width: u32,
    height: u32,
    fps: u32,
    queue: Arc<FrameQueue>,
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<RecordingSummary>>,
}

impl std::fmt::Debug for ScreenRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenRecorder")
            .field("path", &self.path)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("fps", &self.fps)
            .field("running", &self.is_running())
            .field("frames_written", &self.frames_written())
            .field("frames_dropped", &self.frames_dropped())
            .finish()
    }
}

impl ScreenRecorder {
    /// Starts a new screen recording session on a background encoder thread.
    pub fn start(config: RecordConfig) -> Result<Self, String> {
        let (width, height) = align_even_dimensions(config.width, config.height);
        let fps = config.fps.clamp(1, 60);

        if let Some(parent) = config.output_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    format!("failed to create recording directory {}: {e}", parent.display())
                })?;
            }
        }
        if config.min_free_bytes > 0 {
            if let Some(avail) = available_disk_bytes(&config.output_path) {
                if avail < config.min_free_bytes {
                    return Err("insufficient disk space for screen recording".to_string());
                }
            }
        }

        let file = File::create(&config.output_path).map_err(|e| {
            format!(
                "failed to create recording file {}: {e}",
                config.output_path.display()
            )
        })?;

        let bitrate = config.bitrate_bps.unwrap_or_else(|| {
            let pixels_per_sec = u64::from(width) * u64::from(height) * u64::from(fps);
            ((pixels_per_sec / 12) as u32).clamp(1_500_000, 12_000_000)
        });

        let enc_cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .sps_pps_strategy(SpsPpsStrategy::ConstantId)
            .complexity(Complexity::Low)
            .adaptive_quantization(false)
            .background_detection(false)
            .debug(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps.saturating_mul(2)))
            .num_threads(1)
            .skip_frames(false)
            .vui(VuiConfig::bt709());

        let encoder = Encoder::with_api_config(OpenH264API::from_source(), enc_cfg)
            .map_err(|e| format!("failed to initialize OpenH264 encoder: {e}"))?;

        let mp4_config = Mp4Config {
            major_brand: FourCC::from(*b"isom"),
            minor_version: 512,
            compatible_brands: vec![
                FourCC::from(*b"isom"),
                FourCC::from(*b"iso2"),
                FourCC::from(*b"avc1"),
                FourCC::from(*b"mp41"),
            ],
            timescale: 1000,
        };
        let writer = Mp4Writer::write_start(BufWriter::new(file), &mp4_config)
            .map_err(|e| format!("failed to initialize MP4 writer: {e}"))?;

        let queue = Arc::new(FrameQueue::new(config.queue_capacity));
        let shared = Arc::new(SharedState {
            running: AtomicBool::new(true),
            frames_written: AtomicU64::new(0),
            stop_reason: Mutex::new(None),
        });

        let worker_queue = queue.clone();
        let worker_shared = shared.clone();
        let worker_path = config.output_path.clone();
        let min_free = config.min_free_bytes;

        let worker = thread::Builder::new()
            .name("favor-record-enc".into())
            .spawn(move || {
                run_encoder_loop(
                    worker_path,
                    width,
                    height,
                    fps,
                    min_free,
                    encoder,
                    writer,
                    worker_queue,
                    worker_shared,
                )
            })
            .map_err(|e| format!("failed to spawn recording worker thread: {e}"))?;

        Ok(Self {
            path: config.output_path,
            width,
            height,
            fps,
            queue,
            shared,
            worker: Some(worker),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::Acquire)
    }

    pub fn stop_reason(&self) -> Option<StopReason> {
        self.shared
            .stop_reason
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn frames_written(&self) -> u64 {
        self.shared.frames_written.load(Ordering::Relaxed)
    }

    pub fn frames_dropped(&self) -> u64 {
        self.queue.dropped_count()
    }

    /// Submits a captured RGBA8 frame for background encoding without blocking.
    /// Returns `false` if the queue is full (frame dropped) or the recorder has stopped.
    pub fn push_rgba_frame(
        &self,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        timestamp: Duration,
    ) -> bool {
        if !self.is_running() {
            return false;
        }
        self.queue.try_push(QueuedFrame {
            width,
            height,
            rgba,
            timestamp,
        })
    }

    /// Stops recording, flushes queued frames, writes the MP4 `moov` index, and returns a summary.
    pub fn stop(mut self) -> Result<RecordingSummary, String> {
        self.queue.close();
        if let Some(handle) = self.worker.take() {
            handle
                .join()
                .map_err(|_| "recording worker thread panicked".to_string())
        } else {
            Ok(RecordingSummary {
                path: self.path.clone(),
                width: self.width,
                height: self.height,
                frames_written: self.frames_written(),
                frames_dropped: self.frames_dropped(),
                duration: Duration::ZERO,
                reason: StopReason::UserRequested,
            })
        }
    }
}

impl Drop for ScreenRecorder {
    fn drop(&mut self) {
        self.queue.close();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

struct PendingEncodedFrame {
    avcc_bytes: Vec<u8>,
    is_sync: bool,
    pts_ms: u64,
}

#[allow(clippy::too_many_arguments)]
fn run_encoder_loop(
    path: PathBuf,
    width: u32,
    height: u32,
    fps: u32,
    min_free_bytes: u64,
    mut encoder: Encoder,
    mut writer: Mp4Writer<BufWriter<File>>,
    queue: Arc<FrameQueue>,
    shared: Arc<SharedState>,
) -> RecordingSummary {
    let y_len = (width as usize) * (height as usize);
    let uv_len = y_len / 4;
    let mut y_buf = vec![16u8; y_len];
    let mut u_buf = vec![128u8; uv_len];
    let mut v_buf = vec![128u8; uv_len];

    let default_dur_ms = (1000 / u64::from(fps.max(1))).max(1) as u32;
    let mut first_ts: Option<Duration> = None;
    let mut track_added = false;
    let mut sps_bytes: Option<Vec<u8>> = None;
    let mut pps_bytes: Option<Vec<u8>> = None;
    let mut pending_sample: Option<PendingEncodedFrame> = None;
    let mut last_written_pts_ms: u64 = 0;
    let mut frames_written: u64 = 0;
    let mut stop_reason = StopReason::UserRequested;

    let mut disk_check_counter: u64 = 0;

    while let Some(frame) = queue.pop_blocking() {
        // Periodic disk space check (~once per second at 30 fps) to stop cleanly before ENOSPC.
        disk_check_counter = disk_check_counter.wrapping_add(1);
        if min_free_bytes > 0 && disk_check_counter.is_multiple_of(u64::from(fps.max(1))) {
            if let Some(avail) = available_disk_bytes(&path) {
                if avail < min_free_bytes {
                    stop_reason = StopReason::LowDiskSpace;
                    break;
                }
            }
        }

        let rel_ms = match first_ts {
            Some(t0) => frame.timestamp.saturating_sub(t0).as_millis() as u64,
            None => {
                first_ts = Some(frame.timestamp);
                0
            }
        };

        rgba_to_i420(
            &frame.rgba,
            frame.width,
            frame.height,
            width,
            height,
            &mut y_buf,
            &mut u_buf,
            &mut v_buf,
        );

        let yuv = YUVSlices::new(
            (&y_buf, &u_buf, &v_buf),
            (width as usize, height as usize),
            (width as usize, (width / 2) as usize, (width / 2) as usize),
        );

        let bitstream = match encoder.encode_at(&yuv, Timestamp::from_millis(rel_ms)) {
            Ok(bs) => bs,
            Err(err) => {
                stop_reason = StopReason::Error(format!("H.264 encode failed: {err}"));
                break;
            }
        };

        if matches!(bitstream.frame_type(), FrameType::Skip | FrameType::Invalid) {
            continue;
        }

        let mut is_sync = matches!(bitstream.frame_type(), FrameType::IDR);
        let mut avcc = Vec::new();
        for l_idx in 0..bitstream.num_layers() {
            let Some(layer) = bitstream.layer(l_idx) else {
                continue;
            };
            for n_idx in 0..layer.nal_count() {
                let Some(raw_nal) = layer.nal_unit(n_idx) else {
                    continue;
                };
                let nal = strip_annex_b_start_code(raw_nal);
                if nal.is_empty() {
                    continue;
                }
                let nal_type = nal[0] & 0x1F;
                match nal_type {
                    7 => {
                        if sps_bytes.is_none() && nal.len() >= 4 {
                            sps_bytes = Some(nal.to_vec());
                        }
                    }
                    8 => {
                        if pps_bytes.is_none() {
                            pps_bytes = Some(nal.to_vec());
                        }
                    }
                    _ => {
                        if nal_type == 5 {
                            is_sync = true;
                        }
                        if let Ok(len_u32) = u32::try_from(nal.len()) {
                            avcc.extend_from_slice(&len_u32.to_be_bytes());
                            avcc.extend_from_slice(nal);
                        }
                    }
                }
            }
        }

        if avcc.is_empty() {
            continue;
        }

        if !track_added {
            let (Some(sps), Some(pps)) = (sps_bytes.as_ref(), pps_bytes.as_ref()) else {
                continue;
            };
            let track_cfg = TrackConfig {
                track_type: TrackType::Video,
                timescale: 1000,
                language: String::from("und"),
                media_conf: MediaConfig::AvcConfig(AvcConfig {
                    width: width as u16,
                    height: height as u16,
                    seq_param_set: sps.clone(),
                    pic_param_set: pps.clone(),
                }),
            };
            if let Err(err) = writer.add_track(&track_cfg) {
                stop_reason = StopReason::Error(format!("failed to add MP4 video track: {err}"));
                break;
            }
            track_added = true;
        }

        let current_pts = if frames_written == 0 && pending_sample.is_none() {
            0
        } else {
            let prev_pts = pending_sample
                .as_ref()
                .map(|p| p.pts_ms)
                .unwrap_or(last_written_pts_ms);
            rel_ms.max(prev_pts.saturating_add(1))
        };

        if let Some(prev) = pending_sample.take() {
            let dur = current_pts
                .saturating_sub(prev.pts_ms)
                .clamp(1, 5_000) as u32;
            let sample = Mp4Sample {
                start_time: prev.pts_ms,
                duration: dur,
                rendering_offset: 0,
                is_sync: prev.is_sync,
                bytes: Bytes::from(prev.avcc_bytes),
            };
            if let Err(err) = writer.write_sample(1, &sample) {
                stop_reason = classify_write_error(&err);
                break;
            }
            last_written_pts_ms = prev.pts_ms.saturating_add(u64::from(dur));
            frames_written = frames_written.saturating_add(1);
            shared.frames_written.store(frames_written, Ordering::Relaxed);
        }

        pending_sample = Some(PendingEncodedFrame {
            avcc_bytes: avcc,
            is_sync,
            pts_ms: current_pts,
        });
    }

    // Flush the final pending frame with a nominal frame duration.
    if track_added {
        if let Some(last) = pending_sample.take() {
            let sample = Mp4Sample {
                start_time: last.pts_ms,
                duration: default_dur_ms,
                rendering_offset: 0,
                is_sync: last.is_sync,
                bytes: Bytes::from(last.avcc_bytes),
            };
            if let Err(err) = writer.write_sample(1, &sample) {
                if matches!(stop_reason, StopReason::UserRequested) {
                    stop_reason = classify_write_error(&err);
                }
            } else {
                last_written_pts_ms = last.pts_ms.saturating_add(u64::from(default_dur_ms));
                frames_written = frames_written.saturating_add(1);
                shared.frames_written.store(frames_written, Ordering::Relaxed);
            }
        }
    }

    if let Err(err) = writer.write_end() {
        if matches!(stop_reason, StopReason::UserRequested) {
            stop_reason = classify_write_error(&err);
        }
    }

    if let Ok(mut reason_slot) = shared.stop_reason.lock() {
        *reason_slot = Some(stop_reason.clone());
    }
    shared.running.store(false, Ordering::Release);
    queue.close();

    RecordingSummary {
        path,
        width,
        height,
        frames_written,
        frames_dropped: queue.dropped_count(),
        duration: Duration::from_millis(last_written_pts_ms),
        reason: stop_reason,
    }
}

/// Metadata inspected from a finalized MP4 recording file (avc1 track, dimensions, samples, duration).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mp4Info {
    pub codec_box: String,
    pub width: u16,
    pub height: u16,
    pub sample_count: u32,
    pub duration: Duration,
    pub first_sample_is_sync: bool,
}

/// Reads an MP4 file header and first sample to verify player/ffprobe-compatible H.264 structure.
pub fn inspect_mp4_file(path: &Path) -> Result<Mp4Info, String> {
    let file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let size = file
        .metadata()
        .map_err(|e| format!("failed to stat {}: {e}", path.display()))?
        .len();
    let mut reader = mp4::Mp4Reader::read_header(std::io::BufReader::new(file), size)
        .map_err(|e| format!("failed to read MP4 header: {e}"))?;
    let track = reader
        .tracks()
        .get(&1)
        .ok_or_else(|| "missing video track 1".to_string())?;
    let codec_box = track
        .box_type()
        .map_err(|e| format!("failed to query box type: {e}"))?
        .to_string();
    let width = track.width();
    let height = track.height();
    let sample_count = track.sample_count();
    let duration = reader.duration();
    let first_sample_is_sync = if sample_count > 0 {
        reader
            .read_sample(1, 1)
            .map_err(|e| format!("failed to read sample 1: {e}"))?
            .is_some_and(|s| s.is_sync && !s.bytes.is_empty())
    } else {
        false
    };
    Ok(Mp4Info {
        codec_box,
        width,
        height,
        sample_count,
        duration,
        first_sample_is_sync,
    })
}

fn classify_write_error(err: &mp4::Error) -> StopReason {
    if let mp4::Error::IoError(io_err) = err {
        if io_err.raw_os_error() == Some(libc::ENOSPC) {
            return StopReason::LowDiskSpace;
        }
    }
    StopReason::Error(format!("MP4 write failed: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp4::{MediaType, Mp4Reader};
    use std::io::BufReader;

    #[test]
    fn rgba_to_i420_converts_primaries_and_neutral_grays() {
        // 4x2 image: [black, white, red, blue] on both rows for clean 2x2 chroma blocks.
        let mut rgba = vec![0u8; 4 * 2 * 4];
        let set_px = |buf: &mut [u8], x: usize, y: usize, c: [u8; 4]| {
            let off = (y * 4 + x) * 4;
            buf[off..off + 4].copy_from_slice(&c);
        };
        for y in 0..2 {
            set_px(&mut rgba, 0, y, [0, 0, 0, 255]);
            set_px(&mut rgba, 1, y, [0, 0, 0, 255]);
            set_px(&mut rgba, 2, y, [255, 255, 255, 255]);
            set_px(&mut rgba, 3, y, [255, 255, 255, 255]);
        }
        let mut y_plane = vec![0u8; 8];
        let mut u_plane = vec![0u8; 2];
        let mut v_plane = vec![0u8; 2];
        rgba_to_i420(&rgba, 4, 2, 4, 2, &mut y_plane, &mut u_plane, &mut v_plane);

        // Black block -> Y=16, U=128, V=128; White block -> Y=235, U=128, V=128.
        assert_eq!(y_plane[0], 16);
        assert_eq!(y_plane[1], 16);
        assert_eq!(y_plane[2], 235);
        assert_eq!(y_plane[3], 235);
        assert_eq!(u_plane, [128, 128]);
        assert_eq!(v_plane, [128, 128]);

        // Pure red 2x2 -> high V, low U.
        let red = [255u8, 0, 0, 255].repeat(4);
        let mut ry = vec![0u8; 4];
        let mut ru = vec![0u8; 1];
        let mut rv = vec![0u8; 1];
        rgba_to_i420(&red, 2, 2, 2, 2, &mut ry, &mut ru, &mut rv);
        assert!((ry[0] as i32 - 63).abs() <= 2);
        assert!(ru[0] < 110);
        assert!(rv[0] > 230);

        // Pure blue 2x2 -> high U, low V.
        let blue = [0u8, 0, 255, 255].repeat(4);
        rgba_to_i420(&blue, 2, 2, 2, 2, &mut ry, &mut ru, &mut rv);
        assert!((ry[0] as i32 - 32).abs() <= 2);
        assert!(ru[0] > 230);
        assert!(rv[0] < 125);
    }

    #[test]
    fn frame_queue_drops_new_frames_when_full_without_blocking() {
        let q = FrameQueue::new(2);
        let mk = |n: u64| QueuedFrame {
            width: 16,
            height: 16,
            rgba: vec![n as u8; 16 * 16 * 4],
            timestamp: Duration::from_millis(n * 33),
        };
        assert!(q.try_push(mk(1)));
        assert!(q.try_push(mk(2)));
        assert!(!q.try_push(mk(3)));
        assert!(!q.try_push(mk(4)));
        assert_eq!(q.len(), 2);
        assert_eq!(q.dropped_count(), 2);

        q.close();
        let f1 = q.pop_blocking().expect("first frame");
        let f2 = q.pop_blocking().expect("second frame");
        assert_eq!(f1.rgba[0], 1);
        assert_eq!(f2.rgba[0], 2);
        assert!(q.pop_blocking().is_none());
        assert!(!q.try_push(mk(5)));
    }

    #[test]
    fn encode_30_synthetic_frames_to_mp4_and_read_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out_path = dir.path().join("synthetic.mp4");
        let width = 320u32;
        let height = 240u32;
        let fps = 30u32;

        let mut cfg = RecordConfig::new(out_path.clone(), width, height, fps);
        cfg.queue_capacity = 32; // ensure none of the 30 test frames are dropped
        cfg.min_free_bytes = 0;

        let recorder = ScreenRecorder::start(cfg).expect("start recorder");
        for i in 0..30u32 {
            let mut rgba = vec![0u8; (width * height * 4) as usize];
            let bar_x = (i * 10) % width;
            for y in 0..height {
                for x in 0..width {
                    let off = ((y * width + x) * 4) as usize;
                    if x >= bar_x && x < (bar_x + 32).min(width) {
                        rgba[off] = 56;
                        rgba[off + 1] = 189;
                        rgba[off + 2] = 248;
                        rgba[off + 3] = 255;
                    } else {
                        rgba[off] = ((x + i * 3) % 256) as u8;
                        rgba[off + 1] = ((y + i * 2) % 256) as u8;
                        rgba[off + 2] = 40;
                        rgba[off + 3] = 255;
                    }
                }
            }
            let ts = Duration::from_millis((u64::from(i) * 1000) / u64::from(fps));
            assert!(recorder.push_rgba_frame(width, height, rgba, ts));
        }

        let summary = recorder.stop().expect("stop recorder");
        assert_eq!(summary.reason, StopReason::UserRequested);
        assert_eq!(summary.frames_written, 30);
        assert_eq!(summary.frames_dropped, 0);
        assert_eq!(summary.width, width);
        assert_eq!(summary.height, height);

        // Read back the MP4 and verify ffprobe-compatible structure (avc1 track, duration, 30 samples).
        let file = File::open(&out_path).expect("open mp4");
        let size = file.metadata().expect("metadata").len();
        assert!(size > 1024, "mp4 too small: {size}");
        let mut reader = Mp4Reader::read_header(BufReader::new(file), size).expect("read mp4");
        assert_eq!(reader.tracks().len(), 1);
        let track = reader.tracks().get(&1).expect("track 1");
        assert_eq!(track.track_type().expect("track_type"), TrackType::Video);
        assert_eq!(track.media_type().expect("media_type"), MediaType::H264);
        assert_eq!(track.box_type().expect("box_type").to_string(), "avc1");
        assert_eq!(track.width(), width as u16);
        assert_eq!(track.height(), height as u16);
        assert_eq!(track.sample_count(), 30);
        assert!(!track.sequence_parameter_set().expect("sps").is_empty());
        assert!(!track.picture_parameter_set().expect("pps").is_empty());
        let dur = reader.duration();
        assert!(
            dur >= Duration::from_millis(900) && dur <= Duration::from_millis(1150),
            "unexpected duration: {dur:?}"
        );

        let first = reader
            .read_sample(1, 1)
            .expect("read sample 1")
            .expect("sample 1 exists");
        assert!(first.is_sync, "first sample must be IDR keyframe");
        assert!(!first.bytes.is_empty());
    }

    #[test]
    fn localized_recording_paths_and_names() {
        let home = Path::new("/home/alex");
        let ru_dirs = "XDG_VIDEOS_DIR=\"$HOME/Видео\"\n";
        let uk_dirs = "XDG_VIDEOS_DIR=\"$HOME/Відео\"\n";
        let en_dirs = "XDG_VIDEOS_DIR=\"$HOME/Videos\"\n";

        assert_eq!(
            resolve_recordings_dir(home, Some(ru_dirs), "ru"),
            PathBuf::from("/home/alex/Видео/Записи экрана")
        );
        assert_eq!(
            resolve_recordings_dir(home, Some(uk_dirs), "uk"),
            PathBuf::from("/home/alex/Відео/Записи екрана")
        );
        assert_eq!(
            resolve_recordings_dir(home, Some(en_dirs), "en"),
            PathBuf::from("/home/alex/Videos/Screencasts")
        );
        assert_eq!(
            resolve_recordings_dir(home, None, "ru"),
            PathBuf::from("/home/alex/Видео/Записи экрана")
        );

        assert_eq!(
            format_recording_filename("ru", 2026, 12, 7, 20, 15, 3),
            "Запись экрана от 2026-12-07 20-15-03.mp4"
        );
        assert_eq!(
            format_recording_filename("en", 2026, 12, 7, 20, 15, 3),
            "Screencast from 2026-12-07 20-15-03.mp4"
        );
        assert_eq!(
            format_recording_filename("uk", 2026, 12, 7, 20, 15, 3),
            "Запис екрана з 2026-12-07 20-15-03.mp4"
        );
    }
}
