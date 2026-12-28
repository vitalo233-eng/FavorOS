//! Ring-buffer instant replay recorder (e.g. last 15 / 30 / 60 seconds in RAM).
//!
//! Encodes incoming RGBA8 frames to H.264 on a background worker thread and keeps
//! GOP-aligned AVCC samples in a bounded memory queue. Calling [`ReplayRecorder::save_clip`]
//! snapshots the buffered GOPs starting from the oldest keyframe within the window and
//! writes a standard `.mp4` file without re-encoding or interrupting capture.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mp4::{AvcConfig, Bytes, FourCC, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType};
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod,
    RateControlMode, SpsPpsStrategy, UsageType, VuiConfig,
};
use openh264::formats::YUVSlices;
use openh264::{OpenH264API, Timestamp};

use crate::{
    align_even_dimensions, rgba_to_i420, strip_annex_b_start_code, FrameQueue, QueuedFrame,
    DEFAULT_QUEUE_CAPACITY, MAX_LONG_SIDE, MAX_SHORT_SIDE, MIN_VIDEO_DIM,
};

fn default_replay_bitrate_bps(width: u32, height: u32, fps: u32) -> u32 {
    let pixels = u64::from(width) * u64::from(height);
    let base = (pixels * u64::from(fps.max(1)) / 8).clamp(2_000_000, 12_000_000);
    base as u32
}

/// Configuration for a background instant-replay ring buffer.
#[derive(Debug, Clone)]
pub struct ReplayConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Replay window length in seconds (clamped to `5..=120`, default 30).
    pub window_seconds: u32,
    pub bitrate_bps: Option<u32>,
    pub queue_capacity: usize,
}

impl ReplayConfig {
    pub fn new(width: u32, height: u32, fps: u32, window_seconds: u32) -> Self {
        Self {
            width,
            height,
            fps: fps.clamp(1, 60),
            window_seconds: window_seconds.clamp(5, 120),
            bitrate_bps: None,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
        }
    }
}

/// Summary returned after flushing a replay clip to disk.
#[derive(Debug, Clone)]
pub struct ReplayClipSummary {
    pub output_path: PathBuf,
    pub frames_written: u64,
    pub duration_ms: u64,
    pub bytes_written: u64,
}

#[derive(Clone)]
struct BufferedSample {
    avcc_bytes: Vec<u8>,
    is_sync: bool,
    pts_ms: u64,
}

struct RingState {
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    samples: VecDeque<BufferedSample>,
    total_bytes: usize,
    width: u32,
    height: u32,
    fps: u32,
    window_ms: u64,
}

impl RingState {
    fn new(width: u32, height: u32, fps: u32, window_seconds: u32) -> Self {
        Self {
            sps: None,
            pps: None,
            samples: VecDeque::new(),
            total_bytes: 0,
            width,
            height,
            fps,
            window_ms: u64::from(window_seconds) * 1000,
        }
    }

    fn push_sample(&mut self, sample: BufferedSample) {
        self.total_bytes = self.total_bytes.saturating_add(sample.avcc_bytes.len());
        let newest_pts = sample.pts_ms;
        self.samples.push_back(sample);

        // Evict whole GOPs older than the requested replay window while keeping the
        // buffer starting on a keyframe (IDR) whenever possible.
        let cutoff = newest_pts.saturating_sub(self.window_ms);
        while self.samples.len() > 2 {
            let next_idr_idx = self
                .samples
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, s)| s.is_sync)
                .map(|(i, _)| i);
            let Some(idr_idx) = next_idr_idx else {
                break;
            };
            if self.samples[idr_idx].pts_ms <= cutoff {
                for _ in 0..idr_idx {
                    if let Some(old) = self.samples.pop_front() {
                        self.total_bytes = self.total_bytes.saturating_sub(old.avcc_bytes.len());
                    }
                }
            } else {
                break;
            }
        }
    }

    fn duration_ms(&self) -> u64 {
        match (self.samples.front(), self.samples.back()) {
            (Some(a), Some(b)) => b.pts_ms.saturating_sub(a.pts_ms),
            _ => 0,
        }
    }
}

/// Active background instant-replay recorder.
pub struct ReplayRecorder {
    started_at: Instant,
    queue: Arc<FrameQueue>,
    ring: Arc<Mutex<RingState>>,
    running: Arc<AtomicBool>,
    buffered_ms: Arc<AtomicU64>,
    buffered_bytes: Arc<AtomicUsize>,
    worker: Option<JoinHandle<()>>,
}

impl ReplayRecorder {
    pub fn start(cfg: ReplayConfig) -> Result<Self, String> {
        let (width, height) = align_even_dimensions(cfg.width, cfg.height);
        if width < MIN_VIDEO_DIM || height < MIN_VIDEO_DIM {
            return Err(format!("replay dimensions too small: {width}x{height}"));
        }
        let long_side = width.max(height);
        let short_side = width.min(height);
        if long_side > MAX_LONG_SIDE || short_side > MAX_SHORT_SIDE {
            return Err(format!("replay dimensions exceed 4K: {width}x{height}"));
        }

        let fps = cfg.fps.clamp(1, 60);
        let window_seconds = cfg.window_seconds.clamp(5, 120);
        let bitrate = cfg
            .bitrate_bps
            .unwrap_or_else(|| default_replay_bitrate_bps(width, height, fps));

        let api = OpenH264API::from_source();
        let enc_cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .complexity(Complexity::Low)
            .usage_type(UsageType::ScreenContentRealTime)
            .sps_pps_strategy(SpsPpsStrategy::ConstantId)
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps.saturating_mul(2)))
            .skip_frames(false)
            .vui(VuiConfig::default());

        let encoder = Encoder::with_api_config(api, enc_cfg)
            .map_err(|e| format!("failed to initialize OpenH264 replay encoder: {e}"))?;

        let queue = Arc::new(FrameQueue::new(cfg.queue_capacity.max(1)));
        let ring = Arc::new(Mutex::new(RingState::new(width, height, fps, window_seconds)));
        let running = Arc::new(AtomicBool::new(true));
        let buffered_ms = Arc::new(AtomicU64::new(0));
        let buffered_bytes = Arc::new(AtomicUsize::new(0));

        let q_w = Arc::clone(&queue);
        let r_w = Arc::clone(&ring);
        let run_w = Arc::clone(&running);
        let ms_w = Arc::clone(&buffered_ms);
        let bytes_w = Arc::clone(&buffered_bytes);

        let worker = thread::Builder::new()
            .name("favor-replay".into())
            .spawn(move || {
                replay_worker(encoder, width, height, q_w, r_w, run_w, ms_w, bytes_w);
            })
            .map_err(|e| format!("failed to spawn replay worker thread: {e}"))?;

        Ok(Self {
            started_at: Instant::now(),
            queue,
            ring,
            running,
            buffered_ms,
            buffered_bytes,
            worker: Some(worker),
        })
    }

    /// Submits an RGBA8 frame to the replay ring buffer (non-blocking, drops if busy).
    pub fn push_rgba(&self, rgba: Vec<u8>, width: u32, height: u32) -> bool {
        if !self.running.load(Ordering::Relaxed) {
            return false;
        }
        self.queue.try_push(QueuedFrame {
            width,
            height,
            rgba,
            timestamp: self.started_at.elapsed(),
        })
    }

    pub fn buffered_duration_ms(&self) -> u64 {
        self.buffered_ms.load(Ordering::Relaxed)
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buffered_bytes.load(Ordering::Relaxed)
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// Flushes the currently buffered replay GOPs to an MP4 file without stopping capture.
    pub fn save_clip(&self, output_path: impl AsRef<Path>) -> Result<ReplayClipSummary, String> {
        let output_path = output_path.as_ref().to_path_buf();
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create replay directory: {e}"))?;
        }

        let (sps, pps, width, height, fps, samples) = {
            let guard = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            let (Some(sps), Some(pps)) = (guard.sps.clone(), guard.pps.clone()) else {
                return Err("replay buffer has no encoded keyframes yet".to_string());
            };
            let first_idr = guard.samples.iter().position(|s| s.is_sync).unwrap_or(0);
            let snapshot: Vec<BufferedSample> =
                guard.samples.iter().skip(first_idr).cloned().collect();
            (sps, pps, guard.width, guard.height, guard.fps, snapshot)
        };

        if samples.is_empty() {
            return Err("replay buffer is empty".to_string());
        }

        let file = File::create(&output_path)
            .map_err(|e| format!("failed to create {}: {e}", output_path.display()))?;
        let mut writer = Mp4Writer::write_start(
            BufWriter::new(file),
            &Mp4Config {
                major_brand: FourCC::from(*b"isom"),
                minor_version: 512,
                compatible_brands: vec![
                    FourCC::from(*b"isom"),
                    FourCC::from(*b"iso2"),
                    FourCC::from(*b"avc1"),
                    FourCC::from(*b"mp41"),
                ],
                timescale: 1000,
            },
        )
        .map_err(|e| format!("failed to initialize replay MP4 header: {e}"))?;

        writer
            .add_track(&TrackConfig {
                track_type: TrackType::Video,
                timescale: 1000,
                language: String::from("und"),
                media_conf: MediaConfig::AvcConfig(AvcConfig {
                    width: width as u16,
                    height: height as u16,
                    seq_param_set: sps,
                    pic_param_set: pps,
                }),
            })
            .map_err(|e| format!("failed to add replay MP4 video track: {e}"))?;

        let base_pts = samples[0].pts_ms;
        let default_dur = (1000 / fps.max(1)).max(1);
        let mut total_dur_ms: u64 = 0;

        for (i, s) in samples.iter().enumerate() {
            let start_time = s.pts_ms.saturating_sub(base_pts);
            let dur = if let Some(next) = samples.get(i + 1) {
                next.pts_ms
                    .saturating_sub(s.pts_ms)
                    .clamp(1, 5_000) as u32
            } else {
                default_dur
            };
            let mp4_sample = Mp4Sample {
                start_time,
                duration: dur,
                rendering_offset: 0,
                is_sync: s.is_sync,
                bytes: Bytes::from(s.avcc_bytes.clone()),
            };
            writer
                .write_sample(1, &mp4_sample)
                .map_err(|e| format!("failed to write replay MP4 sample: {e}"))?;
            total_dur_ms = start_time.saturating_add(u64::from(dur));
        }

        writer
            .write_end()
            .map_err(|e| format!("failed to finalize replay MP4: {e}"))?;

        let bytes_written = fs::metadata(&output_path).map(|m| m.len()).unwrap_or(0);
        Ok(ReplayClipSummary {
            output_path,
            frames_written: samples.len() as u64,
            duration_ms: total_dur_ms,
            bytes_written,
        })
    }

    pub fn stop(mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.queue.close();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ReplayRecorder {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.queue.close();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn replay_worker(
    mut encoder: Encoder,
    width: u32,
    height: u32,
    queue: Arc<FrameQueue>,
    ring: Arc<Mutex<RingState>>,
    running: Arc<AtomicBool>,
    buffered_ms: Arc<AtomicU64>,
    buffered_bytes: Arc<AtomicUsize>,
) {
    let y_len = (width as usize) * (height as usize);
    let uv_len = y_len / 4;
    let mut y_buf = vec![0u8; y_len];
    let mut u_buf = vec![128u8; uv_len];
    let mut v_buf = vec![128u8; uv_len];
    let mut first_ts: Option<Duration> = None;
    let mut last_pts: u64 = 0;

    while let Some(frame) = queue.pop_blocking() {
        let rel_ms = match first_ts {
            Some(t0) => frame.timestamp.saturating_sub(t0).as_millis() as u64,
            None => {
                first_ts = Some(frame.timestamp);
                0
            }
        };
        let pts_ms = if first_ts.is_some() && last_pts > 0 {
            rel_ms.max(last_pts.saturating_add(1))
        } else {
            rel_ms
        };
        last_pts = pts_ms;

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

        let Ok(bitstream) = encoder.encode_at(&yuv, Timestamp::from_millis(pts_ms)) else {
            break;
        };
        if matches!(bitstream.frame_type(), FrameType::Skip | FrameType::Invalid) {
            continue;
        }

        let mut is_sync = matches!(bitstream.frame_type(), FrameType::IDR);
        let mut avcc = Vec::new();
        let mut sps_found: Option<Vec<u8>> = None;
        let mut pps_found: Option<Vec<u8>> = None;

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
                    7 if nal.len() >= 4 => sps_found = Some(nal.to_vec()),
                    8 => pps_found = Some(nal.to_vec()),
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

        let mut guard = ring.lock().unwrap_or_else(|e| e.into_inner());
        if guard.sps.is_none() {
            if let Some(sps) = sps_found {
                guard.sps = Some(sps);
            }
        }
        if guard.pps.is_none() {
            if let Some(pps) = pps_found {
                guard.pps = Some(pps);
            }
        }
        guard.push_sample(BufferedSample {
            avcc_bytes: avcc,
            is_sync,
            pts_ms,
        });
        buffered_ms.store(guard.duration_ms(), Ordering::Relaxed);
        buffered_bytes.store(guard.total_bytes, Ordering::Relaxed);
    }

    running.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_recorder_buffers_and_flushes_valid_mp4() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("replay-30s.mp4");
        let rec = ReplayRecorder::start(ReplayConfig::new(64, 64, 30, 30)).unwrap();

        for i in 0..10u8 {
            let mut frame = vec![0u8; 64 * 64 * 4];
            for px in frame.chunks_exact_mut(4) {
                px[0] = i.wrapping_mul(20);
                px[1] = 100;
                px[2] = 200;
                px[3] = 255;
            }
            rec.push_rgba(frame, 64, 64);
            std::thread::sleep(Duration::from_millis(15));
        }

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while rec.buffered_bytes() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        let summary = rec.save_clip(&out).unwrap();
        assert!(summary.frames_written > 0);
        assert!(summary.bytes_written > 100);
        assert!(out.exists());
        rec.stop();
    }
}
