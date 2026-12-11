//! `/dev/ttyFavorN` links to the terminals of `favor-win serial-bridge` (task 58.6): COM ports of
//! Windows drivers as Linux serial ports. The bridge runs as the user and asks for a link with a
//! file `/run/favor-serial/COMn` holding its pty path; favor-init (root) makes the link when the
//! pty belongs to the same user, and removes links whose request is gone.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub const REQUESTS: &str = "/run/favor-serial";

fn number(com: &str) -> Option<u32> {
    com.strip_prefix("COM").and_then(|n| n.parse().ok())
}

pub fn sync() {
    sync_in(Path::new(REQUESTS), Path::new("/dev"));
}

pub fn sync_in(requests: &Path, dev: &Path) {
    let mut wanted = Vec::new();
    for e in fs::read_dir(requests).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(n) = number(&name) else { continue };
        let Ok(meta) = e.metadata() else { continue };
        let Ok(target) = fs::read_to_string(e.path()) else { continue };
        let target = target.trim();
        // Only a pty of the user who asked.
        let ok = target.starts_with("/dev/pts/")
            && !target.contains("..")
            && fs::metadata(target).is_ok_and(|m| m.uid() == meta.uid());
        if !ok {
            continue;
        }
        let link = dev.join(format!("ttyFavor{n}"));
        if fs::read_link(&link).ok().as_deref() != Some(Path::new(target)) {
            let _ = fs::remove_file(&link);
            let _ = std::os::unix::fs::symlink(target, &link);
        }
        wanted.push(link);
    }
    for e in fs::read_dir(dev).into_iter().flatten().flatten() {
        let p = e.path();
        let is_ours = e.file_name().to_string_lossy().starts_with("ttyFavor")
            && fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink());
        if is_ours && !wanted.contains(&p) {
            let _ = fs::remove_file(&p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_own_ptys_and_drops_stale_links() {
        let tmp = tempfile::tempdir().unwrap();
        let (req, dev) = (tmp.path().join("req"), tmp.path().join("dev"));
        fs::create_dir_all(&req).unwrap();
        fs::create_dir_all(&dev).unwrap();
        // A pty path outside /dev/pts is refused; a stale link goes away.
        fs::write(req.join("COM3"), "/etc/shadow").unwrap();
        std::os::unix::fs::symlink("/dev/pts/9", dev.join("ttyFavor7")).unwrap();
        sync_in(&req, &dev);
        assert!(fs::symlink_metadata(dev.join("ttyFavor3")).is_err());
        assert!(fs::symlink_metadata(dev.join("ttyFavor7")).is_err());
        assert_eq!(number("COM12"), Some(12));
        assert_eq!(number("LPT1"), None);
    }
}
