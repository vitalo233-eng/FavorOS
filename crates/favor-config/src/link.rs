use serde::{Deserialize, Serialize};

/// Position of a linked PC/tablet relative to this computer's screen edge
/// for seamless cursor transition (Universal Control).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkedScreenSlot {
    pub peer_fp: String,
    pub peer_name: String,
    /// `"left"`, `"right"`, `"top"`, or `"bottom"`.
    pub edge: String,
    /// Vertical (for left/right) or horizontal (for top/bottom) offset in pixels.
    pub offset_px: i32,
}

impl Default for LinkedScreenSlot {
    fn default() -> Self {
        Self {
            peer_fp: String::new(),
            peer_name: String::new(),
            edge: "right".to_string(),
            offset_px: 0,
        }
    }
}

/// FavorOS Device Link settings (`[link]` section in `favor.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkConfig {
    /// Master switch for the Device Link service.
    pub enabled: bool,
    /// Custom display name shown to paired devices (empty = hostname).
    pub device_name: String,
    /// TCP port for Device Link TLS 1.3 connections.
    pub port: u16,
    /// Automatically accept files from "My devices" into Downloads.
    pub auto_accept_mine: bool,
    /// Custom Downloads directory for received files (empty = ~/Downloads).
    pub downloads_dir: String,
    /// Share clipboard text and images between "My devices".
    pub clipboard_sync: bool,
    /// Forward notifications between linked devices.
    pub notifications_sync: bool,
    /// Synchronize Do Not Disturb across "My devices".
    pub dnd_sync: bool,
    /// Continue open pages, documents, and media across devices (Handoff).
    pub handoff: bool,
    /// Allow mouse and keyboard to cross screen edges onto linked PCs/tablets.
    pub universal_control: bool,
    /// Connect via FavorOS blind relay (`favoros.pp.ua`, up to 15 Mbps) when on different networks.
    pub relay_enabled: bool,
    /// Relay server address (`host:port`).
    pub relay_addr: String,
    /// Play subtle system sounds on pairing, transfer completion, and Find Phone.
    pub sound_effects: bool,
    /// Spatial screen-edge arrangement of linked devices for Universal Control.
    pub screen_layout: Vec<LinkedScreenSlot>,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            device_name: String::new(),
            port: 37420,
            auto_accept_mine: true,
            downloads_dir: String::new(),
            clipboard_sync: true,
            notifications_sync: true,
            dnd_sync: true,
            handoff: true,
            universal_control: false,
            relay_enabled: true,
            relay_addr: "favoros.pp.ua:443".to_string(),
            sound_effects: true,
            screen_layout: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;

    #[test]
    fn link_config_defaults_and_toml_roundtrip() {
        let mut s = Settings::default();
        assert!(s.link.enabled);
        assert_eq!(s.link.port, 37420);
        assert!(!s.link.universal_control);
        s.link.universal_control = true;
        s.link.device_name = "Studio PC".to_string();
        s.link.screen_layout.push(LinkedScreenSlot {
            peer_fp: "abcd".into(),
            peer_name: "Tablet".into(),
            edge: "left".into(),
            offset_px: 120,
        });
        let raw = toml::to_string(&s).unwrap();
        let parsed = Settings::from_toml(&raw);
        assert_eq!(parsed.link, s.link);
    }
}
