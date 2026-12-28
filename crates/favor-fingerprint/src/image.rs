//! The application for the reader, read from the firmware of the device itself. It is signed and
//! QTEE checks the signature; nothing is changed here.

use std::ffi::CString;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

/// Larger ones do not exist; a broken header must not take all memory.
const MAX: usize = 64 << 20;

fn bad(what: &str) -> Error {
    Error::new(ErrorKind::InvalidData, what.to_string())
}

/// Joins `NAME.mdt` and its parts `NAME.b00`, `NAME.b01`… into the ELF file they were cut from.
pub fn join(dir: &Path, name: &str) -> Result<Vec<u8>> {
    let mdt = std::fs::read(dir.join(format!("{name}.mdt")))?;
    if mdt.len() < 64 || mdt[..4] != *b"\x7fELF" || mdt[5] != 1 {
        return Err(bad("not an ELF header"));
    }
    let wide = mdt[4] == 2;
    let field = |at: usize, bytes: usize| -> Result<usize> {
        let b = mdt.get(at..at + bytes).ok_or_else(|| bad("short ELF header"))?;
        Ok(b.iter().rev().fold(0u64, |n, b| n << 8 | u64::from(*b)) as usize)
    };
    let (table, entry, count) =
        if wide { (field(32, 8)?, field(54, 2)?, field(56, 2)?) } else { (field(28, 4)?, field(42, 2)?, field(44, 2)?) };
    let mut out = Vec::new();
    for n in 0..count {
        let at = table.checked_add(n * entry).filter(|a| *a < MAX).ok_or_else(|| bad("ELF header"))?;
        let (offset, size) = if wide { (field(at + 8, 8)?, field(at + 32, 8)?) } else { (field(at + 4, 4)?, field(at + 16, 4)?) };
        if size == 0 {
            continue;
        }
        let end = offset.checked_add(size).filter(|e| *e <= MAX).ok_or_else(|| bad("ELF header"))?;
        let part = std::fs::read(dir.join(format!("{name}.b{n:02}")))?;
        if out.len() < end {
            out.resize(end, 0);
        }
        out[offset..end].copy_from_slice(part.get(..size).ok_or_else(|| bad("short part"))?);
    }
    if out.is_empty() { Err(bad("nothing to load")) } else { Ok(out) }
}

/// The firmware partition of the running slot, mounted read-only while this lives.
struct Mounted(PathBuf);

impl Mounted {
    fn new() -> Result<Self> {
        let told = favor_sys::phone_boot::told()?;
        let part = match favor_sys::phone_boot::slot(&told) {
            Some(s) => format!("/dev/disk/by-partlabel/modem{s}"),
            _ => return Err(Error::new(ErrorKind::NotFound, "the running slot is not known")),
        };
        let at = PathBuf::from("/run/favor-fingerprint/firmware");
        std::fs::create_dir_all(&at)?;
        let c = |s: &str| CString::new(s).map_err(|_| bad("name"));
        let (src, dst, kind) = (c(&part)?, c(&at.to_string_lossy())?, c("vfat")?);
        let flags = libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        // SAFETY: valid strings, no data.
        if unsafe { libc::mount(src.as_ptr(), dst.as_ptr(), kind.as_ptr(), flags, std::ptr::null()) } != 0 {
            return Err(Error::last_os_error());
        }
        Ok(Self(at))
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        if let Ok(p) = CString::new(self.0.to_string_lossy().as_bytes()) {
            // SAFETY: a valid string.
            unsafe { libc::umount2(p.as_ptr(), libc::MNT_DETACH) };
        }
    }
}

/// The application `name`: from `dir` if given, from the firmware in the system, or from the
/// firmware partition.
pub fn find(dir: Option<&Path>, name: &str) -> Result<Vec<u8>> {
    if let Some(d) = dir {
        return join(d, name);
    }
    let system = Path::new("/lib/firmware/qcom/tee");
    if system.join(format!("{name}.mdt")).is_file() {
        return join(system, name);
    }
    join(&Mounted::new()?.0.join("image"), name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(dir: &Path, segments: &[(usize, &[u8])]) {
        let mut h = vec![0u8; 64 + 56 * segments.len()];
        h[..6].copy_from_slice(b"\x7fELF\x02\x01");
        h[32] = 64;
        h[54] = 56;
        h[56] = segments.len() as u8;
        for (n, (at, data)) in segments.iter().enumerate() {
            let p = 64 + 56 * n;
            h[p + 8..p + 16].copy_from_slice(&(*at as u64).to_le_bytes());
            h[p + 32..p + 40].copy_from_slice(&(data.len() as u64).to_le_bytes());
            if !data.is_empty() {
                std::fs::write(dir.join(format!("ta.b{n:02}")), data).unwrap();
            }
        }
        std::fs::write(dir.join("ta.mdt"), h).unwrap();
    }

    #[test]
    fn joins_the_parts() {
        let d = tempfile::tempdir().unwrap();
        parts(d.path(), &[(0, b"head"), (8, b"text"), (0, b"")]);
        assert_eq!(join(d.path(), "ta").unwrap(), b"head\0\0\0\0text");
    }

    #[test]
    fn refuses_broken_ones() {
        let d = tempfile::tempdir().unwrap();
        parts(d.path(), &[(0, b"head"), (usize::MAX - 1, b"text")]);
        assert!(join(d.path(), "ta").is_err());
        parts(d.path(), &[(0, b"head")]);
        std::fs::write(d.path().join("ta.b00"), b"h").unwrap();
        assert!(join(d.path(), "ta").is_err());
        std::fs::write(d.path().join("ta.mdt"), b"no").unwrap();
        assert!(join(d.path(), "ta").is_err());
        assert!(join(d.path(), "other").is_err());
    }

    /// `FP_IMAGE=DIR/NAME cargo test -p favor-fingerprint -- --ignored real_image`
    #[test]
    #[ignore = "needs the firmware of a device"]
    fn real_image() {
        let p = PathBuf::from(std::env::var("FP_IMAGE").unwrap());
        let image = join(p.parent().unwrap(), p.file_name().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(&image[..4], b"\x7fELF");
        eprintln!("{} bytes", image.len());
        if let Ok(whole) = std::env::var("FP_WHOLE") {
            assert!(std::fs::read(whole).unwrap() == image);
        }
    }
}
