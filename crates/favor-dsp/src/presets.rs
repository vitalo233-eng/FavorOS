//! Presets of the output and microphone chains: starting points the person can then adjust.

use crate::{defaults, Control, MIC_CONTROLS, OUTPUT_CONTROLS};

pub struct Preset {
    pub id: &'static str,
    pub values: &'static [(&'static str, f32)],
}

pub const OUTPUT_PRESETS: &[Preset] = &[
    Preset { id: "flat", values: &[] },
    Preset {
        id: "bass",
        values: &[("eq62", 3.0), ("eq125", 2.0), ("eq250", -1.0), ("bass_on", 1.0), ("bass", 0.7)],
    },
    Preset {
        id: "music",
        values: &[
            ("eq31", 2.0), ("eq62", 2.0), ("eq250", -1.0), ("eq500", -1.0), ("eq8k", 1.5), ("eq16k", 2.0),
            ("detail_on", 1.0), ("detail", 0.4), ("air_on", 1.0), ("air", 0.3), ("level_on", 1.0),
        ],
    },
    Preset {
        id: "movie",
        values: &[
            ("eq62", 2.0), ("eq250", -1.0), ("level_on", 1.0), ("level", -20.0), ("dialog_on", 1.0), ("dialog", 0.5),
            ("bass_on", 1.0), ("bass", 0.4), ("surround_on", 1.0), ("surround", 0.5), ("comp_on", 1.0), ("comp", 0.25),
        ],
    },
    Preset {
        id: "games",
        // Steps and voices out of the rumble, places left where they are.
        values: &[("eq62", -2.0), ("eq125", -2.0), ("eq2k", 2.0), ("eq4k", 3.0), ("detail_on", 1.0), ("detail", 0.6), ("comp_on", 1.0), ("comp", 0.3)],
    },
    Preset {
        id: "voice",
        values: &[("eq62", -4.0), ("eq125", -2.0), ("eq250", -1.0), ("dialog_on", 1.0), ("dialog", 0.7), ("level_on", 1.0), ("comp_on", 1.0), ("comp", 0.3)],
    },
    Preset {
        id: "treble",
        values: &[("eq4k", 1.0), ("eq8k", 2.5), ("eq16k", 3.0), ("detail_on", 1.0), ("detail", 0.6), ("air_on", 1.0), ("air", 0.5)],
    },
    Preset {
        id: "night",
        values: &[("eq31", -4.0), ("eq62", -2.0), ("dialog_on", 1.0), ("dialog", 0.5), ("comp_on", 1.0), ("comp", 0.9), ("level_on", 1.0), ("level", -24.0)],
    },
    Preset {
        id: "headphones",
        values: &[("eq31", 2.0), ("eq62", 1.0), ("crossfeed_on", 1.0), ("crossfeed", 0.5), ("detail_on", 1.0), ("detail", 0.3)],
    },
    Preset {
        id: "laptop",
        // What small speakers cannot play is cut and given back as harmonics.
        values: &[
            ("eq31", -10.0), ("eq62", -5.0), ("eq250", 2.0), ("eq1k", -1.5), ("eq4k", 1.0), ("eq8k", 2.0),
            ("bass_on", 1.0), ("bass", 1.0), ("width_on", 1.0), ("width", 1.4), ("level_on", 1.0), ("level", -14.0), ("comp_on", 1.0), ("comp", 0.4),
        ],
    },
    Preset {
        id: "hall",
        values: &[("eq62", 1.0), ("eq250", -1.0), ("room_on", 1.0), ("room", 0.35), ("room_size", 0.8), ("surround_on", 1.0), ("surround", 0.3)],
    },
];

pub const MIC_PRESETS: &[Preset] = &[
    Preset { id: "clean", values: &[] },
    Preset {
        id: "voice",
        values: &[("agc_on", 1.0), ("agc", 0.5), ("deess_on", 1.0), ("deess", 0.4), ("voice_low", -1.0), ("voice_presence", 2.5)],
    },
    Preset {
        id: "stream",
        values: &[
            ("gate_on", 1.0), ("gate", -58.0), ("agc_on", 1.0), ("agc", 0.7), ("deess_on", 1.0), ("deess", 0.6),
            ("voice_low", 2.5), ("voice_presence", 3.0), ("voice_air", 3.0),
        ],
    },
    Preset {
        id: "noisy",
        values: &[("gate_on", 1.0), ("gate", -48.0), ("agc_on", 1.0), ("agc", 0.4), ("voice_low", -3.0), ("voice_presence", 3.0)],
    },
];

fn apply<const N: usize>(table: &[Control; N], presets: &[Preset], id: &str) -> Option<[f32; N]> {
    let p = presets.iter().find(|p| p.id == id)?;
    let mut v = defaults(table);
    for (name, value) in p.values {
        if let Some(i) = table.iter().position(|c| c.name == *name) {
            v[i] = *value;
        }
    }
    Some(v)
}

pub fn output_preset(id: &str) -> Option<[f32; crate::out::COUNT]> {
    apply(&OUTPUT_CONTROLS, OUTPUT_PRESETS, id)
}

pub fn mic_preset(id: &str) -> Option<[f32; crate::mic::COUNT]> {
    apply(&MIC_CONTROLS, MIC_PRESETS, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_names_real_controls_within_range() {
        for (table, presets) in [(&OUTPUT_CONTROLS[..], OUTPUT_PRESETS), (&MIC_CONTROLS[..], MIC_PRESETS)] {
            for p in presets {
                for (name, v) in p.values {
                    let c = table.iter().find(|c| c.name == *name).unwrap_or_else(|| panic!("{} {}", p.id, name));
                    assert!(*v >= c.min && *v <= c.max, "{} {}", p.id, name);
                }
            }
        }
        assert_eq!(output_preset("flat"), Some(defaults(&OUTPUT_CONTROLS)));
        assert!(output_preset("nope").is_none());
    }
}
