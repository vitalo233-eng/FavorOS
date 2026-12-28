//! SteamOS/casync-style content-addressed delta updater using FastCDC.
//!
//! Splits SquashFS system images into content-defined chunks (average 256 KiB)
//! addressed by their SHA-256 digest. On update, the client scans its installed
//! `favor-rootfs.sqsh` (and optional `.prev` backup) with the same FastCDC
//! splitter, reuses unchanged chunks directly from disk, and downloads only
//! missing chunks from the update server over HTTP(S) with transparent gzip
//! compression (`curl --compressed` + nginx `gzip_static`).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::updater::{
    compute_eta_secs, is_squashfs_file, json_escape, make_curl_command, JsonParser, Sha256,
    SpeedEstimator, UpdatePhase, UpdateProgress,
};

pub const CHUNK_FORMAT_VERSION: u32 = 1;
pub const DEFAULT_CHUNK_MIN: usize = 64 * 1024;
pub const DEFAULT_CHUNK_AVG: usize = 256 * 1024;
pub const DEFAULT_CHUNK_MAX: usize = 1024 * 1024;

// Normalized FastCDC masks (20 bits before avg, 16 bits after avg).
// Bits are placed in the upper half so each masked bit mixes >= 16 bytes of history.
const MASK_S: u64 = 0x003F_3917_0353_0000; // 20 bits set
const MASK_L: u64 = 0x0000_F917_0353_0000; // 16 bits set

/// Deterministic 256-entry Gear hash table generated via SplitMix64.
const GEAR_TABLE: [u64; 256] = generate_gear_table();

const fn generate_gear_table() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state: u64 = 0x4641_564F_524F_5331; // "FAVOROS1"
    let mut i = 0;
    while i < 256 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        table[i] = z ^ (z >> 31);
        i += 1;
    }
    table
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkParams {
    pub min_size: usize,
    pub avg_size: usize,
    pub max_size: usize,
}

impl Default for ChunkParams {
    fn default() -> Self {
        Self {
            min_size: DEFAULT_CHUNK_MIN,
            avg_size: DEFAULT_CHUNK_AVG,
            max_size: DEFAULT_CHUNK_MAX,
        }
    }
}

/// Finds the next FastCDC cut point within `data`, returning the chunk length (`1..=data.len()`).
pub fn fastcdc_cut(data: &[u8], params: ChunkParams) -> usize {
    let len = data.len();
    if len <= params.min_size {
        return len;
    }
    let max_pos = len.min(params.max_size);
    let normal_pos = max_pos.min(params.avg_size);

    let mut fp: u64 = 0;
    let mut i = params.min_size;

    while i < normal_pos {
        fp = (fp << 1).wrapping_add(GEAR_TABLE[data[i] as usize]);
        if (fp & MASK_S) == 0 {
            return i + 1;
        }
        i += 1;
    }

    while i < max_pos {
        fp = (fp << 1).wrapping_add(GEAR_TABLE[data[i] as usize]);
        if (fp & MASK_L) == 0 {
            return i + 1;
        }
        i += 1;
    }

    max_pos
}

/// Streams `path` through FastCDC and invokes `on_chunk(offset, chunk_bytes)` for every chunk.
pub fn scan_file_chunks<F>(path: &Path, params: ChunkParams, mut on_chunk: F) -> Result<u64, String>
where
    F: FnMut(u64, &[u8]) -> Result<(), String>,
{
    let mut file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let buf_cap = params.max_size.saturating_mul(4).max(4 * 1024 * 1024);
    let mut buf = vec![0u8; buf_cap];
    let mut valid_len: usize = 0;
    let mut file_offset: u64 = 0;
    let mut eof = false;

    loop {
        while !eof && valid_len < params.max_size {
            let n = file
                .read(&mut buf[valid_len..])
                .map_err(|e| format!("read {}: {e}", path.display()))?;
            if n == 0 {
                eof = true;
            } else {
                valid_len += n;
            }
        }

        if valid_len == 0 {
            break;
        }

        let cut = if eof && valid_len <= params.min_size {
            valid_len
        } else {
            fastcdc_cut(&buf[..valid_len], params)
        };

        on_chunk(file_offset, &buf[..cut])?;
        file_offset = file_offset.saturating_add(cut as u64);

        let rem = valid_len - cut;
        if rem > 0 {
            buf.copy_within(cut..valid_len, 0);
        }
        valid_len = rem;
    }

    Ok(file_offset)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkEntry {
    pub sha256: String,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkIndex {
    pub format: u32,
    pub version: String,
    pub compressed: bool,
    pub total_size: u64,
    pub rootfs_sha256: String,
    pub params: ChunkParams,
    pub chunks_base_url: Option<String>,
    pub chunks: Vec<ChunkEntry>,
}

#[derive(Debug, Clone)]
pub struct ChunkBuildStats {
    pub total_size: u64,
    pub rootfs_sha256: String,
    pub total_chunks: usize,
    pub unique_chunks: usize,
    pub new_chunks_written: usize,
    pub index_path: PathBuf,
}

/// Splits `src_sqsh` into content-addressed chunks inside `store_dir/chunks/<ab>/<sha256>.chunk`
/// and writes `store_dir/index/<version>.json`.
///
/// Chunks already present as either `.chunk` or `.chunk.gz` are skipped so incremental
/// releases only write newly introduced chunks.
pub fn chunk_file_to_store(
    src_sqsh: &Path,
    store_dir: &Path,
    version: &str,
    compressed: bool,
) -> Result<ChunkBuildStats, String> {
    let chunks_dir = store_dir.join("chunks");
    let index_dir = store_dir.join("index");
    fs::create_dir_all(&chunks_dir)
        .map_err(|e| format!("create {}: {e}", chunks_dir.display()))?;
    fs::create_dir_all(&index_dir)
        .map_err(|e| format!("create {}: {e}", index_dir.display()))?;

    let params = ChunkParams::default();
    let mut full_hasher = Sha256::new();
    let mut entries: Vec<ChunkEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut new_chunks_written: usize = 0;

    let total_size = scan_file_chunks(src_sqsh, params, |_offset, bytes| {
        full_hasher.update(bytes);
        let mut h = Sha256::new();
        h.update(bytes);
        let hex = h.finalize_hex();

        if seen.insert(hex.clone()) {
            let bucket = chunks_dir.join(&hex[..2]);
            let raw_path = bucket.join(format!("{hex}.chunk"));
            let gz_path = bucket.join(format!("{hex}.chunk.gz"));
            if !raw_path.is_file() && !gz_path.is_file() {
                fs::create_dir_all(&bucket)
                    .map_err(|e| format!("create {}: {e}", bucket.display()))?;
                let tmp_path = bucket.join(format!(".{hex}.tmp.{}", std::process::id()));
                fs::write(&tmp_path, bytes)
                    .map_err(|e| format!("write chunk {}: {e}", tmp_path.display()))?;
                fs::rename(&tmp_path, &raw_path)
                    .map_err(|e| format!("rename chunk {}: {e}", raw_path.display()))?;
                new_chunks_written += 1;
            }
        }

        entries.push(ChunkEntry {
            sha256: hex,
            size: bytes.len(),
        });
        Ok(())
    })?;

    let rootfs_sha256 = full_hasher.finalize_hex();
    let index = ChunkIndex {
        format: CHUNK_FORMAT_VERSION,
        version: version.to_string(),
        compressed,
        total_size,
        rootfs_sha256: rootfs_sha256.clone(),
        params,
        chunks_base_url: None,
        chunks: entries,
    };

    let index_path = index_dir.join(format!("{version}.json"));
    let index_tmp = index_dir.join(format!(".{version}.json.tmp.{}", std::process::id()));
    let json = format_chunk_index_json(&index);
    fs::write(&index_tmp, json)
        .map_err(|e| format!("write index {}: {e}", index_tmp.display()))?;
    fs::rename(&index_tmp, &index_path)
        .map_err(|e| format!("rename index {}: {e}", index_path.display()))?;

    Ok(ChunkBuildStats {
        total_size,
        rootfs_sha256,
        total_chunks: index.chunks.len(),
        unique_chunks: seen.len(),
        new_chunks_written,
        index_path,
    })
}

pub fn format_chunk_index_json(index: &ChunkIndex) -> String {
    let mut out = String::with_capacity(index.chunks.len() * 78 + 512);
    out.push_str("{\n");
    out.push_str(&format!("  \"format\": {},\n", index.format));
    out.push_str(&format!(
        "  \"version\": \"{}\",\n",
        json_escape(&index.version)
    ));
    out.push_str(&format!("  \"compressed\": {},\n", index.compressed));
    out.push_str(&format!("  \"total_size\": {},\n", index.total_size));
    out.push_str(&format!(
        "  \"rootfs_sha256\": \"{}\",\n",
        json_escape(&index.rootfs_sha256)
    ));
    out.push_str(&format!("  \"chunk_min\": {},\n", index.params.min_size));
    out.push_str(&format!("  \"chunk_avg\": {},\n", index.params.avg_size));
    out.push_str(&format!("  \"chunk_max\": {},\n", index.params.max_size));
    if let Some(ref base) = index.chunks_base_url {
        out.push_str(&format!(
            "  \"chunks_base_url\": \"{}\",\n",
            json_escape(base)
        ));
    }
    out.push_str(&format!("  \"chunk_count\": {},\n", index.chunks.len()));
    out.push_str("  \"chunks\": [\n");
    for (idx, c) in index.chunks.iter().enumerate() {
        let comma = if idx + 1 < index.chunks.len() { "," } else { "" };
        out.push_str(&format!("    [\"{}\", {}]{}\n", c.sha256, c.size, comma));
    }
    out.push_str("  ]\n}\n");
    out
}

pub fn parse_chunk_index_json(raw: &str) -> Result<ChunkIndex, String> {
    let mut parser = JsonParser::new(raw);
    let root = parser.parse_value()?;

    let format = root
        .get("format")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    if format != CHUNK_FORMAT_VERSION {
        return Err(format!("unsupported chunk index format: {format}"));
    }

    let version = root
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let compressed = root
        .get("compressed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let total_size = root
        .get("total_size")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "chunk index missing total_size".to_string())?;
    let rootfs_sha256 = root
        .get("rootfs_sha256")
        .and_then(|v| v.as_str())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "chunk index missing valid rootfs_sha256".to_string())?
        .to_ascii_lowercase();

    let min_size = root
        .get("chunk_min")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_CHUNK_MIN as u64) as usize;
    let avg_size = root
        .get("chunk_avg")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_CHUNK_AVG as u64) as usize;
    let max_size = root
        .get("chunk_max")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_CHUNK_MAX as u64) as usize;
    if min_size == 0 || avg_size < min_size || max_size < avg_size || max_size > 16 * 1024 * 1024 {
        return Err("invalid chunk_min/chunk_avg/chunk_max parameters".to_string());
    }

    let chunks_base_url = root
        .get("chunks_base_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string());
    // The base URL goes into a curl config line by line: a quote, backslash, space or control
    // character in it could add curl options of its own (an "output" anywhere on disk).
    if let Some(u) = &chunks_base_url {
        if !safe_chunks_url(u) {
            return Err("invalid chunks_base_url in index".to_string());
        }
    }

    let raw_chunks = root
        .get("chunks")
        .and_then(|v| v.as_arr())
        .ok_or_else(|| "chunk index missing chunks array".to_string())?;
    let mut chunks = Vec::with_capacity(raw_chunks.len());
    let mut sum_size: u64 = 0;
    for item in raw_chunks {
        let pair = item
            .as_arr()
            .filter(|a| a.len() == 2)
            .ok_or_else(|| "invalid chunk entry in index".to_string())?;
        let sha = pair[0]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| "invalid chunk sha256 in index".to_string())?
            .to_ascii_lowercase();
        let size = pair[1]
            .as_u64()
            .filter(|&n| n > 0 && n <= max_size as u64)
            .ok_or_else(|| "invalid chunk size in index".to_string())? as usize;
        sum_size = sum_size.saturating_add(size as u64);
        chunks.push(ChunkEntry { sha256: sha, size });
    }
    if sum_size != total_size {
        return Err(format!(
            "chunk index size mismatch: sum={sum_size}, total_size={total_size}"
        ));
    }

    Ok(ChunkIndex {
        format,
        version,
        compressed,
        total_size,
        rootfs_sha256,
        params: ChunkParams {
            min_size,
            avg_size,
            max_size,
        },
        chunks_base_url,
        chunks,
    })
}

/// Derives the chunks base URL from `index_url` when `chunks_base_url` is not explicitly set.
/// Example: `http://10.10.10.1:8080/updates/index/0.6.27.json` -> `http://10.10.10.1:8080/updates/chunks`
pub fn derive_chunks_base_url(index_url: &str) -> String {
    if let Some((prefix, _)) = index_url.rsplit_once("/index/") {
        return format!("{prefix}/chunks");
    }
    if let Some((prefix, _)) = index_url.rsplit_once('/') {
        return format!("{prefix}/chunks");
    }
    format!("{}/chunks", index_url.trim_end_matches('/'))
}

#[derive(Debug, Clone)]
pub struct ChunkedDownloadResult {
    pub sha256: String,
    pub compressed: bool,
    pub total_size: u64,
    pub reused_bytes: u64,
    pub downloaded_bytes: u64,
    pub total_chunks: usize,
    pub downloaded_chunks: usize,
}

#[derive(Clone, Copy)]
struct LocalChunkRef {
    seed_idx: usize,
    offset: u64,
}

pub(crate) fn fetch_text_url(url: &str) -> Result<String, String> {
    if let Some(path) = url.strip_prefix("file://") {
        return fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"));
    }
    let out = make_curl_command()
        .args([
            "-fsSL",
            "--compressed",
            "--connect-timeout",
            "10",
            "--max-time",
            "60",
            "-H",
            "User-Agent: FavorOS-Updater/0.6",
            url,
        ])
        .output()
        .map_err(|e| format!("curl error: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("curl failed fetching {url}")
        } else {
            err
        });
    }
    String::from_utf8(out.stdout).map_err(|e| format!("invalid UTF-8 from {url}: {e}"))
}

fn verify_chunk_file(path: &Path, expected_sha: &str, expected_size: usize) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() != expected_size as u64 {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let mut h = Sha256::new();
    h.update(&bytes);
    h.finalize_hex().eq_ignore_ascii_case(expected_sha)
}

/// An http(s) or file URL with nothing in it that a curl config line would read as syntax.
fn safe_chunks_url(u: &str) -> bool {
    (u.starts_with("https://") || u.starts_with("http://") || u.starts_with("file:///"))
        && !u.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'"' || b == b'\\')
}

fn download_chunk_batch(
    chunks_base_url: &str,
    batch: &[(String, usize)],
    cache_dir: &Path,
) -> Result<Vec<(String, usize)>, String> {
    if let Some(base_path) = chunks_base_url.strip_prefix("file://") {
        let mut failed = Vec::new();
        for (sha, size) in batch {
            let src = Path::new(base_path)
                .join(&sha[..2])
                .join(format!("{sha}.chunk"));
            let dst = cache_dir.join(format!("{sha}.chunk"));
            if fs::copy(&src, &dst).is_ok() && verify_chunk_file(&dst, sha, *size) {
                continue;
            }
            let _ = fs::remove_file(&dst);
            failed.push((sha.clone(), *size));
        }
        return Ok(failed);
    }

    // Build a curl -K - config so all chunks in the batch reuse a single HTTP keep-alive connection.
    if !safe_chunks_url(chunks_base_url) {
        return Err("invalid chunks base URL".to_string());
    }
    let mut cfg = String::with_capacity(batch.len() * 256);
    for (sha, _size) in batch {
        let url = format!("{}/{}/{}.chunk", chunks_base_url, &sha[..2], sha);
        let dst = cache_dir.join(format!("{sha}.chunk.part"));
        cfg.push_str(&format!("url = \"{}\"\n", url.replace('"', "")));
        cfg.push_str(&format!(
            "output = \"{}\"\n",
            dst.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }

    let mut child = make_curl_command()
        .args([
            "-sS",
            "-L",
            "--compressed",
            "--connect-timeout",
            "15",
            "--speed-time",
            "30",
            "--speed-limit",
            "512",
            "--max-time",
            "300",
            "-H",
            "User-Agent: FavorOS-Updater/0.6",
            "-K",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn curl for chunks: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(cfg.as_bytes());
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("wait curl for chunks: {e}"))?;

    let mut failed = Vec::new();
    for (sha, size) in batch {
        let part = cache_dir.join(format!("{sha}.chunk.part"));
        let dst = cache_dir.join(format!("{sha}.chunk"));
        if verify_chunk_file(&part, sha, *size) {
            if fs::rename(&part, &dst).is_err() {
                let _ = fs::remove_file(&part);
                failed.push((sha.clone(), *size));
            }
        } else {
            let _ = fs::remove_file(&part);
            failed.push((sha.clone(), *size));
        }
    }

    if failed.len() == batch.len() && !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if !err.is_empty() {
            return Err(err);
        }
    }

    Ok(failed)
}

/// Reconstructs the target SquashFS image at `dest_part` using a FastCDC chunk index.
///
const CHUNK_CACHE_MAGIC: &str = "favor-chunks-v2";

/// Computes `(file_size, sha256_of_first_64KiB)` to cheaply fingerprint a local SquashFS image.
fn fingerprint_image_head(path: &Path) -> Option<(u64, String)> {
    let mut f = File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    let mut head = vec![0u8; (size as usize).min(64 * 1024)];
    f.read_exact(&mut head).ok()?;
    let mut h = Sha256::new();
    h.update(&head);
    Some((size, h.finalize_hex()))
}

fn load_seed_chunk_cache(
    cache_file: &Path,
    seed_path: &Path,
    seed_idx: usize,
    needed_hashes: &HashMap<String, usize>,
    local_map: &mut HashMap<String, LocalChunkRef>,
) -> bool {
    let Some((expected_size, expected_head)) = fingerprint_image_head(seed_path) else {
        return false;
    };
    let Ok(raw) = fs::read_to_string(cache_file) else {
        return false;
    };
    let mut lines = raw.lines();
    let Some(header) = lines.next() else {
        return false;
    };
    let mut hdr = header.split_whitespace();
    if hdr.next() != Some(CHUNK_CACHE_MAGIC) {
        return false;
    }
    if hdr.next().and_then(|s| s.parse::<u64>().ok()) != Some(expected_size) {
        return false;
    }
    if hdr.next() != Some(expected_head.as_str()) {
        return false;
    }
    for line in lines {
        let mut parts = line.split_whitespace();
        let (Some(sha), Some(off_s), Some(len_s)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(offset), Ok(len)) = (off_s.parse::<u64>(), len_s.parse::<usize>()) else {
            continue;
        };
        if needed_hashes.get(sha) == Some(&len) {
            local_map.entry(sha.to_string()).or_insert(LocalChunkRef {
                seed_idx,
                offset,
            });
        }
    }
    true
}

fn save_seed_chunk_cache(cache_file: &Path, image_path: &Path, entries: &[(String, u64, usize)]) {
    let Some((size, head_sha)) = fingerprint_image_head(image_path) else {
        return;
    };
    let mut out = String::with_capacity(entries.len() * 82 + 128);
    out.push_str(&format!("{CHUNK_CACHE_MAGIC} {size} {head_sha}\n"));
    for (sha, off, len) in entries {
        out.push_str(&format!("{sha} {off} {len}\n"));
    }
    let tmp = cache_file.with_extension("cache.tmp");
    if fs::write(&tmp, out).is_ok() {
        let _ = fs::rename(&tmp, cache_file);
    }
}

/// Reconstructs the target SquashFS image at `dest_part` using a FastCDC chunk index.
///
/// Any chunks present in `seed_files` (typically installed `favor-rootfs.sqsh` and `.prev`)
/// are reused directly from disk; only missing unique chunks are downloaded from the server.
pub fn reconstruct_from_chunk_index(
    index_url: &str,
    version: &str,
    seed_files: &[PathBuf],
    cache_dir: &Path,
    dest_part: &Path,
    require_squashfs: bool,
    mut on_progress: impl FnMut(&UpdateProgress),
) -> Result<ChunkedDownloadResult, String> {
    // Emit Analyzing immediately so the UI never flashes a bogus full-image download size.
    on_progress(&UpdateProgress::analyzing(version));

    let raw_index = fetch_text_url(index_url)?;
    // The index holds the hash of every chunk and of the whole image: it must carry the release
    // signature, and be the version that was offered (no replay of an older signed index).
    let sig = fetch_text_url(&format!("{index_url}.sig"))
        .map_err(|e| format!("update signature missing ({e})"))?;
    crate::signing::verify_update_signature(raw_index.as_bytes(), &sig)?;
    let index = parse_chunk_index_json(&raw_index)?;
    if index.version.trim_start_matches('v') != version.trim_start_matches('v') {
        return Err(format!("update index is for {} instead of {version}", index.version));
    }
    let chunks_base_url = index
        .chunks_base_url
        .clone()
        .unwrap_or_else(|| derive_chunks_base_url(index_url));

    // Identify unique hashes required by the target image.
    let mut needed_hashes: HashMap<String, usize> = HashMap::with_capacity(index.chunks.len());
    for entry in &index.chunks {
        needed_hashes.entry(entry.sha256.clone()).or_insert(entry.size);
    }

    // Scan existing local seed images to locate reusable chunks, using the local chunk-map cache
    // whenever available so updates after the first one analyze in < 20 ms.
    let existing_seeds: Vec<PathBuf> = seed_files
        .iter()
        .filter(|p| p.is_file())
        .cloned()
        .collect();
    let chunk_map_cache = dest_part
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("favor-rootfs.chunks.cache");
    let mut local_map: HashMap<String, LocalChunkRef> = HashMap::new();

    for (seed_idx, seed_path) in existing_seeds.iter().enumerate() {
        // Once the primary installed image satisfies >= 50% of needed chunks, skip scanning `.prev`
        // (avoids reading another ~4.5 GB from disk for negligible extra hits).
        if seed_idx > 0 && local_map.len().saturating_mul(2) >= needed_hashes.len() {
            break;
        }
        if load_seed_chunk_cache(&chunk_map_cache, seed_path, seed_idx, &needed_hashes, &mut local_map)
        {
            continue;
        }

        let seed_total = fs::metadata(seed_path).map(|m| m.len()).unwrap_or(0);
        let scan_start = Instant::now();
        let mut scan_speed = SpeedEstimator::default();
        let mut last_report = Instant::now();
        let mut scanned_entries: Vec<(String, u64, usize)> = Vec::new();
        let record_cache = seed_idx == 0;

        on_progress(&UpdateProgress {
            phase: UpdatePhase::Analyzing,
            done_bytes: 0,
            total_bytes: seed_total,
            bytes_per_sec: 0,
            eta_secs: None,
            version: version.to_string(),
        });

        let scan_ok = scan_file_chunks(seed_path, index.params, |offset, bytes| {
            let mut h = Sha256::new();
            h.update(bytes);
            let hex = h.finalize_hex();
            if needed_hashes.get(&hex) == Some(&bytes.len()) {
                local_map.entry(hex.clone()).or_insert(LocalChunkRef {
                    seed_idx,
                    offset,
                });
            }
            if record_cache {
                scanned_entries.push((hex, offset, bytes.len()));
            }
            let done = offset.saturating_add(bytes.len() as u64);
            if last_report.elapsed() >= std::time::Duration::from_millis(250) {
                let now_ms = scan_start.elapsed().as_millis() as u64;
                let bps = scan_speed.record_ms(now_ms, done);
                let eta = compute_eta_secs(done, seed_total, bps);
                on_progress(&UpdateProgress {
                    phase: UpdatePhase::Analyzing,
                    done_bytes: done,
                    total_bytes: seed_total,
                    bytes_per_sec: bps,
                    eta_secs: eta,
                    version: version.to_string(),
                });
                last_report = Instant::now();
            }
            Ok(())
        });

        if scan_ok.is_ok() && record_cache && !scanned_entries.is_empty() {
            save_seed_chunk_cache(&chunk_map_cache, seed_path, &scanned_entries);
        }
    }

    fs::create_dir_all(cache_dir)
        .map_err(|e| format!("create chunk cache {}: {e}", cache_dir.display()))?;

    // Determine which unique chunks still need to be downloaded (skipping already-cached ones).
    let mut to_download: Vec<(String, usize)> = Vec::new();
    let mut already_cached_bytes: u64 = 0;
    for (sha, size) in &needed_hashes {
        if local_map.contains_key(sha) {
            continue;
        }
        let cached = cache_dir.join(format!("{sha}.chunk"));
        if verify_chunk_file(&cached, sha, *size) {
            already_cached_bytes = already_cached_bytes.saturating_add(*size as u64);
        } else {
            let _ = fs::remove_file(&cached);
            to_download.push((sha.clone(), *size));
        }
    }

    let missing_bytes: u64 = to_download.iter().map(|(_, sz)| *sz as u64).sum();
    let total_download_bytes = already_cached_bytes.saturating_add(missing_bytes);
    let downloaded_chunks_count = to_download.len();

    let mut reused_bytes: u64 = 0;
    for entry in &index.chunks {
        if local_map.contains_key(&entry.sha256) {
            reused_bytes = reused_bytes.saturating_add(entry.size as u64);
        }
    }

    // Download missing chunks concurrently using keep-alive batches.
    if !to_download.is_empty() {
        let start_instant = Instant::now();
        let mut speed = SpeedEstimator::default();
        let done_atomic = Arc::new(AtomicU64::new(already_cached_bytes));
        let abort_flag = Arc::new(AtomicBool::new(false));
        let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let initial = UpdateProgress {
            phase: UpdatePhase::Downloading,
            done_bytes: already_cached_bytes,
            total_bytes: total_download_bytes,
            bytes_per_sec: 0,
            eta_secs: None,
            version: version.to_string(),
        };
        on_progress(&initial);

        const BATCH_SIZE: usize = 8;
        const WORKERS: usize = 4;
        let batches: Vec<Vec<(String, usize)>> = to_download
            .chunks(BATCH_SIZE)
            .map(|c| c.to_vec())
            .collect();
        let queue = Arc::new(Mutex::new(batches));
        let worker_count = WORKERS.min(queue.lock().map(|q| q.len()).unwrap_or(1)).max(1);

        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let queue = Arc::clone(&queue);
            let done_atomic = Arc::clone(&done_atomic);
            let abort_flag = Arc::clone(&abort_flag);
            let first_err = Arc::clone(&first_err);
            let base = chunks_base_url.clone();
            let cdir = cache_dir.to_path_buf();

            handles.push(std::thread::spawn(move || loop {
                if abort_flag.load(Ordering::Relaxed) {
                    break;
                }
                let next_batch = {
                    let Ok(mut q) = queue.lock() else { break };
                    q.pop()
                };
                let Some(mut pending) = next_batch else {
                    break;
                };

                let mut last_err = String::new();
                for attempt in 1..=3u32 {
                    if abort_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let before_bytes: u64 = pending.iter().map(|(_, s)| *s as u64).sum();
                    match download_chunk_batch(&base, &pending, &cdir) {
                        Ok(failed) => {
                            let rem_bytes: u64 = failed.iter().map(|(_, s)| *s as u64).sum();
                            done_atomic.fetch_add(
                                before_bytes.saturating_sub(rem_bytes),
                                Ordering::Relaxed,
                            );
                            if failed.is_empty() {
                                pending.clear();
                                break;
                            }
                            pending = failed;
                            last_err = format!("{} chunk(s) failed verification", pending.len());
                        }
                        Err(e) => {
                            last_err = e;
                        }
                    }
                    if attempt < 3 {
                        std::thread::sleep(std::time::Duration::from_secs(u64::from(attempt)));
                    }
                }

                if !pending.is_empty() {
                    abort_flag.store(true, Ordering::Relaxed);
                    if let Ok(mut slot) = first_err.lock() {
                        if slot.is_none() {
                            *slot = Some(format!("chunk download failed: {last_err}"));
                        }
                    }
                    break;
                }
            }));
        }

        // Poll progress until all workers finish.
        while !handles.iter().all(|h| h.is_finished()) {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let done = done_atomic.load(Ordering::Relaxed);
            let now_ms = start_instant.elapsed().as_millis() as u64;
            let bps = speed.record_ms(now_ms, done);
            let eta = compute_eta_secs(done, total_download_bytes, bps);
            on_progress(&UpdateProgress {
                phase: UpdatePhase::Downloading,
                done_bytes: done,
                total_bytes: total_download_bytes,
                bytes_per_sec: bps,
                eta_secs: eta,
                version: version.to_string(),
            });
        }

        for h in handles {
            let _ = h.join();
        }

        if let Some(err) = first_err.lock().ok().and_then(|mut s| s.take()) {
            return Err(err);
        }

        let final_done = done_atomic.load(Ordering::Relaxed);
        on_progress(&UpdateProgress {
            phase: UpdatePhase::Downloading,
            done_bytes: final_done,
            total_bytes: total_download_bytes,
            bytes_per_sec: 0,
            eta_secs: Some(0),
            version: version.to_string(),
        });
    }

    // Assemble the target SquashFS sequentially while computing full streaming SHA-256.
    let mut open_seeds: Vec<BufReader<File>> = Vec::with_capacity(existing_seeds.len());
    for p in &existing_seeds {
        let f = File::open(p).map_err(|e| format!("open seed {}: {e}", p.display()))?;
        open_seeds.push(BufReader::new(f));
    }

    let out_file = File::create(dest_part)
        .map_err(|e| format!("create {}: {e}", dest_part.display()))?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, out_file);
    let mut full_hasher = Sha256::new();
    let mut chunk_buf = Vec::with_capacity(index.params.max_size);
    let mut assembled_offsets: Vec<(String, u64, usize)> = Vec::with_capacity(index.chunks.len());
    let mut written: u64 = 0;
    let verify_start = Instant::now();
    let mut verify_speed = SpeedEstimator::default();
    let mut last_report = Instant::now();

    on_progress(&UpdateProgress {
        phase: UpdatePhase::Assembling,
        done_bytes: 0,
        total_bytes: index.total_size,
        bytes_per_sec: 0,
        eta_secs: None,
        version: version.to_string(),
    });

    for entry in &index.chunks {
        chunk_buf.resize(entry.size, 0);
        if let Some(loc) = local_map.get(&entry.sha256) {
            let seed = &mut open_seeds[loc.seed_idx];
            seed.seek(SeekFrom::Start(loc.offset))
                .map_err(|e| format!("seek seed chunk {}: {e}", entry.sha256))?;
            seed.read_exact(&mut chunk_buf)
                .map_err(|e| format!("read seed chunk {}: {e}", entry.sha256))?;
        } else {
            let cached = cache_dir.join(format!("{}.chunk", entry.sha256));
            let mut f = File::open(&cached)
                .map_err(|e| format!("open cached chunk {}: {e}", entry.sha256))?;
            f.read_exact(&mut chunk_buf)
                .map_err(|e| format!("read cached chunk {}: {e}", entry.sha256))?;
        }

        // Verify every chunk before writing to ensure local seed wasn't mutated.
        let mut ch = Sha256::new();
        ch.update(&chunk_buf);
        let got = ch.finalize_hex();
        if !got.eq_ignore_ascii_case(&entry.sha256) {
            let _ = fs::remove_file(dest_part);
            return Err(format!(
                "chunk integrity mismatch for {} (got {})",
                &entry.sha256[..16],
                &got[..16]
            ));
        }

        assembled_offsets.push((entry.sha256.clone(), written, entry.size));
        writer
            .write_all(&chunk_buf)
            .map_err(|e| format!("write {}: {e}", dest_part.display()))?;
        full_hasher.update(&chunk_buf);
        written = written.saturating_add(entry.size as u64);

        if last_report.elapsed() >= std::time::Duration::from_millis(250) {
            let now_ms = verify_start.elapsed().as_millis() as u64;
            let bps = verify_speed.record_ms(now_ms, written);
            let eta = compute_eta_secs(written, index.total_size, bps);
            on_progress(&UpdateProgress {
                phase: UpdatePhase::Assembling,
                done_bytes: written,
                total_bytes: index.total_size,
                bytes_per_sec: bps,
                eta_secs: eta,
                version: version.to_string(),
            });
            last_report = Instant::now();
        }
    }

    writer
        .flush()
        .map_err(|e| format!("flush {}: {e}", dest_part.display()))?;
    let out_file = writer
        .into_inner()
        .map_err(|e| format!("finish write {}: {e}", dest_part.display()))?;
    let _ = out_file.sync_all();
    drop(out_file);

    on_progress(&UpdateProgress {
        phase: UpdatePhase::Assembling,
        done_bytes: written,
        total_bytes: index.total_size,
        bytes_per_sec: 0,
        eta_secs: Some(0),
        version: version.to_string(),
    });

    if written != index.total_size {
        let _ = fs::remove_file(dest_part);
        return Err(format!(
            "assembled size mismatch: got {written}, expected {}",
            index.total_size
        ));
    }

    let actual_sha = full_hasher.finalize_hex();
    if !actual_sha.eq_ignore_ascii_case(&index.rootfs_sha256) {
        let _ = fs::remove_file(dest_part);
        return Err(format!(
            "assembled rootfs SHA-256 mismatch: expected {}, got {}",
            &index.rootfs_sha256[..16],
            &actual_sha[..16]
        ));
    }

    if require_squashfs && !is_squashfs_file(dest_part) {
        let _ = fs::remove_file(dest_part);
        return Err("assembled image does not start with SquashFS magic".to_string());
    }

    // Save the chunk map of the newly assembled image so the next OTA update skips scanning!
    save_seed_chunk_cache(&chunk_map_cache, dest_part, &assembled_offsets);

    // Clean up temporary chunk cache now that the full image is verified.
    let _ = fs::remove_dir_all(cache_dir);

    Ok(ChunkedDownloadResult {
        sha256: actual_sha,
        compressed: index.compressed,
        total_size: index.total_size,
        reused_bytes,
        downloaded_bytes: total_download_bytes,
        total_chunks: index.chunks.len(),
        downloaded_chunks: downloaded_chunks_count,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn chunks_url_cannot_inject_curl_options() {
        assert!(safe_chunks_url("https://favoros.pp.ua/updates/chunks"));
        assert!(safe_chunks_url("file:///media/usb/chunks"));
        assert!(!safe_chunks_url("https://x/a\noutput = \"/etc/shadow\""));
        assert!(!safe_chunks_url("https://x/a b"));
        assert!(!safe_chunks_url("ftp://x/a"));
        assert!(!safe_chunks_url("file://relative"));
    }

    use super::*;

    fn pseudo_random_bytes(len: usize, seed: u64) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut s = seed;
        for chunk in out.chunks_mut(8) {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let bytes = s.to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        out
    }

    #[test]
    fn masks_have_expected_bit_counts() {
        assert_eq!(MASK_S.count_ones(), 20);
        assert_eq!(MASK_L.count_ones(), 16);
    }

    #[test]
    fn fastcdc_delta_reuses_most_chunks_after_insertion_and_edit() {
        let dir = tempfile::tempdir().unwrap();
        let v1_path = dir.path().join("v1.sqsh");
        let v2_path = dir.path().join("v2.sqsh");
        let store_dir = dir.path().join("store");
        let cache_dir = dir.path().join("cache");
        let out_path = dir.path().join("reconstructed.sqsh");

        // Create a 6 MiB base image starting with SquashFS magic `hsqs`.
        let mut v1 = pseudo_random_bytes(6 * 1024 * 1024, 0x1234_5678);
        v1[..4].copy_from_slice(b"hsqs");
        fs::write(&v1_path, &v1).unwrap();

        // Create v2 by inserting 12345 bytes in the middle (shifting everything after!)
        // and mutating 4 KiB near the end. Fixed-block chunking would fail; FastCDC resyncs.
        let mut v2 = Vec::with_capacity(v1.len() + 12345);
        v2.extend_from_slice(&v1[..2 * 1024 * 1024]);
        v2.extend_from_slice(&pseudo_random_bytes(12345, 0xDEAD_BEEF));
        v2.extend_from_slice(&v1[2 * 1024 * 1024..]);
        let tail_edit = v2.len() - 100_000;
        for b in &mut v2[tail_edit..tail_edit + 4096] {
            *b ^= 0xAA;
        }
        fs::write(&v2_path, &v2).unwrap();

        let stats = chunk_file_to_store(&v2_path, &store_dir, "0.6.28", false).unwrap();
        assert!(stats.total_chunks >= 10);
        assert!(stats.total_chunks <= 60);
        assert_eq!(stats.total_size, v2.len() as u64);

        crate::signing::test_key::sign_file_for_tests(&stats.index_path);
        let index_url = format!("file://{}", stats.index_path.display());
        let res = reconstruct_from_chunk_index(
            &index_url,
            "0.6.28",
            &[v1_path],
            &cache_dir,
            &out_path,
            true,
            |_| {},
        )
        .unwrap();

        assert_eq!(res.sha256, stats.rootfs_sha256);
        assert_eq!(res.total_size, v2.len() as u64);
        assert!(!res.compressed);
        assert_eq!(fs::read(&out_path).unwrap(), v2);

        // Must reuse > 70% of the 6 MiB file despite a mid-file byte insertion!
        let reuse_ratio = res.reused_bytes as f64 / res.total_size as f64;
        assert!(
            reuse_ratio > 0.70,
            "expected >70% chunk reuse, got {:.1}% (reused={}, downloaded={})",
            reuse_ratio * 100.0,
            res.reused_bytes,
            res.downloaded_bytes
        );
    }

    #[test]
    fn corrupt_chunk_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("img.sqsh");
        let store = dir.path().join("store");
        let cache = dir.path().join("cache");
        let out = dir.path().join("out.sqsh");

        let mut data = pseudo_random_bytes(512 * 1024, 0xCAFE);
        data[..4].copy_from_slice(b"hsqs");
        fs::write(&src, &data).unwrap();

        let stats = chunk_file_to_store(&src, &store, "0.6.28", false).unwrap();
        let raw_idx = fs::read_to_string(&stats.index_path).unwrap();
        let idx = parse_chunk_index_json(&raw_idx).unwrap();
        let first_sha = &idx.chunks[0].sha256;
        let chunk_file = store
            .join("chunks")
            .join(&first_sha[..2])
            .join(format!("{first_sha}.chunk"));
        let mut bytes = fs::read(&chunk_file).unwrap();
        bytes[10] ^= 0xFF;
        fs::write(&chunk_file, bytes).unwrap();

        crate::signing::test_key::sign_file_for_tests(&stats.index_path);
        let index_url = format!("file://{}", stats.index_path.display());
        let err = reconstruct_from_chunk_index(
            &index_url,
            "0.6.28",
            &[],
            &cache,
            &out,
            true,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("chunk download failed"), "unexpected err: {err}");
    }

    #[test]
    fn index_needs_the_release_signature_and_the_offered_version() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("img.sqsh");
        let store = dir.path().join("store");
        let cache = dir.path().join("cache");
        let out = dir.path().join("out.sqsh");
        let mut data = pseudo_random_bytes(256 * 1024, 0xBEEF);
        data[..4].copy_from_slice(b"hsqs");
        fs::write(&src, &data).unwrap();
        let stats = chunk_file_to_store(&src, &store, "0.6.28", false).unwrap();
        let url = format!("file://{}", stats.index_path.display());
        let run = |ver: &str| reconstruct_from_chunk_index(&url, ver, &[], &cache, &out, true, |_| {});

        // Unsigned.
        let err = run("0.6.28").unwrap_err();
        assert!(err.contains("signature missing"), "{err}");
        // Signed, then changed.
        crate::signing::test_key::sign_file_for_tests(&stats.index_path);
        let raw = fs::read_to_string(&stats.index_path).unwrap();
        fs::write(&stats.index_path, raw.replace("0.6.28", "0.6.29")).unwrap();
        let err = run("0.6.29").unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        // Signed, but an older release offered as a newer one.
        fs::write(&stats.index_path, &raw).unwrap();
        let err = run("0.6.30").unwrap_err();
        assert!(err.contains("instead of 0.6.30"), "{err}");
        assert!(run("0.6.28").is_ok());
    }

    #[test]
    fn derive_chunks_base_url_handles_standard_layout() {
        assert_eq!(
            derive_chunks_base_url("http://10.10.10.1:8080/updates/index/0.6.27.json"),
            "http://10.10.10.1:8080/updates/chunks"
        );
        assert_eq!(
            derive_chunks_base_url("https://favoros.pp.ua/updates/arm64/index/0.6.91.json"),
            "https://favoros.pp.ua/updates/arm64/chunks"
        );
    }
}
