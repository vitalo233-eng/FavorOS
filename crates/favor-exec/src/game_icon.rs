//! Icon of an Xbox game for the menu, the dock and Settings: the square store logo as a tile
//! with rounded corners, like the icons of the other programs.

use std::path::Path;

/// Share of the side taken by the corner radius.
const RADIUS: f32 = 0.2;
const MAX_SIDE: u32 = 256;

pub fn tile(src: &Path, dst: &Path) -> Result<(), String> {
    let img = image::open(src).map_err(|e| e.to_string())?.to_rgba8();
    let img = round(img);
    if let Some(dir) = dst.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = dst.with_extension("new");
    img.save_with_format(&tmp, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dst).map_err(|e| e.to_string())
}

fn round(img: image::RgbaImage) -> image::RgbaImage {
    let side = img.width().min(img.height()).clamp(1, MAX_SIDE);
    let mut img = image::imageops::resize(&img, side, side, image::imageops::FilterType::Lanczos3);
    let (s, r) = (side as f32, side as f32 * RADIUS);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
        let dx = (r - x).max(x - (s - r)).max(0.0);
        let dy = (r - y).max(y - (s - r)).max(0.0);
        let cover = (r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
        p.0[3] = (p.0[3] as f32 * cover).round() as u8;
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_are_round_and_the_middle_is_kept() {
        let img = round(image::RgbaImage::from_pixel(480, 480, image::Rgba([10, 20, 30, 255])));
        assert_eq!(img.dimensions(), (256, 256));
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(128, 0).0[3], 255);
        assert_eq!(img.get_pixel(128, 128).0, [10, 20, 30, 255]);
    }
}
