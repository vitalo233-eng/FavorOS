//! `Screenshot` backend: pictures of the screen and colours from it. The shell takes the
//! pictures (its own window lets the person choose what), `favor-eyedropper` the colours.

use super::{dialog, file_uri, get_bool, owned};
use favor_config::open_request::{screenshot, ShotPart};
use std::collections::HashMap;
use std::path::PathBuf;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// One picture of the whole desktop out of the monitors', in the size of the sharpest one.
fn join(parts: &[ShotPart]) -> Option<image::RgbaImage> {
    let pictures: Vec<(&ShotPart, image::RgbaImage)> = parts
        .iter()
        .filter(|p| p.w > 0 && p.h > 0)
        .filter_map(|p| Some((p, image::ImageReader::open(&p.path).ok()?.decode().ok()?.into_rgba8())))
        .collect();
    let left = pictures.iter().map(|(p, _)| p.x).min()?;
    let top = pictures.iter().map(|(p, _)| p.y).min()?;
    let right = pictures.iter().map(|(p, _)| p.x + p.w).max()?;
    let bottom = pictures.iter().map(|(p, _)| p.y + p.h).max()?;
    let scale = pictures.iter().map(|(p, i)| f64::from(i.width()) / f64::from(p.w)).fold(0.0, f64::max);
    let size = |n: i32| (f64::from(n) * scale).round() as u32;
    let mut all = image::RgbaImage::new(size(right - left).max(1), size(bottom - top).max(1));
    for (p, picture) in pictures {
        let (w, h) = (size(p.w).max(1), size(p.h).max(1));
        let picture = if picture.dimensions() == (w, h) {
            picture
        } else {
            image::imageops::resize(&picture, w, h, image::imageops::FilterType::Triangle)
        };
        image::imageops::replace(&mut all, &picture, i64::from(size(p.x - left)), i64::from(size(p.y - top)));
    }
    Some(all)
}

/// The file for the program: the only picture itself, or the joined one.
fn one_file(parts: Vec<ShotPart>) -> Option<PathBuf> {
    if let [one] = parts.as_slice() {
        return Some(one.path.clone());
    }
    let name = parts.first()?.path.file_name()?.to_owned();
    let picture = join(&parts)?;
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("favor-shots");
    // Only the last one is kept: it lies in memory.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(name);
    picture.save(&path).ok()?;
    Some(path)
}

pub struct Screenshot;

#[zbus::interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl Screenshot {
    async fn screenshot(
        &self,
        _handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let how = if get_bool(&options, "interactive") { "ask" } else { "screens" };
        let (tx, rx) = async_channel::bounded(1);
        // The person may take their time: not on the thread that serves everyone else.
        std::thread::spawn(move || {
            let _ = tx.send_blocking(one_file(screenshot(how)));
        });
        match rx.recv().await.ok().flatten() {
            Some(p) => (0, HashMap::from([("uri".to_string(), owned(Value::from(file_uri(&p.to_string_lossy()))))])),
            None => (1, HashMap::new()),
        }
    }

    async fn pick_color(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        parent: String,
        _options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let out = dialog::run(conn, handle, &parent, "favor-eyedropper", &["--print".to_string()]).await;
        match out.as_deref().and_then(color) {
            Some(c) => (0, HashMap::from([("color".to_string(), owned(Value::from(c)))])),
            None => (1, HashMap::new()),
        }
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        2
    }
}

/// `#rrggbb` → parts of one.
fn color(hex: &str) -> Option<(f64, f64, f64)> {
    let n = u32::from_str_radix(hex.trim().strip_prefix('#').filter(|h| h.len() == 6)?, 16).ok()?;
    let part = |shift: u32| f64::from((n >> shift) & 0xff) / 255.0;
    Some((part(16), part(8), part(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours() {
        assert_eq!(color("#ff0033\n"), Some((1.0, 0.0, 0.2)));
        assert_eq!(color("#fff"), None);
        assert_eq!(color(""), None);
    }

    #[test]
    fn monitors_side_by_side_make_one_picture() {
        let dir = std::env::temp_dir().join(format!("favor-portal-shot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = |n: &str, c: u8, px: u32, x: i32, y: i32| {
            let path = dir.join(n);
            image::RgbaImage::from_pixel(px, px, image::Rgba([c, 0, 0, 255])).save(&path).unwrap();
            ShotPart { path, x, y, w: 10, h: 10 }
        };
        // The right one is twice as sharp and stands to the left of zero in height.
        let parts = [part("a.png", 10, 10, -10, 0), part("b.png", 200, 20, 0, -5)];
        let all = join(&parts).unwrap();
        assert_eq!(all.dimensions(), (40, 30));
        assert_eq!(all.get_pixel(5, 15).0, [10, 0, 0, 255]);
        assert_eq!(all.get_pixel(25, 5).0, [200, 0, 0, 255]);
        // Nothing there: see-through.
        assert_eq!(all.get_pixel(5, 2).0[3], 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
