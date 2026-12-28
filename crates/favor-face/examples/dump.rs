//! dump MODELS OUT DIR... : every face of every picture, with both models and its quality.
use favor_face::{pic::Pic, who::*};
use std::{io::Write, path::*, sync::{atomic::*, Mutex}};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut jobs = Vec::new();
    for top in &a[3..] {
        let (top, step) = top.split_once('%').map_or((top.as_str(), 1), |(t, s)| (t, s.parse().unwrap()));
        let set = Path::new(top).file_name().unwrap().to_string_lossy().to_string();
        for d in std::fs::read_dir(top).unwrap().flatten() {
            if d.path().is_dir() {
                let mut f: Vec<_> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "jpg")).collect();
                f.sort();
                jobs.extend(f.into_iter().step_by(step).map(|f| (set.clone(), d.file_name().to_string_lossy().to_string(), f)));
            } else if d.path().extension().is_some_and(|e| e == "jpg") {
                jobs.push((set.clone(), d.path().file_stem().unwrap().to_string_lossy().to_string(), d.path()));
            }
        }
    }
    let out = Mutex::new((std::fs::File::create(format!("{}.tsv", a[2])).unwrap(), std::fs::File::create(format!("{}.bin", a[2])).unwrap()));
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| for _ in 0..10 { s.spawn(|| {
        let m = Path::new(&a[1]);
        let find = favor_face::detect::Detector::load(&m.join("yunet.onnx")).unwrap();
        let hf = Reader::load(&m.join("../models/auraface.onnx"), Kind::Centred).unwrap();
        let sf = Reader::load(&m.join("../models/sface.onnx"), Kind::Plain).unwrap();
        while let Some((set, who, f)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
            let Ok(i) = image::open(f) else { continue };
            let i = i.to_rgb8();
            let p = Pic { width: i.width() as usize, height: i.height() as usize, rgb: i.into_raw() };
            let l = find.faces(&p, 0.7).unwrap();
            if set != "frames" && l.len() != 1 { continue }
            let Some(x) = l.first() else { continue };
            if x.eyes() < 28.0 || x.sure < 0.85 { continue }
            let Some(up) = upright(&p, x) else { continue };
            let (h, s, w) = (hf.read(&up).unwrap(), sf.read(&up).unwrap(), 0.0f32);
            let mut o = out.lock().unwrap();
            writeln!(o.0, "{set}\t{who}\t{}\t{:.0}\t{:.3}\t{:.3}\t{w:.3}", f.display(), x.eyes(), x.turned(), x.nodded()).unwrap();
            o.1.write_all(&h.iter().chain(&s).flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        }
    }); });
}
