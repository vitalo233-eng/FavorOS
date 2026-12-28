//! The clock of a graphics chip whose governor looks only every few dozen milliseconds: a finger
//! has moved half the screen before it notices. While something moves the clock does not fall
//! below the middle; at rest the governor is free again.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

use tracing::{info, warn};

/// After the last movement: the next one mostly follows at once.
const HOLD: Duration = Duration::from_millis(400);

#[derive(Debug)]
struct Clock {
    dir: PathBuf,
    lowest: u64,
    raised: u64,
}

impl Clock {
    /// The graphics chip among the kernel's frequency devices in `root`, by its name.
    fn find(root: &Path) -> Option<Self> {
        std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).find_map(|dir| {
            dir.file_name()?.to_str()?.contains("gpu").then_some(())?;
            let steps = std::fs::read_to_string(dir.join("available_frequencies")).ok()?;
            let steps: Vec<u64> = steps.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            let (mut lowest, raised) = steps_of(&steps)?;
            // A device may have a floor of its own.
            let now = std::fs::read_to_string(dir.join("min_freq")).ok().and_then(|s| s.trim().parse().ok());
            if let Some(now) = now.filter(|&n| n > lowest && n < raised) {
                lowest = now;
            }
            Some(Self { dir, lowest, raised })
        })
    }

    fn set(&self, up: bool) -> std::io::Result<()> {
        std::fs::write(self.dir.join("min_freq"), if up { self.raised } else { self.lowest }.to_string())
    }
}

/// The lowest step and the one to hold while something moves: the first from 62 % of the highest.
fn steps_of(steps: &[u64]) -> Option<(u64, u64)> {
    let (low, high) = (*steps.iter().min()?, *steps.iter().max()?);
    let raised = steps.iter().copied().filter(|s| s * 100 >= high * 62).min()?;
    (raised > low).then_some((low, raised))
}

/// Set from the drawing thread, written by one of its own: the kernel takes its time.
#[derive(Debug, Default)]
pub struct GpuClock {
    moves: Option<Sender<()>>,
}

impl GpuClock {
    pub fn start() -> Self {
        let Some(clock) = Clock::find(Path::new("/sys/class/devfreq")) else { return Self::default() };
        // Also what a compositor that ended in the middle of a movement has left behind.
        if let Err(err) = clock.set(false) {
            warn!("The GPU's clock stays with its governor: {err}");
            return Self::default();
        }
        info!("GPU clock while something moves: from {} MHz", clock.raised / 1_000_000);
        let (moves, told) = channel::<()>();
        let run = move || {
            while told.recv().is_ok() {
                let _ = clock.set(true);
                while told.recv_timeout(HOLD) == Ok(()) {}
                let _ = clock.set(false);
            }
        };
        match std::thread::Builder::new().name("gpu-clock".into()).spawn(run) {
            Ok(_) => Self { moves: Some(moves) },
            Err(_) => Self::default(),
        }
    }

    /// Something moves now.
    pub fn moves(&self) {
        if let Some(m) = &self.moves {
            let _ = m.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_middle_step_is_held() {
        let adreno = [220, 285, 317, 350, 421, 492, 545, 599, 640, 734, 791, 818].map(|m| m * 1_000_000);
        assert_eq!(steps_of(&adreno), Some((220_000_000, 545_000_000)));
        assert_eq!(steps_of(&[500]), None);
        assert_eq!(steps_of(&[]), None);
    }
}
