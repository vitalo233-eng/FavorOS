//! PipeWire audio controls (`wpctl`, `pw-cli`, `pw-play`, `pw-record`).

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub struct AudioDevice {
    pub id: u32,
    pub node_name: String,
    pub description: String,
    pub is_default: bool,
    pub volume_pct: f32,
    pub muted: bool,
    /// Left-right balance in `-1.0..=1.0` (`0.0` = center).
    pub balance: f32,
    pub is_bluetooth: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioState {
    pub sinks: Vec<AudioDevice>,
    pub sources: Vec<AudioDevice>,
}

/// Parses `wpctl status` output into Audio Sinks and Sources.
pub fn parse_wpctl_status(raw: &str) -> AudioState {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TopSection {
        Other,
        Audio,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SubSection {
        None,
        Sinks,
        Sources,
    }

    let mut top = TopSection::Other;
    let mut sub = SubSection::None;
    let mut state = AudioState::default();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "Audio" {
            top = TopSection::Audio;
            sub = SubSection::None;
            continue;
        }
        if matches!(trimmed, "Video" | "Settings") {
            top = TopSection::Other;
            sub = SubSection::None;
            continue;
        }
        if top != TopSection::Audio {
            continue;
        }

        let clean = trimmed
            .trim_start_matches(['│', '├', '└', '─', ' '])
            .trim();

        if clean.starts_with("Sinks:") {
            sub = SubSection::Sinks;
            continue;
        }
        if clean.starts_with("Sources:") {
            sub = SubSection::Sources;
            continue;
        }
        if clean.ends_with(':') && !clean.contains('.') {
            sub = SubSection::None;
            continue;
        }

        if sub == SubSection::None || clean.is_empty() {
            continue;
        }

        if let Some(dev) = parse_wpctl_device_line(clean) {
            match sub {
                SubSection::Sinks => state.sinks.push(dev),
                SubSection::Sources => state.sources.push(dev),
                SubSection::None => {}
            }
        }
    }

    state
}

fn parse_wpctl_device_line(clean: &str) -> Option<AudioDevice> {
    let (is_default, rest) = if let Some(r) = clean.strip_prefix('*') {
        (true, r.trim_start())
    } else {
        (false, clean)
    };
    let (id_str, after_id) = rest.split_once('.')?;
    let id = id_str.trim().parse::<u32>().ok()?;
    let after_id = after_id.trim();

    let (desc, vol_pct, muted) = if let Some(bracket) = after_id.rfind('[') {
        let name = after_id[..bracket].trim();
        let meta = after_id[bracket + 1..].trim_end_matches(']');
        let muted = meta.contains("MUTED");
        let vol = meta
            .split_whitespace()
            .find_map(|tok| tok.parse::<f32>().ok())
            .map(|v| (v * 100.0).clamp(0.0, 150.0))
            .unwrap_or(100.0);
        (name, vol, muted)
    } else {
        (after_id, 100.0, false)
    };

    if desc.is_empty() {
        return None;
    }

    let low = desc.to_ascii_lowercase();
    let is_bluetooth = low.contains("bluez") || low.contains("bluetooth");
    Some(AudioDevice {
        id,
        node_name: String::new(),
        description: desc.to_string(),
        is_default,
        volume_pct: vol_pct.clamp(0.0, 100.0),
        muted,
        balance: 0.0,
        is_bluetooth,
    })
}

pub fn read_wpctl_status() -> Option<AudioState> {
    let out = Command::new("wpctl").arg("status").output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(parse_wpctl_status(&String::from_utf8_lossy(&out.stdout)))
}

pub fn read_target_volume(target: &str) -> Option<(f32, bool)> {
    let out = Command::new("wpctl").args(["get-volume", target]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    crate::hardware::parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout))
}

pub fn set_default_device(id: u32) -> bool {
    Command::new("wpctl")
        .args(["set-default", &id.to_string()])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn set_target_volume(target: &str, pct: f32) {
    let clamped = (pct / 100.0).clamp(0.0, 1.0);
    let _ = Command::new("wpctl")
        .args(["set-volume", target, &format!("{clamped:.2}")])
        .output();
}

pub fn set_target_mute(target: &str, mute: bool) {
    let _ = Command::new("wpctl")
        .args(["set-mute", target, if mute { "1" } else { "0" }])
        .output();
}

/// Computes stereo PipeWire channel gains `(left, right)` from master volume (`0..100`) and
/// balance (`-1.0` full left .. `0.0` center .. `1.0` full right).
pub fn balance_channel_volumes(volume_pct: f32, balance: f32) -> (f32, f32) {
    let base = (volume_pct / 100.0).clamp(0.0, 1.0);
    let bal = balance.clamp(-1.0, 1.0);
    let left_scale = if bal > 0.0 { 1.0 - bal } else { 1.0 };
    let right_scale = if bal < 0.0 { 1.0 + bal } else { 1.0 };
    // PipeWire channelVolumes uses cubic amplitude scaling.
    let l = (base * left_scale).powi(3);
    let r = (base * right_scale).powi(3);
    (l, r)
}

/// Computes balance (`-1.0..=1.0`) from PipeWire stereo `channelVolumes`.
pub fn balance_from_channel_volumes(left: f32, right: f32) -> f32 {
    let l = left.max(0.0).cbrt();
    let r = right.max(0.0).cbrt();
    let peak = l.max(r);
    if peak <= 0.001 {
        return 0.0;
    }
    if l < r {
        (1.0 - l / r).clamp(0.0, 1.0)
    } else {
        -(1.0 - r / l).clamp(0.0, 1.0)
    }
}

/// Applies stereo balance to a PipeWire sink node via `pw-cli set-param <id> Props`.
pub fn set_sink_balance(node_id: u32, volume_pct: f32, balance: f32) -> bool {
    let (l, r) = balance_channel_volumes(volume_pct, balance);
    let param = format!("{{ channelVolumes: [ {l:.4}, {r:.4} ] }}");
    Command::new("pw-cli")
        .args(["set-param", &node_id.to_string(), "Props", &param])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Builds a short pleasant stereo WAV chime (48 kHz, 16-bit PCM) in memory so sound testing
/// works without depending on external sound theme files.
pub fn generate_test_chime_wav() -> Vec<u8> {
    const RATE: u32 = 48_000;
    const CHANNELS: u16 = 2;
    let notes: [(f32, f32, f32); 2] = [(523.25, 0.0, 0.24), (659.25, 0.16, 0.48)];
    let total_samples = (RATE as f32 * 0.68) as usize;
    let data_bytes = (total_samples * 2 * CHANNELS as usize) as u32;

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&CHANNELS.to_le_bytes());
    buf.extend_from_slice(&RATE.to_le_bytes());
    buf.extend_from_slice(&(RATE * CHANNELS as u32 * 2).to_le_bytes());
    buf.extend_from_slice(&(CHANNELS * 2).to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());

    for i in 0..total_samples {
        let t = i as f32 / RATE as f32;
        let mut sample = 0.0f32;
        for (freq, start, dur) in notes {
            if t >= start && t < start + dur {
                let local = t - start;
                let env = (local / 0.015).min(1.0) * (1.0 - local / dur).powf(1.6);
                sample += (2.0 * std::f32::consts::PI * freq * local).sin() * env * 0.28;
            }
        }
        let s16 = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        let le = s16.to_le_bytes();
        buf.extend_from_slice(&le);
        buf.extend_from_slice(&le);
    }
    buf
}

/// Plays a short test chime through PipeWire (`pw-play`, fallback `paplay` / `aplay`).
pub fn play_test_sound() -> Result<(), String> {
    let path = std::env::temp_dir().join("favor-test-chime.wav");
    if !path.is_file() {
        std::fs::write(&path, generate_test_chime_wav()).map_err(|e| e.to_string())?;
    }
    for bin in ["pw-play", "paplay", "aplay"] {
        if let Ok(status) = Command::new(bin)
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            if status.success() {
                return Ok(());
            }
        }
    }
    Err("No audio player found (pw-play / paplay / aplay)".into())
}

/// Computes normalized RMS microphone level (`0.0..=1.0`) from little-endian 16-bit PCM bytes.
pub fn pcm_s16le_level(bytes: &[u8]) -> f32 {
    let count = bytes.len() / 2;
    if count == 0 {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for chunk in bytes.as_chunks::<2>().0 {
        let s = i16::from_le_bytes(*chunk) as f64 / 32768.0;
        sum_sq += s * s;
    }
    let rms = (sum_sq / count as f64).sqrt() as f32;
    // Gentle boost for voice mic visibility (speech RMS ~0.05..0.3).
    (rms * 3.2).clamp(0.0, 1.0)
}

/// Live microphone input level monitor backed by `pw-record`. Drops and stops cleanly when closed.
pub struct InputLevelMonitor {
    stop: Arc<AtomicBool>,
    child: Option<Child>,
}

impl InputLevelMonitor {
    pub fn start<F>(mut on_level: F) -> Option<Self>
    where
        F: FnMut(f32) + Send + 'static,
    {
        let mut child = Command::new("pw-record")
            .args(["--format", "s16", "--rate", "16000", "--channels", "1", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .or_else(|_| {
                Command::new("pw-cat")
                    .args(["--record", "--raw", "--format", "s16", "--rate", "16000", "--channels", "1", "-"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
            })
            .ok()?;

        let mut stdout = child.stdout.take()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();

        std::thread::spawn(move || {
            // 16000 Hz * 2 bytes * 0.05 s = 1600 bytes per 50 ms frame (~20 Hz UI updates).
            let mut buf = [0u8; 1600];
            let mut smooth = 0.0f32;
            while !stop_bg.load(Ordering::Relaxed) {
                match stdout.read_exact(&mut buf) {
                    Ok(()) => {
                        let raw = pcm_s16le_level(&buf);
                        smooth = if raw > smooth { raw } else { smooth * 0.72 + raw * 0.28 };
                        on_level(smooth);
                    }
                    Err(_) => break,
                }
            }
            on_level(0.0);
        });

        Some(Self { stop, child: Some(child) })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for InputLevelMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_WPCTL: &str = "\
PipeWire 'pipewire-0' [1.0.5, user@favor, cookie:1234]
 └─ Clients:
        32. WirePlumber                         [1.0.5, user@favor, pid:421]

Audio
 ├─ Devices:
 │      42. Built-in Audio                      [alsa]
 │      58. WH-1000XM5                          [bluez5]
 │
 ├─ Sinks:
 │  *   47. Built-in Audio Analog Stereo        [vol: 0.75]
 │      61. WH-1000XM5 Bluetooth Headphones     [vol: 0.80 MUTED]
 │      65. HDMI / DisplayPort Output           [vol: 1.00]
 │
 ├─ Sources:
 │  *   48. Built-in Audio Digital Microphone   [vol: 0.65]
 │      62. WH-1000XM5 Handsfree                [vol: 0.50]
 │
 ├─ Filters:
 └─ Streams:

Video
 ├─ Devices:
 └─ Sinks:
";

    #[test]
    fn parses_wpctl_status_sinks_and_sources() {
        let st = parse_wpctl_status(SAMPLE_WPCTL);
        assert_eq!(st.sinks.len(), 3);
        assert_eq!(st.sinks[0].id, 47);
        assert!(st.sinks[0].is_default);
        assert_eq!(st.sinks[0].description, "Built-in Audio Analog Stereo");
        assert!((st.sinks[0].volume_pct - 75.0).abs() < 0.1);
        assert!(!st.sinks[0].muted);

        assert_eq!(st.sinks[1].id, 61);
        assert!(!st.sinks[1].is_default);
        assert!(st.sinks[1].muted);
        assert!(st.sinks[1].is_bluetooth);

        assert_eq!(st.sources.len(), 2);
        assert_eq!(st.sources[0].id, 48);
        assert!(st.sources[0].is_default);
        assert_eq!(st.sources[1].id, 62);
        assert!((st.sources[1].volume_pct - 50.0).abs() < 0.1);
    }

    #[test]
    fn balance_conversion_roundtrips() {
        let (l, r) = balance_channel_volumes(80.0, 0.0);
        assert!((l - r).abs() < 1e-5);
        assert!(balance_from_channel_volumes(l, r).abs() < 0.01);

        let (l, r) = balance_channel_volumes(80.0, 0.5);
        assert!(r > l);
        assert!((balance_from_channel_volumes(l, r) - 0.5).abs() < 0.02);

        let (l, r) = balance_channel_volumes(80.0, -0.5);
        assert!(l > r);
        assert!((balance_from_channel_volumes(l, r) + 0.5).abs() < 0.02);
    }

    #[test]
    fn pcm_level_and_wav_header() {
        assert_eq!(pcm_s16le_level(&[0u8; 64]), 0.0);
        let loud: Vec<u8> = [16000i16; 32].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert!(pcm_s16le_level(&loud) > 0.9);
        let wav = generate_test_chime_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
    }
}
