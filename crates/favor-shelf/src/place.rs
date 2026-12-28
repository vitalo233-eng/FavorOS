//! Where new files go, and how they appear there without overwriting anything.

use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// One of the person's folders (`XDG_DOWNLOAD_DIR`), or the home folder when there is none.
pub fn own_dir(home: &Path, key: &str, usual: &str) -> PathBuf {
    let dirs = std::fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
    let named = dirs.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim().trim_matches('"'));
    let named = named.and_then(|v| match v.strip_prefix("$HOME/") {
        Some(rest) => Some(home.join(rest)),
        None => v.starts_with('/').then(|| PathBuf::from(v)),
    });
    named.into_iter().chain([home.join(usual)]).find(|d| d.is_dir()).unwrap_or_else(|| home.to_path_buf())
}

/// Gives `tmp` the name `to` only when nothing has it yet.
pub fn rename_new(tmp: &Path, to: &Path) -> io::Result<()> {
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let (a, b) = (c(tmp)?, c(to)?);
    // SAFETY: both are valid C strings.
    let r = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) };
    if r == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) {
        return Err(e);
    }
    // Some network and memory-card file systems cannot do it in one step.
    std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    std::fs::rename(tmp, to).inspect_err(|_| drop(std::fs::remove_file(to)))
}

