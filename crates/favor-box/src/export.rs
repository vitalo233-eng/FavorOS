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
pub fn rewrite(text: &str, box_name: &str, title: &str, root: &Path) -> String {
    let mut out = String::new();
    let mut group = String::new();
    for l in text.lines() {
        let t = l.trim_start();
        if t.starts_with('[') {
            group = t.trim().to_string();
            out.push_str(l);
            out.push('\n');
            if group == "[Desktop Entry]" {
                out.push_str(&format!("X-FavorBox={box_name}\n"));
            }
            continue;
        }
        if let Some(cmd) = t.strip_prefix("Exec=") {
            out.push_str(&format!("Exec=favor-box run {box_name} -- {cmd}\n"));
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
        if group == "[Desktop Entry]" && (t.starts_with("Comment=") || t.starts_with("Comment[")) {
            if let Some((k, v)) = t.split_once('=') {
                out.push_str(&format!("{k}={v} ({title})\n"));
                continue;
            }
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

/// Brings the exported entries of one box up to date. Returns the names of new apps.
pub fn sync(box_name: &str, title: &str, root: &Path, dest: &Path) -> Vec<String> {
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
        let new = rewrite(&text, box_name, title, root);
        if fs::read_to_string(&dst).ok().as_deref() != Some(new.as_str()) {
            if !dst.exists() {
                let name = main_group(&text)
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("Name=").map(String::from))
                    .unwrap_or_else(|| file.clone());
                added.push(name);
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
        let added = sync("ubuntu", "Ubuntu", root.path(), dest.path());
        assert_eq!(added, vec!["GIMP"]);
        let out = fs::read_to_string(dest.path().join("favorbox-ubuntu-gimp.desktop")).unwrap();
        assert!(out.contains("Exec=favor-box run ubuntu -- gimp-2.10 %U"));
        assert!(out.contains("Exec=favor-box run ubuntu -- gimp --new"));
        assert!(out.contains("Comment=Edit images (Ubuntu)"));
        assert!(out.contains("hicolor/48x48/apps/gimp.png"));
        assert!(!out.contains("TryExec"));
        assert!(!dest.path().join("favorbox-ubuntu-hidden.desktop").exists());
        fs::remove_file(apps.join("gimp.desktop")).unwrap();
        assert!(sync("ubuntu", "Ubuntu", root.path(), dest.path()).is_empty());
        assert!(!dest.path().join("favorbox-ubuntu-gimp.desktop").exists());
    }
}
