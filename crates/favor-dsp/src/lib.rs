//! FavorOS sound effects. A LADSPA library (`/usr/lib/ladspa/favor-dsp.so`) that PipeWire's
//! filter-chain loads, with two plugins:
//! - `favor_output` (stereo): even volume (EBU R128), equalizer of ten movable bands, bass,
//!   detail, air, speech clarity, virtual surround, stereo width, headphone crossfeed, room,
//!   night mode (four bands), limiter;
//! - `favor_mic` (mono): low cut, noise suppression (RNNoise), noise gate, automatic gain,
//!   de-esser, voice equalizer, gain, limiter.
//!
//! Detail and even volume come from Easy Effects (© 2017-2026 Wellington Wallace,
//! GPL-3.0-or-later), rewritten for one light plugin.
//!
//! The same tables of controls describe the plugin ports and are used by `favor-soundd` and
//! the Sound app, so names never drift apart.

pub mod crossfeed;
pub mod detail;
pub mod dynamics;
pub mod filters;
pub mod harmonics;
pub mod ladspa;
pub mod loudness;
pub mod meters;
pub mod multiband;
pub mod voice;
pub mod output;
pub mod presets;
pub mod reverb;

/// A control port.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Control {
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub toggle: bool,
}

const fn ctl(name: &'static str, min: f32, max: f32, default: f32) -> Control {
    Control { name, min, max, default, toggle: false }
}

const fn tog(name: &'static str, default: bool) -> Control {
    Control { name, min: 0.0, max: 1.0, default: if default { 1.0 } else { 0.0 }, toggle: true }
}

/// Centre frequencies of the equalizer bands (Hz).
pub const EQ_FREQS: [f32; 10] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
/// Width of each band as it starts (one octave).
pub const EQ_Q: f32 = 1.41;
pub const EQ_RANGE_DB: f32 = 12.0;

pub mod out {
    pub const PREAMP: usize = 0;
    pub const EQ: usize = 1; // ..EQ + 10
    pub const BASS_ON: usize = 11;
    pub const BASS: usize = 12;
    pub const DIALOG_ON: usize = 13;
    pub const DIALOG: usize = 14;
    pub const SURROUND_ON: usize = 15;
    pub const SURROUND: usize = 16;
    pub const CROSSFEED_ON: usize = 17;
    pub const CROSSFEED: usize = 18;
    pub const WIDTH_ON: usize = 19;
    pub const WIDTH: usize = 20;
    pub const ROOM_ON: usize = 21;
    pub const ROOM: usize = 22;
    pub const ROOM_SIZE: usize = 23;
    pub const COMP_ON: usize = 24;
    pub const COMP: usize = 25;
    pub const LIMITER_ON: usize = 26;
    pub const EQ_FREQ: usize = 27; // ..EQ_FREQ + 10
    pub const EQ_WIDTH: usize = 37; // ..EQ_WIDTH + 10
    pub const LEVEL_ON: usize = 47;
    pub const LEVEL: usize = 48;
    pub const DETAIL_ON: usize = 49;
    pub const DETAIL: usize = 50;
    pub const AIR_ON: usize = 51;
    pub const AIR: usize = 52;
    /// The sound as it came, equally late: only while the person compares, never saved.
    pub const BYPASS: usize = 53;
    pub const COUNT: usize = 54;
}

pub const OUTPUT_CONTROLS: [Control; out::COUNT] = [
    ctl("preamp", -12.0, 12.0, 0.0),
    ctl("eq31", -12.0, 12.0, 0.0),
    ctl("eq62", -12.0, 12.0, 0.0),
    ctl("eq125", -12.0, 12.0, 0.0),
    ctl("eq250", -12.0, 12.0, 0.0),
    ctl("eq500", -12.0, 12.0, 0.0),
    ctl("eq1k", -12.0, 12.0, 0.0),
    ctl("eq2k", -12.0, 12.0, 0.0),
    ctl("eq4k", -12.0, 12.0, 0.0),
    ctl("eq8k", -12.0, 12.0, 0.0),
    ctl("eq16k", -12.0, 12.0, 0.0),
    tog("bass_on", false),
    ctl("bass", 0.0, 1.0, 0.5),
    tog("dialog_on", false),
    ctl("dialog", 0.0, 1.0, 0.5),
    tog("surround_on", false),
    ctl("surround", 0.0, 1.0, 0.5),
    tog("crossfeed_on", false),
    ctl("crossfeed", 0.0, 1.0, 0.5),
    tog("width_on", false),
    ctl("width", 0.0, 2.0, 1.3),
    tog("room_on", false),
    ctl("room", 0.0, 1.0, 0.3),
    ctl("room_size", 0.0, 1.0, 0.4),
    tog("comp_on", false),
    ctl("comp", 0.0, 1.0, 0.5),
    tog("limiter_on", true),
    ctl("f31", 20.0, 20000.0, EQ_FREQS[0]),
    ctl("f62", 20.0, 20000.0, EQ_FREQS[1]),
    ctl("f125", 20.0, 20000.0, EQ_FREQS[2]),
    ctl("f250", 20.0, 20000.0, EQ_FREQS[3]),
    ctl("f500", 20.0, 20000.0, EQ_FREQS[4]),
    ctl("f1k", 20.0, 20000.0, EQ_FREQS[5]),
    ctl("f2k", 20.0, 20000.0, EQ_FREQS[6]),
    ctl("f4k", 20.0, 20000.0, EQ_FREQS[7]),
    ctl("f8k", 20.0, 20000.0, EQ_FREQS[8]),
    ctl("f16k", 20.0, 20000.0, EQ_FREQS[9]),
    ctl("q31", 0.3, 8.0, EQ_Q),
    ctl("q62", 0.3, 8.0, EQ_Q),
    ctl("q125", 0.3, 8.0, EQ_Q),
    ctl("q250", 0.3, 8.0, EQ_Q),
    ctl("q500", 0.3, 8.0, EQ_Q),
    ctl("q1k", 0.3, 8.0, EQ_Q),
    ctl("q2k", 0.3, 8.0, EQ_Q),
    ctl("q4k", 0.3, 8.0, EQ_Q),
    ctl("q8k", 0.3, 8.0, EQ_Q),
    ctl("q16k", 0.3, 8.0, EQ_Q),
    tog("level_on", false),
    // LUFS: what songs and films are brought to.
    ctl("level", -30.0, -10.0, -18.0),
    tog("detail_on", false),
    ctl("detail", 0.0, 1.0, 0.5),
    tog("air_on", false),
    ctl("air", 0.0, 1.0, 0.5),
    tog("bypass", false),
];

pub mod mic {
    pub const HPF_ON: usize = 0;
    pub const DENOISE_ON: usize = 1;
    pub const DENOISE: usize = 2;
    pub const GATE_ON: usize = 3;
    pub const GATE: usize = 4;
    pub const AGC_ON: usize = 5;
    pub const AGC: usize = 6;
    pub const VOICE_LOW: usize = 7;
    pub const VOICE_PRESENCE: usize = 8;
    pub const VOICE_AIR: usize = 9;
    pub const GAIN: usize = 10;
    pub const DEESS_ON: usize = 11;
    pub const DEESS: usize = 12;
    pub const COUNT: usize = 13;
}

pub const MIC_CONTROLS: [Control; mic::COUNT] = [
    tog("hpf_on", true),
    tog("denoise_on", true),
    ctl("denoise", 0.0, 1.0, 1.0),
    tog("gate_on", false),
    ctl("gate", -80.0, -20.0, -50.0),
    tog("agc_on", false),
    ctl("agc", 0.0, 1.0, 0.5),
    ctl("voice_low", -10.0, 10.0, 0.0),
    ctl("voice_presence", -10.0, 10.0, 0.0),
    ctl("voice_air", -10.0, 10.0, 0.0),
    ctl("gain", -12.0, 24.0, 0.0),
    tog("deess_on", false),
    ctl("deess", 0.0, 1.0, 0.5),
];

pub fn defaults<const N: usize>(table: &[Control; N]) -> [f32; N] {
    let mut v = [0f32; N];
    for (o, c) in v.iter_mut().zip(table) {
        *o = c.default;
    }
    v
}

/// Equalizer response (dB) at `freq` for the values of the output controls.
pub fn eq_response_db(values: &[f32], freq: f32) -> f32 {
    let rate = 48000.0;
    let at = |i: usize| values.get(i).copied().unwrap_or(OUTPUT_CONTROLS[i].default);
    at(out::PREAMP)
        + (0..10)
            .filter(|b| at(out::EQ + b).abs() > 1e-4)
            .map(|b| {
                filters::Coefs::design(filters::Shape::Peaking, at(out::EQ_FREQ + b), at(out::EQ_WIDTH + b), at(out::EQ + b), rate)
                    .response_db(freq, rate)
            })
            .sum::<f32>()
}
