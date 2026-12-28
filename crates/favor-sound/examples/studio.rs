//! Runs the model of Settings → Sound without its interface and prints what the page would
//! show, for trying the effects in a PipeWire of its own:
//! `cargo run -p favor-sound --example studio -- fx 8 preset=music bass_on=1 compare@4 echo`.
//! Pages: eq, fx, mic. `name@seconds` presses "hear the original" for a second at that time; `strong@seconds`
//! and `standard@seconds` change the kind of noise suppression.
use std::time::{Duration, Instant};

use favor_dsp::{MIC_CONTROLS, OUTPUT_CONTROLS};
use favor_sound::studio::{Studio, PAGE_EQ, PAGE_FX, PAGE_MIC};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let page = match args.first().map(String::as_str) {
        Some("mic") => PAGE_MIC,
        Some("eq") => PAGE_EQ,
        _ => PAGE_FX,
    };
    let seconds: f32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(5.0);
    let mut s = Studio::new(favor_config::favor_root());
    let mut compare = None;
    let mut kinds: Vec<(f32, bool)> = Vec::new();
    for a in &args {
        if let Some(t) = a.strip_prefix("compare@") {
            compare = t.parse::<f32>().ok();
        } else if let Some((kind @ ("strong" | "standard"), t)) = a.split_once('@') {
            kinds.extend(t.parse::<f32>().ok().map(|t| (t, kind == "strong")));
        } else if let Some(id) = a.strip_prefix("preset=") {
            if page == PAGE_MIC { s.set_mic_preset(id) } else { s.set_preset(id) }
        } else if a == "echo" {
            s.set_echo(true);
        } else if a == "strong" {
            s.set_strong(true);
        } else if let Some((name, v)) = a.split_once('=') {
            let Ok(v) = v.parse() else { continue };
            if let Some(i) = OUTPUT_CONTROLS.iter().position(|c| c.name == name) {
                s.set_out(i, v);
            } else if let Some(i) = MIC_CONTROLS.iter().position(|c| c.name == name) {
                s.set_mic(i, v);
            }
        }
    }
    s.flush();
    let start = Instant::now();
    let mut said = Instant::now();
    while start.elapsed().as_secs_f32() < seconds {
        let t = start.elapsed().as_secs_f32();
        s.compare(compare.is_some_and(|c| (c..c + 1.0).contains(&t)));
        kinds.retain(|&(at, strong)| {
            let due = t >= at;
            if due {
                println!("{t:4.1} s  {}", if strong { "maximum" } else { "standard" });
                s.set_strong(strong);
            }
            !due
        });
        let up = s.tick(page);
        if said.elapsed() > Duration::from_millis(500) {
            said = Instant::now();
            let mean = |v: &Option<Vec<f32>>| v.as_ref().map(|v| v.iter().sum::<f32>() / v.len() as f32).unwrap_or(-1.0);
            print!("{t:4.1} s  before {:.2} after {:.2}", mean(&up.before), mean(&up.spectrum));
            if let Some(Some(m)) = up.out_live {
                print!("  {:.0} LUFS {:+.1} dB, limiter {:.1}, width {:.2}, bass {:.3}, peaks {:.2} → {:.2}", m.loudness, m.level_gain, m.limiter, m.width, m.bass, m.input[0], m.output[0]);
            }
            if let Some(Some(m)) = up.mic_live {
                print!("  voice {:.2} noise {:.0} agc {:+.1} deess {:.1}, peaks {:.3} → {:.3}", m.voice, m.noise, m.agc, m.deess, m.input, m.output);
            }
            println!();
        }
        std::thread::sleep(Duration::from_millis(33));
    }
}
