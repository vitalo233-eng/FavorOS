//! Minimal parser for `/usr/share/libwacom/*.tablet` hardware descriptions.
//! Lets Settings auto-detect the exact ExpressKey count, touch ring / strip presence,
//! and whether a connected device is a pen display (`IntegratedIn=Display`) vs a desk tablet.

use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabletHardwareInfo {
    /// Number of physical ExpressKeys reported by libwacom (clamped to 0..=12).
    pub buttons: usize,
    /// True if the tablet has a touch ring or mechanical dial.
    pub has_ring: bool,
    /// True if the tablet has one or more touch strips.
    pub has_strip: bool,
    /// True if this is an integrated pen display (Cintiq, Artist, Kamvas, etc.).
    pub is_display: bool,
}

impl Default for TabletHardwareInfo {
    fn default() -> Self {
        Self {
            buttons: 8,
            has_ring: true,
            has_strip: true,
            is_display: true,
        }
    }
}

/// Parses a single `.tablet` INI document and returns `(name, info)`.
pub fn parse_tablet_file(text: &str) -> Option<(String, TabletHardwareInfo)> {
    let mut section = "";
    let mut name = String::new();
    let mut buttons = 0usize;
    let mut has_ring = false;
    let mut has_strip = false;
    let mut is_display = false;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(s) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = s.trim();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match (section, k) {
            ("Device", "Name") => name = v.to_string(),
            ("Device", "IntegratedIn") => {
                is_display = v.split(';').any(|p| p.trim().eq_ignore_ascii_case("Display"));
            }
            ("Features", "Buttons") => {
                if let Ok(n) = v.parse::<usize>() {
                    buttons = n.min(12);
                }
            }
            ("Features", "Ring") | ("Features", "Ring2") => {
                if v.eq_ignore_ascii_case("true") {
                    has_ring = true;
                }
            }
            ("Features", "NumStrips") => {
                if v.parse::<usize>().unwrap_or(0) > 0 {
                    has_strip = true;
                }
            }
            ("Features", "Reversible") => {}
            _ => {}
        }
    }

    if name.is_empty() {
        return None;
    }
    Some((
        name,
        TabletHardwareInfo {
            buttons,
            has_ring,
            has_strip,
            is_display,
        },
    ))
}

/// Looks up hardware metadata for a normalized tablet name in `/usr/share/libwacom`.
pub fn lookup_by_name(device_name: &str) -> Option<TabletHardwareInfo> {
    lookup_in_dir(Path::new("/usr/share/libwacom"), device_name)
}

pub fn lookup_in_dir(dir: &Path, device_name: &str) -> Option<TabletHardwareInfo> {
    let needle = device_name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(usize, TabletHardwareInfo)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("tablet") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Some((name, info)) = parse_tablet_file(&text) else { continue };
        let cand = name.to_ascii_lowercase();
        if cand == needle {
            return Some(info);
        }
        if needle.contains(&cand) || cand.contains(&needle) {
            let score = cand.len().min(needle.len());
            if best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, info));
            }
        }
    }
    best.map(|(_, i)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desk_tablet_and_pen_display_metadata() {
        let intuos = "\
[Device]
Name=Wacom Intuos Pro M
IntegratedIn=
[Features]
Stylus=true
Ring=true
Buttons=8
NumStrips=0
";
        let (name, info) = parse_tablet_file(intuos).unwrap();
        assert_eq!(name, "Wacom Intuos Pro M");
        assert_eq!(info.buttons, 8);
        assert!(info.has_ring);
        assert!(!info.has_strip);
        assert!(!info.is_display);

        let cintiq = "\
[Device]
Name=Wacom Cintiq 16
IntegratedIn=Display;
[Features]
Stylus=true
Buttons=0
NumStrips=2
";
        let (_, dinfo) = parse_tablet_file(cintiq).unwrap();
        assert!(dinfo.is_display);
        assert_eq!(dinfo.buttons, 0);
        assert!(dinfo.has_strip);
    }
}
