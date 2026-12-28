//! Static wallpapers for the Appearance page: system set (`/usr/share/favor/wallpapers`,
//! or the repo's `crates/favor-wallpaper/images` when run from the source tree) plus the
//! user's Pictures folder. Thumbnails are made in a background thread and cached.

use crate::{PictureItem, SettingsWindow};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::path::{Path, PathBuf};

const EXTS: [&str; 5] = ["jpg", "jpeg", "png", "webp", "bmp"];
const THUMB: (u32, u32) = (320, 180);

pub fn system_dirs() -> Vec<PathBuf> {
    let mut v = vec![PathBuf::from("/usr/share/favor/wallpapers")];
    v.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../favor-wallpaper/images"));
    v
}

/// Images in the given directories (non-recursive), sorted; dark variants first per motif.
pub fn list(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for d in dirs {
        let mut v: Vec<PathBuf> = std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTS.contains(&e.to_ascii_lowercase().as_str())))
            .collect();
        v.sort_by_key(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            // 4K renders first, then generated pictures; within each, dark before light.
            (!n.contains("-4k-"), n.replace("-light", "-zlight"))
        });
        out.extend(v);
        if !out.is_empty() {
            break; // system set found; the repo fallback only matters in development
        }
    }
    out
}

fn cache_path(src: &Path) -> Option<PathBuf> {
    let home = favor_config::user_home();
    let meta = std::fs::metadata(src).ok()?;
    let stamp = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let name = format!("{}-{stamp}-{}.png", src.file_stem()?.to_string_lossy(), meta.len());
    Some(PathBuf::from(home).join(".cache/favor/thumbs").join(name))
}

/// Cover-crops to 16:9 and scales down (cached on disk).
fn thumbnail(src: &Path) -> Option<image::RgbaImage> {
    let cache = cache_path(src);
    if let Some(c) = &cache {
        if let Ok(img) = image::open(c) {
            return Some(img.to_rgba8());
        }
    }
    let img = image::open(src).ok()?;
    let (w, h) = (img.width(), img.height());
    let target = THUMB.0 as f32 / THUMB.1 as f32;
    let (cw, ch) = if w as f32 / h as f32 > target { ((h as f32 * target) as u32, h) } else { (w, (w as f32 / target) as u32) };
    let cropped = img.crop_imm((w - cw) / 2, (h - ch) / 2, cw, ch);
    let t = cropped.thumbnail_exact(THUMB.0, THUMB.1).to_rgba8();
    if let Some(c) = cache {
        let _ = std::fs::create_dir_all(c.parent()?);
        if t.save(&c).is_ok() && unsafe { libc::geteuid() } == 0 {
            // Settings runs as root; the cache is the user's (they may clear it themselves).
            let uid = favor_config::SESSION_UID;
            for p in [c.as_path(), c.parent()?, c.parent()?.parent()?] {
                let _ = std::os::unix::fs::lchown(p, Some(uid), Some(uid));
            }
        }
    }
    Some(t)
}

fn all_files() -> Vec<PathBuf> {
    let user_pics = {
        let root = favor_config::favor_root();
        let user = favor_config::Settings::load(&root).session.user_name;
        root.join("drive_c/Users").join(user).join("Pictures")
    };
    let mut files = list(&system_dirs());
    files.extend(list(&[user_pics]).into_iter().take(24));
    files
}

/// Synchronous variant for off-screen renders (no event loop there).
pub fn load_now(ui: &SettingsWindow, limit: usize) {
    let items: Vec<PictureItem> = all_files()
        .iter()
        .take(limit)
        .filter_map(|f| {
            let t = thumbnail(f)?;
            let (w, h) = t.dimensions();
            Some(PictureItem { path: f.to_string_lossy().as_ref().into(), thumb: Image::from_rgba8(SharedPixelBuffer::clone_from_slice(t.as_raw(), w, h)) })
        })
        .collect();
    ui.set_pictures(ModelRc::new(VecModel::from(items)));
}

/// Fills `pictures` progressively; selects `current` when it is in the list.
pub fn load(ui: &SettingsWindow, current: String) {
    CURRENT.with(|c| *c.borrow_mut() = current.clone());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let files = all_files();
        let mut done: Vec<(String, SharedPixelBuffer<Rgba8Pixel>)> = Vec::new();
        for (n, f) in files.iter().enumerate() {
            if let Some(t) = thumbnail(f) {
                let (w, h) = t.dimensions();
                done.push((f.to_string_lossy().into_owned(), SharedPixelBuffer::clone_from_slice(t.as_raw(), w, h)));
            }
            // Push in batches so the grid fills while loading.
            if done.len().is_multiple_of(8) || n + 1 == files.len() {
                let batch = done.clone();
                let weak = weak.clone();
                let current = current.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let items: Vec<PictureItem> =
                        batch.iter().map(|(p, b)| PictureItem { path: p.as_str().into(), thumb: Image::from_rgba8(b.clone()) }).collect();
                    // What is chosen now (the user may have clicked while the grid was loading).
                    let _ = &current;
                    let cur = CURRENT.with(|c| c.borrow().clone());
                    let sel = if ui.get_picture() == -2 {
                        -2
                    } else {
                        items.iter().position(|i| !cur.is_empty() && i.path.as_str() == cur).map(|i| i as i32).unwrap_or(-1)
                    };
                    ui.set_pictures(ModelRc::new(VecModel::from(items)));
                    ui.set_picture(sel);
                });
            }
        }
    });
}

thread_local! {
    /// The picture in use: kept while the grid is still loading, or when it lies outside the
    /// folders the grid shows, so saving another setting does not drop it.
    static CURRENT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Path of the selected picture, or "" for a live wallpaper. `picture` is -2 once a live
/// wallpaper is clicked, -1 while nothing in the grid is selected (yet).
pub fn selected_path(ui: &SettingsWindow) -> String {
    use slint::Model;
    let i = ui.get_picture();
    let path = match i {
        -1 => return CURRENT.with(|c| c.borrow().clone()),
        i if i < 0 => String::new(),
        i => ui.get_pictures().row_data(i as usize).map(|p| p.path.to_string()).unwrap_or_default(),
    };
    CURRENT.with(|c| *c.borrow_mut() = path.clone());
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_orders() {
        let d = std::env::temp_dir().join(format!("favor-pics-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for n in ["favor-waves-light.jpg", "favor-waves-dark.jpg", "favor-aurora-4k-dark.jpg", "notes.txt"] {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        let v: Vec<String> = list(&[d.clone()]).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(v, vec!["favor-aurora-4k-dark.jpg", "favor-waves-dark.jpg", "favor-waves-light.jpg"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn thumbnails_are_16_9() {
        let d = std::env::temp_dir().join(format!("favor-thumb-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("square.png");
        image::RgbImage::new(500, 500).save(&p).unwrap();
        let t = thumbnail(&p).unwrap();
        assert_eq!(t.dimensions(), THUMB);
        let _ = std::fs::remove_dir_all(&d);
    }
}
