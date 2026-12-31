//! Follows a thing someone pointed at, or a face between two looks for faces: a small patch is
//! compared with the places around where it was. Works on a picture of a few thousand points.

/// Brightness as the eye sees it, 0..1.
#[derive(Clone, Debug)]
pub struct Grey {
    pub w: usize,
    pub h: usize,
    pub v: Vec<f32>,
}

impl Grey {
    /// About so many points along the longer side.
    pub const SIDE: usize = 192;

    fn at(&self, x: f32, y: f32) -> f32 {
        let (x, y) = (x.clamp(0.0, self.w as f32 - 1.001), y.clamp(0.0, self.h as f32 - 1.001));
        let (i, j) = (x as usize, y as usize);
        let (a, b) = (x - i as f32, y - j as f32);
        let p = j * self.w + i;
        (self.v[p] * (1.0 - a) + self.v[p + 1] * a) * (1.0 - b) + (self.v[p + self.w] * (1.0 - a) + self.v[p + self.w + 1] * a) * b
    }
}

/// Points of a patch along a side.
const N: usize = 15;
/// How like the patch a place must be to count as it, and to be taken for it after a loss.
const LIKE: f32 = 0.55;
const SURE: f32 = 0.78;
/// Frames without it after which it is given up.
const GONE: u32 = 90;

type Patch = [f32; N * N];

pub struct Track {
    /// As it was at first, and as it has become since.
    first: Patch,
    now: Patch,
    /// Middle in points, and points of the picture for one of the patch.
    at: [f32; 2],
    size: f32,
    speed: [f32; 2],
    lost: u32,
}

/// The patch at a place with mean zero and length one; nothing where all is even.
fn patch(g: &Grey, at: [f32; 2], size: f32) -> Option<Patch> {
    let half = (N / 2) as f32;
    let mut p = [0f32; N * N];
    for (i, o) in p.iter_mut().enumerate() {
        *o = g.at(at[0] + ((i % N) as f32 - half) * size, at[1] + ((i / N) as f32 - half) * size);
    }
    let mean = p.iter().sum::<f32>() / p.len() as f32;
    p.iter_mut().for_each(|v| *v -= mean);
    let len = p.iter().map(|v| v * v).sum::<f32>().sqrt();
    // A spread of two parts in a hundred: less is noise.
    (len > 0.02 * N as f32).then(|| p.map(|v| v / len))
}

fn like(a: &Patch, b: &Patch) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

impl Track {
    /// Takes up what is at a place (of one) and `wide` (of the longer side); `None` where there
    /// is nothing to hold on to.
    pub fn new(g: &Grey, at: [f32; 2], wide: f32) -> Option<Self> {
        let at = [at[0] * g.w as f32, at[1] * g.h as f32];
        let size = (wide * g.w.max(g.h) as f32 / N as f32).clamp(0.6, 5.0);
        let p = patch(g, at, size)?;
        Some(Self { first: p, now: p, at, size, speed: [0.0; 2], lost: 0 })
    }

    fn score(&self, g: &Grey, at: [f32; 2], size: f32) -> f32 {
        patch(g, at, size).map_or(0.0, |p| 0.4 * like(&p, &self.first) + 0.6 * like(&p, &self.now))
    }

    /// The best place among those `step` apart, at most `reach` from another.
    fn seek(&self, g: &Grey, from: [f32; 2], reach: f32, step: f32, sizes: &[f32]) -> (f32, [f32; 2], f32) {
        let mut best = (-1.0, from, self.size);
        let n = (reach / step).round() as i32;
        for k in sizes {
            for j in -n..=n {
                for i in -n..=n {
                    let at = [from[0] + i as f32 * step, from[1] + j as f32 * step];
                    if at[0] < 0.0 || at[1] < 0.0 || at[0] >= g.w as f32 || at[1] >= g.h as f32 {
                        continue;
                    }
                    let s = self.score(g, at, self.size * k);
                    if s > best.0 {
                        best = (s, at, self.size * k);
                    }
                }
            }
        }
        best
    }

    /// Looks for it in the next frame. False when it has been gone for so long that it is over.
    pub fn next(&mut self, g: &Grey) -> bool {
        self.next_near(g, None)
    }

    /// The same when it is known (from the machine-vision block) how far it went, of one, and how
    /// much larger it became: the place is only made sure of, and quick things are not lost.
    pub fn next_near(&mut self, g: &Grey, went: Option<([f32; 2], f32)>) -> bool {
        let known = went.filter(|_| self.lost == 0).map(|(d, k)| {
            let from = [self.at[0] + d[0] * g.w as f32, self.at[1] + d[1] * g.h as f32];
            self.seek(g, from, 2.0, 1.0, &[k, 1.0])
        });
        let there = if let Some(k) = known.filter(|k| k.0 >= LIKE) {
            k
        } else if self.lost > 6 {
            // It may come back anywhere: a third of the places in each frame.
            let far = g.w.max(g.h) as f32;
            let c = [g.w as f32 / 2.0 + (self.lost % 3) as f32 - 1.0, g.h as f32 / 2.0];
            self.seek(g, c, far / 2.0, 3.0, &[1.0])
        } else {
            let from = [self.at[0] + self.speed[0], self.at[1] + self.speed[1]];
            let on = self.seek(g, from, 12.0, 2.0, &[1.0]);
            // It stopped all at once.
            if on.0 < LIKE && self.speed[0].hypot(self.speed[1]) > 6.0 {
                self.seek(g, self.at, 12.0, 2.0, &[1.0])
            } else {
                on
            }
        };
        let (_, at, size) = there;
        let near = Self { size, ..*self };
        let (s, at, _) = near.seek(g, at, 1.5, 0.75, &[1.0]);
        let need = if self.lost > 6 { SURE } else { LIKE };
        if s < need {
            self.lost += 1;
            self.speed = [0.0; 2];
            return self.lost < GONE;
        }
        // Nearer or farther: only when that is clearly more like it.
        let (t, at, size) = [0.95, 1.05].iter().map(|k| (self.score(g, at, self.size * k), at, self.size * k)).fold((s + 0.004, at, self.size), |a, b| if b.0 > a.0 { b } else { a });
        let went = [at[0] - self.at[0], at[1] - self.at[1]];
        self.speed = if self.lost > 0 { [0.0; 2] } else { [self.speed[0] * 0.5 + went[0] * 0.5, self.speed[1] * 0.5 + went[1] * 0.5] };
        (self.at, self.lost) = (at, 0);
        self.size = size.clamp(0.5, 7.0);
        // It turns and the light changes: the later likeness follows, but only while sure.
        if t > SURE {
            if let Some(p) = patch(g, self.at, self.size) {
                self.now.iter_mut().zip(p).for_each(|(a, b)| *a = *a * 0.92 + b * 0.08);
                let len = self.now.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
                self.now.iter_mut().for_each(|v| *v /= len);
            }
        }
        true
    }

    /// Middle of it, of one.
    pub fn place(&self, g: &Grey) -> [f32; 2] {
        [self.at[0] / g.w as f32, self.at[1] / g.h as f32]
    }

    /// Its width against the longer side of the picture.
    pub fn wide(&self, g: &Grey) -> f32 {
        self.size * N as f32 / g.w.max(g.h) as f32
    }

    /// Whether it was seen in the last frame.
    pub fn seen(&self) -> bool {
        self.lost == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Dice;

    /// A room of soft spots with a cup in it, `k` times as large.
    fn room(at: Option<[f32; 2]>, k: f32, seed: u64) -> Grey {
        let (w, h) = (192usize, 144usize);
        let mut dice = Dice(seed);
        let v = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                let back = 0.5 + 0.12 * (x * 0.13).sin() * (y * 0.17).cos() + 0.08 * (x * 0.05 + y * 0.09).sin();
                let cup = at.and_then(|c| {
                    let (dx, dy) = ((x - c[0]) / k, (y - c[1]) / k);
                    (dx.abs() < 10.0 && dy.abs() < 10.0).then(|| if dx.hypot(dy) < 5.0 { 0.9 } else if dx > dy { 0.15 } else { 0.4 })
                });
                cup.unwrap_or(back) + (dice.next() - 0.5) * 0.05
            })
            .collect();
        Grey { w, h, v }
    }

    #[test]
    fn a_thing_is_followed_and_told_nearer() {
        let mut at = [60.0, 50.0];
        let mut t = Track::new(&room(Some(at), 1.0, 1), [60.0 / 192.0, 50.0 / 144.0], 0.12).unwrap();
        let from = t.wide(&room(Some(at), 1.0, 1));
        let mut k = 1.0;
        for i in 0..80 {
            at = [at[0] + 1.1, at[1] + 0.5 * (i as f32 * 0.1).sin()];
            k *= 1.006;
            let g = room(Some(at), k, 2 + i);
            assert!(t.next(&g) && t.seen(), "lost at {i}");
            let p = t.place(&g);
            assert!((p[0] * 192.0 - at[0]).hypot(p[1] * 144.0 - at[1]) < 4.0, "{i}: {p:?} not {at:?}");
        }
        let g = room(Some(at), k, 99);
        assert!(t.wide(&g) / from > 1.25, "{} from {from}", t.wide(&g));
    }

    #[test]
    fn a_quick_thing_is_kept_when_its_way_is_known() {
        let (mut at, d) = ([40.0, 40.0], [24.0, 9.0]);
        let new = || Track::new(&room(Some([40.0, 40.0]), 1.0, 1), [40.0 / 192.0, 40.0 / 144.0], 0.12).unwrap();
        let (mut told, mut alone) = (new(), new());
        for i in 0..5 {
            at = [at[0] + d[0], at[1] + d[1]];
            let g = room(Some(at), 1.0, 2 + i);
            told.next_near(&g, Some(([(d[0] + 1.0) / 192.0, (d[1] - 1.0) / 144.0], 1.01)));
            alone.next(&g);
            let p = told.place(&g);
            assert!(told.seen() && (p[0] * 192.0 - at[0]).hypot(p[1] * 144.0 - at[1]) < 2.0, "{i}: {p:?} not {at:?}");
        }
        assert!(!alone.seen());
        // A wrong word does no harm.
        let g = room(Some([at[0] + 2.0, at[1]]), 1.0, 9);
        told.next_near(&g, Some(([-0.3, 0.2], 0.9)));
        assert!(told.seen() && (told.place(&g)[0] * 192.0 - at[0] - 2.0).abs() < 2.0);
    }

    #[test]
    fn it_comes_back_and_is_given_up_in_the_end() {
        let mut t = Track::new(&room(Some([60.0, 50.0]), 1.0, 1), [60.0 / 192.0, 50.0 / 144.0], 0.12).unwrap();
        for i in 0..30 {
            assert!(t.next(&room(None, 1.0, 10 + i)));
        }
        assert!(!t.seen(), "nothing else is taken for it");
        (0..6).for_each(|i| assert!(t.next(&room(Some([140.0, 90.0]), 1.0, 50 + i))));
        let g = room(Some([140.0, 90.0]), 1.0, 60);
        assert!(t.next(&g) && t.seen());
        let p = t.place(&g);
        assert!((p[0] * 192.0 - 140.0).abs() < 3.0 && (p[1] * 144.0 - 90.0).abs() < 3.0, "{p:?}");
        assert!((0..200).any(|i| !t.next(&room(None, 1.0, 100 + i))));
    }

    #[test]
    fn an_even_wall_has_nothing_to_hold_on_to() {
        let g = Grey { w: 192, h: 144, v: vec![0.5; 192 * 144] };
        assert!(Track::new(&g, [0.5, 0.5], 0.12).is_none());
    }
}
