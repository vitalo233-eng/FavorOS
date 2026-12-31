//! How often the eyes of pictures are called open: `eyes MODELS FOLDER...`. A folder with people
//! whose eyes are open and one with closed eyes tell where the threshold belongs.
use favor_face::{engine::*, live::Eyes, look::OPEN, pic::Pic};
use std::path::Path;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let dir = Path::new(&a[0]);
    let (e, eyes) = (Engine::load(dir).unwrap(), Eyes::load(&dir.join(MODELS[4].0)).unwrap());
    for d in &a[1..] {
        let mut all = Vec::new();
        for f in std::fs::read_dir(d).unwrap().flatten() {
            let Ok(i) = image::open(f.path()) else { continue };
            // As large as a picture of the camera.
            let i = i.resize(720, 720, image::imageops::FilterType::Triangle).to_rgb8();
            let p = Pic { width: i.width() as usize, height: i.height() as usize, rgb: i.into_raw() };
            if let Some(face) = e.face(&p).unwrap().filter(|f| f.eyes() >= 36.0 && f.turned().abs() <= 0.35) {
                all.push(eyes.open(&p, &face).unwrap());
            }
        }
        let part = |t: f32| 100.0 * all.iter().filter(|o| **o >= t).count() as f32 / all.len().max(1) as f32;
        println!("{d}: {} faces, open from 0.12 {:.1} %, 0.14 {:.1} %, {OPEN} {:.1} %", all.len(), part(0.12), part(0.14), part(OPEN));
    }
}
