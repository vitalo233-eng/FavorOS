//! The lamp at the back camera as a flashlight. The kernel gives it as an LED named by its
//! function ("white:flash", "white:torch"); steady light through it is limited by the driver.

use std::path::{Path, PathBuf};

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

/// Whether the lamp is lit; `None` without one.
pub fn torch() -> Option<bool> {
    let lamps = lamps(Path::new(LEDS));
    (!lamps.is_empty()).then(|| lamps.into_iter().any(|l| number(l.join("brightness")).is_some_and(|v| v > 0)))
}

pub fn set_torch(on: bool) -> std::io::Result<()> {
    set_in(Path::new(LEDS), on)
}

fn set_in(dir: &Path, on: bool) -> std::io::Result<()> {
    for lamp in lamps(dir) {
        let most = number(lamp.join("max_brightness")).unwrap_or(1);
        // A flash lit for minutes at the most the driver lets through gets hot.
        let level = if !on { 0 } else if is_torch(&lamp) { most } else { most.div_ceil(2) };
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
        set_in(&dir, true).unwrap();
        assert_eq!(number(flash.join("brightness")), Some(128));
        set_in(&dir, false).unwrap();
        assert_eq!(number(flash.join("brightness")), Some(0));
        let torch = led("yellow:torch-0");
        assert_eq!(lamps(&dir), [torch]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
