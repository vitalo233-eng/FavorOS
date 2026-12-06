//! WiLi OS Explorer model: Windows-native directory browsing (`C:\`, `D:\`, ...),
//! PE metadata inspection, and live icon extraction from `.exe` `.rsrc` sections.

use iced::widget::image;
use std::fs;
use std::path::{Path, PathBuf};
use winos_compat::{CompatDb, LaunchProfile};
use winos_pe::builder::PeBuilder;
use winos_pe::PeInfo;
use winos_sysroot::WinSysroot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplorerLocation {
    ThisPc,
    RecycleBin,
    Directory {
        linux_path: PathBuf,
        win_path: String,
    },
}

impl ExplorerLocation {
    pub fn display_address(&self) -> String {
        match self {
            ExplorerLocation::ThisPc => "Этот компьютер".to_string(),
            ExplorerLocation::RecycleBin => r"C:\$Recycle.Bin".to_string(),
            ExplorerLocation::Directory { win_path, .. } => win_path.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortField {
    Name,
    Modified,
    Size,
    Kind,
}

#[derive(Debug, Clone)]
pub struct RecycleEntry {
    pub stored_name: String,
    pub display_name: String,
    pub stored_path: PathBuf,
    pub meta_path: PathBuf,
    pub original_linux_path: PathBuf,
    pub original_win_path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Folder,
    Executable,
    MsiInstaller,
    BatchScript,
    Shortcut,
    File,
}

impl ItemKind {
    pub fn label_ru(&self) -> &'static str {
        match self {
            ItemKind::Folder => "Папка",
            ItemKind::Executable => "Приложение",
            ItemKind::MsiInstaller => "Установщик",
            ItemKind::BatchScript => "Пакетный файл",
            ItemKind::Shortcut => "Ярлык",
            ItemKind::File => "Файл",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExplorerItem {
    pub name: String,
    pub linux_path: PathBuf,
    pub win_path: String,
    pub kind: ItemKind,
    pub size_bytes: u64,
    pub modified: Option<std::time::SystemTime>,
    #[allow(dead_code)]
    pub pe_info: Option<PeInfo>,
    pub compat_profile: Option<LaunchProfile>,
    pub icon_handle: Option<image::Handle>,
}

/// Lists items in a Linux directory mapped inside WiLi OS (`C:\...`, `D:\...`),
/// automatically inspecting `.exe` binaries and extracting embedded icons.
pub fn list_directory(
    dir: &Path,
    sysroot: &WinSysroot,
    compat_db: &CompatDb,
) -> Vec<ExplorerItem> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let meta = entry.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size_bytes = if is_dir {
            0
        } else {
            meta.as_ref().map(|m| m.len()).unwrap_or(0)
        };

        let kind = if is_dir {
            ItemKind::Folder
        } else {
            classify_extension(&path)
        };

        let win_path = sysroot
            .linux_to_win(&path)
            .unwrap_or_else(|| path.to_string_lossy().into_owned());

        let (pe_info, compat_profile, icon_handle) = if kind == ItemKind::Executable {
            match PeInfo::from_file(&path) {
                Ok(pe) => {
                    let profile = compat_db.build_profile(&name, &pe);
                    let icon = extract_png_icon_handle(&pe);
                    (Some(pe), Some(profile), icon)
                }
                Err(_) => (None, None, None),
            }
        } else {
            (None, None, None)
        };

        items.push(ExplorerItem {
            name,
            linux_path: path,
            win_path,
            kind,
            size_bytes,
            modified: meta.as_ref().and_then(|m| m.modified().ok()),
            pe_info,
            compat_profile,
            icon_handle,
        });
    }

    // Windows Explorer ordering: folders first, then files alphabetically.
    items.sort_by(|a, b| {
        let a_dir = a.kind == ItemKind::Folder;
        let b_dir = b.kind == ItemKind::Folder;
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

fn classify_extension(path: &Path) -> ItemKind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("exe") => ItemKind::Executable,
        Some("msi") => ItemKind::MsiInstaller,
        Some("bat") | Some("cmd") => ItemKind::BatchScript,
        Some("lnk") => ItemKind::Shortcut,
        _ => ItemKind::File,
    }
}

fn is_valid_png(bytes: &[u8]) -> bool {
    if bytes.len() < 33 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || &bytes[12..16] != b"IHDR" {
        return false;
    }
    // Walk PNG chunks and verify CRC32 on every chunk so corrupted PE icon resources never panic iced_tiny_skia
    let mut off = 8usize;
    let mut saw_ihdr = false;
    let mut saw_iend = false;
    while off + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]) as usize;
        let chunk_end = match off.checked_add(12).and_then(|v| v.checked_add(len)) {
            Some(end) if end <= bytes.len() => end,
            _ => return false,
        };
        let ctype = &bytes[off + 4..off + 8];
        let expected_crc = u32::from_be_bytes([
            bytes[chunk_end - 4],
            bytes[chunk_end - 3],
            bytes[chunk_end - 2],
            bytes[chunk_end - 1],
        ]);
        if crc32(&bytes[off + 4..chunk_end - 4]) != expected_crc {
            return false;
        }
        if ctype == b"IHDR" {
            if len < 8 {
                return false;
            }
            let w = u32::from_be_bytes([bytes[off + 8], bytes[off + 9], bytes[off + 10], bytes[off + 11]]);
            let h = u32::from_be_bytes([bytes[off + 12], bytes[off + 13], bytes[off + 14], bytes[off + 15]]);
            if w < 16 || h < 16 || w > 512 || h > 512 {
                return false;
            }
            saw_ihdr = true;
        } else if ctype == b"IEND" {
            saw_iend = true;
            break;
        }
        off = chunk_end;
    }
    saw_ihdr && saw_iend
}

/// Extracts an embedded PNG icon from `PeInfo` into an Iced image handle.
pub fn extract_png_icon_handle(pe: &PeInfo) -> Option<image::Handle> {
    // Prefer a validated native PNG payload inside RT_ICON (Vista+ 32x32/64x64/256x256 icons)
    for icon in &pe.icons {
        if is_valid_png(&icon.data) {
            return Some(image::Handle::from_bytes(icon.data.clone()));
        }
    }
    None
}

/// Seeds realistic demo `.exe` files (with real valid 32x32 PNG icons embedded in `.rsrc`)
/// into `C:\Program Files` and `C:\Users\<user>\Desktop` if none exist yet.
pub fn ensure_demo_apps(sysroot: &WinSysroot, user_name: &str) {
    let pf = sysroot.drive_c().join("Program Files");
    let desktop = sysroot.drive_c().join(format!("Users/{user_name}/Desktop"));
    let _ = fs::create_dir_all(&pf);
    let _ = fs::create_dir_all(&desktop);

    let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#;

    let demos: [(&str, [u8; 3], [u8; 3], &str, u8); 3] = [
        ("WiLi_DX12_Game.exe", [37, 99, 235], [6, 182, 212], "dx12", 0),
        ("Studio_DX11.exe", [147, 51, 234], [236, 72, 153], "dx11", 1),
        ("DotNetUtility.exe", [16, 185, 129], [20, 184, 166], "dotnet", 2),
    ];

    for (filename, c1, c2, kind, glyph) in demos {
        let target_pf = pf.join(filename);
        let target_desk = desktop.join(filename);
        let png_icon = make_app_icon_png(c1, c2, glyph);
        let bytes = match kind {
            "dx12" => PeBuilder::new_x64_gui()
                .add_import("kernel32.dll", &["ExitProcess", "CreateFileW"])
                .add_import("d3d12.dll", &["D3D12CreateDevice"])
                .add_import("dxgi.dll", &["CreateDXGIFactory2"])
                .add_import("vcruntime140.dll", &["__C_specific_handler"])
                .with_manifest(manifest)
                .with_icon(1, 64, 64, png_icon)
                .build(),
            "dx11" => PeBuilder::new_x64_gui()
                .add_import("kernel32.dll", &["ExitProcess"])
                .add_import("d3d11.dll", &["D3D11CreateDevice"])
                .add_import("mfplat.dll", &["MFStartup"])
                .add_import("vcruntime140.dll", &["__C_specific_handler"])
                .with_manifest(manifest)
                .with_icon(1, 64, 64, png_icon)
                .build(),
            _ => PeBuilder::new_x86_console()
                .add_import("mscoree.dll", &["_CorExeMain"])
                .with_dotnet_header()
                .with_icon(1, 64, 64, png_icon)
                .build(),
        };
        let needs_update = |p: &Path| {
            fs::metadata(p).map(|m| m.len() != bytes.len() as u64).unwrap_or(true)
        };
        if needs_update(&target_pf) {
            let _ = fs::write(&target_pf, &bytes);
        }
        if needs_update(&target_desk) {
            let _ = fs::write(&target_desk, &bytes);
        }
    }
}

/// Generates a real, spec-compliant 64x64 RGBA PNG squircle app icon with glossy lighting
/// and distinct geometric emblems (0 = Play/Game, 1 = Studio Diamond, 2 = Code/Tool).
pub fn make_app_icon_png(top_rgb: [u8; 3], bot_rgb: [u8; 3], glyph: u8) -> Vec<u8> {
    const W: u32 = 64;
    const H: u32 = 64;

    let mut raw = Vec::with_capacity((H * (1 + W * 4)) as usize);
    for y in 0..H {
        raw.push(0); // Filter: None
        let fy = y as f32 / (H - 1) as f32;
        for x in 0..W {
            let fx = x as f32 / (W - 1) as f32;

            // Smooth anti-aliased rounded square (radius 15px on 64x64)
            let cx = (x as f32 - 31.5).abs() - 16.5;
            let cy = (y as f32 - 31.5).abs() - 16.5;
            let dist = (cx.max(0.0).powi(2) + cy.max(0.0).powi(2)).sqrt() - 14.5;
            let alpha = (0.5 - dist).clamp(0.0, 1.0);
            if alpha <= 0.001 {
                raw.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            let t = (fx * 0.35 + fy * 0.65).clamp(0.0, 1.0);
            let sheen = (-((fx - 0.25).powi(2) + (fy - 0.18).powi(2)) * 4.0).exp() * 44.0;
            let rim = if dist > -1.4 { 34.0 } else { 0.0 };

            let mut r = top_rgb[0] as f32 * (1.0 - t) + bot_rgb[0] as f32 * t + sheen + rim;
            let mut g = top_rgb[1] as f32 * (1.0 - t) + bot_rgb[1] as f32 * t + sheen + rim;
            let mut b = top_rgb[2] as f32 * (1.0 - t) + bot_rgb[2] as f32 * t + sheen + rim;

            let dx = x as f32 - 31.5;
            let dy = y as f32 - 31.5;
            let in_glyph = match glyph {
                0 => {
                    // Clean modern Play triangle
                    dx >= -9.0 && dx <= 12.0 && dy.abs() <= (12.0 - dx) * 0.62
                }
                1 => {
                    // Layered Studio diamond / prism
                    let d = dx.abs() + dy.abs();
                    (d <= 16.0 && d >= 9.0) || d <= 5.0
                }
                _ => {
                    // Clean 4-dot grid / utility emblem
                    let qx = (dx.abs() - 6.5).abs();
                    let qy = (dy.abs() - 6.5).abs();
                    qx <= 4.2 && qy <= 4.2
                }
            };

            if in_glyph {
                r = r * 0.10 + 250.0 * 0.90;
                g = g * 0.10 + 252.0 * 0.90;
                b = b * 0.10 + 255.0 * 0.90;
            }

            raw.extend_from_slice(&[
                r.clamp(0.0, 255.0) as u8,
                g.clamp(0.0, 255.0) as u8,
                b.clamp(0.0, 255.0) as u8,
                (alpha * 255.0) as u8,
            ]);
        }
    }

    let len = raw.len() as u16;
    let nlen = !len;
    let mut zlib = Vec::with_capacity(raw.len() + 11);
    zlib.push(0x78);
    zlib.push(0x01);
    zlib.push(0x01);
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&nlen.to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&W.to_be_bytes());
    ihdr.extend_from_slice(&H.to_be_bytes());
    ihdr.push(8);
    ihdr.push(6);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

// ---------- Real File Operations & Recycle Bin (C:\$Recycle.Bin) ----------

impl ExplorerItem {
    /// Тип для колонки «Тип»: «Папка», «Приложение», «Файл PNG» …
    pub fn type_label(&self) -> String {
        if self.kind != ItemKind::File {
            return self.kind.label_ru().to_string();
        }
        match self.linux_path.extension().and_then(|e| e.to_str()) {
            Some(ext) if !ext.is_empty() => format!("Файл {}", ext.to_uppercase()),
            _ => "Файл".to_string(),
        }
    }
}

/// Папки всегда сверху (как в Проводнике Windows), внутри групп — по выбранной колонке.
pub fn sort_items(items: &mut [ExplorerItem], field: SortField, descending: bool) {
    items.sort_by(|a, b| {
        let a_dir = a.kind == ItemKind::Folder;
        let b_dir = b.kind == ItemKind::Folder;
        let by_name = || a.name.to_lowercase().cmp(&b.name.to_lowercase());
        let ord = match field {
            SortField::Name => by_name(),
            SortField::Modified => a.modified.cmp(&b.modified).then_with(by_name),
            SortField::Size => a.size_bytes.cmp(&b.size_bytes).then_with(by_name),
            SortField::Kind => a.type_label().cmp(&b.type_label()).then_with(by_name),
        };
        b_dir
            .cmp(&a_dir)
            .then(if descending { ord.reverse() } else { ord })
    });
}

pub fn create_new_folder(dir: &Path, base_name: &str) -> std::io::Result<PathBuf> {
    let mut candidate = dir.join(base_name);
    let mut n = 2usize;
    while candidate.exists() {
        candidate = dir.join(format!("{base_name} ({n})"));
        n += 1;
    }
    fs::create_dir_all(&candidate)?;
    Ok(candidate)
}

pub fn rename_entry(path: &Path, new_name: &str) -> std::io::Result<PathBuf> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() || trimmed.contains(['/', '\\']) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Недопустимое имя файла",
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Нет родительской папки")
    })?;
    let target = parent.join(trimmed);
    if target.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "Файл с таким именем уже существует",
        ));
    }
    fs::rename(path, &target)?;
    Ok(target)
}

pub fn paste_entry(src: &Path, dst_dir: &Path, cut: bool) -> std::io::Result<PathBuf> {
    let file_name = src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("item");
    let mut dst = dst_dir.join(file_name);
    if dst.exists() {
        let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or(file_name);
        let ext = src.extension().and_then(|s| s.to_str());
        let mut n = 1usize;
        while dst.exists() {
            let name = match ext {
                Some(e) => format!("{stem} — копия{}.{e}", if n == 1 { String::new() } else { format!(" ({n})") }),
                None => format!("{stem} — копия{}", if n == 1 { String::new() } else { format!(" ({n})") }),
            };
            dst = dst_dir.join(name);
            n += 1;
        }
    }

    if cut {
        if fs::rename(src, &dst).is_ok() {
            return Ok(dst);
        }
    }
    copy_recursive(src, &dst)?;
    if cut {
        if src.is_dir() {
            let _ = fs::remove_dir_all(src);
        } else {
            let _ = fs::remove_file(src);
        }
    }
    Ok(dst)
}

fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        fs::copy(src, dst)?;
    }
    Ok(())
}

pub fn recycle_bin_dir(sysroot: &WinSysroot) -> PathBuf {
    sysroot.drive_c().join("$Recycle.Bin")
}

pub fn move_to_recycle_bin(sysroot: &WinSysroot, path: &Path) -> std::io::Result<PathBuf> {
    let bin = recycle_bin_dir(sysroot);
    fs::create_dir_all(&bin)?;

    let orig_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("deleted");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let stored_name = format!("{stamp}__{orig_name}");
    let stored_path = bin.join(&stored_name);
    let meta_path = bin.join(format!("{stored_name}.winos_meta"));

    let orig_abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if fs::rename(path, &stored_path).is_err() {
        copy_recursive(path, &stored_path)?;
        if path.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    fs::write(&meta_path, orig_abs.to_string_lossy().as_bytes())?;
    Ok(stored_path)
}

pub fn list_recycle_bin(sysroot: &WinSysroot) -> Vec<RecycleEntry> {
    let bin = recycle_bin_dir(sysroot);
    let Ok(entries) = fs::read_dir(&bin) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        if name.ends_with(".winos_meta") {
            continue;
        }
        let meta_path = bin.join(format!("{name}.winos_meta"));
        let orig_linux = fs::read_to_string(&meta_path)
            .ok()
            .map(|s| PathBuf::from(s.trim()))
            .unwrap_or_else(|| sysroot.drive_c().join("Users/User/Desktop").join(&name));
        let orig_win = sysroot
            .linux_to_win(&orig_linux)
            .unwrap_or_else(|| orig_linux.to_string_lossy().into_owned());
        let display_name = name
            .split_once("__")
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_else(|| name.clone());
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        out.push(RecycleEntry {
            stored_name: name,
            display_name,
            stored_path: path,
            meta_path,
            original_linux_path: orig_linux,
            original_win_path: orig_win,
            size_bytes,
        });
    }
    out.sort_by(|a, b| b.stored_name.cmp(&a.stored_name));
    out
}

pub fn restore_from_recycle_bin(entry: &RecycleEntry) -> std::io::Result<PathBuf> {
    if let Some(parent) = entry.original_linux_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(&entry.stored_path, &entry.original_linux_path).is_err() {
        copy_recursive(&entry.stored_path, &entry.original_linux_path)?;
        if entry.stored_path.is_dir() {
            fs::remove_dir_all(&entry.stored_path)?;
        } else {
            fs::remove_file(&entry.stored_path)?;
        }
    }
    let _ = fs::remove_file(&entry.meta_path);
    Ok(entry.original_linux_path.clone())
}

pub fn empty_recycle_bin(sysroot: &WinSysroot) -> std::io::Result<()> {
    let bin = recycle_bin_dir(sysroot);
    if bin.exists() {
        for entry in fs::read_dir(&bin)?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = fs::remove_dir_all(p);
            } else {
                let _ = fs::remove_file(p);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_demos_and_extracts_real_png_icons_from_pe() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("winos"), "User");
        sys.initialize().unwrap();
        ensure_demo_apps(&sys, "User");

        let db = CompatDb::load_default().unwrap();
        let items = list_directory(&sys.drive_c().join("Program Files"), &sys, &db);
        assert_eq!(items.len(), 3);
        for item in &items {
            assert_eq!(item.kind, ItemKind::Executable);
            assert!(item.pe_info.is_some());
            assert!(item.compat_profile.is_some());
            assert!(item.icon_handle.is_some(), "expected PNG icon in {}", item.name);
        }
    }

    #[test]
    fn real_file_ops_and_recycle_bin_restore_work() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("winos"), "User");
        sys.initialize().unwrap();

        let docs = sys.drive_c().join("Users/User/Documents");
        let folder = create_new_folder(&docs, "Проект").unwrap();
        assert!(folder.is_dir());

        let renamed = rename_entry(&folder, "WiLi OS_Docs").unwrap();
        assert!(renamed.is_dir());

        let file = renamed.join("notes.txt");
        fs::write(&file, b"hello winos").unwrap();
        let copied = paste_entry(&file, &docs, false).unwrap();
        assert!(copied.is_file());

        move_to_recycle_bin(&sys, &copied).unwrap();
        assert!(!copied.exists());

        let trash = list_recycle_bin(&sys);
        assert_eq!(trash.len(), 1);
        assert_eq!(trash[0].display_name, "notes.txt");

        restore_from_recycle_bin(&trash[0]).unwrap();
        assert!(copied.exists());
        assert!(list_recycle_bin(&sys).is_empty());
    }
}
