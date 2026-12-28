//! How much of one core the chains take: `cargo run --release -p favor-dsp --example cost`.
use favor_dsp::{defaults, mic, out, output::OutputChain, voice::MicChain, MIC_CONTROLS, OUTPUT_CONTROLS};
use std::time::Instant;

fn main() {
    const S: usize = 20;
    let src: Vec<f32> = (0..48000 * S)
        .map(|i| {
            let t = i as f32 / 48000.0;
            ((t * 345.0).sin() * 0.3 + (t * 9100.0).sin() * 0.1 + (t * 41000.0).sin() * 0.05) * (0.6 + 0.4 * (t * 9.0).sin())
        })
        .collect();
    let share = |t: Instant| t.elapsed().as_secs_f32() / S as f32 * 100.0;
    let run = |name: &str, v: &[f32]| {
        let mut c = OutputChain::new(48000.0);
        c.set_now(v);
        let (mut l, mut r) = (src.clone(), src.clone());
        let t = Instant::now();
        for (a, b) in l.chunks_mut(1024).zip(r.chunks_mut(1024)) {
            c.run(a, b);
        }
        println!("{name:10} {:.2} %", share(t));
    };
    let base = defaults(&OUTPUT_CONTROLS);
    run("limiter", &base);
    let mut all = base;
    for i in (0..out::COUNT).filter(|i| OUTPUT_CONTROLS[*i].toggle) {
        let mut v = base;
        v[i] = 1.0;
        all[i] = 1.0;
        run(OUTPUT_CONTROLS[i].name, &v);
    }
    for b in 0..10 {
        all[out::EQ + b] = 3.0;
    }
    run("everything", &all);
    let mut v = defaults(&MIC_CONTROLS);
    for i in (0..mic::COUNT).filter(|i| MIC_CONTROLS[*i].toggle) {
        v[i] = 1.0;
    }
    let mut c = MicChain::new(48000.0);
    c.set_now(&v);
    let mut x = src.clone();
    let t = Instant::now();
    x.chunks_mut(1024).for_each(|b| c.run(b));
    println!("microphone {:.2} %", share(t));
}
