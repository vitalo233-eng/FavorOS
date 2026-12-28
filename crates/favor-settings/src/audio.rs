//! «Sound» page backend: PipeWire device enumeration (`pw-dump` JSON with `wpctl status`
//! fallback), volume/mute/balance control, stereo test chime (`pw-play`), and live
//! microphone input level meter (`pw-record`, active only while the Sound page is open).

use crate::SettingsWindow;
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use favor_sys::audio::{self, AudioDevice, AudioState, InputLevelMonitor};

pub const SOUND_PAGE: i32 = 6;

/// Parses `pw-dump` JSON into PipeWire audio sinks and sources with default selection,
/// volume, mute, balance, and Bluetooth hints.
pub fn parse_pw_dump(json: &str) -> Result<AudioState, String> {
    let items: Vec<Value> = serde_json::from_str(json.trim()).map_err(|e| e.to_string())?;

    let mut default_sink_name: Option<String> = None;
    let mut default_source_name: Option<String> = None;

    for obj in &items {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Metadata") {
            continue;
        }
        let is_default_meta = obj
            .pointer("/props/metadata.name")
            .and_then(Value::as_str)
            == Some("default");
        if !is_default_meta {
            continue;
        }
        if let Some(entries) = obj.get("metadata").and_then(Value::as_array) {
            for e in entries {
                let key = e.get("key").and_then(Value::as_str).unwrap_or("");
                let name = e
                    .pointer("/value/name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                match key {
                    "default.audio.sink" => default_sink_name = name,
                    "default.audio.source" => default_source_name = name,
                    _ => {}
                }
            }
        }
    }

    let mut state = AudioState::default();

    for obj in &items {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(id) = obj.get("id").and_then(Value::as_u64).map(|v| v as u32) else {
            continue;
        };
        let Some(props) = obj.pointer("/info/props") else {
            continue;
        };
        let media_class = props.get("media.class").and_then(Value::as_str).unwrap_or("");
        let is_sink = media_class == "Audio/Sink";
        let is_source = media_class == "Audio/Source" || media_class == "Audio/Source/Virtual";
        if !is_sink && !is_source {
            continue;
        }
        // Sound effects (favor-soundd's smart filters) sit in front of a device, they are not one.
        let node_name = props.get("node.name").and_then(Value::as_str).unwrap_or("");
        if node_name.starts_with("favor-fx-") || props.get("filter.smart").and_then(Value::as_bool) == Some(true) {
            continue;
        }

        let node_name = props
            .get("node.name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if is_source && node_name.ends_with(".monitor") {
            continue;
        }

        let description = props
            .get("node.description")
            .or_else(|| props.get("node.nick"))
            .or_else(|| props.get("device.description"))
            .or_else(|| props.get("node.name"))
            .and_then(Value::as_str)
            .unwrap_or("Audio Device")
            .trim()
            .to_string();

        let api = props
            .get("device.api")
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_bluetooth = api.eq_ignore_ascii_case("bluez5")
            || node_name.starts_with("bluez_")
            || description.to_ascii_lowercase().contains("bluetooth");

        let (volume_pct, muted, balance) = parse_node_props_params(obj);

        let is_default = if is_sink {
            default_sink_name.as_deref() == Some(node_name.as_str())
        } else {
            default_source_name.as_deref() == Some(node_name.as_str())
        };

        let dev = AudioDevice {
            id,
            node_name,
            description,
            is_default,
            volume_pct,
            muted,
            balance,
            is_bluetooth,
        };
        if is_sink {
            state.sinks.push(dev);
        } else {
            state.sources.push(dev);
        }
    }

    // If PipeWire default metadata wasn't present, fall back to first device as active.
    if !state.sinks.is_empty() && !state.sinks.iter().any(|d| d.is_default) {
        state.sinks[0].is_default = true;
    }
    if !state.sources.is_empty() && !state.sources.iter().any(|d| d.is_default) {
        state.sources[0].is_default = true;
    }

    Ok(state)
}

fn parse_node_props_params(obj: &Value) -> (f32, bool, f32) {
    let mut vol_pct = 100.0f32;
    let mut muted = false;
    let mut balance = 0.0f32;

    let Some(arr) = obj.pointer("/info/params/Props").and_then(Value::as_array) else {
        return (vol_pct, muted, balance);
    };
    for p in arr {
        if let Some(m) = p.get("mute").and_then(Value::as_bool) {
            muted = m;
        }
        if let Some(ch) = p.get("channelVolumes").and_then(Value::as_array) {
            let vals: Vec<f32> = ch
                .iter()
                .filter_map(|v| v.as_f64().map(|f| f as f32))
                .collect();
            if !vals.is_empty() {
                let peak = vals.iter().copied().fold(0.0f32, f32::max);
                vol_pct = (peak.cbrt() * 100.0).clamp(0.0, 100.0);
                if vals.len() >= 2 {
                    balance = audio::balance_from_channel_volumes(vals[0], vals[1]);
                }
            }
        } else if let Some(v) = p.get("volume").and_then(Value::as_f64) {
            vol_pct = ((v as f32).cbrt() * 100.0).clamp(0.0, 100.0);
        }
    }
    (vol_pct, muted, balance)
}

/// Probes live PipeWire sinks, sources, volumes, and balance.
pub fn probe_audio() -> AudioState {
    let mut state = Command::new("pw-dump")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_pw_dump(&String::from_utf8_lossy(&o.stdout)).ok())
        .filter(|st| !st.sinks.is_empty() || !st.sources.is_empty())
        .or_else(audio::read_wpctl_status)
        .unwrap_or_default();
    // Monitors' HDMI/DP audio by monitor name, also behind other sound card profiles.
    audio::add_monitor_outputs(&mut state);

    if let Some((vol, muted)) = audio::read_target_volume("@DEFAULT_AUDIO_SINK@") {
        if let Some(d) = state.sinks.iter_mut().find(|d| d.is_default) {
            d.volume_pct = vol;
            d.muted = muted;
        }
    }
    if let Some((vol, muted)) = audio::read_target_volume("@DEFAULT_AUDIO_SOURCE@") {
        if let Some(d) = state.sources.iter_mut().find(|d| d.is_default) {
            d.volume_pct = vol;
            d.muted = muted;
        }
    }
    state
}

fn device_label(d: &AudioDevice) -> SharedString {
    if d.is_bluetooth && !d.description.to_ascii_lowercase().contains("bluetooth") {
        format!("{} (Bluetooth)", d.description).into()
    } else {
        d.description.as_str().into()
    }
}

struct SharedAudio {
    state: Mutex<AudioState>,
    busy: AtomicBool,
}

struct LiveMonitor {
    monitor: Option<InputLevelMonitor>,
    was_open: bool,
    _timer: slint::Timer,
}

fn apply_audio(ui: &SettingsWindow, shared: &SharedAudio, new_state: AudioState) {
    let has_out = !new_state.sinks.is_empty();
    let has_in = !new_state.sources.is_empty();
    ui.set_has_audio(has_out || has_in);

    let out_names: Vec<SharedString> = new_state.sinks.iter().map(device_label).collect();
    let out_idx = new_state
        .sinks
        .iter()
        .position(|d| d.is_default)
        .unwrap_or(0);
    ui.set_audio_outputs(ModelRc::new(VecModel::from(out_names)));
    ui.set_audio_output_index(if has_out { out_idx as i32 } else { -1 });
    if let Some(sink) = new_state.sinks.get(out_idx) {
        ui.set_volume(sink.volume_pct);
        ui.set_muted(sink.muted);
        ui.set_audio_balance(sink.balance);
    }

    let in_names: Vec<SharedString> = new_state.sources.iter().map(device_label).collect();
    let in_idx = new_state
        .sources
        .iter()
        .position(|d| d.is_default)
        .unwrap_or(0);
    ui.set_audio_inputs(ModelRc::new(VecModel::from(in_names)));
    ui.set_audio_input_index(if has_in { in_idx as i32 } else { -1 });
    if let Some(src) = new_state.sources.get(in_idx) {
        ui.set_input_volume(src.volume_pct);
        ui.set_input_muted(src.muted);
    }

    if let Ok(mut guard) = shared.state.lock() {
        *guard = new_state;
    }
}

fn refresh_async(ui: &SettingsWindow, shared: &Arc<SharedAudio>) {
    if shared.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let weak = ui.as_weak();
    let shared2 = shared.clone();
    std::thread::spawn(move || {
        let probed = probe_audio();
        let _ = slint::invoke_from_event_loop(move || {
            shared2.busy.store(false, Ordering::Release);
            if let Some(ui) = weak.upgrade() {
                apply_audio(&ui, &shared2, probed);
            }
        });
    });
}

pub fn wire(ui: &SettingsWindow) {
    let shared = Arc::new(SharedAudio {
        state: Mutex::new(AudioState::default()),
        busy: AtomicBool::new(false),
    });

    refresh_async(ui, &shared);

    // Output device selection
    {
        let weak = ui.as_weak();
        let sh = shared.clone();
        ui.on_audio_output_selected(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let id = sh
                .state
                .lock()
                .ok()
                .and_then(|s| s.sinks.get(idx as usize).map(|d| d.id));
            if let Some(id) = id {
                let weak2 = ui.as_weak();
                let sh2 = sh.clone();
                std::thread::spawn(move || {
                    audio::select_output(id);
                    let probed = probe_audio();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak2.upgrade() {
                            apply_audio(&ui, &sh2, probed);
                        }
                    });
                });
            }
        });
    }

    // Output volume, mute, balance
    {
        let sh = shared.clone();
        let weak = ui.as_weak();
        ui.on_volume_changed(move |v| {
            let bal = weak.upgrade().map(|u| u.get_audio_balance()).unwrap_or(0.0);
            let sink_id = sh
                .state
                .lock()
                .ok()
                .and_then(|s| s.sinks.iter().find(|d| d.is_default).map(|d| d.id));
            std::thread::spawn(move || {
                if bal.abs() > 0.02 {
                    if let Some(id) = sink_id {
                        audio::set_sink_balance(id, v, bal);
                        return;
                    }
                }
                audio::set_target_volume("@DEFAULT_AUDIO_SINK@", v);
            });
        });
    }
    ui.on_mute_changed(|muted| {
        std::thread::spawn(move || audio::set_target_mute("@DEFAULT_AUDIO_SINK@", muted));
    });
    {
        let sh = shared.clone();
        let weak = ui.as_weak();
        ui.on_audio_balance_changed(move |bal| {
            let vol = weak.upgrade().map(|u| u.get_volume()).unwrap_or(75.0);
            let sink_id = sh
                .state
                .lock()
                .ok()
                .and_then(|s| s.sinks.iter().find(|d| d.is_default).map(|d| d.id));
            if let Some(id) = sink_id {
                std::thread::spawn(move || {
                    audio::set_sink_balance(id, vol, bal);
                });
            }
        });
    }

    // Test sound chime
    {
        let weak = ui.as_weak();
        ui.on_audio_test(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_audio_testing(true);
            ui.set_audio_message(SharedString::new());
            let weak2 = ui.as_weak();
            std::thread::spawn(move || {
                let res = audio::play_test_sound();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak2.upgrade() {
                        ui.set_audio_testing(false);
                        if let Err(e) = res {
                            ui.set_audio_message(e.into());
                        }
                    }
                });
            });
        });
    }

    // Input device selection, volume, mute
    {
        let weak = ui.as_weak();
        let sh = shared.clone();
        ui.on_audio_input_selected(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let id = sh
                .state
                .lock()
                .ok()
                .and_then(|s| s.sources.get(idx as usize).map(|d| d.id));
            if let Some(id) = id {
                let weak2 = ui.as_weak();
                let sh2 = sh.clone();
                std::thread::spawn(move || {
                    audio::set_default_device(id);
                    let probed = probe_audio();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak2.upgrade() {
                            apply_audio(&ui, &sh2, probed);
                        }
                    });
                });
            }
        });
    }
    ui.on_input_volume_changed(|v| {
        std::thread::spawn(move || audio::set_target_volume("@DEFAULT_AUDIO_SOURCE@", v));
    });
    ui.on_input_mute_changed(|muted| {
        std::thread::spawn(move || audio::set_target_mute("@DEFAULT_AUDIO_SOURCE@", muted));
    });

    // Live polling (every 2s) and input level monitor ONLY while Sound page is open.
    let live = Rc::new(RefCell::new(LiveMonitor {
        monitor: None,
        was_open: false,
        _timer: slint::Timer::default(),
    }));
    let weak = ui.as_weak();
    let live_poll = live.clone();
    let sh_poll = shared.clone();
    let tick_count = Rc::new(std::cell::Cell::new(0u32));
    live.borrow()._timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(500),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let is_open = ui.get_section() == SOUND_PAGE;
            let Ok(mut s) = live_poll.try_borrow_mut() else {
                return;
            };
            if is_open && !s.was_open {
                s.was_open = true;
                tick_count.set(0);
                let weak_lvl = ui.as_weak();
                s.monitor = InputLevelMonitor::start(move |lvl| {
                    let w = weak_lvl.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_input_level(lvl);
                        }
                    });
                });
                drop(s);
                refresh_async(&ui, &sh_poll);
            } else if !is_open && s.was_open {
                s.was_open = false;
                if let Some(mut m) = s.monitor.take() {
                    m.stop();
                }
                ui.set_input_level(0.0);
            } else if is_open {
                let n = tick_count.get().wrapping_add(1);
                tick_count.set(n);
                if n.is_multiple_of(4) {
                    drop(s);
                    refresh_async(&ui, &sh_poll);
                }
            }
        },
    );
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.set_has_audio(true);
    ui.set_audio_outputs(ModelRc::new(VecModel::from(vec![
        SharedString::from("Built-in Speakers"),
        SharedString::from("Sony WH-1000XM5 (Bluetooth)"),
        SharedString::from("HDMI / DisplayPort"),
    ])));
    ui.set_audio_output_index(0);
    ui.set_volume(68.0);
    ui.set_muted(false);
    ui.set_audio_balance(0.0);
    ui.set_audio_inputs(ModelRc::new(VecModel::from(vec![
        SharedString::from("Built-in Digital Microphone"),
        SharedString::from("Sony WH-1000XM5 Handsfree (Bluetooth)"),
    ])));
    ui.set_audio_input_index(0);
    ui.set_input_volume(75.0);
    ui.set_input_muted(false);
    ui.set_input_level(0.42);
    ui.set_system_sounds_enabled(true);
    ui.set_system_sounds_volume(80.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PW_DUMP: &str = r#"[
      {
        "id": 30,
        "type": "PipeWire:Interface:Metadata",
        "props": { "metadata.name": "default" },
        "metadata": [
          { "key": "default.audio.sink", "value": { "name": "bluez_output.AA_BB_CC_11_22_33.1" } },
          { "key": "default.audio.source", "value": { "name": "alsa_input.pci-0000_00_1f.3.analog-stereo" } }
        ]
      },
      {
        "id": 47,
        "type": "PipeWire:Interface:Node",
        "info": {
          "props": {
            "media.class": "Audio/Sink",
            "node.name": "alsa_output.pci-0000_00_1f.3.analog-stereo",
            "node.description": "Built-in Audio Analog Stereo",
            "device.api": "alsa"
          },
          "params": {
            "Props": [{ "mute": false, "channelVolumes": [0.512, 0.512] }]
          }
        }
      },
      {
        "id": 61,
        "type": "PipeWire:Interface:Node",
        "info": {
          "props": {
            "media.class": "Audio/Sink",
            "node.name": "bluez_output.AA_BB_CC_11_22_33.1",
            "node.description": "WH-1000XM5",
            "device.api": "bluez5"
          },
          "params": {
            "Props": [{ "mute": false, "channelVolumes": [0.343, 0.512] }]
          }
        }
      },
      {
        "id": 48,
        "type": "PipeWire:Interface:Node",
        "info": {
          "props": {
            "media.class": "Audio/Source",
            "node.name": "alsa_input.pci-0000_00_1f.3.analog-stereo",
            "node.description": "Built-in Digital Microphone",
            "device.api": "alsa"
          },
          "params": {
            "Props": [{ "mute": true, "volume": 0.216 }]
          }
        }
      },
      {
        "id": 49,
        "type": "PipeWire:Interface:Node",
        "info": {
          "props": {
            "media.class": "Audio/Source",
            "node.name": "alsa_output.pci-0000_00_1f.3.analog-stereo.monitor",
            "node.description": "Monitor of Built-in Audio"
          }
        }
      }
    ]"#;

    #[test]
    fn parses_pw_dump_sinks_sources_defaults_and_balance() {
        let st = parse_pw_dump(SAMPLE_PW_DUMP).unwrap();
        assert_eq!(st.sinks.len(), 2);
        assert_eq!(st.sinks[0].id, 47);
        assert!(!st.sinks[0].is_default);
        assert!(!st.sinks[0].is_bluetooth);
        assert!((st.sinks[0].volume_pct - 80.0).abs() < 0.5);

        assert_eq!(st.sinks[1].id, 61);
        assert!(st.sinks[1].is_default);
        assert!(st.sinks[1].is_bluetooth);
        assert!(st.sinks[1].balance > 0.1);

        // Monitor source is excluded; real mic is selected as default.
        assert_eq!(st.sources.len(), 1);
        assert_eq!(st.sources[0].id, 48);
        assert!(st.sources[0].is_default);
        assert!(st.sources[0].muted);
        assert!((st.sources[0].volume_pct - 60.0).abs() < 0.5);
    }
}
