//! The strongest noise suppression of the microphone: DeepFilterNet 3 as a LADSPA plugin, a
//! link before `favor_mic` in the microphone chain (`favor_sound::engine`).
//!
//! The net takes 10 ms of sound at a time and, now and then, half of that to think, which is more
//! than a short block of PipeWire lasts. So it works in a thread of its own ([`worker`]), and the
//! sound thread only hands samples over and takes ready ones: it never waits.

mod ladspa;
// The file and not the crate: both are plugins, and each has a `ladspa_descriptor`.
#[allow(dead_code)]
#[path = "../../favor-dsp/src/meters.rs"]
mod meters;
mod queue;
pub mod worker;

/// Samples a second; the chain runs at no other rate.
pub const RATE: u32 = 48_000;
pub const LABEL: &str = "favor_denoise";
/// The only control: 0 leaves the sound alone, 1 takes away all noise.
pub const STRENGTH: &str = "strength";

/// The model (`os-builder/fetch-denoise-model.sh` puts it into the image).
pub const MODEL: &str = "/usr/share/favoros/denoise/DeepFilterNet3_onnx.tar.gz";
/// Another place of the model, for tests.
pub const MODEL_VARIABLE: &str = "FAVOR_DENOISE_MODEL";
/// The file for the readings (`favor_dsp::meters`): how much noise went away, dB ≤ 0.
pub const METERS_VARIABLE: &str = "FAVOR_DENOISE_METERS";

pub fn model() -> std::path::PathBuf {
    std::env::var_os(MODEL_VARIABLE).map(Into::into).unwrap_or_else(|| MODEL.into())
}

/// The most noise is lowered by at this strength (dB); 100 is without a limit.
pub fn limit_db(strength: f32) -> f32 {
    let s = strength.clamp(0.0, 1.0);
    if s > 0.995 {
        100.0
    } else {
        s * 50.0
    }
}
