//! Rights of the desktop user inside the root service.
//!
//! Everything a user names (packages, documents, folders, sockets) is opened with that user's own
//! rights, and every desktop program is started as that user. The service itself never follows a
//! path a user or Android could have replaced with a link.

use std::ffi::{CStr, CString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use crate::config::UserPaths;

fn is_root() -> bool {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Primary and supplementary groups of the user.
pub fn user_groups(user: &str, gid: u32) -> Vec<libc::gid_t> {
    let Ok(name) = CString::new(user) else { return vec![gid] };
    let mut n: libc::c_int = 256;
    let mut groups = vec![0 as libc::gid_t; n as usize];
    // SAFETY: the buffer holds `n` entries; the call writes at most that many.
    let rc = unsafe { libc::getgrouplist(name.as_ptr(), gid, groups.as_mut_ptr(), &mut n) };
    if rc < 0 {
        return vec![gid];
    }
    groups.truncate(n.max(0) as usize);
    groups
}

/// Administrators may change what all users share: the image and the ARM translation.
pub fn is_admin(user: &str, uid: u32, gid: u32) -> bool {
    uid == 0
        || user_groups(user, gid).into_iter().any(|g| {
            let mut buf = vec![0 as libc::c_char; 16 * 1024];
            // SAFETY: plain C structures filled by getgrgid_r, which reports success through `out`.
            unsafe {
                let mut grp: libc::group = std::mem::zeroed();
                let mut out: *mut libc::group = std::ptr::null_mut();
                libc::getgrgid_r(g, &mut grp, buf.as_mut_ptr(), buf.len(), &mut out) == 0
                    && !out.is_null()
                    && matches!(CStr::from_ptr(grp.gr_name).to_bytes(), b"wheel" | b"sudo")
            }
        })
}

/// While it lives, this thread touches files with the user's rights (the kernel also takes away
/// the capabilities that bypass file permissions). Only this thread is affected.
struct FileRights(Vec<libc::gid_t>);

impl FileRights {
    fn take(paths: &UserPaths) -> Self {
        let groups = user_groups(&paths.user, paths.gid);
        // SAFETY: raw system calls, because the libc wrappers would change every thread.
        unsafe {
            let n = libc::getgroups(0, std::ptr::null_mut()).max(0);
            let mut saved = vec![0 as libc::gid_t; n as usize];
            libc::getgroups(n, saved.as_mut_ptr());
            let rc = libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr());
            libc::syscall(libc::SYS_setfsgid, paths.gid);
            libc::syscall(libc::SYS_setfsuid, paths.uid);
            let uid = libc::syscall(libc::SYS_setfsuid, -1i64);
            let gid = libc::syscall(libc::SYS_setfsgid, -1i64);
            if rc != 0 || uid != i64::from(paths.uid) || gid != i64::from(paths.gid) {
                eprintln!("favor-droid: cannot take the rights of {}", paths.user);
                std::process::abort();
            }
            Self(saved)
        }
    }
}

impl Drop for FileRights {
    fn drop(&mut self) {
        // SAFETY: as in `take`; the thread returns to what it had.
        unsafe {
            libc::syscall(libc::SYS_setfsuid, 0);
            libc::syscall(libc::SYS_setfsgid, 0);
            libc::syscall(libc::SYS_setgroups, self.0.len(), self.0.as_ptr());
        }
    }
}

/// Runs `f` with the file rights of the user; without root it simply runs it.
pub fn as_user<T>(paths: &UserPaths, f: impl FnOnce() -> T) -> T {
    let _rights = is_root().then(|| FileRights::take(paths));
    f()
}

/// A desktop program started as the user, in the user's session.
pub fn user_command(paths: &UserPaths, program: &str) -> Command {
    let mut cmd = Command::new(program);
    let run = format!("/run/user/{}", paths.uid);
    cmd.env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", &paths.home)
        .env("USER", &paths.user)
        .env("LOGNAME", &paths.user)
        .env("LANG", "C.UTF-8")
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={run}/bus"))
        .env("XDG_RUNTIME_DIR", run)
        .env("WAYLAND_DISPLAY", "wayland-0")
        // Sound belongs to the system session.
        .env("PIPEWIRE_REMOTE", "/run/user/0/pipewire-0")
        .env("PULSE_SERVER", "unix:/run/user/0/pulse/native")
        .current_dir("/");
    if is_root() {
        let groups = user_groups(&paths.user, paths.gid);
        let (uid, gid) = (paths.uid, paths.gid);
        // SAFETY: only async-signal-safe system calls between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setgroups(groups.len() as _, groups.as_ptr()) != 0
                    || libc::setgid(gid) != 0
                    || libc::setuid(uid) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    cmd
}

/// For a helper that runs as long as this service: it ends when the service is killed.
/// The thread that starts it must stay until it ends.
pub fn ends_with_us(cmd: &mut Command) -> &mut Command {
    // SAFETY: only an async-signal-safe system call between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    }
}

/// A regular file the user may read. Pipes and devices are refused: they could hang the service.
pub fn open_user_file(paths: &UserPaths, path: &Path) -> Result<File, String> {
    let f = as_user(paths, || {
        OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)
    })
    .map_err(|e| format!("open {}: {e}", path.display()))?;
    match f.metadata() {
        Ok(m) if m.is_file() => Ok(f),
        _ => Err(format!("not a regular file: {}", path.display())),
    }
}

/// A folder that belongs to the user, held open so that it cannot be swapped before it is mounted.
pub fn open_user_dir(paths: &UserPaths, path: &Path) -> Result<File, String> {
    let f = as_user(paths, || {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
            .open(path)
    })
    .map_err(|e| format!("open {}: {e}", path.display()))?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if meta.uid() != paths.uid {
        return Err(format!("{} does not belong to {}", path.display(), paths.user));
    }
    Ok(f)
}

/// A socket of the user's session, held open like [`open_user_dir`].
pub fn open_user_socket(paths: &UserPaths, path: &Path) -> Option<File> {
    use std::os::unix::fs::FileTypeExt;
    let f = as_user(paths, || {
        OpenOptions::new().read(true).custom_flags(libc::O_PATH).open(path)
    })
    .ok()?;
    f.metadata().ok()?.file_type().is_socket().then_some(f)
}

/// An Android package name: at least two parts of letters, digits and `_`, each starting with a
/// letter. Nothing else reaches a command line, a file name or a menu entry.
pub fn valid_package(name: &str) -> bool {
    name.len() <= 255
        && name.contains('.')
        && name.split('.').all(|p| {
            p.starts_with(|c: char| c.is_ascii_alphabetic())
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

pub fn check_package(name: &str) -> Result<(), String> {
    if valid_package(name) {
        Ok(())
    } else {
        Err(format!("not an Android package name: {}", name.escape_debug()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_cannot_carry_paths_or_options() {
        for ok in ["org.mozilla.firefox", "ua.pp.favoros.bridge", "com.A_b.c1"] {
            assert!(valid_package(ok), "{ok}");
        }
        for bad in ["", "a", "-n", "../../etc/x", "a.b/c", "a..b", "a.b;id", "a.b c", "a.b\nExec=x", ".a.b", "a.1b"] {
            assert!(!valid_package(bad), "{bad:?}");
        }
    }

    #[test]
    fn pipes_and_devices_are_not_packages() {
        let paths = UserPaths::for_user("u", 1000, 1000, "/nonexistent".into());
        assert!(open_user_file(&paths, Path::new("/dev/zero")).is_err());
        assert!(open_user_file(&paths, Path::new("/")).is_err());
    }
}
