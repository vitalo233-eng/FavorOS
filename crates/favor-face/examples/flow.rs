//! The whole way on recorded pictures: flow MODELS FRAMES. Learns every «real_*» folder, then
//! lets every folder look at every face learnt.
use favor_face::{engine::*, learn::*, look::*, pic::Pic};
use std::{path::*, sync::{atomic::*, Mutex}, time::Duration};
fn pics(d: &Path) -> Vec<Pic> {
    let mut f: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.path()).collect();
    f.sort();
    f.iter().map(|f| { let i = image::open(f).unwrap().to_rgb8(); Pic { width: i.width() as usize, height: i.height() as usize, rgb: i.into_raw() } }).collect()
}
enum One { None, Bad(Hint), Ok(f32, f32, f32, Vec<f32>) }
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let m = Path::new(&a[1]);
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&a[2]).unwrap().flatten().map(|e| e.path()).filter(|p| std::fs::read_dir(p).unwrap().count() > 10).collect();
    dirs.sort();
    let next = AtomicUsize::new(0);
    let kept = Mutex::new(Vec::new());
    let looks = Mutex::new(Vec::new());
    std::thread::scope(|s| for _ in 0..8 { s.spawn(|| {
        let e = Engine::load(m).unwrap();
        while let Some(d) = dirs.get(next.fetch_add(1, Ordering::Relaxed)) {
            let name = d.file_name().unwrap().to_string_lossy().to_string();
            let (mut l, mut hints) = (Learn::default(), std::collections::HashMap::<String, u32>::new());
            let (mut row, mut done, mut round) = (Vec::new(), None, 0);
            for (i, p) in pics(d).iter().enumerate() {
                let Some(f) = e.face(p).unwrap() else { row.push(One::None); continue };
                row.push(match e.see(p, f, TURN).unwrap() { Err(h) => One::Bad(h), Ok(s) => One::Ok(s.live, s.open, 0.0, e.who(&s).unwrap()) });
                if done.is_some() { continue }
                match e.see(p, f, 0.75).unwrap() {
                    Err(h) => *hints.entry(format!("{h:?}")).or_default() += 1,
                    Ok(s) => { let st = l.next(&s, |s| e.who(s)).unwrap(); if l.is_round() { round += 1 } *hints.entry(format!("{st:?}")).or_default() += 1; if st == Step::Done { done = Some(i) } }
                }
            }
            println!("learn {name}: {done:?} ring {} after {round} {hints:?}", l.filled().iter().filter(|b| **b).count());
            if l.is_round() && name.starts_with("real") { kept.lock().unwrap().push((name.clone(), l.result())); }
            looks.lock().unwrap().push((name, row));
        }
    }); });
    let (kept, mut looks) = (kept.into_inner().unwrap(), looks.into_inner().unwrap());
    looks.sort_by(|a, b| a.0.cmp(&b.0));
    let mut count = std::collections::BTreeMap::<(String, String), u32>::new();
    for (who, k) in &kept {
        for (name, row) in &looks {
            // Looks of five seconds, ten pictures a second.
            for part in row.chunks(50).filter(|p| p.len() >= 20) {
                let mut l = Look::default();
                let mut word = None;
                for (i, o) in part.iter().enumerate() {
                    let g = match o { One::None => Glance::Nobody, One::Bad(h) => Glance::Unfit(*h), One::Ok(live, open, ..) => Glance::Clear { live: *live, open: *open } };
                    let mut w = l.next(g, Duration::from_millis(100 * i as u64));
                    // The answer takes as long as two or three pictures.
                    if let (Word::Looking(None), One::Ok(_, _, _, v), true) = (w, o, i % 3 == 0) { w = l.answer(nearest(k, v), l.number(), Duration::from_millis(100 * i as u64)); }
                    if matches!(w, Word::Right | Word::Wrong) { word = Some((w, i)); break }
                }
                let near: Vec<f32> = part.iter().filter_map(|o| if let One::Ok(_, _, _, v) = o { Some(nearest(k, v)) } else { None }).collect();
                let best = near.iter().cloned().fold(-1.0, f32::max);
                if name != who && best > 0.45 { println!("  near: {who} {name} best {best:.3}, {} of {} above", near.iter().filter(|n| **n >= NEAR).count(), near.len()); }
                let kind = if name == who { "self".to_string() } else { format!("other-{}", name.split('_').next().unwrap()) };
                let end = word.map_or(format!("{:?}", l.end()), |w| format!("{:?}", w.0));
                if name == who { println!("  {who} looks: {end} after {:?}", word.map(|w| w.1)); }
                *count.entry((kind, end)).or_default() += 1;
            }
        }
    }
    println!("{count:#?}");
}
