//! The sound effects graph: filter-chain configurations of the output and microphone chains
//! (WirePlumber smart filters in front of the default devices), and live changes of their
//! controls through `pw-cli`.

use std::collections::BTreeMap;
use std::process::{Command, Stdio};

use favor_dsp::{mic, out, Control, MIC_CONTROLS, OUTPUT_CONTROLS};

/// The system PipeWire (favor-init starts it as root for the session).
pub const REMOTE: &str = "/run/user/0/pipewire-0";
pub const PLUGIN: &str = "/usr/lib/ladspa/favor-dsp.so";
/// The larger net against noise (`crates/favor-denoise`) and its model.
pub const DENOISE_PLUGIN: &str = "/usr/lib/ladspa/favor-denoise.so";
pub const DENOISE_MODEL: &str = "/usr/share/favoros/denoise/DeepFilterNet3_onnx.tar.gz";
/// Node of the output chain (an `Audio/Sink` programs play into).
pub const OUTPUT_NODE: &str = "favor-fx-output";
/// Node of the microphone chain (an `Audio/Source` programs record from).
pub const MIC_NODE: &str = "favor-fx-mic";
/// Node of the echo canceller, between the microphone and [`MIC_NODE`].
pub const ECHO_NODE: &str = "favor-fx-echo";

/// Where favor-soundd keeps the graphs and the chains their readings.
pub const RUN_DIR: &str = "/run/favor-sound";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chain {
    Output,
    Mic,
}

/// What stands in the graph of the microphone besides our own chain. Another graph is another
/// process, unlike another value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Links {
    /// The echo canceller.
    pub echo: bool,
    /// The larger net against noise, in place of the one inside the chain.
    pub strong: bool,
}

impl Links {
    /// What the settings ask for and this system can.
    pub fn of(fx: &favor_config::sound_fx::MicFx, values: &[f32]) -> Links {
        let noise = values.get(mic::DENOISE_ON).is_some_and(|v| *v > 0.5);
        Links { echo: fx.echo, strong: fx.strong && noise && strong_available() }
    }
}

/// Whether this system has the larger net.
pub fn strong_available() -> bool {
    static THERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *THERE.get_or_init(|| [DENOISE_PLUGIN, DENOISE_MODEL].iter().all(|p| std::path::Path::new(p).exists()))
}

/// How much noise the larger net took away (its reading file).
pub fn denoise_meters() -> std::path::PathBuf {
    std::path::Path::new(RUN_DIR).join("denoise.meters")
}

impl Chain {
    pub fn controls(self) -> &'static [Control] {
        match self {
            Chain::Output => &OUTPUT_CONTROLS,
            Chain::Mic => &MIC_CONTROLS,
        }
    }

    /// Name of the filter graph node (prefix of its controls).
    fn graph_node(self) -> &'static str {
        match self {
            Chain::Output => "fx",
            Chain::Mic => "mic",
        }
    }

    /// File with the readings of the running chain (`favor_dsp::meters`).
    pub fn meters(self) -> std::path::PathBuf {
        std::path::Path::new(RUN_DIR).join(match self {
            Chain::Output => "output.meters",
            Chain::Mic => "mic.meters",
        })
    }

    /// The node whose `Props` carry the controls.
    pub fn node(self) -> &'static str {
        match self {
            Chain::Output => OUTPUT_NODE,
            Chain::Mic => MIC_NODE,
        }
    }
}

/// Values of every control from a saved map (missing or unknown names: defaults).
pub fn values(chain: Chain, saved: &BTreeMap<String, f32>) -> Vec<f32> {
    chain
        .controls()
        .iter()
        .map(|c| saved.get(c.name).copied().filter(|v| v.is_finite()).map(|v| v.clamp(c.min, c.max)).unwrap_or(c.default))
        .collect()
}

/// A saved map of values: only those that differ from the default.
pub fn to_map(chain: Chain, values: &[f32]) -> BTreeMap<String, f32> {
    chain
        .controls()
        .iter()
        .zip(values)
        .filter(|(c, v)| (**v - c.default).abs() > 1e-4)
        .map(|(c, v)| (c.name.to_string(), (*v * 1000.0).round() / 1000.0))
        .collect()
}

fn controls_block(chain: Chain, values: &[f32]) -> String {
    chain
        .controls()
        .iter()
        .zip(values)
        .map(|(c, v)| format!("\"{}\" = {:.4}", c.name, v))
        .collect::<Vec<_>>()
        .join(" ")
}

const HEAD: &str = r#"context.properties = {
    log.level = 1
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-rt flags = [ ifexists nofail ] }
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
"#;

/// What the speakers play is taken out of the microphone (the canceller of WebRTC, as in
/// browsers' calls). Only the echo: noise and level are the business of our own chain.
const ECHO: &str = r#"    { name = libpipewire-module-echo-cancel
        args = {
            library.name = aec/libspa-aec-webrtc
            monitor.mode = true
            audio.rate = 48000
            audio.channels = 1
            audio.position = [ MONO ]
            aec.args = {
                webrtc.high_pass_filter = false
                webrtc.noise_suppression = false
                webrtc.gain_control = false
                webrtc.voice_detection = false
            }
            capture.props = {
                node.name = "favor-fx-echo.in"
                node.passive = true
            }
            source.props = {
                node.name = "favor-fx-echo"
                node.description = "FavorOS echo cancellation"
                media.class = Audio/Source
                filter.smart = true
                filter.smart.name = "favor-fx-echo"
                filter.smart.after = [ "favor-fx-mic" ]
            }
            sink.props = {
                node.name = "favor-fx-echo.speakers"
                node.passive = true
            }
        }
    }
"#;

// No `filter.smart.target` in any of the graphs: WirePlumber takes a rule like "any
// Audio/Sink" for the first such device it finds, and with several outputs the effects stay on
// that one. Without a target the filter stands before whatever device is chosen.

/// Configuration of `pipewire -c` running one chain; `links` matter to the microphone only.
pub fn conf(chain: Chain, values: &[f32], links: Links) -> String {
    let strong = links.strong && chain == Chain::Mic;
    let mut values = values.to_vec();
    let mut before_mic = String::new();
    let mut joined = "";
    if strong {
        let strength = values.get(mic::DENOISE).copied().unwrap_or(1.0);
        before_mic = format!(
            r#"{{ type = ladspa name = strong plugin = "{DENOISE_PLUGIN}" label = favor_denoise control = {{ "strength" = {strength:.4} }} }} "#
        );
        joined = r#"
                links = [ { output = "strong:Out" input = "mic:In" } ]"#;
        values[mic::DENOISE_ON] = 0.0;
    }
    let ctl = controls_block(chain, &values);
    let body = match chain {
        Chain::Output => format!(
            r#"    {{ name = libpipewire-module-filter-chain
        args = {{
            node.description = "FavorOS sound effects"
            media.name = "FavorOS sound effects"
            filter.graph = {{
                nodes = [ {{ type = ladspa name = fx plugin = "{PLUGIN}" label = favor_output control = {{ {ctl} }} }} ]
            }}
            audio.channels = 2
            audio.position = [ FL FR ]
            capture.props = {{
                node.name = "{OUTPUT_NODE}"
                media.class = Audio/Sink
                filter.smart = true
                filter.smart.name = "{OUTPUT_NODE}"
            }}
            playback.props = {{
                node.name = "{OUTPUT_NODE}.out"
                node.passive = true
            }}
        }}
    }}
]
"#
        ),
        Chain::Mic => format!(
            r#"    {{ name = libpipewire-module-filter-chain
        args = {{
            node.description = "FavorOS microphone"
            media.name = "FavorOS microphone"
            filter.graph = {{
                nodes = [ {before_mic}{{ type = ladspa name = mic plugin = "{PLUGIN}" label = favor_mic control = {{ {ctl} }} }} ]{joined}
            }}
            audio.rate = 48000
            audio.channels = 1
            audio.position = [ MONO ]
            capture.props = {{
                node.name = "{MIC_NODE}.in"
                node.passive = true
            }}
            playback.props = {{
                node.name = "{MIC_NODE}"
                media.class = Audio/Source
                filter.smart = true
                filter.smart.name = "{MIC_NODE}"
            }}
        }}
    }}
]
"#
        ),
    };
    let before = if links.echo && chain == Chain::Mic { ECHO } else { "" };
    format!("{HEAD}{before}{body}")
}

/// `pw-cli` / `wpctl` reaching the system PipeWire from any user.
pub fn pw(program: &str) -> Command {
    let mut c = Command::new(program);
    c.env("PIPEWIRE_REMOTE", REMOTE).stdin(Stdio::null()).stderr(Stdio::null());
    c
}

/// Id of the node named `name` (from `pw-cli ls Node`).
pub fn node_id(name: &str) -> Option<u32> {
    let out = pw("pw-cli").args(["ls", "Node"]).output().ok()?;
    parse_node_id(&String::from_utf8_lossy(&out.stdout), name)
}

pub fn parse_node_id(listing: &str, name: &str) -> Option<u32> {
    let mut id = None;
    for line in listing.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("id ") {
            id = rest.split(',').next().and_then(|n| n.trim().parse().ok());
        } else if let Some(v) = t.strip_prefix("node.name = ") {
            if v.trim_matches('"') == name {
                return id;
            }
        }
    }
    None
}

/// Sets controls of a running chain. Returns false when it could not be reached.
pub fn set_params(chain: Chain, node: u32, changes: &[(usize, f32)], links: Links) -> bool {
    let list = params(chain, changes, links);
    if list.is_empty() {
        return true;
    }
    let pod = format!("{{ params = [ {list} ] }}");
    pw("pw-cli")
        .args(["set-param", &node.to_string(), "Props", &pod])
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn params(chain: Chain, changes: &[(usize, f32)], links: Links) -> String {
    let strong = links.strong && chain == Chain::Mic;
    let controls = chain.controls();
    changes
        .iter()
        .filter_map(|(i, v)| match *i {
            // The net inside the chain stays off beside the larger one.
            mic::DENOISE_ON if strong => None,
            mic::DENOISE if strong => Some(format!("\"strong:strength\" {v:.4}")),
            i => controls.get(i).map(|c| format!("\"{}:{}\" {:.4}", chain.graph_node(), c.name, v)),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Controls that differ between two value lists.
pub fn diff(old: &[f32], new: &[f32]) -> Vec<(usize, f32)> {
    new.iter()
        .enumerate()
        .filter(|(i, v)| old.get(*i).is_none_or(|o| (*o - **v).abs() > 1e-5))
        .map(|(i, v)| (i, *v))
        .collect()
}

/// `node.name` of the default output (the real device: smart filters do not replace it).
pub fn default_sink() -> Option<String> {
    default_node("@DEFAULT_AUDIO_SINK@")
}

pub fn default_source() -> Option<String> {
    default_node("@DEFAULT_AUDIO_SOURCE@")
}

fn default_node(target: &str) -> Option<String> {
    let out = pw("wpctl").args(["inspect", target]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
        let t = l.trim().trim_start_matches('*').trim();
        t.strip_prefix("node.name = ").map(|v| v.trim_matches('"').to_string())
    })
}

/// Index of a control by name.
pub fn index(chain: Chain, name: &str) -> Option<usize> {
    chain.controls().iter().position(|c| c.name == name)
}

pub const OUTPUT_COUNT: usize = out::COUNT;
pub const MIC_COUNT: usize = mic::COUNT;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip_through_the_saved_map() {
        let mut v = values(Chain::Output, &BTreeMap::new());
        assert_eq!(v.len(), OUTPUT_COUNT);
        v[index(Chain::Output, "eq62").unwrap()] = 4.5;
        v[index(Chain::Output, "bass_on").unwrap()] = 1.0;
        let m = to_map(Chain::Output, &v);
        assert_eq!(m.len(), 2);
        assert_eq!(values(Chain::Output, &m), v);
        // Out of range and unknown names are ignored.
        let mut bad = BTreeMap::new();
        bad.insert("eq62".to_string(), 99.0);
        bad.insert("nope".to_string(), 1.0);
        assert_eq!(values(Chain::Output, &bad)[index(Chain::Output, "eq62").unwrap()], 12.0);
    }

    #[test]
    fn configuration_names_the_plugin_nodes_and_every_control() {
        let c = conf(Chain::Output, &values(Chain::Output, &BTreeMap::new()), Links { echo: true, strong: true });
        assert!(c.contains("label = favor_output") && c.contains("filter.smart = true") && c.contains("\"eq16k\" = 0.0000"));
        assert!(!c.contains("echo-cancel") && !c.contains("favor_denoise"));
        assert!(!c.contains("filter.smart.target"), "the effects follow the chosen device");
        let quiet = conf(Chain::Mic, &values(Chain::Mic, &BTreeMap::new()), Links::default());
        assert!(!quiet.contains("echo-cancel") && !quiet.contains("links ="));
        let m = conf(Chain::Mic, &values(Chain::Mic, &BTreeMap::new()), Links { echo: true, strong: false });
        assert!(m.contains("echo-cancel"));
        assert!(m.contains("label = favor_mic") && m.contains("media.class = Audio/Source") && m.contains("\"denoise\" = 1.0000"));
        assert_eq!(c.matches('{').count(), c.matches('}').count());
        assert_eq!(m.matches('{').count(), m.matches('}').count());
    }

    #[test]
    fn the_larger_net_takes_the_place_of_the_small_one() {
        let mut v = values(Chain::Mic, &BTreeMap::new());
        v[mic::DENOISE] = 0.7;
        let strong = Links { echo: false, strong: true };
        let c = conf(Chain::Mic, &v, strong);
        assert!(c.contains("label = favor_denoise control = { \"strength\" = 0.7000 }"));
        assert!(c.contains(r#"links = [ { output = "strong:Out" input = "mic:In" } ]"#) && c.contains("\"denoise_on\" = 0.0000"));
        assert_eq!(c.matches('{').count(), c.matches('}').count());
        let changes = [(mic::DENOISE_ON, 1.0), (mic::DENOISE, 0.5), (mic::GAIN, 2.0)];
        assert_eq!(params(Chain::Mic, &changes, strong), "\"strong:strength\" 0.5000 \"mic:gain\" 2.0000");
        assert!(params(Chain::Mic, &changes, Links::default()).starts_with("\"mic:denoise_on\" 1.0000 \"mic:denoise\" 0.5000"));
        // Not in this system, or no suppression at all: the chain stays as it was.
        let fx = favor_config::sound_fx::MicFx { strong: true, ..Default::default() };
        v[mic::DENOISE_ON] = 0.0;
        assert!(!Links::of(&fx, &v).strong);
    }

    #[test]
    fn finds_a_node_in_the_listing() {
        let ls = "\tid 31, type PipeWire:Interface:Node/3\n \t\tnode.name = \"alsa_output.pci\"\n\tid 69, type PipeWire:Interface:Node/3\n \t\tobject.serial = \"80\"\n \t\tnode.name = \"favor-fx-output\"\n";
        assert_eq!(parse_node_id(ls, "favor-fx-output"), Some(69));
        assert_eq!(parse_node_id(ls, "missing"), None);
    }

    #[test]
    fn diff_lists_changed_controls() {
        assert_eq!(diff(&[0.0, 1.0, 2.0], &[0.0, 1.5, 2.0]), vec![(1, 1.5)]);
        assert_eq!(diff(&[], &[1.0]), vec![(0, 1.0)]);
    }
}
