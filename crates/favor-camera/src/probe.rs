//! `favor-camera probe`: what cameras there are and what they give, in numbers. Keeps no picture.

use crate::camera::{self, Kind, SensorRun};
use crate::burst;
use crate::control::{Stats, CELLS};
use crate::tuning::Tuning;
use crate::hw::v4l::{fourcc_name, Layout, Raw};
use std::time::{Duration, Instant};

pub fn run(try_them: bool) {
    let all = camera::all();
    println!("cameras: {}", all.len());
    for c in &all {
        println!("\n{} | {:?} | turned {}", c.id, c.side, c.rotation);
        match &c.kind {
            Kind::Ready { node, modes } => {
                println!("  gives a picture, {}", node.display());
                for m in modes.iter().take(12) {
                    println!("  {}x{} {} {:.0} fps", m.width, m.height, fourcc_name(m.format), m.fps);
                }
            }
            Kind::Sensor { sensor, lens, flash, modes, .. } => {
                println!("  bare sensor {}, lens {lens:?}, flash {flash:?}", sensor.display());
                for m in modes {
                    println!("  {}x{} {:?}", m.width, m.height, m.raw);
                }
                if try_them {
                    for m in modes {
                        if let Err(e) = measure(c, *m) {
                            println!("  {}x{}: {e}", m.width, m.height);
                        }
                    }
                }
            }
        }
    }
}

fn measure(c: &camera::Camera, m: camera::SensorMode) -> std::io::Result<()> {
    let t = Instant::now();
    let mut run = SensorRun::start(c, m, 6)?;
    let l = run.stream.layout;
    let lim = run.limits();
    println!("  {}x{} {} stride {}: {:.1} fps, line {:?}, light {:?}..{:?}, gain to {:.0}, lens {:?}", l.width, l.height, fourcc_name(l.format), l.stride, lim.fps, lim.line, lim.exposure.0, lim.exposure.1, lim.gain.1, run.lens());
    let set = run.expose(Duration::from_millis(10), 4.0);
    println!("    light {:?}, gain {:.2}", set.0, set.1);
    let mut first = None;
    let (mut n, mut lost, mut damaged, mut copy) = (0u32, 0u32, 0, Duration::ZERO);
    let mut before = None;
    let mut to = Vec::new();
    let from = Instant::now();
    while from.elapsed() < Duration::from_secs(2) {
        let Some(f) = run.stream.next(Duration::from_secs(1))? else {
            println!("    no frames");
            break;
        };
        first.get_or_insert_with(|| t.elapsed());
        lost += before.map_or(0, |b| f.sequence - b - 1);
        before = Some(f.sequence);
        damaged += f.damaged as u32;
        n += 1;
        let at = Instant::now();
        to.clear();
        to.extend_from_slice(run.stream.data(f.index));
        copy += at.elapsed();
        run.stream.give_back(f.index)?;
    }
    println!("    first after {first:?}, {:.1} fps, lost {lost}, damaged {damaged}, reading one takes {:?} for {} MB, dma {}", n as f32 / from.elapsed().as_secs_f32(), copy / n.max(1), to.len() / 1_000_000, run.stream.dma(0).is_some());
    let raw = m.raw;
    println!("    order {:?}, the four places of the grid: {:.0?}", raw.bayer, places(&to, l, raw));
    println!("    first lines {:.0?}, last {:.0?}", (0..8).map(|y| level(&to, l, raw, y)).collect::<Vec<_>>(), (l.height as usize - 4..l.height as usize).map(|y| level(&to, l, raw, y)).collect::<Vec<_>>());
    // What gains would make each part of the picture grey, against those of lights that exist.
    let t = Tuning::of(c.name.split(' ').next().unwrap_or(""));
    let set = run.expose(Duration::from_millis(33), 32.0);
    for _ in 0..6 {
        if let Some(f) = run.stream.next(Duration::from_secs(1))? {
            to.clear();
            to.extend_from_slice(run.stream.data(f.index));
            run.stream.give_back(f.index)?;
        }
    }
    let mut cells: Vec<[f32; 5]> = Stats::of(&to, l, raw, t.black).cells.iter().filter(|c| c.iter().all(|v| *v > 0.004)).map(|c| {
        let g = [c[1] / c[0], c[1] / c[2]];
        let k = t.kelvin(g);
        let e = t.gains(k);
        [c[1], g[0], g[1], k, (g[0] / e[0]).ln()]
    }).collect();
    cells.sort_by(|a, b| a[4].total_cmp(&b[4]));
    println!("    colours at gain {:.0}: {} parts of {}; (green, red gain, blue gain, kelvin, off green)", set.1, cells.len(), CELLS.0 * CELLS.1);
    for i in 0..=8 {
        if let Some(c) = cells.get((cells.len().max(1) - 1) * i / 8) {
            println!("      {:.3} {:.2} {:.2} {:.0} {:+.2}", c[0], c[1], c[2], c[3], c[4]);
        }
    }
    // The lens from one end to the other and back: one hill with the top at the same place.
    if let Some(r) = run.lens() {
        let e = run.expose(Duration::from_millis(20), 16.0);
        let way: Vec<i32> = (0..=16).map(|i| r.min + (r.max - r.min) * i / 16).collect();
        let mut two = Vec::new();
        for back in [false, true] {
            let mut line = Vec::new();
            for i in 0..way.len() {
                let at = way[if back { way.len() - 1 - i } else { i }];
                run.focus(at);
                let mut sharp = 0.0;
                for k in 0..5 {
                    if let Some(f) = run.stream.next(Duration::from_secs(1))? {
                        if k == 4 {
                            sharp = crate::control::sharpness(run.stream.data(f.index), l, raw, t.black, crate::sim::noise_at(&t, e.1), [0.5, 0.5], 0.2).v * 1e4;
                        }
                        run.stream.give_back(f.index)?;
                    }
                }
                line.push((at, sharp));
            }
            line.sort_by_key(|p| p.0);
            two.push(line);
        }
        println!("    lens at gain {:.0}, sharpness there and back:", e.1);
        for (a, b) in two[0].iter().zip(&two[1]) {
            println!("      {:4} {:8.2} {:8.2}", a.0, a.1, b.1);
        }
    }
    // Noise: how much two frames of the same thing differ, dark places against bright ones.
    for gain in [1.0, 4.0, 16.0, 64.0] {
        let set = run.expose(Duration::from_millis(33), gain);
        let mut two = [Vec::new(), Vec::new()];
        for i in 0..8 {
            if let Some(f) = run.stream.next(Duration::from_secs(1))? {
                if i > 5 {
                    two[i - 6].extend_from_slice(run.stream.data(f.index));
                }
                run.stream.give_back(f.index)?;
            }
        }
        let n = noise(&two[0], &two[1], l, raw, t.black);
        println!("    noise at gain {:.1}: {:.2e} of the light, {:.2e} always; a unit of gain {:.2e}, {:.2e}", set.1, n[0], n[1], n[0] / set.1, n[1] / set.1 / set.1);
    }
    // The shortest light is nearly none: what is left is the black of the sensor.
    for gain in [1.0, 4.0, 16.0, 64.0] {
        let set = run.expose(Duration::ZERO, gain);
        for _ in 0..6 {
            if let Some(f) = run.stream.next(Duration::from_secs(1))? {
                to.clear();
                to.extend_from_slice(run.stream.data(f.index));
                run.stream.give_back(f.index)?;
            }
        }
        println!("    black at gain {:.1}: {:.2?}", set.1, places(&to, l, raw));
    }
    Ok(())
}

/// Variance against light by the least squares over small places.
fn noise(a: &[u8], b: &[u8], l: Layout, raw: Raw, black: f32) -> [f32; 2] {
    if a.is_empty() || b.is_empty() {
        return [0.0; 2];
    }
    let full = ((1u32 << raw.bits) - 1) as f64 * (1.0 - black as f64);
    let low = ((1u32 << raw.bits) - 1) as f64 * black as f64;
    let w = l.width as usize;
    let (mut p, mut q) = (vec![0u16; w + 8], vec![0u16; w + 8]);
    let mut points = Vec::new();
    for y in (0..l.height as usize).step_by(24) {
        burst::line(a, l, raw, y, &mut p[..w]);
        burst::line(b, l, raw, y, &mut q[..w]);
        for (p, q) in p[..w].chunks_exact(256).zip(q[..w].chunks_exact(256)) {
            // Each colour by itself; a common step of light between the frames is not noise.
            for c in 0..2 {
                let d = || p.iter().zip(q).skip(c).step_by(2).map(|(a, b)| *a as f64 - *b as f64);
                let m = p.iter().zip(q).skip(c).step_by(2).map(|(a, b)| (*a as f64 + *b as f64) / 2.0).sum::<f64>() / 128.0;
                let o = d().sum::<f64>() / 128.0;
                let v = d().map(|d| (d - o).powi(2)).sum::<f64>() / 127.0 / 2.0;
                if m < low + full * 0.8 {
                    points.push(((m - low) / full, v / full / full));
                }
            }
        }
    }
    let n = points.len().max(1) as f64;
    let (mx, my) = (points.iter().map(|p| p.0).sum::<f64>() / n, points.iter().map(|p| p.1).sum::<f64>() / n);
    let k = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>() / points.iter().map(|p| (p.0 - mx).powi(2)).sum::<f64>().max(1e-12);
    [k as f32, (my - k * mx) as f32]
}

/// Average of the four places of the colour grid. The two greens are nearly the same; when two
/// others are, the kernel names the wrong order.
fn places(data: &[u8], l: Layout, raw: Raw) -> [f32; 4] {
    let (mut sum, mut n) = ([0f64; 4], 0f64);
    let mut v = vec![0u16; l.width as usize + 8];
    for y in (0..l.height as usize & !1).step_by(16) {
        for odd in 0..2 {
            burst::line(data, l, raw, y + odd, &mut v[..l.width as usize]);
            for p in v[..l.width as usize].chunks_exact(2) {
                sum[odd * 2] += p[0] as f64;
                sum[odd * 2 + 1] += p[1] as f64;
            }
        }
        n += l.width as f64 / 2.0;
    }
    sum.map(|s| (s / n.max(1.0)) as f32)
}

fn level(data: &[u8], l: Layout, raw: Raw, y: usize) -> f32 {
    let mut v = vec![0u16; l.width as usize + 8];
    burst::line(data, l, raw, y, &mut v[..l.width as usize]);
    v.iter().map(|p| *p as f32).sum::<f32>() / l.width as f32
}
