//! What is known about a sensor beyond what the kernel tells: its black, its colours, the falloff
//! of its lens. A sensor nobody measured gets sensible numbers and works all the same.
//! A file `/etc/favoros/camera/<chip>.toml` or `/usr/share/favoros/camera/<chip>.toml` goes first.

use serde::Deserialize;

/// Points of the falloff grid across and down.
pub const GRID: usize = 17;

#[derive(Debug, Clone, Deserialize)]
pub struct Tuning {
    #[serde(default = "black")]
    pub black: f32,
    #[serde(default = "white")]
    pub white: [f32; 2],
    /// How near things look against the main camera of the device: 0.6 for a wide one.
    #[serde(default = "one")]
    pub zoom: f32,
    /// The lens is made for things a few centimetres away.
    #[serde(default, rename = "macro")]
    pub close: bool,
    /// The check for a live face knows this sensor better in the common colours.
    #[serde(default)]
    pub plain_faces: bool,
    pub lens: Option<[i32; 2]>,
    #[serde(default = "lens_step")]
    pub lens_step: i32,
    /// Variance of the noise in parts of the full range: what light brings (grows with the gain),
    /// what the sensor adds before the gain (grows with its square) and after it.
    /// `favor-camera probe --try` measures them.
    #[serde(default = "noise")]
    pub noise: [f32; 3],
    #[serde(default)]
    pub colour: Vec<Colour>,
    #[serde(default)]
    pub falloff: Vec<Falloff>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Colour {
    pub kelvin: f32,
    pub matrix: [f32; 9],
}

#[derive(Debug, Clone, Deserialize)]
pub struct Falloff {
    pub kelvin: f32,
    pub red: Vec<f32>,
    pub green: Vec<f32>,
    pub blue: Vec<f32>,
}

fn black() -> f32 {
    1.0 / 16.0
}
fn white() -> [f32; 2] {
    [1.8, 1.6]
}
fn one() -> f32 {
    1.0
}
fn lens_step() -> i32 {
    0
}
fn noise() -> [f32; 3] {
    [1.8e-4, 4.0e-8, 4.5e-7]
}

const BUILT_IN: [(&str, &str); 8] = [
    ("s5kjns", include_str!("../tuning/s5kjns.toml")),
    ("gc08a8", include_str!("../tuning/gc08a8.toml")),
    ("s5kjn1", include_str!("../tuning/s5kjn1.toml")),
    ("ov32d40", include_str!("../tuning/ov32d40.toml")),
    ("imx766", include_str!("../tuning/imx766.toml")),
    ("ov13b10", include_str!("../tuning/ov13b10.toml")),
    ("ov32b40", include_str!("../tuning/ov32b40.toml")),
    ("s5k5e9", include_str!("../tuning/s5k5e9.toml")),
];

/// A mild matrix for a sensor without one: more colour, grey stays grey.
const PLAIN: [f32; 9] = [1.6, -0.45, -0.15, -0.3, 1.5, -0.2, -0.05, -0.55, 1.6];

impl Default for Tuning {
    fn default() -> Self {
        toml::from_str("").expect("every field has a value")
    }
}

impl Tuning {
    pub fn of(chip: &str) -> Self {
        let plain = chip.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        ["/etc/favoros/camera", "/usr/share/favoros/camera"]
            .iter()
            .filter(|_| plain)
            .filter_map(|d| std::fs::read_to_string(format!("{d}/{chip}.toml")).ok())
            .chain(BUILT_IN.iter().filter(|b| b.0 == chip).map(|b| b.1.to_string()))
            .find_map(|s| toml::from_str::<Self>(&s).ok().filter(Self::whole))
            .unwrap_or_default()
    }

    /// For the check of a live face, which was made for pictures of common cameras.
    pub fn for_faces(self) -> Self {
        if self.plain_faces { Self { black: self.black, noise: self.noise, lens: self.lens, lens_step: self.lens_step, ..Self::default() } } else { self }
    }

    fn whole(&self) -> bool {
        let n = GRID * GRID;
        self.falloff.iter().all(|f| f.red.len() == n && f.green.len() == n && f.blue.len() == n)
    }

    /// The colour matrix for a light, row by row.
    pub fn matrix(&self, kelvin: f32) -> [f32; 9] {
        let Some((a, b, t)) = between(&self.colour, kelvin, |c| c.kelvin) else { return PLAIN };
        let m: [f32; 9] = std::array::from_fn(|i| a.matrix[i] + (b.matrix[i] - a.matrix[i]) * t);
        // Grey stays grey whatever was measured.
        std::array::from_fn(|i| m[i] / m[i / 3 * 3..i / 3 * 3 + 3].iter().sum::<f32>())
    }

    /// Gains against the falloff of the lens, red green blue one after another; `None` when nobody
    /// measured this lens.
    pub fn falloff(&self, kelvin: f32) -> Option<Vec<f32>> {
        let (a, b, t) = between(&self.falloff, kelvin, |c| c.kelvin)?;
        let mut out = Vec::with_capacity(GRID * GRID * 3);
        for i in 0..GRID * GRID {
            for (p, q) in [(&a.red, &b.red), (&a.green, &b.green), (&a.blue, &b.blue)] {
                out.push((p[i] + (q[i] - p[i]) * t) / 32.0);
            }
        }
        Some(out)
    }

    /// Red and blue gains for a light. The curve is that of common silicon, moved so that it goes
    /// through what was measured for this sensor at 5000 K.
    pub fn gains(&self, kelvin: f32) -> [f32; 2] {
        let i = CURVE.partition_point(|c| c.0 < kelvin).clamp(1, CURVE.len() - 1);
        let (a, b) = (CURVE[i - 1], CURVE[i]);
        let t = ((1.0 / kelvin.max(1.0) - 1.0 / a.0) / (1.0 / b.0 - 1.0 / a.0)).clamp(0.0, 1.0);
        [self.white[0] * (a.1 + (b.1 - a.1) * t), self.white[1] * (a.2 + (b.2 - a.2) * t)]
    }

    /// White paper under common lamps that are greener than daylight: red and blue against green.
    pub fn lamps(&self) -> [[f32; 2]; 3] {
        LAMPS.map(|l| [l[0] / self.white[0], l[1] / self.white[1]])
    }

    /// How far a colour (red and blue against green) is from white under a common lamp, by the
    /// logarithm.
    pub fn off_lamps(&self, c: [f32; 2]) -> f32 {
        let known = self.lamps();
        let ln = |v: [f32; 2]| v.map(|v| v.max(1e-4).ln());
        let c = ln(c);
        known.windows(2).fold(f32::MAX, |least, w| {
            let (a, b) = (ln(w[0]), ln(w[1]));
            let d = [b[0] - a[0], b[1] - a[1]];
            let t = (((c[0] - a[0]) * d[0] + (c[1] - a[1]) * d[1]) / (d[0] * d[0] + d[1] * d[1]).max(1e-9)).clamp(0.0, 1.0);
            least.min((c[0] - a[0] - d[0] * t).hypot(c[1] - a[1] - d[1] * t))
        })
    }

    /// The colour of the light that these gains make neutral.
    pub fn kelvin(&self, gains: [f32; 2]) -> f32 {
        let want = (gains[0] / gains[1]).ln();
        let (mut lo, mut hi) = (CURVE[0].0, CURVE[CURVE.len() - 1].0);
        for _ in 0..24 {
            let mid = (lo + hi) / 2.0;
            let g = self.gains(mid);
            if (g[0] / g[1]).ln() < want {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) / 2.0
    }
}

/// White under lamps against white at 5000 K, for 5000, 4000 and 3500 K. Counted, not measured: light
/// as far on the green side as ANSI C78.377 lets white lamps be (Duv 0.006), brought back through
/// `PLAIN` and `CURVE` to what a sensor sees.
const LAMPS: [[f32; 2]; 3] = [[0.95, 0.94], [1.10, 0.77], [1.21, 0.67]];

/// Kelvin, red gain and blue gain, both against those at 5000 K.
const CURVE: [(f32, f32, f32); 8] = [
    (2000.0, 0.50, 2.30),
    (2500.0, 0.60, 1.80),
    (3000.0, 0.70, 1.50),
    (4000.0, 0.87, 1.18),
    (5000.0, 1.00, 1.00),
    (6500.0, 1.15, 0.86),
    (8000.0, 1.24, 0.79),
    (12000.0, 1.36, 0.71),
];

/// Neighbours in a list sorted by the colour of the light, and the place between them (in mireds).
fn between<T>(list: &[T], kelvin: f32, k: impl Fn(&T) -> f32) -> Option<(&T, &T, f32)> {
    let last = list.len().checked_sub(1)?;
    let i = list.partition_point(|c| k(c) < kelvin);
    if i == 0 || i > last {
        let e = &list[i.min(last)];
        return Some((e, e, 0.0));
    }
    let (a, b) = (&list[i - 1], &list[i]);
    Some((a, b, (1.0 / kelvin - 1.0 / k(a)) / (1.0 / k(b) - 1.0 / k(a))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_of_known_sensors_are_whole() {
        for (chip, text) in BUILT_IN {
            let t: Tuning = toml::from_str(text).unwrap();
            assert!(t.whole() && !t.colour.is_empty() && matches!(t.falloff.len(), 0 | 3 | 4), "{chip}");
            for c in &t.colour {
                for r in t.matrix(c.kelvin).chunks(3) {
                    assert!((r.iter().sum::<f32>() - 1.0).abs() < 1e-4, "grey stays grey: {chip} {}", c.kelvin);
                }
            }
        }
    }

    #[test]
    fn faces_are_judged_in_common_colours_where_that_was_measured() {
        let t = Tuning::of("ov32b40");
        assert!(!t.colour.is_empty());
        let f = t.for_faces();
        assert!(f.colour.is_empty() && f.white == white() && f.matrix(4000.0) == PLAIN);
        assert!(!Tuning::of("gc08a8").for_faces().colour.is_empty(), "the others stay as they are");
    }

    #[test]
    fn an_unknown_sensor_works_too() {
        let t = Tuning::of("imx999");
        assert!(t.falloff(5000.0).is_none() && t.lens.is_none());
        assert_eq!(t.matrix(4000.0), PLAIN);
        for r in PLAIN.chunks(3) {
            assert!((r.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        }
        assert_eq!(Tuning::of("../../etc/passwd").black, 1.0 / 16.0);
    }

    #[test]
    fn gains_and_the_colour_of_the_light_answer_each_other() {
        let t = Tuning::of("s5kjns");
        for k in [2500.0, 3300.0, 5000.0, 6500.0, 9000.0] {
            assert!((t.kelvin(t.gains(k)) - k).abs() < 15.0, "{k}: {}", t.kelvin(t.gains(k)));
        }
        assert_eq!(t.gains(5000.0), [1.62, 1.55]);
    }

    #[test]
    fn a_matrix_between_two_lights_lies_between_them() {
        let t = Tuning::of("s5kjns");
        let (a, m, b) = (t.matrix(4050.0)[0], t.matrix(4500.0)[0], t.matrix(5000.0)[0]);
        assert!(a.min(b) <= m && m <= a.max(b));
        assert_eq!(t.matrix(1000.0), t.matrix(3000.0));
        assert_eq!(t.falloff(9000.0).unwrap().len(), GRID * GRID * 3);
    }
}
