//! Whose face it is: a row of numbers that is near for the same person
//! (AuraFace).

use crate::detect::Face;
use crate::fast::Fast;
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

enum Net {
    Plain { model: Model, out: String },
    Fast(Fast),
}

pub struct Reader {
    net: Net,
    kind: Kind,
}

impl Reader {
    pub fn load(path: &Path, kind: Kind) -> Result<Self, String> {
        let model = Model::load_file(path).map_err(|e| e.to_string())?;
        let out = model.output_ids().first().and_then(|&i| model.node_info(i)?.name().map(String::from)).ok_or("no output")?;
        Ok(Self { net: Net::Plain { model, out }, kind })
    }

    /// AuraFace by the quick library, if the system has it.
    pub fn quick(dir: &Path) -> Result<Self, String> {
        Ok(Self { net: Net::Fast(Fast::load(dir)?), kind: Kind::Centred })
    }

    /// The numbers of a face, of length one.
    pub fn read(&self, upright: &Pic) -> Result<Vec<f32>, String> {
        let t = match self.kind {
            Kind::Plain => upright.planes(Order::Rgb, |v| v),
            Kind::Centred => upright.planes(Order::Rgb, |v| v / 127.5 - 1.0),
            Kind::CentredBgr => upright.planes(Order::Bgr, |v| v / 127.5 - 1.0),
        };
        let mut v = match &self.net {
            Net::Plain { model, out } => run(model, t, &[out])?.swap_remove(0),
            Net::Fast(f) => f.read(&t.into_data())?,
        };
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
        v.iter_mut().for_each(|x| *x /= n);
        Ok(v)
    }
}

/// 1 is the same picture, about 0 a stranger.
pub fn near(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `FAVOR_FACENET=build/facenet-x86_64 FAVOR_FACE_MODELS=build/face-models cargo test -p favor-face quick -- --ignored --nocapture`
    #[test]
    #[ignore = "needs the models and the library"]
    fn the_quick_engine_gives_the_same_answers() {
        let dir = |v: &str| std::path::PathBuf::from(std::env::var_os(v).unwrap());
        let plain = Reader::load(&dir("FAVOR_FACE_MODELS").join("auraface.onnx"), Kind::Centred).unwrap();
        let quick = Reader::quick(&dir("FAVOR_FACENET")).unwrap();
        let mut spent = [0.0; 2];
        for k in 0..12u32 {
            let blob = |x: f32, y: f32, cx: f32, cy: f32, s: f32| (-((x - cx).powi(2) + (y - cy).powi(2)) / s).exp();
            let n = k as f32;
            let dot = |i: usize| {
                let (x, y, c) = (((i / 3) % 112) as f32, (i / 336) as f32, (i % 3) as f32);
                let light = 60.0 + 110.0 * blob(x, y, 56.0, 60.0, 1800.0 + 90.0 * n) - 45.0 * blob(x, y, 56.0, 90.0 + n / 4.0, 90.0);
                let eyes = 70.0 * (blob(x, y, 38.0 + n / 3.0, 51.0, 40.0 + 6.0 * n) + blob(x, y, 73.0, 51.0, 45.0));
                (light - eyes - c * (8.0 + n) + 12.0 * ((x * (0.2 + n * 0.05)).sin() * (y * 0.31).cos())).clamp(0.0, 255.0) as u8
            };
            let p = Pic { width: 112, height: 112, rgb: (0..112 * 112 * 3).map(dot).collect() };
            let mut say = |r: &Reader, i: usize| {
                let t = std::time::Instant::now();
                let v = r.read(&p).unwrap();
                spent[i] += t.elapsed().as_secs_f64() * 1000.0 / 12.0;
                v
            };
            let (a, b) = (say(&plain, 0), say(&quick, 1));
            assert!(near(&a, &b) > 0.99999, "{k}: {}", near(&a, &b));
        }
        println!("a face takes {:.0} ms plain, {:.0} ms quick", spent[0], spent[1]);
    }

    #[test]
    fn without_the_library_there_is_no_quick_engine() {
        assert!(Reader::quick(Path::new("/nonexistent")).is_err());
    }
}
