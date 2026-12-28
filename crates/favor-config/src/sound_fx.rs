//! Sound effects settings (equalizer, effects, microphone processing), applied by
//! `favor-soundd` and edited in the Sound app and quick settings. Control values are kept by
//! name (`favor_dsp::OUTPUT_CONTROLS` / `MIC_CONTROLS`); a missing name means its default.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Settings of the output chain (one device, or every device).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputFx {
    pub enabled: bool,
    /// Preset last chosen ("" once edited by hand).
    pub preset: String,
    pub values: BTreeMap<String, f32>,
}

impl Default for OutputFx {
    fn default() -> Self {
        OutputFx { enabled: false, preset: "flat".into(), values: BTreeMap::new() }
    }
}

/// Settings of the microphone chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MicFx {
    pub enabled: bool,
    /// What the speakers play is taken out of the microphone.
    pub echo: bool,
    /// Noise suppression by the larger net, where the system has it.
    pub strong: bool,
    pub preset: String,
    pub values: BTreeMap<String, f32>,
}

impl Default for MicFx {
    fn default() -> Self {
        MicFx { enabled: false, echo: false, strong: false, preset: "voice".into(), values: BTreeMap::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SoundFx {
    /// Every output device uses `output`, or each its own entry in `devices`.
    pub per_device: bool,
    pub output: OutputFx,
    /// Output settings by device (`node.name`), when `per_device` is on.
    pub devices: BTreeMap<String, OutputFx>,
    pub mic: MicFx,
}

impl SoundFx {
    /// Output settings for the device `node` (falling back to the shared ones).
    pub fn output_for(&self, node: &str) -> &OutputFx {
        if self.per_device {
            if let Some(o) = self.devices.get(node) {
                return o;
            }
        }
        &self.output
    }

    /// Output settings to edit for the device `node` (created from the shared ones).
    pub fn output_for_mut(&mut self, node: &str) -> &mut OutputFx {
        if self.per_device && !node.is_empty() {
            let base = self.output.clone();
            return self.devices.entry(node.to_string()).or_insert(base);
        }
        &mut self.output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_device_profiles_start_from_the_shared_one() {
        let mut fx = SoundFx::default();
        fx.output.values.insert("eq62".into(), 4.0);
        assert_eq!(fx.output_for("alsa_output.usb").values.get("eq62"), Some(&4.0));
        fx.per_device = true;
        fx.output_for_mut("alsa_output.usb").values.insert("eq62".into(), -3.0);
        assert_eq!(fx.output_for("alsa_output.usb").values.get("eq62"), Some(&-3.0));
        assert_eq!(fx.output_for("alsa_output.hdmi").values.get("eq62"), Some(&4.0));
        let back: SoundFx = toml::from_str(&toml::to_string(&fx).unwrap()).unwrap();
        assert_eq!(back, fx);
    }
}
