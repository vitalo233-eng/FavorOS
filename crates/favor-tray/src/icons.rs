//! Tray icons: ARGB pixmaps → PNG files, icon names → files from icon themes (host, Flatpak
//! exports, distro boxes, the item's own IconThemePath).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// Size the panel draws (16–22 px at 1×–2× scale): the closest pixmap at least this big wins.
const WANT: i32 = 44;

/// Picks the best pixmap and converts it from ARGB32 (network byte order) to RGBA.
pub fn best_pixmap(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<(u32, u32, Vec<u8>)> {
    let ok: Vec<&(i32, i32, Vec<u8>)> = pixmaps
        .iter()
        .filter(|(w, h, d)| *w > 0 && *h > 0 && d.len() >= (*w as usize) * (*h as usize) * 4)
        .collect();
    let pick = ok
        .iter()
        .filter(|(w, _, _)| *w >= WANT)
        .min_by_key(|(w, _, _)| *w)
        .or_else(|| ok.iter().max_by_key(|(w, _, _)| *w))?;
    let (w, h, data) = (pick.0 as u32, pick.1 as u32, &pick.2);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in data.chunks_exact(4).take((w * h) as usize) {
        rgba.extend_from_slice(&[px[1], px[2], px[3], px[0]]);
    }
    Some((w, h, rgba))
}

fn search_roots(theme_path: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = vec![];
    if !theme_path.is_empty() {
        v.push(PathBuf::from(theme_path));
    }
    if let Some(home) = std::env::var_os("HOME") {
        v.push(PathBuf::from(&home).join(".local/share/icons"));
        v.push(PathBuf::from(&home).join(".icons"));
    }
    for d in std::env::var("XDG_DATA_DIRS").unwrap_or_default().split(':').filter(|d| !d.is_empty()) {
        v.push(Path::new(d).join("icons"));
    }
    v.push(PathBuf::from("/var/lib/favoros/flatpak/exports/share/icons"));
    v.push(PathBuf::from("/usr/share/icons"));
    // Programs from distro boxes use their box's themes.
    if let Ok(rd) = std::fs::read_dir("/var/lib/favoros/boxes") {
        for e in rd.flatten() {
            v.push(e.path().join("rootfs/usr/share/icons"));
        }
    }
    v
}

/// Finds an icon file for a theme icon name.
pub fn lookup(name: &str, theme_path: &str) -> Option<PathBuf> {
    if name.starts_with('/') {
        return Path::new(name).is_file().then(|| PathBuf::from(name));
    }
    let themes = ["hicolor", "Adwaita", "breeze", "breeze-dark", "Papirus", "Yaru", "elementary", "ubuntu-mono-dark"];
    let sizes = ["22x22", "24x24", "32x32", "48x48", "64x64", "scalable", "16x16", "128x128", "256x256"];
    let cats = ["apps", "status", "panel", "devices", "actions", "categories", "places"];
    for root in search_roots(theme_path) {
        for ext in ["png", "svg"] {
            let flat = root.join(format!("{name}.{ext}"));
            if flat.is_file() {
                return Some(flat);
            }
        }
        for theme in themes {
            for size in sizes {
                for cat in cats {
                    for ext in ["svg", "png"] {
                        let p = root.join(theme).join(size).join(cat).join(format!("{name}.{ext}"));
                        if p.is_file() {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    for pix in ["/usr/share/pixmaps"] {
        for ext in ["png", "svg", "xpm"] {
            let p = Path::new(pix).join(format!("{name}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Icon file for an item: the pixmap (written once per distinct image), else the named icon.
pub fn resolve(key: &str, name: &str, theme_path: &str, pixmaps: &[(i32, i32, Vec<u8>)], dir: &Path) -> Option<PathBuf> {
    if let Some((w, h, rgba)) = best_pixmap(pixmaps) {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        rgba.hash(&mut hasher);
        let file = dir.join(format!("{:016x}.png", hasher.finish()));
        if !file.exists() {
            let img = image::RgbaImage::from_raw(w, h, rgba)?;
            img.save(&file).ok()?;
        }
        return Some(file);
    }
    if name.is_empty() {
        return None;
    }
    lookup(name, theme_path)
}

/// Tooltips may carry a little HTML; the panel shows plain text.
pub fn strip_markup(s: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argb_to_rgba_and_size_choice() {
        let small = (16, 16, vec![0xFF, 0x10, 0x20, 0x30].repeat(256));
        let big = (48, 48, vec![0x80, 0x01, 0x02, 0x03].repeat(48 * 48));
        let (w, _, px) = best_pixmap(&[small.clone(), big]).unwrap();
        assert_eq!(w, 48);
        assert_eq!(&px[..4], &[0x01, 0x02, 0x03, 0x80]);
        assert_eq!(best_pixmap(&[small]).unwrap().0, 16);
        assert!(best_pixmap(&[(4, 4, vec![0; 3])]).is_none());
    }

    #[test]
    fn markup_is_removed() {
        assert_eq!(strip_markup("<b>Telegram</b> &amp; 3 new"), "Telegram & 3 new");
    }

    #[test]
    fn pixmap_files_and_theme_names() {
        let d = tempfile_dir();
        let f = resolve("k", "", "", &[(2, 2, vec![255, 1, 2, 3].repeat(4))], &d).unwrap();
        assert!(f.is_file());
        let theme = d.join("theme");
        std::fs::create_dir_all(theme.join("hicolor/22x22/apps")).unwrap();
        std::fs::write(theme.join("hicolor/22x22/apps/myapp-tray.png"), b"x").unwrap();
        assert!(lookup("myapp-tray", &theme.to_string_lossy()).is_some());
    }

    fn tempfile_dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("favor-tray-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}
