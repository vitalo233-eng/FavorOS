//! Colours of the whole screen for eyes that need it: dimmer than the lowest brightness, inverted,
//! or with colours a person does not tell apart moved to others.
//!
//! The matrices are ported from AOSP `android-17.0.0_r2` (`ReduceBrightColorsTintController`,
//! `ColorDisplayService`, `Daltonizer` of SurfaceFlinger), Apache-2.0.

use serde::{Deserialize, Serialize};

/// Rows of red, green and blue.
pub type Matrix = [[f32; 3]; 3];

pub const SAME: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Which colours are told apart badly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Weak {
    #[default]
    Green,
    Red,
    Blue,
    /// No colours at all.
    Grey,
}

impl Weak {
    pub const ALL: [Weak; 4] = [Weak::Green, Weak::Red, Weak::Blue, Weak::Grey];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vision {
    pub dim: bool,
    /// Percent, 25..=90.
    pub dim_strength: u32,
    pub invert: bool,
    pub correct: bool,
    pub weak: Weak,
    /// 1..=10
    pub correct_strength: u32,
}

impl Default for Vision {
    fn default() -> Self {
        Self { dim: false, dim_strength: 50, invert: false, correct: false, weak: Weak::Green, correct_strength: 10 }
    }
}

/// `GetCvdSimulationMatrix`: for each cell the factors of the square, of the strength and of one.
const RED: [[f32; 3]; 9] = [
    [0.4720, -1.2946, 0.9857], [-0.6128, 1.6326, 0.0187], [0.1407, -0.3380, -0.0044],
    [-0.1420, 0.2488, 0.0044], [0.1872, -0.3908, 0.9942], [-0.0451, 0.1420, 0.0013],
    [0.0222, -0.0253, -0.0004], [-0.0290, -0.0201, 0.0006], [0.0068, 0.0454, 0.9990],
];
const GREEN: [[f32; 3]; 9] = [
    [0.5442, -1.1454, 0.9818], [-0.7091, 1.5287, 0.0238], [0.1650, -0.3833, -0.0055],
    [-0.1664, 0.4368, 0.0056], [0.2178, -0.5327, 0.9927], [-0.0514, 0.0958, 0.0017],
    [0.0180, -0.0288, -0.0006], [-0.0232, -0.0649, 0.0007], [0.0052, 0.0360, 0.9998],
];
const BLUE: [[f32; 3]; 9] = [
    [0.4275, -0.0181, 0.9307], [-0.2454, 0.0013, 0.0827], [-0.1821, 0.0168, -0.0134],
    [-0.1280, 0.0047, 0.0202], [0.0233, -0.0398, 0.9728], [0.1048, 0.0352, 0.0070],
    [-0.0156, 0.0061, 0.0071], [0.3841, 0.2947, 0.0151], [-0.3685, -0.3008, 0.9778],
];

pub fn times(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|i| a[r][i] * b[i][c]).sum()))
}

impl Vision {
    /// What every channel is multiplied by, for values as they are sent to the screen
    /// (`config_reduceBrightColorsCoefficientsNonlinear`).
    pub fn dimmed(&self) -> f32 {
        if !self.dim {
            return 1.0;
        }
        let s = self.dim_strength.clamp(25, 90) as f32 / 100.0;
        (s * s * -0.442_995_35 + s * -0.243_407_77 + 0.980_906_3).clamp(0.0, 1.0)
    }

    /// `Daltonizer::updateColorTransformNew`; without colours `MATRIX_GRAYSCALE`.
    pub fn correction(&self) -> Matrix {
        if !self.correct {
            return SAME;
        }
        // Where the lost part of a colour goes.
        let (cells, moved): (_, Matrix) = match self.weak {
            Weak::Grey => return [[0.2126, 0.7152, 0.0722]; 3],
            Weak::Red => (&RED, [[0.0, 0.0, 0.0], [0.7, 1.0, 0.0], [0.7, 0.0, 1.0]]),
            Weak::Green => (&GREEN, [[1.0, 0.7, 0.0], [0.0, 0.0, 0.0], [0.0, 0.7, 1.0]]),
            Weak::Blue => (&BLUE, [[1.0, 0.0, 0.7], [0.0, 1.0, 0.7], [0.0, 0.0, 0.0]]),
        };
        let s = self.correct_strength.clamp(1, 10) as f32 / 10.0;
        let lost: Matrix = std::array::from_fn(|r| {
            std::array::from_fn(|c| {
                let [a, b, k] = cells[r * 3 + c];
                SAME[r][c] - (a * s * s + b * s + k)
            })
        });
        let add = times(&moved, &lost);
        std::array::from_fn(|r| std::array::from_fn(|c| SAME[r][c] + add[r][c]))
    }

    /// The matrix before the curves of the screen, which then get `gains`; `true`: the curves run
    /// from light to dark. `gains` are the night light and the like, a part of what is inverted.
    pub fn screen(&self, gains: [f32; 3]) -> (Matrix, [f32; 3], bool) {
        let gains = gains.map(|g| g * self.dimmed());
        if !self.invert {
            return (self.correction(), gains, false);
        }
        // `MATRIX_INVERT_COLOR` is one and this, taken away.
        const LESS: Matrix = [[-0.402, 1.174, 0.228], [0.598, 0.174, 0.228], [0.599, 1.175, -0.772]];
        let gained: Matrix = std::array::from_fn(|r| self.correction()[r].map(|v| v * gains[r]));
        (times(&LESS, &gained), [1.0; 3], true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(v: &Vision, gains: [f32; 3], c: [f32; 3]) -> [f32; 3] {
        let (m, g, back) = v.screen(gains);
        std::array::from_fn(|r| {
            let x = (0..3).map(|i| m[r][i] * c[i]).sum::<f32>().clamp(0.0, 1.0) * g[r];
            if back { 1.0 - x } else { x }
        })
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.03)
    }

    #[test]
    fn colours_go_where_android_puts_them() {
        let off = Vision::default();
        assert_eq!(off.screen([1.0, 0.8, 0.6]), (SAME, [1.0, 0.8, 0.6], false));
        // Light becomes dark and a colour stays that colour.
        let v = Vision { invert: true, ..off.clone() };
        assert!(near(shown(&v, [1.0; 3], [1.0; 3]), [0.0; 3]) && near(shown(&v, [1.0; 3], [0.0; 3]), [1.0; 3]));
        let red = shown(&v, [1.0; 3], [0.8, 0.1, 0.1]);
        assert!(red[0] > red[1] + 0.3 && red[0] > red[2] + 0.3, "{red:?}");
        // White and grey stay as they are under a correction, whichever it is.
        for weak in Weak::ALL {
            let v = Vision { correct: true, weak, ..off.clone() };
            assert!(near(shown(&v, [1.0; 3], [0.5; 3]), [0.5; 3]), "{weak:?}");
            assert_ne!(v.correction(), SAME);
        }
        // Half of the light is left at the usual strength, and never none of it.
        let v = Vision { dim: true, ..off };
        assert!((v.dimmed().powf(2.2) - 0.52).abs() < 0.02, "{}", v.dimmed());
        assert!(Vision { dim_strength: 900, ..v }.dimmed() > 0.3);
    }
}
