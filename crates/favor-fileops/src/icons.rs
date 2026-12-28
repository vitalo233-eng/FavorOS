//! Shared freedesktop icon lookup, custom icon overrides (`favor-config`),
//! executable menu registration («Add to apps menu»), and PE/ICO/AppImage icon extraction.

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use favor_config::{Icons as IconsConfig, Settings};

/// XDG data directories in priority order for icon and `.desktop` lookup.
/// Includes user data (`~/.local/share` — custom icons, `favorwin`, distrobox exports),
/// user & system Flatpak exports, and `$XDG_DATA_DIRS`.
pub fn default_data_dirs(favor_root: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !dirs.contains(&p) {
            dirs.push(p);
        }
    };

    let user_data = favor_config::user_data_dir();
    push_unique(user_data.clone());
    push_unique(user_data.join("flatpak/exports/share"));

    if let Some(root) = favor_root {
        push_unique(root.join("flatpak/exports/share"));
    } else {
        push_unique(favor_config::favor_root().join("flatpak/exports/share"));
    }
    push_unique(PathBuf::from("/var/lib/flatpak/exports/share"));

    for d in std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".into())
        .split(':')
    {
        if !d.is_empty() {
            push_unique(PathBuf::from(d));
        }
    }
    dirs
}

/// Finds an icon file for an `Icon=` value:
/// - absolute path
/// - icon themes (`hicolor`, `Adwaita`, `breeze`, `Papirus`) from largest/scalable down
/// - direct `<data_dir>/icons/<name>.{svg,png}` (used by some Flatpak/container exports)
/// - `<data_dir>/pixmaps/<name>.{svg,png,xpm}`
pub fn find_icon(dirs: &[PathBuf], icon: &str) -> Option<PathBuf> {
    let trimmed = icon.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }

    // Strip known raster/vector extensions if present in `Icon=` (e.g. `foo.png`).
    let stem = trimmed
        .strip_suffix(".png")
        .or_else(|| trimmed.strip_suffix(".svg"))
        .or_else(|| trimmed.strip_suffix(".xpm"))
        .unwrap_or(trimmed);

    const SIZES: [&str; 9] = [
        "scalable", "512x512", "256x256", "128x128", "96x96", "64x64", "48x48", "32x32", "24x24",
    ];
    const THEMES: [&str; 4] = ["hicolor", "Adwaita", "breeze", "Papirus"];

    for d in dirs {
        for theme in THEMES {
            for size in SIZES {
                for ext in ["svg", "png"] {
                    let f = d
                        .join("icons")
                        .join(theme)
                        .join(size)
                        .join("apps")
                        .join(format!("{stem}.{ext}"));
                    if f.is_file() {
                        return Some(f);
                    }
                }
            }
        }
        // Secondary theme categories (places/mimetypes/devices/categories/actions).
        for theme in ["hicolor", "Adwaita"] {
            for cat in ["categories", "mimetypes", "places", "devices", "actions"] {
                for size in ["scalable", "128x128", "64x64", "48x48", "32x32"] {
                    for ext in ["svg", "png"] {
                        let f = d
                            .join("icons")
                            .join(theme)
                            .join(size)
                            .join(cat)
                            .join(format!("{stem}.{ext}"));
                        if f.is_file() {
                            return Some(f);
                        }
                    }
                }
            }
        }
        // Direct icons/ and pixmaps/ directories (container / Flatpak / legacy exports).
        for ext in ["svg", "png"] {
            let f = d.join("icons").join(format!("{stem}.{ext}"));
            if f.is_file() {
                return Some(f);
            }
        }
        for ext in ["svg", "png", "xpm"] {
            let f = d.join("pixmaps").join(format!("{stem}.{ext}"));
            if f.is_file() {
                return Some(f);
            }
        }
    }
    None
}

/// Resolves an application icon, checking `favor-config` custom overrides first,
/// then falling back to `find_icon(dirs, icon_name)` and `find_icon(dirs, app_id)`.
pub fn resolve_icon_with_override(
    overrides: &IconsConfig,
    dirs: &[PathBuf],
    app_id: &str,
    icon_name: &str,
) -> Option<PathBuf> {
    for candidate in [app_id, icon_name] {
        if let Some(custom) = overrides.get(candidate) {
            let p = PathBuf::from(custom);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    find_icon(dirs, icon_name).or_else(|| find_icon(dirs, app_id))
}

/// Returns the canonical override key for a filesystem path:
/// - For a `.desktop` file inside an `applications/` directory, uses its normalized desktop id
///   so editing its icon in Properties updates the app menu, dock, and switcher too.
/// - For any other file/shortcut, uses its canonical absolute path string.
pub fn icon_key_for_file(path: &Path) -> String {
    let is_desktop = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("desktop"));
    if is_desktop {
        let in_apps = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "applications");
        if in_apps {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                return IconsConfig::normalize_key(stem);
            }
        }
    }
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canon.to_string_lossy().into_owned()
}

/// Fast cached lookup of `Settings.icons` (1 `stat` syscall per check).
pub fn cached_icon_overrides(favor_root: &Path) -> IconsConfig {
    type CacheState = Option<(PathBuf, Option<(SystemTime, u64)>, IconsConfig)>;
    static CACHE: Mutex<CacheState> = Mutex::new(None);

    let cfg_path = favor_config::settings_path(favor_root);
    let stamp = fs::metadata(&cfg_path)
        .ok()
        .and_then(|m| Some((m.modified().ok()?, m.len())));

    if let Ok(mut guard) = CACHE.lock() {
        if let Some((ref p, prev_stamp, ref icons)) = *guard {
            if p == &cfg_path && prev_stamp == stamp {
                return icons.clone();
            }
        }
        let loaded = Settings::load(favor_root).icons;
        *guard = Some((cfg_path, stamp, loaded.clone()));
        return loaded;
    }
    Settings::load(favor_root).icons
}

/// Copies/converts a user-chosen icon image (PNG, SVG, ICO, JPEG, WebP, BMP, GIF) into
/// `custom_dir/<id>.png` (or `.svg` if SVG rasterizer is absent) and persists the override
/// in `Settings.icons.overrides` under `favor_root`.
pub fn save_custom_icon(
    favor_root: &Path,
    custom_dir: &Path,
    key: &str,
    source_file: &Path,
) -> io::Result<PathBuf> {
    if !source_file.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("icon file not found: {}", source_file.display()),
        ));
    }
    favor_config::create_user_dir(custom_dir)?;
    chown_if_root(custom_dir);

    let stem = IconsConfig::safe_filename_stem(key);
    let dest_png = custom_dir.join(format!("{stem}.png"));
    let dest_svg = custom_dir.join(format!("{stem}.svg"));

    let ext = source_file
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let saved_path = match ext.as_str() {
        "svg" => {
            // Prefer rasterizing to PNG at 256px so ~/.local/share/icons/favor-custom/<id>.png
            // works everywhere (GTK, Qt, Slint, XDG), falling back to copying the SVG directly.
            let rasterized = Command::new("rsvg-convert")
                .args(["-w", "256", "-h", "256", "--keep-aspect-ratio", "-o"])
                .arg(&dest_png)
                .arg(source_file)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
                && dest_png.is_file();
            if rasterized {
                let _ = fs::remove_file(&dest_svg);
                dest_png
            } else {
                let _ = fs::remove_file(&dest_png);
                fs::copy(source_file, &dest_svg)?;
                dest_svg
            }
        }
        "ico" => {
            let bytes = fs::read(source_file)?;
            let png_bytes = ico_bytes_to_png(&bytes).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid or unsupported ICO file")
            })?;
            let _ = fs::remove_file(&dest_svg);
            fs::write(&dest_png, png_bytes)?;
            dest_png
        }
        _ => {
            let img = image::open(source_file).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("cannot decode icon: {e}"))
            })?;
            let resized = if img.width() > 512 || img.height() > 512 {
                img.thumbnail(512, 512)
            } else {
                img
            };
            let _ = fs::remove_file(&dest_svg);
            resized.save_with_format(&dest_png, image::ImageFormat::Png).map_err(|e| {
                io::Error::new(io::ErrorKind::Other, format!("cannot write PNG icon: {e}"))
            })?;
            dest_png
        }
    };

    chown_if_root(&saved_path);

    let mut settings = Settings::load(favor_root);
    settings
        .icons
        .set(key, saved_path.to_string_lossy().into_owned());
    settings.save(favor_root)?;
    Ok(saved_path)
}

/// Resets the custom icon override for `key`, deleting its copy inside `custom_dir`
/// and removing the entry from `Settings.icons.overrides`.
pub fn reset_custom_icon(favor_root: &Path, custom_dir: &Path, key: &str) -> io::Result<bool> {
    let mut settings = Settings::load(favor_root);
    let removed = settings.icons.remove(key);
    let Some(old_path) = removed else {
        return Ok(false);
    };
    let old = PathBuf::from(&old_path);
    if old.starts_with(custom_dir) && old.is_file() {
        let _ = fs::remove_file(&old);
    }
    settings.save(favor_root)?;
    Ok(true)
}

/// Pins an application desktop ID to `Settings.dock.pinned` if not already pinned.
pub fn pin_app_to_dock(favor_root: &Path, desktop_id: &str) -> io::Result<bool> {
    let clean = desktop_id
        .trim()
        .strip_suffix(".desktop")
        .or_else(|| desktop_id.trim().strip_suffix(".DESKTOP"))
        .unwrap_or(desktop_id.trim());
    if clean.is_empty() {
        return Ok(false);
    }
    let mut settings = Settings::load(favor_root);
    if settings
        .dock
        .pinned
        .iter()
        .any(|p| p.eq_ignore_ascii_case(clean))
    {
        return Ok(false);
    }
    settings.dock.pinned.push(clean.to_string());
    settings.save(favor_root)?;
    Ok(true)
}

/// Returns `true` if `path` is eligible for «Add to apps menu» in Files:
/// - ELF executable with `+x` bit
/// - `.AppImage`
/// - `.exe`
/// - `.desktop`
/// - `.sh` script with `+x` bit
pub fn can_add_to_apps_menu(path: &Path, is_dir: bool, mode: u32) -> bool {
    if is_dir {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "appimage" | "exe" | "desktop" => return true,
        "sh" => return (mode & 0o111) != 0,
        _ => {}
    }
    if (mode & 0o111) == 0 {
        return false;
    }
    is_elf_file(path)
}

fn is_elf_file(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == [0x7F, b'E', b'L', b'F']
}

/// Result of adding an executable or `.desktop` file to `~/.local/share/applications`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedMenuApp {
    pub desktop_id: String,
    pub desktop_path: PathBuf,
    pub name: String,
    pub icon_path: Option<PathBuf>,
}

/// Creates (or copies) a `.desktop` launcher in `apps_dir` for an executable file
/// (`.exe`, `.AppImage`, `.desktop`, `.sh` with `+x`, or ELF with `+x`).
pub fn add_file_to_apps_menu(
    path: &Path,
    apps_dir: &Path,
    icons_dir: &Path,
) -> io::Result<AddedMenuApp> {
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("file not found: {}", path.display()),
        ));
    }
    favor_config::create_user_dir(apps_dir)?;
    favor_config::create_user_dir(icons_dir)?;
    chown_if_root(apps_dir);
    chown_if_root(icons_dir);

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    // Case 1: `.desktop` file — copy directly into apps_dir.
    if ext == "desktop" {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("app.desktop")
            .to_string();
        let target = apps_dir.join(&file_name);
        if fs::canonicalize(path).ok() != fs::canonicalize(&target).ok() {
            fs::copy(path, &target)?;
            chown_if_root(&target);
        }
        let stem = target
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("app")
            .to_string();
        let parsed = crate::apps::parse_desktop_shortcut(&target, "en");
        let name = parsed
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| stem.clone());
        let icon_path = parsed
            .as_ref()
            .and_then(|s| find_icon(&default_data_dirs(None), &s.icon));
        return Ok(AddedMenuApp {
            desktop_id: stem,
            desktop_path: target,
            name,
            icon_path,
        });
    }

    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Application")
        .to_string();
    let slug = slugify_name(&name);
    let desktop_id = format!("favor-user-{slug}");
    let desktop_path = apps_dir.join(format!("{desktop_id}.desktop"));

    let (exec_line, icon_path, fallback_icon, wm_class) = match ext.as_str() {
        "exe" => {
            let icon_out = icons_dir.join(format!("{desktop_id}.png"));
            let extracted = extract_exe_icon_to_png(&canon, &icon_out).then_some(icon_out);
            let wm = canon
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase())
                .unwrap_or_default();
            (
                format!("favor-win {}", escape_exec_arg(&canon.to_string_lossy())),
                extracted,
                "application-x-ms-dos-executable",
                wm,
            )
        }
        "appimage" => {
            // Ensure the AppImage is executable so clicking it from the menu works immediately.
            if let Ok(meta) = fs::metadata(&canon) {
                let mode = meta.permissions().mode();
                if (mode & 0o111) == 0 {
                    let _ = fs::set_permissions(&canon, fs::Permissions::from_mode(mode | 0o755));
                }
            }
            let extracted = extract_appimage_icon(&canon, icons_dir, &desktop_id);
            (
                escape_exec_arg(&canon.to_string_lossy()),
                extracted,
                "application-x-executable",
                String::new(),
            )
        }
        "sh" => (
            escape_exec_arg(&canon.to_string_lossy()),
            None,
            "utilities-terminal",
            String::new(),
        ),
        _ => (
            escape_exec_arg(&canon.to_string_lossy()),
            None,
            "application-x-executable",
            String::new(),
        ),
    };

    let icon_field = icon_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| fallback_icon.to_string());

    let mut content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={}\n\
         Exec={}\n\
         Icon={}\n\
         Terminal=false\n\
         Categories=Utility;\n",
        name.replace(['\r', '\n'], " "),
        exec_line,
        icon_field.replace(['\r', '\n'], " "),
    );
    if !wm_class.is_empty() {
        content.push_str(&format!("StartupWMClass={wm_class}\n"));
    }

    fs::write(&desktop_path, content)?;
    chown_if_root(&desktop_path);

    Ok(AddedMenuApp {
        desktop_id,
        desktop_path,
        name,
        icon_path,
    })
}

/// Extracts the best PNG icon from a Windows `.exe` into `out_png`.
/// Uses `favor-win inspect --extract-png` when installed, falling back to an in-process
/// PE `.rsrc` icon extractor so it works in headless / test environments too.
pub fn extract_exe_icon_to_png(exe_path: &Path, out_png: &Path) -> bool {
    if let Some(parent) = out_png.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Some(png) = extract_pe_best_png(exe_path) {
        if fs::write(out_png, &png).is_ok() {
            chown_if_root(out_png);
            return true;
        }
    }
    // Fallback to `favor-win inspect --extract-png` CLI if available.
    let bin = if Path::new("/usr/bin/favor-win").is_file() {
        "/usr/bin/favor-win"
    } else {
        "favor-win"
    };
    let ok = Command::new(bin)
        .arg("inspect")
        .arg(exe_path)
        .arg("--extract-png")
        .arg(out_png)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok && out_png.is_file() {
        chown_if_root(out_png);
        return true;
    }
    false
}

/// Extracts `.DirIcon` (or top-level PNG/SVG icon) from an `.AppImage` bundle into `icons_dir`.
fn extract_appimage_icon(appimage: &Path, icons_dir: &Path, id: &str) -> Option<PathBuf> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!("favor-appimg-{}-{stamp}", std::process::id()));
    let _ = fs::create_dir_all(&tmp);

    // 1. Try `unsquashfs` at the AppImage's SquashFS offset (safe, never executes untrusted code).
    // (Never by running the AppImage itself: that would run a downloaded program just to show it.)
    crate::unpriv::give_to_session_user(&tmp);
    let extracted_file = try_extract_appimage_via_unsquashfs(appimage, &tmp);

    let result = extracted_file.and_then(|src| {
        let bytes = fs::read(&src).ok()?;
        if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
            let dst = icons_dir.join(format!("{id}.png"));
            fs::write(&dst, &bytes).ok()?;
            chown_if_root(&dst);
            return Some(dst);
        }
        let text_head = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]);
        if text_head.contains("<svg") {
            let dst = icons_dir.join(format!("{id}.svg"));
            fs::write(&dst, &bytes).ok()?;
            chown_if_root(&dst);
            return Some(dst);
        }
        if let Ok(img) = image::load_from_memory(&bytes) {
            let dst = icons_dir.join(format!("{id}.png"));
            img.save_with_format(&dst, image::ImageFormat::Png).ok()?;
            chown_if_root(&dst);
            return Some(dst);
        }
        None
    });

    let _ = fs::remove_dir_all(&tmp);
    result
}

pub(crate) fn find_squashfs_offset(path: &Path) -> Option<u64> {
    // Type-2 AppImages: an ELF runtime stub (typically 128–1024 KiB) followed by the SquashFS
    // image, which starts right after the ELF section headers. The runtime itself contains the
    // `hsqs` magic as a constant, so a plain search finds that first.
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 2 * 1024 * 1024];
    let n = f.read(&mut buf).ok()?;
    let slice = &buf[..n];
    let superblock_at = |o: usize| {
        slice.get(o..o + 4) == Some(b"hsqs".as_slice())
            && slice.get(o + 28..o + 32) == Some([4u8, 0, 0, 0].as_slice())
    };
    if slice.starts_with(b"\x7fELF") && slice.len() > 0x40 && slice[4] == 2 {
        let shoff = u64::from_le_bytes(slice[0x28..0x30].try_into().ok()?);
        let shentsize = u16::from_le_bytes([slice[0x3a], slice[0x3b]]) as u64;
        let shnum = u16::from_le_bytes([slice[0x3c], slice[0x3d]]) as u64;
        let end = shoff + shentsize * shnum;
        if superblock_at(end as usize) {
            return Some(end);
        }
    }
    (0..slice.len().saturating_sub(32)).find(|&o| superblock_at(o)).map(|p| p as u64)
}

fn try_extract_appimage_via_unsquashfs(appimage: &Path, tmp: &Path) -> Option<PathBuf> {
    let offset = find_squashfs_offset(appimage)?;
    let out_dir = tmp.join("sq");
    let ok = crate::unpriv::as_session_user(&mut Command::new("unsquashfs"))
        .arg("-o")
        .arg(offset.to_string())
        .arg("-d")
        .arg(&out_dir)
        .arg("-f")
        .arg(appimage)
        .arg(".DirIcon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return None;
    }
    let dir_icon = out_dir.join(".DirIcon");
    if dir_icon.is_file() {
        return Some(dir_icon);
    }
    // `.DirIcon` inside AppImages is often a relative symlink to `<app>.png` / `<app>.svg`.
    if let Ok(target) = fs::read_link(&dir_icon) {
        let target_str = target.to_string_lossy().trim_start_matches("./").to_string();
        let _ = crate::unpriv::as_session_user(&mut Command::new("unsquashfs"))
            .arg("-o")
            .arg(offset.to_string())
            .arg("-d")
            .arg(&out_dir)
            .arg("-f")
            .arg(appimage)
            .arg(&target_str)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let resolved = out_dir.join(&target_str);
        if resolved.is_file() {
            return Some(resolved);
        }
    }
    None
}


fn slugify_name(name: &str) -> String {
    let mut s = String::with_capacity(name.len());
    let mut last_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            s.push('-');
            last_dash = true;
        }
    }
    let trimmed = s.trim_matches('-').to_string();
    if !trimmed.is_empty() {
        return trimmed;
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in name.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("app-{h:012x}")
}

fn escape_exec_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '"' | '\\' | '$' | '`' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn chown_if_root(path: &Path) {
    // SAFETY: getuid() has no preconditions.
    if unsafe { libc::getuid() } != 0 {
        return;
    }
    if let Some((_, uid, gid, _)) = favor_config::session_account() {
        let _ = std::os::unix::fs::chown(path, Some(uid), Some(gid));
    }
}

// ---------- In-process ICO & PE `.rsrc` icon decoder (zero extra crate deps) ----------

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Decodes a standalone `.ico` binary into the highest-resolution PNG bytes.
pub fn ico_bytes_to_png(ico: &[u8]) -> Option<Vec<u8>> {
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let icon_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || (icon_type != 1 && icon_type != 2) || count == 0 {
        return None;
    }
    let mut best: Option<((u32, u16, u8), Vec<u8>)> = None;
    for i in 0..count.min(256) {
        let off = 6 + i * 16;
        if off + 16 > ico.len() {
            break;
        }
        let dir_w = if ico[off] == 0 { 256 } else { ico[off] as u32 };
        let dir_h = if ico[off + 1] == 0 { 256 } else { ico[off + 1] as u32 };
        let dir_bpp = u16::from_le_bytes([ico[off + 6], ico[off + 7]]);
        let img_size =
            u32::from_le_bytes([ico[off + 8], ico[off + 9], ico[off + 10], ico[off + 11]]) as usize;
        let img_off =
            u32::from_le_bytes([ico[off + 12], ico[off + 13], ico[off + 14], ico[off + 15]])
                as usize;
        let Some(end) = img_off.checked_add(img_size) else {
            continue;
        };
        if end > ico.len() {
            continue;
        }
        if let Some((score, png)) = decode_icon_entry_to_png(&ico[img_off..end], Some((dir_w, dir_h, dir_bpp))) {
            if best.as_ref().map_or(true, |(s, _)| score > *s) {
                best = Some((score, png));
            }
        }
    }
    best.map(|(_, png)| png)
}

/// Extracts the best PNG icon directly from a PE `.exe`/`.dll` `.rsrc` section.
pub fn extract_pe_best_png(pe_path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(pe_path).ok()?;
    if meta.len() < 0x40 {
        return None;
    }
    let data = if meta.len() <= 32 * 1024 * 1024 {
        fs::read(pe_path).ok()?
    } else {
        // Big installers and games: only the headers and the resource section are read.
        read_pe_headers_and_resources(pe_path, meta.len())?
    };
    extract_pe_best_png_bytes(&data)
}

/// A small copy of a big PE file for icon lookup: its headers, then its resource section, with
/// that section's file offset pointed at the copy.
fn read_pe_headers_and_resources(path: &Path, file_len: u64) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let mut head = vec![0u8; (64 * 1024).min(file_len as usize)];
    f.read_exact(&mut head).ok()?;
    let u16_at = |b: &[u8], o: usize| Some(u16::from_le_bytes([*b.get(o)?, *b.get(o + 1)?]));
    let u32_at = |b: &[u8], o: usize| Some(u32::from_le_bytes([*b.get(o)?, *b.get(o + 1)?, *b.get(o + 2)?, *b.get(o + 3)?]));
    if u16_at(&head, 0)? != 0x5A4D {
        return None;
    }
    let pe_off = u32_at(&head, 0x3C)? as usize;
    if head.get(pe_off..pe_off + 4)? != b"PE\0\0" {
        return None;
    }
    let coff = pe_off + 4;
    let num_sections = u16_at(&head, coff + 2)? as usize;
    let opt_size = u16_at(&head, coff + 16)? as usize;
    let opt_start = coff + 20;
    let dir_off = match u16_at(&head, opt_start)? {
        0x010B => opt_start + 96,
        0x020B => opt_start + 112,
        _ => return None,
    };
    let rsrc_rva = u32_at(&head, dir_off + 16)?;
    if rsrc_rva == 0 {
        return None;
    }
    let table = opt_start + opt_size;
    let headers_end = table + num_sections.min(128) * 40;
    if headers_end > head.len() {
        return None;
    }
    for i in 0..num_sections.min(128) {
        let off = table + i * 40;
        let vsize = u32_at(&head, off + 8)?;
        let va = u32_at(&head, off + 12)?;
        let rsize = u32_at(&head, off + 16)?;
        let roff = u32_at(&head, off + 20)?;
        if rsrc_rva >= va && rsrc_rva < va.saturating_add(vsize.max(rsize)) {
            let len = (rsize as usize).min(64 * 1024 * 1024);
            if (roff as u64).saturating_add(len as u64) > file_len {
                return None;
            }
            let at = headers_end.next_multiple_of(512);
            let mut out = head[..headers_end].to_vec();
            out.resize(at + len, 0);
            f.seek(SeekFrom::Start(roff as u64)).ok()?;
            f.read_exact(&mut out[at..]).ok()?;
            out[off + 20..off + 24].copy_from_slice(&(at as u32).to_le_bytes());
            return Some(out);
        }
    }
    None
}

pub(crate) fn extract_pe_best_png_bytes(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 0x40 || u16::from_le_bytes([data[0], data[1]]) != 0x5A4D {
        return None;
    }
    let pe_off = u32::from_le_bytes([data[0x3C], data[0x3D], data[0x3E], data[0x3F]]) as usize;
    if pe_off.checked_add(24).is_none_or(|e| e > data.len()) {
        return None;
    }
    if &data[pe_off..pe_off + 4] != b"PE\0\0" {
        return None;
    }
    let coff = pe_off + 4;
    let num_sections = u16::from_le_bytes([data[coff + 2], data[coff + 3]]) as usize;
    let opt_size = u16::from_le_bytes([data[coff + 16], data[coff + 17]]) as usize;
    let opt_start = coff + 20;
    let opt_end = opt_start.checked_add(opt_size)?;
    if opt_end > data.len() || opt_size < 96 {
        return None;
    }
    let magic = u16::from_le_bytes([data[opt_start], data[opt_start + 1]]);
    let dir_off = match magic {
        0x010B => opt_start + 96,
        0x020B if opt_size >= 112 => opt_start + 112,
        _ => return None,
    };
    // Resource directory is index 2 (each entry is 8 bytes).
    if dir_off + 24 > opt_end {
        return None;
    }
    let rsrc_rva = u32::from_le_bytes([
        data[dir_off + 16],
        data[dir_off + 17],
        data[dir_off + 18],
        data[dir_off + 19],
    ]);
    if rsrc_rva == 0 {
        return None;
    }

    let mut sections = Vec::with_capacity(num_sections.min(128));
    for i in 0..num_sections.min(128) {
        let off = opt_end + i * 40;
        if off + 40 > data.len() {
            break;
        }
        let vsize = u32::from_le_bytes([data[off + 8], data[off + 9], data[off + 10], data[off + 11]]);
        let va = u32::from_le_bytes([data[off + 12], data[off + 13], data[off + 14], data[off + 15]]);
        let rsize = u32::from_le_bytes([data[off + 16], data[off + 17], data[off + 18], data[off + 19]]);
        let roff = u32::from_le_bytes([data[off + 20], data[off + 21], data[off + 22], data[off + 23]]);
        sections.push((va, vsize.max(rsize), rsize, roff));
    }

    let rva_to_off = |rva: u32| -> Option<usize> {
        for &(va, span, rsize, roff) in &sections {
            if rva >= va && rva < va.saturating_add(span) {
                let delta = rva - va;
                if delta < rsize {
                    return roff.checked_add(delta).map(|v| v as usize);
                }
            }
        }
        None
    };

    let rsrc_base = rva_to_off(rsrc_rva)?;
    let read_dir = |rel: u32| -> Vec<(u32, bool, u32)> {
        let mut out = Vec::new();
        let Some(dir) = rsrc_base.checked_add(rel as usize) else {
            return out;
        };
        if dir + 16 > data.len() {
            return out;
        }
        let n_named = u16::from_le_bytes([data[dir + 12], data[dir + 13]]) as usize;
        let n_id = u16::from_le_bytes([data[dir + 14], data[dir + 15]]) as usize;
        for i in 0..(n_named + n_id).min(4096) {
            let e = dir + 16 + i * 8;
            if e + 8 > data.len() {
                break;
            }
            let id = u32::from_le_bytes([data[e], data[e + 1], data[e + 2], data[e + 3]]);
            let off_raw = u32::from_le_bytes([data[e + 4], data[e + 5], data[e + 6], data[e + 7]]);
            out.push((id, (off_raw & 0x8000_0000) != 0, off_raw & 0x7FFF_FFFF));
        }
        out
    };

    let mut icons: std::collections::HashMap<u32, &[u8]> = std::collections::HashMap::new();
    let mut first_group: Option<&[u8]> = None;

    for (ty, is_dir, ty_off) in read_dir(0) {
        if !is_dir || (ty != 3 && ty != 14) {
            continue;
        }
        for (name_id, n_dir, n_off) in read_dir(ty_off) {
            if !n_dir {
                continue;
            }
            for (_lang, l_dir, d_off) in read_dir(n_off) {
                if l_dir {
                    continue;
                }
                let abs = rsrc_base.saturating_add(d_off as usize);
                if abs + 16 > data.len() {
                    continue;
                }
                let d_rva = u32::from_le_bytes([data[abs], data[abs + 1], data[abs + 2], data[abs + 3]]);
                let d_sz = u32::from_le_bytes([data[abs + 4], data[abs + 5], data[abs + 6], data[abs + 7]]) as usize;
                let Some(p_off) = rva_to_off(d_rva) else {
                    continue;
                };
                if p_off.checked_add(d_sz).is_none_or(|e| e > data.len()) {
                    continue;
                }
                let payload = &data[p_off..p_off + d_sz];
                if ty == 3 {
                    icons.insert(name_id & 0xFFFF, payload);
                } else if ty == 14 && first_group.is_none() {
                    first_group = Some(payload);
                }
            }
        }
    }

    let mut best: Option<((u32, u16, u8), Vec<u8>)> = None;
    if let Some(grp) = first_group {
        if grp.len() >= 6 && u16::from_le_bytes([grp[2], grp[3]]) == 1 {
            let count = u16::from_le_bytes([grp[4], grp[5]]) as usize;
            for i in 0..count.min(256) {
                let off = 6 + i * 14;
                if off + 14 > grp.len() {
                    break;
                }
                let w = if grp[off] == 0 { 256 } else { grp[off] as u32 };
                let h = if grp[off + 1] == 0 { 256 } else { grp[off + 1] as u32 };
                let bpp = u16::from_le_bytes([grp[off + 6], grp[off + 7]]);
                let id = u16::from_le_bytes([grp[off + 12], grp[off + 13]]) as u32;
                if let Some(&payload) = icons.get(&id) {
                    if let Some((score, png)) = decode_icon_entry_to_png(payload, Some((w, h, bpp))) {
                        if best.as_ref().map_or(true, |(s, _)| score > *s) {
                            best = Some((score, png));
                        }
                    }
                }
            }
        }
    }
    if best.is_none() {
        for &payload in icons.values() {
            if let Some((score, png)) = decode_icon_entry_to_png(payload, None) {
                if best.as_ref().map_or(true, |(s, _)| score > *s) {
                    best = Some((score, png));
                }
            }
        }
    }
    best.map(|(_, png)| png)
}

fn decode_icon_entry_to_png(
    raw: &[u8],
    hint: Option<(u32, u32, u16)>,
) -> Option<((u32, u16, u8), Vec<u8>)> {
    if raw.len() >= 24 && raw[..8] == PNG_MAGIC {
        let (w, h) = if &raw[12..16] == b"IHDR" {
            (
                u32::from_be_bytes([raw[16], raw[17], raw[18], raw[19]]),
                u32::from_be_bytes([raw[20], raw[21], raw[22], raw[23]]),
            )
        } else if let Some((w, h, _)) = hint {
            (w, h)
        } else {
            return None;
        };
        return Some(((w.min(h).min(512), 32, 1), raw.to_vec()));
    }
    decode_dib_to_png(raw)
}

fn decode_dib_to_png(raw: &[u8]) -> Option<((u32, u16, u8), Vec<u8>)> {
    if raw.len() < 40 {
        return None;
    }
    let hdr_size = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if hdr_size < 40 || hdr_size > raw.len() {
        return None;
    }
    let bi_w = i32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let bi_h = i32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    let bpp = u16::from_le_bytes([raw[14], raw[15]]);
    let comp = u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]);
    let clr_used = u32::from_le_bytes([raw[32], raw[33], raw[34], raw[35]]) as usize;
    if comp != 0 && !(comp == 3 && bpp == 32) {
        return None;
    }
    if bi_w <= 0 || bi_h == 0 {
        return None;
    }
    let width = bi_w as u32;
    let top_down = bi_h < 0;
    let total_h = bi_h.unsigned_abs();
    let height = if total_h >= 2 && total_h % 2 == 0 {
        total_h / 2
    } else {
        total_h
    };
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }
    let pal_entries = match bpp {
        1 => if clr_used > 0 { clr_used.min(2) } else { 2 },
        4 => if clr_used > 0 { clr_used.min(16) } else { 16 },
        8 => if clr_used > 0 { clr_used.min(256) } else { 256 },
        24 | 32 => clr_used.min(256),
        _ => return None,
    };
    let pal_off = hdr_size + if comp == 3 && hdr_size == 40 { 12 } else { 0 };
    let xor_off = pal_off.checked_add(pal_entries * 4)?;
    let xor_stride = ((width as usize * bpp as usize + 31) / 32) * 4;
    let and_off = xor_off.checked_add(xor_stride.checked_mul(height as usize)?)?;
    if and_off > raw.len() {
        return None;
    }
    let and_stride = ((width as usize + 31) / 32) * 4;
    let has_and = and_off
        .checked_add(and_stride.saturating_mul(height as usize))
        .is_some_and(|e| e <= raw.len());
    let palette = &raw[pal_off..xor_off];
    let xor_data = &raw[xor_off..and_off];
    let and_data = if has_and { &raw[and_off..] } else { &[] };

    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    let mut any_alpha = false;
    for y in 0..height as usize {
        let src_row = if top_down { y } else { (height as usize) - 1 - y };
        let row = &xor_data[src_row * xor_stride..(src_row + 1) * xor_stride];
        for x in 0..width as usize {
            let d = (y * width as usize + x) * 4;
            match bpp {
                32 => {
                    let s = x * 4;
                    if row[s + 3] != 0 {
                        any_alpha = true;
                    }
                    rgba[d] = row[s + 2];
                    rgba[d + 1] = row[s + 1];
                    rgba[d + 2] = row[s];
                    rgba[d + 3] = row[s + 3];
                }
                24 => {
                    let s = x * 3;
                    rgba[d] = row[s + 2];
                    rgba[d + 1] = row[s + 1];
                    rgba[d + 2] = row[s];
                    rgba[d + 3] = 0xFF;
                }
                8 | 4 | 1 => {
                    let idx = match bpp {
                        8 => row[x] as usize,
                        4 => {
                            let b = row[x / 2];
                            (if x % 2 == 0 { b >> 4 } else { b & 0x0F }) as usize
                        }
                        _ => ((row[x / 8] >> (7 - (x % 8))) & 1) as usize,
                    };
                    let p = idx * 4;
                    if p + 3 <= palette.len() {
                        rgba[d] = palette[p + 2];
                        rgba[d + 1] = palette[p + 1];
                        rgba[d + 2] = palette[p];
                        rgba[d + 3] = 0xFF;
                    } else {
                        rgba[d + 3] = 0xFF;
                    }
                }
                _ => return None,
            }
        }
    }
    if bpp < 32 || !any_alpha {
        for y in 0..height as usize {
            let src_row = if top_down { y } else { (height as usize) - 1 - y };
            for x in 0..width as usize {
                let d = (y * width as usize + x) * 4;
                if has_and {
                    let mb = and_data[src_row * and_stride + (x / 8)];
                    rgba[d + 3] = if ((mb >> (7 - (x % 8))) & 1) != 0 { 0 } else { 0xFF };
                } else if bpp == 32 && !any_alpha {
                    rgba[d + 3] = 0xFF;
                }
            }
        }
    }

    let img = image::RgbaImage::from_raw(width, height, rgba)?;
    let mut cursor = io::Cursor::new(Vec::new());
    img.write_to(&mut cursor, image::ImageFormat::Png).ok()?;
    Some(((width.min(height).min(512), bpp, 0), cursor.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_icon_resolves_hicolor_flatpak_and_overrides() {
        let tmp = std::env::temp_dir().join(format!("favor-fileops-icons-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let hicolor = tmp.join("icons/hicolor/64x64/apps");
        fs::create_dir_all(&hicolor).unwrap();
        let gimp_icon = hicolor.join("gimp.png");
        fs::write(&gimp_icon, b"PNG").unwrap();

        let custom = tmp.join("custom.png");
        fs::write(&custom, b"CUSTOM").unwrap();

        let dirs = vec![tmp.clone()];
        assert_eq!(find_icon(&dirs, "gimp").as_deref(), Some(gimp_icon.as_path()));
        assert_eq!(find_icon(&dirs, "gimp.png").as_deref(), Some(gimp_icon.as_path()));
        assert_eq!(
            find_icon(&dirs, custom.to_str().unwrap()).as_deref(),
            Some(custom.as_path())
        );

        let mut ov = IconsConfig::default();
        ov.set("gimp.desktop", custom.to_string_lossy().into_owned());
        assert_eq!(
            resolve_icon_with_override(&ov, &dirs, "gimp.desktop", "gimp").as_deref(),
            Some(custom.as_path())
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn can_add_to_apps_menu_checks_executables_and_creates_desktop() {
        let tmp = std::env::temp_dir().join(format!("favor-fileops-addmenu-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let sh = tmp.join("run.sh");
        fs::write(&sh, "#!/bin/sh\necho hi\n").unwrap();
        assert!(!can_add_to_apps_menu(&sh, false, 0o644));
        assert!(can_add_to_apps_menu(&sh, false, 0o755));

        let elf = tmp.join("mytool");
        fs::write(&elf, b"\x7fELF\x02\x01\x01\x00").unwrap();
        assert!(!can_add_to_apps_menu(&elf, false, 0o644));
        assert!(can_add_to_apps_menu(&elf, false, 0o755));

        let txt = tmp.join("notes.txt");
        fs::write(&txt, b"hello").unwrap();
        assert!(!can_add_to_apps_menu(&txt, false, 0o755));

        let exe = tmp.join("WinBox.exe");
        fs::write(&exe, b"MZ").unwrap();
        assert!(can_add_to_apps_menu(&exe, false, 0o644));

        let appimg = tmp.join("Obsidian.AppImage");
        fs::write(&appimg, b"ELF").unwrap();
        assert!(can_add_to_apps_menu(&appimg, false, 0o644));

        let apps_dir = tmp.join("applications");
        let icons_dir = tmp.join("icons");
        let added = add_file_to_apps_menu(&exe, &apps_dir, &icons_dir).unwrap();
        assert_eq!(added.name, "WinBox");
        assert!(added.desktop_path.is_file());
        let txt = fs::read_to_string(&added.desktop_path).unwrap();
        assert!(txt.contains("Exec=favor-win "));
        assert!(txt.contains("StartupWMClass=winbox.exe"));

        // Pin to dock persists cleanly into favor.toml.
        let root = tmp.join("favor-root");
        assert!(pin_app_to_dock(&root, &added.desktop_id).unwrap());
        assert!(!pin_app_to_dock(&root, &added.desktop_id).unwrap());
        let settings = Settings::load(&root);
        assert!(settings.dock.pinned.contains(&added.desktop_id));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn save_and_reset_custom_icon_updates_settings_and_converts_ico() {
        let tmp = std::env::temp_dir().join(format!("favor-fileops-customico-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // Build a valid 1-entry 8x8 PNG-in-ICO file.
        let mut png_buf = io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(8, 8, image::Rgba([0x20, 0x90, 0xF0, 0xFF]))
            .write_to(&mut png_buf, image::ImageFormat::Png)
            .unwrap();
        let png = png_buf.into_inner();
        let mut ico = Vec::new();
        ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
        ico.extend_from_slice(&[8, 8, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(&png);
        let src_ico = tmp.join("my.ico");
        fs::write(&src_ico, &ico).unwrap();

        let root = tmp.join("root");
        let custom_dir = tmp.join("favor-custom");
        let saved = save_custom_icon(&root, &custom_dir, "org.gnome.Calculator", &src_ico).unwrap();
        assert!(saved.is_file());
        assert_eq!(saved.extension().and_then(|e| e.to_str()), Some("png"));
        let s = Settings::load(&root);
        assert_eq!(
            s.icons.get("org.gnome.Calculator.desktop"),
            Some(saved.to_string_lossy().as_ref())
        );

        assert!(reset_custom_icon(&root, &custom_dir, "org.gnome.Calculator").unwrap());
        assert!(!saved.exists());
        assert!(!Settings::load(&root).icons.has_override("org.gnome.Calculator"));

        let _ = fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod pe_scan {
    /// Manual check: FAVOR_ICONSCAN_DIR=<dir> cargo test -p favor-fileops pe_icon_scan -- --ignored --nocapture
    #[test]
    #[ignore]
    fn pe_icon_scan() {
        let Ok(root) = std::env::var("FAVOR_ICONSCAN_DIR") else { return };
        let (mut ok, mut bad) = (0, 0);
        let mut stack = vec![std::path::PathBuf::from(root)];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    stack.push(p);
                    continue;
                }
                let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
                if !matches!(ext.as_str(), "exe" | "dll") {
                    continue;
                }
                // The partial read (used for big files) must find the same icon as the full one.
                if let (Ok(full), Ok(meta)) = (std::fs::read(&p), std::fs::metadata(&p)) {
                    let a = super::extract_pe_best_png_bytes(&full);
                    let b = super::read_pe_headers_and_resources(&p, meta.len()).and_then(|d| super::extract_pe_best_png_bytes(&d));
                    if a.is_some() && a != b {
                        println!("PARTIAL-DIFFERS {}", p.display());
                    }
                }
                if super::extract_pe_best_png(&p).is_some() {
                    ok += 1;
                } else {
                    bad += 1;
                    if ext == "exe" {
                        println!("NOICON {}", p.display());
                    }
                }
            }
        }
        println!("ok={ok} bad={bad}");
    }
}
