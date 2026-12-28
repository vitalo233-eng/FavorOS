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
    // /run, not /tmp: only root writes there, nobody can leave a link at this name.
    let path = std::path::Path::new("/run").join(format!("favor-test-chime-{}.wav", unsafe { libc::getuid() }));
    let path = if std::fs::metadata("/run").map(|m| !m.permissions().readonly()).unwrap_or(false) && unsafe { libc::getuid() } == 0 {
        path
    } else {
        std::env::temp_dir().join(format!("favor-test-chime-{}.wav", std::process::id()))
    };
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

/// Audio outputs of a sound card that its current profile does not offer, e.g. the monitors'
/// HDMI/DP audio while the card plays on its analog jack: a card plays on one profile at a time,
/// so these are reached by switching the profile ([`switch_to_output`]).
#[derive(Debug, Clone, PartialEq)]
pub struct OtherOutput {
    /// PipeWire device (sound card) id.
    pub device: u32,
    /// Profile index that plays on this output.
    pub profile: u32,
    /// Monitor name from its ELD (e.g. `P27FBB-RGGL`), else the port's description.
    pub name: String,
}

/// Outputs from [`pw_outputs`]: names for the current sinks and the other profiles' outputs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PwOutputs {
    /// Sink node id → monitor name, for sinks that play on a monitor.
    pub sink_names: Vec<(u32, String)>,
    pub others: Vec<OtherOutput>,
}

/// Reads [`PwOutputs`] from `pw-dump`.
pub fn pw_outputs() -> Option<PwOutputs> {
    Some(parse_pw_outputs(&pw_dump()?))
}

/// The whole PipeWire graph as `pw-dump` prints it.
pub fn pw_dump() -> Option<serde_json::Value> {
    let out = Command::new("pw-dump").output().ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

/// A program's sound going to the speakers (one PipeWire stream).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AudioStream {
    pub id: u32,
    /// `application.name`: what the program calls itself ("Firefox", "WEBRTC VoiceEngine").
    pub app: String,
    /// `application.process.binary`, `application.id`, a Flatpak's id: names to find the
    /// program's menu entry by.
    pub names: Vec<String>,
    pub pid: Option<u32>,
    /// The mixer's volume for this stream, 0..=150 on the same scale as `wpctl`.
    pub volume_pct: f32,
    pub muted: bool,
}

/// Playback streams of programs (`Stream/Output/Audio`), FavorOS's own helpers left out.
pub fn parse_streams(dump: &serde_json::Value) -> Vec<AudioStream> {
    use serde_json::Value;
    let Some(objs) = dump.as_array() else { return Vec::new() };
    let mut res = Vec::new();
    for o in objs {
        let info = &o["info"];
        let props = &info["props"];
        let s = |k: &str| props.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        if s("media.class") != "Stream/Output/Audio" {
            continue;
        }
        let Some(id) = o.get("id").and_then(Value::as_u64) else { continue };
        let node = s("node.name");
        // The system's own sounds (notifications, speech, the wallpaper's audio) name their
        // stream «favor-…» and are not programs; FavorOS programs that play (the Media Player)
        // are listed like any other.
        if node.starts_with("favor-") {
            continue;
        }
        let mut names = Vec::new();
        for k in ["pipewire.access.portal.app_id", "application.id", "application.process.binary", "application.icon-name"] {
            let v = s(k);
            if !v.is_empty() && !names.contains(&v) {
                names.push(v);
            }
        }
        let pid = props
            .get("application.process.id")
            .or_else(|| props.get("pipewire.sec.pid"))
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|t| t.parse().ok())))
            .map(|p| p as u32);
        let (mut volume_pct, mut muted) = (100.0, false);
        if let Some(p) = info["params"]["Props"].as_array().and_then(|a| a.iter().find(|x| x.get("channelVolumes").is_some())) {
            let max = p["channelVolumes"].as_array().map(|a| a.iter().filter_map(Value::as_f64).fold(0.0, f64::max)).unwrap_or(1.0);
            // The mixer keeps linear gain; sliders show the cubic scale `wpctl` uses.
            volume_pct = (max.cbrt() * 100.0) as f32;
            muted = p.get("mute").and_then(Value::as_bool).unwrap_or(false);
        }
        let mut app = s("application.name");
        if app.is_empty() {
            app = s("media.name");
        }
        res.push(AudioStream { id: id as u32, app, names, pid, volume_pct, muted });
    }
    res
}

/// Sets the volume of program streams, 0..=150 (cubic, as `wpctl`).
pub fn set_streams_volume(ids: &[u32], pct: f32) {
    let v = format!("{:.3}", (pct / 100.0).clamp(0.0, 1.5));
    for id in ids {
        let _ = Command::new("wpctl").args(["set-volume", &id.to_string(), &v]).output();
    }
}

pub fn set_streams_mute(ids: &[u32], mute: bool) {
    for id in ids {
        let _ = Command::new("wpctl").args(["set-mute", &id.to_string(), if mute { "1" } else { "0" }]).output();
    }
}

/// `info` of a route: `[n, key, value, key, value, ...]`.
fn route_info<'a>(route: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    let info = route.get("info")?.as_array()?;
    info.iter()
        .skip(1)
        .collect::<Vec<_>>()
        .chunks(2)
        .find(|kv| kv.len() == 2 && kv[0].as_str() == Some(key))
        .and_then(|kv| kv[1].as_str())
}

pub fn parse_pw_outputs(dump: &serde_json::Value) -> PwOutputs {
    use serde_json::Value;
    let mut res = PwOutputs::default();
    let Some(objs) = dump.as_array() else { return res };
    let num = |v: &Value| v.as_u64().map(|n| n as u32);
    for dev in objs {
        if !dev.get("type").and_then(Value::as_str).is_some_and(|t| t.ends_with(":Device")) {
            continue;
        }
        let props = &dev["info"]["props"];
        if props.get("media.class").and_then(Value::as_str) != Some("Audio/Device")
            || props.get("device.api").and_then(Value::as_str) != Some("alsa")
        {
            continue;
        }
        let Some(dev_id) = dev.get("id").and_then(num) else { continue };
        let params = &dev["info"]["params"];
        let Some(active) = params["Profile"].get(0).and_then(|p| p.get("index")).and_then(num) else {
            continue;
        };
        let profiles: Vec<(u32, String, u64, bool)> = params["EnumProfile"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        Some((
                            num(p.get("index")?)?,
                            p.get("name")?.as_str()?.to_string(),
                            p.get("priority").and_then(Value::as_u64).unwrap_or(0),
                            p.get("available").and_then(Value::as_str) != Some("no"),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let active_name = profiles.iter().find(|p| p.0 == active).map(|p| p.1.clone()).unwrap_or_default();
        // Keep the microphone the card records from now (`...+input:analog-stereo`).
        let active_input = active_name.split('+').find(|p| p.starts_with("input:")).map(str::to_string);

        // Monitor names of the outputs playing now.
        for route in params["Route"].as_array().into_iter().flatten() {
            if route.get("direction").and_then(Value::as_str) != Some("Output") {
                continue;
            }
            let (Some(name), Some(card_dev)) =
                (route_info(route, "device.product.name"), route.get("device").and_then(num))
            else {
                continue;
            };
            for node in objs {
                let np = &node["info"]["props"];
                if np.get("media.class").and_then(Value::as_str) == Some("Audio/Sink")
                    && np.get("device.id").and_then(num) == Some(dev_id)
                    && np.get("card.profile.device").and_then(num) == Some(card_dev)
                {
                    if let Some(id) = node.get("id").and_then(num) {
                        res.sink_names.push((id, name.to_string()));
                    }
                }
            }
        }

        for route in params["EnumRoute"].as_array().into_iter().flatten() {
            if route.get("direction").and_then(Value::as_str) != Some("Output")
                || route.get("available").and_then(Value::as_str) != Some("yes")
            {
                continue;
            }
            let on: Vec<u32> = route["profiles"].as_array().into_iter().flatten().filter_map(num).collect();
            if on.contains(&active) {
                continue;
            }
            // The profile for this output: stereo before surround (priority), keeping the input.
            let best = profiles
                .iter()
                .filter(|p| on.contains(&p.0) && p.3)
                .max_by_key(|p| {
                    let keeps_input = match &active_input {
                        Some(i) => p.1.split('+').any(|x| x == i),
                        None => !p.1.contains("input:"),
                    };
                    (keeps_input, p.2)
                });
            let Some(best) = best else { continue };
            let name = route_info(route, "device.product.name")
                .or_else(|| route.get("description").and_then(Value::as_str))
                .unwrap_or("HDMI / DisplayPort")
                .to_string();
            res.others.push(OtherOutput { device: dev_id, profile: best.0, name });
        }
    }
    res
}

/// Device-list id of an [`OtherOutput`] (high bit set, then device and profile), so it can sit
/// in one list with the sinks (PipeWire ids are far below 2^31).
pub fn other_output_id(o: &OtherOutput) -> u32 {
    0x8000_0000 | ((o.device & 0x7f_ffff) << 8) | (o.profile & 0xff)
}

/// The [`OtherOutput`] an id from [`other_output_id`] stands for; `None` for a sink id.
pub fn decode_other_output(id: u32) -> Option<OtherOutput> {
    (id & 0x8000_0000 != 0).then(|| OtherOutput {
        device: (id >> 8) & 0x7f_ffff,
        profile: id & 0xff,
        name: String::new(),
    })
}

/// Makes `id` the default output: a sink, or an [`other_output_id`] (switches the card profile).
pub fn select_output(id: u32) -> bool {
    match decode_other_output(id) {
        Some(o) => switch_to_output(&o),
        None => set_default_device(id),
    }
}

/// Adds the monitors' names and the other profiles' outputs to `state.sinks`.
pub fn add_monitor_outputs(state: &mut AudioState) {
    let Some(o) = pw_outputs() else { return };
    add_outputs(state, o);
}

/// [`add_monitor_outputs`] with a graph already read.
pub fn add_outputs(state: &mut AudioState, o: PwOutputs) {
    for (id, name) in o.sink_names {
        if let Some(s) = state.sinks.iter_mut().find(|s| s.id == id) {
            s.description = name;
        }
    }
    for x in o.others {
        state.sinks.push(AudioDevice {
            id: other_output_id(&x),
            node_name: String::new(),
            description: x.name,
            is_default: false,
            volume_pct: 100.0,
            muted: false,
            balance: 0.0,
            is_bluetooth: false,
        });
    }
}

/// Switches the card to the output's profile and makes its sink the default output.
pub fn switch_to_output(out: &OtherOutput) -> bool {
    let ok = Command::new("wpctl")
        .args(["set-profile", &out.device.to_string(), &out.profile.to_string()])
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        return false;
    }
    // The new sink appears a moment later.
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let Ok(o) = Command::new("pw-dump").output() else { continue };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&o.stdout) else { continue };
        let sink = v.as_array().into_iter().flatten().find(|n| {
            let p = &n["info"]["props"];
            p.get("media.class").and_then(|c| c.as_str()) == Some("Audio/Sink")
                && p.get("device.id").and_then(|d| d.as_u64()) == Some(out.device as u64)
        });
        if let Some(id) = sink.and_then(|n| n.get("id")).and_then(|i| i.as_u64()) {
            return set_default_device(id as u32);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_streams_from_the_graph() {
        let dump: serde_json::Value = serde_json::json!([
            {"id": 65, "type": "PipeWire:Interface:Node", "info": {"state": "running",
                "props": {"media.class": "Stream/Output/Audio", "application.name": "Firefox",
                    "application.process.binary": "firefox", "application.process.id": 4242, "node.name": "Firefox"},
                "params": {"Props": [{"volume": 1.0}, {"channelVolumes": [0.125, 0.064], "mute": true}]}}},
            {"id": 80, "type": "PipeWire:Interface:Node", "info": {
                "props": {"media.class": "Stream/Input/Audio", "application.name": "pw-cat", "node.name": "favor-wallpaper-audio"}}},
            {"id": 81, "type": "PipeWire:Interface:Node", "info": {
                "props": {"media.class": "Stream/Output/Audio", "application.name": "favor-notifyd", "node.name": "favor-notify-sound"}}},
            {"id": 90, "type": "PipeWire:Interface:Node", "info": {
                "props": {"media.class": "Stream/Output/Audio", "media.name": "Voice", "pipewire.access.portal.app_id": "com.discordapp.Discord"}}},
            {"id": 95, "type": "PipeWire:Interface:Node", "info": {
                "props": {"media.class": "Stream/Output/Audio", "application.name": "FavorOS Media",
                    "application.process.binary": "favor-media", "node.name": "FavorOS Media"}}}
        ]);
        let s = parse_streams(&dump);
        assert_eq!(s.len(), 3);
        assert_eq!(s[2].names, vec!["favor-media".to_string()]);
        assert_eq!((s[0].id, s[0].app.as_str(), s[0].pid), (65, "Firefox", Some(4242)));
        assert_eq!(s[0].names, vec!["firefox".to_string()]);
        assert!((s[0].volume_pct - 50.0).abs() < 0.1 && s[0].muted);
        assert_eq!((s[1].app.as_str(), s[1].names[0].as_str(), s[1].volume_pct), ("Voice", "com.discordapp.Discord", 100.0));
    }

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
    fn lists_monitor_outputs_of_other_profiles() {
        let dump: serde_json::Value =
            serde_json::from_str(include_str!("testdata-pw-dump-intel-hdmi.json")).unwrap();
        let o = parse_pw_outputs(&dump);
        // Analog jack plays now; both monitors (HDMI/DP) are behind other profiles that keep
        // the analog microphone.
        assert!(o.sink_names.is_empty());
        let names: Vec<_> = o.others.iter().map(|x| (x.name.as_str(), x.profile)).collect();
        assert_eq!(names, [("P27FBB-RGGL", 3), ("PHL27E1N1100A", 5)]);
        assert!(o.others.iter().all(|x| x.device == 53));
        let id = other_output_id(&o.others[1]);
        let back = decode_other_output(id).unwrap();
        assert_eq!((back.device, back.profile), (53, 5));
        assert!(decode_other_output(64).is_none());
    }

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
