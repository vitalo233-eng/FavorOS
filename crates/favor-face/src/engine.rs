//! All models together: what is to be known about the face of a picture.

use crate::detect::{Detector, Face};
use crate::live::{Eyes, Judge};
use crate::pic::Pic;
use crate::who::{upright, Kind, Reader};
use std::path::Path;
use std::sync::{Arc, LazyLock};

/// The large model, loaded beside the others: a face can be found and judged before it is there, and
/// whoever asks whose face it is waits for it.
pub struct Late(LazyLock<Result<Reader, String>, Box<dyn FnOnce() -> Result<Reader, String> + Send>>);

impl Late {
    fn load(dir: &Path) -> Arc<Self> {
        let plain = dir.join(MODELS[1].0);
        let late = Arc::new(Self(LazyLock::new(Box::new(move || {
            Reader::quick(Path::new(crate::fast::PLACE)).or_else(|e| {
                eprintln!("favor-face: {e}: the plain engine");
                Reader::load(&plain, Kind::Centred)
            })
        }))));
        let l = late.clone();
        std::thread::spawn(move || {
            LazyLock::force(&l.0);
        });
        late
    }

    pub fn read(&self, upright: &Pic) -> Result<Vec<f32>, String> {
        self.0.as_ref().map_err(String::clone)?.read(upright)
    }
}

pub struct Engine {
    find: Detector,
    who: Arc<Late>,
    live: [Judge; 2],
    eyes: Eyes,
}

/// A face big, bright and straight enough to be judged.
#[derive(Clone)]
pub struct Seen {
    pub face: Face,
    /// How far the eyes are open: see [`Eyes::open`].
    pub open: f32,
    /// A live face and not a picture of one, 0..1.
    pub live: f32,
    pub upright: Pic,
}

/// What keeps a face from being judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hint {
    Closer,
    Back,
    /// Turned away or cut by the edge.
    Straight,
    Dark,
    /// Light from behind, or a blurred picture.
    Unclear,
    Eyes,
}

/// The files of the models with the size each must have: nothing else is ever loaded.
pub const MODELS: [(&str, u64); 5] = [
    ("yunet.onnx", 232_589),
    ("auraface.onnx", 260_694_151),
    ("minifasnet-v2.onnx", 1_743_581),
    ("minifasnet-v1se.onnx", 1_742_335),
    ("face-mesh.onnx", 4_920_979),
];

pub fn has_models(dir: &Path) -> bool {
    MODELS.iter().all(|(n, size)| std::fs::metadata(dir.join(n)).is_ok_and(|m| m.is_file() && m.len() == *size))
}

impl Engine {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let at = |i: usize| dir.join(MODELS[i].0);
        let who = Late::load(dir);
        let live = [Judge::load(&at(2), 2.7)?, Judge::load(&at(3), 4.0)?];
        Ok(Self { find: Detector::load(&at(0))?, eyes: Eyes::load(&at(4))?, live, who })
    }

    /// The nearest face of a picture.
    pub fn face(&self, pic: &Pic) -> Result<Option<Face>, String> {
        Ok(self.find.faces(pic, 0.7)?.into_iter().next())
    }

    /// Everything but whose face it is. `turn`: how far a head may be turned.
    pub fn see(&self, pic: &Pic, face: Face, turn: f32) -> Result<Result<Seen, Hint>, String> {
        if let Some(h) = unfit(pic, &face, turn) {
            return Ok(Err(h));
        }
        let Some(upright) = upright(pic, &face) else { return Ok(Err(Hint::Straight)) };
        if let Some(h) = unclear(&upright) {
            return Ok(Err(h));
        }
        // Both at once: somebody waits before the screen.
        let (open, live) = std::thread::scope(|s| {
            let open = s.spawn(|| self.eyes.open(pic, &face));
            let live = crate::live::together(&self.live, pic, &face);
            (open.join().unwrap_or_else(|_| Err("no eyes".into())), live)
        });
        let (open, live) = (open?, live?);
        Ok(Ok(Seen { face, open, live, upright }))
    }

    pub fn who(&self, s: &Seen) -> Result<Vec<f32>, String> {
        self.who.read(&s.upright)
    }

    /// The slowest part, for a thread of its own.
    pub fn reader(&self) -> Arc<Late> {
        self.who.clone()
    }
}

fn unfit(pic: &Pic, f: &Face, turn: f32) -> Option<Hint> {
    let (w, h) = (pic.width as f32, pic.height as f32);
    let eyes = f.eyes();
    if eyes < 36.0 {
        return Some(Hint::Closer);
    }
    if f.width > w * 0.95 || f.height > h * 0.95 {
        return Some(Hint::Back);
    }
    let cut = f.points.iter().any(|p| p.0 < 2.0 || p.1 < 2.0 || p.0 > w - 3.0 || p.1 > h - 3.0);
    (cut || f.turned().abs() > turn || !(0.2..0.85).contains(&f.nodded())).then_some(Hint::Straight)
}

/// Too dark, too bright or without detail.
fn unclear(up: &Pic) -> Option<Hint> {
    let grey = |x: usize, y: usize| {
        let p = &up.rgb[(y * up.width + x) * 3..][..3];
        (p[0] as f32 + 2.0 * p[1] as f32 + p[2] as f32) / 4.0
    };
    let (mut sum, mut square, mut edge, mut n) = (0f32, 0f32, 0f32, 0f32);
    for y in 30..100 {
        for x in 28..84 {
            let g = grey(x, y);
            let l = 4.0 * g - grey(x - 1, y) - grey(x + 1, y) - grey(x, y - 1) - grey(x, y + 1);
            (sum, square, edge, n) = (sum + g, square + g * g, edge + l * l, n + 1.0);
        }
    }
    let mean = sum / n;
    let spread = (square / n - mean * mean).max(0.0).sqrt();
    if mean < 28.0 {
        Some(Hint::Dark)
    } else if mean > 246.0 || spread < 9.0 || edge / n < 6.0 {
        Some(Hint::Unclear)
    } else {
        None
    }
}

/// Brighter than what is behind it: near the lamp.
pub fn lit(pic: &Pic, f: &Face) -> bool {
    let (mut face, mut n, mut rest, mut m) = (0f32, 0f32, 0f32, 0f32);
    for y in (0..pic.height).step_by(8) {
        for x in (0..pic.width).step_by(8) {
            let g = pic.rgb[(y * pic.width + x) * 3 + 1] as f32;
            let (dx, dy) = ((x as f32 - f.x) / f.width, (y as f32 - f.y) / f.height);
            if (0.1..0.9).contains(&dx) && (0.1..0.9).contains(&dy) {
                (face, n) = (face + g, n + 1.0);
            } else if !(-0.6..1.6).contains(&dx) {
                (rest, m) = (rest + g, m + 1.0);
            }
        }
    }
    n > 0.0 && face / n > 45.0 && (m == 0.0 || face / n > rest / m * 1.35)
}
