//! Sound devices run by Windows drivers as PipeWire devices (task 58.6). `favor-audiobridge.exe`
//! (Wine) plays to / records from the driver's kernel streaming pins; `pw-cat` with
//! `media.class=Audio/Sink` (or `Audio/Source`) makes the other end a PipeWire output (or input)
//! every program sees. Format: s16le, 48 kHz, stereo.

use std::path::Path;
use std::process::{Child, Command, Stdio};

pub const HELPER: &str = "/usr/lib/favoros/favor-audiobridge.exe";
const PW_CAT: &str = "/usr/bin/pw-cat";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub path: String,
    pub name: String,
    pub render: Option<u32>,
    pub capture: Option<u32>,
}

pub fn parse_list(text: &str) -> Vec<AudioDevice> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let pin = |s: &str| s.trim().parse::<i64>().ok().filter(|p| *p >= 0).map(|p| p as u32);
            (f.len() == 4).then(|| AudioDevice {
                path: f[0].to_string(),
                name: f[1].to_string(),
                render: pin(f[2]),
                capture: pin(f[3]),
            })
        })
        .collect()
}

/// PipeWire node properties for pw-cat `-P`.
pub fn node_props(class: &str, index: usize, name: &str, output: bool) -> String {
    let clean: String = name.chars().filter(|c| *c != '"' && *c != '\\').collect();
    let kind = if output { "out" } else { "in" };
    format!("{{ media.class = \"{class}\" node.name = \"favor-windows-{kind}{index}\" node.description = \"{clean} (Windows driver)\" }}")
}

fn wine(runtime: &Path, prefix: &Path) -> Command {
    let mut c = Command::new(runtime);
    c.env("WINEPREFIX", prefix).env("WINEARCH", "win64").env("WINEDEBUG", "-all").env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    c
}

pub fn devices(runtime: &Path, prefix: &Path) -> Vec<AudioDevice> {
    if !Path::new(HELPER).exists() || !Path::new(PW_CAT).exists() {
        return Vec::new();
    }
    wine(runtime, prefix)
        .args([HELPER, "list"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| parse_list(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

fn pw_cat(record: bool, props: &str) -> Command {
    let mut c = Command::new(PW_CAT);
    c.arg(if record { "--record" } else { "--playback" })
        .args(["--rate", "48000", "--channels", "2", "--format", "s16", "-P", props, "-"])
        .stderr(Stdio::null());
    c
}

/// A running device: its pw-cat and helper processes.
pub struct AudioBridge {
    children: Vec<Child>,
}

impl AudioBridge {
    pub fn alive(&mut self) -> bool {
        let alive = self.children.iter_mut().all(|c| matches!(c.try_wait(), Ok(None)));
        if !alive {
            for c in &mut self.children {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        alive
    }
}

pub fn start(runtime: &Path, prefix: &Path, index: usize, dev: &AudioDevice) -> Option<AudioBridge> {
    let mut children = Vec::new();
    if let Some(pin) = dev.render {
        // Programs play to the sink; pw-cat records it and the helper plays it on the device.
        let mut sink = pw_cat(true, &node_props("Audio/Sink", index, &dev.name, true)).stdout(Stdio::piped()).spawn().ok()?;
        let pcm = sink.stdout.take()?;
        children.push(sink);
        let helper = wine(runtime, prefix)
            .args([HELPER, "play", &dev.path, &pin.to_string()])
            .stdin(Stdio::from(pcm))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match helper {
            Ok(h) => children.push(h),
            Err(_) => {
                let _ = children[0].kill();
                return None;
            }
        }
    }
    if let Some(pin) = dev.capture {
        let mut helper = wine(runtime, prefix)
            .args([HELPER, "record", &dev.path, &pin.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let pcm = helper.stdout.take()?;
        children.push(helper);
        if let Ok(src) = pw_cat(false, &node_props("Audio/Source", index, &dev.name, false)).stdin(Stdio::from(pcm)).spawn() {
            children.push(src);
        }
    }
    (!children.is_empty()).then_some(AudioBridge { children })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_devices_and_props() {
        let l = parse_list("\\\\?\\usb#vid_0d8c&pid_0014#5&1#{6994ad04}\tUSB Sound\t1\t-1\nbad line\n");
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].render, Some(1));
        assert_eq!(l[0].capture, None);
        assert_eq!(
            node_props("Audio/Sink", 0, "Card \"X\"", true),
            "{ media.class = \"Audio/Sink\" node.name = \"favor-windows-out0\" node.description = \"Card X (Windows driver)\" }"
        );
    }
}
