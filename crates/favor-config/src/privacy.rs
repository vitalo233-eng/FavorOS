//! Camera, microphone and screen: what the person switched off, and what `favor-privacy --daemon`
//! tells the rest of the desktop.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyConfig {
    /// Show in the top panel that the camera or the microphone is in use.
    pub show_topbar_indicators: bool,
    /// Keep a history of who used them.
    pub audit_enabled: bool,
    /// The cameras are off for every program.
    pub camera_kill_switch: bool,
    /// The microphones are muted and kept so.
    pub mic_kill_switch: bool,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self { show_topbar_indicators: true, audit_enabled: true, camera_kill_switch: false, mic_kill_switch: false }
    }
}

/// Written by the daemon at every change, replaced as a whole.
pub const FEED: &str = "/run/favor-privacy.toml";

/// The part of the feed the top panel needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sensors {
    pub camera: bool,
    pub microphone: bool,
    pub screen: bool,
}

/// One program using the camera, the microphone or the screen, as the feed names it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub sensor: String,
    pub app: String,
    /// The name of the file it runs.
    pub program: String,
}

/// Who uses them now.
pub fn uses_now(feed: &Path) -> Vec<Usage> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Uses {
        uses: Vec<Usage>,
    }
    std::fs::read_to_string(feed).ok().and_then(|t| toml::from_str::<Uses>(&t).ok()).unwrap_or_default().uses
}

/// What is in use now; nothing when the daemon does not run.
pub fn sensors_now(feed: &Path) -> Sensors {
    std::fs::read_to_string(feed).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_with_the_old_rules_are_read() {
        let old = "camera_kill_switch = true\n[rules.zoom]\napp_id = \"zoom\"\nruntime = \"windows\"\n[rules.zoom.permissions]\nfiles = \"ask_once\"\n";
        let c: PrivacyConfig = toml::from_str(old).unwrap();
        assert!(c.camera_kill_switch && !c.mic_kill_switch && c.audit_enabled);
    }

    #[test]
    fn a_feed_that_is_gone_or_broken_means_nothing_is_in_use() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("feed");
        assert_eq!(sensors_now(&p), Sensors::default());
        std::fs::write(&p, "camera = tr").unwrap();
        assert_eq!(sensors_now(&p), Sensors::default());
        std::fs::write(&p, "camera = true\nservice = 12\n[[uses]]\napp = \"x\"\n").unwrap();
        assert_eq!(sensors_now(&p), Sensors { camera: true, ..Default::default() });
    }
}
