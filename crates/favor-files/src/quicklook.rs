//! Finder Quick Look content loader (Spacebar preview):
//! - Images: full-resolution RGBA image + pixel dimensions
//! - Text / code: first 200 KB with truncation & line-count info
//! - Audio / video: real metadata extraction (WAV/FLAC/MP3 ID3v2/OGG/MP4 headers + optional `ffprobe`)
//! - Folders: item count, subfolder count, total size, and top children summary.

use crate::fsops::{self, Kind};
use std::fs;
use std::io::{BufRead, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const QUICKLOOK_TEXT_MAX_BYTES: usize = 200 * 1024;
const MAX_PREVIEW_PIXELS: u64 = 100_000_000;
/// A line longer than this is cut in the preview: one huge line would stall the text widget.
const MAX_PREVIEW_LINE_CHARS: usize = 2000;
/// Names of an archive shown in the list.
const ARCHIVE_NAMES_SHOWN: usize = 24;
/// Most entries of a tar listing that are read before it is called "more".
const TAR_LISTING_LIMIT: usize = 20_000;
const ZIP_DIRECTORY_MAX: u64 = 32 * 1024 * 1024;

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
    /// The count stopped at the limit: there are more.
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct ArchiveSummary {
    pub format: String,
    pub total_entries: usize,
    pub total_uncompressed_bytes: u64,
    pub entries: Vec<String>,
    /// The listing was read only up to a limit: the numbers are "at least".
    pub truncated: bool,
    /// The contents could not be listed (only the format is known).
    pub contents_unknown: bool,
}

#[derive(Debug, Clone)]
pub struct PdfSummary {
    pub version: String,
    /// 0 = not known.
    pub pages: usize,
    pub title: String,
    pub author: String,
    /// First page as PNG bytes, when `pdftocairo` is installed and could draw it.
    pub first_page: Option<Vec<u8>>,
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
    Archive(ArchiveSummary),
    Pdf(PdfSummary),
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
            // A few bytes can claim a gigantic picture: look at the header first.
            if image_dimensions(path).is_some_and(|(w, h)| w as u64 * h as u64 > MAX_PREVIEW_PIXELS) {
                return QuickLookContent::Generic;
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
        Kind::Archive => inspect_archive(path)
            .map(QuickLookContent::Archive)
            .unwrap_or(QuickLookContent::Generic),
        _ => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "pdf" {
                if let Some(pdf) = inspect_pdf(path) {
                    return QuickLookContent::Pdf(pdf);
                }
            }
            if matches!(ext.as_str(), "zip" | "tar" | "gz" | "tgz" | "xz" | "7z" | "rar" | "bz2" | "zst") {
                if let Some(arc) = inspect_archive(path) {
                    return QuickLookContent::Archive(arc);
                }
            }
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

/// Reads up to `max_bytes` of text, returning `(text, truncated, line_count)`. Understands UTF-8
/// (with or without BOM) and UTF-16 with BOM; anything with NUL bytes is binary.
pub fn read_text_preview(path: &Path, max_bytes: usize) -> Option<(String, bool, usize)> {
    let f = fs::File::open(path).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    f.take(max_bytes as u64 + 1).read_to_end(&mut buf).ok()?;
    let truncated = buf.len() > max_bytes;
    buf.truncate(max_bytes);
    let text = decode_preview_text(&buf, truncated)?;
    let lines = text.lines().count();
    Some((text, truncated, lines))
}

fn decode_preview_text(buf: &[u8], cut_at_end: bool) -> Option<String> {
    let raw = if buf.starts_with(&[0xFF, 0xFE]) || buf.starts_with(&[0xFE, 0xFF]) {
        let be = buf[0] == 0xFE;
        let units: Vec<u16> = buf[2..]
            .chunks_exact(2)
            .map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
            .collect();
        char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect::<String>()
    } else {
        if buf.iter().take(4096).any(|&b| b == 0) {
            return None;
        }
        let body = buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(buf);
        match std::str::from_utf8(body) {
            Ok(t) => t.to_string(),
            // The cut fell inside a character: drop its start instead of showing a replacement mark.
            Err(e) if cut_at_end && e.error_len().is_none() => String::from_utf8_lossy(&body[..e.valid_up_to()]).into_owned(),
            Err(_) => String::from_utf8_lossy(body).into_owned(),
        }
    };
    Some(clean_preview_text(&raw))
}

/// Control characters (terminal escapes among them) do not belong in a preview; very long lines are cut.
fn clean_preview_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut n = 0usize;
        for c in line.chars() {
            if n >= MAX_PREVIEW_LINE_CHARS {
                out.push('…');
                break;
            }
            out.push(if c == '\t' || !c.is_control() { c } else { '·' });
            n += 1;
        }
        out.push('\n');
    }
    out.pop();
    out
}

/// A name from an archive or a file's metadata as one safe line: no control characters, bounded.
pub fn clean_name(raw: &str) -> String {
    let mut s: String = raw.chars().take(200).map(|c| if c.is_control() { '?' } else { c }).collect();
    if raw.chars().count() > 200 {
        s.push('…');
    }
    s
}

/// Runs a program with a time limit and a cap on what is read from it; `None` if it failed,
/// did not start or did not finish in time.
fn run_limited(cmd: &mut Command, secs: u64, max_out: u64) -> Option<Vec<u8>> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.take(max_out).read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(secs);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let buf = reader.join().unwrap_or_default();
    ok.then_some(buf)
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
        top_children = direct.into_iter().take(12).map(|(_, n)| clean_name(&n)).collect();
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
                    total_items: total_items - 1,
                    total_bytes,
                    top_children,
                    truncated: true,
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
        truncated: false,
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
                b"TIT2" => meta.title = clean_name(&txt),
                b"TPE1" => meta.artist = clean_name(&txt),
                b"TALB" => meta.album = clean_name(&txt),
                _ => {}
            }
        }
    }
}

fn try_ffprobe(path: &Path) -> Option<MediaMeta> {
    let out = run_limited(Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=format_long_name,duration,bit_rate:format_tags=title,artist,album:stream=codec_type,codec_name,width,height,sample_rate,channels",
            "-of",
            "default=noprint_wrappers=1",
            "-i",
        ])
        .arg(absolute(path)), 10, 256 * 1024)?;
    let text = String::from_utf8_lossy(&out);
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
            "TAG:title" | "TAG:TITLE" => title = clean_name(v),
            "TAG:artist" | "TAG:ARTIST" => artist = clean_name(v),
            "TAG:album" | "TAG:ALBUM" => album = clean_name(v),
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

/// Lists a ZIP natively (central directory, read from the end of the file, never the whole file)
/// or a tar family archive through `tar`, stopping at a limit. Other formats: the format only.
pub fn inspect_archive(path: &Path) -> Option<ArchiveSummary> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut magic = [0u8; 6];
    let n = fs::File::open(path).and_then(|mut f| f.read(&mut magic)).ok()?;
    let magic = &magic[..n];
    if magic.starts_with(b"PK\x03\x04") || magic.starts_with(b"PK\x05\x06") {
        if let Some(zip) = inspect_zip_native(path) {
            return Some(zip);
        }
    }
    let unlisted = |format: &str| ArchiveSummary {
        format: format.into(),
        total_entries: 0,
        total_uncompressed_bytes: 0,
        entries: Vec::new(),
        truncated: false,
        contents_unknown: true,
    };
    if magic.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some(unlisted("7-Zip"));
    }
    if magic.starts_with(b"Rar!\x1A\x07") {
        return Some(unlisted("RAR"));
    }
    if matches!(ext.as_str(), "tar" | "gz" | "tgz" | "xz" | "zst" | "bz2" | "txz" | "tbz2") {
        return inspect_tar(path, &ext);
    }
    None
}

/// `tar -tf`, read line by line: a huge or hostile archive cannot fill the memory or hold the window.
fn inspect_tar(path: &Path, ext: &str) -> Option<ArchiveSummary> {
    let mut child = Command::new("tar")
        .arg("-tf")
        .arg(absolute(path))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let out = child.stdout.take()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut reader = std::io::BufReader::new(out);
    let mut entries = Vec::new();
    let mut count = 0usize;
    let mut truncated = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        // A name is at most a few KiB; `take` keeps a hostile endless line from growing the buffer.
        match (&mut reader).take(8192).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.is_empty() {
            continue;
        }
        count += 1;
        if entries.len() < ARCHIVE_NAMES_SHOWN {
            entries.push(clean_name(&String::from_utf8_lossy(&line)));
        }
        if count >= TAR_LISTING_LIMIT || Instant::now() > deadline {
            truncated = true;
            break;
        }
    }
    let status_ok = if truncated {
        let _ = child.kill();
        let _ = child.wait();
        true
    } else {
        child.wait().is_ok_and(|s| s.success())
    };
    if !status_ok || count == 0 {
        return None;
    }
    Some(ArchiveSummary {
        format: format!("TAR ({})", ext.to_ascii_uppercase()),
        total_entries: count,
        total_uncompressed_bytes: 0,
        entries,
        truncated,
        contents_unknown: false,
    })
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn le64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// ZIP directory without reading the whole file; understands ZIP64. Every read is bounds-checked:
/// the file may be anything.
fn inspect_zip_native(path: &Path) -> Option<ArchiveSummary> {
    use std::io::{Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 22 {
        return None;
    }
    // End of central directory (PK\x05\x06): in the last 64 KiB + 22 bytes.
    let tail_len = len.min(65_557);
    f.seek(SeekFrom::Start(len - tail_len)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let eocd = (0..=tail.len().checked_sub(22)?).rev().find(|&i| &tail[i..i + 4] == b"PK\x05\x06")?;
    let mut total_entries = le16(&tail, eocd + 10)? as u64;
    let mut cd_size = le32(&tail, eocd + 12)? as u64;
    let mut cd_offset = le32(&tail, eocd + 16)? as u64;
    if (total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF) && eocd >= 20 && &tail[eocd - 20..eocd - 16] == b"PK\x06\x07" {
        let z64_at = le64(&tail, eocd - 12)?;
        let mut rec = [0u8; 56];
        f.seek(SeekFrom::Start(z64_at)).ok()?;
        f.read_exact(&mut rec).ok()?;
        if &rec[0..4] == b"PK\x06\x06" {
            total_entries = le64(&rec, 32)?;
            cd_size = le64(&rec, 40)?;
            cd_offset = le64(&rec, 48)?;
        }
    }
    if cd_offset >= len || cd_offset.checked_add(cd_size)? > len {
        return None;
    }
    let read_len = cd_size.min(ZIP_DIRECTORY_MAX);
    f.seek(SeekFrom::Start(cd_offset)).ok()?;
    let mut cd = vec![0u8; read_len as usize];
    f.read_exact(&mut cd).ok()?;

    let mut entries = Vec::new();
    let mut seen = 0u64;
    let mut total_uncompressed = 0u64;
    let mut pos = 0usize;
    while cd.get(pos..pos + 4) == Some(b"PK\x01\x02") {
        let mut uncomp = le32(&cd, pos + 24)? as u64;
        let name_len = le16(&cd, pos + 28)? as usize;
        let extra_len = le16(&cd, pos + 30)? as usize;
        let comment_len = le16(&cd, pos + 32)? as usize;
        let name_at = pos + 46;
        let Some(name_bytes) = cd.get(name_at..name_at + name_len) else { break };
        if uncomp == 0xFFFF_FFFF {
            // ZIP64 extra field (id 1): the real size is its first value.
            let mut e = name_at + name_len;
            let extra_end = (e + extra_len).min(cd.len());
            while e + 4 <= extra_end {
                let (id, sz) = (le16(&cd, e)?, le16(&cd, e + 2)? as usize);
                if id == 1 {
                    if let Some(v) = le64(&cd, e + 4) {
                        uncomp = v;
                    }
                    break;
                }
                e += 4 + sz;
            }
        }
        total_uncompressed = total_uncompressed.saturating_add(uncomp);
        seen += 1;
        if entries.len() < ARCHIVE_NAMES_SHOWN {
            // Names are UTF-8 or the writer's code page; the latter shows with replacement marks.
                entries.push(clean_name(&String::from_utf8_lossy(name_bytes)));
        }
        pos = name_at + name_len + extra_len + comment_len;
    }
    let truncated = cd_size > read_len;
    Some(ArchiveSummary {
        format: "ZIP".into(),
        total_entries: (total_entries.max(seen)).min(usize::MAX as u64) as usize,
        total_uncompressed_bytes: if truncated { 0 } else { total_uncompressed },
        entries,
        truncated: false,
        contents_unknown: false,
    })
}

/// A PDF: facts from `pdfinfo` (poppler) when it is installed, else read from the file itself, and
/// the first page drawn by `pdftocairo`. Nothing here trusts the file: limits on time, size and text.
pub fn inspect_pdf(path: &Path) -> Option<PdfSummary> {
    let mut f = fs::File::open(path).ok()?;
    let mut head = vec![0u8; 1024];
    let n = f.read(&mut head).ok()?;
    head.truncate(n);
    if !head.windows(5).any(|w| w == b"%PDF-") {
        return None;
    }
    let mut sum = pdf_facts_from_tool(path).unwrap_or_else(|| pdf_facts_from_file(path));
    sum.first_page = render_pdf_first_page(path);
    Some(sum)
}

/// An absolute path, so that a file named `-x` is never read as an option.
fn absolute(path: &Path) -> std::path::PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
    }
}

fn pdf_facts_from_tool(path: &Path) -> Option<PdfSummary> {
    let out = run_limited(Command::new("pdfinfo").arg(absolute(path)), 8, 64 * 1024)?;
    let text = String::from_utf8_lossy(&out);
    let mut sum = PdfSummary { version: String::new(), pages: 0, title: String::new(), author: String::new(), first_page: None };
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        match k {
            "Title" => sum.title = clean_name(v),
            "Author" => sum.author = clean_name(v),
            "Pages" => sum.pages = v.parse().unwrap_or(0),
            "PDF version" => sum.version = clean_name(v),
            _ => {}
        }
    }
    Some(sum)
}

/// No poppler: the version from the header, title and author from the Info dictionary when it is
/// in the readable ends of the file. The number of pages is not guessed (0 = not known).
fn pdf_facts_from_file(path: &Path) -> PdfSummary {
    use std::io::{Seek, SeekFrom};
    let mut data = Vec::new();
    if let Ok(mut f) = fs::File::open(path) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let _ = (&mut f).take(256 * 1024).read_to_end(&mut data);
        if len > 512 * 1024 && f.seek(SeekFrom::Start(len - 256 * 1024)).is_ok() {
            let _ = (&mut f).take(256 * 1024).read_to_end(&mut data);
        }
    }
    let version = data
        .windows(5)
        .position(|w| w == b"%PDF-")
        .map(|i| {
            let v: Vec<u8> = data[i + 5..].iter().copied().take_while(|b| b.is_ascii_digit() || *b == b'.').take(6).collect();
            String::from_utf8_lossy(&v).into_owned()
        })
        .unwrap_or_default();
    let pages = if data.windows(7).any(|w| w == b"/ObjStm") {
        0
    } else {
        // Only trusted for files with a plain page tree: the largest /Count of the page tree.
        let text = String::from_utf8_lossy(&data);
        text.split("/Count ")
            .skip(1)
            .filter_map(|c| c.split(|ch: char| !ch.is_ascii_digit()).next()?.parse::<usize>().ok())
            .max()
            .unwrap_or(0)
    };
    PdfSummary {
        version,
        pages,
        title: pdf_info_string(&data, b"/Title"),
        author: pdf_info_string(&data, b"/Author"),
        first_page: None,
    }
}

/// The string after `key` in a PDF: `(literal)` with escapes and nested brackets, or `<hex>`;
/// UTF-16BE (with BOM) and plain bytes.
fn pdf_info_string(data: &[u8], key: &[u8]) -> String {
    let Some(at) = data.windows(key.len()).position(|w| w == key) else { return String::new() };
    let mut i = at + key.len();
    while data.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
        i += 1;
    }
    let mut bytes = Vec::new();
    match data.get(i) {
        Some(b'(') => {
            i += 1;
            let mut depth = 1;
            while let Some(&b) = data.get(i) {
                i += 1;
                match b {
                    b'\\' => {
                        let Some(&e) = data.get(i) else { break };
                        i += 1;
                        match e {
                            b'n' => bytes.push(b'\n'),
                            b'r' => bytes.push(b'\r'),
                            b't' => bytes.push(b'\t'),
                            b'0'..=b'7' => {
                                let mut v = (e - b'0') as u32;
                                for _ in 0..2 {
                                    match data.get(i) {
                                        Some(d @ b'0'..=b'7') => {
                                            v = v * 8 + (d - b'0') as u32;
                                            i += 1;
                                        }
                                        _ => break,
                                    }
                                }
                                bytes.push(v as u8);
                            }
                            other => bytes.push(other),
                        }
                    }
                    b'(' => {
                        depth += 1;
                        bytes.push(b);
                    }
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                        bytes.push(b);
                    }
                    _ => bytes.push(b),
                }
                if bytes.len() > 400 {
                    break;
                }
            }
        }
        Some(b'<') => {
            let hex: Vec<u8> = data[i + 1..].iter().copied().take_while(|b| *b != b'>').filter(|b| b.is_ascii_hexdigit()).take(800).collect();
            for pair in hex.chunks(2) {
                let s = String::from_utf8_lossy(pair);
                if let Ok(v) = u8::from_str_radix(&format!("{s:0<2}"), 16) {
                    bytes.push(v);
                }
            }
        }
        _ => return String::new(),
    }
    let text = if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect()
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        // PDFDocEncoding is Latin-1 for the letters people use.
        bytes.iter().map(|&b| b as char).collect()
    };
    clean_name(text.trim())
}

/// The first page as PNG bytes through `pdftocairo`, in a private temporary folder; `None` when
/// poppler is missing, the file is encrypted or damaged, or drawing takes too long.
fn render_pdf_first_page(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::DirBuilderExt;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("favor-ql-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    let base = dir.join("page");
    let ok = run_limited(
        Command::new("pdftocairo").args(["-f", "1", "-l", "1", "-png", "-singlefile", "-scale-to", "1400"]).arg(absolute(path)).arg(&base),
        10,
        1024,
    )
    .is_some();
    let png = if ok {
        fs::File::open(base.with_extension("png")).ok().and_then(|f| {
            let mut v = Vec::new();
            f.take(40 * 1024 * 1024).read_to_end(&mut v).ok().map(|_| v)
        })
    } else {
        None
    };
    let _ = fs::remove_dir_all(&dir);
    png.filter(|v| v.starts_with(b"\x89PNG"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_native_inspector_extracts_version_pages_and_title() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("guide.pdf");
        fs::write(
            &p,
            b"%PDF-1.7\n1 0 obj << /Type /Pages /Count 12 >> endobj\n2 0 obj << /Title (FavorOS Handbook) /Author (Favor Team) >> endobj\n",
        )
        .unwrap();
        let info = inspect_pdf(&p).unwrap();
        assert_eq!(info.version, "1.7");
        assert_eq!(info.pages, 12);
        assert!(info.first_page.is_none());
        assert_eq!(info.title, "FavorOS Handbook");
        assert_eq!(info.author, "Favor Team");
    }

    #[test]
    fn zip_native_inspector_reads_central_directory() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bundle.zip");
        // Minimal valid single-entry ZIP ("hello.txt", 5 bytes uncompressed)
        let name = b"hello.txt";
        let mut z = Vec::new();
        // Local file header
        z.extend_from_slice(b"PK\x03\x04");
        z.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&[0; 4]); // crc
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name);
        z.extend_from_slice(b"world");
        let cd_offset = z.len() as u32;
        // Central directory header
        z.extend_from_slice(b"PK\x01\x02");
        z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&[0; 4]);
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&[0; 12]);
        z.extend_from_slice(name);
        let cd_size = (z.len() as u32) - cd_offset;
        // EOCD
        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&[0; 4]);
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&cd_size.to_le_bytes());
        z.extend_from_slice(&cd_offset.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        fs::write(&p, z).unwrap();

        let arc = inspect_archive(&p).unwrap();
        assert_eq!(arc.format, "ZIP");
        assert_eq!(arc.total_entries, 1);
        assert_eq!(arc.total_uncompressed_bytes, 5);
        assert_eq!(arc.entries, vec!["hello.txt"]);
    }

    #[test]
    fn text_preview_handles_encodings_and_hostile_text() {
        // UTF-16 LE with BOM
        let mut u16le = vec![0xFF, 0xFE];
        for u in "Привет\nмир".encode_utf16() {
            u16le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_preview_text(&u16le, false).unwrap(), "Привет\nмир");
        // UTF-8 BOM dropped; a cut inside a character leaves no replacement mark
        let mut cut = vec![0xEF, 0xBB, 0xBF];
        cut.extend_from_slice("ab".as_bytes());
        cut.push(0xD0);
        assert_eq!(decode_preview_text(&cut, true).unwrap(), "ab");
        // binary stays binary
        assert!(decode_preview_text(b"MZ\0\0\x03", false).is_none());
        // terminal escapes and carriage returns do not survive, long lines are cut
        let t = clean_preview_text("a\x1b[31mred\r\nb");
        assert_eq!(t, "a·[31mred\nb");
        let long = "x".repeat(MAX_PREVIEW_LINE_CHARS + 50);
        assert_eq!(clean_preview_text(&long).chars().count(), MAX_PREVIEW_LINE_CHARS + 1);
        assert_eq!(clean_name("a\nb\u{7}"), "a?b?");
    }

    #[test]
    fn archive_inspectors_survive_garbage() {
        let dir = tempfile::tempdir().unwrap();
        // EOCD that points far outside the file, then a central directory that lies about lengths
        let mut z = Vec::new();
        z.extend_from_slice(b"PK\x03\x04");
        z.extend_from_slice(&[0u8; 60]);
        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&[0; 4]);
        z.extend_from_slice(&7u16.to_le_bytes());
        z.extend_from_slice(&7u16.to_le_bytes());
        z.extend_from_slice(&1000u32.to_le_bytes());
        z.extend_from_slice(&0xFFFF_0000u32.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        let p = dir.path().join("evil.zip");
        fs::write(&p, &z).unwrap();
        assert!(inspect_archive(&p).is_none());
        // a directory entry whose name length runs past the directory
        let mut z = Vec::new();
        z.extend_from_slice(b"PK\x03\x04");
        z.extend_from_slice(&[0u8; 26]);
        let cd_at = z.len();
        z.extend_from_slice(b"PK\x01\x02");
        z.resize(cd_at + 46, 0);
        z[cd_at + 28..cd_at + 30].copy_from_slice(&60000u16.to_le_bytes());
        let cd = (z.len() - cd_at) as u32;
        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&[0; 4]);
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&cd.to_le_bytes());
        z.extend_from_slice(&(cd_at as u32).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        let p = dir.path().join("evil2.zip");
        fs::write(&p, &z).unwrap();
        let a = inspect_archive(&p).unwrap();
        assert!(a.entries.is_empty());
        // formats that cannot be listed say so
        let p = dir.path().join("x.7z");
        fs::write(&p, b"7z\xBC\xAF\x27\x1C\0\x04rest").unwrap();
        let a = inspect_archive(&p).unwrap();
        assert!(a.contents_unknown && a.format == "7-Zip");
    }

    #[test]
    fn pdf_strings_escapes_utf16_and_hex() {
        assert_eq!(pdf_info_string(b"/Title (A \\(b\\) (nested) \\101)", b"/Title"), "A (b) (nested) A");
        assert_eq!(pdf_info_string(b"/Author <FEFF041F0440>", b"/Author"), "Пр");
        assert_eq!(pdf_info_string(b"/Title (line\\nbreak)", b"/Title"), "line?break");
        assert_eq!(pdf_info_string(b"nothing here", b"/Title"), "");
        assert_eq!(pdf_info_string(b"/Title (unterminated", b"/Title"), "unterminated");
    }

    #[test]
    fn pdf_page_count_is_not_guessed_for_object_streams() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("packed.pdf");
        fs::write(&p, b"%PDF-1.5\n3 0 obj << /Type /ObjStm /Length 9 >> stream\n").unwrap();
        assert_eq!(pdf_facts_from_file(&p).pages, 0);
        assert!(inspect_pdf(&dir.path().join("not-there.pdf")).is_none());
        fs::write(dir.path().join("fake.pdf"), b"hello").unwrap();
        assert!(inspect_pdf(&dir.path().join("fake.pdf")).is_none());
    }
}
