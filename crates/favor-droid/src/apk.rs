//! APK / APKS / XAPK inspection, Android Binary XML (`AXML`) parsing, icon extraction,
//! and Freedesktop `.desktop` launcher export for FavorOS (`59.7`).
//!
//! Zero external ZIP/aapt2 dependencies: parses ZIP central directory + `flate2` inflate
//! and Android compiled `AndroidManifest.xml` directly in Rust so `favor-pkg` can display
//! package metadata and icons immediately before starting the Android container.

use flate2::read::DeflateDecoder;
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use favor_authenticode::android::{self as signature, Verdict};

use crate::access;
use crate::config::UserPaths;

pub const DESKTOP_PREFIX: &str = "favordroid-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageFormat {
    Apk,
    Apks,
    Xapk,
}

impl PackageFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        let lower = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if lower.ends_with(".apk") {
            Some(Self::Apk)
        } else if lower.ends_with(".apks") {
            Some(Self::Apks)
        } else if lower.ends_with(".xapk") {
            Some(Self::Xapk)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApkMetadata {
    pub package: String,
    pub label: String,
    pub version_name: String,
    pub version_code: String,
    pub abis: Vec<String>,
    pub icon_bytes: Option<Vec<u8>>,
    pub icon_ext: String,
    /// Relative paths of split APKs inside `.apks` / `.xapk` archive (empty for plain `.apk`).
    pub split_apks: Vec<String>,
    /// Relative OBB paths inside `.xapk`.
    pub obb_files: Vec<String>,
}

/// Minimal ZIP archive reader supporting Stored (0) and Deflate (8) entries.
pub struct ZipArchive {
    data: Box<dyn std::ops::Deref<Target = [u8]> + Send>,
    entries: HashMap<String, ZipEntry>,
    order: Vec<String>,
}

#[derive(Debug, Clone)]
struct ZipEntry {
    method: u16,
    comp_size: usize,
    local_header_offset: usize,
}

impl ZipArchive {
    pub fn from_file(mut f: File, path: &Path) -> Result<Self, String> {
        let mut data = Vec::new();
        f.read_to_end(&mut data)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::from_bytes(data)
    }

    /// A large archive of our own, read in place instead of into memory. Not for files of users:
    /// one that is cut short meanwhile would end the program.
    pub fn map_file(path: &Path) -> Result<Self, String> {
        let f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        // SAFETY: the archive lies in a folder of root and nothing writes to it any more.
        let map = unsafe { memmap2::Mmap::map(&f) }.map_err(|e| format!("map {}: {e}", path.display()))?;
        Self::parse(Box::new(map))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self, String> {
        Self::parse(Box::new(data))
    }

    fn parse(data: Box<dyn std::ops::Deref<Target = [u8]> + Send>) -> Result<Self, String> {
        // Locate End of Central Directory (EOCD) signature 0x06054b50.
        if data.len() < 22 {
            return Err("file too small to be a ZIP/APK".into());
        }
        let search_start = data.len().saturating_sub(65535 + 22);
        let mut eocd_pos = None;
        for i in (search_start..=data.len() - 22).rev() {
            if u32::from_le_bytes(data[i..i + 4].try_into().unwrap()) == 0x0605_4b50 {
                eocd_pos = Some(i);
                break;
            }
        }
        let eocd = eocd_pos.ok_or_else(|| "ZIP end-of-central-directory not found".to_string())?;
        let cd_size = u32::from_le_bytes(data[eocd + 12..eocd + 16].try_into().unwrap()) as usize;
        let cd_offset = u32::from_le_bytes(data[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
        if cd_offset.saturating_add(cd_size) > data.len() {
            return Err("ZIP central directory out of bounds".into());
        }

        let mut entries = HashMap::new();
        let mut order = Vec::new();
        let mut pos = cd_offset;
        let end = cd_offset + cd_size;
        while pos + 46 <= end {
            if u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) != 0x0201_4b50 {
                break;
            }
            let method = u16::from_le_bytes(data[pos + 10..pos + 12].try_into().unwrap());
            let comp_size = u32::from_le_bytes(data[pos + 20..pos + 24].try_into().unwrap()) as usize;
            let name_len = u16::from_le_bytes(data[pos + 28..pos + 30].try_into().unwrap()) as usize;
            let extra_len = u16::from_le_bytes(data[pos + 30..pos + 32].try_into().unwrap()) as usize;
            let comment_len = u16::from_le_bytes(data[pos + 32..pos + 34].try_into().unwrap()) as usize;
            let local_header_offset =
                u32::from_le_bytes(data[pos + 42..pos + 46].try_into().unwrap()) as usize;
            let name_start = pos + 46;
            let name_end = name_start + name_len;
            if name_end > end {
                break;
            }
            let name = String::from_utf8_lossy(&data[name_start..name_end]).into_owned();
            order.push(name.clone());
            entries.insert(
                name,
                ZipEntry {
                    method,
                    comp_size,
                    local_header_offset,
                },
            );
            pos = name_end + extra_len + comment_len;
        }
        Ok(Self {
            data,
            entries,
            order,
        })
    }

    pub fn names(&self) -> &[String] {
        &self.order
    }

    fn signature(&self) -> Verdict {
        signature::check(&self.data, self)
    }

    /// One entry in memory: manifests, icons and the main package, never more than this.
    pub fn read_entry(&self, name: &str) -> Result<Vec<u8>, String> {
        const LIMIT: u64 = 2 << 30;
        let mut out = Vec::new();
        self.entry_reader(name)?
            .take(LIMIT)
            .read_to_end(&mut out)
            .map_err(|e| format!("inflate {name}: {e}"))?;
        Ok(out)
    }

    /// Unpacks one entry straight to a file.
    pub fn extract_entry(&self, name: &str, dst: &Path) -> Result<(), String> {
        let mut out = File::create(dst).map_err(|e| format!("create {}: {e}", dst.display()))?;
        std::io::copy(&mut self.entry_reader(name)?, &mut out)
            .map(|_| ())
            .map_err(|e| format!("unpack {name}: {e}"))
    }

    fn entry_reader(&self, name: &str) -> Result<Box<dyn Read + '_>, String> {
        let entry = self
            .entries
            .get(name)
            .ok_or_else(|| format!("entry not found: {name}"))?;
        let lh = entry.local_header_offset;
        if lh + 30 > self.data.len()
            || u32::from_le_bytes(self.data[lh..lh + 4].try_into().unwrap()) != 0x0403_4b50
        {
            return Err(format!("corrupt local header for {name}"));
        }
        let fname_len = u16::from_le_bytes(self.data[lh + 26..lh + 28].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(self.data[lh + 28..lh + 30].try_into().unwrap()) as usize;
        let start = lh + 30 + fname_len + extra_len;
        let end = start.saturating_add(entry.comp_size);
        if end > self.data.len() {
            return Err(format!("entry data out of bounds: {name}"));
        }
        let slice = &self.data[start..end];
        match entry.method {
            0 => Ok(Box::new(slice)),
            8 => Ok(Box::new(DeflateDecoder::new(slice))),
            m => Err(format!("unsupported ZIP method {m} for {name}")),
        }
    }
}

impl signature::Files for ZipArchive {
    fn names(&self) -> Vec<String> {
        self.order.clone()
    }
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.read_entry(name).ok()
    }
}

/// Who signed the package. Every part of a bundle that would be installed must be signed by the
/// same key, as Android demands.
pub fn signature_of(file: File, path: &Path) -> Result<Verdict, String> {
    let zip = ZipArchive::from_file(file, path)?;
    if PackageFormat::from_path(path) == Some(PackageFormat::Apk) {
        return Ok(zip.signature());
    }
    let all: Vec<&str> = zip.names().iter().map(String::as_str).filter(|n| n.ends_with(".apk")).collect();
    let mut found: Option<Verdict> = None;
    for name in fitting_splits(&all, crate::config::host_arch()) {
        let one = ZipArchive::from_bytes(zip.read_entry(name)?)?.signature();
        match (&found, &one) {
            (Some(Verdict::Signed(a)), Verdict::Signed(b)) if a.cert != b.cert => return Ok(Verdict::Broken),
            (Some(Verdict::Signed(_)), Verdict::Signed(_)) => {}
            (_, Verdict::Signed(_)) => found = Some(one),
            _ => return Ok(one),
        }
    }
    found.ok_or_else(|| "archive contains no .apk files".into())
}

/// The key of a program that is installed already. Read without following links: the folder
/// belongs to Android.
pub fn installed_signer(data_dir: &Path, package: &str) -> Option<signature::Signer> {
    let folders = |dir: &Path| -> Vec<PathBuf> {
        let list = fs::read_dir(dir).into_iter().flatten().flatten();
        list.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
    };
    let app = data_dir.join("app");
    if package.is_empty() || !fs::symlink_metadata(&app).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let own = |d: &PathBuf| {
        let name = d.file_name().unwrap_or_default().to_string_lossy();
        // `<package>-<random>`, in a folder of its own since Android 11.
        name.strip_prefix(package).is_some_and(|r| r.starts_with('-') && !r.contains('.'))
    };
    let dir = folders(&app).into_iter().flat_map(|d| if own(&d) { vec![d] } else { folders(&d) }).find(own)?;
    let base = dir.join("base.apk");
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&base).ok()?;
    file.metadata().ok().filter(|m| m.is_file())?;
    let zip = ZipArchive::from_file(file, &base).ok()?;
    signature::signer_of(&zip.data, &zip)
}

/// Parses an Android Binary XML (`AndroidManifest.xml`) chunk stream to extract
/// `package`, `versionName`, `versionCode`, and literal `label` (when not a resource ID).
pub fn parse_axml_manifest(bytes: &[u8]) -> Result<(String, String, String, String), String> {
    if bytes.len() < 8 {
        return Err("AXML too short".into());
    }
    let root_type = u16::from_le_bytes(bytes[0..2].try_into().unwrap());
    if root_type != 0x0003 {
        return Err(format!("not an Android binary XML (type=0x{root_type:04x})"));
    }
    let mut pos = u16::from_le_bytes(bytes[2..4].try_into().unwrap()) as usize;
    let mut strings: Vec<String> = Vec::new();
    let mut package = String::new();
    let mut version_name = String::new();
    let mut version_code = String::new();
    let mut label = String::new();

    while pos + 8 <= bytes.len() {
        let chunk_type = u16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap());
        let header_size = u16::from_le_bytes(bytes[pos + 2..pos + 4].try_into().unwrap()) as usize;
        let chunk_size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if chunk_size < 8 || pos + chunk_size > bytes.len() {
            break;
        }
        let chunk = &bytes[pos..pos + chunk_size];

        match chunk_type {
            // RES_STRING_POOL_TYPE
            0x0001 if chunk.len() >= 28 => {
                strings = parse_string_pool(chunk);
            }
            // RES_XML_START_ELEMENT_TYPE
            0x0102 if chunk.len() >= 36 => {
                let name_idx = u32::from_le_bytes(chunk[20..24].try_into().unwrap()) as usize;
                let attr_start = u16::from_le_bytes(chunk[24..26].try_into().unwrap()) as usize;
                let attr_size = u16::from_le_bytes(chunk[26..28].try_into().unwrap()) as usize;
                let attr_count = u16::from_le_bytes(chunk[28..30].try_into().unwrap()) as usize;
                let elem_name = strings.get(name_idx).map(String::as_str).unwrap_or("");
                let base = header_size.max(16) + attr_start;

                for i in 0..attr_count {
                    let a = base + i * attr_size;
                    if a + 20 > chunk.len() {
                        break;
                    }
                    let aname_idx = u32::from_le_bytes(chunk[a + 4..a + 8].try_into().unwrap()) as usize;
                    let raw_val_idx = u32::from_le_bytes(chunk[a + 8..a + 12].try_into().unwrap());
                    let val_type = chunk[a + 15];
                    let val_data = u32::from_le_bytes(chunk[a + 16..a + 20].try_into().unwrap());
                    let aname = strings.get(aname_idx).map(String::as_str).unwrap_or("");

                    let str_val = || -> Option<String> {
                        if val_type == 0x03 {
                            strings.get(val_data as usize).cloned()
                        } else if raw_val_idx != 0xFFFF_FFFF {
                            strings.get(raw_val_idx as usize).cloned()
                        } else {
                            None
                        }
                    };

                    if elem_name == "manifest" {
                        match aname {
                            "package" => {
                                if let Some(s) = str_val() {
                                    package = s;
                                }
                            }
                            "versionName" => {
                                if let Some(s) = str_val() {
                                    version_name = s;
                                }
                            }
                            "versionCode" => {
                                if val_type == 0x10 || val_type == 0x11 {
                                    version_code = val_data.to_string();
                                } else if let Some(s) = str_val() {
                                    version_code = s;
                                }
                            }
                            _ => {}
                        }
                    } else if elem_name == "application" && aname == "label" {
                        if let Some(s) = str_val() {
                            if !s.is_empty() && !s.starts_with('@') {
                                label = s;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        pos += chunk_size;
    }

    Ok((package, version_name, version_code, label))
}

fn parse_string_pool(chunk: &[u8]) -> Vec<String> {
    let count = u32::from_le_bytes(chunk[8..12].try_into().unwrap()) as usize;
    let flags = u32::from_le_bytes(chunk[16..20].try_into().unwrap());
    let strings_start = u32::from_le_bytes(chunk[20..24].try_into().unwrap()) as usize;
    let is_utf8 = (flags & (1 << 8)) != 0;
    let mut out = Vec::with_capacity(count.min(65536));

    for i in 0..count {
        let off_pos = 28 + i * 4;
        if off_pos + 4 > chunk.len() {
            break;
        }
        let rel = u32::from_le_bytes(chunk[off_pos..off_pos + 4].try_into().unwrap()) as usize;
        let s_pos = strings_start + rel;
        if s_pos >= chunk.len() {
            out.push(String::new());
            continue;
        }
        if is_utf8 {
            // Skip char length (1 or 2 bytes), then read byte length (1 or 2 bytes).
            let mut p = s_pos;
            if p >= chunk.len() {
                out.push(String::new());
                continue;
            }
            if (chunk[p] & 0x80) != 0 {
                p += 2;
            } else {
                p += 1;
            }
            if p >= chunk.len() {
                out.push(String::new());
                continue;
            }
            let byte_len = if (chunk[p] & 0x80) != 0 && p + 1 < chunk.len() {
                let len = (((chunk[p] & 0x7F) as usize) << 8) | (chunk[p + 1] as usize);
                p += 2;
                len
            } else {
                let len = chunk[p] as usize;
                p += 1;
                len
            };
            let end = (p + byte_len).min(chunk.len());
            out.push(String::from_utf8_lossy(&chunk[p..end]).into_owned());
        } else {
            // UTF-16LE
            let mut p = s_pos;
            if p + 2 > chunk.len() {
                out.push(String::new());
                continue;
            }
            let first = u16::from_le_bytes(chunk[p..p + 2].try_into().unwrap()) as usize;
            let char_len = if (first & 0x8000) != 0 && p + 4 <= chunk.len() {
                let second = u16::from_le_bytes(chunk[p + 2..p + 4].try_into().unwrap()) as usize;
                p += 4;
                ((first & 0x7FFF) << 16) | second
            } else {
                p += 2;
                first
            };
            let mut units = Vec::with_capacity(char_len.min(4096));
            for _ in 0..char_len {
                if p + 2 > chunk.len() {
                    break;
                }
                units.push(u16::from_le_bytes(chunk[p..p + 2].try_into().unwrap()));
                p += 2;
            }
            out.push(String::from_utf16_lossy(&units));
        }
    }
    out
}

/// Inspects an `.apk`, `.apks`, or `.xapk` file to extract package name, version, label, ABIs, and icon.
pub fn inspect_package(file: File, path: &Path) -> Result<ApkMetadata, String> {
    let format = PackageFormat::from_path(path)
        .ok_or_else(|| format!("unsupported Android package format: {}", path.display()))?;
    let zip = ZipArchive::from_file(file, path)?;

    match format {
        PackageFormat::Apk => inspect_apk_zip(&zip, path),
        PackageFormat::Apks => {
            let mut meta = ApkMetadata::default();
            let mut base_apk: Option<String> = None;
            for name in zip.names() {
                if name.ends_with(".apk") {
                    meta.split_apks.push(name.clone());
                    let lower = name.to_ascii_lowercase();
                    if lower.ends_with("base.apk") || lower.ends_with("base-master.apk") || base_apk.is_none() {
                        base_apk = Some(name.clone());
                    }
                }
            }
            if let Some(base) = base_apk {
                if let Ok(inner_bytes) = zip.read_entry(&base) {
                    if let Ok(inner_zip) = ZipArchive::from_bytes(inner_bytes) {
                        if let Ok(mut inner) = inspect_apk_zip(&inner_zip, path) {
                            inner.split_apks = meta.split_apks;
                            add_split_abis(&mut inner);
                            return Ok(inner);
                        }
                    }
                }
            }
            if meta.label.is_empty() {
                meta.label = fallback_label(path);
            }
            Ok(meta)
        }
        PackageFormat::Xapk => {
            let mut meta = ApkMetadata::default();
            if let Ok(manifest_bytes) = zip.read_entry("manifest.json") {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&manifest_bytes) {
                    if let Some(s) = v.get("package_name").and_then(|x| x.as_str()) {
                        meta.package = s.to_string();
                    }
                    if let Some(s) = v.get("name").and_then(|x| x.as_str()) {
                        meta.label = s.to_string();
                    }
                    if let Some(s) = v.get("version_name").and_then(|x| x.as_str()) {
                        meta.version_name = s.to_string();
                    }
                    if let Some(s) = v.get("version_code").and_then(|x| x.as_str()) {
                        meta.version_code = s.to_string();
                    } else if let Some(n) = v.get("version_code").and_then(|x| x.as_u64()) {
                        meta.version_code = n.to_string();
                    }
                }
            }
            if let Ok(icon) = zip.read_entry("icon.png") {
                meta.icon_bytes = Some(icon);
                meta.icon_ext = "png".into();
            }
            for name in zip.names() {
                if name.ends_with(".apk") {
                    meta.split_apks.push(name.clone());
                } else if name.ends_with(".obb") {
                    meta.obb_files.push(name.clone());
                }
            }
            // Fall back to inspecting the first APK if manifest.json missed package/ABIs.
            if let Some(first_apk) = meta.split_apks.first() {
                if let Ok(inner_bytes) = zip.read_entry(first_apk) {
                    if let Ok(inner_zip) = ZipArchive::from_bytes(inner_bytes) {
                        if let Ok(inner) = inspect_apk_zip(&inner_zip, path) {
                            if meta.package.is_empty() {
                                meta.package = inner.package;
                            }
                            if meta.label.is_empty() {
                                meta.label = inner.label;
                            }
                            if meta.version_name.is_empty() {
                                meta.version_name = inner.version_name;
                            }
                            if meta.icon_bytes.is_none() {
                                meta.icon_bytes = inner.icon_bytes;
                                meta.icon_ext = inner.icon_ext;
                            }
                            meta.abis = inner.abis;
                        }
                    }
                }
            }
            add_split_abis(&mut meta);
            if meta.label.is_empty() {
                meta.label = fallback_label(path);
            }
            Ok(meta)
        }
    }
}

fn inspect_apk_zip(zip: &ZipArchive, path: &Path) -> Result<ApkMetadata, String> {
    let mut meta = ApkMetadata::default();
    if let Ok(manifest) = zip.read_entry("AndroidManifest.xml") {
        if let Ok((pkg, vname, vcode, label)) = parse_axml_manifest(&manifest) {
            meta.package = pkg;
            meta.version_name = vname;
            meta.version_code = vcode;
            meta.label = label;
        }
    }

    // Collect native ABIs from `lib/<abi>/*.so`.
    let mut abis = BTreeSet::new();
    let mut best_icon: Option<(u32, String)> = None;
    for name in zip.names() {
        if let Some(rest) = name.strip_prefix("lib/") {
            if let Some((abi, _)) = rest.split_once('/') {
                if !abi.is_empty() {
                    abis.insert(abi.to_string());
                }
            }
        }
        // Pick the highest-density launcher icon PNG/WebP.
        if (name.ends_with(".png") || name.ends_with(".webp")) && !name.ends_with(".9.png") {
            let lower = name.to_ascii_lowercase();
            if lower.contains("ic_launcher") || lower.contains("app_icon") || lower.contains("icon") {
                let score = icon_priority(&lower);
                if best_icon.as_ref().is_none_or(|(best, _)| score > *best) {
                    best_icon = Some((score, name.clone()));
                }
            }
        }
    }
    meta.abis = abis.into_iter().collect();

    if let Some((_, icon_entry)) = best_icon {
        if let Ok(bytes) = zip.read_entry(&icon_entry) {
            meta.icon_ext = if icon_entry.ends_with(".webp") {
                "webp".into()
            } else {
                "png".into()
            };
            meta.icon_bytes = Some(bytes);
        }
    }

    if meta.label.is_empty() {
        meta.label = if !meta.package.is_empty() {
            pretty_from_package(&meta.package)
        } else {
            fallback_label(path)
        };
    }
    Ok(meta)
}

fn icon_priority(lower: &str) -> u32 {
    let mut score = 0u32;
    if lower.contains("ic_launcher.") || lower.contains("ic_launcher_round.") {
        score += 100;
    } else if lower.contains("ic_launcher") {
        score += 60;
    }
    if lower.contains("mipmap") {
        score += 30;
    }
    if lower.contains("xxxhdpi") {
        score += 50;
    } else if lower.contains("xxhdpi") {
        score += 40;
    } else if lower.contains("xhdpi") {
        score += 30;
    } else if lower.contains("hdpi") {
        score += 20;
    } else if lower.contains("mdpi") {
        score += 10;
    }
    if lower.ends_with(".png") {
        score += 5;
    }
    score
}

fn pretty_from_package(pkg: &str) -> String {
    let last = pkg.rsplit('.').next().unwrap_or(pkg);
    let mut c = last.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => pkg.to_string(),
    }
}

fn fallback_label(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().replace(['_', '-'], " "))
        .unwrap_or_else(|| "Android App".into())
}

/// Processors by their names in split APKs: `config.arm64_v8a.apk`, `base-x86_64.apk`.
const SPLIT_ABIS: &[(&str, &str)] = &[
    ("x86_64", "x86_64"),
    ("x86", "x86"),
    ("arm64_v8a", "arm64-v8a"),
    ("armeabi_v7a", "armeabi-v7a"),
    ("armeabi", "armeabi"),
];

/// The processor a split APK is for; `None` for one that is not about processors.
fn split_abi(name: &str) -> Option<&'static str> {
    let stem = name.rsplit('/').next()?.strip_suffix(".apk")?.replace("arm64-v8a", "arm64_v8a").replace("armeabi-v7a", "armeabi_v7a");
    SPLIT_ABIS
        .iter()
        .find(|(tag, _)| stem.strip_suffix(tag).is_some_and(|rest| rest.is_empty() || rest.ends_with(['.', '-', '_'])))
        .map(|(_, abi)| *abi)
}

fn add_split_abis(meta: &mut ApkMetadata) {
    let found: Vec<&str> = meta.split_apks.iter().filter_map(|n| split_abi(n)).collect();
    for abi in found {
        if !meta.abis.iter().any(|a| a == abi) {
            meta.abis.push(abi.to_string());
        }
    }
}

/// The APKs of a bundle this computer needs. Of the parts made for processors only those for the
/// best one stay: its own first, one for the translator when there is no other.
fn fitting_splits<'a>(names: &[&'a str], host_arch: &str) -> Vec<&'a str> {
    let order: &[&str] = if host_arch == "arm64" {
        &["arm64-v8a", "armeabi-v7a", "armeabi"]
    } else {
        &["x86_64", "x86", "arm64-v8a", "armeabi-v7a", "armeabi"]
    };
    // `bundletool` puts whole programs for old Androids beside the parts.
    let parted = names.iter().any(|n| n.starts_with("splits/"));
    let names: Vec<&str> = names.iter().filter(|n| !parted || !n.starts_with("standalones/")).copied().collect();
    let best = order.iter().find(|abi| names.iter().any(|n| split_abi(n) == Some(abi)));
    names.into_iter().filter(|n| best.is_none() || split_abi(n).is_none_or(|a| Some(&a) == best)).collect()
}

/// Writes an extracted icon and `.desktop` launcher into the user's menu (`59.7`).
/// Returns `(desktop_path, icon_path)`.
pub fn export_desktop_entry(
    paths: &UserPaths,
    package: &str,
    name: &str,
    icon_bytes: Option<&[u8]>,
    icon_ext: &str,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    export_entry(paths, package, name, icon_bytes, icon_ext, false)
}

/// The same; a `hidden` entry stays out of the menu and serves the program's windows only.
pub fn export_entry(
    paths: &UserPaths,
    package: &str,
    name: &str,
    icon_bytes: Option<&[u8]>,
    icon_ext: &str,
    hidden: bool,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    access::check_package(package)?;
    // The home folder belongs to the user, links in it included: written with the user's rights.
    access::as_user(paths, || write_desktop_entry(paths, package, name, icon_bytes, icon_ext, hidden))
}

fn write_desktop_entry(
    paths: &UserPaths,
    package: &str,
    name: &str,
    icon_bytes: Option<&[u8]>,
    icon_ext: &str,
    hidden: bool,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let apps_dir = paths.home.join(".local/share/applications");
    let icons_dir = paths.home.join(".local/share/icons/hicolor/128x128/apps");
    fs::create_dir_all(&apps_dir).map_err(|e| format!("create {}: {e}", apps_dir.display()))?;
    fs::create_dir_all(&icons_dir).map_err(|e| format!("create {}: {e}", icons_dir.display()))?;

    let safe_pkg: String = package
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let stem = format!("{DESKTOP_PREFIX}{safe_pkg}");

    let mut icon_path = None;
    let icon_field = if let Some(bytes) = icon_bytes {
        let ext = if matches!(icon_ext, "webp" | "svg") { icon_ext } else { "png" };
        // Its windows are named the same, so the panel finds the icon without a menu entry too.
        let ip = icons_dir.join(format!("{stem}.{ext}"));
        fs::write(&ip, bytes).map_err(|e| format!("write icon {}: {e}", ip.display()))?;
        icon_path = Some(ip.clone());
        ip.to_string_lossy().into_owned()
    } else if package == crate::google::PLAY_STORE {
        // Its own icon comes from Android at the first start.
        "favor-store".to_string()
    } else {
        "application-x-executable".to_string()
    };

    let clean_name = name.replace(|c: char| c.is_control(), " ");
    let desktop_content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={clean_name}\n\
         Exec=favor-droid run {package}\n\
         Icon={icon_field}\n\
         Categories=Android;Application;\n\
         StartupWMClass={stem}\n\
         X-FavorAndroid={package}\n\
         X-FavorAndroid-User={}\n{}",
        paths.user,
        if hidden { "NoDisplay=true\n" } else { "" }
    );
    let desktop_path = apps_dir.join(format!("{stem}.desktop"));
    fs::write(&desktop_path, desktop_content)
        .map_err(|e| format!("write {}: {e}", desktop_path.display()))?;

    Ok((desktop_path, icon_path))
}

/// Removes the `.desktop` entry and icon for an uninstalled Android package.
pub fn remove_desktop_entry(paths: &UserPaths, package: &str) {
    access::as_user(paths, || delete_desktop_entry(paths, package));
}

fn delete_desktop_entry(paths: &UserPaths, package: &str) {
    let safe_pkg: String = package
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let stem = format!("{DESKTOP_PREFIX}{safe_pkg}");
    let _ = fs::remove_file(paths.home.join(".local/share/applications").join(format!("{stem}.desktop")));
    let icons_dir = paths.home.join(".local/share/icons/hicolor/128x128/apps");
    for ext in ["png", "webp", "svg"] {
        let _ = fs::remove_file(icons_dir.join(format!("{stem}.{ext}")));
        let _ = fs::remove_file(icons_dir.join(format!("{safe_pkg}.{ext}")));
    }
}

/// Programs of Android that have an entry in the menu.
pub fn desktop_entries(paths: &UserPaths) -> Vec<String> {
    let dir = paths.home.join(".local/share/applications");
    access::as_user(paths, || {
        let names = fs::read_dir(&dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok());
        names.filter_map(|n| Some(n.strip_prefix(DESKTOP_PREFIX)?.strip_suffix(".desktop")?.to_string())).collect()
    })
}

/// Removes ALL FavorOS Android `.desktop` entries for a user (used on reset).
pub fn remove_all_desktop_entries(paths: &UserPaths) {
    access::as_user(paths, || delete_all_desktop_entries(paths));
}

fn delete_all_desktop_entries(paths: &UserPaths) {
    let apps_dir = paths.home.join(".local/share/applications");
    if let Ok(rd) = fs::read_dir(&apps_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_prefix(DESKTOP_PREFIX) {
                let _ = fs::remove_file(entry.path());
                let icon = format!("{}.png", stem.trim_end_matches(".desktop"));
                let _ = fs::remove_file(paths.home.join(".local/share/icons/hicolor/128x128/apps").join(icon));
            }
        }
    }
    let icons_dir = paths.home.join(".local/share/icons/hicolor/128x128/apps");
    if let Ok(rd) = fs::read_dir(&icons_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(DESKTOP_PREFIX) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Unpacks `.apks` or `.xapk` into a temporary staging directory, returning `(apk_paths, obb_files)`.
pub fn unpack_bundle(file: File, path: &Path, staging_dir: &Path) -> Result<(Vec<PathBuf>, Vec<(String, PathBuf)>), String> {
    let format = PackageFormat::from_path(path)
        .ok_or_else(|| format!("unsupported package: {}", path.display()))?;
    fs::create_dir_all(staging_dir)
        .map_err(|e| format!("create {}: {e}", staging_dir.display()))?;
    if format == PackageFormat::Apk {
        return Ok((vec![path.to_path_buf()], Vec::new()));
    }
    let zip = ZipArchive::from_file(file, path)?;
    let mut apks = Vec::new();
    let mut obbs = Vec::new();
    let all: Vec<&str> = zip.names().iter().map(String::as_str).filter(|n| n.ends_with(".apk")).collect();
    let fitting = fitting_splits(&all, crate::config::host_arch());
    for name in zip.names() {
        if name.ends_with(".apk") && !fitting.contains(&name.as_str()) {
            continue;
        }
        if name.contains("..") || name.starts_with('/') {
            continue;
        }
        if name.ends_with(".apk") {
            let fname = Path::new(name)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| "split.apk".into());
            let dst = staging_dir.join(fname);
            zip.extract_entry(name, &dst)?;
            apks.push(dst);
        } else if name.ends_with(".obb") {
            let dst = staging_dir.join(name);
            if let Some(p) = dst.parent() {
                fs::create_dir_all(p).map_err(|e| format!("create {}: {e}", p.display()))?;
            }
            zip.extract_entry(name, &dst)?;
            obbs.push((name.clone(), dst));
        }
    }
    if apks.is_empty() {
        return Err("archive contains no .apk files".into());
    }
    Ok((apks, obbs))
}

/// Helper to read a file tail without loading everything (unused currently, kept for large archives).
#[allow(dead_code)]
fn _seek_helper(f: &mut File, offset: u64) -> std::io::Result<u64> {
    f.seek(SeekFrom::Start(offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../favor-authenticode/tests/data").join(name)
    }

    #[test]
    fn signature_of_a_bundle() {
        let d = tempfile::tempdir().unwrap();
        let read = |n: &str| fs::read(sample(n)).unwrap();
        let look = |parts: &[(&str, &[u8])]| {
            let p = d.path().join("a.xapk");
            fs::write(&p, build_minimal_zip(parts)).unwrap();
            signature_of(File::open(&p).unwrap(), &p).unwrap()
        };
        let (a, b, plain) = (read("v2.apk"), read("v2-ec.apk"), read("plain.apk"));
        assert!(matches!(look(&[("com.a.apk", &a), ("config.ru.apk", &a)]), Verdict::Signed(s) if s.name == "Good Maker"));
        assert_eq!(look(&[("com.a.apk", &a), ("config.ru.apk", &b)]), Verdict::Broken);
        assert_eq!(look(&[("com.a.apk", &a), ("config.ru.apk", &plain)]), Verdict::Unsigned);
        let v1 = sample("v1.apk");
        assert!(matches!(signature_of(File::open(&v1).unwrap(), &v1).unwrap(), Verdict::Signed(_)));
    }

    #[test]
    fn signer_of_an_installed_program() {
        let d = tempfile::tempdir().unwrap();
        let put = |dir: &str, n: &str| {
            let dir = d.path().join("app").join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::copy(sample(n), dir.join("base.apk")).unwrap();
        };
        put("~~aa==/com.good-bb==", "v2.apk");
        put("~~cc==/com.good.more-dd==", "v2-ec.apk");
        put("com.old-1", "v1.apk");
        let get = |p: &str| installed_signer(d.path(), p).map(|s| s.name);
        assert_eq!(get("com.good").as_deref(), Some("Good Maker"));
        assert_eq!(get("com.good.more").as_deref(), Some("Other Maker"));
        assert_eq!(get("com.old").as_deref(), Some("Good Maker"));
        assert_eq!(get("com.goo"), None);
        // A link is not followed.
        fs::create_dir_all(d.path().join("app/com.link-1")).unwrap();
        std::os::unix::fs::symlink(sample("v2.apk"), d.path().join("app/com.link-1/base.apk")).unwrap();
        assert_eq!(get("com.link"), None);
    }

    #[test]
    fn a_bundle_gives_the_parts_of_the_best_processor() {
        let x = ["base.apk", "config.arm64_v8a.apk", "config.x86_64.apk", "config.x86.apk", "config.ru.apk", "config.xxhdpi.apk"];
        assert_eq!(fitting_splits(&x, "x86_64"), ["base.apk", "config.x86_64.apk", "config.ru.apk", "config.xxhdpi.apk"]);
        assert_eq!(fitting_splits(&x, "arm64")[1], "config.arm64_v8a.apk");
        let arm = ["com.a.apk", "config.arm64_v8a.apk", "config.armeabi_v7a.apk"];
        assert_eq!(fitting_splits(&arm, "x86_64"), ["com.a.apk", "config.arm64_v8a.apk"]);
        let tool = ["splits/base-master.apk", "splits/base-x86_64.apk", "standalones/standalone-x86_64_hdpi.apk"];
        assert_eq!(fitting_splits(&tool, "x86_64"), &tool[..2]);
        assert_eq!(fitting_splits(&["a.apk", "config.mips.apk"], "x86_64").len(), 2);
        let mut meta = ApkMetadata { split_apks: arm.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        add_split_abis(&mut meta);
        assert!(meta.abis.iter().all(|a| a.starts_with("arm")) && !meta.abis.is_empty());
    }

    fn build_minimal_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data) in files {
            let offset = out.len() as u32;
            let nb = name.as_bytes();
            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // Stored
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(nb);
            out.extend_from_slice(data);

            // Central directory header
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(nb);
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        // EOCD
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn zip_and_xapk_inspection_extracts_metadata_and_icon() {
        let tmp = tempfile::tempdir().unwrap();
        let xapk_path = tmp.path().join("demo.xapk");
        let manifest = br#"{"package_name":"org.favor.demo","name":"Demo App","version_name":"2.5.0","version_code":"25"}"#;
        let fake_png = b"\x89PNG\r\n\x1a\nFAKE";
        let inner_apk = build_minimal_zip(&[("lib/arm64-v8a/libdemo.so", b"ELF")]);
        let xapk_bytes = build_minimal_zip(&[
            ("manifest.json", manifest),
            ("icon.png", fake_png),
            ("base.apk", &inner_apk),
            ("Android/obb/org.favor.demo/main.25.obb", b"OBB"),
        ]);
        fs::write(&xapk_path, xapk_bytes).unwrap();

        let meta = inspect_package(File::open(&xapk_path).unwrap(), &xapk_path).unwrap();
        assert_eq!(meta.package, "org.favor.demo");
        assert_eq!(meta.label, "Demo App");
        assert_eq!(meta.version_name, "2.5.0");
        assert_eq!(meta.abis, vec!["arm64-v8a"]);
        assert_eq!(meta.icon_bytes.as_deref(), Some(fake_png.as_slice()));
        assert_eq!(meta.split_apks, vec!["base.apk"]);
        assert_eq!(meta.obb_files, vec!["Android/obb/org.favor.demo/main.25.obb"]);
        assert!(meta.abis.iter().all(|a| a.starts_with("arm")) && !meta.abis.is_empty());
    }

    #[test]
    fn desktop_entry_export_and_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = UserPaths::for_user("tester", 1000, 1000, tmp.path().to_path_buf());
        let (desktop, icon) =
            export_desktop_entry(&paths, "com.test.calc", "Calculator", Some(b"PNG"), "png").unwrap();
        assert!(desktop.is_file());
        assert!(icon.as_ref().unwrap().is_file());
        let text = fs::read_to_string(&desktop).unwrap();
        assert!(text.contains("X-FavorAndroid=com.test.calc"));
        assert!(text.contains("Exec=favor-droid run com.test.calc"));

        remove_desktop_entry(&paths, "com.test.calc");
        assert!(!desktop.exists());
        assert!(!icon.unwrap().exists());
    }
}
