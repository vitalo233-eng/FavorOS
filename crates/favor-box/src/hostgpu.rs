//! The host's NVIDIA driver inside a box, as `distrobox --nvidia` and nvidia-container-toolkit do.
//!
//! The driver's user-space half must be the exact version of the kernel module, so a box cannot
//! install its own: the host's libraries are bound into the box's library folder at their own
//! names, its soname links and loader files (GLVND, Vulkan, EGL platforms) are placed next to
//! them. Without them a box program shown by an Xwayland or EGL display on an NVIDIA card finds
//! no vendor library (Steam: `glXChooseVisual failed`, then exits).
//!
//! What was placed is listed in the box (`MANIFEST`), so a driver update or its removal takes
//! away exactly that and never a file of the box's own packages.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "var/lib/favor-box/host-driver.list";
const HOST_LIB: &str = favor_config::arch::LIB_DIR_REL;
/// The 32-bit part (Steam, 32-bit games), present in FavorOS for the boxes only.
const HOST_LIB32: &str = "usr/lib/i386-linux-gnu";
/// Loader files, copied (small, and their presence is what tells "the box has the driver").
const LOADER_FILES: &[&str] = &[
    "usr/share/glvnd/egl_vendor.d/10_nvidia.json",
    "usr/share/vulkan/icd.d/nvidia_icd.json",
    "usr/share/vulkan/implicit_layer.d/nvidia_layers.json",
];
const EGL_PLATFORMS: &str = "usr/share/egl/egl_external_platform.d";
/// Mesa's libgbm looks for backends in `<libdir>/gbm`, by the DRM driver's name.
const GBM_DIR: &str = "gbm";
const GBM_BACKEND: &str = "nvidia-drm_gbm.so";

fn is_driver_lib(name: &str) -> bool {
    name.starts_with("lib")
        && name.contains(".so")
        && (name.contains("nvidia")
            || name.starts_with("libcuda.")
            || name.starts_with("libnvcuvid.")
            || name.starts_with("libnvoptix."))
}

/// The box's main 64-bit library folder (a real folder, not a link to one).
fn box_lib_dir(root: &Path) -> Option<&'static str> {
    [HOST_LIB, "usr/lib64", "usr/lib"]
        .into_iter()
        .find(|r| fs::symlink_metadata(root.join(r)).is_ok_and(|m| m.is_dir()))
}

/// The box's 32-bit library folder, if it has 32-bit libraries at all.
fn box_lib32_dir(root: &Path, lib64: &str) -> Option<&'static str> {
    let real = |r: &str| fs::symlink_metadata(root.join(r)).is_ok_and(|m| m.is_dir());
    if real("usr/lib/i386-linux-gnu") {
        Some("usr/lib/i386-linux-gnu")
    } else if real("usr/lib32") {
        Some("usr/lib32")
    } else if lib64 == "usr/lib64" && real("usr/lib") && root.join("usr/lib/ld-linux.so.2").exists() {
        Some("usr/lib")
    } else {
        None
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone)]
enum Entry {
    /// Host file or folder (relative to the host root) bound at a path of the box.
    Bind { host: String, dst: String, dir: bool },
    Link { dst: String },
    Copy { dst: String },
}

impl Entry {
    fn line(&self) -> String {
        match self {
            Entry::Bind { host, dst, dir } => format!("{}\t{host}\t{dst}", if *dir { "d" } else { "b" }),
            Entry::Link { dst } => format!("l\t{dst}"),
            Entry::Copy { dst } => format!("c\t{dst}"),
        }
    }

    fn parse(line: &str) -> Option<Entry> {
        let mut f = line.split('\t');
        Some(match f.next()? {
            k @ ("b" | "d") => Entry::Bind { host: f.next()?.into(), dst: f.next()?.into(), dir: k == "d" },
            "l" => Entry::Link { dst: f.next()?.into() },
            "c" => Entry::Copy { dst: f.next()?.into() },
            _ => return None,
        })
    }

    fn dst(&self) -> &str {
        match self {
            Entry::Bind { dst, .. } | Entry::Link { dst } | Entry::Copy { dst } => dst,
        }
    }
}

fn read_manifest(root: &Path) -> BTreeSet<Entry> {
    fs::read_to_string(root.join(MANIFEST))
        .unwrap_or_default()
        .lines()
        .filter_map(Entry::parse)
        .collect()
}

/// A file of the box's own (from its packages), which is never replaced.
fn box_owns(path: &Path, ours: &BTreeSet<String>, rel: &str) -> bool {
    if ours.contains(rel) {
        return false;
    }
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Bring the box in line with the host's driver. Returns whether anything changed (the box's
/// library cache must then be rebuilt with the binds in place). Needs root.
pub fn sync(host: &Path, root: &Path) -> bool {
    let old = read_manifest(root);
    let ours: BTreeSet<String> = old.iter().map(|e| e.dst().to_string()).collect();
    let mut new = BTreeSet::new();
    let host_lib = host.join(HOST_LIB);
    let has_driver = host_lib.join("libGLX_nvidia.so.0").exists() || host_lib.join("libcuda.so.1").exists();
    let lib = box_lib_dir(root);
    if let (true, Some(lib)) = (has_driver, lib) {
        let pairs = [(HOST_LIB, Some(lib)), (HOST_LIB32, box_lib32_dir(root, lib))];
        for (host_rel, box_dir) in pairs {
            let Some(box_dir) = box_dir else { continue };
            let mut names: Vec<_> = fs::read_dir(host.join(host_rel))
                .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            names.sort();
            for name in names.iter().filter(|n| is_driver_lib(n)) {
                let src = host.join(host_rel).join(name);
                let rel = format!("{box_dir}/{name}");
                let dst = root.join(&rel);
                if box_owns(&dst, &ours, &rel) {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(&src) else { continue };
                if meta.file_type().is_symlink() {
                    let Ok(target) = fs::read_link(&src) else { continue };
                    if fs::read_link(&dst).ok() != Some(target.clone()) {
                        let _ = fs::remove_file(&dst);
                        if symlink(&target, &dst).is_err() {
                            continue;
                        }
                    }
                    new.insert(Entry::Link { dst: rel });
                } else if meta.is_file() {
                    if !fs::symlink_metadata(&dst).is_ok_and(|m| m.is_file()) {
                        let _ = fs::remove_file(&dst);
                        if fs::write(&dst, b"").is_err() {
                            continue;
                        }
                    }
                    new.insert(Entry::Bind { host: format!("{host_rel}/{name}"), dst: rel, dir: false });
                }
            }
            // The driver's GBM backend (a link to its allocator, bound above): without it EGL on
            // Wayland through egl-wayland2 cannot allocate window buffers (Qt: «Could not create
            // EGL surface», an empty window) and GBM programs find no NVIDIA backend.
            let gbm = format!("{GBM_DIR}/{GBM_BACKEND}");
            if let Ok(target) = fs::read_link(host.join(host_rel).join(&gbm)) {
                let rel = format!("{box_dir}/{gbm}");
                let dst = root.join(&rel);
                if !box_owns(&dst, &ours, &rel) && fs::create_dir_all(root.join(box_dir).join(GBM_DIR)).is_ok() {
                    if fs::read_link(&dst).ok() != Some(target.clone()) {
                        let _ = fs::remove_file(&dst);
                    }
                    if fs::read_link(&dst).ok() == Some(target.clone()) || symlink(&target, &dst).is_ok() {
                        new.insert(Entry::Link { dst: rel });
                    }
                }
            }
        }
        // Proton's DLSS files sit next to the libraries (`nvidia/wine`), profiles in /usr/share.
        for (h, d) in [(format!("{HOST_LIB}/nvidia"), format!("{lib}/nvidia")), ("usr/share/nvidia".into(), "usr/share/nvidia".into())] {
            if host.join(&h).is_dir() && fs::create_dir_all(root.join(&d)).is_ok() {
                new.insert(Entry::Bind { host: h, dst: d, dir: true });
            }
        }
        let mut loaders: Vec<String> = LOADER_FILES.iter().map(|s| s.to_string()).collect();
        if let Ok(rd) = fs::read_dir(host.join(EGL_PLATFORMS)) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.contains("nvidia") && n.ends_with(".json") {
                    loaders.push(format!("{EGL_PLATFORMS}/{n}"));
                }
            }
        }
        for rel in loaders {
            let Ok(body) = fs::read(host.join(&rel)) else { continue };
            let dst = root.join(&rel);
            if box_owns(&dst, &ours, &rel) && fs::read(&dst).ok().as_deref() != Some(body.as_slice()) {
                continue;
            }
            if fs::read(&dst).ok().as_deref() != Some(body.as_slice()) {
                if let Some(p) = dst.parent() {
                    let _ = fs::create_dir_all(p);
                }
                let _ = fs::remove_file(&dst);
                if fs::write(&dst, &body).is_err() {
                    continue;
                }
            }
            new.insert(Entry::Copy { dst: rel });
        }
    }
    // What the host no longer has goes, but only as we left it.
    let kept: BTreeSet<&str> = new.iter().map(|e| e.dst()).collect();
    for e in old.iter().filter(|e| !kept.contains(e.dst())) {
        let p = root.join(e.dst());
        match e {
            Entry::Bind { dir: true, .. } => {
                let _ = fs::remove_dir(&p);
            }
            Entry::Bind { .. } => {
                if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() == 0) {
                    let _ = fs::remove_file(&p);
                }
            }
            Entry::Link { .. } => {
                if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
                    let _ = fs::remove_file(&p);
                }
            }
            Entry::Copy { .. } => {
                let _ = fs::remove_file(&p);
            }
        }
    }
    if new == old {
        return false;
    }
    let body: String = new.iter().map(|e| e.line() + "\n").collect();
    let m = root.join(MANIFEST);
    if let Some(p) = m.parent() {
        let _ = fs::create_dir_all(p);
    }
    if new.is_empty() {
        let _ = fs::remove_file(&m);
    } else {
        let _ = fs::write(&m, body);
    }
    true
}

/// Host path → path inside the box root, for every bind of the last `sync` that can be made.
pub fn binds(host: &Path, root: &Path) -> Vec<(PathBuf, PathBuf)> {
    read_manifest(root)
        .into_iter()
        .filter_map(|e| match e {
            Entry::Bind { host: h, dst, dir } => {
                let (src, dst) = (host.join(h), root.join(dst));
                let ok = if dir { src.is_dir() && dst.is_dir() } else { src.is_file() && dst.is_file() };
                ok.then_some((src, dst))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host_with_driver(v: &str) -> tempfile::TempDir {
        let h = tempfile::tempdir().unwrap();
        let lib = h.path().join(HOST_LIB);
        fs::create_dir_all(lib.join("nvidia/wine")).unwrap();
        for n in ["libGLX_nvidia", "libnvidia-glcore", "libnvidia-ml"] {
            fs::write(lib.join(format!("{n}.so.{v}")), b"ELF").unwrap();
        }
        symlink(format!("libGLX_nvidia.so.{v}"), lib.join("libGLX_nvidia.so.0")).unwrap();
        symlink(format!("libnvidia-ml.so.{v}"), lib.join("libnvidia-ml.so.1")).unwrap();
        fs::write(lib.join("libc.so.6"), b"ELF").unwrap();
        fs::write(lib.join(format!("libnvidia-allocator.so.{v}")), b"ELF").unwrap();
        symlink(format!("libnvidia-allocator.so.{v}"), lib.join("libnvidia-allocator.so.1")).unwrap();
        fs::create_dir_all(lib.join(GBM_DIR)).unwrap();
        symlink("../libnvidia-allocator.so.1", lib.join(GBM_DIR).join(GBM_BACKEND)).unwrap();
        for f in LOADER_FILES {
            fs::create_dir_all(h.path().join(f).parent().unwrap()).unwrap();
            fs::write(h.path().join(f), format!("{{\"v\":\"{v}\"}}")).unwrap();
        }
        fs::create_dir_all(h.path().join(EGL_PLATFORMS)).unwrap();
        fs::write(h.path().join(EGL_PLATFORMS).join("10_nvidia_wayland.json"), b"{}").unwrap();
        fs::write(h.path().join(EGL_PLATFORMS).join("50_mesa.json"), b"{}").unwrap();
        h
    }

    #[test]
    fn host_driver_is_placed_in_the_box_and_taken_away_again() {
        let host = host_with_driver("620.85.02");
        let root = tempfile::tempdir().unwrap();
        let lib = root.path().join("usr/lib/x86_64-linux-gnu");
        fs::create_dir_all(&lib).unwrap();
        // The box's own package: an older NVML whose link must follow the host driver, its file stays.
        fs::write(lib.join("libnvidia-ml.so.620.73.04"), b"OLD").unwrap();
        symlink("libnvidia-ml.so.620.73.04", lib.join("libnvidia-ml.so.1")).unwrap();
        fs::write(lib.join("libc.so.6"), b"BOX").unwrap();

        assert!(sync(host.path(), root.path()));
        assert!(!sync(host.path(), root.path()), "second sync changes nothing");
        assert_eq!(fs::read_link(lib.join("libGLX_nvidia.so.0")).unwrap(), PathBuf::from("libGLX_nvidia.so.620.85.02"));
        assert_eq!(fs::read_link(lib.join("libnvidia-ml.so.1")).unwrap(), PathBuf::from("libnvidia-ml.so.620.85.02"));
        assert_eq!(fs::read(lib.join("libnvidia-ml.so.620.73.04")).unwrap(), b"OLD");
        assert_eq!(fs::read(lib.join("libc.so.6")).unwrap(), b"BOX");
        assert!(root.path().join("usr/share/vulkan/icd.d/nvidia_icd.json").is_file());
        assert!(root.path().join(EGL_PLATFORMS).join("10_nvidia_wayland.json").is_file());
        assert!(!root.path().join(EGL_PLATFORMS).join("50_mesa.json").exists());
        assert_eq!(fs::read_link(lib.join("gbm/nvidia-drm_gbm.so")).unwrap(), PathBuf::from("../libnvidia-allocator.so.1"));

        let b = binds(host.path(), root.path());
        assert!(b.contains(&(host.path().join(HOST_LIB).join("libGLX_nvidia.so.620.85.02"), lib.join("libGLX_nvidia.so.620.85.02"))));
        assert!(b.contains(&(host.path().join(HOST_LIB).join("nvidia"), lib.join("nvidia"))));
        assert!(!b.iter().any(|(s, _)| s.ends_with("libc.so.6")));

        // Driver update: the old version's places go, the new ones come.
        let host2 = host_with_driver("625.10.01");
        assert!(sync(host2.path(), root.path()));
        assert!(!lib.join("libGLX_nvidia.so.620.85.02").exists());
        assert!(lib.join("libGLX_nvidia.so.625.10.01").is_file());

        // 32-bit part: into the box's i386 folder once the box has one (Steam enables i386).
        let lib32 = root.path().join("usr/lib/i386-linux-gnu");
        fs::create_dir_all(&lib32).unwrap();
        let h32 = host2.path().join(HOST_LIB32);
        fs::create_dir_all(&h32).unwrap();
        fs::write(h32.join("libGLX_nvidia.so.625.10.01"), b"ELF32").unwrap();
        symlink("libGLX_nvidia.so.625.10.01", h32.join("libGLX_nvidia.so.0")).unwrap();
        assert!(sync(host2.path(), root.path()));
        assert!(binds(host2.path(), root.path()).contains(&(h32.join("libGLX_nvidia.so.625.10.01"), lib32.join("libGLX_nvidia.so.625.10.01"))));
        assert!(fs::symlink_metadata(lib32.join("libGLX_nvidia.so.0")).unwrap().file_type().is_symlink());

        // No NVIDIA on the host (another computer): everything placed goes, the box's own stays.
        let bare = tempfile::tempdir().unwrap();
        assert!(sync(bare.path(), root.path()));
        assert!(fs::symlink_metadata(lib.join("libGLX_nvidia.so.0")).is_err());
        assert!(!lib.join("libGLX_nvidia.so.625.10.01").exists());
        assert!(fs::symlink_metadata(lib32.join("libGLX_nvidia.so.0")).is_err());
        assert!(!root.path().join("usr/share/vulkan/icd.d/nvidia_icd.json").exists());
        assert!(!lib.join("nvidia").exists());
        assert!(fs::symlink_metadata(lib.join("gbm/nvidia-drm_gbm.so")).is_err());
        assert_eq!(fs::read(lib.join("libnvidia-ml.so.620.73.04")).unwrap(), b"OLD");
        assert!(!root.path().join(MANIFEST).exists());
        assert!(!sync(bare.path(), root.path()));
    }

    #[test]
    fn a_library_the_box_ships_itself_is_not_covered() {
        let host = host_with_driver("620.85.02");
        let root = tempfile::tempdir().unwrap();
        let lib = root.path().join("usr/lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libnvidia-glcore.so.620.85.02"), b"PKG").unwrap();
        sync(host.path(), root.path());
        assert!(!binds(host.path(), root.path()).iter().any(|(_, d)| d.ends_with("libnvidia-glcore.so.620.85.02")));
        assert!(lib.join("libGLX_nvidia.so.620.85.02").is_file(), "Arch-style /usr/lib is used");
    }
}
