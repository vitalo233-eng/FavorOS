//! USB devices that fail with the kernel's usual settings (`usbcore.quirks`).

use std::fs;
use std::path::Path;

/// A phone in its boot loader («fastboot», the common id of Android): the one of the Xiaomi Mi 9 SE
/// says it can sleep between packets (LPM) and loses them when it does, so commands hang or get the
/// answer of the question before. `k` = never let it sleep.
const OURS: &[&str] = &["18d1:d00d:k"];

/// `now` with ours added; what the kernel command line says of the same device stays.
fn with_ours(now: &str) -> String {
    let mut all: Vec<&str> = now.trim().split(',').filter(|q| !q.is_empty()).collect();
    for q in OURS {
        let device = &q[..=q.rfind(':').unwrap_or(0)];
        if !all.iter().any(|a| a.to_lowercase().starts_with(device)) {
            all.push(q);
        }
    }
    all.join(",")
}

/// Holds for devices connected from now on.
pub fn apply(file: &Path) {
    let Ok(now) = fs::read_to_string(file) else { return };
    let all = with_ours(&now);
    if all != now.trim() {
        if let Err(e) = fs::write(file, &all) {
            eprintln!("[favor-init] {}: {e}", file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_in_its_boot_loader_does_not_sleep() {
        assert_eq!(with_ours("\n"), "18d1:d00d:k");
        assert_eq!(with_ours("0781:5580:bk\n"), "0781:5580:bk,18d1:d00d:k");
        assert_eq!(with_ours("18D1:D00D:g\n"), "18D1:D00D:g", "the person knows better");
        let file = std::env::temp_dir().join(format!("favor-usb-quirks-{}", std::process::id()));
        apply(&file);
        assert!(!file.exists(), "a kernel without USB");
        fs::write(&file, "\n").unwrap();
        apply(&file);
        apply(&file);
        assert_eq!(fs::read_to_string(&file).unwrap(), "18d1:d00d:k");
        let _ = fs::remove_file(&file);
    }
}
