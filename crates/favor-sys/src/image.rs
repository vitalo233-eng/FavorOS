//! The installed system image is kept uncompressed: downloads and the ISO carry the small xz
//! SquashFS, and the installer and updates repack it once, so programs start without decompression.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Repacks the SquashFS `src` into an uncompressed SquashFS at `dst`, streaming (no unpacked copy
/// on disk). Writes `dst.tmp` first; on any error `dst` is untouched and the caller keeps `src`.
pub fn expand_image(src: &Path, dst: &Path) -> Result<(), String> {
    expand_image_with(src, dst, |_| {})
}

/// The same; `at` hears a few times a second how many bytes are written.
pub fn expand_image_with(src: &Path, dst: &Path, mut at: impl FnMut(u64)) -> Result<(), String> {
    let tmp = dst.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let len = |p: &Path| std::fs::metadata(p).map(|m| m.len());
    let mut job = Command::new("sh")
        .args([
            "-c",
            "set -o pipefail; unsquashfs -pf - \"$1\" | mksquashfs - \"$2\" -pf - -noI -noD -noF -noX -noappend -quiet",
            "sh",
        ])
        .arg(src)
        .arg(&tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut said = job.stderr.take();
    let listener = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = said.as_mut().map(|s| s.read_to_end(&mut text));
        text
    });
    let ended = loop {
        match job.try_wait() {
            Ok(Some(status)) => break Ok(status.success()),
            Ok(None) => {}
            Err(e) => break Err(e.to_string()),
        }
        at(len(&tmp).unwrap_or(0));
        std::thread::sleep(Duration::from_millis(200));
    };
    let text = listener.join().unwrap_or_default();
    let ok = ended == Ok(true)
        && std::fs::File::open(&tmp).and_then(|f| f.sync_all()).is_ok()
        && len(&tmp).unwrap_or(0) >= len(src).unwrap_or(u64::MAX);
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return Err(ended.err().unwrap_or_else(|| String::from_utf8_lossy(&text).trim().to_string()));
    }
    std::fs::rename(&tmp, dst).map_err(|e| e.to_string())
}

/// Whether the files in a SquashFS lie there as they are (`mksquashfs -noD`).
pub fn is_uncompressed(image: &Path) -> std::io::Result<bool> {
    let mut head = [0u8; 26];
    std::fs::File::open(image)?.read_exact(&mut head)?;
    Ok(head[..4] == *b"hsqs" && u16::from_le_bytes([head[24], head[25]]) & 2 != 0)
}

/// Disk space the uncompressed image needs, estimated from the compressed size (xz ≈ 3×).
pub fn expanded_size_estimate(compressed: u64) -> u64 {
    compressed.saturating_mul(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unpacked_image_holds_the_same_files() {
        let have = |p: &str| Command::new(p).arg("-version").output().is_ok();
        if !have("mksquashfs") || !have("unsquashfs") {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let (tree, small, big) = (d.path().join("tree"), d.path().join("small.sqsh"), d.path().join("big.sqsh"));
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("words"), "again and again ".repeat(60_000)).unwrap();
        std::os::unix::fs::symlink("words", tree.join("link")).unwrap();
        assert!(Command::new("mksquashfs").args([&tree, &small]).args(["-quiet", "-no-progress"]).stdout(Stdio::null()).status().unwrap().success());
        assert!(!is_uncompressed(&small).unwrap());
        expand_image_with(&small, &big, |_| {}).unwrap();
        assert!(is_uncompressed(&big).unwrap());
        assert!(std::fs::metadata(&big).unwrap().len() > 960_000);
        let out = Command::new("unsquashfs").arg("-cat").arg(&big).arg("words").output().unwrap();
        assert_eq!(out.stdout, std::fs::read(tree.join("words")).unwrap());

        // A file that is no image: an error, and nothing new beside it.
        std::fs::write(&small, "hsqs, but no more").unwrap();
        std::fs::remove_file(&big).unwrap();
        assert!(expand_image(&small, &big).is_err());
        assert!(!big.exists() && !big.with_extension("tmp").exists());
    }
}
