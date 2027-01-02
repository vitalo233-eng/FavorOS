//! How a device without an energy preference of its own (ARM) follows the power modes, and the game
//! modes of its maker: how fast the processor and the graphics may go in each of them.
//!
//! The numbers are those the maker's own system sets for a game that it knows nothing about.

use favor_config::cpu_tuning::MakerMode;

/// The frequencies of one mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    pub mode: MakerMode,
    /// The first core of a cluster, its lowest and highest frequency in kHz.
    pub cpu: &'static [(u32, u32, u32)],
    /// The highest frequency of the graphics in Hz.
    pub gpu: u64,
}

/// By the name of the board in the device tree.
const BOARDS: &[(&str, &[Bounds])] = &[
    // gameperfconfig.xml of Lenovo's system 0.5.5, the game `default`.
    (
        "lenovo,baldur",
        &[
            Bounds { mode: MakerMode::Saver, cpu: &[(0, 384_000, 1_440_000), (6, 768_000, 1_632_000)], gpu: 646_000_000 },
            Bounds { mode: MakerMode::Balance, cpu: &[(0, 787_200, 1_996_800), (6, 1_132_800, 2_438_400)], gpu: 826_000_000 },
            Bounds { mode: MakerMode::Strong, cpu: &[(0, 787_200, 2_496_000), (6, 1_132_800, 4_608_000)], gpu: 902_000_000 },
        ],
    ),
];

/// The modes of the maker of this board, the slowest first; empty where they are not known.
pub fn of(board: &[String]) -> &'static [Bounds] {
    BOARDS.iter().find(|(b, _)| board.iter().any(|n| n == b)).map_or(&[], |(_, m)| m)
}

/// The graphics that share a chip, and its warmth, with the processor: the folder with their
/// frequencies. A graphics card has none.
pub fn graphics(root: &crate::cpu::Root) -> Option<std::path::PathBuf> {
    let all = std::fs::read_dir(root.at("sys/class/devfreq")).ok()?;
    all.flatten().filter(|e| e.file_name().to_string_lossy().contains("gpu")).map(|e| e.path()).min()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mode_is_faster_than_the_one_before() {
        for (name, modes) in BOARDS {
            assert_eq!(of(&["x".into(), name.to_string()]), *modes);
            for m in *modes {
                assert!(m.cpu.iter().all(|c| c.1 < c.2), "{name}");
            }
            for w in modes.windows(2) {
                assert!(w[0].gpu < w[1].gpu && w[0].cpu.iter().zip(w[1].cpu).all(|(a, b)| a.0 == b.0 && a.2 < b.2), "{name}");
            }
        }
        assert!(of(&["qcom,kaanapali".into()]).is_empty());
    }
}
