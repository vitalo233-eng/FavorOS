//! Programs of a box on the system itself (trial: `favor-box native <box> [--as-user] -- cmd`).
//!
//! The program keeps the real root: `/etc`, `/run`, `/var`, devices, drives, users and services
//! are FavorOS's own. Only `/usr` (with `/bin`, `/lib`…), `/opt` and what `/etc` lacks get the
//! distribution's files, by overlays in a mount namespace of the program's own. No chroot: the
//! kernel refuses user namespaces inside one, and Chromium, Steam and Flatpak need them.
//!
//! A distribution built with the very C library FavorOS has (Ubuntu) only fills in what the
//! system lacks; any other one (Arch, Fedora) puts its own files first.
//!
//! Services of a box (started as root) write their settings to `/etc` as usual. The files land in
//! a folder of the box, seen by every program of that box and by nothing else in the system.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_arch = "aarch64")]
const HOST_LIBC: &str = "usr/lib/aarch64-linux-gnu/libc.so.6";
#[cfg(target_arch = "x86_64")]
const HOST_LIBC: &str = "usr/lib/x86_64-linux-gnu/libc.so.6";

#[derive(Debug, PartialEq, Eq)]
pub enum Mount {
    /// Layers, top first. With `write` (a folder and its work folder) what is written goes there.
    Overlay { layers: Vec<PathBuf>, at: PathBuf, write: Option<(PathBuf, PathBuf)> },
    Bind { src: PathBuf, at: PathBuf },
}

/// Whether the box's C library is the system's, byte for byte: then their libraries fit together.
fn same_base(host: &Path, root: &Path) -> bool {
    match (fs::read(host.join(HOST_LIBC)), fs::read(root.join(HOST_LIBC))) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// A folder of the box, its `bin -> usr/bin` links resolved inside the box.
fn box_dir(root: &Path, rel: &str) -> Option<PathBuf> {
    let p = root.join(rel);
    let p = match fs::read_link(&p) {
        Ok(t) => root.join(t.strip_prefix("/").unwrap_or(&t)),
        Err(_) => p,
    };
    p.is_dir().then_some(p)
}

/// What to mount, in order.
pub fn plan(host: &Path, root: &Path, driver: &[(PathBuf, PathBuf)]) -> Vec<Mount> {
    let system_first = same_base(host, root);
    let mut v = vec![];
    for dir in ["usr", "bin", "sbin", "lib", "lib64", "opt", "etc"] {
        let at = host.join(dir);
        let Some(theirs) = box_dir(root, dir) else { continue };
        if !fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let layers = if system_first || matches!(dir, "etc" | "opt") {
            vec![at.clone(), theirs]
        } else {
            vec![theirs, at.clone()]
        };
        v.push(Mount::Overlay { layers, at, write: None });
    }
    if !system_first {
        for (src, rel) in management(host, root) {
            v.push(Mount::Bind { src, at: host.join(rel) });
        }
        // Its loader must find its own libraries, not the system's list of them; its ALSA has
        // plugins of its own too, not the one the system's settings name.
        for rel in ["etc/ld.so.cache", "etc/asound.conf"] {
            let theirs = root.join(rel);
            if theirs.is_file() && host.join(rel).is_file() {
                v.push(Mount::Bind { src: theirs, at: host.join(rel) });
            }
        }
        for (src, dst) in driver {
            if let Ok(rel) = dst.strip_prefix(root) {
                v.push(Mount::Bind { src: src.clone(), at: host.join(rel) });
            }
        }
    }
    v
}

/// FavorOS's `systemctl` and the like in place of the distribution's, which know only a running
/// systemd: (program of the system, path in the box). Ours goes by the name it is called with.
pub fn management(host: &Path, root: &Path) -> Vec<(PathBuf, PathBuf)> {
    // pkexec: the distribution's is set-uid, which means nothing here; ours opens the installer
    // for a downloaded package (program updates) and asks for the password otherwise.
    [
        ("usr/bin/favor-svc", "usr/bin/systemctl"),
        ("usr/bin/favor-svc", "usr/bin/journalctl"),
        ("usr/bin/favor-svc", "usr/sbin/service"),
        ("usr/bin/favor-pkg", "usr/bin/pkexec"),
    ]
    .into_iter()
    .filter(|(ours, theirs)| host.join(ours).is_file() && fs::symlink_metadata(root.join(theirs)).is_ok_and(|m| m.is_file()))
    .map(|(ours, theirs)| (host.join(ours), PathBuf::from(theirs)))
    .collect()
}

/// `/etc` of the box's programs: what its services wrote on top; they may write (`root`), the
/// person's programs only read. `own` is a folder of the box outside its file tree.
pub fn own_settings(mounts: &mut [Mount], host: &Path, own: &Path, root: bool) -> io::Result<()> {
    let files = own.join("files");
    let Some(Mount::Overlay { layers, write, .. }) =
        mounts.iter_mut().find(|m| matches!(m, Mount::Overlay { at, .. } if *at == host.join("etc")))
    else {
        return Ok(());
    };
    if !root {
        if files.is_dir() {
            layers.insert(0, files);
        }
        return Ok(());
    }
    fs::create_dir_all(&files)?;
    // One work folder per running service; those of finished ones go.
    for e in fs::read_dir(own)?.flatten() {
        let name = e.file_name();
        let pid = name.to_str().and_then(|n| n.strip_prefix("work-"));
        if pid.is_some_and(|p| !Path::new("/proc").join(p).exists()) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
    // exec keeps the process id.
    let work = own.join(format!("work-{}", std::process::id()));
    fs::create_dir_all(&work)?;
    *write = Some((files, work));
    Ok(())
}

fn cstr(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// Runs the mounts in a new mount namespace between fork and exec. Needs root.
pub fn apply(c: &mut Command, mounts: &[Mount]) -> io::Result<()> {
    let mut calls: Vec<(CString, CString, Option<(CString, libc::c_ulong)>)> = vec![];
    for m in mounts {
        calls.push(match m {
            Mount::Overlay { layers, at, write } => {
                let l: Vec<String> = layers.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                let mut data = format!("lowerdir={}", l.join(":"));
                if let Some((up, work)) = write {
                    data.push_str(&format!(",upperdir={},workdir={}", up.display(), work.display()));
                }
                let flags = if write.is_some() { 0 } else { libc::MS_RDONLY };
                (CString::new("favor-view")?, cstr(at)?, Some((CString::new(data)?, flags)))
            }
            Mount::Bind { src, at } => (cstr(src)?, cstr(at)?, None),
        });
    }
    // SAFETY: only syscalls between fork and exec; all strings prepared above.
    unsafe {
        c.pre_exec(move || {
            if libc::unshare(libc::CLONE_NEWNS) != 0 {
                return Err(io::Error::last_os_error());
            }
            // Drives plugged in later still appear; nothing mounted here reaches the system.
            let null = std::ptr::null();
            libc::mount(null, c"/".as_ptr(), null, libc::MS_REC | libc::MS_SLAVE, std::ptr::null());
            for (src, at, data) in &calls {
                let r = match data {
                    Some((d, flags)) => libc::mount(src.as_ptr(), at.as_ptr(), c"overlay".as_ptr(), *flags, d.as_ptr().cast()),
                    None => libc::mount(src.as_ptr(), at.as_ptr(), null, libc::MS_BIND, std::ptr::null()),
                };
                if r != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str, libc: &str, usrmerge: bool) -> PathBuf {
        let t = std::env::temp_dir().join(format!("favor-native-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        for d in ["usr/bin", "usr/lib/x86_64-linux-gnu", "etc", "opt"] {
            fs::create_dir_all(t.join(d)).unwrap();
        }
        fs::write(t.join(HOST_LIBC), libc).unwrap();
        fs::write(t.join("etc/ld.so.cache"), "").unwrap();
        fs::write(t.join("etc/asound.conf"), "").unwrap();
        if usrmerge {
            std::os::unix::fs::symlink("usr/bin", t.join("bin")).unwrap();
        } else {
            fs::create_dir_all(t.join("bin")).unwrap();
        }
        t
    }

    #[test]
    fn same_c_library_fills_in_another_goes_first() {
        let host = tree("host", "A", false);
        let same = tree("same", "A", true);
        let other = tree("other", "B", true);
        let usr = |p: &[Mount], d: &str| match p.iter().find(|m| matches!(m, Mount::Overlay { at, .. } if *at == host.join(d))) {
            Some(Mount::Overlay { layers, .. }) => layers.clone(),
            _ => vec![],
        };
        let p = plan(&host, &same, &[]);
        assert_eq!(usr(&p, "usr"), [host.join("usr"), same.join("usr")]);
        assert_eq!(usr(&p, "bin"), [host.join("bin"), same.join("usr/bin")]);
        assert!(!p.iter().any(|m| matches!(m, Mount::Bind { .. })));
        let drv = [(host.join("usr/lib/x86_64-linux-gnu/libcuda.so.1"), other.join("usr/lib/libcuda.so.1"))];
        let p = plan(&host, &other, &drv);
        assert_eq!(usr(&p, "usr"), [other.join("usr"), host.join("usr")]);
        assert_eq!(usr(&p, "etc"), [host.join("etc"), other.join("etc")]);
        assert!(p.contains(&Mount::Bind { src: other.join("etc/asound.conf"), at: host.join("etc/asound.conf") }));
        assert_eq!(p.last(), Some(&Mount::Bind { src: drv[0].0.clone(), at: host.join("usr/lib/libcuda.so.1") }));
        // A service writes into the box's own folder; programs of the person see it, read only.
        let own = other.join("own");
        fs::create_dir_all(own.join("work-999999999")).unwrap();
        let etc = |m: &[Mount]| match m.iter().find(|m| matches!(m, Mount::Overlay { at, .. } if *at == host.join("etc"))) {
            Some(Mount::Overlay { layers, write, .. }) => (layers[0].clone(), write.clone()),
            _ => panic!("no etc"),
        };
        let mut p = plan(&host, &other, &[]);
        own_settings(&mut p, &host, &own, false).unwrap();
        assert_eq!(etc(&p), (host.join("etc"), None));
        own_settings(&mut p, &host, &own, true).unwrap();
        assert_eq!(etc(&p).1.unwrap().0, own.join("files"));
        assert!(!own.join("work-999999999").exists());
        let mut p = plan(&host, &other, &[]);
        own_settings(&mut p, &host, &own, false).unwrap();
        assert_eq!(etc(&p), (own.join("files"), None));
        for t in [host, same, other] {
            let _ = fs::remove_dir_all(t);
        }
    }

    #[test]
    fn systemctl_is_the_systems_own() {
        let host = std::env::temp_dir().join(format!("favor-native-mgmt-{}", std::process::id()));
        let root = host.join("box");
        for d in ["usr/bin", "box/usr/bin"] {
            fs::create_dir_all(host.join(d)).unwrap();
        }
        fs::write(root.join("usr/bin/systemctl"), "theirs").unwrap();
        assert!(management(&host, &root).is_empty());
        fs::write(host.join("usr/bin/favor-svc"), "ours").unwrap();
        // Only over what the distribution has: there is nothing to mount on otherwise.
        assert_eq!(management(&host, &root), vec![(host.join("usr/bin/favor-svc"), PathBuf::from("usr/bin/systemctl"))]);
        fs::write(root.join("usr/bin/pkexec"), "theirs").unwrap();
        fs::write(host.join("usr/bin/favor-pkg"), "ours").unwrap();
        assert_eq!(management(&host, &root).last(), Some(&(host.join("usr/bin/favor-pkg"), PathBuf::from("usr/bin/pkexec"))));
        let _ = fs::remove_dir_all(&host);
    }
}
