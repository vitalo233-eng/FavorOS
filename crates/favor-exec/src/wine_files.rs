//! Wine's own files in `C:\Windows`. They are copied there once, and Wine never looks at them
//! again: one that was not written to the disk in full before the power went (all zeros, or empty)
//! stays so, and with a broken `explorer.exe` no Windows program can open a window.

use std::fs::{self, File, FileTimes};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{fchown, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Where the image keeps Wine's own programs and libraries.
pub const WINE_LIB: &str = "/opt/wine-stable/lib/wine";

/// Starts like every Windows program and library does. `None`: could not be read.
fn is_program(path: &Path) -> Option<bool> {
    let mut head = Vec::with_capacity(2);
    File::open(path).and_then(|f| f.take(2).read_to_end(&mut head)).ok()?;
    Some(head == b"MZ")
}

/// Puts Wine's files back where the ones in `windows` are damaged. Whole files are left alone, also
/// when somebody replaced Wine's with Microsoft's. Returns what was put back.
pub fn restore_damaged(wine_lib: &Path, windows: &Path) -> Vec<PathBuf> {
    let host = wine_lib.join(format!("{}-windows", std::env::consts::ARCH));
    let mut fixed = Vec::new();
    for (from, places) in [(host, &["system32", "system32/drivers", "."][..]), (wine_lib.join("i386-windows"), &["syswow64"][..])] {
        for good in fs::read_dir(&from).into_iter().flatten().flatten() {
            for place in places {
                let file = windows.join(place).join(good.file_name());
                if !fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) || is_program(&file) != Some(false) || is_program(&good.path()) != Some(true) {
                    continue;
                }
                match replace(&good.path(), &file) {
                    Ok(()) => fixed.push(file),
                    Err(e) => eprintln!("favor-win: {}: {e}", file.display()),
                }
            }
        }
    }
    fixed
}

fn replace(good: &Path, file: &Path) -> io::Result<()> {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".favor-new");
    let new = file.with_file_name(name);
    let copied = (|| {
        // Made anew: the folder is the user's, and a link left under this name would lead root away.
        let _ = fs::remove_file(&new);
        let mut f = File::options().write(true).create_new(true).open(&new)?;
        io::copy(&mut File::open(good)?, &mut f)?;
        let old = fs::symlink_metadata(file)?;
        // The owner of the prefix has to be able to update it later.
        let _ = fchown(&f, Some(old.uid()), Some(old.gid()));
        f.set_permissions(old.permissions())?;
        // Old, so that a newer DXVK or vkd3d library takes its place as usual.
        f.set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))?;
        f.sync_all()?;
        fs::rename(&new, file)
    })();
    if copied.is_err() {
        let _ = fs::remove_file(&new);
    }
    copied
}

/// Writes everything on the file system of `dir` to the disk now, so that a sudden power-off does
/// not leave a new Windows folder half empty.
pub fn flush(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        // SAFETY: a valid descriptor that lives through the call.
        unsafe { libc::syncfs(d.as_raw_fd()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_damaged_files_are_put_back() {
        let t = tempfile::tempdir().unwrap();
        let (lib, win) = (t.path().join("wine"), t.path().join("windows"));
        let host = lib.join(format!("{}-windows", std::env::consts::ARCH));
        let put = |p: PathBuf, b: &[u8]| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b).unwrap();
        };
        for n in ["explorer.exe", "user32.dll", "msvcp140.dll", "absent.dll", "gdi32.dll", "ndis.sys"] {
            put(host.join(n), b"MZ wine");
        }
        put(host.join("stdole2.tlb"), b"type library");
        put(lib.join("i386-windows/user32.dll"), b"MZ wine 32");

        put(win.join("system32/explorer.exe"), &[0; 4096]);
        put(win.join("explorer.exe"), b"MZ wine");
        put(win.join("system32/gdi32.dll"), b"");
        put(win.join("system32/msvcp140.dll"), b"MZ from Microsoft");
        put(win.join("system32/stdole2.tlb"), b"another type library");
        put(win.join("system32/drivers/ndis.sys"), &[0; 10]);
        put(win.join("syswow64/user32.dll"), &[0; 10]);
        std::os::unix::fs::symlink("/nowhere", win.join("system32/user32.dll")).unwrap();
        put(t.path().join("other"), b"not of Wine");
        std::os::unix::fs::symlink(t.path().join("other"), win.join("system32/explorer.exe.favor-new")).unwrap();

        let mut got = restore_damaged(&lib, &win);
        got.sort();
        let mut want: Vec<PathBuf> = ["system32/explorer.exe", "system32/gdi32.dll", "system32/drivers/ndis.sys", "syswow64/user32.dll"].map(|p| win.join(p)).into();
        want.sort();
        assert_eq!(got, want);
        let read = |p: &str| fs::read(win.join(p)).unwrap();
        assert_eq!(read("system32/explorer.exe"), b"MZ wine");
        assert_eq!(fs::read(t.path().join("other")).unwrap(), b"not of Wine");
        assert_eq!(read("syswow64/user32.dll"), b"MZ wine 32");
        assert_eq!(read("system32/msvcp140.dll"), b"MZ from Microsoft");
        assert_eq!(read("system32/stdole2.tlb"), b"another type library");
        assert!(!win.join("system32/absent.dll").exists());
        assert_eq!(fs::read_dir(win.join("system32")).unwrap().count(), 6, "no leftovers");
        assert!(restore_damaged(&lib, &win).is_empty());
    }
}
