//! The installed system image is kept uncompressed: downloads and the ISO carry the small xz
//! SquashFS, and the installer and updates repack it once, so programs start without decompression.

use std::path::Path;
use std::process::Command;

/// Repacks the SquashFS `src` into an uncompressed SquashFS at `dst`, streaming (no unpacked copy
/// on disk). Writes `dst.tmp` first; on any error `dst` is untouched and the caller keeps `src`.
pub fn expand_image(src: &Path, dst: &Path) -> Result<(), String> {
    let tmp = dst.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let out = Command::new("sh")
        .args([
            "-c",
            "set -o pipefail; unsquashfs -pf - \"$1\" | mksquashfs - \"$2\" -pf - -noI -noD -noF -noX -noappend -quiet",
            "sh",
        ])
        .arg(src)
        .arg(&tmp)
        .output()
        .map_err(|e| e.to_string())?;
    let ok = out.status.success()
        && std::fs::File::open(&tmp).and_then(|f| f.sync_all()).is_ok()
        && std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0)
            >= std::fs::metadata(src).map(|m| m.len()).unwrap_or(u64::MAX);
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    std::fs::rename(&tmp, dst).map_err(|e| e.to_string())
}

/// Disk space the uncompressed image needs, estimated from the compressed size (xz ≈ 3×).
pub fn expanded_size_estimate(compressed: u64) -> u64 {
    compressed.saturating_mul(3)
}
