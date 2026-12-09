//! Publishes a box's desktop entries in the FavorOS menu (`~/.local/share/applications`),
//! rewritten to start inside the box, with icons resolved to files in the box.

use std::fs;
use std::path::{Path, PathBuf};

pub const PREFIX: &str = "favorbox-";

/// Desktop entries of the box that should be visible.
fn box_entries(root: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(root.join("usr/share/applications"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "desktop"))
        .collect();
    v.sort();
    v
}

fn hidden(text: &str) -> bool {
    let main = main_group(text);
    main.lines().any(|l| {
        let l = l.trim();
        // Console programs (Terminal=true) stay out of the menu: run them from the terminal.
        l == "NoDisplay=true" || l == "Hidden=true" || l == "Terminal=true"
    }) || !main.lines().any(|l| l.trim() == "Type=Application")
}

/// The `[Desktop Entry]` group only.
fn main_group(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            inside = t == "[Desktop Entry]";
            continue;
        }
        if inside {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// Finds an icon file for `name` inside the box (absolute host path).
pub fn resolve_icon(root: &Path, name: &str) -> Option<PathBuf> {
    if name.starts_with('/') {
        let p = root.join(name.trim_start_matches('/'));
        return p.is_file().then_some(p);
    }
    let sizes = ["scalable", "512x512", "256x256", "192x192", "128x128", "96x96", "64x64", "48x48", "32x32"];
    for theme in ["hicolor", "Adwaita", "breeze"] {
        for s in sizes {
            for ext in ["svg", "png"] {
                let p = root.join(format!("usr/share/icons/{theme}/{s}/apps/{name}.{ext}"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    for ext in ["png", "svg", "xpm"] {
        let p = root.join(format!("usr/share/pixmaps/{name}.{ext}"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Rewrites one desktop entry for the host.
/// `stem`: the original file name without `.desktop` — the Wayland app_id of most programs,
/// written as StartupWMClass so the dock shows the right icon for their windows.
pub fn rewrite_as(text: &str, box_name: &str, root: &Path, stem: &str) -> String {
    let has_wm_class = main_group(text).lines().any(|l| l.trim_start().starts_with("StartupWMClass="));
    let mut out = String::new();
    for l in text.lines() {
        let t = l.trim_start();
        if t.starts_with('[') {
            out.push_str(l);
            out.push('\n');
            if t.trim() == "[Desktop Entry]" {
                out.push_str(&format!("X-FavorBox={box_name}\n"));
                if !has_wm_class && !stem.is_empty() {
                    out.push_str(&format!("StartupWMClass={stem}\n"));
                }
            }
            continue;
        }
        if let Some(cmd) = t.strip_prefix("Exec=") {
            out.push_str(&format!("Exec=favor-box run {box_name} --as-user -- {cmd}\n"));
            continue;
        }
        if t.starts_with("TryExec=") || t.starts_with("DBusActivatable=") {
            continue;
        }
        if let Some(icon) = t.strip_prefix("Icon=") {
            match resolve_icon(root, icon.trim()) {
                Some(p) => out.push_str(&format!("Icon={}\n", p.display())),
                None => out.push_str(&format!("{l}\n")),
            }
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

pub fn apps_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    PathBuf::from(home).join(".local/share/applications")
}

/// A program that just appeared in the menu.
#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    pub name: String,
    pub icon: String,
    pub desktop: PathBuf,
}

/// Brings the exported entries of one box up to date. Returns the new apps.
pub fn sync(box_name: &str, root: &Path, dest: &Path) -> Vec<Added> {
    let _ = fs::create_dir_all(dest);
    let mine = format!("{PREFIX}{box_name}-");
    let mut keep = vec![];
    let mut added = vec![];
    for src in box_entries(root) {
        let Ok(text) = fs::read_to_string(&src) else { continue };
        if hidden(&text) {
            continue;
        }
        let file = format!("{mine}{}", src.file_name().unwrap_or_default().to_string_lossy());
        let dst = dest.join(&file);
        let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let new = rewrite_as(&text, box_name, root, &stem);
        if fs::read_to_string(&dst).ok().as_deref() != Some(new.as_str()) {
            if !dst.exists() {
                let key = |k: &str| main_group(&new).lines().find_map(|l| l.trim().strip_prefix(k).map(String::from));
                added.push(Added {
                    name: key("Name=").unwrap_or_else(|| file.clone()),
                    icon: key("Icon=").unwrap_or_default(),
                    desktop: dst.clone(),
                });
            }
            let _ = fs::write(&dst, new);
        }
        keep.push(file);
    }
    // Entries whose program was removed from the box.
    for e in fs::read_dir(dest).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with(&mine) && !keep.contains(&n) {
            let _ = fs::remove_file(e.path());
        }
    }
    added
}

/// Removes every exported entry of a box.
pub fn remove_all(box_name: &str, dest: &Path) {
    let mine = format!("{PREFIX}{box_name}-");
    for e in fs::read_dir(dest).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(&mine) {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_and_prunes() {
        let root = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let apps = root.path().join("usr/share/applications");
        fs::create_dir_all(&apps).unwrap();
        fs::create_dir_all(root.path().join("usr/share/icons/hicolor/48x48/apps")).unwrap();
        fs::write(root.path().join("usr/share/icons/hicolor/48x48/apps/gimp.png"), b"x").unwrap();
        fs::write(
            apps.join("gimp.desktop"),
            "[Desktop Entry]\nType=Application\nName=GIMP\nComment=Edit images\nExec=gimp-2.10 %U\nTryExec=gimp\nIcon=gimp\n\n[Desktop Action new]\nExec=gimp --new\n",
        )
        .unwrap();
        fs::write(apps.join("hidden.desktop"), "[Desktop Entry]\nType=Application\nName=H\nNoDisplay=true\nExec=h\n").unwrap();
        let added = sync("ubuntu", root.path(), dest.path());
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].name, "GIMP");
        assert!(added[0].icon.ends_with("hicolor/48x48/apps/gimp.png"));
        let out = fs::read_to_string(dest.path().join("favorbox-ubuntu-gimp.desktop")).unwrap();
        assert!(out.contains("Exec=favor-box run ubuntu --as-user -- gimp-2.10 %U"));
        assert!(out.contains("Exec=favor-box run ubuntu --as-user -- gimp --new"));
        assert!(out.contains("Comment=Edit images\n"));
        assert!(out.contains("hicolor/48x48/apps/gimp.png"));
        assert!(!out.contains("TryExec"));
        assert!(out.contains("StartupWMClass=gimp\n"));
        assert!(!dest.path().join("favorbox-ubuntu-hidden.desktop").exists());
        fs::remove_file(apps.join("gimp.desktop")).unwrap();
        assert!(sync("ubuntu", root.path(), dest.path()).is_empty());
        assert!(!dest.path().join("favorbox-ubuntu-gimp.desktop").exists());
    }
}

/// Folder of host commands that run a box's console programs (`mc`, `htop`, `git` …), on PATH
/// after FavorOS's own folders.
pub fn bin_dir() -> PathBuf {
    favor_config::favor_root().join("boxes/bin")
}

const BIN_DIRS: [&str; 5] = ["usr/bin", "usr/sbin", "usr/games", "usr/local/bin", "usr/local/sbin"];

/// Executable names in the box's program folders.
pub fn box_commands(root: &Path) -> std::collections::BTreeSet<String> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = std::collections::BTreeSet::new();
    for d in BIN_DIRS {
        for e in fs::read_dir(root.join(d)).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let exec = fs::metadata(e.path()).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
            if exec && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c)) {
                out.insert(name);
            }
        }
    }
    out
}

/// Exports the commands installed into box `box_name` after it was set up (those in its
/// `.baseline-bins` are the distro's own base system and stay inside) and that FavorOS does not
/// have itself. Commands of another box keep their export. Removed commands lose theirs.
pub fn sync_bins(box_name: &str, root: &Path, box_dir: &Path, dest: &Path) {
    let baseline_file = box_dir.join(".baseline-bins");
    let now = box_commands(root);
    let baseline: std::collections::BTreeSet<String> = match fs::read_to_string(&baseline_file) {
        Ok(t) => t.lines().map(str::to_string).collect(),
        // Older boxes: what is there now counts as the base.
        Err(_) => {
            let _ = fs::write(&baseline_file, now.iter().cloned().collect::<Vec<_>>().join("\n"));
            now.clone()
        }
    };
    let host_has = |name: &str| {
        ["/usr/bin", "/usr/sbin", "/bin", "/sbin", "/usr/local/bin", "/opt/favoros/runtime/bin"]
            .iter()
            .any(|d| Path::new(d).join(name).exists())
    };
    let _ = fs::create_dir_all(dest);
    let marker = format!("# favor-box: {box_name}\n");
    let mut wanted = std::collections::BTreeSet::new();
    for name in now.difference(&baseline) {
        if host_has(name) {
            continue;
        }
        let path = dest.join(name);
        let ours = fs::read_to_string(&path).map(|t| t.contains(&marker)).unwrap_or(true);
        if !ours {
            continue; // another box exported it first
        }
        let text = format!("#!/bin/sh\n{marker}exec /usr/bin/favor-box exec {box_name} {name} \"$@\"\n");
        if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            let _ = fs::write(&path, &text);
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
        }
        wanted.insert(name.clone());
    }
    // Commands this box no longer has.
    for e in fs::read_dir(dest).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let is_ours = fs::read_to_string(e.path()).is_ok_and(|t| t.contains(&marker));
        if is_ours && !wanted.contains(&name) {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Records the box's base commands right after it is set up (nothing of them is exported).
pub fn write_baseline_bins(root: &Path, box_dir: &Path) {
    let now = box_commands(root);
    let _ = fs::write(box_dir.join(".baseline-bins"), now.into_iter().collect::<Vec<_>>().join("\n"));
}
