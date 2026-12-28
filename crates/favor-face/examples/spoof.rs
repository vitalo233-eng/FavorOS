//! Could a picture of the owner open the screen? Recordings of pictures, masks and live people go
//! through the very rule of the lock screen, and every face counts as the owner's.
//! `spoof MODELS FRAMES`: a folder of pictures (10 a second) for each recording.
use favor_face::{engine::*, look::*, pic::Pic};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

fn list(d: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let e = Engine::load(a[1].as_ref()).unwrap();
    let mut sums: BTreeMap<String, (u32, u32, u32, u32)> = BTreeMap::new();
    for d in list(&a[2]) {
        let all: Vec<Glance> = list(d.to_str().unwrap())
            .iter()
            .map(|p| {
                let i = image::open(p).unwrap().to_rgb8();
                let p = Pic { width: i.width() as usize, height: i.height() as usize, rgb: i.into_raw() };
                match e.face(&p).unwrap() {
                    None => Glance::Nobody,
                    Some(f) => match e.see(&p, f, TURN).unwrap() {
                        Err(h) => Glance::Unfit(h),
                        Ok(s) => Glance::Clear { live: s.live, open: s.open },
                    },
                }
            })
            .collect();
        let (mut looks, mut right) = (0, 0);
        // A look of 6.5 s from every second of the recording.
        for start in (0..all.len().saturating_sub(20)).step_by(10) {
            let mut l = Look::default();
            looks += 1;
            for (i, g) in all[start..].iter().take(65).enumerate() {
                let now = Duration::from_millis(100 * i as u64);
                let mut w = l.next(*g, now);
                // An answer comes for every third picture.
                if w == Word::Looking(None) && i % 3 == 0 {
                    w = l.answer(1.0, l.number(), now);
                }
                if w == Word::Right {
                    right += 1;
                    break;
                }
            }
        }
        if looks == 0 {
            continue;
        }
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        let kind = name.split('_').take(if name.starts_with("attack") { 2 } else { 1 }).collect::<Vec<_>>().join(" ");
        let s = sums.entry(kind).or_default();
        *s = (s.0 + 1, s.1 + (right > 0) as u32, s.2 + looks, s.3 + right);
    }
    for (k, (n, passed, looks, right)) in sums {
        println!("{k}: {passed} of {n} recordings, {right} of {looks} looks");
    }
}
