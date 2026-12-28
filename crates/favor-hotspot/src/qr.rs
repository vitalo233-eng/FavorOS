//! The code a phone reads with its camera to join the network.

/// `WIFI:T:WPA;S:name;P:password;;`, the form every phone knows.
pub fn text(name: &str, password: &str) -> String {
    let safe = |s: &str| {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            if "\\;,:\"".contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    };
    format!("WIFI:T:WPA;S:{};P:{};;", safe(name), safe(password))
}

/// Pixels of one square of the code.
const SCALE: usize = 8;
/// Dark squares: near black, also in the dark style, or cameras do not read it.
const INK: [u8; 3] = [0x12, 0x16, 0x20];

/// How much of a pixel belongs to a dark square: outer corners are round, squares that touch
/// flow together.
fn cover(dark: &dyn Fn(isize, isize) -> bool, x: usize, y: usize) -> u8 {
    let (cx, cy) = ((x / SCALE) as isize, (y / SCALE) as isize);
    if !dark(cx, cy) {
        return 0;
    }
    let r = SCALE as f32 * 0.42;
    let (px, py) = ((x % SCALE) as f32 + 0.5, (y % SCALE) as f32 + 0.5);
    let side = |p: f32| if p < r { (-1, r - p) } else if p > SCALE as f32 - r { (1, p - SCALE as f32 + r) } else { (0, 0.0) };
    let ((dx, ox), (dy, oy)) = (side(px), side(py));
    if dx == 0 || dy == 0 || dark(cx + dx, cy) || dark(cx, cy + dy) {
        return 255;
    }
    ((r - (ox * ox + oy * oy).sqrt() + 0.5).clamp(0.0, 1.0) * 255.0) as u8
}

/// The code as RGBA pixels (not premultiplied) on nothing, and its width. It wants a white card
/// under it with a margin around.
pub fn draw(name: &str, password: &str) -> Option<(Vec<u8>, u32)> {
    let code = qrcode::QrCode::with_error_correction_level(text(name, password), qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    let dark = |x: isize, y: isize| {
        let inside = |v: isize| (0..width as isize).contains(&v);
        inside(x) && inside(y) && colors[y as usize * width + x as usize] == qrcode::Color::Dark
    };
    let size = width * SCALE;
    let pixels = (0..size * size).flat_map(|i| {
        let [r, g, b] = INK;
        [r, g, b, cover(&dark, i % size, i / size)]
    });
    Some((pixels.collect(), size as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_with_a_meaning_are_marked() {
        assert_eq!(text("Моя сеть; 5\"", "a:b,c\\d"), "WIFI:T:WPA;S:Моя сеть\\; 5\\\";P:a\\:b\\,c\\\\d;;");
    }

    #[test]
    fn a_camera_reads_the_drawing() {
        let (p, w) = draw("FavorOS", "abcd-efgh-jkmn").unwrap();
        let (w, margin) = (w as usize, 4 * SCALE);
        assert_eq!(p.len(), w * w * 4);
        let mut seen = rqrr::PreparedImage::prepare_from_greyscale(w + 2 * margin, w + 2 * margin, |x, y| {
            let inside = (margin..margin + w).contains(&x) && (margin..margin + w).contains(&y);
            if inside { 255 - p[((y - margin) * w + x - margin) * 4 + 3] } else { 255 }
        });
        let (_, said) = seen.detect_grids()[0].decode().unwrap();
        assert_eq!(said, text("FavorOS", "abcd-efgh-jkmn"));
    }
}
