//! Background thumbnail generator and freedesktop.org thumbnail cache
//! (`~/.cache/thumbnails/normal/` & `large/`).
//!
//! Supports images (PNG/JPEG/WebP/GIF/BMP/SVG), text/code (rendered miniature page
//! of the first lines), video (via `ffmpegthumbnailer`/`ffmpeg` when installed),
//! and PDF (via `pdftoppm` or `pdftocairo`).

use crate::fsops::Kind;
use crate::xbel::path_to_file_uri;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Images larger than this are skipped to keep memory bounded.
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const THUMB_DIM: u32 = 256;

#[derive(Debug, Clone)]
pub enum ThumbPayload {
    Rgba { width: u32, height: u32, data: Vec<u8> },
    Svg(PathBuf),
}

/// Default freedesktop thumbnail cache base (`~/.cache/thumbnails`).
pub fn default_cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("thumbnails");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".cache/thumbnails");
    }
    std::env::temp_dir().join("favor-files-thumbnails")
}

/// Returns the freedesktop thumbnail cache path (`large/<md5>.png`) for a file.
pub fn cache_path(cache_base: &Path, file_path: &Path) -> (String, PathBuf) {
    let canonical = fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    let uri = path_to_file_uri(&canonical);
    let hash = md5_hex(uri.as_bytes());
    (uri, cache_base.join("large").join(format!("{hash}.png")))
}

/// Also checks the 128px `normal` cache written by other apps (e.g. Nautilus).
fn normal_cache_path(cache_base: &Path, uri: &str) -> PathBuf {
    cache_base
        .join("normal")
        .join(format!("{}.png", md5_hex(uri.as_bytes())))
}

fn mtime_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Loads or generates a thumbnail for `path`, reading/writing the freedesktop cache.
pub fn load_or_generate(cache_base: &Path, path: &Path, kind: Kind) -> Option<ThumbPayload> {
    // 1. User custom icon override (applies to files, folders, shortcuts, and .desktop launchers).
    if let Some(custom_payload) = load_custom_icon_override(path) {
        return Some(custom_payload);
    }

    if kind.is_folder() {
        return None;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if kind == Kind::Image && ext == "svg" {
        return Some(ThumbPayload::Svg(path.to_path_buf()));
    }
    if kind == Kind::Program && ext == "desktop" {
        return generate_desktop_thumb(path);
    }

    let src_mtime = mtime_secs(path);
    let (uri, large_path) = cache_path(cache_base, path);

    for candidate in [&large_path, &normal_cache_path(cache_base, &uri)] {
        if let Some(rgba) = try_read_cached(candidate, src_mtime) {
            return Some(rgba);
        }
    }

    let generated = match kind {
        Kind::Image => generate_image_thumb(path),
        Kind::Text | Kind::Code => generate_text_thumb(path, kind == Kind::Code),
        Kind::Video => generate_video_thumb(path),
        Kind::Pdf => generate_pdf_thumb(path),
        Kind::Program | Kind::Shortcut => generate_program_thumb(path, &ext),
        _ => None,
    }?;

    if let ThumbPayload::Rgba {
        width,
        height,
        ref data,
    } = generated
    {
        let _ = write_cached_png(&large_path, width, height, data, &uri, src_mtime);
    }

    Some(generated)
}

fn load_custom_icon_override(path: &Path) -> Option<ThumbPayload> {
    let root = favor_config::favor_root();
    let overrides = crate::icons::cached_icon_overrides(&root);
    if overrides.overrides.is_empty() {
        return None;
    }
    let key = crate::icons::icon_key_for_file(path);
    let custom = overrides.get(&key)?;
    let custom_path = Path::new(custom);
    if !custom_path.is_file() {
        return None;
    }
    load_icon_file_as_payload(custom_path)
}

fn load_icon_file_as_payload(icon_path: &Path) -> Option<ThumbPayload> {
    let ext = icon_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "svg" {
        return Some(ThumbPayload::Svg(icon_path.to_path_buf()));
    }
    if ext == "ico" {
        let bytes = fs::read(icon_path).ok()?;
        let png = crate::icons::ico_bytes_to_png(&bytes)?;
        let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
        let rgba = img.thumbnail(THUMB_DIM, THUMB_DIM).to_rgba8();
        let (width, height) = rgba.dimensions();
        return Some(ThumbPayload::Rgba {
            width,
            height,
            data: rgba.into_raw(),
        });
    }
    generate_image_thumb(icon_path)
}

fn generate_desktop_thumb(path: &Path) -> Option<ThumbPayload> {
    let sc = crate::apps::parse_desktop_shortcut(path, "en")?;
    let dirs = crate::icons::default_data_dirs(None);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let overrides = crate::icons::cached_icon_overrides(&favor_config::favor_root());
    let icon_path = crate::icons::resolve_icon_with_override(&overrides, &dirs, stem, &sc.icon)?;
    load_icon_file_as_payload(&icon_path)
}

fn generate_program_thumb(path: &Path, ext: &str) -> Option<ThumbPayload> {
    match ext {
        "exe" | "scr" => {
            let png = crate::icons::extract_pe_best_png(path)?;
            let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
            let rgba = img.thumbnail(THUMB_DIM, THUMB_DIM).to_rgba8();
            let (width, height) = rgba.dimensions();
            Some(ThumbPayload::Rgba {
                width,
                height,
                data: rgba.into_raw(),
            })
        }
        "lnk" => {
            let bytes = fs::read(path).ok()?;
            let lnk = favor_sysroot::parse_lnk(&bytes)?;
            let sys = favor_sysroot::WinSysroot::new(favor_config::favor_root(), "User");
            let (icon_src, _) = sys.resolve_lnk_icon(path, &lnk)?;
            let src_ext = icon_src
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if src_ext == "ico" || src_ext == "png" || src_ext == "svg" {
                load_icon_file_as_payload(&icon_src)
            } else {
                let png = crate::icons::extract_pe_best_png(&icon_src)?;
                let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
                let rgba = img.thumbnail(THUMB_DIM, THUMB_DIM).to_rgba8();
                let (width, height) = rgba.dimensions();
                Some(ThumbPayload::Rgba {
                    width,
                    height,
                    data: rgba.into_raw(),
                })
            }
        }
        _ => None,
    }
}

fn try_read_cached(cache_file: &Path, src_mtime: u64) -> Option<ThumbPayload> {
    let bytes = fs::read(cache_file).ok()?;
    if src_mtime > 0 {
        if let Some(cached_mtime) = read_png_text_chunk(&bytes, "Thumb::MTime")
            .and_then(|s| s.parse::<u64>().ok())
        {
            if cached_mtime != src_mtime {
                return None;
            }
        } else {
            let cache_mtime = mtime_secs(cache_file);
            if cache_mtime < src_mtime {
                return None;
            }
        }
    }
    let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(ThumbPayload::Rgba {
        width,
        height,
        data: rgba.into_raw(),
    })
}

fn generate_image_thumb(path: &Path) -> Option<ThumbPayload> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let img = image::open(path).ok()?;
    let thumb = img.thumbnail(THUMB_DIM, THUMB_DIM).to_rgba8();
    let (width, height) = thumb.dimensions();
    Some(ThumbPayload::Rgba {
        width,
        height,
        data: thumb.into_raw(),
    })
}

fn generate_video_thumb(path: &Path) -> Option<ThumbPayload> {
    let tmp = std::env::temp_dir().join(format!(
        "favor-vthumb-{}-{}.png",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let ok = crate::unpriv::as_session_user(&mut std::process::Command::new("ffmpegthumbnailer"))
        .arg("-i")
        .arg(path)
        .arg("-o")
        .arg(&tmp)
        .arg("-s")
        .arg(THUMB_DIM.to_string())
        .arg("-f")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());

    let ok = ok
        || crate::unpriv::as_session_user(&mut std::process::Command::new("ffmpeg"))
            .args(["-y", "-loglevel", "error", "-ss", "00:00:01", "-i"])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                &format!("scale={THUMB_DIM}:-1"),
            ])
            .arg(&tmp)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());

    if !ok {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    let res = image::open(&tmp).ok().map(|img| {
        let rgba = img.thumbnail(THUMB_DIM, THUMB_DIM).to_rgba8();
        let (width, height) = rgba.dimensions();
        ThumbPayload::Rgba {
            width,
            height,
            data: rgba.into_raw(),
        }
    });
    let _ = fs::remove_file(&tmp);
    res
}

fn generate_pdf_thumb(path: &Path) -> Option<ThumbPayload> {
    let prefix = std::env::temp_dir().join(format!(
        "favor-pdfthumb-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    // pdftoppm, or pdftocairo (same options; the one the system ships for the PDF viewer).
    let ok = ["pdftoppm", "pdftocairo"].iter().any(|tool| {
        crate::unpriv::as_session_user(&mut std::process::Command::new(tool))
            .args(["-png", "-f", "1", "-l", "1", "-scale-to", "256", "-singlefile"])
            .arg(path)
            .arg(&prefix)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    });
    let out_png = prefix.with_extension("png");
    if !ok {
        let _ = fs::remove_file(&out_png);
        return None;
    }
    let res = image::open(&out_png).ok().map(|img| {
        let rgba = img.thumbnail(THUMB_DIM, THUMB_DIM).to_rgba8();
        let (width, height) = rgba.dimensions();
        ThumbPayload::Rgba {
            width,
            height,
            data: rgba.into_raw(),
        }
    });
    let _ = fs::remove_file(&out_png);
    res
}

/// Renders a miniature document preview thumbnail showing the first lines of a text/code file.
pub fn generate_text_thumb(path: &Path, is_code: bool) -> Option<ThumbPayload> {
    use std::io::Read;
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 2048];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);

    let (w, h) = (160u32, 200u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let bg = if is_code {
        [24u8, 32, 52, 255]
    } else {
        [248u8, 250, 252, 255]
    };
    let border = if is_code {
        [56u8, 72, 108, 255]
    } else {
        [203u8, 213, 225, 255]
    };
    let fold_bg = if is_code {
        [38u8, 51, 82, 255]
    } else {
        [226u8, 232, 240, 255]
    };

    let set_px = |buf: &mut [u8], x: u32, y: u32, c: [u8; 4]| {
        if x < w && y < h {
            let idx = ((y * w + x) * 4) as usize;
            buf[idx..idx + 4].copy_from_slice(&c);
        }
    };

    let fold = 26u32;
    for y in 0..h {
        for x in 0..w {
            if x >= w - fold && y < fold && (x - (w - fold)) > y {
                continue;
            }
            let is_border = x == 0 || y == 0 || x == w - 1 || y == h - 1;
            let in_fold = x >= w - fold && y < fold;
            let c = if is_border {
                border
            } else if in_fold {
                fold_bg
            } else {
                bg
            };
            set_px(&mut rgba, x, y, c);
        }
    }

    let mut y = 16u32;
    for (line_idx, raw_line) in text.lines().take(16).enumerate() {
        let mut x = 14u32;
        let is_heading = raw_line.trim_start().starts_with('#');
        let is_comment =
            raw_line.trim_start().starts_with("//") || raw_line.trim_start().starts_with('#');
        let ink = if is_code {
            if is_comment {
                [107u8, 138, 168, 255]
            } else if line_idx == 0 {
                [56u8, 189, 248, 255]
            } else {
                [214u8, 226, 244, 255]
            }
        } else if is_heading || line_idx == 0 {
            [15u8, 23, 42, 255]
        } else {
            [71u8, 85, 105, 255]
        };
        let max_x = if y < fold + 4 { w - fold - 8 } else { w - 14 };
        for ch in raw_line.chars().take(34) {
            if x + 4 > max_x {
                break;
            }
            if ch == ' ' {
                x += 3;
                continue;
            }
            if ch == '\t' {
                x += 8;
                continue;
            }
            draw_mini_glyph(
                &mut Canvas {
                    buf: &mut rgba,
                    w,
                    h,
                },
                x,
                y,
                ch,
                ink,
                is_heading,
            );
            x += 4;
        }
        y += 10;
        if y + 6 >= h - 10 {
            break;
        }
    }

    Some(ThumbPayload::Rgba {
        width: w,
        height: h,
        data: rgba,
    })
}

struct Canvas<'a> {
    buf: &'a mut [u8],
    w: u32,
    h: u32,
}

fn draw_mini_glyph(
    canvas: &mut Canvas<'_>,
    x: u32,
    y: u32,
    ch: char,
    ink: [u8; 4],
    bold: bool,
) {
    let (w, h) = (canvas.w, canvas.h);
    let buf = &mut *canvas.buf;
    let bits: u16 = match ch.to_ascii_uppercase() {
        'A' => 0b010_101_111_101_101,
        'B' => 0b110_101_110_101_110,
        'C' => 0b011_100_100_100_011,
        'D' => 0b110_101_101_101_110,
        'E' => 0b111_100_110_100_111,
        'F' => 0b111_100_110_100_100,
        'G' => 0b011_100_101_101_011,
        'H' => 0b101_101_111_101_101,
        'I' => 0b111_010_010_010_111,
        'L' => 0b100_100_100_100_111,
        'M' => 0b101_111_111_101_101,
        'N' => 0b110_101_101_101_101,
        'O' | '0' => 0b010_101_101_101_010,
        'P' => 0b110_101_110_100_100,
        'R' => 0b110_101_110_101_101,
        'S' => 0b011_100_010_001_110,
        'T' => 0b111_010_010_010_010,
        'U' => 0b101_101_101_101_111,
        'V' => 0b101_101_101_101_010,
        'W' => 0b101_101_111_111_101,
        '1' => 0b010_110_010_010_111,
        '2' => 0b110_001_010_100_111,
        '3' => 0b110_001_010_001_110,
        '-' | '_' => 0b000_000_111_000_000,
        '.' | ',' => 0b000_000_000_000_010,
        ':' | ';' => 0b000_010_000_010_000,
        '/' => 0b001_001_010_100_100,
        '#' => 0b101_111_101_111_101,
        _ if ch.is_alphabetic() => 0b010_111_101_111_101,
        _ => 0b000_111_101_111_000,
    };
    for row in 0..5u32 {
        for col in 0..3u32 {
            let shift = 14 - (row * 3 + col);
            if (bits >> shift) & 1 != 0 {
                let px = x + col;
                let py = y + row;
                if px < w && py < h {
                    let idx = ((py * w + px) * 4) as usize;
                    buf[idx..idx + 4].copy_from_slice(&ink);
                    if bold && px + 1 < w {
                        let idx2 = ((py * w + px + 1) * 4) as usize;
                        buf[idx2..idx2 + 4].copy_from_slice(&ink);
                    }
                }
            }
        }
    }
}

/// Reads the first `max_bytes` of a text/code file for preview panes (Gallery / Columns).
pub fn read_text_snippet(path: &Path, max_bytes: usize) -> Option<String> {
    use std::io::Read;
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

// ---------- Background worker pool ----------

struct ThumbJob {
    path: PathBuf,
    kind: Kind,
    gen: u64,
}

struct PoolInner {
    queue: VecDeque<ThumbJob>,
    in_flight: HashSet<PathBuf>,
    shutdown: bool,
}

pub struct ThumbPool {
    inner: Arc<(Mutex<PoolInner>, Condvar)>,
    gen: Arc<AtomicU64>,
    _workers: Vec<std::thread::JoinHandle<()>>,
}

impl ThumbPool {
    pub fn new<F>(cache_base: PathBuf, on_ready: F) -> Self
    where
        F: Fn(u64, PathBuf, ThumbPayload) + Send + Sync + 'static,
    {
        let inner = Arc::new((
            Mutex::new(PoolInner {
                queue: VecDeque::new(),
                in_flight: HashSet::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let gen = Arc::new(AtomicU64::new(1));
        let cb = Arc::new(on_ready);

        let mut workers = Vec::new();
        for _ in 0..2 {
            let inner = inner.clone();
            let gen = gen.clone();
            let cache_base = cache_base.clone();
            let cb = cb.clone();
            workers.push(std::thread::spawn(move || loop {
                let job = {
                    let (lock, cv) = &*inner;
                    let Ok(mut guard) = lock.lock() else { return };
                    while guard.queue.is_empty() && !guard.shutdown {
                        guard = match cv.wait(guard) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                    if guard.shutdown {
                        return;
                    }
                    guard.queue.pop_front()
                };
                let Some(job) = job else { continue };
                if job.gen != gen.load(Ordering::Relaxed) {
                    if let Ok(mut guard) = inner.0.lock() {
                        guard.in_flight.remove(&job.path);
                    }
                    continue;
                }
                if let Some(payload) = load_or_generate(&cache_base, &job.path, job.kind) {
                    if job.gen == gen.load(Ordering::Relaxed) {
                        cb(job.gen, job.path.clone(), payload);
                    }
                }
                if let Ok(mut guard) = inner.0.lock() {
                    guard.in_flight.remove(&job.path);
                }
            }));
        }

        Self {
            inner,
            gen,
            _workers: workers,
        }
    }

    /// Cancels all queued thumbnails from previous directories and advances generation.
    pub fn reset_generation(&self) -> u64 {
        let next = self.gen.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut guard) = self.inner.0.lock() {
            guard.queue.clear();
            guard.in_flight.clear();
        }
        next
    }

    pub fn current_generation(&self) -> u64 {
        self.gen.load(Ordering::Relaxed)
    }

    pub fn request(&self, path: PathBuf, kind: Kind) {
        if !matches!(
            kind,
            Kind::Image | Kind::Video | Kind::Pdf | Kind::Text | Kind::Code | Kind::Program | Kind::Shortcut
        ) {
            return;
        }
        let gen = self.gen.load(Ordering::Relaxed);
        let (lock, cv) = &*self.inner;
        if let Ok(mut guard) = lock.lock() {
            if !guard.in_flight.insert(path.clone()) {
                return;
            }
            if guard.queue.len() > 256 {
                if let Some(old) = guard.queue.pop_back() {
                    guard.in_flight.remove(&old.path);
                }
            }
            guard.queue.push_front(ThumbJob { path, kind, gen });
            cv.notify_one();
        }
    }
}

impl Drop for ThumbPool {
    fn drop(&mut self) {
        let (lock, cv) = &*self.inner;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            guard.queue.clear();
            cv.notify_all();
        }
    }
}

// ---------- PNG tEXt metadata & CRC32 ----------

fn write_cached_png(
    dest: &Path,
    width: u32,
    height: u32,
    rgba: &[u8],
    uri: &str,
    mtime: u64,
) -> Option<()> {
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec())?;
    let mut raw_png = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut raw_png), image::ImageFormat::Png)
        .ok()?;
    let tagged = insert_png_text_chunks(
        &raw_png,
        &[
            ("Thumb::URI", uri),
            ("Thumb::MTime", &mtime.to_string()),
            ("Software", "FavorOS Files"),
        ],
    )?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    let tmp = dest.with_extension(format!("png.tmp.{}", std::process::id()));
    fs::write(&tmp, tagged).ok()?;
    let _ = fs::rename(&tmp, dest);
    Some(())
}

fn insert_png_text_chunks(png: &[u8], entries: &[(&str, &str)]) -> Option<Vec<u8>> {
    const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if png.len() < 33 || png[..8] != SIG {
        return None;
    }
    let ihdr_len = u32::from_be_bytes([png[8], png[9], png[10], png[11]]) as usize;
    let insert_at = 8 + 4 + 4 + ihdr_len + 4;
    if insert_at > png.len() {
        return None;
    }
    let mut out = Vec::with_capacity(png.len() + 256);
    out.extend_from_slice(&png[..insert_at]);
    for (k, v) in entries {
        let mut payload = Vec::with_capacity(k.len() + 1 + v.len());
        payload.extend_from_slice(k.as_bytes());
        payload.push(0);
        payload.extend_from_slice(v.as_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(b"tEXt");
        out.extend_from_slice(&payload);
        let mut crc_input = Vec::with_capacity(4 + payload.len());
        crc_input.extend_from_slice(b"tEXt");
        crc_input.extend_from_slice(&payload);
        out.extend_from_slice(&crc32_ieee(&crc_input).to_be_bytes());
    }
    out.extend_from_slice(&png[insert_at..]);
    Some(out)
}

pub fn read_png_text_chunk(png: &[u8], key: &str) -> Option<String> {
    const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if png.len() < 8 || png[..8] != SIG {
        return None;
    }
    let mut i = 8usize;
    while i + 12 <= png.len() {
        let len = u32::from_be_bytes([png[i], png[i + 1], png[i + 2], png[i + 3]]) as usize;
        let ctype = &png[i + 4..i + 8];
        let data_start = i + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end + 4 > png.len() {
            break;
        }
        if ctype == b"tEXt" {
            let data = &png[data_start..data_end];
            if let Some(nul) = data.iter().position(|&b| b == 0) {
                if &data[..nul] == key.as_bytes() {
                    return Some(String::from_utf8_lossy(&data[nul + 1..]).into_owned());
                }
            }
        }
        if ctype == b"IDAT" || ctype == b"IEND" {
            break;
        }
        i = data_end + 4;
    }
    None
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

// ---------- Pure-Rust RFC 1321 MD5 ----------

pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
        5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x6745_2301u32,
        0xefcd_ab89u32,
        0x98ba_dcfeu32,
        0x1032_5476u32,
    );

    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    let mut out = String::with_capacity(32);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
    }

    #[test]
    fn freedesktop_cache_roundtrip_and_text_thumb() {
        let dir =
            std::env::temp_dir().join(format!("favor-fileops-thumbs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cache = dir.join("cache");
        let txt = dir.join("notes.txt");
        fs::write(&txt, "# FavorOS\nHello world\nSecond line").unwrap();

        let p1 = load_or_generate(&cache, &txt, Kind::Text).expect("text thumb");
        assert!(matches!(p1, ThumbPayload::Rgba { width: 160, height: 200, .. }));

        let (uri, cached) = cache_path(&cache, &txt);
        assert!(cached.exists());
        let png_bytes = fs::read(&cached).unwrap();
        assert_eq!(
            read_png_text_chunk(&png_bytes, "Thumb::URI").as_deref(),
            Some(uri.as_str())
        );
        assert!(read_png_text_chunk(&png_bytes, "Thumb::MTime").is_some());

        let p2 = load_or_generate(&cache, &txt, Kind::Text).expect("cached thumb");
        assert!(matches!(p2, ThumbPayload::Rgba { width: 160, height: 200, .. }));

        let _ = fs::remove_dir_all(&dir);
    }
}
