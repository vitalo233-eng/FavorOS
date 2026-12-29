//! The lamp at the back camera as a flashlight. The kernel gives it as an LED named by its
//! function ("white:flash", "white:torch"); steady light through it is limited by the driver.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const LEDS: &str = "/sys/class/leds";

fn lamps(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let function = name.rsplit(':').next().unwrap_or_default();
            let function = function.split(['-', '_']).next().unwrap_or_default();
            matches!(function, "flash" | "torch")
        })
        .map(|e| e.path())
        .collect();
    all.sort();
    // Where the kernel tells them apart, the torch is the one meant for steady light.
    if let Some(torch) = all.iter().find(|p| is_torch(p)).cloned() {
        return vec![torch];
    }
    all
}

fn is_torch(lamp: &Path) -> bool {
    lamp.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("torch"))
}

fn number(file: PathBuf) -> Option<u32> {
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
}

/// How bright the lamp may be for long. A flash lit for minutes at the most the driver lets
/// through gets hot.
fn most(lamp: &Path) -> u32 {
    let most = number(lamp.join("max_brightness")).unwrap_or(1).max(1);
    if is_torch(lamp) { most } else { most.div_ceil(2) }
}

/// The level that was chosen, 0: none yet (`defaultEnabledLevelForUser`).
static CHOSEN: AtomicU32 = AtomicU32::new(0);

/// Whether the lamp is lit; `None` without one.
pub fn torch() -> Option<bool> {
    let lamps = lamps(Path::new(LEDS));
    (!lamps.is_empty()).then(|| lamps.into_iter().any(|l| number(l.join("brightness")).is_some_and(|v| v > 0)))
}

/// The level of the lamp, or the one it will be lit with, and the most it has. `None`: it is only
/// on or off.
pub fn level() -> Option<(u32, u32)> {
    level_in(Path::new(LEDS), CHOSEN.load(Ordering::Relaxed))
}

fn level_in(dir: &Path, chosen: u32) -> Option<(u32, u32)> {
    let lamp = lamps(dir).into_iter().next()?;
    let most = most(&lamp);
    let now = number(lamp.join("brightness")).unwrap_or(0);
    let shown = if now > 0 { now } else if chosen > 0 { chosen } else { most };
    (most > 1).then_some((shown.min(most), most))
}

pub fn set_torch(on: bool) -> std::io::Result<()> {
    set_in(Path::new(LEDS), if on { CHOSEN.load(Ordering::Relaxed) } else { 0 }, on)
}

/// Lights the lamp at `level`; `keep`: it is lit so the next time as well.
pub fn set_level(level: u32, keep: bool) -> std::io::Result<()> {
    if keep && level > 0 {
        CHOSEN.store(level, Ordering::Relaxed);
    }
    set_in(Path::new(LEDS), level, level > 0)
}

/// `level` is of the first lamp, the others shine as much of what they can; 0: at the most.
fn set_in(dir: &Path, level: u32, on: bool) -> std::io::Result<()> {
    let lamps = lamps(dir);
    let first = lamps.first().map_or(1, |l| most(l));
    for lamp in lamps {
        let most = most(&lamp);
        let level = match level {
            _ if !on => 0,
            0 => most,
            l => (u64::from(l.min(first)) * u64::from(most)).div_ceil(u64::from(first)) as u32,
        };
        std::fs::write(lamp.join("brightness"), level.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_and_lights_the_lamp() {
        let dir = std::env::temp_dir().join(format!("favor-torch-{}", std::process::id()));
        let led = |name: &str| {
            let d = dir.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("max_brightness"), "255\n").unwrap();
            std::fs::write(d.join("brightness"), "0\n").unwrap();
            d
        };
        led("input3::capslock");
        led("white:status");
        assert!(lamps(&dir).is_empty());
        let flash = led("white:flash");
        set_in(&dir, 0, true).unwrap();
        assert_eq!(number(flash.join("brightness")), Some(128));
        set_in(&dir, 0, false).unwrap();
        assert_eq!(number(flash.join("brightness")), Some(0));
        // Its brightness is chosen up to what it may have for long.
        assert_eq!(level_in(&dir, 0), Some((128, 128)));
        assert_eq!(level_in(&dir, 40), Some((40, 128)));
        set_in(&dir, 40, true).unwrap();
        assert_eq!(level_in(&dir, 0), Some((40, 128)));
        set_in(&dir, 400, true).unwrap();
        assert_eq!(number(flash.join("brightness")), Some(128));
        let torch = led("yellow:torch-0");
        assert_eq!(lamps(&dir), [torch]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
