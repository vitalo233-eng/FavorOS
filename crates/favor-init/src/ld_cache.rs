//! The cache of the dynamic linker with the libraries of `extra-libs`. The one in the image does not
//! know them, and what is written over the image is gone with the next start. Reading a thousand
//! and a half libraries from a cold disk held up a start by eleven seconds, so the result is kept
//! on the disk and used while neither the image nor the folder is another one.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CACHE: &str = "/etc/ld.so.cache";

/// What the kept cache depends on: the cache of the image and the folder with the libraries.
fn key(image: &[u8], libs: &Path) -> io::Result<String> {
    let mut sum = 0xcbf2_9ce4_8422_2325u64;
    for b in image {
        sum = (sum ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
    }
    let m = fs::metadata(libs)?;
    Ok(format!("{sum:016x} {} {}.{:09} {}.{:09}\n", image.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()))
}

struct Kept {
    cache: PathBuf,
    key: PathBuf,
}

impl Kept {
    fn at(dir: &Path) -> Self {
        Self { cache: dir.join("ld.so.cache"), key: dir.join("ld.so.cache.key") }
    }

    fn take(&self, key: &str) -> Option<Vec<u8>> {
        (fs::read_to_string(&self.key).ok()? == key).then(|| fs::read(&self.cache).ok()).flatten().filter(|c| c.starts_with(b"glibc-ld.so.cache"))
    }

    /// The key goes last: without it the cache is not used.
    fn put(&self, key: &str, cache: &[u8]) -> io::Result<()> {
        let _ = fs::remove_file(&self.key);
        replace(&self.cache, cache)?;
        replace(&self.key, key.as_bytes())
    }
}

/// Whole or not at all: programs start meanwhile.
fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let new = path.with_extension("new");
    let mut f = fs::File::create(&new)?;
    io::Write::write_all(&mut f, data)?;
    f.sync_all()?;
    fs::rename(&new, path)
}

/// Brings the libraries of `extra-libs` to the linker: from the kept cache at once, otherwise aside,
/// while the start goes on.
pub fn refresh(favor_root: &Path) {
    let libs = favor_root.join("extra-libs");
    let any = fs::read_dir(&libs).is_ok_and(|mut d| d.next().is_some());
    if !any || !Path::new("/sbin/ldconfig").is_file() {
        return;
    }
    let kept = Kept::at(&favor_root.join("system"));
    let now = fs::read(CACHE).unwrap_or_default();
    let known = key(&now, &libs);
    if let Some(cache) = known.as_ref().ok().and_then(|k| kept.take(k)) {
        if replace(Path::new(CACHE), &cache).is_ok() {
            return;
        }
    }
    std::thread::spawn(move || {
        let done = Command::new("/sbin/ldconfig").arg("-X").stdout(Stdio::null()).stderr(Stdio::null()).status();
        // Libraries that came meanwhile: the key of before does not fit them, and the next start
        // reads them again.
        if let (true, Ok(k), Ok(cache)) = (done.is_ok_and(|s| s.success()), known, fs::read(CACHE)) {
            if let Err(e) = kept.put(&k, &cache) {
                eprintln!("[favor-init] ld.so.cache: {e}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_cache_is_for_the_same_image_and_libraries() {
        let dir = std::env::temp_dir().join(format!("favor-ld-cache-{}", std::process::id()));
        let libs = dir.join("extra-libs");
        fs::create_dir_all(&libs).unwrap();
        let kept = Kept::at(&dir);
        let k = key(b"image", &libs).unwrap();
        assert!(kept.take(&k).is_none());
        kept.put(&k, b"glibc-ld.so.cache1.1 all").unwrap();
        assert_eq!(kept.take(&key(b"image", &libs).unwrap()).unwrap(), b"glibc-ld.so.cache1.1 all");
        assert!(kept.take(&key(b"new image", &libs).unwrap()).is_none());
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(libs.join("libnew.so.1"), "").unwrap();
        assert!(kept.take(&key(b"image", &libs).unwrap()).is_none());
        // Written half: not a cache.
        kept.put(&k, b"").unwrap();
        assert!(kept.take(&k).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
