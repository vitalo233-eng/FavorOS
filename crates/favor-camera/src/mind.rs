//! What the camera recognises by itself, on this machine and nowhere else: faces, and people
//! against what is behind them. Without the larger model the camera works, only not in portraits.

use crate::code::{self, Code};
use rten::{Model, RunOptions, ThreadPool, ValueOrView};
use rten_tensor::prelude::*;
use rten_tensor::{Tensor, TensorView};
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

/// A small picture, upright, as RGBA rows.
#[derive(Clone)]
pub struct Small {
    pub px: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Face {
    /// Left, top, width and height, of one.
    pub at: [f32; 4],
    pub sure: f32,
}

impl Face {
    pub fn middle(&self) -> [f32; 2] {
        [self.at[0] + self.at[2] / 2.0, self.at[1] + self.at[3] / 2.0]
    }
    fn size(&self) -> f32 {
        self.at[2] * self.at[3]
    }
}

/// How many processors a live picture may take: the rest is for everything else.
fn hands(all: bool) -> Arc<ThreadPool> {
    let n = std::thread::available_parallelism().map_or(2, |n| n.get());
    Arc::new(ThreadPool::with_num_threads(if all { n.min(8) } else { (n / 3).clamp(1, 4) }))
}

/// A model that comes with the system.
fn model(name: &str) -> Option<PathBuf> {
    let own = std::env::var_os("FAVOR_CAMERA_MODELS").map(PathBuf::from);
    Some(own.unwrap_or_else(|| PathBuf::from("/usr/share/favoros/camera")).join(name)).filter(|p| p.exists())
}

struct Net {
    model: Model,
    pool: Arc<ThreadPool>,
}

impl Net {
    fn run(&self, x: TensorView<f32>, names: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        let id = *self.model.input_ids().first().ok_or("a model without a way in")?;
        let outs: Vec<_> = if names.is_empty() {
            self.model.output_ids().to_vec()
        } else {
            names.iter().map(|n| self.model.node_id(n).map_err(|e| e.to_string())).collect::<Result<_, _>>()?
        };
        let opts = RunOptions::default().with_thread_pool(Some(self.pool.clone()));
        let r = self.model.run(vec![(id, ValueOrView::from(x.as_dyn()))], &outs, Some(opts)).map_err(|e| e.to_string())?;
        r.iter().map(|v| TensorView::<f32>::try_from(v).map(|t| t.iter().copied().collect()).map_err(|e| e.to_string())).collect()
    }
}

/// Finds faces (YuNet, MIT licence; its input is made 320 pixels wide instead of 640, for a live
/// picture a quarter of the work finds the same people).
pub struct Faces(Net);

pub const FACE_SIDE: usize = 320;

impl Faces {
    pub fn new() -> Result<Self, String> {
        static MODEL: &[u8] = include_bytes!("../models/yunet.onnx");
        Ok(Self(Net { model: Model::load_static_slice(MODEL).map_err(|e| e.to_string())?, pool: hands(false) }))
    }

    pub fn find(&self, s: &Small) -> Result<Vec<Face>, String> {
        // The model takes one size: the picture lies in its corner, the rest is black.
        let k = (FACE_SIDE as f32 / s.w.max(s.h) as f32).max(1e-3);
        let (w, h) = ((s.w as f32 * k) as usize, (s.h as f32 * k) as usize);
        let mut data = vec![0f32; 3 * FACE_SIDE * FACE_SIDE];
        for y in 0..h.min(FACE_SIDE) {
            let row = ((y as f32 / k) as usize).min(s.h as usize - 1) * s.w as usize;
            for x in 0..w.min(FACE_SIDE) {
                let p = (row + ((x as f32 / k) as usize).min(s.w as usize - 1)) * 4;
                for c in 0..3 {
                    data[c * FACE_SIDE * FACE_SIDE + y * FACE_SIDE + x] = s.px[p + 2 - c] as f32;
                }
            }
        }
        let x = Tensor::from_data(&[1, 3, FACE_SIDE, FACE_SIDE], data);
        let mut all = Vec::new();
        for step in [8usize, 16, 32] {
            let names = ["cls", "obj", "bbox"].map(|n| format!("{n}_{step}"));
            all.push((step, names));
        }
        let names: Vec<&str> = all.iter().flat_map(|a| a.1.iter().map(|s| s.as_str())).collect();
        let out = self.0.run(x.view().as_dyn(), &names)?;
        let mut found = Vec::new();
        for (i, (step, _)) in all.iter().enumerate() {
            let [cls, obj, bbox] = &out[i * 3..i * 3 + 3] else { continue };
            found.extend(boxes(cls, obj, bbox, *step, [k * s.w as f32, k * s.h as f32]));
        }
        Ok(apart(found))
    }
}

/// The faces of one scale. `full` is the size of the picture inside what the model saw.
fn boxes(cls: &[f32], obj: &[f32], bbox: &[f32], step: usize, full: [f32; 2]) -> Vec<Face> {
    let across = FACE_SIDE / step;
    let s = step as f32;
    cls.iter()
        .zip(obj)
        .zip(bbox.chunks_exact(4))
        .enumerate()
        .filter_map(|(i, ((c, o), b))| {
            let sure = (c.clamp(0.0, 1.0) * o.clamp(0.0, 1.0)).sqrt();
            if sure < 0.7 {
                return None;
            }
            let (x, y) = (((i % across) as f32 + b[0]) * s, ((i / across) as f32 + b[1]) * s);
            let (w, h) = (b[2].exp() * s, b[3].exp() * s);
            Some(Face { at: [(x - w / 2.0) / full[0], (y - h / 2.0) / full[1], w / full[0], h / full[1]], sure })
        })
        .collect()
}

/// One box for each face: the surest one of those that lie on each other.
fn apart(mut all: Vec<Face>) -> Vec<Face> {
    all.sort_by(|a, b| b.sure.total_cmp(&a.sure));
    let mut out: Vec<Face> = Vec::new();
    for f in all {
        let on = |o: &Face| both(&o.at, &f.at) > 0.3;
        if out.len() < 12 && !out.iter().any(on) {
            out.push(f);
        }
    }
    out
}

/// The face the picture is of: large and near the middle, and the same one as before if in doubt.
pub fn main_face(all: &[Face], before: Option<[f32; 2]>) -> Option<Face> {
    let worth = |f: &Face| {
        let m = f.middle();
        let far = (m[0] - 0.5).hypot(m[1] - 0.5);
        let same = before.is_some_and(|b| (m[0] - b[0]).hypot(m[1] - b[1]) < f.at[2].max(f.at[3]) * 0.6);
        f.size() * (1.2 - far) * if same { 1.8 } else { 1.0 }
    };
    all.iter().copied().max_by(|a, b| worth(a).total_cmp(&worth(b)))
}

/// A thing of a kind the network knows (0 is a person, 41 a cup, and so on: the 80 of COCO).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thing {
    /// Left, top, width and height, of one.
    pub at: [f32; 4],
    pub kind: usize,
    pub sure: f32,
}

impl Thing {
    pub fn middle(&self) -> [f32; 2] {
        [self.at[0] + self.at[2] / 2.0, self.at[1] + self.at[3] / 2.0]
    }
    fn size(&self) -> f32 {
        self.at[2] * self.at[3]
    }
}

/// Finds things and their edges (NanoDet-Plus, Apache 2.0). Asked only about what someone pointed at.
pub struct Things(Net);

/// The picture is stretched to a square, as it was when the network learned.
pub const THING_SIDE: usize = 416;
const KINDS: usize = 80;
/// Each edge is told as a spread over so many steps.
const EDGE: usize = 8;

impl Things {
    fn file() -> Option<PathBuf> {
        model("things.onnx")
    }

    pub fn there() -> bool {
        Self::file().is_some()
    }

    pub fn load() -> Result<Self, String> {
        let p = Self::file().ok_or("no model of things")?;
        Ok(Self(Net { model: Model::load_file(p).map_err(|e| e.to_string())?, pool: hands(false) }))
    }

    /// The picture must have `THING_SIDE` on both sides.
    pub fn find(&self, s: &Small) -> Result<Vec<Thing>, String> {
        let n = THING_SIDE * THING_SIDE;
        if s.px.len() != n * 4 {
            return Err("a picture of another size".into());
        }
        let mut data = vec![0f32; n * 3];
        for (i, p) in s.px.chunks_exact(4).enumerate() {
            for (c, (mean, wide)) in [(103.53, 57.375), (116.28, 57.12), (123.675, 58.395)].into_iter().enumerate() {
                data[c * n + i] = (p[2 - c] as f32 - mean) / wide;
            }
        }
        let x = Tensor::from_data(&[1, 3, THING_SIDE, THING_SIDE], data);
        let out = self.0.run(x.view().as_dyn(), &[])?.into_iter().next().ok_or("nothing came out")?;
        things(&out)
    }
}

/// What the numbers of the network say, one row for each cell of its four grids.
fn things(out: &[f32]) -> Result<Vec<Thing>, String> {
    let cells: usize = [8, 16, 32, 64].iter().map(|s| THING_SIDE.div_ceil(*s).pow(2)).sum();
    if out.len() != cells * (KINDS + 4 * EDGE) {
        return Err("numbers of another network".into());
    }
    let (mut rows, mut all) = (out.chunks_exact(KINDS + 4 * EDGE), Vec::new());
    for step in [8usize, 16, 32, 64] {
        let across = THING_SIDE.div_ceil(step);
        for (i, r) in rows.by_ref().take(across * across).enumerate() {
            let (kind, sure) = r[..KINDS].iter().copied().enumerate().fold((0, 0.0), |a, b| if b.1 > a.1 { b } else { a });
            if sure < 0.35 {
                continue;
            }
            let c = [(i % across * step) as f32, (i / across * step) as f32];
            let e: Vec<f32> = r[KINDS..].chunks_exact(EDGE).map(|e| {
                let top = e.iter().copied().fold(f32::MIN, f32::max);
                let (sum, far) = e.iter().enumerate().fold((0.0, 0.0), |a, (k, v)| { let w = (v - top).exp(); (a.0 + w, a.1 + w * k as f32) });
                far / sum * step as f32
            }).collect();
            let of = |v: f32| (v / THING_SIDE as f32).clamp(0.0, 1.0);
            let (l, t, r, b) = (of(c[0] - e[0]), of(c[1] - e[1]), of(c[0] + e[2]), of(c[1] + e[3]));
            all.push(Thing { at: [l, t, r - l, b - t], kind, sure });
        }
    }
    all.sort_by(|a: &Thing, b| b.sure.total_cmp(&a.sure));
    let mut kept: Vec<Thing> = Vec::new();
    for f in all {
        if kept.len() < 32 && !kept.iter().any(|o| o.kind == f.kind && both(&o.at, &f.at) > 0.6) {
            kept.push(f);
        }
    }
    Ok(kept)
}

/// How much two boxes are the same one: what they share of what they cover.
fn both(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let side = |i: usize| ((a[i] + a[i + 2]).min(b[i] + b[i + 2]) - a[i].max(b[i])).max(0.0);
    let on = side(0) * side(1);
    on / (a[2] * a[3] + b[2] * b[3] - on).max(1e-9)
}

/// The thing under a finger: the smallest one there, for a cup stands on a table. One that fills
/// the picture is a background.
pub fn pointed(all: &[Thing], at: [f32; 2]) -> Option<Thing> {
    let on = |t: &&Thing| (0..2).all(|i| at[i] >= t.at[i] - 0.01 && at[i] <= t.at[i] + t.at[i + 2] + 0.01) && t.size() < 0.7;
    all.iter().filter(on).min_by(|a, b| a.size().total_cmp(&b.size())).copied()
}

/// Kinds the network takes for each other from one look to the next: cars, animals, what one drinks
/// from, seats, screens.
fn akin(a: usize, b: usize) -> bool {
    let kin: [&[usize]; 5] = [&[2, 5, 7], &[15, 16, 17, 18, 19, 21], &[39, 40, 41, 45, 75], &[56, 57, 59], &[62, 63, 67]];
    a == b || kin.iter().any(|k| k.contains(&a) && k.contains(&b))
}

/// The same thing found again: of its kind, about as large, and where it was if it is `seen`.
pub fn again(all: &[Thing], kind: usize, at: [f32; 2], wide: f32, seen: bool) -> Option<Thing> {
    let far = |t: &Thing| (t.middle()[0] - at[0]).hypot(t.middle()[1] - at[1]);
    let like = |t: &&Thing| akin(t.kind, kind) && (0.4..2.5).contains(&(t.at[2] / wide.max(1e-3))) && (!seen || far(t) < t.at[2].max(t.at[3]) * 0.6);
    all.iter().filter(like).min_by(|a, b| far(a).total_cmp(&far(b))).copied()
}

/// Tells people from what is behind them (MODNet, Apache 2.0).
pub struct Cutout(Net);

impl Cutout {
    fn file() -> Option<PathBuf> {
        model("modnet.onnx")
    }

    /// Whether portraits are possible here.
    pub fn there() -> bool {
        Self::file().is_some()
    }

    /// `photo`: with everything the processor has.
    pub fn load(photo: bool) -> Result<Self, String> {
        let p = Self::file().ok_or("no model of people")?;
        Ok(Self(Net { model: Model::load_file(p).map_err(|e| e.to_string())?, pool: hands(photo) }))
    }

    /// The size a picture must have, `short` pixels on its shorter side.
    pub fn size(w: u32, h: u32, short: u32) -> (u32, u32) {
        let k = short as f32 / w.min(h).max(1) as f32;
        let to = |v: u32| (((v as f32 * k / 32.0).round() as u32).max(1) * 32).min(1024);
        (to(w), to(h))
    }

    /// How much of each pixel is a person. The sides must be those of `size`.
    pub fn find(&self, s: &Small) -> Result<Vec<f32>, String> {
        let n = (s.w * s.h) as usize;
        let mut data = vec![0f32; n * 3];
        for (i, p) in s.px.chunks_exact(4).take(n).enumerate() {
            for c in 0..3 {
                data[c * n + i] = p[c] as f32 / 127.5 - 1.0;
            }
        }
        let x = Tensor::from_data(&[1, 3, s.h as usize, s.w as usize], data);
        let out = self.0.run(x.view().as_dyn(), &[])?.into_iter().next().ok_or("nothing came out")?;
        if out.len() != n { Err("a mask of another size".into()) } else { Ok(out) }
    }
}

/// The small picture with the person as its fourth number, as the video card takes it.
pub fn with_mask(s: &Small, mask: &[f32]) -> Small {
    let mut px = s.px.clone();
    px.chunks_exact_mut(4).zip(mask).for_each(|(p, m)| p[3] = (m.clamp(0.0, 1.0) * 255.0).round() as u8);
    Small { px, ..*s }
}

/// Part of the picture that is people.
pub fn share(mask: &[f32]) -> f32 {
    mask.iter().filter(|m| **m > 0.5).count() as f32 / mask.len().max(1) as f32
}

/// Less than this is a mistake or somebody far away.
pub const NOBODY: f32 = 0.01;

/// What to look for in a frame of the finder.
pub struct Ask {
    pub faces: Option<Small>,
    pub people: Option<Small>,
    /// For a code to read.
    pub code: Option<Small>,
    /// Where someone pointed at a thing, and whether that thing is still held.
    pub things: Option<Small>,
    pub holding: bool,
}

pub struct Seen {
    pub faces: Option<Vec<Face>>,
    /// The small picture with its mask, and how much of it is people.
    pub people: Option<(Small, f32)>,
    /// Asked for a code, and what was in it.
    pub code: Option<Option<Code>>,
    pub things: Option<Vec<Thing>>,
}

/// Looks at frames beside the camera's work, one at a time.
pub struct Watch {
    ask: SyncSender<Ask>,
    seen: Receiver<Seen>,
    busy: bool,
    last: Instant,
}

impl Watch {
    pub fn start() -> Result<Self, String> {
        let (ask, work) = sync_channel::<Ask>(1);
        let (tell, seen) = sync_channel(1);
        std::thread::Builder::new()
            .name("favor-camera-ai".into())
            .spawn(move || {
                let (mut faces, mut people, mut things) = (None, None, None);
                let mut was: Vec<f32> = Vec::new();
                while let Ok(a) = work.recv() {
                    let mut s = Seen { faces: None, people: None, things: None, code: a.code.as_ref().map(|p| std::panic::catch_unwind(|| code::read(p)).unwrap_or(None)) };
                    if let Some(p) = &a.faces {
                        let f = faces.get_or_insert_with(Faces::new);
                        s.faces = f.as_ref().ok().and_then(|f| f.find(p).ok());
                    }
                    if let Some(p) = &a.things {
                        let n = things.get_or_insert_with(|| Things::load().inspect_err(|e| eprintln!("camera: things: {e}")));
                        s.things = Some(n.as_ref().ok().and_then(|n| n.find(p).ok()).unwrap_or_default());
                    } else if !a.holding {
                        things = None;
                    }
                    match &a.people {
                        Some(p) => {
                            let c = people.get_or_insert_with(|| Cutout::load(false));
                            if let Some(mut m) = c.as_ref().ok().and_then(|c| c.find(p).ok()) {
                                // Edges that tremble are seen at once.
                                if was.len() == m.len() {
                                    m.iter_mut().zip(&was).for_each(|(m, w)| *m = *m * 0.65 + *w * 0.35);
                                }
                                s.people = Some((with_mask(p, &m), share(&m)));
                                was = m;
                            }
                        }
                        // Nobody takes portraits any more: the memory goes back.
                        None => (people, was) = (None, Vec::new()),
                    }
                    if tell.send(s).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { ask, seen, busy: false, last: Instant::now() })
    }

    /// Whether a new frame may be asked about, and seconds since the one before.
    pub fn free(&self) -> Option<f32> {
        (!self.busy).then(|| self.last.elapsed().as_secs_f32())
    }

    pub fn ask(&mut self, a: Ask) {
        self.busy = self.ask.try_send(a).is_ok();
        self.last = Instant::now();
    }

    pub fn answer(&mut self) -> Option<Seen> {
        match self.seen.try_recv() {
            Ok(s) => {
                self.busy = false;
                Some(s)
            }
            Err(TryRecvError::Empty) => None,
            // It is gone for good: never free again.
            Err(TryRecvError::Disconnected) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_face_is_where_the_numbers_say() {
        // The fourth cell of the second row at step 32, moved by half a cell, 64 by 96 large.
        let n = 10 * 10;
        let (mut cls, mut obj, mut bbox) = (vec![0.0; n], vec![0.0; n], vec![0.0; n * 4]);
        let i = 13;
        (cls[i], obj[i]) = (0.9, 1.0);
        bbox[i * 4..][..4].copy_from_slice(&[0.5, 0.5, 2f32.ln(), 3f32.ln()]);
        let f = boxes(&cls, &obj, &bbox, 32, [320.0, 240.0]);
        assert_eq!(f.len(), 1);
        let want = [(112.0 - 32.0) / 320.0, 0.0, 0.2, 0.4];
        assert!(f[0].at.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4), "{f:?}");
    }

    #[test]
    fn a_face_is_counted_once_and_the_same_one_stays_the_main_one() {
        let f = |x: f32, w: f32, sure| Face { at: [x, 0.4, w, 0.2], sure };
        let all = apart(vec![f(0.1, 0.2, 0.8), f(0.11, 0.2, 0.9), f(0.6, 0.22, 0.85)]);
        assert_eq!(all, [f(0.11, 0.2, 0.9), f(0.6, 0.22, 0.85)]);
        assert_eq!(main_face(&all, None), Some(all[1]));
        assert_eq!(main_face(&all, Some([0.2, 0.5])), Some(all[0]));
        assert_eq!(main_face(&[], None), None);
    }

    #[test]
    fn a_thing_is_where_the_numbers_say() {
        let row = KINDS + 4 * EDGE;
        let mut out = vec![0f32; (52 * 52 + 26 * 26 + 13 * 13 + 7 * 7) * row];
        // The third cell of the second row at step 16: a cup, two steps to each side and three down.
        let r = &mut out[(52 * 52 + 26 + 2) * row..][..row];
        r[41] = 0.8;
        for (e, k) in [2, 1, 2, 3].into_iter().enumerate() {
            r[KINDS + e * EDGE + k] = 50.0;
        }
        let t = things(&out).unwrap();
        assert_eq!((t.len(), t[0].kind), (1, 41));
        let want = [0.0, 0.0, 64.0 / 416.0, 64.0 / 416.0];
        assert!(t[0].at.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4), "{t:?}");
        assert!(things(&out[1..]).is_err());
    }

    #[test]
    fn a_finger_takes_the_cup_and_not_the_table() {
        let t = |x: f32, w: f32, kind| Thing { at: [x, 0.3, w, w], kind, sure: 0.6 };
        let all = [t(0.05, 0.6, 60), t(0.2, 0.1, 41), t(0.5, 0.1, 40), t(0.0, 0.95, 0)];
        assert_eq!(pointed(&all, [0.25, 0.35]), Some(all[1]));
        assert_eq!(pointed(&all, [0.4, 0.5]), Some(all[0]));
        assert_eq!(pointed(&all, [0.9, 0.9]), None);
        // It went behind something and came out farther on.
        assert_eq!(again(&all, 41, [0.45, 0.35], 0.1, false), Some(all[2]));
        assert_eq!(again(&all, 41, [0.45, 0.35], 0.1, true), None);
        assert_eq!(again(&all, 41, [0.26, 0.35], 0.1, true), Some(all[1]));
        assert_eq!(again(&all, 41, [0.26, 0.35], 0.5, false), None);
    }

    /// With FAVOR_CAMERA_MODELS and PICTURE (416 x 416 x 4 bytes): what is seen, and how long it takes.
    #[test]
    #[ignore]
    fn things_of_a_picture() {
        let s = Small { px: std::fs::read(std::env::var("PICTURE").unwrap()).unwrap(), w: 416, h: 416 };
        let n = Things::load().unwrap();
        println!("{:#?}", n.find(&s).unwrap());
        let t = Instant::now();
        (0..10).for_each(|_| assert!(n.find(&s).is_ok()));
        println!("{:.1} ms each", t.elapsed().as_secs_f32() * 100.0);
    }

    #[test]
    fn nobody_in_an_empty_picture() {
        let s = Small { px: vec![90; 320 * 240 * 4], w: 320, h: 240 };
        assert_eq!(Faces::new().unwrap().find(&s).unwrap(), []);
    }

    #[test]
    fn sizes_suit_the_model() {
        assert_eq!(Cutout::size(4080, 3060, 512), (672, 512));
        assert_eq!(Cutout::size(3060, 4080, 512), (512, 672));
        assert_eq!(Cutout::size(1920, 1080, 256), (448, 256));
        let m = with_mask(&Small { px: vec![7; 8], w: 2, h: 1 }, &[1.4, 0.5]);
        assert_eq!(m.px, [7, 7, 7, 255, 7, 7, 7, 128]);
        assert_eq!(share(&[0.9, 0.1, 0.6, 0.2]), 0.5);
    }
}
