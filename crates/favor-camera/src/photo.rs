//! Files of photos: JPEG with the facts of the shot, and DNG with what the sensor saw.

use crate::hw::v4l::Bayer;
use crate::tuning::{Tuning, GRID};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How a photo came about.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub maker: String,
    pub model: String,
    pub camera: String,
    pub time: Duration,
    pub gain: f32,
    /// Local time: year, month, day, hour, minute, second.
    pub when: [i32; 6],
    pub width: u32,
    pub height: u32,
    pub frames: u32,
}

/// The maker and name of this machine.
pub fn machine() -> (String, String) {
    let read = |p: &str| std::fs::read_to_string(p).ok().map(|s| s.trim_matches(['\0', '\n', ' ']).to_string()).filter(|s| !s.is_empty());
    if let Some(m) = read("/sys/firmware/devicetree/base/model") {
        let (a, b) = m.split_once(' ').unwrap_or(("", &m));
        return (a.into(), b.into());
    }
    (read("/sys/class/dmi/id/sys_vendor").unwrap_or_default(), read("/sys/class/dmi/id/product_name").unwrap_or_default())
}

pub fn now() -> [i32; 6] {
    // SAFETY: plain calls with a structure of our own.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        [tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec]
    }
}

/// A folder of the person: `XDG_PICTURES_DIR` or `XDG_VIDEOS_DIR`, with `Camera` in it.
pub fn folder(kind: &str, plain: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    let conf = std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()).map_or_else(|| home.join(".config"), PathBuf::from);
    let text = std::fs::read_to_string(conf.join("user-dirs.dirs")).unwrap_or_default();
    folder_of(&home, &text, kind).unwrap_or_else(|| home.join(plain)).join("Camera")
}

fn folder_of(home: &Path, text: &str, kind: &str) -> Option<PathBuf> {
    let v = text.lines().filter_map(|l| l.trim().split_once('=')).find(|(k, _)| *k == kind)?.1.trim_matches('"');
    match v.strip_prefix("$HOME") {
        Some(r) => Some(home.join(r.trim_start_matches('/'))),
        None => v.starts_with('/').then(|| PathBuf::from(v)),
    }
}

/// A name nobody has yet.
pub fn free_name(dir: &Path, start: &str, w: [i32; 6], ends: &[&str]) -> PathBuf {
    let base = format!("{start}_{:04}{:02}{:02}_{:02}{:02}{:02}", w[0], w[1], w[2], w[3], w[4], w[5]);
    let taken = |n: &str| ends.iter().any(|e| dir.join(format!("{n}.{e}")).exists());
    (1..).map(|i| if i == 1 { base.clone() } else { format!("{base}_{i}") }).find(|n| !taken(n)).map(|n| dir.join(n)).unwrap()
}

/// Fields of a TIFF block, in the order of their numbers.
#[derive(Default)]
struct Fields {
    list: Vec<(u16, u16, u32, Vec<u8>)>,
}

impl Fields {
    fn text(&mut self, tag: u16, s: &str) -> &mut Self {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        self.put(tag, 2, b.len() as u32, b)
    }
    fn short(&mut self, tag: u16, v: &[u16]) -> &mut Self {
        self.put(tag, 3, v.len() as u32, v.iter().flat_map(|x| x.to_le_bytes()).collect())
    }
    fn long(&mut self, tag: u16, v: &[u32]) -> &mut Self {
        self.put(tag, 4, v.len() as u32, v.iter().flat_map(|x| x.to_le_bytes()).collect())
    }
    fn ratio(&mut self, tag: u16, v: &[(u32, u32)]) -> &mut Self {
        self.put(tag, 5, v.len() as u32, v.iter().flat_map(|x| [x.0.to_le_bytes(), x.1.to_le_bytes()].concat()).collect())
    }
    fn signed(&mut self, tag: u16, v: &[f32]) -> &mut Self {
        self.put(tag, 10, v.len() as u32, v.iter().flat_map(|x| [((x * 10000.0).round() as i32).to_le_bytes(), 10000i32.to_le_bytes()].concat()).collect())
    }
    fn put(&mut self, tag: u16, kind: u16, n: u32, b: Vec<u8>) -> &mut Self {
        self.list.push((tag, kind, n, b));
        self
    }

    fn size(&self) -> usize {
        6 + self.list.len() * 12 + self.list.iter().filter(|f| f.3.len() > 4).map(|f| f.3.len().next_multiple_of(2)).sum::<usize>()
    }

    /// The block as it lies at `at` in the file.
    fn bytes(&mut self, at: usize) -> Vec<u8> {
        self.list.sort_by_key(|f| f.0);
        let mut out = (self.list.len() as u16).to_le_bytes().to_vec();
        let mut more = Vec::new();
        let base = at + 6 + self.list.len() * 12;
        for (tag, kind, n, b) in &self.list {
            out.extend(tag.to_le_bytes());
            out.extend(kind.to_le_bytes());
            out.extend(n.to_le_bytes());
            if b.len() > 4 {
                out.extend(((base + more.len()) as u32).to_le_bytes());
                more.extend(b);
                more.resize(more.len().next_multiple_of(2), 0);
            } else {
                let mut four = b.clone();
                four.resize(4, 0);
                out.extend(four);
            }
        }
        out.extend(0u32.to_le_bytes());
        out.extend(more);
        out
    }
}

fn stamp(w: [i32; 6]) -> String {
    format!("{:04}:{:02}:{:02} {:02}:{:02}:{:02}", w[0], w[1], w[2], w[3], w[4], w[5])
}

fn seconds(t: Duration) -> (u32, u32) {
    ((t.as_secs_f64() * 1e6).round() as u32, 1_000_000)
}

fn shot(f: &Facts) -> Fields {
    let mut e = Fields::default();
    e.ratio(0x829a, &[seconds(f.time)])
        .short(0x8827, &[(f.gain * 100.0).round().min(65535.0) as u16])
        .put(0x9000, 7, 4, b"0232".to_vec())
        .text(0x9003, &stamp(f.when))
        .text(0x9004, &stamp(f.when))
        .long(0xa002, &[f.width])
        .long(0xa003, &[f.height])
        .text(0xa434, &f.camera);
    e
}

/// The facts as cameras put them into a JPEG.
pub fn exif(f: &Facts) -> Vec<u8> {
    let mut a = Fields::default();
    a.text(0x010f, &f.maker).text(0x0110, &f.model).short(0x0112, &[1]).text(0x0131, "FavorOS Camera").text(0x0132, &stamp(f.when));
    a.long(0x8769, &[0]);
    let next = 8 + a.size();
    a.list.last_mut().unwrap().3 = (next as u32).to_le_bytes().to_vec();
    let mut out = b"Exif\0\0II*\0\x08\0\0\0".to_vec();
    out.extend(a.bytes(8));
    out.extend(shot(f).bytes(next));
    out
}

pub fn jpeg(rgba: &[u8], w: u32, h: u32, facts: &Facts) -> Result<Vec<u8>, String> {
    let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::with_capacity(rgb.len() / 4);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 94)
        .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    let e = exif(facts);
    let mut seg = vec![0xff, 0xe1];
    seg.extend(((e.len() + 2) as u16).to_be_bytes());
    seg.extend(e);
    // Right after the mark of the beginning.
    out.splice(2..2, seg);
    Ok(out)
}

/// A raw frame of blocks (red, both greens, blue; one is full) with what is needed to develop it.
#[allow(clippy::too_many_arguments)]
pub fn dng(planes: &[f32], w: u32, h: u32, bayer: Bayer, t: &Tuning, white: [f32; 2], kelvin: f32, turn: u32, f: &Facts) -> Vec<u8> {
    const LOW: f32 = 1024.0;
    const TOP: f32 = 65535.0;
    let red = bayer.red();
    let colour = |x: u32, y: u32| if (x & 1, y & 1) == red { 0u8 } else if (x & 1 != red.0) && (y & 1 != red.1) { 2 } else { 1 };
    // From the light of the world (XYZ) to the sensor: the way back of what we use ourselves.
    let m = t.matrix(kelvin);
    let own = crate::sim::invert(m);
    const TO_SRGB: [f32; 9] = [3.2406, -1.5372, -0.4986, -0.9689, 1.8758, 0.0415, 0.0557, -0.2040, 1.0570];
    let g = [white[0], 1.0, white[1]];
    let matrix: Vec<f32> = (0..9).map(|i| (0..3).map(|k| own[i / 3 * 3 + k] * TO_SRGB[k * 3 + i % 3]).sum::<f32>() / g[i / 3]).collect();
    let mut a = Fields::default();
    a.long(0x00fe, &[0])
        .long(0x0100, &[w])
        .long(0x0101, &[h])
        .short(0x0102, &[16])
        .short(0x0103, &[1])
        .short(0x0106, &[32803])
        .text(0x010f, &f.maker)
        .text(0x0110, &f.model)
        .short(0x0112, &[[1, 6, 3, 8][turn as usize % 4]])
        .short(0x0115, &[1])
        .long(0x0116, &[h])
        .long(0x0117, &[w * h * 2])
        .short(0x011c, &[1])
        .text(0x0131, "FavorOS Camera")
        .text(0x0132, &stamp(f.when))
        .short(0x828d, &[2, 2])
        .put(0x828e, 1, 4, vec![colour(0, 0), colour(1, 0), colour(0, 1), colour(1, 1)])
        .put(0xc612, 1, 4, vec![1, 4, 0, 0])
        .put(0xc613, 1, 4, vec![1, 3, 0, 0])
        .text(0xc614, format!("{} {}", f.model, f.camera).trim())
        .short(0xc61a, &[LOW as u16])
        .long(0xc61d, &[TOP as u32])
        .signed(0xc621, &matrix)
        .ratio(0xc628, &[((1e6 / white[0]) as u32, 1_000_000), (1, 1), ((1e6 / white[1]) as u32, 1_000_000)])
        // Daylight: the matrix already is that of this light.
        .short(0xc65a, &[21]);
    if let Some(v) = t.falloff(kelvin) {
        a.put(0xc741, 7, 0, falloff(&v, w, h, &colour));
        let n = a.list.last().unwrap().3.len() as u32;
        a.list.last_mut().unwrap().2 = n;
    }
    a.long(0x0111, &[0]).long(0x8769, &[0]);
    let mut e = shot(f);
    let at = 8 + a.size();
    let data = (at + e.size()).next_multiple_of(16);
    let n = a.list.len();
    a.list[n - 2].3 = (data as u32).to_le_bytes().to_vec();
    a.list[n - 1].3 = (at as u32).to_le_bytes().to_vec();
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend(a.bytes(8));
    out.extend(e.bytes(at));
    out.resize(data, 0);
    out.reserve((w * h * 2) as usize);
    let bw = (w / 2) as usize;
    for y in 0..h {
        let row = &planes[(y as usize / 2) * bw * 4..][..bw * 4];
        for x in 0..w {
            // The order of planes: red, the green beside it, the green below it, blue.
            let k = match (x & 1 == red.0, y & 1 == red.1) {
                (true, true) => 0,
                (false, true) => 1,
                (true, false) => 2,
                (false, false) => 3,
            };
            let v = row[(x as usize / 2) * 4 + k];
            out.extend(((v * (TOP - LOW) + LOW).round().clamp(0.0, TOP) as u16).to_le_bytes());
        }
    }
    out
}

/// The falloff of the lens as programs that develop raw files want it: a map for each colour.
fn falloff(v: &[f32], w: u32, h: u32, colour: &dyn Fn(u32, u32) -> u8) -> Vec<u8> {
    let mut out = 4u32.to_be_bytes().to_vec();
    let n = GRID as u32;
    for i in 0..4u32 {
        let (x, y) = (i & 1, i >> 1);
        let k = colour(x, y) as usize;
        for a in [9, 0x0103_0000, 0, 76 + n * n * 4, y, x, h, w, 0, 1, 2, 2, n, n] {
            out.extend(a.to_be_bytes());
        }
        // Our points sit in the middle of their cells.
        let step = 1.0 / n as f64;
        for a in [step, step, step / 2.0, step / 2.0] {
            out.extend(a.to_be_bytes());
        }
        out.extend(1u32.to_be_bytes());
        for c in v.chunks_exact(3) {
            out.extend(c[k].to_be_bytes());
        }
    }
    out
}

/// Writes a file so that it is whole or not there.
pub fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(err)?;
    }
    let part = path.with_extension("part");
    std::fs::write(&part, data).map_err(err)?;
    std::fs::rename(&part, path).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts { maker: "Lenovo".into(), model: "TB323FU".into(), camera: "s5kjns".into(), time: Duration::from_millis(10), gain: 2.5, when: [2026, 12, 25, 16, 5, 9], width: 64, height: 48, frames: 1 }
    }

    /// Fields of the block at `at`: number, kind, count, value or place.
    fn read(b: &[u8], at: usize) -> Vec<(u16, u16, u32, u32)> {
        let n = u16::from_le_bytes([b[at], b[at + 1]]) as usize;
        (0..n)
            .map(|i| {
                let p = &b[at + 2 + i * 12..];
                (u16::from_le_bytes([p[0], p[1]]), u16::from_le_bytes([p[2], p[3]]), u32::from_le_bytes(p[4..8].try_into().unwrap()), u32::from_le_bytes(p[8..12].try_into().unwrap()))
            })
            .collect()
    }

    #[test]
    fn a_jpeg_carries_its_facts_and_still_opens() {
        let px = vec![128u8; 64 * 48 * 4];
        let j = jpeg(&px, 64, 48, &facts()).unwrap();
        assert_eq!(&j[..4], &[0xff, 0xd8, 0xff, 0xe1]);
        let i = image::load_from_memory(&j).unwrap();
        assert_eq!((i.width(), i.height()), (64, 48));
        let e = exif(&facts());
        let t = &e[6..];
        let a = read(t, 8);
        assert!(a.windows(2).all(|w| w[0].0 < w[1].0), "in order");
        let sub = read(t, a.iter().find(|f| f.0 == 0x8769).unwrap().3 as usize);
        assert_eq!(sub.iter().find(|f| f.0 == 0x8827).unwrap().3, 250);
        let when = sub.iter().find(|f| f.0 == 0x9003).unwrap().3 as usize;
        assert_eq!(&t[when..when + 19], b"2026:12:25 16:05:09");
        let time = sub.iter().find(|f| f.0 == 0x829a).unwrap().3 as usize;
        assert_eq!(u32::from_le_bytes(t[time..time + 4].try_into().unwrap()), 10_000);
    }

    #[test]
    fn a_raw_file_has_every_pixel_in_its_place() {
        let (w, h) = (8u32, 4u32);
        // Red one, greens a half and a quarter, blue nothing.
        let planes: Vec<f32> = (0..w * h / 4).flat_map(|_| [1.0, 0.5, 0.25, 0.0]).collect();
        let d = dng(&planes, w, h, Bayer::Grbg, &Tuning::of("s5kjns"), [1.6, 1.5], 5000.0, 1, &facts());
        let a = read(&d, 8);
        let of = |tag| a.iter().find(|f| f.0 == tag).unwrap();
        assert!(a.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(of(0x0112).3, 6, "stands upright");
        assert_eq!(of(0x828e).3.to_le_bytes(), [1, 0, 2, 1]);
        let at = of(0x0111).3 as usize;
        assert_eq!(d.len(), at + (w * h * 2) as usize);
        let px = |x: usize, y: usize| u16::from_le_bytes(d[at + (y * 8 + x) * 2..][..2].try_into().unwrap());
        assert_eq!((px(1, 0), px(0, 1)), (65535, 1024));
        assert!((px(0, 0) as i32 - 33280).abs() < 2 && (px(1, 1) as i32 - 17152).abs() < 2);
        assert_eq!(of(0xc741).2 as usize, 4 + 4 * (16 + 76 + GRID * GRID * 4));
    }

    #[test]
    fn a_grey_wall_is_grey_for_other_programs() {
        // What the matrix of the file makes of daylight must look like the neutral of the file.
        let t = Tuning::of("s5kjns");
        let white = t.gains(5000.0);
        let d = dng(&[0.0; 4 * 8], 8, 4, Bayer::Rggb, &t, white, 5000.0, 0, &facts());
        let at = read(&d, 8).iter().find(|f| f.0 == 0xc621).unwrap().3 as usize;
        let m: Vec<f32> = (0..9).map(|i| i32::from_le_bytes(d[at + i * 8..][..4].try_into().unwrap()) as f32 / 10000.0).collect();
        let d65 = [0.9505, 1.0, 1.089];
        let c: Vec<f32> = (0..3).map(|i| (0..3).map(|k| m[i * 3 + k] * d65[k]).sum()).collect();
        assert!((c[0] / c[1] * white[0] - 1.0).abs() < 0.01 && (c[2] / c[1] * white[1] - 1.0).abs() < 0.01, "{c:?}");
    }

    #[test]
    fn folders_and_names() {
        let h = Path::new("/home/a");
        let t = "# x\nXDG_PICTURES_DIR=\"$HOME/Картинки\"\nXDG_VIDEOS_DIR=\"/mnt/v\"\n";
        assert_eq!(folder_of(h, t, "XDG_PICTURES_DIR"), Some("/home/a/Картинки".into()));
        assert_eq!(folder_of(h, t, "XDG_VIDEOS_DIR"), Some("/mnt/v".into()));
        assert_eq!(folder_of(h, "", "XDG_VIDEOS_DIR"), None);
        let d = tempfile::tempdir().unwrap();
        let n = free_name(d.path(), "IMG", [2026, 1, 2, 3, 4, 5], &["jpg", "dng"]);
        assert!(n.ends_with("IMG_20260102_030405"));
        write(&n.with_extension("dng"), b"x").unwrap();
        assert!(free_name(d.path(), "IMG", [2026, 1, 2, 3, 4, 5], &["jpg", "dng"]).ends_with("IMG_20260102_030405_2"));
    }
}
