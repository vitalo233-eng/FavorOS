//! Audio for Favor Game Bar via PipeWire: system volume, microphone mute and per-app volume
//! (`wpctl`, streams listed with `pw-dump`). Everything runs on a worker thread ([`spawn`]) so
//! dragging a slider never blocks the UI.

use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioState {
    pub master_volume_percent: u8,
    pub master_muted: bool,
    pub mic_muted: bool,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            master_volume_percent: 80,
            master_muted: false,
            mic_muted: false,
        }
    }
}

/// Parses `wpctl get-volume` output such as `Volume: 0.75` or `Volume: 0.50 [MUTED]`.
pub fn parse_wpctl_volume(output: &str) -> Option<(u8, bool)> {
    let muted = output.contains("[MUTED]");
    let num_str = output
        .split_whitespace()
        .find(|tok| tok.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let val: f32 = num_str.parse().ok()?;
    let pct = (val * 100.0).round().clamp(0.0, 150.0) as u8;
    Some((pct, muted))
}

/// Reads current default sink & source levels from WirePlumber (`wpctl`).
pub fn read_audio_state() -> AudioState {
    let mut state = AudioState::default();
    if let Ok(out) = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some((pct, muted)) = parse_wpctl_volume(&text) {
                state.master_volume_percent = pct.min(100);
                state.master_muted = muted;
            }
        }
    }
    if let Ok(out) = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SOURCE@"])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some((_, muted)) = parse_wpctl_volume(&text) {
                state.mic_muted = muted;
            }
        }
    }
    state
}

/// Sets default audio sink volume (0..=100%).
pub fn set_master_volume(percent: u8) -> Result<(), String> {
    let clamped = percent.min(100);
    let arg = format!("{clamped}%");
    let status = Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &arg])
        .status()
        .map_err(|e| format!("wpctl failed: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wpctl set-volume exited with {status}"))
    }
}

/// Sets default microphone mute state.
pub fn set_mic_muted(muted: bool) -> Result<(), String> {
    let flag = if muted { "1" } else { "0" };
    let status = Command::new("wpctl")
        .args(["set-mute", "@DEFAULT_AUDIO_SOURCE@", flag])
        .status()
        .map_err(|e| format!("wpctl failed: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wpctl set-mute exited with {status}"))
    }
}

/// An application playing sound.
#[derive(Debug, Clone, PartialEq)]
pub struct AppStream {
    pub id: u32,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
}

/// Playback streams from `pw-dump` JSON (`Stream/Output/Audio` nodes), without volumes.
pub fn parse_pw_dump_streams(json: &str) -> Vec<(u32, String)> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if item.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(props) = item.get("info").and_then(|i| i.get("props")) else { continue };
        if props.get("media.class").and_then(|v| v.as_str()) != Some("Stream/Output/Audio") {
            continue;
        }
        // The sound effects' own stream (favor-soundd) is not a program.
        if props.get("node.name").and_then(|v| v.as_str()).is_some_and(|n| n.starts_with("favor-fx-")) {
            continue;
        }
        let Some(id) = item.get("id").and_then(|v| v.as_u64()) else { continue };
        let name = ["application.name", "application.process.binary", "node.description", "node.name"]
            .iter()
            .find_map(|k| props.get(*k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
            .unwrap_or("?")
            .to_string();
        out.push((id as u32, name));
    }
    out
}

fn wpctl_volume(target: &str) -> Option<(f32, bool)> {
    let out = Command::new("wpctl").args(["get-volume", target]).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let (pct, muted) = parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout))?;
    Some((f32::from(pct) / 100.0, muted))
}

/// Playing applications with their volumes.
pub fn list_streams() -> Vec<AppStream> {
    let Ok(out) = Command::new("pw-dump").stderr(Stdio::null()).output() else { return Vec::new() };
    parse_pw_dump_streams(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .filter_map(|(id, name)| {
            let (volume, muted) = wpctl_volume(&id.to_string())?;
            Some(AppStream { id, name, volume, muted })
        })
        .collect()
}

/// Commands for the audio worker.
#[derive(Debug, Clone)]
pub enum AudioCmd {
    Refresh,
    SetMaster(f32),
    SetMic(bool),
    SetStream(u32, f32),
}

/// What the worker reports after a refresh.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioSnapshot {
    pub state: AudioState,
    pub streams: Vec<AppStream>,
}

/// Starts the audio worker: volume changes are coalesced (only the newest slider value of a
/// burst is applied); `Refresh` sends an [`AudioSnapshot`].
pub fn spawn(events: Sender<AudioSnapshot>, wake: Arc<dyn Fn() + Send + Sync>) -> Sender<AudioCmd> {
    let (tx, rx): (Sender<AudioCmd>, Receiver<AudioCmd>) = mpsc::channel();
    let _ = std::thread::Builder::new().name("gamebar-audio".into()).spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut cmds = vec![first];
            cmds.extend(rx.try_iter());
            let mut master = None;
            let mut mic = None;
            let mut streams: Vec<(u32, f32)> = Vec::new();
            let mut refresh = false;
            for c in cmds {
                match c {
                    AudioCmd::Refresh => refresh = true,
                    AudioCmd::SetMaster(v) => master = Some(v),
                    AudioCmd::SetMic(m) => mic = Some(m),
                    AudioCmd::SetStream(id, v) => {
                        streams.retain(|(i, _)| *i != id);
                        streams.push((id, v));
                    }
                }
            }
            if let Some(v) = master {
                let _ = set_master_volume((v.clamp(0.0, 1.0) * 100.0).round() as u8);
            }
            if let Some(m) = mic {
                let _ = set_mic_muted(m);
            }
            for (id, v) in streams {
                let _ = Command::new("wpctl")
                    .args(["set-volume", &id.to_string(), &format!("{:.2}", v.clamp(0.0, 1.0))])
                    .stderr(Stdio::null())
                    .status();
            }
            if refresh {
                let snap = AudioSnapshot { state: read_audio_state(), streams: list_streams() };
                if events.send(snap).is_err() {
                    return;
                }
                wake();
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_playback_streams_from_pw_dump() {
        let json = r#"[
            {"id": 30, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Audio/Sink", "node.name": "speakers"}}},
            {"id": 81, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Stream/Output/Audio", "application.name": "Forza Horizon 5"}}},
            {"id": 82, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Stream/Output/Audio", "node.name": "firefox"}}},
            {"id": 83, "type": "PipeWire:Interface:Link", "info": {}}
        ]"#;
        assert_eq!(parse_pw_dump_streams(json), vec![(81, "Forza Horizon 5".to_string()), (82, "firefox".to_string())]);
        assert!(parse_pw_dump_streams("garbage").is_empty());
    }

    #[test]
    fn parses_wpctl_volume_outputs() {
        assert_eq!(parse_wpctl_volume("Volume: 0.80\n"), Some((80, false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.42 [MUTED]\n"),
            Some((42, true))
        );
        assert_eq!(parse_wpctl_volume("invalid"), None);
    }
}
