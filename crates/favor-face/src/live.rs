//! A live face or a picture of one (MiniFASNet).

use crate::detect::Face;
use crate::pic::{lines, run, Order, Pic, Place};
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

/// The colours of a face in usual light, red and blue against green.
const SKIN: [(f32, f32); 3] = [(1.25, 1.65), (1.0, 1.0), (0.7, 0.92)];

/// What all judges say together, 0..1: the middle of their odds. The models take a cold or green
/// light on a living face for a screen, so such a face is brought to the edge of the usual before.
pub fn together(judges: &[Judge], pic: &Pic, face: &Face) -> Result<f32, String> {
    let even = even(pic, face);
    let mut odds = 0.0;
    for j in judges {
        let live = j.look(&even, face)?[1].clamp(1e-3, 1.0 - 1e-3);
        odds += (live / (1.0 - live)).ln() / judges.len() as f32;
    }
    Ok(1.0 / (1.0 + (-odds).exp()))
}

/// The picture with the middle of the face within [`SKIN`].
fn even(pic: &Pic, face: &Face) -> Pic {
    let at = |v: f32, end: usize| (v.max(0.0) as usize).min(end);
    let (mut sum, mut n) = ([0f32; 3], 0f32);
    for y in (at(face.y + face.height * 0.3, pic.height)..at(face.y + face.height * 0.8, pic.height)).step_by(2) {
        for x in (at(face.x + face.width * 0.25, pic.width)..at(face.x + face.width * 0.75, pic.width)).step_by(2) {
            for c in 0..3 {
                sum[c] += pic.rgb[(y * pic.width + x) * 3 + c] as f32;
            }
            n += 1.0;
        }
    }
    let mid = sum.map(|s| (s / f32::max(n, 1.0)).max(1.0));
    let table: Vec<[u8; 256]> = (0..3)
        .map(|c| {
            let now = mid[c] / mid[1];
            let gain = (now.clamp(SKIN[c].0, SKIN[c].1) / now).clamp(0.5, 2.0);
            std::array::from_fn(|v| (v as f32 * gain).min(255.0) as u8)
        })
        .collect();
    let mut out = Pic::new(pic.width, pic.height);
    for (i, (to, from)) in out.rgb.iter_mut().zip(&pic.rgb).enumerate() {
        *to = table[i % 3][*from as usize];
    }
    out
}

/// How far the lids are apart, by the points of the face mesh (MediaPipe Face Mesh V2).
pub struct Eyes(Model);

/// The square the mesh is drawn on and how much larger than the face it is.
const MESH: usize = 256;
const AROUND: f32 = 1.5;
/// Of each eye: its corners, then three pairs of points of the upper and the lower lid.
const LIDS: [[usize; 8]; 2] = [[33, 133, 159, 145, 158, 153, 160, 144], [263, 362, 386, 374, 385, 380, 387, 373]];

impl Eyes {
    pub fn load(path: &Path) -> Result<Self, String> {
        Model::load_file(path).map(Self).map_err(|e| e.to_string())
    }

    /// The gap between the lids against the width of the eye, the middle of both eyes: about 0.3
    /// for open ones, under 0.1 for closed ones.
    pub fn open(&self, pic: &Pic, face: &Face) -> Result<f32, String> {
        let (a, b) = (face.points[0], face.points[1]);
        let (sin, cos) = (b.1 - a.1).atan2(b.0 - a.0).sin_cos();
        let half = face.width.max(face.height) * AROUND / 2.0;
        let mid = (face.x + face.width / 2.0, face.y + face.height / 2.0);
        let corner = |u: f32, v: f32| (mid.0 + (u * cos - v * sin) * half, mid.1 + (u * sin + v * cos) * half);
        let m = MESH as f32;
        let to = [(0.0, 0.0), (m, 0.0), (m, m), (0.0, m)];
        let from = [corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)];
        let cut = pic.cut(Place::between(&from, &to).ok_or("no place")?, MESH, MESH);
        let points = lines(&self.0, cut.rows(|v| v / 255.0), POINTS * 3)?;
        let gap = |lids: &[usize; 8]| {
            let far = |a: usize, b: usize| (points[a * 3] - points[b * 3]).hypot(points[a * 3 + 1] - points[b * 3 + 1]);
            (far(lids[2], lids[3]) + far(lids[4], lids[5]) + far(lids[6], lids[7])) / 3.0 / far(lids[0], lids[1]).max(1.0)
        };
        let open = LIDS.iter().map(gap).sum::<f32>() / 2.0;
        if open.is_finite() { Ok(open) } else { Err("no eyes".into()) }
    }
}

const POINTS: usize = 478;
