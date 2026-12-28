//! Which Adreno a Snapdragon has. The screen's part of the driver is the card in `/sys/class/drm`;
//! the graphics processor itself is a device of its own, described by the device tree.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Adreno {
    /// `Qualcomm Adreno 830`; without the number when the device tree does not tell it.
    pub name: String,
    /// The chip as the driver knows it: `7.3.0.1`.
    pub chip: String,
    /// The device: its clock is in `devfreq` below it.
    pub device: PathBuf,
}

/// The graphics processor of the system whose `sys` folder this is.
pub fn find(sys: &Path) -> Option<Adreno> {
    let mut places: Vec<PathBuf> = ["class/devfreq", "bus/platform/drivers/adreno"]
        .iter()
        .flat_map(|d| std::fs::read_dir(sys.join(d)).into_iter().flatten().flatten())
        .map(|e| e.path())
        .collect();
    places.sort();
    places.into_iter().find_map(|p| {
        let device = if p.join("device/of_node").exists() { p.join("device") } else { p };
        let own = compatible(&device.join("of_node"), "qcom,adreno-")?;
        let chip = chip(&own).unwrap_or_default();
        let number = own.split_once('.').map(|(n, _)| n.to_string()).or_else(|| gmu(&device.join("of_node"))).and_then(|n| marketing(&n));
        Some(Adreno { name: number.map_or("Qualcomm Adreno".into(), |n| format!("Qualcomm Adreno {n}")), chip, device })
    })
}

/// The rest of the first `compatible` that begins with `prefix`.
fn compatible(node: &Path, prefix: &str) -> Option<String> {
    let raw = std::fs::read(node.join("compatible")).ok()?;
    raw.split(|b| *b == 0).filter_map(|c| std::str::from_utf8(c).ok()).find_map(|c| c.strip_prefix(prefix)).map(String::from)
}

/// The number in the name of its helper (`qcom,adreno-gmu-830.1`), which stands beside it in the tree.
fn gmu(node: &Path) -> Option<String> {
    let beside = std::fs::canonicalize(node).ok()?.parent()?.to_path_buf();
    std::fs::read_dir(beside)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("gmu@"))
        .find_map(|e| compatible(&e.path(), "qcom,adreno-gmu-"))
        .map(|c| c.split('.').next().unwrap_or_default().to_string())
}

/// `830` stays, `x185` is `X1-85`.
fn marketing(n: &str) -> Option<String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match n.strip_prefix('x') {
        Some(x) if digits(x) && x.len() == 3 => Some(format!("X{}-{}", &x[..1], &x[1..])),
        None if digits(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `44050001` → `44.5.0.1`, as the driver writes it; `730.1` → `7.3.0.1`.
fn chip(own: &str) -> Option<String> {
    if let Some((n, patch)) = own.split_once('.') {
        let d: Vec<char> = n.chars().collect();
        return (d.len() == 3 && d.iter().all(char::is_ascii_digit)).then(|| format!("{}.{}.{}.{patch}", d[0], d[1], d[2]));
    }
    let id = u32::from_str_radix(own, 16).ok().filter(|_| own.len() == 8)?;
    let [a, b, c, d] = id.to_be_bytes();
    Some(format!("{a:x}.{b:x}.{c:x}.{d:x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(gpu: &str, gmu: &str) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let soc = t.path().join("firmware/devicetree/base/soc@0");
        std::fs::create_dir_all(soc.join("gpu@3d00000")).unwrap();
        std::fs::create_dir_all(soc.join("gmu@3d6a000")).unwrap();
        std::fs::write(soc.join("gpu@3d00000/compatible"), format!("{gpu}\0qcom,adreno\0")).unwrap();
        std::fs::write(soc.join("gmu@3d6a000/compatible"), format!("{gmu}\0qcom,adreno-gmu\0")).unwrap();
        let dev = t.path().join("devices/platform/soc@0/3d00000.gpu");
        std::fs::create_dir_all(dev.join("devfreq/3d00000.gpu")).unwrap();
        std::os::unix::fs::symlink(soc.join("gpu@3d00000"), dev.join("of_node")).unwrap();
        std::os::unix::fs::symlink(&dev, dev.join("devfreq/3d00000.gpu/device")).unwrap();
        std::fs::create_dir_all(t.path().join("class/devfreq")).unwrap();
        std::os::unix::fs::symlink(dev.join("devfreq/3d00000.gpu"), t.path().join("class/devfreq/3d00000.gpu")).unwrap();
        t
    }

    #[test]
    fn names_from_the_device_tree() {
        for (gpu, gmu, name, chip) in [
            ("qcom,adreno-730.1", "qcom,adreno-gmu-730.1", "Qualcomm Adreno 730", "7.3.0.1"),
            ("qcom,adreno-44050001", "qcom,adreno-gmu-830.1", "Qualcomm Adreno 830", "44.5.0.1"),
            ("qcom,adreno-43050c01", "qcom,adreno-gmu-x185.1", "Qualcomm Adreno X1-85", "43.5.c.1"),
            ("qcom,adreno-44050001", "qcom,other", "Qualcomm Adreno", "44.5.0.1"),
        ] {
            let t = tree(gpu, gmu);
            let a = find(t.path()).unwrap();
            assert_eq!((a.name.as_str(), a.chip.as_str()), (name, chip));
            assert!(a.device.join("devfreq").is_dir());
        }
        assert_eq!(find(tempfile::tempdir().unwrap().path()), None);
    }
}
