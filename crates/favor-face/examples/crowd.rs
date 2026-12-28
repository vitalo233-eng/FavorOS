//! crowd DUMP IDS GROUPS: strangers taken for each other, by the kind of picture, the group of people and quality.
use favor_face::who::near;
use std::collections::*;
struct R { set: String, who: String, file: String, turned: f32, nodded: f32, w: f32, v: [Vec<f32>; 2] }
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let bin = std::fs::read(format!("{}.bin", a[1])).unwrap();
    let ids: HashMap<String, String> = std::fs::read_to_string(&a[2]).unwrap().lines().filter_map(|l| l.split_once('\t')).map(|(a, b)| (a.into(), b.into())).collect();
    let groups: HashMap<String, (String, String)> = std::fs::read_to_string(&a[3]).unwrap().lines().map(|l| { let f: Vec<&str> = l.split('\t').collect(); (f[0].into(), (f[1].into(), f[2].into())) }).collect();
    let mut rows: Vec<R> = std::fs::read_to_string(format!("{}.tsv", a[1])).unwrap().lines().zip(bin.chunks(640 * 4)).map(|(l, b)| {
        let f: Vec<&str> = l.split('\t').collect();
        let n: Vec<f32> = b.chunks(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        R { set: f[0].into(), who: f[1].into(), file: f[2].into(), turned: f[4].parse().unwrap(), nodded: f[5].parse().unwrap(), w: f[6].parse().unwrap(), v: [n[..512].to_vec(), n[512..].to_vec()] }
    }).collect();
    // The same people were filmed in several ways: folders whose straight pictures agree by the other model are one person.
    let mut mid: BTreeMap<String, Vec<f32>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.set == "frames" && r.turned.abs() < 0.25) { let m = mid.entry(r.who.clone()).or_insert_with(|| vec![0.0; 128]); m.iter_mut().zip(&r.v[1]).for_each(|(m, v)| *m += v); }
    for m in mid.values_mut() { let n = m.iter().map(|x| x * x).sum::<f32>().sqrt(); m.iter_mut().for_each(|x| *x /= n); }
    let names: Vec<String> = mid.keys().cloned().collect();
    let mut one: HashMap<String, String> = HashMap::new();
    for (i, n) in names.iter().enumerate() {
        let same = names[..i].iter().find(|m| near(&mid[*m], &mid[n]) > 0.55).map(|m| one[m].clone()).unwrap_or(n.clone());
        one.insert(n.clone(), same);
    }
    let border: Vec<String> = names.iter().enumerate().flat_map(|(i, n)| names[..i].iter().map(move |m| (n, m))).map(|(n, m)| (near(&mid[n], &mid[m]), n, m)).filter(|x| (0.35..0.75).contains(&x.0)).map(|x| format!("{:.2} {} {}", x.0, x.1, x.2)).collect();
    println!("{} people in the recordings; unclear: {border:#?}", one.values().collect::<HashSet<_>>().len());
    for r in &mut rows { r.who = if r.set == "frames" { one.get(&r.who).cloned().unwrap_or(r.who.clone()) } else { ids.get(&r.who).cloned().unwrap_or(r.who.clone()) }; }
    // One person with two numbers, and a portrait of somebody else.
    rows.retain(|r| !["C000640", "J000137"].iter().any(|b| r.file.contains(b)));
    // The worst pair of pictures for each two people, for looking at.
    let lvl: Vec<&R> = rows.iter().filter(|r| r.set == "frames" && r.turned.abs() < 0.25 && (0.38..0.62).contains(&r.nodded)).collect();
    let mut worst: HashMap<(String, String), (f32, f32, String, String)> = HashMap::new();
    for i in 0..lvl.len() { for j in 0..i { if lvl[i].who != lvl[j].who {
        let (x, y) = if lvl[i].who < lvl[j].who { (lvl[i], lvl[j]) } else { (lvl[j], lvl[i]) };
        let c = near(&x.v[0], &y.v[0]);
        let e = worst.entry((x.who.clone(), y.who.clone())).or_insert((-1.0, 0.0, String::new(), String::new()));
        if c > e.0 { *e = (c, near(&x.v[1], &y.v[1]), x.file.clone(), y.file.clone()); }
    } } }
    let mut worst: Vec<_> = worst.into_values().filter(|w| w.0 >= 0.47).collect();
    worst.sort_by(|a, b| b.0.total_cmp(&a.0));
    std::fs::write(format!("{}.worst", a[1]), worst.iter().map(|w| format!("{:.3}\t{:.3}\t{}\t{}\n", w.0, w.1, w.2, w.3)).collect::<String>()).unwrap();
    let mut ws: Vec<f32> = rows.iter().filter(|r| r.set == "gpo").map(|r| r.w).collect(); ws.sort_by(f32::total_cmp);
    let mut wf: Vec<f32> = rows.iter().filter(|r| r.set == "frames").map(|r| r.w).collect(); wf.sort_by(f32::total_cmp);
    println!("weight: portraits 5% {:.1} half {:.1}; recordings 5% {:.1} half {:.1} 95% {:.1}", ws[ws.len() / 20], ws[ws.len() / 2], wf[wf.len() / 20], wf[wf.len() / 2], wf[wf.len() * 19 / 20]);
    let g = |r: &R| std::path::Path::new(&r.file).file_stem().and_then(|s| groups.get(&*s.to_string_lossy())).cloned().unwrap_or_default();
    for (m, name) in [(0, "hyperface"), (1, "sface")] {
        for (title, pick) in [
            ("portraits", Box::new(|r: &R| r.set == "gpo") as Box<dyn Fn(&R) -> bool>),
            ("portraits, women", Box::new(|r: &R| r.set == "gpo" && g(r).0 == "f")),
            ("portraits, black", Box::new(|r: &R| r.set == "gpo" && g(r).1 == "black")),
            ("portraits, black women", Box::new(|r: &R| r.set == "gpo" && g(r).1 == "black" && g(r).0 == "f")),
            ("public photos", Box::new(|r: &R| r.set == "pd")),
            ("recordings", Box::new(|r: &R| r.set == "frames" && r.turned.abs() < 0.35)),
            ("recordings, level", Box::new(|r: &R| r.set == "frames" && r.turned.abs() < 0.25 && (0.38..0.62).contains(&r.nodded))),
            ("recordings, level, weight 16", Box::new(|r: &R| r.set == "frames" && r.turned.abs() < 0.25 && (0.38..0.62).contains(&r.nodded) && r.w > 16.0)),
            ("recordings, level, weight 20", Box::new(|r: &R| r.set == "frames" && r.turned.abs() < 0.25 && (0.38..0.62).contains(&r.nodded) && r.w > 20.0)),
        ] {
            let of: Vec<&R> = rows.iter().filter(|r| pick(r)).collect();
            let (mut other, mut same) = (Vec::new(), Vec::new());
            let mut pairs: HashMap<(&str, &str), f32> = HashMap::new();
            for i in 0..of.len() { for j in 0..i {
                let c = near(&of[i].v[m], &of[j].v[m]);
                if of[i].who == of[j].who { same.push(c) } else { other.push(c); let k = if of[i].who < of[j].who { (&*of[i].who, &*of[j].who) } else { (&*of[j].who, &*of[i].who) }; let e = pairs.entry(k).or_insert(-1.0); *e = e.max(c); }
            } }
            other.sort_by(|a, b| b.total_cmp(a));
            let at = |f: f64| other.get((other.len() as f64 * f) as usize).copied().unwrap_or(9.0);
            let part = |l: f32| 100.0 * other.partition_point(|x| *x >= l) as f64 / other.len().max(1) as f64;
            let miss = |l: f32| 100.0 * same.iter().filter(|x| **x < l).count() as f64 / same.len().max(1) as f64;
            let limits = if m == 0 { [0.50, 0.53, 0.55, 0.60] } else { [0.40, 0.45, 0.48, 0.52] };
            println!("{name:9} {title:30} {:5} pictures, strangers {:7} best {:.3} 1e-3 {:.3} 1e-4 {:.3} | {}", of.len(), other.len(), at(0.0), at(1e-3), at(1e-4),
                limits.map(|l| format!("{l}: wrong {:.4}% pairs {}/{} refused {:.1}%", part(l), pairs.values().filter(|x| **x >= l).count(), pairs.len(), miss(l))).join(" | "));
        }
    }
}
