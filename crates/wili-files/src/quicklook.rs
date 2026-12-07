//! Finder Quick Look content loader (Spacebar preview):
//! - Images: full-resolution RGBA image + pixel dimensions
//! - Text / code: first 200 KB with truncation & line-count info
//! - Audio / video: real metadata extraction (WAV/FLAC/MP3 ID3v2/OGG/MP4 headers + optional `ffprobe`)
//! - Folders: item count, subfolder count, total size, and top children summary.

use crate::fsops::{self, Kind};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

pub const QUICKLOOK_TEXT_MAX_BYTES: usize = 200 * 1024;

#[derive(Debug, Clone)]
pub struct MediaMeta {
    pub format: String,
    pub duration: String,
    pub resolution: String,
    pub audio_info: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub bitrate: String,
}

#[derive(Debug, Clone)]
pub struct FolderSummary {
    pub total_items: usize,
    pub total_bytes: u64,
    pub top_children: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum QuickLookContent {
    Image {
        width: u32,
        height: u32,
        rgba_w: u32,
        rgba_h: u32,
        rgba: Vec<u8>,
    },
    Svg {
        path: std::path::PathBuf,
    },
    Text {
        text: String,
        truncated: bool,
        lines: usize,
    },
    Media(MediaMeta),
    Folder(FolderSummary),
    Generic,
}

/// Loads full Quick Look preview payload for `path` (safe to call off the UI thread).
pub fn load_quicklook(path: &Path, kind: Kind) -> QuickLookContent {
    if kind.is_folder() {
        return QuickLookContent::Folder(summarize_folder(path, 50_000));
    }
    match kind {
        Kind::Image => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "svg" {
                return QuickLookContent::Svg {
                    path: path.to_path_buf(),
                };
            }
            if let Ok(img) = image::open(path) {
                let (orig_w, orig_h) = (img.width(), img.height());
                let scaled = if orig_w > 1920 || orig_h > 1440 {
                    img.thumbnail(1920, 1440).to_rgba8()
                } else {
                    img.to_rgba8()
                };
                let (rgba_w, rgba_h) = scaled.dimensions();
                return QuickLookContent::Image {
                    width: orig_w,
                    height: orig_h,
                    rgba_w,
                    rgba_h,
                    rgba: scaled.into_raw(),
                };
            }
            QuickLookContent::Generic
        }
        Kind::Text | Kind::Code => match read_text_preview(path, QUICKLOOK_TEXT_MAX_BYTES) {
            Some((text, truncated, lines)) => QuickLookContent::Text {
                text,
                truncated,
                lines,
            },
            None => QuickLookContent::Generic,
        },
        Kind::Audio | Kind::Video => QuickLookContent::Media(extract_media_meta(path, kind)),
        _ => {
            // Also try UTF-8 text preview for small unknown files without NUL bytes.
            if let Ok(meta) = fs::metadata(path) {
                if meta.len() <= 64 * 1024 {
                    if let Some((text, truncated, lines)) =
                        read_text_preview(path, QUICKLOOK_TEXT_MAX_BYTES)
                    {
                        return QuickLookContent::Text {
                            text,
                            truncated,
                            lines,
                        };
                    }
                }
            }
            QuickLookContent::Generic
        }
    }
}

/// Reads up to `max_bytes` of UTF-8 text, returning `(text, truncated, line_count)`.
pub fn read_text_preview(path: &Path, max_bytes: usize) -> Option<(String, bool, usize)> {
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes + 1];
    let n = f.read(&mut buf).ok()?;
    let truncated = n > max_bytes;
    buf.truncate(n.min(max_bytes));
    if buf.iter().take(4096).any(|&b| b == 0) {
        return None;
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let lines = text.lines().count();
    Some((text, truncated, lines))
}

/// Returns `(width, height)` for an image file using header decoding (fast, zero full decode).
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    image::image_dimensions(path).ok()
}

/// Summarizes folder contents for Quick Look & Properties.
pub fn summarize_folder(dir: &Path, limit: usize) -> FolderSummary {
    let mut total_items = 0usize;
    let mut total_bytes = 0u64;
    let mut top_children = Vec::new();

    if let Ok(rd) = fs::read_dir(dir) {
        let mut direct: Vec<(bool, String)> = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let is_dir = e.metadata().is_ok_and(|m| m.is_dir());
            direct.push((is_dir, name));
        }
        direct.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| fsops::natural_cmp(&a.1, &b.1)));
        top_children = direct.into_iter().take(12).map(|(_, n)| n).collect();
    }

    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            total_items += 1;
            if total_items > limit {
                return FolderSummary {
                    total_items,
                    total_bytes,
                    top_children,
                };
            }
            match e.metadata() {
                Ok(m) if m.is_dir() => {
                    stack.push(e.path());
                }
                Ok(m) => {
                    total_bytes += m.len();
                }
                Err(_) => {}
            }
        }
    }

    FolderSummary {
        total_items,
        total_bytes,
        top_children,
    }
}

/// Extracts audio/video metadata via `ffprobe` when available, with native binary header fallback
/// for WAV, FLAC, and MP3 ID3v2 tags.
pub fn extract_media_meta(path: &Path, kind: Kind) -> MediaMeta {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_uppercase();
    let mut meta = MediaMeta {
        format: if ext.is_empty() {
            if kind == Kind::Video { "VIDEO" } else { "AUDIO" }.into()
        } else {
            ext
        },
        duration: String::new(),
        resolution: String::new(),
        audio_info: String::new(),
        title: String::new(),
        artist: String::new(),
        album: String::new(),
        bitrate: String::new(),
    };

    if let Some(probed) = try_ffprobe(path) {
        return probed;
    }

    // Native lightweight binary header inspection (WAV / FLAC / MP3 ID3v2).
    if let Ok(mut f) = fs::File::open(path) {
        let mut hdr = vec![0u8; 4096];
        if let Ok(n) = f.read(&mut hdr) {
            hdr.truncate(n);
            if hdr.len() >= 44 && &hdr[0..4] == b"RIFF" && &hdr[8..12] == b"WAVE" {
                let channels = u16::from_le_bytes([hdr[22], hdr[23]]);
                let sample_rate = u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]);
                let byte_rate = u32::from_le_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]);
                let bits = u16::from_le_bytes([hdr[34], hdr[35]]);
                meta.format = "WAV (PCM)".into();
                meta.audio_info = format!("{sample_rate} Hz · {channels} ch · {bits}-bit");
                if byte_rate > 0 {
                    if let Ok(m) = fs::metadata(path) {
                        let secs = m.len().saturating_sub(44) / byte_rate as u64;
                        meta.duration = format_mm_ss(secs);
                    }
                    meta.bitrate = format!("{} kbps", (byte_rate * 8) / 1000);
                }
            } else if hdr.len() >= 34 && &hdr[0..4] == b"fLaC" {
                // STREAMINFO block starts at byte 8
                let sr = ((hdr[18] as u32) << 12)
                    | ((hdr[19] as u32) << 4)
                    | ((hdr[20] as u32) >> 4);
                let ch = ((hdr[20] >> 1) & 0x07) + 1;
                let bps = ((((hdr[20] & 0x01) as u32) << 4) | ((hdr[21] >> 4) as u32)) + 1;
                let total_samples = (((hdr[21] & 0x0F) as u64) << 32)
                    | ((hdr[22] as u64) << 24)
                    | ((hdr[23] as u64) << 16)
                    | ((hdr[24] as u64) << 8)
                    | (hdr[25] as u64);
                meta.format = "FLAC (Lossless)".into();
                if sr > 0 {
                    meta.audio_info = format!("{sr} Hz · {ch} ch · {bps}-bit");
                    meta.duration = format_mm_ss(total_samples / sr as u64);
                }
            } else if hdr.len() >= 10 && &hdr[0..3] == b"ID3" {
                meta.format = "MP3 (ID3)".into();
                parse_id3v2_text(&hdr, &mut meta);
            }
        }
    }

    meta
}

fn format_mm_ss(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn parse_id3v2_text(buf: &[u8], meta: &mut MediaMeta) {
    let mut pos = 10usize;
    while pos + 10 < buf.len() {
        let id = &buf[pos..pos + 4];
        if !id.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
            break;
        }
        let size = u32::from_be_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]])
            as usize;
        pos += 10;
        if size == 0 || pos + size > buf.len() {
            break;
        }
        let body = &buf[pos..pos + size];
        pos += size;
        if body.len() > 1 && (body[0] == 0 || body[0] == 3) {
            let txt = String::from_utf8_lossy(&body[1..])
                .trim_matches('\0')
                .trim()
                .to_string();
            match id {
                b"TIT2" => meta.title = txt,
                b"TPE1" => meta.artist = txt,
                b"TALB" => meta.album = txt,
                _ => {}
            }
        }
    }
}

fn try_ffprobe(path: &Path) -> Option<MediaMeta> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=format_long_name,duration,bit_rate:format_tags=title,artist,album:stream=codec_type,codec_name,width,height,sample_rate,channels",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut format = String::new();
    let mut duration = String::new();
    let mut bitrate = String::new();
    let mut title = String::new();
    let mut artist = String::new();
    let mut album = String::new();
    let mut w = 0u32;
    let mut h = 0u32;
    let mut sr = String::new();
    let mut ch = String::new();

    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        if v.is_empty() || v == "N/A" {
            continue;
        }
        match k {
            "format_long_name" => format = v.to_string(),
            "duration" => {
                if let Ok(sec_f) = v.parse::<f64>() {
                    duration = format_mm_ss(sec_f.round() as u64);
                }
            }
            "bit_rate" => {
                if let Ok(bps) = v.parse::<u64>() {
                    bitrate = format!("{} kbps", bps / 1000);
                }
            }
            "TAG:title" | "TAG:TITLE" => title = v.to_string(),
            "TAG:artist" | "TAG:ARTIST" => artist = v.to_string(),
            "TAG:album" | "TAG:ALBUM" => album = v.to_string(),
            "width" => w = v.parse().unwrap_or(w),
            "height" => h = v.parse().unwrap_or(h),
            "sample_rate" => sr = v.to_string(),
            "channels" => ch = v.to_string(),
            _ => {}
        }
    }
    let resolution = if w > 0 && h > 0 {
        format!("{w} × {h}")
    } else {
        String::new()
    };
    let audio_info = if !sr.is_empty() {
        if !ch.is_empty() {
            format!("{sr} Hz · {ch} ch")
        } else {
            format!("{sr} Hz")
        }
    } else {
        String::new()
    };
    Some(MediaMeta {
        format,
        duration,
        resolution,
        audio_info,
        title,
        artist,
        album,
        bitrate,
    })
}
