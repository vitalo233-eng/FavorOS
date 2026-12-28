//! A live face or a picture of one (MiniFASNet).

use crate::detect::Face;
use crate::pic::{run, Order, Pic, Place};
use rten::Model;
use std::path::Path;

const SIDE: usize = 80;

pub struct Judge {
    model: Model,
    /// How much around the face the model sees.
    wide: f32,
    out: String,
}

impl Judge {
    pub fn load(path: &Path, wide: f32) -> Result<Self, String> {
        let model = Model::load_file(path).map_err(|e| e.to_string())?;
        let out = model.output_ids().first().and_then(|&i| model.node_info(i)?.name().map(String::from)).ok_or("no output")?;
        Ok(Self { model, wide, out })
    }

    /// Print, live, screen: how likely each is.
    pub fn look(&self, pic: &Pic, face: &Face) -> Result<[f32; 3], String> {
        let (w, h) = (pic.width as f32 - 1.0, pic.height as f32 - 1.0);
        let s = self.wide.min(w / face.width).min(h / face.height);
        let (nw, nh) = (face.width * s, face.height * s);
        let x = (face.x + face.width / 2.0 - nw / 2.0).clamp(0.0, (w - nw).max(0.0));
        let y = (face.y + face.height / 2.0 - nh / 2.0).clamp(0.0, (h - nh).max(0.0));
        // The model saw patches squeezed to a square.
        let tall = pic.cut(Place::boxed(x, y, nw / SIDE as f32), SIDE, (nh / nw * SIDE as f32).round().max(1.0) as usize);
        let mut sq = Pic::new(SIDE, SIDE);
        for r in 0..SIDE {
            let f = (r as f32 + 0.5) * tall.height as f32 / SIDE as f32 - 0.5;
            let (a, t) = (f.max(0.0) as usize, f.max(0.0).fract());
            let b = (a + 1).min(tall.height - 1);
            for i in 0..SIDE * 3 {
                sq.rgb[r * SIDE * 3 + i] =
                    (tall.rgb[a * SIDE * 3 + i] as f32 * (1.0 - t) + tall.rgb[b * SIDE * 3 + i] as f32 * t + 0.5) as u8;
            }
        }
        let v = run(&self.model, sq.planes(Order::Bgr, |v| v), &[&self.out])?.swap_remove(0);
        let top = v.iter().cloned().fold(f32::MIN, f32::max);
        let e: Vec<f32> = v.iter().map(|x| (x - top).exp()).collect();
        let n: f32 = e.iter().sum();
        Ok([e[0] / n, e[1] / n, e[2] / n])
    }
}

/// Tells open eyes from closed ones.
pub struct Eyes(Model);

impl Eyes {
    pub fn load(path: &Path) -> Result<Self, String> {
        Model::load_file(path).map(Self).map_err(|e| e.to_string())
    }

    /// How surely each eye is open.
    pub fn open(&self, pic: &Pic, face: &Face) -> Result<[f32; 2], String> {
        let mut out = [0.0; 2];
        for (o, at) in out.iter_mut().zip(&face.points[..2]) {
            let v = run(&self.0, eye(pic, face, *at).planes(Order::Bgr, |v| (v - 127.0) / 255.0), &["19"])?.swap_remove(0);
            // Closed, open.
            *o = v[1];
        }
        Ok(out)
    }
}

/// The square around an eye.
pub fn eye(pic: &Pic, face: &Face, at: (f32, f32)) -> Pic {
    const SIDE: usize = 32;
    let wide = face.eyes() * 0.8;
    pic.cut(Place::boxed(at.0 - wide / 2.0, at.1 - wide / 2.0, wide / SIDE as f32), SIDE, SIDE)
}
