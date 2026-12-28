//! Local offline Live Captions & real-time audio translation configuration.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptionsConfig {
    pub enabled: bool,
    /// Source speech language ISO code (`"auto"`, `"ru"`, `"en"`, `"uk"`, `"de"`, ...).
    pub source_lang: String,
    /// Translate output into target language (`false` = transcribe in original language).
    pub translate_to_english: bool,
    /// Optional GPU PCI/index override (`"auto"` = use FavorOS Graphics preference).
    pub gpu_device: String,
    /// Path to local GGML Whisper model (empty = auto-discover in `/var/lib/favoros/models/whisper`).
    pub model_path: String,
    /// Overlay font size in logical pixels (14..=36).
    pub font_size: u8,
    /// Overlay background opacity in percent (25..=95).
    pub opacity_pct: u8,
    /// Maximum visible subtitle lines (1..=5).
    pub max_lines: u8,
    /// Overlay dock edge (`"bottom"` or `"top"`).
    pub position: String,
}

impl Default for CaptionsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            source_lang: "auto".into(),
            translate_to_english: false,
            gpu_device: "auto".into(),
            model_path: String::new(),
            font_size: 20,
            opacity_pct: 78,
            max_lines: 3,
            position: "bottom".into(),
        }
    }
}
