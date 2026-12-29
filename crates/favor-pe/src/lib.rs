//! Zero-dependency PE32 / PE32+ analyzer for FavorOS.
//!
//! Extracts architecture, subsystem, DLL imports, delay-loaded imports,
//! .NET CLR presence, embedded XML manifests (DPI awareness, UAC, SxS),
//! and `.rsrc` icon data so FavorOS can configure and present Windows apps
//! seamlessly without manual Wine configuration.

pub mod builder;
pub mod ico;

pub use ico::{encode_rgba_png, ico_bytes_to_png};

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use thiserror::Error;

const DOS_MAGIC: u16 = 0x5A4D; // "MZ"
const PE_SIGNATURE: u32 = 0x0000_4550; // "PE\0\0"
const OPT_MAGIC_PE32: u16 = 0x010B;
const OPT_MAGIC_PE32_PLUS: u16 = 0x020B;

const MACHINE_I386: u16 = 0x014C;
const MACHINE_AMD64: u16 = 0x8664;
const MACHINE_ARM64: u16 = 0xAA64;

const IMAGE_FILE_LARGE_ADDRESS_AWARE: u16 = 0x0020;
const IMAGE_FILE_DLL: u16 = 0x2000;

const DIR_IMPORT: usize = 1;
const DIR_RESOURCE: usize = 2;
const DIR_DELAY_IMPORT: usize = 13;
const DIR_CLR_RUNTIME: usize = 14;

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;
const RT_MANIFEST: u32 = 24;

#[derive(Debug, Error)]
pub enum PeError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("file is too small to be a valid PE binary")]
    TooSmall,
    #[error("invalid DOS magic (expected 'MZ')")]
    InvalidDosMagic,
    #[error("invalid PE signature (expected 'PE\\0\\0')")]
    InvalidPeSignature,
    #[error("unsupported PE optional header magic: 0x{0:04x}")]
    UnsupportedOptionalMagic(u16),
    #[error("corrupted PE structure: {0}")]
    Malformed(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeArch {
    X86,
    X64,
    Arm64,
    Unknown(u16),
}

impl PeArch {
    pub fn as_str(&self) -> &'static str {
        match self {
            PeArch::X86 => "x86 (32-bit)",
            PeArch::X64 => "x86_64 (64-bit)",
            PeArch::Arm64 => "ARM64",
            PeArch::Unknown(_) => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeSubsystem {
    Native,
    WindowsGui,
    WindowsCui,
    EfiApplication,
    Other(u16),
}

impl PeSubsystem {
    fn from_raw(v: u16) -> Self {
        match v {
            1 => PeSubsystem::Native,
            2 => PeSubsystem::WindowsGui,
            3 => PeSubsystem::WindowsCui,
            10 => PeSubsystem::EfiApplication,
            other => PeSubsystem::Other(other),
        }
    }

    pub fn is_gui(&self) -> bool {
        matches!(self, PeSubsystem::WindowsGui)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DpiAwareness {
    Unaware,
    System,
    PerMonitor,
    PerMonitorV2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionLevel {
    AsInvoker,
    HighestAvailable,
    RequireAdministrator,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestInfo {
    pub raw_xml: String,
    pub dpi_awareness: Option<DpiAwareness>,
    pub execution_level: Option<ExecutionLevel>,
    pub dependent_assemblies: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportEntry {
    pub dll_name: String,
    pub delay_loaded: bool,
    pub functions: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionInfo {
    pub name: [u8; 8],
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub raw_size: u32,
    pub raw_offset: u32,
    pub characteristics: u32,
}

impl SectionInfo {
    pub fn name_str(&self) -> String {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(8);
        String::from_utf8_lossy(&self.name[..len]).into_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IconImage {
    pub id: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallerKind {
    InnoSetup,
    Nsis,
    WixBurn,
    GenericSetup,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeInfo {
    pub arch: PeArch,
    pub is_pe32_plus: bool,
    pub is_dll: bool,
    pub large_address_aware: bool,
    pub subsystem: PeSubsystem,
    pub os_version: (u16, u16),
    pub subsystem_version: (u16, u16),
    pub entry_point_rva: u32,
    pub image_base: u64,
    pub is_dotnet: bool,
    pub sections: Vec<SectionInfo>,
    pub imports: Vec<ImportEntry>,
    pub manifest: Option<ManifestInfo>,
    /// `ProductName` of the version resource.
    pub product: Option<String>,
    pub icons: Vec<IconImage>,
    pub group_icon_raw: Option<Vec<u8>>,
    /// All `RT_GROUP_ICON` payloads in resource directory order (index 0 == `group_icon_raw`).
    pub group_icons: Vec<Vec<u8>>,
    pub installer_kind: Option<InstallerKind>,
}

impl PeInfo {
    /// Parses a PE file from disk.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, PeError> {
        let bytes = fs::read(path.as_ref())?;
        let mut info = Self::parse(&bytes)?;
        if info.installer_kind.is_none() {
            if let Some(name) = path.as_ref().file_name().and_then(|s| s.to_str()) {
                let lower = name.to_ascii_lowercase();
                if lower.contains("setup") || lower.contains("install") || lower.contains("unins") {
                    if info
                        .manifest
                        .as_ref()
                        .and_then(|m| m.execution_level)
                        == Some(ExecutionLevel::RequireAdministrator)
                    {
                        info.installer_kind = Some(InstallerKind::GenericSetup);
                    }
                }
            }
        }
        Ok(info)
    }

    /// Parses a PE32 or PE32+ binary from raw bytes.
    pub fn parse(data: &[u8]) -> Result<Self, PeError> {
        if data.len() < 0x40 {
            return Err(PeError::TooSmall);
        }
        if read_u16(data, 0)? != DOS_MAGIC {
            return Err(PeError::InvalidDosMagic);
        }

        let pe_offset = read_u32(data, 0x3C)? as usize;
        if pe_offset
            .checked_add(24)
            .map_or(true, |end| end > data.len())
        {
            return Err(PeError::Malformed("PE header offset out of bounds"));
        }
        if read_u32(data, pe_offset)? != PE_SIGNATURE {
            return Err(PeError::InvalidPeSignature);
        }

        let coff = pe_offset + 4;
        let machine = read_u16(data, coff)?;
        let num_sections = read_u16(data, coff + 2)? as usize;
        let opt_size = read_u16(data, coff + 16)? as usize;
        let characteristics = read_u16(data, coff + 18)?;

        let arch = match machine {
            MACHINE_I386 => PeArch::X86,
            MACHINE_AMD64 => PeArch::X64,
            MACHINE_ARM64 => PeArch::Arm64,
            other => PeArch::Unknown(other),
        };
        let is_dll = (characteristics & IMAGE_FILE_DLL) != 0;
        let large_address_aware = (characteristics & IMAGE_FILE_LARGE_ADDRESS_AWARE) != 0;

        let opt_start = coff + 20;
        let opt_end = opt_start
            .checked_add(opt_size)
            .ok_or(PeError::Malformed("optional header overflow"))?;
        if opt_end > data.len() || opt_size < 96 {
            return Err(PeError::Malformed("optional header truncated"));
        }

        let opt_magic = read_u16(data, opt_start)?;
        let (
            is_pe32_plus,
            entry_point_rva,
            image_base,
            os_version,
            subsystem_version,
            subsystem,
            dir_offset,
            num_rvas,
        ) = match opt_magic {
            OPT_MAGIC_PE32 => {
                if opt_size < 96 {
                    return Err(PeError::Malformed("PE32 optional header too small"));
                }
                let ep = read_u32(data, opt_start + 16)?;
                let base = read_u32(data, opt_start + 28)? as u64;
                let os_maj = read_u16(data, opt_start + 40)?;
                let os_min = read_u16(data, opt_start + 42)?;
                let sub_maj = read_u16(data, opt_start + 48)?;
                let sub_min = read_u16(data, opt_start + 50)?;
                let sub = PeSubsystem::from_raw(read_u16(data, opt_start + 68)?);
                let num_rvas = read_u32(data, opt_start + 92)? as usize;
                (
                    false,
                    ep,
                    base,
                    (os_maj, os_min),
                    (sub_maj, sub_min),
                    sub,
                    opt_start + 96,
                    num_rvas.min(16),
                )
            }
            OPT_MAGIC_PE32_PLUS => {
                if opt_size < 112 {
                    return Err(PeError::Malformed("PE32+ optional header too small"));
                }
                let ep = read_u32(data, opt_start + 16)?;
                let base = read_u64(data, opt_start + 24)?;
                let os_maj = read_u16(data, opt_start + 40)?;
                let os_min = read_u16(data, opt_start + 42)?;
                let sub_maj = read_u16(data, opt_start + 48)?;
                let sub_min = read_u16(data, opt_start + 50)?;
                let sub = PeSubsystem::from_raw(read_u16(data, opt_start + 68)?);
                let num_rvas = read_u32(data, opt_start + 108)? as usize;
                (
                    true,
                    ep,
                    base,
                    (os_maj, os_min),
                    (sub_maj, sub_min),
                    sub,
                    opt_start + 112,
                    num_rvas.min(16),
                )
            }
            other => return Err(PeError::UnsupportedOptionalMagic(other)),
        };

        let mut dirs = [(0u32, 0u32); 16];
        for (i, slot) in dirs.iter_mut().enumerate().take(num_rvas) {
            let off = dir_offset + i * 8;
            if off + 8 <= opt_end {
                *slot = (read_u32(data, off)?, read_u32(data, off + 4)?);
            }
        }

        // Parse section headers
        let mut sections = Vec::with_capacity(num_sections.min(128));
        for i in 0..num_sections {
            let off = opt_end + i * 40;
            if off + 40 > data.len() {
                return Err(PeError::Malformed("section table truncated"));
            }
            let mut name = [0u8; 8];
            name.copy_from_slice(&data[off..off + 8]);
            sections.push(SectionInfo {
                name,
                virtual_size: read_u32(data, off + 8)?,
                virtual_address: read_u32(data, off + 12)?,
                raw_size: read_u32(data, off + 16)?,
                raw_offset: read_u32(data, off + 20)?,
                characteristics: read_u32(data, off + 36)?,
            });
        }

        let mut imports = Vec::new();
        if dirs[DIR_IMPORT].0 != 0 {
            parse_imports(data, &sections, dirs[DIR_IMPORT].0, is_pe32_plus, &mut imports);
        }
        if dirs[DIR_DELAY_IMPORT].0 != 0 {
            parse_delay_imports(
                data,
                &sections,
                dirs[DIR_DELAY_IMPORT].0,
                is_pe32_plus,
                image_base,
                &mut imports,
            );
        }

        let is_dotnet = dirs[DIR_CLR_RUNTIME].0 != 0 && dirs[DIR_CLR_RUNTIME].1 != 0
            || imports
                .iter()
                .any(|imp| imp.dll_name.eq_ignore_ascii_case("mscoree.dll"));

        let mut manifest = None;
        let mut product = None;
        let mut icons = Vec::new();
        let mut group_icons = Vec::new();
        if dirs[DIR_RESOURCE].0 != 0 {
            parse_resources(
                data,
                &sections,
                dirs[DIR_RESOURCE].0,
                &mut manifest,
                &mut product,
                &mut icons,
                &mut group_icons,
            );
        }
        let group_icon_raw = group_icons.first().cloned();

        let installer_kind = detect_installer(data, &sections, manifest.as_ref());

        Ok(PeInfo {
            arch,
            is_pe32_plus,
            is_dll,
            large_address_aware,
            subsystem,
            os_version,
            subsystem_version,
            entry_point_rva,
            image_base,
            is_dotnet,
            sections,
            imports,
            manifest,
            product,
            icons,
            group_icon_raw,
            group_icons,
            installer_kind,
        })
    }

    /// Returns lowercase names of all imported DLLs (normal + delay-loaded).
    pub fn imported_dlls_lower(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .imports
            .iter()
            .map(|i| i.dll_name.to_ascii_lowercase())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Reconstructs a standalone `.ico` file from the default (index 0) `RT_GROUP_ICON` resource.
    pub fn extract_ico_bytes(&self) -> Option<Vec<u8>> {
        self.extract_ico_bytes_for_index(0)
    }

    /// Reconstructs a standalone `.ico` file from the `group_index`-th `RT_GROUP_ICON` resource.
    pub fn extract_ico_bytes_for_index(&self, group_index: usize) -> Option<Vec<u8>> {
        let grp = self
            .group_icons
            .get(group_index)
            .or(self.group_icon_raw.as_ref())?;
        if grp.len() < 6 {
            return None;
        }
        let reserved = u16::from_le_bytes([grp[0], grp[1]]);
        let icon_type = u16::from_le_bytes([grp[2], grp[3]]);
        let count = u16::from_le_bytes([grp[4], grp[5]]) as usize;
        if reserved != 0 || icon_type != 1 || count == 0 {
            return None;
        }

        let icon_map: HashMap<u32, &[u8]> = self
            .icons
            .iter()
            .map(|ic| (ic.id & 0xFFFF, ic.data.as_slice()))
            .collect();

        // Each GRPICONDIRENTRY is 14 bytes; ICO ICONDIRENTRY is 16 bytes.
        let mut entries = Vec::new();
        for i in 0..count {
            let off = 6 + i * 14;
            if off + 14 > grp.len() {
                break;
            }
            let id = u16::from_le_bytes([grp[off + 12], grp[off + 13]]) as u32;
            if let Some(&img_bytes) = icon_map.get(&id) {
                entries.push((&grp[off..off + 12], img_bytes));
            }
        }
        if entries.is_empty() {
            return None;
        }

        let header_size = 6 + entries.len() * 16;
        let total_size: usize = header_size + entries.iter().map(|(_, b)| b.len()).sum::<usize>();
        let mut ico = Vec::with_capacity(total_size);
        ico.extend_from_slice(&0u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&(entries.len() as u16).to_le_bytes());

        let mut img_offset = header_size as u32;
        for (meta12, img) in &entries {
            // Copy first 8 bytes (width, height, colors, reserved, planes, bitcount),
            // write exact image byte size (4 bytes) and file offset (4 bytes).
            ico.extend_from_slice(&meta12[0..8]);
            ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
            ico.extend_from_slice(&img_offset.to_le_bytes());
            img_offset = img_offset.saturating_add(img.len() as u32);
        }
        for (_, img) in &entries {
            ico.extend_from_slice(img);
        }
        Some(ico)
    }

    /// Extracts the highest-resolution PNG icon from the default `RT_GROUP_ICON`, falling back
    /// to directly inspecting `RT_ICON` payloads if no valid group header exists.
    pub fn extract_best_png(&self) -> Option<Vec<u8>> {
        self.extract_best_png_for_index(0)
    }

    /// Extracts the highest-resolution PNG icon for the `group_index`-th `RT_GROUP_ICON`.
    pub fn extract_best_png_for_index(&self, group_index: usize) -> Option<Vec<u8>> {
        if let Some(ico) = self.extract_ico_bytes_for_index(group_index) {
            if let Some(png) = ico::ico_bytes_to_png(&ico) {
                return Some(png);
            }
        }
        if group_index != 0 {
            if let Some(ico) = self.extract_ico_bytes_for_index(0) {
                if let Some(png) = ico::ico_bytes_to_png(&ico) {
                    return Some(png);
                }
            }
        }
        // Fallback: pick best decodable RT_ICON directly.
        let mut best: Option<ico::IconFrame> = None;
        for ic in &self.icons {
            if let Some(frame) = ico::decode_icon_payload(&ic.data, None) {
                if best.as_ref().map_or(true, |cur| frame.score() > cur.score()) {
                    best = Some(frame);
                }
            }
        }
        best.and_then(ico::IconFrame::into_png)
    }
}

fn rva_to_offset(sections: &[SectionInfo], rva: u32) -> Option<usize> {
    for s in sections {
        let span = s.virtual_size.max(s.raw_size);
        if rva >= s.virtual_address && rva < s.virtual_address.saturating_add(span) {
            let delta = rva - s.virtual_address;
            if delta < s.raw_size {
                return s.raw_offset.checked_add(delta).map(|v| v as usize);
            }
        }
    }
    None
}

fn read_cstr(data: &[u8], offset: usize) -> Option<String> {
    if offset >= data.len() {
        return None;
    }
    let slice = &data[offset..];
    let len = slice.iter().position(|&b| b == 0).unwrap_or(slice.len().min(256));
    Some(String::from_utf8_lossy(&slice[..len]).into_owned())
}

fn parse_imports(
    data: &[u8],
    sections: &[SectionInfo],
    import_rva: u32,
    is_pe32_plus: bool,
    out: &mut Vec<ImportEntry>,
) {
    let Some(mut desc_off) = rva_to_offset(sections, import_rva) else {
        return;
    };
    for _ in 0..512 {
        if desc_off + 20 > data.len() {
            break;
        }
        let orig_first_thunk = read_u32(data, desc_off).unwrap_or(0);
        let name_rva = read_u32(data, desc_off + 12).unwrap_or(0);
        let first_thunk = read_u32(data, desc_off + 16).unwrap_or(0);
        if orig_first_thunk == 0 && name_rva == 0 && first_thunk == 0 {
            break;
        }
        if let Some(name_off) = rva_to_offset(sections, name_rva) {
            if let Some(dll_name) = read_cstr(data, name_off) {
                let thunk_rva = if orig_first_thunk != 0 {
                    orig_first_thunk
                } else {
                    first_thunk
                };
                let functions = parse_thunk_list(data, sections, thunk_rva, is_pe32_plus);
                out.push(ImportEntry {
                    dll_name,
                    delay_loaded: false,
                    functions,
                });
            }
        }
        desc_off += 20;
    }
}

fn parse_delay_imports(
    data: &[u8],
    sections: &[SectionInfo],
    delay_rva: u32,
    is_pe32_plus: bool,
    image_base: u64,
    out: &mut Vec<ImportEntry>,
) {
    let Some(mut desc_off) = rva_to_offset(sections, delay_rva) else {
        return;
    };
    for _ in 0..256 {
        if desc_off + 32 > data.len() {
            break;
        }
        let attrs = read_u32(data, desc_off).unwrap_or(0);
        let raw_name = read_u32(data, desc_off + 4).unwrap_or(0);
        let raw_int = read_u32(data, desc_off + 16).unwrap_or(0);
        if raw_name == 0 {
            break;
        }
        let to_rva = |val: u32| -> u32 {
            if (attrs & 1) != 0 {
                val // RVA-based (modern PE)
            } else {
                (val as u64).saturating_sub(image_base) as u32 // VA-based (legacy PE32)
            }
        };
        let name_rva = to_rva(raw_name);
        if let Some(name_off) = rva_to_offset(sections, name_rva) {
            if let Some(dll_name) = read_cstr(data, name_off) {
                let functions = if raw_int != 0 {
                    parse_thunk_list(data, sections, to_rva(raw_int), is_pe32_plus)
                } else {
                    Vec::new()
                };
                out.push(ImportEntry {
                    dll_name,
                    delay_loaded: true,
                    functions,
                });
            }
        }
        desc_off += 32;
    }
}

fn parse_thunk_list(
    data: &[u8],
    sections: &[SectionInfo],
    thunk_rva: u32,
    is_pe32_plus: bool,
) -> Vec<String> {
    let mut funcs = Vec::new();
    let Some(mut off) = rva_to_offset(sections, thunk_rva) else {
        return funcs;
    };
    let step = if is_pe32_plus { 8 } else { 4 };
    for _ in 0..4096 {
        if off + step > data.len() {
            break;
        }
        let val = if is_pe32_plus {
            read_u64(data, off).unwrap_or(0)
        } else {
            read_u32(data, off).unwrap_or(0) as u64
        };
        if val == 0 {
            break;
        }
        let is_ordinal = if is_pe32_plus {
            (val & (1u64 << 63)) != 0
        } else {
            (val & (1u64 << 31)) != 0
        };
        if is_ordinal {
            funcs.push(format!("#{}", val & 0xFFFF));
        } else if let Some(hint_off) = rva_to_offset(sections, val as u32) {
            if let Some(fn_name) = read_cstr(data, hint_off + 2) {
                funcs.push(fn_name);
            }
        }
        off += step;
    }
    funcs
}

fn parse_resources(
    data: &[u8],
    sections: &[SectionInfo],
    rsrc_rva: u32,
    manifest_out: &mut Option<ManifestInfo>,
    product_out: &mut Option<String>,
    icons_out: &mut Vec<IconImage>,
    group_icons_out: &mut Vec<Vec<u8>>,
) {
    let Some(rsrc_base) = rva_to_offset(sections, rsrc_rva) else {
        return;
    };
    for (type_id, type_is_dir, type_off) in read_rsrc_dir(data, rsrc_base, 0) {
        if !type_is_dir {
            continue;
        }
        if !matches!(type_id, RT_MANIFEST | RT_VERSION | RT_ICON | RT_GROUP_ICON) {
            continue;
        }
        for (name_id, name_is_dir, name_off) in read_rsrc_dir(data, rsrc_base, type_off) {
            if !name_is_dir {
                continue;
            }
            for (_lang_id, lang_is_dir, data_entry_off) in read_rsrc_dir(data, rsrc_base, name_off)
            {
                if lang_is_dir {
                    continue;
                }
                let entry_abs = rsrc_base + data_entry_off as usize;
                if entry_abs + 16 > data.len() {
                    continue;
                }
                let data_rva = read_u32(data, entry_abs).unwrap_or(0);
                let size = read_u32(data, entry_abs + 4).unwrap_or(0) as usize;
                let Some(payload_off) = rva_to_offset(sections, data_rva) else {
                    continue;
                };
                if payload_off + size > data.len() {
                    continue;
                }
                let payload = &data[payload_off..payload_off + size];
                match type_id {
                    RT_MANIFEST if manifest_out.is_none() => {
                        let raw = String::from_utf8_lossy(payload).trim_start_matches('\u{feff}').to_string();
                        *manifest_out = Some(parse_manifest_xml(raw));
                    }
                    RT_VERSION if product_out.is_none() => *product_out = product_name(payload),
                    RT_ICON => {
                        icons_out.push(IconImage {
                            id: name_id,
                            data: payload.to_vec(),
                        });
                    }
                    RT_GROUP_ICON => {
                        group_icons_out.push(payload.to_vec());
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The value of `ProductName`: text after its key, both UTF-16, the value aligned to four bytes.
fn product_name(version: &[u8]) -> Option<String> {
    let units: Vec<u16> = version.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    let key: Vec<u16> = "ProductName\0".encode_utf16().collect();
    let mut at = units.windows(key.len()).position(|w| w == key)? + key.len();
    at += at % 2;
    let value = units.get(at..)?;
    let end = value.iter().position(|&u| u == 0)?;
    (end > 0).then(|| String::from_utf16_lossy(&value[..end]))
}

fn read_rsrc_dir(data: &[u8], rsrc_base: usize, rel_offset: u32) -> Vec<(u32, bool, u32)> {
    let mut entries = Vec::new();
    let dir_off = match rsrc_base.checked_add(rel_offset as usize) {
        Some(v) if v + 16 <= data.len() => v,
        _ => return entries,
    };
    let num_named = read_u16(data, dir_off + 12).unwrap_or(0) as usize;
    let num_id = read_u16(data, dir_off + 14).unwrap_or(0) as usize;
    let total = (num_named + num_id).min(4096);
    for i in 0..total {
        let e_off = dir_off + 16 + i * 8;
        if e_off + 8 > data.len() {
            break;
        }
        let name_or_id = read_u32(data, e_off).unwrap_or(0);
        let offset_to_data = read_u32(data, e_off + 4).unwrap_or(0);
        let is_dir = (offset_to_data & 0x8000_0000) != 0;
        let clean_off = offset_to_data & 0x7FFF_FFFF;
        entries.push((name_or_id, is_dir, clean_off));
    }
    entries
}

fn parse_manifest_xml(raw_xml: String) -> ManifestInfo {
    let lower = raw_xml.to_ascii_lowercase();

    let dpi_awareness = if lower.contains("permonitorv2") {
        Some(DpiAwareness::PerMonitorV2)
    } else if lower.contains("permonitor") || lower.contains("true/pm") {
        Some(DpiAwareness::PerMonitor)
    } else if lower.contains("<dpiaware>true</dpiaware>")
        || lower.contains("dpiaware>true<")
        || lower.contains(">system<")
    {
        Some(DpiAwareness::System)
    } else if lower.contains("<dpiaware>false</dpiaware>") || lower.contains(">unaware<") {
        Some(DpiAwareness::Unaware)
    } else {
        None
    };

    let execution_level = if lower.contains("requireadministrator") {
        Some(ExecutionLevel::RequireAdministrator)
    } else if lower.contains("highestavailable") {
        Some(ExecutionLevel::HighestAvailable)
    } else if lower.contains("asinvoker") {
        Some(ExecutionLevel::AsInvoker)
    } else {
        None
    };

    let mut dependent_assemblies = Vec::new();
    let mut rest = raw_xml.as_str();
    while let Some(idx) = rest.find("assemblyIdentity") {
        let after = &rest[idx + "assemblyIdentity".len()..];
        let tag_end = after.find('>').unwrap_or(after.len());
        let tag = &after[..tag_end];
        if let Some(name) = extract_xml_attr(tag, "name") {
            if !dependent_assemblies.contains(&name) {
                dependent_assemblies.push(name);
            }
        }
        rest = &after[tag_end..];
    }

    ManifestInfo {
        raw_xml,
        dpi_awareness,
        execution_level,
        dependent_assemblies,
    }
}

fn extract_xml_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=");
    let pos = tag.find(&needle)?;
    let after = tag[pos + needle.len()..].trim_start();
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let val_start = &after[1..];
    let end = val_start.find(quote)?;
    Some(val_start[..end].to_string())
}

fn detect_installer(
    data: &[u8],
    sections: &[SectionInfo],
    manifest: Option<&ManifestInfo>,
) -> Option<InstallerKind> {
    for s in sections {
        let name = s.name_str();
        if name == ".wixburn" {
            return Some(InstallerKind::WixBurn);
        }
        if name == ".ndata" {
            return Some(InstallerKind::Nsis);
        }
    }
    if let Some(m) = manifest {
        let lower = m.raw_xml.to_ascii_lowercase();
        if lower.contains("inno setup") {
            return Some(InstallerKind::InnoSetup);
        }
        if lower.contains("nullsoft") || lower.contains("nsis") {
            return Some(InstallerKind::Nsis);
        }
    }
    if find_subslice(data, b"Inno Setup Setup Data") {
        return Some(InstallerKind::InnoSetup);
    }
    if find_subslice(data, b"NullsoftInst") {
        return Some(InstallerKind::Nsis);
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    // Scan only up to the first 512 KiB for fast heuristic detection.
    let limit = haystack.len().min(512 * 1024);
    haystack[..limit]
        .windows(needle.len())
        .any(|w| w == needle)
}

fn read_u16(data: &[u8], off: usize) -> Result<u16, PeError> {
    let b = data
        .get(off..off + 2)
        .ok_or(PeError::Malformed("u16 read out of bounds"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32(data: &[u8], off: usize) -> Result<u32, PeError> {
    let b = data
        .get(off..off + 4)
        .ok_or(PeError::Malformed("u32 read out of bounds"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64(data: &[u8], off: usize) -> Result<u64, PeError> {
    let b = data
        .get(off..off + 8)
        .ok_or(PeError::Malformed("u64 read out of bounds"))?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::PeBuilder;

    #[test]
    fn reads_the_name_of_the_product() {
        let wide = |t: &str| t.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        // Length, length of the value, type; the key takes 24 bytes, so the value starts at 32.
        let block = |value: &str| [vec![0; 6], wide("ProductName\0"), vec![0; 2], wide(value), wide("\0")].concat();
        assert_eq!(product_name(&block("BattlEye Launcher")).as_deref(), Some("BattlEye Launcher"));
        assert_eq!(product_name(&block("")), None);
        assert_eq!(product_name(&wide("ProductName\0")), None);
        assert_eq!(product_name(b"odd"), None);
    }

    #[test]
    fn parses_pe64_with_imports_manifest_and_icon() {
        let fake_png_icon = b"\x89PNG\r\n\x1a\nFAKEICONDATA".to_vec();
        let manifest_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"/>
    </dependentAssembly>
  </dependency>
</assembly>"#;

        let bytes = PeBuilder::new_x64_gui()
            .add_import("kernel32.dll", &["ExitProcess", "GetModuleHandleW"])
            .add_import("d3d11.dll", &["D3D11CreateDevice"])
            .add_import("vcruntime140.dll", &["__C_specific_handler"])
            .with_manifest(manifest_xml)
            .with_icon(1, 32, 32, fake_png_icon.clone())
            .build();

        let info = PeInfo::parse(&bytes).expect("valid PE64");
        assert_eq!(info.arch, PeArch::X64);
        assert!(info.is_pe32_plus);
        assert!(info.subsystem.is_gui());
        assert!(!info.is_dll);
        assert_eq!(info.imports.len(), 3);
        assert_eq!(
            info.imported_dlls_lower(),
            vec!["d3d11.dll", "kernel32.dll", "vcruntime140.dll"]
        );
        assert_eq!(
            info.imports[0].functions,
            vec!["ExitProcess", "GetModuleHandleW"]
        );

        let manifest = info.manifest.as_ref().expect("manifest present");
        assert_eq!(manifest.dpi_awareness, Some(DpiAwareness::PerMonitorV2));
        assert_eq!(
            manifest.execution_level,
            Some(ExecutionLevel::RequireAdministrator)
        );
        assert_eq!(
            manifest.dependent_assemblies,
            vec!["Microsoft.Windows.Common-Controls"]
        );

        assert_eq!(info.icons.len(), 1);
        assert_eq!(info.icons[0].data, fake_png_icon);
        let ico = info.extract_ico_bytes().expect("valid ICO reconstruction");
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 1, 0]);
        assert!(ico.ends_with(&fake_png_icon));
    }

    #[test]
    fn parses_pe32_console_dotnet() {
        let bytes = PeBuilder::new_x86_console()
            .add_import("mscoree.dll", &["_CorExeMain"])
            .with_dotnet_header()
            .build();
        let info = PeInfo::parse(&bytes).expect("valid PE32");
        assert_eq!(info.arch, PeArch::X86);
        assert!(!info.is_pe32_plus);
        assert_eq!(info.subsystem, PeSubsystem::WindowsCui);
        assert!(info.is_dotnet);
    }

    #[test]
    fn rejects_invalid_binary() {
        assert!(matches!(PeInfo::parse(b"NOT_A_PE"), Err(PeError::TooSmall)));
        let mut bad = vec![0u8; 128];
        bad[0..2].copy_from_slice(b"EL");
        assert!(matches!(PeInfo::parse(&bad), Err(PeError::InvalidDosMagic)));
    }

    #[test]
    fn extracts_best_png_from_pe_resources() {
        let valid_png = encode_rgba_png(32, 32, &vec![0x7Fu8; 32 * 32 * 4]).unwrap();
        let bytes = PeBuilder::new_x64_gui()
            .with_icon(1, 32, 32, valid_png.clone())
            .build();
        let info = PeInfo::parse(&bytes).expect("valid PE64");
        let extracted = info.extract_best_png().expect("PNG icon extracted");
        assert_eq!(extracted, valid_png);
    }
}
