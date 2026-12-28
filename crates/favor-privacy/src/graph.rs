//! The graph of PipeWire as `pw-dump --monitor` tells it.

use crate::{tidy, Sensor, Use};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Graph {
    objects: BTreeMap<u64, Value>,
}

/// A microphone, also a virtual or a Bluetooth one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub id: u64,
    /// `node.name`: the same after every start.
    pub node: String,
    pub name: String,
    pub muted: bool,
}

fn prop<'a>(o: &'a Value, key: &str) -> &'a str {
    o["info"]["props"][key].as_str().unwrap_or("")
}

/// A number that comes as one or as text.
fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

impl Graph {
    /// One report: everything at first, then only what changed. A removed object has no info.
    pub fn apply(&mut self, report: &Value) {
        for o in report.as_array().into_iter().flatten() {
            let Some(id) = o["id"].as_u64() else { continue };
            if o["info"].is_null() && o["props"].is_null() {
                self.objects.remove(&id);
            } else {
                self.objects.insert(id, o.clone());
            }
        }
    }

    fn of<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
        self.objects.values().filter(move |o| o["type"].as_str() == Some(kind))
    }

    pub fn sources(&self) -> Vec<Source> {
        self.of("PipeWire:Interface:Node")
            .filter(|n| prop(n, "media.class").starts_with("Audio/Source"))
            .map(|n| {
                let node = prop(n, "node.name");
                let name = ["node.description", "node.nick", "node.name"].into_iter().map(|k| prop(n, k)).find(|s| !s.is_empty()).unwrap_or("");
                Source {
                    id: n["id"].as_u64().unwrap_or(0),
                    node: node.into(),
                    name: tidy(name),
                    muted: n["info"]["params"]["Props"].as_array().is_some_and(|p| p.iter().any(|p| p["mute"].as_bool() == Some(true))),
                }
            })
            .collect()
    }

    /// Programs that take from a microphone, a camera or the screen right now. `program_of` names
    /// the file a process runs.
    pub fn uses(&self, program_of: impl Fn(u64) -> Option<String>) -> Vec<Use> {
        let mut uses = Vec::new();
        for l in self.of("PipeWire:Interface:Link") {
            let end = |k: &str| self.objects.get(&l["info"][k].as_u64()?);
            let (Some(from), Some(to)) = (end("output-node-id"), end("input-node-id")) else { continue };
            // A stream that is on hold takes nothing.
            if to["info"]["state"].as_str() != Some("running") {
                continue;
            }
            // FavorOS's own filter between the microphone and the programs: they are found at its
            // other end.
            if prop(to, "node.name").starts_with("favor-fx-") {
                continue;
            }
            let class = prop(from, "media.class");
            let sensor = if class.starts_with("Audio/Source") {
                Sensor::Microphone
            } else if class.starts_with("Video/Source") || class == "Stream/Output/Video" {
                if is_camera(from) { Sensor::Camera } else { Sensor::Screen }
            } else {
                // The sound of the speakers is not a microphone.
                continue;
            };
            let client = to["info"]["props"]["client.id"].as_u64().and_then(|id| self.objects.get(&id));
            let of_client = |k: &str| client.map_or("", |c| prop(c, k));
            // Programs that speak PulseAudio come through one process; then what they say counts.
            let program = client
                .and_then(|c| number(&c["info"]["props"]["pipewire.sec.pid"]))
                .and_then(&program_of)
                .filter(|p| p != "pipewire-pulse" && p != "pipewire")
                .unwrap_or_else(|| {
                    let said = prop(to, "application.process.binary");
                    if said.is_empty() { of_client("application.process.binary") } else { said }.to_string()
                });
            let app = [of_client("pipewire.access.portal.app_id"), prop(to, "application.name"), of_client("application.name"), &program, prop(to, "node.name")]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("?")
                .to_string();
            uses.push(Use { sensor, app: tidy(&app), program: tidy(&program) });
        }
        uses
    }
}

/// Video sources are cameras or the screen (the portal's).
fn is_camera(node: &Value) -> bool {
    matches!(prop(node, "device.api"), "v4l2" | "libcamera")
        || prop(node, "media.role") == "Camera"
        || !prop(node, "api.v4l2.path").is_empty()
        || !prop(node, "api.libcamera.path").is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: u64, state: &str, props: Value) -> Value {
        json!({"id": id, "type": "PipeWire:Interface:Node", "info": {"state": state, "props": props}})
    }
    fn link(id: u64, from: u64, to: u64) -> Value {
        json!({"id": id, "type": "PipeWire:Interface:Link", "info": {"output-node-id": from, "input-node-id": to, "state": "active", "props": {}}})
    }

    fn graph() -> Graph {
        let mut g = Graph::default();
        g.apply(&json!([
            node(1, "running", json!({"media.class": "Audio/Source", "node.name": "alsa_input.usb", "node.description": "USB microphone"})),
            node(2, "running", json!({"media.class": "Audio/Sink", "node.name": "alsa_output.pci"})),
            node(3, "running", json!({"media.class": "Video/Source", "device.api": "v4l2", "node.name": "v4l2_input.usb"})),
            node(4, "running", json!({"media.class": "Video/Source", "node.name": "xdg-desktop-portal-wlr"})),
            {"id": 9, "type": "PipeWire:Interface:Client", "info": {"props": {"application.name": "Firefox", "pipewire.sec.pid": 500}}},
            {"id": 10, "type": "PipeWire:Interface:Client", "info": {"props": {"application.name": "pulse", "pipewire.sec.pid": "501"}}},
        ]));
        g
    }

    fn program(pid: u64) -> Option<String> {
        match pid {
            500 => Some("firefox".into()),
            501 => Some("pipewire-pulse".into()),
            _ => None,
        }
    }

    #[test]
    fn microphone_camera_and_screen_are_told_apart() {
        let mut g = graph();
        assert!(g.uses(program).is_empty());
        g.apply(&json!([
            node(20, "running", json!({"media.class": "Stream/Input/Audio", "client.id": 9})),
            link(30, 1, 20),
            node(21, "running", json!({"media.class": "Stream/Input/Video", "client.id": 9})),
            link(31, 3, 21),
            node(22, "running", json!({"media.class": "Stream/Input/Video", "application.name": "Meeting", "application.process.binary": "meet", "client.id": 10})),
            link(32, 4, 22),
        ]));
        let mut u = g.uses(program);
        u.sort();
        assert_eq!(
            u,
            [
                Use { sensor: Sensor::Camera, app: "Firefox".into(), program: "firefox".into() },
                Use { sensor: Sensor::Microphone, app: "Firefox".into(), program: "firefox".into() },
                Use { sensor: Sensor::Screen, app: "Meeting".into(), program: "meet".into() },
            ]
        );
        // On hold, then gone.
        g.apply(&json!([node(20, "idle", json!({"media.class": "Stream/Input/Audio", "client.id": 9})), {"id": 21, "info": null}]));
        assert_eq!(g.uses(program).len(), 1);
    }

    #[test]
    fn the_sound_of_the_speakers_and_our_own_filter_are_no_microphone() {
        let mut g = graph();
        g.apply(&json!([
            node(20, "running", json!({"media.class": "Stream/Input/Audio", "application.name": "Recorder"})),
            link(30, 2, 20),
            node(23, "running", json!({"media.class": "Stream/Input/Audio", "node.name": "favor-fx-mic.in"})),
            link(33, 1, 23),
        ]));
        assert!(g.uses(program).is_empty());
        g.apply(&json!([
            node(24, "running", json!({"media.class": "Audio/Source/Virtual", "node.name": "favor-fx-mic"})),
            link(34, 24, 20),
        ]));
        assert_eq!(g.uses(program)[0].app, "Recorder");
        assert_eq!(g.sources().len(), 2);
    }

    #[test]
    fn strange_reports_do_no_harm() {
        let mut g = Graph::default();
        for bad in [json!(null), json!([1, null, {"id": "x"}]), json!([{"id": 1, "type": 5, "info": 3}]), json!([link(1, 1, 1)])] {
            g.apply(&bad);
            g.uses(program);
            g.sources();
        }
    }
}
