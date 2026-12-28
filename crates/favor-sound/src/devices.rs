//! Output devices and where each program plays, from `pw-dump`.

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: u32,
    pub name: String,
    pub description: String,
}

/// Output devices (the sound effects' own node left out) and the default one's name.
pub fn sinks(dump: &Value) -> (Vec<Device>, Option<String>) {
    nodes(dump, "Audio/Sink", "default.audio.sink")
}

/// Input devices (the processed microphone left out) and the default one's name.
pub fn sources(dump: &Value) -> (Vec<Device>, Option<String>) {
    nodes(dump, "Audio/Source", "default.audio.source")
}

fn nodes(dump: &Value, class: &str, default_key: &str) -> (Vec<Device>, Option<String>) {
    let mut list = Vec::new();
    let mut default = None;
    for o in dump.as_array().into_iter().flatten() {
        let t = o.get("type").and_then(Value::as_str).unwrap_or("");
        if t.ends_with(":Metadata") && o.pointer("/props/metadata.name").and_then(Value::as_str) == Some("default") {
            for e in o.get("metadata").and_then(Value::as_array).into_iter().flatten() {
                if e.get("key").and_then(Value::as_str) == Some(default_key) {
                    default = e.pointer("/value/name").and_then(Value::as_str).map(str::to_string);
                }
            }
        }
        if !t.ends_with(":Node") {
            continue;
        }
        let p = &o["info"]["props"];
        let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        if s("media.class") != class || s("node.name").starts_with("favor-") {
            continue;
        }
        let Some(id) = o.get("id").and_then(Value::as_u64) else { continue };
        let mut description = s("node.description");
        if description.is_empty() {
            description = s("node.name");
        }
        list.push(Device { id: id as u32, name: s("node.name"), description });
    }
    (list, default)
}

/// A program playing sound.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub id: u32,
    pub name: String,
    /// `application.icon-name`, else the program's file name.
    pub icon: String,
    /// Volume as `wpctl` shows it (cubic scale), 1.0 = 100 %.
    pub volume: f32,
    pub muted: bool,
}

/// Programs playing sound (the effects' own and the app's meter streams left out).
pub fn streams(dump: &Value) -> Vec<Stream> {
    let mut list = Vec::new();
    for o in dump.as_array().into_iter().flatten() {
        if !o.get("type").and_then(Value::as_str).unwrap_or("").ends_with(":Node") {
            continue;
        }
        let p = &o["info"]["props"];
        let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        if s("media.class") != "Stream/Output/Audio" || s("node.name").starts_with("favor-") {
            continue;
        }
        let Some(id) = o.get("id").and_then(Value::as_u64) else { continue };
        let name = ["application.name", "application.process.binary", "node.description", "node.name"]
            .iter()
            .map(|k| s(k))
            .find(|v| !v.is_empty())
            .unwrap_or_else(|| "?".into());
        let icon = [s("application.icon-name"), s("application.process.binary")].into_iter().find(|v| !v.is_empty()).unwrap_or_default();
        let props = o.pointer("/info/params/Props").and_then(Value::as_array).and_then(|a| a.iter().find(|x| x.get("channelVolumes").is_some()));
        let (mut volume, mut muted) = (1.0, false);
        if let Some(pr) = props {
            let ch: Vec<f64> = pr["channelVolumes"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
            if !ch.is_empty() {
                volume = (ch.iter().sum::<f64>() / ch.len() as f64).cbrt() as f32;
            }
            muted = pr.get("mute").and_then(Value::as_bool).unwrap_or(false);
        }
        list.push(Stream { id: id as u32, name, icon, volume, muted });
    }
    list
}

/// Sets a program's volume (1.0 = 100 %, up to 1.5) and mute.
pub fn set_stream_volume(id: u32, volume: f32) {
    let _ = crate::engine::pw("wpctl")
        .args(["set-volume", &id.to_string(), &format!("{:.3}", volume.clamp(0.0, 1.5))])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

pub fn set_stream_mute(id: u32, muted: bool) {
    let _ = crate::engine::pw("wpctl")
        .args(["set-mute", &id.to_string(), if muted { "1" } else { "0" }])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// The device a stream was sent to (`target.object` in the default metadata), if any.
pub fn stream_target(dump: &Value, stream: u32) -> Option<String> {
    for o in dump.as_array().into_iter().flatten() {
        if !o.get("type").and_then(Value::as_str).unwrap_or("").ends_with(":Metadata") {
            continue;
        }
        for e in o.get("metadata").and_then(Value::as_array).into_iter().flatten() {
            if e.get("subject").and_then(Value::as_u64) == Some(stream as u64) && e.get("key").and_then(Value::as_str) == Some("target.object") {
                return match e.get("value") {
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(v) => v.get("name").and_then(Value::as_str).map(str::to_string).or_else(|| Some(v.to_string())),
                    None => None,
                };
            }
        }
    }
    None
}

/// Sends a stream to a device by name (`None`: back to the default device). WirePlumber keeps
/// the choice for the program's next start.
pub fn send_stream(stream: u32, device: Option<&str>) {
    let id = stream.to_string();
    let mut c = crate::engine::pw("pw-metadata");
    match device {
        Some(name) => c.args([id.as_str(), "target.object", name]),
        None => c.args(["-d", id.as_str(), "target.object"]),
    };
    let _ = c.stdout(std::process::Stdio::null()).status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_devices_without_the_effects_and_finds_targets() {
        let dump: Value = serde_json::from_str(
            r#"[
            {"id": 0, "type": "PipeWire:Interface:Metadata", "props": {"metadata.name": "default"},
             "metadata": [{"subject": 0, "key": "default.audio.sink", "value": {"name": "alsa_output.pci"}},
                          {"subject": 81, "key": "target.object", "value": "alsa_output.usb"}]},
            {"id": 50, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Audio/Sink", "node.name": "alsa_output.pci", "node.description": "Speakers"}}},
            {"id": 51, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Audio/Sink", "node.name": "alsa_output.usb", "node.description": "USB headset"}}},
            {"id": 69, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Audio/Sink", "node.name": "favor-fx-output"}}},
            {"id": 81, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Stream/Output/Audio", "node.name": "Firefox", "application.name": "Firefox", "application.icon-name": "firefox"},
             "params": {"Props": [{"volume": 1.0}, {"channelVolumes": [0.125, 0.125], "mute": true}]}}},
            {"id": 82, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Stream/Output/Audio", "node.name": "favor-fx-output"}}}
        ]"#,
        )
        .unwrap();
        let (list, default) = sinks(&dump);
        assert_eq!(list.len(), 2);
        assert_eq!(default.as_deref(), Some("alsa_output.pci"));
        assert_eq!(stream_target(&dump, 81).as_deref(), Some("alsa_output.usb"));
        assert_eq!(stream_target(&dump, 82), None);
        let st = streams(&dump);
        assert_eq!(st.len(), 1);
        assert_eq!((st[0].name.as_str(), st[0].icon.as_str(), st[0].muted), ("Firefox", "firefox", true));
        assert!((st[0].volume - 0.5).abs() < 1e-4);
    }
}
