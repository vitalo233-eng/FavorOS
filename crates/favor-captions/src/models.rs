//! The speech models: which there are, where they lie, and fetching one.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// OpenAI's Whisper in the form of whisper.cpp, MIT licence. Fixed to one revision: what is
/// fetched is what was checked.
const SOURCE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";
pub const LICENCE: &str = "OpenAI Whisper, MIT";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    pub file: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    /// Can put speech into English.
    pub translates: bool,
}

/// From quick to exact.
pub const MODELS: [Model; 3] = [
    Model { file: "ggml-base-q5_1.bin", size: 59_707_625, sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898", translates: true },
    Model { file: "ggml-small-q5_1.bin", size: 190_085_487, sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb", translates: true },
    Model { file: "ggml-large-v3-turbo-q5_0.bin", size: 574_041_195, sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2", translates: false },
];

pub fn folder(home: &Path) -> PathBuf {
    home.join(".local/share/favor-captions")
}

/// Fetched whole: the name appears only after the check.
pub fn present(home: &Path, m: &Model) -> bool {
    fs::metadata(folder(home).join(m.file)).is_ok_and(|f| f.is_file() && f.len() == m.size)
}

/// The model to use: the chosen file if it is there, else the most exact one fetched.
pub fn current(home: &Path, chosen: &str) -> Option<PathBuf> {
    let own = Path::new(chosen);
    if !chosen.is_empty() && own.is_file() {
        return Some(own.to_path_buf());
    }
    MODELS.iter().rev().find(|m| present(home, m)).map(|m| folder(home).join(m.file))
}

pub fn known(path: &Path) -> Option<usize> {
    MODELS.iter().position(|m| path.file_name().is_some_and(|n| n == m.file))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    Stopped,
    NoSpace,
    /// No network, or the server does not give it.
    NotFetched,
    /// Something else came than was asked for.
    Wrong,
    Disk(String),
}

impl From<io::Error> for Problem {
    fn from(e: io::Error) -> Self {
        if e.raw_os_error() == Some(libc::ENOSPC) {
            Problem::NoSpace
        } else {
            Problem::Disk(e.to_string())
        }
    }
}

fn free(dir: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(dir.as_os_str())).ok()?;
    // SAFETY: a valid path and a zeroed structure of the right type.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then_some(s.f_bavail as u64 * s.f_frsize as u64)
    }
}

/// Fetches, checks and only then gives the file its name. `seen` gets the bytes so far.
pub fn fetch(home: &Path, m: &Model, stop: &AtomicBool, seen: impl FnMut(u64)) -> Result<(), Problem> {
    fetch_from(&format!("{SOURCE}/{}", m.file), "=https", home, m, stop, seen)
}

fn fetch_from(url: &str, protocols: &str, home: &Path, m: &Model, stop: &AtomicBool, mut seen: impl FnMut(u64)) -> Result<(), Problem> {
    let dir = folder(home);
    fs::create_dir_all(&dir)?;
    if free(&dir).is_some_and(|f| f < m.size + (256 << 20)) {
        return Err(Problem::NoSpace);
    }
    let part = dir.join(format!("{}.part", m.file));
    let _ = fs::remove_file(&part);
    let result = (|| {
        let mut child = Command::new("curl")
            .args(["--fail", "--silent", "--location", "--proto", protocols, "--proto-redir", protocols])
            .args(["--connect-timeout", "20", "--speed-limit", "1000", "--speed-time", "60", "--max-filesize", &m.size.to_string(), "--output"])
            .arg(&part)
            .arg("--")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Problem::NotFetched)?;
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break s;
            }
            if stop.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Problem::Stopped);
            }
            seen(fs::metadata(&part).map_or(0, |f| f.len()));
            std::thread::sleep(Duration::from_millis(150));
        };
        match status.code() {
            Some(0) => {}
            // CURLE_WRITE_ERROR
            Some(23) => return Err(Problem::NoSpace),
            _ => return Err(Problem::NotFetched),
        }
        if fs::metadata(&part)?.len() != m.size || sum(&part)? != m.sha256 {
            return Err(Problem::Wrong);
        }
        File::open(&part)?.sync_all()?;
        fs::rename(&part, dir.join(m.file))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

fn sum(p: &Path) -> io::Result<String> {
    let (mut f, mut h, mut buf) = (File::open(p)?, Sha256::new(), vec![0u8; 1 << 20]);
    loop {
        match f.read(&mut buf)? {
            0 => break,
            n => h.update(&buf[..n]),
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn remove(home: &Path, m: &Model) -> io::Result<()> {
    fs::remove_file(folder(home).join(m.file))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    fn small(sha256: &'static str, size: u64) -> Model {
        Model { file: "m.bin", size, sha256, translates: true }
    }

    #[test]
    fn only_the_right_file_gets_its_name() {
        let (home, web) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(web.path().join("m"), "hello").unwrap();
        let url = format!("file://{}/m", web.path().display());
        let go = |url: &str, m: &Model, stop: bool| fetch_from(url, "=file", home.path(), m, &AtomicBool::new(stop), |_| {});
        let empty = || fs::read_dir(folder(home.path())).unwrap().count() == 0;
        assert_eq!(go(&url, &small("00", 5), false), Err(Problem::Wrong));
        assert!(empty());
        assert!(go(&url, &small(HELLO, 4), false).is_err() && empty());
        assert_eq!(go(&format!("{url}x"), &small(HELLO, 5), false), Err(Problem::NotFetched));
        assert!(empty());
        assert_eq!(go(&url, &small(HELLO, 5), false), Ok(()));
        assert!(present(home.path(), &small(HELLO, 5)));
        assert_eq!(go(&url, &small(HELLO, u64::MAX / 2), false), Err(Problem::NoSpace));
    }

    #[test]
    fn the_chosen_model_or_the_best_one() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(current(home.path(), "/nonexistent"), None);
        let dir = folder(home.path());
        fs::create_dir_all(&dir).unwrap();
        // Cut short: not a model.
        fs::write(dir.join(MODELS[0].file), "x").unwrap();
        assert_eq!(current(home.path(), ""), None);
        for m in &MODELS[..2] {
            File::create(dir.join(m.file)).unwrap().set_len(m.size).unwrap();
        }
        assert_eq!(current(home.path(), "").and_then(|p| known(&p)), Some(1));
        let first = dir.join(MODELS[0].file);
        assert_eq!(current(home.path(), first.to_str().unwrap()), Some(first));
    }
}
