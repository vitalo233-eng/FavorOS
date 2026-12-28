//! Who uses the camera, the microphone and the screen, and turning them off for real.
//!
//! `favor-privacy --daemon` runs as root for the whole session. It follows the graph of PipeWire
//! (all sound, and cameras and screen sharing of programs that go through it), looks for programs
//! that opened a device directly, writes the state to [`favor_config::privacy::FEED`], keeps the
//! history, and turns cameras and microphones off as the settings say.

pub mod block;
pub mod daemon;
pub mod devices;
pub mod graph;
pub mod history;

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sensor {
    Camera,
    Microphone,
    #[serde(alias = "screen_capture")]
    Screen,
}

/// One program using one of them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Use {
    pub sensor: Sensor,
    /// What the program calls itself.
    pub app: String,
    /// The file that runs, told by the kernel where it can be.
    #[serde(default)]
    pub program: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    pub name: String,
    pub off: bool,
    /// Cameras: whether this one can be turned off at all.
    pub can_switch: bool,
}

/// The state for the panel and the window; the first three are what the panel reads.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub camera: bool,
    pub microphone: bool,
    pub screen: bool,
    /// The process that wrote this, to tell an old file from a live one.
    pub service: u32,
    /// The graph of PipeWire is followed; without it only devices opened directly are seen.
    pub sound_system: bool,
    /// Why something could not be turned off, in the words of the system.
    pub problem: String,
    pub uses: Vec<Use>,
    pub cameras: Vec<Device>,
    pub microphones: Vec<Device>,
}

impl State {
    pub fn set_uses(&mut self, mut uses: Vec<Use>) {
        uses.sort();
        uses.dedup();
        let any = |s| uses.iter().any(|u| u.sensor == s);
        (self.camera, self.microphone, self.screen) = (any(Sensor::Camera), any(Sensor::Microphone), any(Sensor::Screen));
        self.uses = uses;
    }

    /// The state the running service wrote, if one runs.
    pub fn read(feed: &Path, proc_root: &Path) -> Option<Self> {
        let s: Self = toml::from_str(&std::fs::read_to_string(feed).ok()?).ok()?;
        let comm = std::fs::read_to_string(proc_root.join(s.service.to_string()).join("comm")).ok()?;
        comm.starts_with("favor-privacy").then_some(s)
    }

    pub fn write(&self, feed: &Path) -> std::io::Result<()> {
        let text = toml::to_string(self).map_err(std::io::Error::other)?;
        write_atomic(feed, text.as_bytes(), 0o644)
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
    let done = f
        .write_all(bytes)
        .and_then(|()| f.set_permissions(std::fs::Permissions::from_mode(mode)))
        .and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// Text from other programs, made fit for one line of a window.
pub(crate) fn tidy(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(80).collect::<String>().trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_feed_is_believed_only_while_its_service_lives() {
        let d = tempfile::tempdir().unwrap();
        let feed = d.path().join("feed");
        let mut s = State { service: 77, ..Default::default() };
        s.set_uses(vec![Use { sensor: Sensor::Camera, app: "A \"quoted\"\nname".into(), program: "a".into() }]);
        s.cameras.push(Device { name: "Webcam".into(), off: false, can_switch: true });
        s.write(&feed).unwrap();
        assert_eq!(State::read(&feed, d.path()), None);
        std::fs::create_dir(d.path().join("77")).unwrap();
        std::fs::write(d.path().join("77/comm"), "favor-privacy\n").unwrap();
        assert_eq!(State::read(&feed, d.path()), Some(s));
        assert!(favor_config::privacy::sensors_now(&feed).camera);
        std::fs::write(d.path().join("77/comm"), "bash\n").unwrap();
        assert_eq!(State::read(&feed, d.path()), None);
    }
}
