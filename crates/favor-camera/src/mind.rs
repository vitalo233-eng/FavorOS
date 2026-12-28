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
        let on = |o: &Face| {
            let side = |i: usize| ((o.at[i] + o.at[i + 2]).min(f.at[i] + f.at[i + 2]) - o.at[i].max(f.at[i])).max(0.0);
            let both = side(0) * side(1);
            both / (o.size() + f.size() - both).max(1e-9) > 0.3
        };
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

/// Tells people from what is behind them (MODNet, Apache 2.0).
pub struct Cutout(Net);

impl Cutout {
    fn file() -> Option<PathBuf> {
        let own = std::env::var_os("FAVOR_CAMERA_MODELS").map(PathBuf::from);
        let d = own.unwrap_or_else(|| PathBuf::from("/usr/share/favoros/camera"));
        Some(d.join("modnet.onnx")).filter(|p| p.exists())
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
}

pub struct Seen {
    pub faces: Option<Vec<Face>>,
    /// The small picture with its mask, and how much of it is people.
    pub people: Option<(Small, f32)>,
    /// Asked for a code, and what was in it.
    pub code: Option<Option<Code>>,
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
                let (mut faces, mut people) = (None, None);
                let mut was: Vec<f32> = Vec::new();
                while let Ok(a) = work.recv() {
                    let mut s = Seen { faces: None, people: None, code: a.code.as_ref().map(|p| std::panic::catch_unwind(|| code::read(p)).unwrap_or(None)) };
                    if let Some(p) = &a.faces {
                        let f = faces.get_or_insert_with(Faces::new);
                        s.faces = f.as_ref().ok().and_then(|f| f.find(p).ok());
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
