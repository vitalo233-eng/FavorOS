//! Off-thread PipeWire output monitor and 3-band spectral analyzer for audio-reactive live wallpapers.
//!
//! Captures system playback audio on a background worker thread (never on the compositor thread),
//! splits it into bass / mid / high bands via a lightweight 4th-order Butterworth/Linkwitz-Riley
//! IIR filterbank, applies asymmetric smoothing (~50 ms attack, ~400 ms release, capped amplitude),
//! and shuts down capture after ~3 s of silence so idle desktops do zero audio work.

use std::{
    f32::consts::PI,
    io::{ErrorKind, Read},
    os::unix::io::AsRawFd,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

use tracing::{debug, warn};

/// System PipeWire socket started by `favor-init` (matches `favor-config::sound`).
pub const PIPEWIRE_SOCKET: &str = "/run/user/0/pipewire-0";

/// Capture sample rate in Hz (mono s16le; 8 kHz Nyquist covers bass, vocals, and treble cleanly).
pub const SAMPLE_RATE_HZ: u32 = 16_000;

/// Samples per analysis frame (512 samples @ 16 kHz = 32 ms, ~31 Hz).
pub const FRAME_SAMPLES: usize = 160;

/// Bytes per analysis frame (`s16le` mono = 2 bytes/sample).
pub const FRAME_BYTES: usize = FRAME_SAMPLES * 2;

/// Exponential smoothing attack time constant (~50 ms).
pub const ATTACK_SECS: f32 = 0.050;

/// Exponential smoothing release time constant (~400 ms).
pub const RELEASE_SECS: f32 = 0.400;

/// Upper bound on smoothed audio modulation to keep visuals calm and flicker-free.
pub const MAX_AMPLITUDE: f32 = 0.85;

/// Continuous silence duration before capture stops and the worker goes to sleep.
pub const SILENCE_TIMEOUT: Duration = Duration::from_secs(3);

/// Raw RMS below this threshold (~-50 dBFS) counts as silence.
pub const SILENCE_RMS_THRESHOLD: f32 = 0.003;

/// Residual smoothed value snapped to exact zero while decaying toward silence.
const ZERO_SNAP_EPS: f32 = 0.001;

/// Crossover frequencies separating bass / mid / high bands.
const BASS_MID_HZ: f32 = 220.0;
const MID_HIGH_HZ: f32 = 2000.0;

/// Poll interval while dormant (checking `wpctl status` for active playback streams).
const DORMANT_POLL_INTERVAL: Duration = Duration::from_millis(1500);

/// Backoff when `pw-record` / PipeWire is unavailable.
const UNAVAILABLE_BACKOFF: Duration = Duration::from_secs(5);

/// PipeWire node name used by our passive capture stream (filtered out of stream probes).
const CAPTURE_NODE_NAME: &str = "favor-wallpaper-audio";

/// Smoothed audio reactivity vector passed to wallpaper shaders as `vec4 u_audio`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioBands {
    /// Overall loudness envelope (`0.0..=MAX_AMPLITUDE`).
    pub level: f32,
    /// Low-frequency / beat energy (~20–220 Hz).
    pub bass: f32,
    /// Mid-frequency energy (~220–2000 Hz).
    pub mid: f32,
    /// High-frequency / shimmer energy (~2000–8000 Hz).
    pub high: f32,
}

impl AudioBands {
    pub const ZERO: Self = Self {
        level: 0.0,
        bass: 0.0,
        mid: 0.0,
        high: 0.0,
    };

    #[inline]
    pub fn as_array(self) -> [f32; 4] {
        [self.level, self.bass, self.mid, self.high]
    }

    #[inline]
    pub fn is_silent(self) -> bool {
        self.level <= ZERO_SNAP_EPS
            && self.bass <= ZERO_SNAP_EPS
            && self.mid <= ZERO_SNAP_EPS
            && self.high <= ZERO_SNAP_EPS
    }

    /// Pack four normalized `[0.0, 1.0]` floats into a single `u64` for atomic snapshot exchange.
    #[inline]
    pub fn pack_u64(self) -> u64 {
        let q = |v: f32| -> u64 { (v.clamp(0.0, 1.0) * 65535.0).round() as u64 };
        q(self.level) | (q(self.bass) << 16) | (q(self.mid) << 32) | (q(self.high) << 48)
    }

    /// Unpack an atomic `u64` snapshot back into `AudioBands`.
    #[inline]
    pub fn unpack_u64(bits: u64) -> Self {
        let u = |shift: u32| -> f32 { ((bits >> shift) & 0xFFFF) as f32 / 65535.0 };
        Self {
            level: u(0),
            bass: u(16),
            mid: u(32),
            high: u(48),
        }
    }

    /// Smoothly decay bands toward zero over `dt_secs` using the standard release constant.
    pub fn decay_toward_zero(self, dt_secs: f32) -> Self {
        Self {
            level: smooth_channel(self.level, 0.0, dt_secs),
            bass: smooth_channel(self.bass, 0.0, dt_secs),
            mid: smooth_channel(self.mid, 0.0, dt_secs),
            high: smooth_channel(self.high, 0.0, dt_secs),
        }
    }
}

/// Direct Form II Transposed 2nd-order IIR biquad filter.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn lowpass(sample_rate: f32, cutoff_hz: f32) -> Self {
        let w0 = 2.0 * PI * (cutoff_hz / sample_rate).clamp(0.0005, 0.45);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        // Butterworth Q = 1 / sqrt(2)
        let alpha = sin_w0 / std::f32::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w0) * 0.5) / a0,
            b1: (1.0 - cos_w0) / a0,
            b2: ((1.0 - cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn highpass(sample_rate: f32, cutoff_hz: f32) -> Self {
        let w0 = 2.0 * PI * (cutoff_hz / sample_rate).clamp(0.0005, 0.45);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / std::f32::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w0) * 0.5) / a0,
            b1: -(1.0 + cos_w0) / a0,
            b2: ((1.0 + cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Two cascaded Butterworth biquads (24 dB/oct Linkwitz-Riley slope) for clean band separation.
#[derive(Debug, Clone, Copy)]
struct FilterPair {
    s1: Biquad,
    s2: Biquad,
}

impl FilterPair {
    fn lowpass(sample_rate: f32, cutoff_hz: f32) -> Self {
        let f = Biquad::lowpass(sample_rate, cutoff_hz);
        Self { s1: f, s2: f }
    }

    fn highpass(sample_rate: f32, cutoff_hz: f32) -> Self {
        let f = Biquad::highpass(sample_rate, cutoff_hz);
        Self { s1: f, s2: f }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        self.s2.process(self.s1.process(x))
    }

    fn reset(&mut self) {
        self.s1.reset();
        self.s2.reset();
    }
}

/// Smooths a single channel with ~50 ms attack, ~400 ms release, and strict amplitude cap.
#[inline]
pub fn smooth_channel(current: f32, target: f32, dt_secs: f32) -> f32 {
    let dt = dt_secs.max(0.0);
    if dt <= 0.0 {
        return current.clamp(0.0, MAX_AMPLITUDE);
    }
    let target = target.clamp(0.0, MAX_AMPLITUDE);
    let tau = if target > current {
        ATTACK_SECS
    } else {
        RELEASE_SECS
    };
    let alpha = 1.0 - (-dt / tau).exp();
    let next = current + (target - current) * alpha;
    if target <= 0.0 && next < ZERO_SNAP_EPS {
        0.0
    } else {
        next.clamp(0.0, MAX_AMPLITUDE)
    }
}

/// Smooths toward `target` with explicit attack/release time constants (no cap).
#[inline]
fn follow(current: f32, target: f32, dt: f32, attack: f32, release: f32) -> f32 {
    let tau = if target > current { attack } else { release };
    current + (target - current) * (1.0 - (-dt.max(0.0) / tau).exp())
}

/// Loudness reference: follows peaks quickly and forgets them over a few seconds, so quiet and
/// loud music move the wallpaper the same visible amount (bands keep their relative balance).
const PEAK_ATTACK_SECS: f32 = 0.08;
const PEAK_RELEASE_SECS: f32 = 4.0;
const PEAK_FLOOR: f32 = 0.02;

/// Per-band envelopes (attack, release): loudness is slow and steady (it drives motion speed),
/// bass is a rounded beat pulse, mid and high are soft. No band can snap or flash.
const LEVEL_ENV: (f32, f32) = (0.20, 0.80);
const BASS_ENV: (f32, f32) = (0.06, 0.34);
const MID_ENV: (f32, f32) = (0.07, 0.36);
const HIGH_ENV: (f32, f32) = (0.05, 0.30);

/// Normalized band value (`rms / peak`) to `[0, MAX_AMPLITUDE]` along a soft curve.
#[inline]
fn shape(x: f32) -> f32 {
    let x = x.max(0.0);
    (1.0 - (-1.9 * x).exp()) * MAX_AMPLITUDE
}

/// Stateful 3-band spectral analyzer, envelope smoother, and silence detector.
#[derive(Debug, Clone)]
pub struct AudioAnalyzer {
    sample_rate: f32,
    bass_lp: FilterPair,
    mid_hp: FilterPair,
    mid_lp: FilterPair,
    high_hp: FilterPair,
    smoothed: AudioBands,
    silent_for: Duration,
    sleeping: bool,
    peak: f32,
    bass_avg: f32,
}

impl AudioAnalyzer {
    pub fn new(sample_rate_hz: u32) -> Self {
        let sr = sample_rate_hz.max(4_000) as f32;
        Self {
            sample_rate: sr,
            bass_lp: FilterPair::lowpass(sr, BASS_MID_HZ),
            mid_hp: FilterPair::highpass(sr, BASS_MID_HZ),
            mid_lp: FilterPair::lowpass(sr, MID_HIGH_HZ),
            high_hp: FilterPair::highpass(sr, MID_HIGH_HZ),
            smoothed: AudioBands::ZERO,
            silent_for: Duration::ZERO,
            sleeping: false,
            peak: PEAK_FLOOR,
            bass_avg: 0.0,
        }
    }

    pub fn bands(&self) -> AudioBands {
        self.smoothed
    }

    /// True once continuous silence has persisted for at least [`SILENCE_TIMEOUT`].
    pub fn is_sleeping(&self) -> bool {
        self.sleeping
    }

    pub fn silent_for(&self) -> Duration {
        self.silent_for
    }

    /// Reset filter delay lines and envelopes (called when waking from dormant sleep).
    pub fn reset(&mut self) {
        self.bass_lp.reset();
        self.mid_hp.reset();
        self.mid_lp.reset();
        self.high_hp.reset();
        self.smoothed = AudioBands::ZERO;
        self.silent_for = Duration::ZERO;
        self.sleeping = false;
        self.peak = PEAK_FLOOR;
        self.bass_avg = 0.0;
    }

    /// Process a chunk of little-endian 16-bit mono PCM samples.
    pub fn process_pcm_s16le(&mut self, bytes: &[u8]) -> AudioBands {
        let sample_count = bytes.len() / 2;
        if sample_count == 0 {
            return self.smoothed;
        }
        let mut samples = [0.0f32; FRAME_SAMPLES];
        let mut offset = 0usize;
        let chunks = bytes.as_chunks::<2>().0;
        while offset < sample_count {
            let n = (sample_count - offset).min(FRAME_SAMPLES);
            for i in 0..n {
                samples[i] = f32::from(i16::from_le_bytes(chunks[offset + i])) * (1.0 / 32768.0);
            }
            self.process_samples(&samples[..n]);
            offset += n;
        }
        self.smoothed
    }

    /// Process a slice of normalized mono samples in `[-1.0, 1.0]`.
    pub fn process_samples(&mut self, samples: &[f32]) -> AudioBands {
        if samples.is_empty() {
            return self.smoothed;
        }
        let mut sum_all = 0.0f64;
        let mut sum_bass = 0.0f64;
        let mut sum_mid = 0.0f64;
        let mut sum_high = 0.0f64;

        for &s in samples {
            let x = s.clamp(-1.0, 1.0);
            let b = self.bass_lp.process(x);
            let m = self.mid_lp.process(self.mid_hp.process(x));
            let h = self.high_hp.process(x);

            sum_all += f64::from(x * x);
            sum_bass += f64::from(b * b);
            sum_mid += f64::from(m * m);
            sum_high += f64::from(h * h);
        }

        let inv_n = 1.0 / samples.len() as f64;
        let rms_all = (sum_all * inv_n).sqrt() as f32;
        let rms_bass = (sum_bass * inv_n).sqrt() as f32;
        let rms_mid = (sum_mid * inv_n).sqrt() as f32;
        let rms_high = (sum_high * inv_n).sqrt() as f32;

        let dt_secs = samples.len() as f32 / self.sample_rate;
        let dt = Duration::from_secs_f32(dt_secs);

        if rms_all < SILENCE_RMS_THRESHOLD {
            return self.advance_silence(dt);
        }

        self.silent_for = Duration::ZERO;
        self.sleeping = false;

        // Automatic gain: everything relative to the recent loudness peak.
        self.peak = follow(self.peak, rms_all, dt_secs, PEAK_ATTACK_SECS, PEAK_RELEASE_SECS).max(PEAK_FLOOR);
        let inv = 1.0 / self.peak;
        let n_all = rms_all * inv;
        let n_bass = rms_bass * inv * 1.6;
        let n_mid = rms_mid * inv * 1.5;
        let n_high = rms_high * inv * 3.0;
        // Beat: bass above its own recent average, plus some of its steady body.
        self.bass_avg = follow(self.bass_avg, n_bass, dt_secs, 0.6, 0.6);
        let beat = (n_bass - self.bass_avg * 0.95).max(0.0) * 2.4 + n_bass * 0.35;

        let s = self.smoothed;
        self.smoothed = AudioBands {
            level: follow(s.level, shape(n_all), dt_secs, LEVEL_ENV.0, LEVEL_ENV.1),
            bass: follow(s.bass, shape(beat), dt_secs, BASS_ENV.0, BASS_ENV.1),
            mid: follow(s.mid, shape(n_mid), dt_secs, MID_ENV.0, MID_ENV.1),
            high: follow(s.high, shape(n_high), dt_secs, HIGH_ENV.0, HIGH_ENV.1),
        };
        self.smoothed
    }

    /// Advance silence timer and decay envelopes cleanly to zero (used when PipeWire pauses output).
    pub fn advance_silence(&mut self, dt: Duration) -> AudioBands {
        self.silent_for = self.silent_for.saturating_add(dt);
        self.apply_smoothing(AudioBands::ZERO, dt.as_secs_f32());
        if self.silent_for >= SILENCE_TIMEOUT {
            self.sleeping = true;
            self.smoothed = AudioBands::ZERO;
        }
        self.smoothed
    }

    fn apply_smoothing(&mut self, target: AudioBands, dt_secs: f32) {
        self.smoothed = AudioBands {
            level: smooth_channel(self.smoothed.level, target.level, dt_secs),
            bass: smooth_channel(self.smoothed.bass, target.bass, dt_secs),
            mid: smooth_channel(self.smoothed.mid, target.mid, dt_secs),
            high: smooth_channel(self.smoothed.high, target.high, dt_secs),
        };
    }
}

/// Result of checking `wpctl status` for active playback streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaybackProbe {
    Active,
    Idle,
    Unavailable,
}

/// Returns `true` if `wpctl status` reports at least one active audio playback stream
/// (excluding our own `favor-wallpaper-audio` capture node).
pub fn has_active_playback_stream(wpctl_raw: &str) -> bool {
    let mut in_audio = false;
    let mut in_streams = false;
    let mut ignore_current_client = false;

    for line in wpctl_raw.lines() {
        let trimmed = line.trim();
        if trimmed == "Audio" {
            in_audio = true;
            in_streams = false;
            ignore_current_client = false;
            continue;
        }
        if matches!(trimmed, "Video" | "Settings") {
            in_audio = false;
            in_streams = false;
            continue;
        }
        if !in_audio {
            continue;
        }

        let clean = trimmed
            .trim_start_matches(['│', '├', '└', '─', ' '])
            .trim();
        if clean.starts_with("Streams:") {
            in_streams = true;
            ignore_current_client = false;
            continue;
        }
        if clean.ends_with(':') && !clean.contains('.') {
            in_streams = false;
            continue;
        }
        if !in_streams || clean.is_empty() {
            continue;
        }

        // Top-level stream client entry: `<id>. <name>` (no `>` / `<` port link arrow).
        if !clean.contains('>') && !clean.contains('<') {
            ignore_current_client = clean.contains(CAPTURE_NODE_NAME);
            continue;
        }

        if ignore_current_client {
            continue;
        }

        // Playback link lines look like `84. output_FL > Built-in Audio:playback_FL [active]`.
        let is_playback_link = clean.contains('>') && !clean.contains(":capture_");
        let is_active = clean.contains("[active]");
        if is_playback_link && is_active {
            return true;
        }
    }

    false
}

fn apply_pipewire_env(cmd: &mut Command) {
    if std::env::var_os("PIPEWIRE_REMOTE").is_none() {
        let user_pw = std::env::var_os("XDG_RUNTIME_DIR")
            .map(|d| std::path::PathBuf::from(d).join("pipewire-0"))
            .filter(|p| p.exists());
        if let Some(sock) = user_pw {
            cmd.env("PIPEWIRE_REMOTE", sock);
        } else if Path::new(PIPEWIRE_SOCKET).exists() {
            cmd.env("PIPEWIRE_REMOTE", PIPEWIRE_SOCKET);
        }
    }
}

/// Music, a call: something is heard now.
pub fn is_something_playing() -> bool {
    matches!(probe_pipewire_playback(), PlaybackProbe::Active)
}

fn probe_pipewire_playback() -> PlaybackProbe {
    let mut cmd = Command::new("wpctl");
    cmd.arg("status")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    apply_pipewire_env(&mut cmd);
    let Ok(out) = cmd.output() else {
        return PlaybackProbe::Unavailable;
    };
    if !out.status.success() {
        return PlaybackProbe::Unavailable;
    }
    if has_active_playback_stream(&String::from_utf8_lossy(&out.stdout)) {
        PlaybackProbe::Active
    } else {
        PlaybackProbe::Idle
    }
}

fn capture_tool_present() -> bool {
    const CANDIDATES: [&str; 4] = [
        "/usr/bin/pw-record",
        "/usr/bin/pw-cat",
        "/bin/pw-record",
        "/bin/pw-cat",
    ];
    if CANDIDATES.iter().any(|p| Path::new(p).is_file()) {
        return true;
    }
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths)
            .any(|dir| dir.join("pw-record").is_file() || dir.join("pw-cat").is_file())
    })
}

fn spawn_monitor_capture() -> Option<Child> {
    let props = format!(
        "stream.capture.sink=true node.passive=true node.name={CAPTURE_NODE_NAME} node.latency={FRAME_SAMPLES}/{SAMPLE_RATE_HZ}"
    );
    let rate = SAMPLE_RATE_HZ.to_string();

    let mut primary = Command::new("pw-record");
    primary
        .args([
            "--raw",
            "--format",
            "s16",
            "--rate",
            &rate,
            "--channels",
            "1",
            "-P",
            &props,
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_pipewire_env(&mut primary);
    if let Ok(child) = primary.spawn() {
        return Some(child);
    }

    let mut fallback = Command::new("pw-cat");
    fallback
        .args([
            "--record",
            "--raw",
            "--format",
            "s16",
            "--rate",
            &rate,
            "--channels",
            "1",
            "-P",
            &props,
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_pipewire_env(&mut fallback);
    fallback.spawn().ok()
}

fn set_nonblocking(fd: i32) {
    // SAFETY: `fd` is an open pipe file descriptor owned by `ChildStdout`.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn poll_readable(fd: i32, timeout_ms: i32) -> i32 {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd` points to a valid single `pollfd` struct for the duration of `poll(2)`.
    unsafe { libc::poll(&mut pfd, 1, timeout_ms) }
}

fn kill_child(child: &mut Child, pid_slot: &Mutex<Option<u32>>) {
    if let Ok(mut guard) = pid_slot.lock() {
        *guard = None;
    }
    let _ = child.kill();
    let _ = child.wait();
}

struct SharedState {
    packed_bands: AtomicU64,
    stop: AtomicBool,
    wake: (Mutex<bool>, Condvar),
    child_pid: Mutex<Option<u32>>,
}

impl SharedState {
    fn new() -> Self {
        Self {
            packed_bands: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            wake: (Mutex::new(false), Condvar::new()),
            child_pid: Mutex::new(None),
        }
    }

    fn sleep_interruptible(&self, dur: Duration) {
        let (lock, cv) = &self.wake;
        let Ok(guard) = lock.lock() else {
            std::thread::sleep(dur);
            return;
        };
        if *guard || self.stop.load(Ordering::Acquire) {
            return;
        }
        let _ = cv.wait_timeout(guard, dur);
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.packed_bands.store(0, Ordering::Release);
        if let Ok(mut woken) = self.wake.0.lock() {
            *woken = true;
            self.wake.1.notify_all();
        }
        // Interrupt an active `pw-record` immediately so the worker exits without delay.
        if let Ok(guard) = self.child_pid.lock() {
            if let Some(pid) = *guard {
                // SAFETY: `pid` is the live PID of the child process spawned by this reactor.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
        }
    }
}

/// Handle to the background PipeWire audio capture & analysis thread.
///
/// Reading [`Self::latest`] is lock-free and never blocks the compositor thread.
/// Dropping `AudioReactor` signals the background thread to stop immediately without blocking.
pub struct AudioReactor {
    shared: Arc<SharedState>,
}

impl std::fmt::Debug for AudioReactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioReactor")
            .field("latest", &self.latest())
            .finish()
    }
}

impl AudioReactor {
    /// Start the background audio capture worker thread.
    pub fn start() -> Option<Self> {
        let shared = Arc::new(SharedState::new());
        let bg = shared.clone();
        match std::thread::Builder::new()
            .name("favor-wp-audio".to_string())
            .spawn(move || worker_loop(bg))
        {
            Ok(_) => Some(Self { shared }),
            Err(err) => {
                warn!(%err, "Failed to spawn wallpaper audio-reactive thread");
                None
            }
        }
    }

    /// Lock-free snapshot of the current smoothed audio bands (`[0.0..=MAX_AMPLITUDE]`).
    #[inline]
    pub fn latest(&self) -> AudioBands {
        AudioBands::unpack_u64(self.shared.packed_bands.load(Ordering::Acquire))
    }

    /// Stop the worker thread asynchronously without blocking the caller.
    pub fn stop(&mut self) {
        self.shared.request_stop();
    }
}

impl Drop for AudioReactor {
    fn drop(&mut self) {
        self.shared.request_stop();
    }
}

fn worker_loop(shared: Arc<SharedState>) {
    let mut analyzer = AudioAnalyzer::new(SAMPLE_RATE_HZ);
    let mut sleeping = false;

    if !capture_tool_present() {
        debug!("pw-record/pw-cat not found; wallpaper audio reactivity idle");
        while !shared.stop.load(Ordering::Acquire) {
            shared.sleep_interruptible(Duration::from_secs(30));
        }
        return;
    }

    while !shared.stop.load(Ordering::Acquire) {
        if sleeping {
            shared.packed_bands.store(0, Ordering::Release);
            match probe_pipewire_playback() {
                PlaybackProbe::Active => {
                    debug!("Active PipeWire playback detected; resuming wallpaper audio capture");
                    sleeping = false;
                    analyzer.reset();
                }
                PlaybackProbe::Idle => {
                    shared.sleep_interruptible(DORMANT_POLL_INTERVAL);
                    continue;
                }
                PlaybackProbe::Unavailable => {
                    // `wpctl` unavailable: wait longer before probing capture directly.
                    shared.sleep_interruptible(UNAVAILABLE_BACKOFF);
                    sleeping = false;
                    analyzer.reset();
                }
            }
        }

        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        let Some(mut child) = spawn_monitor_capture() else {
            shared.packed_bands.store(0, Ordering::Release);
            shared.sleep_interruptible(UNAVAILABLE_BACKOFF);
            continue;
        };

        if let Ok(mut guard) = shared.child_pid.lock() {
            *guard = Some(child.id());
        }

        let Some(mut stdout) = child.stdout.take() else {
            kill_child(&mut child, &shared.child_pid);
            shared.sleep_interruptible(UNAVAILABLE_BACKOFF);
            continue;
        };

        let fd = stdout.as_raw_fd();
        set_nonblocking(fd);

        let mut frame_buf = [0u8; FRAME_BYTES];
        let mut filled = 0usize;
        let mut last_tick = Instant::now();

        while !shared.stop.load(Ordering::Acquire) {
            let poll_rc = poll_readable(fd, 100);
            if shared.stop.load(Ordering::Acquire) {
                break;
            }
            if poll_rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if poll_rc == 0 {
                // No PCM bytes arrived (PipeWire suspended passive node during silence).
                let now = Instant::now();
                let dt = now.saturating_duration_since(last_tick);
                last_tick = now;
                let bands = analyzer.advance_silence(dt);
                shared.packed_bands.store(bands.pack_u64(), Ordering::Release);
                if analyzer.is_sleeping() {
                    debug!("3 s audio silence; stopping wallpaper capture stream");
                    sleeping = true;
                    break;
                }
                continue;
            }

            match stdout.read(&mut frame_buf[filled..]) {
                Ok(0) => {
                    // PipeWire closed the stream (daemon restart or sink gone).
                    break;
                }
                Ok(n) => {
                    filled += n;
                    if filled == FRAME_BYTES {
                        last_tick = Instant::now();
                        let bands = analyzer.process_pcm_s16le(&frame_buf);
                        shared.packed_bands.store(bands.pack_u64(), Ordering::Release);
                        filled = 0;
                        if analyzer.is_sleeping() {
                            debug!("3 s audio silence; stopping wallpaper capture stream");
                            sleeping = true;
                            break;
                        }
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::Interrupted => {
                    continue;
                }
                Err(_) => break,
            }
        }

        kill_child(&mut child, &shared.child_pid);
        shared.packed_bands.store(0, Ordering::Release);

        if !sleeping && !shared.stop.load(Ordering::Acquire) {
            // Stream ended unexpectedly; back off briefly before retrying.
            shared.sleep_interruptible(UNAVAILABLE_BACKOFF);
            analyzer.reset();
        }
    }

    shared.packed_bands.store(0, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_sine_pcm(freq_hz: f32, amp: f32, sample_rate: u32, num_samples: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(num_samples * 2);
        let sr = sample_rate as f32;
        for i in 0..num_samples {
            let s = (2.0 * PI * freq_hz * i as f32 / sr).sin() * amp;
            let s16 = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            bytes.extend_from_slice(&s16.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn level_smoothing_respects_attack_release_and_amplitude_cap() {
        // Step up from 0 -> 1.0: after 50 ms (~1 attack time constant), reaches ~63% of MAX_AMPLITUDE.
        let after_attack = smooth_channel(0.0, 1.0, ATTACK_SECS);
        let expected_attack = MAX_AMPLITUDE * (1.0 - (-1.0f32).exp());
        assert!(
            (after_attack - expected_attack).abs() < 0.01,
            "expected ~{expected_attack:.3} after 50 ms attack, got {after_attack:.3}"
        );
        // Must never blink instantaneously to full amplitude in a single 16 ms frame.
        let single_frame = smooth_channel(0.0, 1.0, 0.016);
        assert!(
            single_frame < MAX_AMPLITUDE * 0.40,
            "single frame attack too abrupt: {single_frame:.3}"
        );

        // Step down from MAX_AMPLITUDE -> 0: after 400 ms (~1 release time constant), falls to ~37%.
        let after_release = smooth_channel(MAX_AMPLITUDE, 0.0, RELEASE_SECS);
        let expected_release = MAX_AMPLITUDE * (-1.0f32).exp();
        assert!(
            (after_release - expected_release).abs() < 0.01,
            "expected ~{expected_release:.3} after 400 ms release, got {after_release:.3}"
        );
        // Release must be noticeably slower than attack (smooth, non-flickering tail).
        assert!(after_release > MAX_AMPLITUDE * 0.30);

        // Amplitude cap holds even for extreme targets.
        let mut val = 0.0f32;
        for _ in 0..100 {
            val = smooth_channel(val, 5.0, 0.032);
        }
        assert!(val <= MAX_AMPLITUDE + 1e-6);
        assert!((val - MAX_AMPLITUDE).abs() < 0.002);

        // Long silence settles cleanly to exact 0.0.
        for _ in 0..100 {
            val = smooth_channel(val, 0.0, 0.050);
        }
        assert_eq!(val, 0.0);
    }

    #[test]
    fn silence_disables_reactivity_after_three_seconds() {
        let mut analyzer = AudioAnalyzer::new(SAMPLE_RATE_HZ);

        // Drive analyzer with 0.5 s of 100 Hz bass audio.
        let loud = synth_sine_pcm(100.0, 0.4, SAMPLE_RATE_HZ, SAMPLE_RATE_HZ as usize / 2);
        let active = analyzer.process_pcm_s16le(&loud);
        assert!(active.level > 0.3, "expected active level > 0.3, got {}", active.level);
        assert!(!analyzer.is_sleeping());

        // Feed 2.0 s of silence: decaying smoothly, not yet asleep.
        let silent_frame = vec![0u8; FRAME_BYTES];
        let frames = |secs: f32| (secs * SAMPLE_RATE_HZ as f32 / FRAME_SAMPLES as f32) as usize;
        for _ in 0..frames(1.92) {
            analyzer.process_pcm_s16le(&silent_frame);
        }
        assert!(
            !analyzer.is_sleeping(),
            "should not sleep before 3 s silence ({:?})",
            analyzer.silent_for()
        );
        assert!(analyzer.bands().level < active.level * 0.05);

        // Feed another 1.5 s of silence (total > 3.0 s): enters sleep with exact zero bands.
        for _ in 0..frames(1.6) {
            analyzer.process_pcm_s16le(&silent_frame);
        }
        assert!(analyzer.is_sleeping(), "must sleep after >= 3 s of silence");
        assert_eq!(analyzer.bands(), AudioBands::ZERO);
        assert!(analyzer.bands().is_silent());

        // New audio wakes it immediately.
        let wake = analyzer.process_pcm_s16le(&loud);
        assert!(!analyzer.is_sleeping());
        assert!(wake.level > 0.3);
    }

    #[test]
    fn spectral_bands_separate_synthetic_bass_mid_and_high_signals() {
        let frames = SAMPLE_RATE_HZ as usize; // 1.0 s to let filters and attack settle

        // 1. Bass signal (80 Hz): bass band must dominate mid and high.
        let mut bass_an = AudioAnalyzer::new(SAMPLE_RATE_HZ);
        let bass_pcm = synth_sine_pcm(80.0, 0.45, SAMPLE_RATE_HZ, frames);
        let b = bass_an.process_pcm_s16le(&bass_pcm);
        assert!(
            b.bass > 0.4 && b.bass > b.mid * 3.0 && b.bass > b.high * 5.0,
            "80 Hz should dominate bass band: {b:?}"
        );

        // 2. Mid signal (800 Hz): mid band must dominate bass and high.
        let mut mid_an = AudioAnalyzer::new(SAMPLE_RATE_HZ);
        let mid_pcm = synth_sine_pcm(800.0, 0.45, SAMPLE_RATE_HZ, frames);
        let m = mid_an.process_pcm_s16le(&mid_pcm);
        assert!(
            m.mid > 0.4 && m.mid > m.bass * 3.0 && m.mid > m.high * 3.0,
            "800 Hz should dominate mid band: {m:?}"
        );

        // 3. High signal (4500 Hz): high band must dominate bass and mid.
        let mut high_an = AudioAnalyzer::new(SAMPLE_RATE_HZ);
        let high_pcm = synth_sine_pcm(4500.0, 0.45, SAMPLE_RATE_HZ, frames);
        let h = high_an.process_pcm_s16le(&high_pcm);
        assert!(
            h.high > 0.4 && h.high > h.mid * 3.0 && h.high > h.bass * 5.0,
            "4500 Hz should dominate high band: {h:?}"
        );

        // All bands strictly respect the amplitude ceiling.
        for band in [b, m, h] {
            for v in band.as_array() {
                assert!((0.0..=MAX_AMPLITUDE).contains(&v), "band value {v} out of bounds");
            }
        }
    }

    #[test]
    fn atomic_packing_roundtrips_accurately() {
        let orig = AudioBands {
            level: 0.71,
            bass: 0.85,
            mid: 0.42,
            high: 0.19,
        };
        let unpacked = AudioBands::unpack_u64(orig.pack_u64());
        assert!((unpacked.level - orig.level).abs() < 1e-4);
        assert!((unpacked.bass - orig.bass).abs() < 1e-4);
        assert!((unpacked.mid - orig.mid).abs() < 1e-4);
        assert!((unpacked.high - orig.high).abs() < 1e-4);
        assert_eq!(AudioBands::unpack_u64(AudioBands::ZERO.pack_u64()), AudioBands::ZERO);
    }

    #[test]
    fn wpctl_stream_probe_detects_active_playback_and_ignores_self() {
        let idle = "\
Audio
 ├─ Sinks:
 │  *   47. Built-in Audio Analog Stereo        [vol: 0.75]
 └─ Streams:
        99. favor-wallpaper-audio
             100. input_MONO     < Built-in Audio Analog Stereo:monitor_MONO   [active]
";
        assert!(!has_active_playback_stream(idle));

        let paused = "\
Audio
 ├─ Sinks:
 │  *   47. Built-in Audio Analog Stereo        [vol: 0.75]
 └─ Streams:
        82. Firefox
             84. output_FL       > Built-in Audio Analog Stereo:playback_FL   [paused]
";
        assert!(!has_active_playback_stream(paused));

        let playing = "\
Audio
 ├─ Sinks:
 │  *   47. Built-in Audio Analog Stereo        [vol: 0.75]
 └─ Streams:
        82. Firefox
             84. output_FL       > Built-in Audio Analog Stereo:playback_FL   [active]
             85. output_FR       > Built-in Audio Analog Stereo:playback_FR   [active]
";
        assert!(has_active_playback_stream(playing));
    }
}
