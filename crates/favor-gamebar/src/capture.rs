//! Screenshots and Instant Replay for Favor Game Bar.
//!
//! Frames come from `wlr-screencopy` (see `wl.rs`); this module only stores them: PNG files for
//! screenshots, and an H.264 ring buffer in RAM for Instant Replay (video only, no sound).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use favor_config::Gaming;
use favor_record::{ReplayClipSummary, ReplayConfig, ReplayRecorder};

/// Directory where game screenshots and replay clips are stored.
pub fn resolve_capture_dir(cfg: &Gaming) -> PathBuf {
    if !cfg.capture_dir.trim().is_empty() {
        return PathBuf::from(cfg.capture_dir.trim());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join("Videos/FavorOS Captures")
}

/// A file name that does not exist yet: `<prefix>-<local time>[-N].<ext>`.
pub fn unique_path(dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    let stamp = local_stamp();
    let mut path = dir.join(format!("{prefix}-{stamp}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{prefix}-{stamp}-{n}.{ext}"));
        n += 1;
    }
    path
}

/// `YYYY-MM-DD_HH-MM-SS` in local time.
fn local_stamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as libc::time_t;
    // SAFETY: localtime_r writes only into the provided struct.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Writes an RGBA8 frame as PNG (call it on a worker thread: encoding takes a moment).
pub fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("png.part");
    let file = fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let result = enc
        .write_header()
        .and_then(|mut w| w.write_image_data(rgba))
        .map_err(|e| e.to_string());
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Size the replay is encoded at: the output scaled so the short side is at most 720 px
/// (software H.264 at native resolution would cost a game too much CPU), even dimensions.
pub fn replay_size(width: u32, height: u32) -> (u32, u32) {
    let short = width.min(height).max(1);
    let (w, h) = if short > 720 {
        (
            (u64::from(width) * 720 / u64::from(short)) as u32,
            (u64::from(height) * 720 / u64::from(short)) as u32,
        )
    } else {
        (width, height)
    };
    (w.max(16) & !1, h.max(16) & !1)
}

/// Nearest-neighbour scale of a packed RGBA8 frame.
pub fn scale_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if (sw, sh) == (dw, dh) {
        return src.to_vec();
    }
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    let xs: Vec<usize> = (0..dw)
        .map(|x| ((u64::from(x) * u64::from(sw) + u64::from(sw) / 2) / u64::from(dw)).min(u64::from(sw - 1)) as usize)
        .collect();
    for y in 0..dh {
        let sy = ((u64::from(y) * u64::from(sh) + u64::from(sh) / 2) / u64::from(dh)).min(u64::from(sh - 1)) as usize;
        let row = &src[sy * sw as usize * 4..(sy + 1) * sw as usize * 4];
        let dst = &mut out[(y * dw * 4) as usize..((y + 1) * dw * 4) as usize];
        for (d, &sx) in dst.chunks_exact_mut(4).zip(xs.iter()) {
            d.copy_from_slice(&row[sx * 4..sx * 4 + 4]);
        }
    }
    out
}

/// Background Instant Replay: a RAM ring buffer fed with screencopy frames.
pub struct ReplayController {
    recorder: Option<ReplayRecorder>,
    size: Option<(u32, u32)>,
    window_seconds: u32,
    fps: u32,
    enabled: bool,
    last_frame: Option<Instant>,
    last_error: Option<String>,
}

impl ReplayController {
    pub fn new(window_seconds: u32, fps: u32) -> Self {
        Self {
            recorder: None,
            size: None,
            window_seconds: window_seconds.clamp(5, 120),
            fps: fps.clamp(15, 60),
            enabled: false,
            last_frame: None,
            last_error: None,
        }
    }

    /// Applies new settings; a different length or frame rate restarts the buffer.
    pub fn configure(&mut self, window_seconds: u32, fps: u32) {
        let (w, f) = (window_seconds.clamp(5, 120), fps.clamp(15, 60));
        if (w, f) != (self.window_seconds, self.fps) {
            self.window_seconds = w;
            self.fps = f;
            self.stop_recorder();
        }
    }

    pub fn window_seconds(&self) -> u32 {
        self.window_seconds
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.last_error = None;
        if !enabled {
            self.stop_recorder();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// True while frames are being recorded.
    pub fn is_active(&self) -> bool {
        self.enabled && self.recorder.as_ref().is_some_and(|r| r.is_running())
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Seconds of video in the buffer right now.
    pub fn buffered_seconds(&self) -> u32 {
        self.recorder.as_ref().map(|r| (r.buffered_duration_ms() / 1000) as u32).unwrap_or(0)
    }

    /// When the next frame should be captured (`None` = not recording).
    pub fn next_frame_due(&self) -> Option<Instant> {
        if !self.enabled || self.last_error.is_some() {
            return None;
        }
        let interval = Duration::from_micros(1_000_000 / u64::from(self.fps));
        Some(self.last_frame.map(|t| t + interval).unwrap_or_else(Instant::now))
    }

    pub fn mark_requested(&mut self) {
        self.last_frame = Some(Instant::now());
    }

    /// Feeds one captured output frame (the first frame fixes the encoder size).
    pub fn push_frame(&mut self, width: u32, height: u32, rgba: Vec<u8>) {
        if !self.enabled {
            return;
        }
        let (dw, dh) = replay_size(width, height);
        if self.size != Some((dw, dh)) {
            self.stop_recorder();
        }
        if self.recorder.is_none() {
            match ReplayRecorder::start(ReplayConfig::new(dw, dh, self.fps, self.window_seconds)) {
                Ok(r) => {
                    self.recorder = Some(r);
                    self.size = Some((dw, dh));
                }
                Err(e) => {
                    self.last_error = Some(e);
                    return;
                }
            }
        }
        if let Some(rec) = self.recorder.as_ref() {
            let frame = if (width, height) == (dw, dh) { rgba } else { scale_rgba(&rgba, width, height, dw, dh) };
            let _ = rec.push_rgba(frame, dw, dh);
        }
    }

    fn stop_recorder(&mut self) {
        if let Some(rec) = self.recorder.take() {
            rec.stop();
        }
        self.size = None;
    }

    /// Writes the buffered seconds to a new MP4 file in `capture_dir`.
    pub fn save_replay(&self, capture_dir: &Path) -> Result<ReplayClipSummary, String> {
        let Some(rec) = self.recorder.as_ref().filter(|_| self.enabled) else {
            return Err("off".to_string());
        };
        fs::create_dir_all(capture_dir).map_err(|e| e.to_string())?;
        rec.save_clip(unique_path(capture_dir, "favor-replay", "mp4"))
    }
}

/// The newest screenshots and clips in the capture folder (newest first).
pub fn recent_captures(dir: &Path, limit: usize) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let ext = p.extension()?.to_str()?.to_ascii_lowercase();
            if ext != "png" && ext != "mp4" {
                return None;
            }
            Some((e.metadata().ok()?.modified().ok()?, p))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().take(limit).map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_size_caps_short_side_at_720() {
        assert_eq!(replay_size(1920, 1080), (1280, 720));
        assert_eq!(replay_size(1920, 1200), (1152, 720));
        assert_eq!(replay_size(1280, 720), (1280, 720));
        assert_eq!(replay_size(800, 601), (800, 600));
    }

    #[test]
    fn scale_keeps_corners() {
        // 2x2 → 4x4: each source pixel becomes a 2x2 block.
        let src = [1, 1, 1, 255, 2, 2, 2, 255, 3, 3, 3, 255, 4, 4, 4, 255];
        let out = scale_rgba(&src, 2, 2, 4, 4);
        assert_eq!(&out[0..4], &[1, 1, 1, 255]);
        assert_eq!(&out[(3 * 4 + 3) * 4..(3 * 4 + 3) * 4 + 4], &[4, 4, 4, 255]);
    }

    #[test]
    fn unique_path_adds_counter() {
        let dir = tempfile::tempdir().unwrap();
        let a = unique_path(dir.path(), "shot", "png");
        fs::write(&a, b"x").unwrap();
        let b = unique_path(dir.path(), "shot", "png");
        assert_ne!(a, b);
    }

    #[test]
    fn png_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a/b.png");
        write_png(&p, 2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]).unwrap();
        assert!(fs::metadata(&p).unwrap().len() > 30);
    }
}
