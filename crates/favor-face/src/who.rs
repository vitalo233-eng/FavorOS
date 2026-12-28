//! Whose face it is: a row of numbers that is near for the same person
//! (AuraFace).

use crate::detect::Face;
use crate::pic::{run, Order, Pic, Place};
use rten::Model;
use std::path::Path;

/// Where the points of a face lie in the square of 112 dots the models were taught with.
const POINTS: [(f32, f32); 5] =
    [(38.2946, 51.6963), (73.5318, 51.5014), (56.0252, 71.7366), (41.5493, 92.3655), (70.7299, 92.2041)];

/// The face turned upright and brought to size.
pub fn upright(pic: &Pic, face: &Face) -> Option<Pic> {
    Some(pic.cut(Place::between(&face.points, &POINTS)?, 112, 112))
}

/// How a model wants its colours; the other ones are only for measuring against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// As they are, red first.
    Plain,
    /// From -1 to 1, red first.
    Centred,
    /// From -1 to 1, blue first.
    CentredBgr,
}

pub struct Reader {
    model: Model,
    kind: Kind,
    out: String,
}

impl Reader {
    pub fn load(path: &Path, kind: Kind) -> Result<Self, String> {
        let model = Model::load_file(path).map_err(|e| e.to_string())?;
        let out = model.output_ids().first().and_then(|&i| model.node_info(i)?.name().map(String::from)).ok_or("no output")?;
        Ok(Self { model, kind, out })
    }

    /// The numbers of a face, of length one.
    pub fn read(&self, upright: &Pic) -> Result<Vec<f32>, String> {
        let t = match self.kind {
            Kind::Plain => upright.planes(Order::Rgb, |v| v),
            Kind::Centred => upright.planes(Order::Rgb, |v| v / 127.5 - 1.0),
            Kind::CentredBgr => upright.planes(Order::Bgr, |v| v / 127.5 - 1.0),
        };
        let mut v = run(&self.model, t, &[&self.out])?.swap_remove(0);
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
        v.iter_mut().for_each(|x| *x /= n);
        Ok(v)
    }
}

/// 1 is the same picture, about 0 a stranger.
pub fn near(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}
