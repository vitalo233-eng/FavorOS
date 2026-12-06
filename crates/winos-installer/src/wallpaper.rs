//! Luminous Aurora Midnight & Daylight wallpapers for WiLi OS Installer.

use iced::widget::image;

const W: u32 = 480;
const H: u32 = 300;

pub fn generate_dark_wallpaper() -> image::Handle {
    let mut px = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        let ny = y as f32 / H as f32;
        for x in 0..W {
            let nx = x as f32 / W as f32;
            let mut r = 9.0 + 14.0 * ny + 10.0 * (1.0 - nx);
            let mut g = 14.0 + 22.0 * ny;
            let mut b = 32.0 + 46.0 * ny;

            let d1 = ((nx - 0.18).powi(2) * 1.4 + (ny - 0.22).powi(2) * 2.0).sqrt();
            let g1 = (1.0 - d1 * 1.3).clamp(0.0, 1.0).powi(2);
            r += g1 * 34.0;
            g += g1 * 112.0;
            b += g1 * 215.0;

            let d2 = ((nx - 0.82).powi(2) * 1.3 + (ny - 0.78).powi(2) * 1.8).sqrt();
            let g2 = (1.0 - d2 * 1.25).clamp(0.0, 1.0).powi(2);
            r += g2 * 118.0;
            g += g2 * 52.0;
            b += g2 * 198.0;

            let d3 = ((nx - 0.56).powi(2) * 2.1 + (ny - 0.28).powi(2) * 2.5).sqrt();
            let g3 = (1.0 - d3 * 1.5).clamp(0.0, 1.0).powi(2);
            r += g3 * 16.0;
            g += g3 * 135.0;
            b += g3 * 160.0;

            px.push(r.min(255.0) as u8);
            px.push(g.min(255.0) as u8);
            px.push(b.min(255.0) as u8);
            px.push(255);
        }
    }
    image::Handle::from_rgba(W, H, px)
}

pub fn generate_light_wallpaper() -> image::Handle {
    let mut px = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        let ny = y as f32 / H as f32;
        for x in 0..W {
            let nx = x as f32 / W as f32;
            let mut r = 228.0 + 18.0 * nx;
            let mut g = 236.0 + 12.0 * (1.0 - ny);
            let mut b = 250.0;

            let d1 = ((nx - 0.20).powi(2) * 1.5 + (ny - 0.25).powi(2) * 2.0).sqrt();
            let g1 = (1.0 - d1 * 1.3).clamp(0.0, 1.0).powi(2);
            r -= g1 * 48.0;
            g -= g1 * 12.0;

            let d2 = ((nx - 0.80).powi(2) * 1.4 + (ny - 0.72).powi(2) * 1.9).sqrt();
            let g2 = (1.0 - d2 * 1.3).clamp(0.0, 1.0).powi(2);
            r += g2 * 14.0;
            g -= g2 * 26.0;
            b -= g2 * 4.0;

            px.push(r.clamp(0.0, 255.0) as u8);
            px.push(g.clamp(0.0, 255.0) as u8);
            px.push(b.clamp(0.0, 255.0) as u8);
            px.push(255);
        }
    }
    image::Handle::from_rgba(W, H, px)
}
