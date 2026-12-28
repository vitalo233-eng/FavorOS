//! CUPS queues for printers run by Windows drivers (task 58.6). `favor-win device-bridge` (user)
//! asks for a queue with a file `/run/favor-printers/Windows-<name>` holding the Windows printer
//! name; favor-init (root) adds the queue with the `favor-windows` backend and removes queues
//! whose request is gone.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};

pub const REQUESTS: &str = "/run/favor-printers";

/// `favor-windows:/<uid>/<percent-encoded printer name>`
pub fn device_uri(uid: u32, printer: &str) -> String {
    let mut enc = String::new();
    for b in printer.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
            enc.push(b as char);
        } else {
            enc.push_str(&format!("%{b:02X}"));
        }
    }
    format!("favor-windows:/{uid}/{enc}")
}

fn valid_queue(name: &str) -> bool {
    name.starts_with("Windows-") && name.len() < 128 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Queues with the favor-windows backend that CUPS has now: (queue, uri).
fn existing() -> Vec<(String, String)> {
    let Ok(out) = Command::new("lpstat").arg("-v").stderr(Stdio::null()).output() else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            // "device for Windows-X: favor-windows:/1000/X"
            let rest = l.strip_prefix("device for ")?;
            let (q, uri) = rest.split_once(": ")?;
            uri.starts_with("favor-windows:").then(|| (q.to_string(), uri.trim().to_string()))
        })
        .collect()
}

pub fn sync() {
    if !Path::new("/usr/sbin/lpadmin").exists() {
        return;
    }
    let mut wanted = Vec::new();
    for e in fs::read_dir(REQUESTS).into_iter().flatten().flatten() {
        let queue = e.file_name().to_string_lossy().to_string();
        let (Ok(meta), Ok(printer)) = (e.metadata(), fs::read_to_string(e.path())) else { continue };
        if !valid_queue(&queue) || printer.is_empty() || printer.len() > 256 || printer.contains('\n') {
            continue;
        }
        wanted.push((queue, device_uri(meta.uid(), &printer), printer));
    }
    let have = existing();
    for (queue, uri, printer) in &wanted {
        if !have.iter().any(|(q, u)| q == queue && u == uri) {
            let _ = Command::new("/usr/sbin/lpadmin")
                .args(["-p", queue, "-E", "-v", uri, "-D", printer, "-L", "Windows driver"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    for (queue, _) in have {
        if !wanted.iter().any(|(q, _, _)| *q == queue) {
            let _ = Command::new("/usr/sbin/lpadmin").args(["-x", &queue]).stderr(Stdio::null()).status();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_and_queue_names() {
        assert_eq!(device_uri(1000, "EPSON L3150 Series"), "favor-windows:/1000/EPSON%20L3150%20Series");
        assert!(valid_queue("Windows-EPSON_L3150"));
        assert!(!valid_queue("Windows-a b"));
        assert!(!valid_queue("HP"));
    }
}
