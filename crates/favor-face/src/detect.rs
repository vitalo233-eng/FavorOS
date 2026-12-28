//! Where the faces are (YuNet).

use crate::pic::{run, Order, Pic, Place};
use rten::Model;
use std::path::Path;

/// The side of the square the model looks at.
const SIDE: usize = 640;

#[derive(Debug, Clone, Copy)]
pub struct Face {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub sure: f32,
    /// The eye on the left of the picture, the other one, the nose, the corners of the mouth.
    pub points: [(f32, f32); 5],
}

impl Face {
    fn overlap(&self, o: &Face) -> f32 {
        let w = (self.x + self.width).min(o.x + o.width) - self.x.max(o.x);
        let h = (self.y + self.height).min(o.y + o.height) - self.y.max(o.y);
        let i = w.max(0.0) * h.max(0.0);
        i / (self.width * self.height + o.width * o.height - i)
    }

    /// Between the eyes, in dots.
    pub fn eyes(&self) -> f32 {
        let (a, b) = (self.points[0], self.points[1]);
        (a.0 - b.0).hypot(a.1 - b.1)
    }

    /// How far the head is turned: 0 looks straight ahead, about 1 is a side view; right is plus.
    pub fn turned(&self) -> f32 {
        let (a, b, n) = (self.points[0], self.points[1], self.points[2]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let along = ((n.0 - a.0) * dx + (n.1 - a.1) * dy) / (dx * dx + dy * dy).max(1e-3);
        (along - 0.5) * 2.0
    }

    /// Where the nose lies between the eyes and the mouth: about 0.5 straight ahead, less is up.
    pub fn nodded(&self) -> f32 {
        let p = &self.points;
        let (e, m) = (((p[0].0 + p[1].0) / 2.0, (p[0].1 + p[1].1) / 2.0), ((p[3].0 + p[4].0) / 2.0, (p[3].1 + p[4].1) / 2.0));
        let (dx, dy) = (m.0 - e.0, m.1 - e.1);
        ((p[2].0 - e.0) * dx + (p[2].1 - e.1) * dy) / (dx * dx + dy * dy).max(1e-3)
    }
}

pub struct Detector(Model);

impl Detector {
    pub fn load(path: &Path) -> Result<Self, String> {
        Model::load_file(path).map(Self).map_err(|e| e.to_string())
    }

    /// The faces of a picture, the largest first.
    pub fn faces(&self, pic: &Pic, least: f32) -> Result<Vec<Face>, String> {
        let long = pic.width.max(pic.height) as f32;
        let scale = long / SIDE as f32;
        let small = pic.cut(Place::boxed(0.0, 0.0, scale), SIDE, SIDE);
        let names: Vec<String> =
            ["cls", "obj", "bbox", "kps"].iter().flat_map(|k| [8, 16, 32].map(|s| format!("{k}_{s}"))).collect();
        let names: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let out = run(&self.0, small.planes(Order::Bgr, |v| v), &names)?;
        let mut found = Vec::new();
        for (i, step) in [8usize, 16, 32].into_iter().enumerate() {
            let cols = SIDE / step;
            let (cls, obj, at, pts) = (&out[i], &out[3 + i], &out[6 + i], &out[9 + i]);
            let s = step as f32;
            for k in 0..cls.len() {
                let sure = (cls[k].clamp(0.0, 1.0) * obj[k].clamp(0.0, 1.0)).sqrt();
                if sure < least {
                    continue;
                }
                let (c, r) = ((k % cols) as f32, (k / cols) as f32);
                let b = &at[k * 4..k * 4 + 4];
                let (w, h) = (b[2].exp() * s, b[3].exp() * s);
                let (cx, cy) = ((c + b[0]) * s, (r + b[1]) * s);
                let mut points = [(0.0, 0.0); 5];
                for (n, p) in points.iter_mut().enumerate() {
                    *p = ((pts[k * 10 + 2 * n] + c) * s * scale, (pts[k * 10 + 2 * n + 1] + r) * s * scale);
                }
                found.push(Face { x: (cx - w / 2.0) * scale, y: (cy - h / 2.0) * scale, width: w * scale, height: h * scale, sure, points });
            }
        }
        found.sort_by(|a, b| b.sure.total_cmp(&a.sure));
        let mut out: Vec<Face> = Vec::new();
        for f in found {
            if out.iter().all(|o| o.overlap(&f) < 0.3) {
                out.push(f);
            }
        }
        out.sort_by(|a, b| (b.width * b.height).total_cmp(&(a.width * a.height)));
        Ok(out)
    }
}
