//! A recording through the plugin's thread at the pace of the sound card:
//! `cargo run --release -p favor-denoise --example realtime -- IN.f32 OUT.f32 [BLOCK] [STRENGTH]`
//! (raw mono floats, 48 kHz; the model: `FAVOR_DENOISE_MODEL`).

use favor_denoise::worker::Denoiser;
use std::time::{Duration, Instant};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let block: usize = a.get(3).map_or(256, |v| v.parse().unwrap());
    let mut x: Vec<f32> =
        std::fs::read(&a[1]).unwrap().chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let mut d = Denoiser::new(favor_denoise::model(), None).unwrap();
    d.set_strength(a.get(4).map_or(1.0, |v| v.parse().unwrap()));
    while !d.is_ready() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let start = Instant::now();
    let (mut longest, mut late) = (Duration::ZERO, Duration::ZERO);
    let mut gaps = Vec::new();
    for (i, b) in x.chunks_mut(block).enumerate() {
        let at = start + Duration::from_secs_f64((i * block) as f64 / 48000.0);
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
        let t = Instant::now();
        late = late.max(t - at);
        let before = d.gaps();
        d.run(b);
        longest = longest.max(t.elapsed());
        if d.gaps() > before {
            gaps.push(((i * block / 480) as f32 / 100.0, (t - at).as_micros()));
        }
    }
    println!("blocks of {block}: the longest took {longest:?}, {} steps went past the net", d.went_past());
    println!("  this program woke up to {late:?} late; gaps at (second, late by, us): {gaps:?}");
    std::fs::write(&a[2], x.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
}
