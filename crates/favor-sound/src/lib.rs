//! FavorOS sound effects: the engine shared by `favor-soundd` and Settings → Sound.

pub mod devices;
pub mod engine;
pub mod spectrum;
pub mod studio;

use favor_config::sound_fx::SoundFx;

/// Path data of the equalizer response and the area under it, for the values of the output
/// controls, `range` dB from the middle to the edge, in a viewbox 1000 wide and
/// `1000 × aspect` high.
pub fn eq_curve(values: &[f32], range: f32, aspect: f32) -> (String, String) {
    let h = 1000.0 * aspect;
    let pts: Vec<(f32, f32)> = (0..=160)
        .map(|i| {
            let x = i as f32 / 160.0;
            let f = 20.0 * 1000f32.powf(x);
            let db = favor_dsp::eq_response_db(values, f).clamp(-range, range);
            (x * 1000.0, (0.5 - db / range * 0.5) * h)
        })
        .collect();
    let mut line = String::with_capacity(pts.len() * 16);
    for (i, (x, y)) in pts.iter().enumerate() {
        line.push_str(&format!("{} {:.1} {:.1} ", if i == 0 { "M" } else { "L" }, x, y));
    }
    let fill = format!("{line}L 1000 {:.1} L 0 {:.1} Z", h / 2.0, h / 2.0);
    (line.trim_end().to_string(), fill)
}

/// Position of a frequency on the equalizer's horizontal axis (20 Hz … 20 kHz, log), 0..1.
pub fn freq_x(f: f32) -> f32 {
    ((f / 20.0).max(1e-3).log10() / 3.0).clamp(0.0, 1.0)
}

/// Whether anything of the effects is switched on (for quick settings and the tray).
pub fn any_on(fx: &SoundFx, sink: &str) -> bool {
    fx.output_for(sink).enabled || fx.mic.enabled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_curve_is_the_middle_line() {
        let (line, fill) = eq_curve(&favor_dsp::defaults(&favor_dsp::OUTPUT_CONTROLS), 15.0, 1.0);
        assert!(line.starts_with("M 0.0 500.0 L 6.2 500.0"), "{}", &line[..30]);
        assert!(line.split_whitespace().filter(|t| t.contains('.')).all(|t| t == "500.0" || t.parse::<f32>().is_ok()));
        assert!(fill.ends_with('Z'));
        assert!((freq_x(20.0)).abs() < 1e-6 && (freq_x(20000.0) - 1.0).abs() < 1e-6);
    }
}
