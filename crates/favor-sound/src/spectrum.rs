//! Live analysis for the app: the spectrum of what plays (equalizer page) and the level of the
//! microphone, read with `pw-cat --record`.

use std::io::Read;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const N: usize = 2048;

/// In-place radix-2 FFT.
pub fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (ws, wc) = ang.sin_cos();
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * cr - im[b] * ci;
                let ti = re[b] * ci + im[b] * cr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let nr = cr * wc - ci * ws;
                ci = cr * ws + ci * wc;
                cr = nr;
            }
        }
        len <<= 1;
    }
}

/// Log-spaced spectrum bars (0..1 over −72..0 dB) with fast rise and slow fall.
pub struct Analyzer {
    window: Vec<f32>,
    ranges: Vec<(usize, usize)>,
    bars: Vec<f32>,
    ring: Vec<f32>,
    pos: usize,
    fresh: usize,
}

impl Analyzer {
    pub fn new(bars: usize, rate: f32) -> Self {
        let window = (0..N).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (N - 1) as f32).cos()).collect();
        let bin = |f: f32| ((f / rate * N as f32).round() as usize).clamp(1, N / 2 - 1);
        let (lo, hi) = (25f32, 20000f32);
        let ranges = (0..bars)
            .map(|b| {
                let f0 = lo * (hi / lo).powf(b as f32 / bars as f32);
                let f1 = lo * (hi / lo).powf((b + 1) as f32 / bars as f32);
                let (a, z) = (bin(f0), bin(f1));
                (a, z.max(a + 1))
            })
            .collect();
        Analyzer { window, ranges, bars: vec![0.0; bars], ring: vec![0.0; N], pos: 0, fresh: 0 }
    }

    pub fn push(&mut self, mono: &[f32]) {
        for &x in mono {
            self.ring[self.pos] = x;
            self.pos = (self.pos + 1) % N;
        }
        self.fresh += mono.len();
    }

    /// The last moments of a sound as a whole (oldest sample first) instead of blocks.
    pub fn set(&mut self, mono: &[f32]) {
        let last = &mono[mono.len().saturating_sub(N)..];
        self.pos = 0;
        self.push(last);
    }

    /// Bars for the last `N` samples; `dt` seconds since the previous call (for the fall).
    pub fn bars(&mut self, dt: f32) -> &[f32] {
        // Nothing new since the last frame (the sound stopped, the capture is being restarted):
        // the input is silence and the bars fall instead of freezing on the last samples.
        if self.fresh == 0 {
            self.ring.iter_mut().for_each(|x| *x = 0.0);
        }
        self.fresh = 0;
        let mut re: Vec<f32> = (0..N).map(|i| self.ring[(self.pos + i) % N] * self.window[i]).collect();
        let mut im = vec![0f32; N];
        fft(&mut re, &mut im);
        let norm = 2.0 / (N as f32 * 0.5);
        let fall = (dt * 1.6).min(1.0);
        for (bar, &(a, z)) in self.bars.iter_mut().zip(&self.ranges) {
            let peak = (a..z).map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt() * norm).fold(0.0, f32::max);
            let db = 20.0 * peak.max(1e-7).log10();
            let v = ((db + 72.0) / 72.0).clamp(0.0, 1.0);
            *bar = if v > *bar { *bar + (v - *bar) * 0.6 } else { (*bar - fall).max(v) };
        }
        &self.bars
    }
}

/// A `pw-cat --record` reading float samples until stopped.
pub struct Capture {
    stop: Arc<AtomicBool>,
    child: Option<Child>,
    started: std::time::Instant,
    last: Arc<std::sync::atomic::AtomicU64>,
}

impl Capture {
    /// Records `channels` at 48 kHz from `target` (a sink's monitor when `sink`) and hands mono
    /// blocks of `block` frames to `on_block` on its own thread.
    pub fn start<F>(target: Option<&str>, sink: bool, channels: usize, block: usize, mut on_block: F) -> Option<Capture>
    where
        F: FnMut(&[f32]) + Send + 'static,
    {
        // pw-cat is always there (pw-record is only a link to it, missing in some builds).
        let mut cmd = crate::engine::pw("pw-cat");
        cmd.args(["--record", "--raw", "--format", "f32", "--rate", "48000", "--channels", &channels.to_string(), "--latency", "20ms"]);
        if let Some(t) = target {
            cmd.args(["--target", t]);
        }
        let props = if sink {
            "{ stream.capture.sink = true node.name = favor-sound-meter node.dont-reconnect = true }"
        } else {
            "{ node.name = favor-sound-meter }"
        };
        cmd.args(["-P", props, "-"]).stdout(Stdio::piped());
        // FAVOR_SOUND_LOG=<file>: what the capture says (diagnostics).
        if let Some(f) = std::env::var_os("FAVOR_SOUND_LOG").and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok()) {
            use std::io::Write;
            let mut f2 = f.try_clone().ok()?;
            let _ = writeln!(f2, "capture {:?} {:?}", target, cmd.get_args().collect::<Vec<_>>());
            cmd.stderr(f);
        }
        let mut child = cmd.spawn().ok()?;
        let mut out = child.stdout.take()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let started = std::time::Instant::now();
        let last = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let last_bg = last.clone();
        std::thread::spawn(move || {
            let mut bytes = vec![0u8; block * channels * 4];
            let mut mono = vec![0f32; block];
            while !stop_bg.load(Ordering::Relaxed) {
                if out.read_exact(&mut bytes).is_err() {
                    break;
                }
                for (i, m) in mono.iter_mut().enumerate() {
                    let mut acc = 0.0;
                    for c in 0..channels {
                        let o = (i * channels + c) * 4;
                        acc += f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
                    }
                    *m = acc / channels as f32;
                }
                on_block(&mono);
                last_bg.store(started.elapsed().as_millis() as u64 + 1, Ordering::Relaxed);
            }
        });
        Some(Capture { stop, child: Some(child), started, last })
    }

    /// Time since the last block (or since the start, before the first one). A sink's monitor
    /// delivers blocks all the time, silence included; when they stop the stream lost its
    /// target (the effects chain was rebuilt, a device left) and the capture should be restarted.
    pub fn idle(&self) -> std::time::Duration {
        let ms = self.last.load(Ordering::Relaxed);
        let since = if ms == 0 { 0 } else { ms - 1 };
        self.started.elapsed().saturating_sub(std::time::Duration::from_millis(since))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Level of a block on the meter's scale: 0..1 over −80..0 dBFS (peak).
pub fn level(block: &[f32]) -> f32 {
    let peak = block.iter().fold(0f32, |m, x| m.max(x.abs()));
    ((20.0 * peak.max(1e-8).log10() + 80.0) / 80.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_finds_a_sine() {
        let n = 1024;
        let mut re: Vec<f32> = (0..n).map(|i| (2.0 * std::f32::consts::PI * 64.0 * i as f32 / n as f32).sin()).collect();
        let mut im = vec![0.0; n];
        fft(&mut re, &mut im);
        let mag: Vec<f32> = (0..n / 2).map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt()).collect();
        let best = mag.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(k, _)| k);
        assert_eq!(best, Some(64));
    }

    #[test]
    fn analyzer_lights_the_bar_of_the_tone() {
        let mut a = Analyzer::new(48, 48000.0);
        let tone: Vec<f32> = (0..4096).map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48000.0).sin() * 0.5).collect();
        // The tone keeps coming, a block a frame, as from a capture.
        for _ in 0..6 {
            a.push(&tone);
            a.bars(0.03);
        }
        a.push(&tone);
        let bars = a.bars(0.03).to_vec();
        let top = bars.iter().enumerate().max_by(|x, y| x.1.total_cmp(y.1)).map(|(i, _)| i).unwrap_or(0);
        // 1 kHz sits about 55 % along a 25 Hz…20 kHz log scale.
        assert!((24..=29).contains(&top), "{top}");
        assert!(bars[top] > 0.8);
        assert!(bars[2] < 0.3);
    }

    #[test]
    fn level_scale() {
        assert_eq!(level(&[0.0; 8]), 0.0);
        assert!((level(&[1.0]) - 1.0).abs() < 1e-6);
        assert!((level(&[0.1]) - 0.75).abs() < 1e-3);
    }

    #[test]
    fn bars_fall_when_the_sound_stops() {
        let mut a = Analyzer::new(48, 48000.0);
        let tone: Vec<f32> = (0..4096).map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48000.0).sin() * 0.5).collect();
        for _ in 0..6 {
            a.push(&tone);
            a.bars(0.03);
        }
        let lit = a.bars.iter().cloned().fold(0.0, f32::max);
        // No samples for a second: every bar comes down.
        for _ in 0..33 {
            a.bars(0.03);
        }
        let after = a.bars.iter().cloned().fold(0.0, f32::max);
        assert!(lit > 0.5 && after < 0.05, "{lit} {after}");
    }
}
