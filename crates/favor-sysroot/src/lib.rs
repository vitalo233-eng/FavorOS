//! Unified `C:\` system root manager for FavorOS.
//!
//! Replaces the traditional Wine "prefix per app" model with a single,
//! OS-managed Windows filesystem layout (`C:\Windows`, `C:\Program Files`,
//! `C:\Users`, etc.) backed by ext4/f2fs `casefold` when available and
//! case-insensitive path resolution as a universal fallback.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

/// The drive letter of the home folders and what it points to.
pub const HOME_DRIVE: char = 'H';
const HOME_ROOT: &str = "/home";
use thiserror::Error;

const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
const FS_IOC_SETFLAGS: libc::c_ulong = 0x4008_6602;
const FS_CASEFOLD_FL: libc::c_long = 0x4000_0000;

#[derive(Debug, Error)]
pub enum SysrootError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid Windows path: {0}")]
    InvalidWindowsPath(String),
    #[error("unknown drive letter: {0}:")]
    UnknownDrive(char),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SysrootStatus {
    pub root_dir: PathBuf,
    pub drive_c: PathBuf,
    pub shader_cache: PathBuf,
    pub runtime_dir: PathBuf,
    pub user_name: String,
    pub casefold_enabled: bool,
    pub drive_z_hidden: bool,
    pub mounted_drives: BTreeMap<char, PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartMenuEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_shortcut: bool,
    pub target_hint: Option<String>,
    #[serde(default)]
    pub icon_location: Option<String>,
    #[serde(default)]
    pub icon_index: i32,
    #[serde(default)]
    pub from_desktop: bool,
}

/// Parsed fields from a Microsoft Shell Link (`.lnk`) binary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LnkInfo {
    pub target_path: Option<String>,
    pub relative_path: Option<String>,
    pub working_dir: Option<String>,
    pub arguments: Option<String>,
    pub icon_location: Option<String>,
    pub icon_index: i32,
    pub description: Option<String>,
    /// `System.Title`: the name of the link in a jump list.
    pub title: Option<String>,
    /// `System.AppUserModel.ID`.
    pub app_id: Option<String>,
    /// `System.AppUserModel.IsDestListSeparator`.
    pub separator: bool,
    /// Bytes the link takes: jump lists keep links one after another.
    pub size: usize,
}

/// Represents the unified FavorOS system disk (`C:\`) and associated drive mappings.
#[derive(Debug, Clone)]
pub struct WinSysroot {
    root_dir: PathBuf,
    user_name: String,
    extra_drives: BTreeMap<char, PathBuf>,
}

/// `/home` is `C:\Users` mounted a second time (favor-init): the same folder under two names, which
/// a path comparison cannot see. `home` and `users` are the same folder when device and inode match.
fn home_to_win(path: &Path, home: &Path, users: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let rel = path.strip_prefix(home).ok()?;
    let (h, u) = (fs::metadata(home).ok()?, fs::metadata(users).ok()?);
    if (h.dev(), h.ino()) != (u.dev(), u.ino()) {
        return None;
    }
    let mut win = String::from("C:\\Users");
    for c in rel.components() {
        win.push('\\');
        win.push_str(&c.as_os_str().to_string_lossy());
    }
    Some(win)
}

impl WinSysroot {
    pub fn new(root_dir: impl Into<PathBuf>, user_name: impl Into<String>) -> Self {
        Self {
            root_dir: root_dir.into(),
            user_name: user_name.into(),
            extra_drives: BTreeMap::new(),
        }
    }

    /// Resolves the default FavorOS root directory (`FAVOR_ROOT` env var or `/var/lib/favoros` / `~/.local/share/favoros`).
    pub fn default_root() -> PathBuf {
        if let Ok(env) = std::env::var("FAVOR_ROOT") {
            if !env.trim().is_empty() {
                return PathBuf::from(env);
            }
        }
        if Path::new("/etc/favor-release").exists() {
            return PathBuf::from("/var/lib/favoros");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".local/share/favoros");
        }
        PathBuf::from("/var/lib/favoros")
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn user_name(&self) -> &str {
        &self.user_name
    }

    pub fn drive_c(&self) -> PathBuf {
        self.root_dir.join("drive_c")
    }

    pub fn dosdevices_dir(&self) -> PathBuf {
        self.root_dir.join("dosdevices")
    }

    /// Wine prefix (WINEPREFIX): registry and settings of the desktop user. Wine only runs
    /// in a prefix its user owns, so it is a folder of its own (owned by the user), with
    /// `drive_c` and `dosdevices` pointing back at the shared C:\ and drive letters.
    pub fn wine_prefix(&self) -> PathBuf {
        self.root_dir.join("wineprefix")
    }

    /// Creates the prefix layout and moves the registry of an older install (prefix = root
    /// folder) into it. Returns the prefix path.
    pub fn ensure_wine_prefix(&self) -> std::io::Result<PathBuf> {
        let pfx = self.wine_prefix();
        fs::create_dir_all(&pfx)?;
        for (name, target) in [("drive_c", "../drive_c"), ("dosdevices", "../dosdevices")] {
            let link = pfx.join(name);
            if fs::symlink_metadata(&link).is_err() {
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, &link)?;
            }
        }
        for f in ["system.reg", "user.reg", "userdef.reg", ".update-timestamp"] {
            let old = self.root_dir.join(f);
            let new = pfx.join(f);
            if old.is_file() && !new.exists() {
                fs::rename(&old, &new)?;
            }
        }
        self.ensure_windows_fonts();
        Ok(pfx)
    }

    /// Puts the font files every Windows has into `C:\Windows\Fonts`, as links to the
    /// metric-compatible free fonts of the system. Many programs open such a file by its path
    /// (FL Studio's FLEX reads `Verdana.ttf`, others `arial.ttf`) and fail without it. A file the
    /// user or a program put there is never replaced.
    pub fn ensure_windows_fonts(&self) {
        self.ensure_windows_fonts_from(Path::new("/usr/share/fonts/truetype"));
    }

    fn ensure_windows_fonts_from(&self, fonts: &Path) {
        let dir = self.drive_c().join("windows/Fonts");
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        for (name, target) in WINDOWS_FONT_FILES {
            let link = dir.join(name);
            let src = fonts.join(target);
            if fs::symlink_metadata(&link).is_ok() || !src.is_file() {
                continue;
            }
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(&src, &link);
        }
    }

    pub fn shader_cache_dir(&self) -> PathBuf {
        self.root_dir.join("cache/shaders")
    }

    /// The Direct3D 12 layer opens its cache as a Windows path, so the folder is on drive C.
    pub fn d3d12_cache_dir(&self) -> PathBuf {
        self.drive_c().join("ProgramData/FavorOS/ShaderCache")
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.root_dir.join("runtime")
    }

    pub fn compat_db_path(&self) -> PathBuf {
        self.drive_c().join("windows/FavorOS/compat-db.toml")
    }

    /// Registers an additional Windows drive letter (e.g. `D` -> `/mnt/usb`).
    pub fn register_drive(&mut self, letter: char, target: impl Into<PathBuf>) {
        let upper = letter.to_ascii_uppercase();
        if upper != 'C' && upper.is_ascii_alphabetic() {
            self.extra_drives.insert(upper, target.into());
        }
    }

    /// Initializes the unified `C:\` tree, attempts to enable Linux `casefold`,
    /// creates clean `dosdevices` links, and explicitly hides `Z:\`.
    pub fn initialize(&self) -> Result<SysrootStatus, SysrootError> {
        fs::create_dir_all(&self.root_dir)?;
        let drive_c = self.drive_c();
        let freshly_created = !drive_c.exists();
        fs::create_dir_all(&drive_c)?;

        // Attempt to enable ext4/f2fs casefold on an empty drive_c directory.
        if freshly_created {
            let _ = try_enable_casefold(&drive_c);
        }

        let user_base = format!("Users/{}", self.user_name);
        let required_dirs = [
            "windows/system32",
            "windows/syswow64",
            "windows/Fonts",
            "windows/temp",
            "windows/FavorOS",
            "Program Files",
            "Program Files (x86)",
            "ProgramData/Microsoft/Windows/Start Menu/Programs",
        ];
        // Where the file system tells large and small letters apart, everybody has to mean one folder.
        one_folder(&drive_c, "windows");
        for name in ["system32", "syswow64", "Fonts", "temp", "FavorOS"] {
            one_folder(&drive_c.join("windows"), name);
        }
        for rel in required_dirs {
            fs::create_dir_all(drive_c.join(rel))?;
        }

        let user_dirs = [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Music",
            "Videos",
            "AppData/Local/Temp",
            "AppData/Roaming/Microsoft/Windows/Start Menu/Programs",
        ];
        for rel in user_dirs {
            fs::create_dir_all(drive_c.join(&user_base).join(rel))?;
        }

        fs::create_dir_all(self.shader_cache_dir())?;
        fs::create_dir_all(self.runtime_dir())?;

        // Configure dosdevices cleanly: C:\ -> ../drive_c, remove Z:\ so Linux `/` does not leak.
        let dos = self.dosdevices_dir();
        fs::create_dir_all(&dos)?;
        let c_link = dos.join("c:");
        if !c_link.exists() && fs::symlink_metadata(&c_link).is_err() {
            symlink("../drive_c", &c_link)?;
        }
        let z_link = dos.join("z:");
        if fs::symlink_metadata(&z_link).is_ok() {
            let _ = fs::remove_file(&z_link);
        }

        // H:\ is the people's home folders. Their files (a downloaded installer, say) are outside
        // drive C; without a letter Windows sees them as `\\?\unix\home\…`, and installers that
        // read their own file by its path (Edge, Chrome and other Omaha ones) stop at once.
        let home_link = dos.join(format!("{}:", HOME_DRIVE.to_ascii_lowercase()));
        if !self.extra_drives.contains_key(&HOME_DRIVE)
            && fs::symlink_metadata(&home_link).is_err()
            && Path::new(HOME_ROOT).is_dir()
            && !self.drive_c().starts_with(HOME_ROOT)
        {
            let _ = symlink(HOME_ROOT, &home_link);
        }

        // Sync extra mounted drive symlinks (D:, E:, ...)
        for (&letter, target) in &self.extra_drives {
            let link_path = dos.join(format!("{}:", letter.to_ascii_lowercase()));
            if fs::read_link(&link_path).is_ok_and(|t| t == *target) {
                continue;
            }
            if fs::symlink_metadata(&link_path).is_ok() {
                let _ = fs::remove_file(&link_path);
            }
            symlink(target, &link_path)?;
        }

        Ok(self.status())
    }

    pub fn status(&self) -> SysrootStatus {
        let drive_c = self.drive_c();
        let casefold_enabled = is_casefold_enabled(&drive_c);
        let drive_z_hidden = fs::symlink_metadata(self.dosdevices_dir().join("z:")).is_err();

        let mut mounted_drives = BTreeMap::new();
        mounted_drives.insert('C', drive_c.clone());
        for (&k, v) in &self.extra_drives {
            mounted_drives.insert(k, v.clone());
        }

        SysrootStatus {
            root_dir: self.root_dir.clone(),
            drive_c,
            shader_cache: self.shader_cache_dir(),
            runtime_dir: self.runtime_dir(),
            user_name: self.user_name.clone(),
            casefold_enabled,
            drive_z_hidden,
            mounted_drives,
        }
    }

    /// Translates a Windows path (`C:\Program Files\App\Data.PAK`) into a Linux path,
    /// resolving each path component case-insensitively on disk if needed.
    pub fn win_to_linux(&self, win_path: &str) -> Result<PathBuf, SysrootError> {
        let trimmed = win_path.trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
            return Err(SysrootError::InvalidWindowsPath(win_path.to_string()));
        }
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let base = if drive == 'C' {
            self.drive_c()
        } else {
            self.extra_drives
                .get(&drive)
                .cloned()
                .ok_or(SysrootError::UnknownDrive(drive))?
        };

        let remainder = trimmed[2..].trim_start_matches(['\\', '/']);
        if remainder.is_empty() {
            return Ok(base);
        }

        let root = base.clone();
        let mut current = base;
        for part in remainder.split(['\\', '/']).filter(|p| !p.is_empty() && *p != ".") {
            if part == ".." {
                // As on Windows: `..` at the drive root stays at the root.
                if current != root {
                    current.pop();
                }
                continue;
            }
            let exact = current.join(part);
            if exact.exists() {
                current = exact;
                continue;
            }
            // Case-insensitive directory lookup fallback (for host FS without casefold)
            let mut matched = None;
            if let Ok(entries) = fs::read_dir(&current) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        if name.eq_ignore_ascii_case(part) {
                            matched = Some(entry.path());
                            break;
                        }
                    }
                }
            }
            current = matched.unwrap_or(exact);
        }

        Ok(current)
    }

    /// Translates a Linux path inside `C:\` (or any mapped drive) back into a Windows path.
    pub fn linux_to_win(&self, linux_path: &Path) -> Option<String> {
        let canonical = fs::canonicalize(linux_path).unwrap_or_else(|_| linux_path.to_path_buf());

        let mut candidates: Vec<(char, PathBuf)> = vec![('C', self.drive_c())];
        for (&letter, target) in &self.extra_drives {
            candidates.push((letter, target.clone()));
        }

        for (letter, base) in candidates {
            let canon_base = fs::canonicalize(&base).unwrap_or(base);
            if let Ok(rel) = canonical.strip_prefix(&canon_base) {
                let rel_str = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\\");
                return if rel_str.is_empty() {
                    Some(format!("{letter}:\\"))
                } else {
                    Some(format!("{letter}:\\{rel_str}"))
                };
            }
        }
        if let Some(win) = home_to_win(&canonical, Path::new("/home"), &self.drive_c().join("Users")) {
            return Some(win);
        }
        // Folders like Downloads or Documents are links from C:\users\<name> to the Linux home:
        // a file there must keep its C: path, or Wine names it \\?\unix\... and installers
        // that reopen themselves fail.
        let users = self.drive_c().join("users");
        for user in fs::read_dir(&users).into_iter().flatten().flatten() {
            for entry in fs::read_dir(user.path()).into_iter().flatten().flatten() {
                let link = entry.path();
                if !fs::symlink_metadata(&link).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                    continue;
                }
                let Ok(target) = fs::canonicalize(&link) else { continue };
                if let Ok(rel) = canonical.strip_prefix(&target) {
                    let mut parts = vec![
                        "C:".to_string(),
                        "users".to_string(),
                        user.file_name().to_string_lossy().into_owned(),
                        entry.file_name().to_string_lossy().into_owned(),
                    ];
                    parts.extend(rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()));
                    return Some(parts.join("\\"));
                }
            }
        }
        None
    }

    /// Scans Start Menu (`ProgramData` + all `Users/*/AppData/Roaming/...`) & Desktop folders
    /// for `.lnk` shortcuts and `.exe` apps.
    pub fn scan_start_menu(&self) -> Vec<StartMenuEntry> {
        let mut results = self.scan_start_menu_programs();
        let desktop = self
            .drive_c()
            .join(format!("Users/{}/Desktop", self.user_name));
        let mut seen = std::collections::HashSet::new();
        for item in &results {
            seen.insert(fs::canonicalize(&item.path).unwrap_or_else(|_| item.path.clone()));
        }
        collect_menu_entries(&desktop, true, &mut seen, &mut results);
        results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        results
    }

    /// Scans only Start Menu `Programs` folders:
    /// - `C:\ProgramData\Microsoft\Windows\Start Menu\Programs`
    /// - `C:\Users\*\AppData\Roaming\Microsoft\Windows\Start Menu\Programs`
    pub fn scan_start_menu_programs(&self) -> Vec<StartMenuEntry> {
        let mut results = Vec::new();
        let mut seen = std::collections::HashSet::new();

        let program_data = self
            .drive_c()
            .join("ProgramData/Microsoft/Windows/Start Menu/Programs");
        collect_menu_entries(&program_data, false, &mut seen, &mut results);

        // Scan all user profiles under drive_c/Users/* (not just self.user_name).
        let users_dir = self.drive_c().join("Users");
        if let Ok(rd) = fs::read_dir(&users_dir) {
            let mut user_dirs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            user_dirs.sort();
            for udir in user_dirs {
                let sm = udir.join("AppData/Roaming/Microsoft/Windows/Start Menu/Programs");
                collect_menu_entries(&sm, false, &mut seen, &mut results);
            }
        } else {
            let fallback = self.drive_c().join(format!(
                "Users/{}/AppData/Roaming/Microsoft/Windows/Start Menu/Programs",
                self.user_name
            ));
            collect_menu_entries(&fallback, false, &mut seen, &mut results);
        }

        results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        results
    }

    /// Expands common Windows environment variables (`%ProgramFiles%`, `%APPDATA%`, etc.)
    /// into `C:\...` paths for resolving `.lnk` targets and icon locations.
    pub fn expand_win_env(&self, raw: &str, owner_user: Option<&str>) -> String {
        let user = owner_user
            .filter(|u| !u.trim().is_empty())
            .unwrap_or(&self.user_name);
        let replacements = [
            ("%programfiles(x86)%", r"C:\Program Files (x86)".to_string()),
            ("%programw6432%", r"C:\Program Files".to_string()),
            ("%programfiles%", r"C:\Program Files".to_string()),
            ("%commonprogramfiles(x86)%", r"C:\Program Files (x86)\Common Files".to_string()),
            ("%commonprogramfiles%", r"C:\Program Files\Common Files".to_string()),
            ("%programdata%", r"C:\ProgramData".to_string()),
            ("%allusersprofile%", r"C:\ProgramData".to_string()),
            ("%systemroot%", r"C:\Windows".to_string()),
            ("%windir%", r"C:\Windows".to_string()),
            ("%systemdrive%", "C:".to_string()),
            ("%appdata%", format!(r"C:\Users\{user}\AppData\Roaming")),
            ("%localappdata%", format!(r"C:\Users\{user}\AppData\Local")),
            ("%userprofile%", format!(r"C:\Users\{user}")),
        ];
        let mut out = raw.trim().to_string();
        for (needle, value) in &replacements {
            loop {
                let lower = out.to_ascii_lowercase();
                let Some(pos) = lower.find(needle) else {
                    break;
                };
                out.replace_range(pos..pos + needle.len(), value);
            }
        }
        out
    }

    /// Resolves a Windows path (possibly containing `%ENV%` vars) or a relative path from `base_dir`
    /// into a Linux path on `drive_c` (or another mapped drive).
    pub fn resolve_win_or_relative(&self, raw: &str, base_dir: Option<&Path>, owner_user: Option<&str>) -> Option<PathBuf> {
        let expanded = self.expand_win_env(raw, owner_user);
        let trimmed = expanded.trim().trim_matches('"');
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('/') {
            let p = PathBuf::from(trimmed);
            return p.exists().then_some(p);
        }
        // Standard Windows drive path (`C:\...`)
        let b = trimmed.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            if let Ok(resolved) = self.win_to_linux(trimmed) {
                if resolved.exists() {
                    return Some(resolved);
                }
            }
            return None;
        }
        // Relative Windows path (e.g. `..\..\Program Files\App\App.exe`)
        if let Some(dir) = base_dir {
            let joined = resolve_relative_win_path(dir, trimmed);
            if joined.exists() {
                return Some(joined);
            }
            // Retry via case-insensitive win_to_linux if inside drive_c
            if let Some(win_str) = self.linux_to_win(&joined) {
                if let Ok(ci) = self.win_to_linux(&win_str) {
                    if ci.exists() {
                        return Some(ci);
                    }
                }
            }
        }
        None
    }

    /// Resolves a `.lnk` file's target executable path on Linux.
    pub fn resolve_lnk_target(&self, lnk_path: &Path, lnk: &LnkInfo) -> Option<PathBuf> {
        let owner = owner_user_from_path(lnk_path, &self.drive_c());
        let base_dir = lnk_path.parent();
        if let Some(ref target) = lnk.target_path {
            if let Some(p) = self.resolve_win_or_relative(target, base_dir, owner.as_deref()) {
                return Some(p);
            }
        }
        if let Some(ref rel) = lnk.relative_path {
            if let Some(p) = self.resolve_win_or_relative(rel, base_dir, owner.as_deref()) {
                return Some(p);
            }
        }
        None
    }

    /// Resolves a `.lnk` file's icon source path and icon index (falling back to the target `.exe`).
    pub fn resolve_lnk_icon(&self, lnk_path: &Path, lnk: &LnkInfo) -> Option<(PathBuf, usize)> {
        let owner = owner_user_from_path(lnk_path, &self.drive_c());
        let base_dir = lnk_path.parent();
        let idx = lnk.icon_index.max(0) as usize;
        if let Some(ref icon_loc) = lnk.icon_location {
            let (raw_path, parsed_idx) = split_icon_location_index(icon_loc, idx);
            if let Some(p) = self.resolve_win_or_relative(raw_path, base_dir, owner.as_deref()) {
                return Some((p, parsed_idx));
            }
        }
        self.resolve_lnk_target(lnk_path, lnk).map(|p| (p, idx))
    }
}

/// Windows font files and the free fonts (under `/usr/share/fonts/truetype`) that stand in for them.
const WINDOWS_FONT_FILES: &[(&str, &str)] = &[
    ("arial.ttf", "liberation/LiberationSans-Regular.ttf"),
    ("arialbd.ttf", "liberation/LiberationSans-Bold.ttf"),
    ("ariali.ttf", "liberation/LiberationSans-Italic.ttf"),
    ("arialbi.ttf", "liberation/LiberationSans-BoldItalic.ttf"),
    ("times.ttf", "liberation/LiberationSerif-Regular.ttf"),
    ("timesbd.ttf", "liberation/LiberationSerif-Bold.ttf"),
    ("timesi.ttf", "liberation/LiberationSerif-Italic.ttf"),
    ("timesbi.ttf", "liberation/LiberationSerif-BoldItalic.ttf"),
    ("cour.ttf", "liberation/LiberationMono-Regular.ttf"),
    ("courbd.ttf", "liberation/LiberationMono-Bold.ttf"),
    ("couri.ttf", "liberation/LiberationMono-Italic.ttf"),
    ("courbi.ttf", "liberation/LiberationMono-BoldItalic.ttf"),
    ("verdana.ttf", "dejavu/DejaVuSans.ttf"),
    ("verdanab.ttf", "dejavu/DejaVuSans-Bold.ttf"),
    ("verdanai.ttf", "dejavu/DejaVuSans.ttf"),
    ("verdanaz.ttf", "dejavu/DejaVuSans-Bold.ttf"),
    ("tahoma.ttf", "wine/tahoma.ttf"),
    ("tahomabd.ttf", "wine/tahomabd.ttf"),
    ("micross.ttf", "liberation/LiberationSans-Regular.ttf"),
    ("segoeui.ttf", "noto/NotoSans-Regular.ttf"),
    ("segoeuib.ttf", "noto/NotoSans-Bold.ttf"),
    ("segoeuii.ttf", "noto/NotoSans-Italic.ttf"),
    ("segoeuiz.ttf", "noto/NotoSans-BoldItalic.ttf"),
    ("calibri.ttf", "crosextra/Carlito-Regular.ttf"),
    ("calibrib.ttf", "crosextra/Carlito-Bold.ttf"),
    ("calibrii.ttf", "crosextra/Carlito-Italic.ttf"),
    ("calibriz.ttf", "crosextra/Carlito-BoldItalic.ttf"),
    ("cambria.ttf", "crosextra/Caladea-Regular.ttf"),
    ("cambriab.ttf", "crosextra/Caladea-Bold.ttf"),
    ("cambriai.ttf", "crosextra/Caladea-Italic.ttf"),
    ("cambriaz.ttf", "crosextra/Caladea-BoldItalic.ttf"),
    ("georgia.ttf", "dejavu/DejaVuSerif.ttf"),
    ("georgiab.ttf", "dejavu/DejaVuSerif-Bold.ttf"),
    ("trebuc.ttf", "dejavu/DejaVuSans.ttf"),
    ("trebucbd.ttf", "dejavu/DejaVuSans-Bold.ttf"),
    ("consola.ttf", "dejavu/DejaVuSansMono.ttf"),
    ("consolab.ttf", "dejavu/DejaVuSansMono-Bold.ttf"),
    ("consolai.ttf", "dejavu/DejaVuSansMono-Oblique.ttf"),
    ("consolaz.ttf", "dejavu/DejaVuSansMono-BoldOblique.ttf"),
    ("lucon.ttf", "dejavu/DejaVuSansMono.ttf"),
    ("symbol.ttf", "wine/symbol.ttf"),
    ("marlett.ttf", "wine/marlett.ttf"),
    ("webdings.ttf", "wine/webdings.ttf"),
    ("wingding.ttf", "wine/wingding.ttf"),
];

fn split_icon_location_index(raw: &str, default_idx: usize) -> (&str, usize) {
    if let Some((path, idx_str)) = raw.rsplit_once(',') {
        if let Ok(n) = idx_str.trim().parse::<i32>() {
            return (path.trim(), n.max(0) as usize);
        }
    }
    (raw.trim(), default_idx)
}

fn owner_user_from_path(path: &Path, drive_c: &Path) -> Option<String> {
    let rel = path.strip_prefix(drive_c).ok()?;
    let mut comps = rel.components();
    let first = comps.next()?.as_os_str().to_str()?;
    if first.eq_ignore_ascii_case("Users") {
        return comps.next()?.as_os_str().to_str().map(String::from);
    }
    None
}

fn resolve_relative_win_path(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in rel.split(['\\', '/']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            out.pop();
            continue;
        }
        let exact = out.join(part);
        if exact.exists() {
            out = exact;
            continue;
        }
        let mut matched = None;
        if let Ok(rd) = fs::read_dir(&out) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().eq_ignore_ascii_case(part) {
                    matched = Some(e.path());
                    break;
                }
            }
        }
        out = matched.unwrap_or(exact);
    }
    out
}

fn collect_menu_entries(
    dir: &Path,
    from_desktop: bool,
    seen: &mut std::collections::HashSet<PathBuf>,
    out: &mut Vec<StartMenuEntry>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_menu_entries(&path, from_desktop, seen, out);
            continue;
        }
        let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(canon) {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("lnk") => {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Shortcut")
                    .to_string();
                let parsed = fs::read(&path).ok().and_then(|b| parse_lnk(&b));
                let target_hint = parsed
                    .as_ref()
                    .and_then(|i| i.target_path.clone().or_else(|| i.relative_path.clone()));
                let icon_location = parsed.as_ref().and_then(|i| i.icon_location.clone());
                let icon_index = parsed.as_ref().map(|i| i.icon_index).unwrap_or(0);
                out.push(StartMenuEntry {
                    name,
                    path,
                    is_shortcut: true,
                    target_hint,
                    icon_location,
                    icon_index,
                    from_desktop,
                });
            }
            Some("exe") => {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Application")
                    .to_string();
                out.push(StartMenuEntry {
                    name,
                    path,
                    is_shortcut: false,
                    target_hint: None,
                    icon_location: None,
                    icon_index: 0,
                    from_desktop,
                });
            }
            _ => {}
        }
    }
}

/// Parses a Microsoft Shell Link (`.lnk`) binary (`MS-SHLLINK` LinkInfo, StringData,
/// EnvironmentVariable / IconEnvironment ExtraData, plus UTF-16LE/ASCII fallback scan).
pub fn parse_lnk(bytes: &[u8]) -> Option<LnkInfo> {
    if bytes.len() < 76 || &bytes[0..4] != &[0x4C, 0x00, 0x00, 0x00] {
        return None;
    }

    let flags = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let icon_index = i32::from_le_bytes([bytes[56], bytes[57], bytes[58], bytes[59]]);

    const HAS_LINK_TARGET_ID_LIST: u32 = 1 << 0;
    const HAS_LINK_INFO: u32 = 1 << 1;
    const HAS_NAME: u32 = 1 << 2;
    const HAS_RELATIVE_PATH: u32 = 1 << 3;
    const HAS_WORKING_DIR: u32 = 1 << 4;
    const HAS_ARGUMENTS: u32 = 1 << 5;
    const HAS_ICON_LOCATION: u32 = 1 << 6;
    const IS_UNICODE: u32 = 1 << 7;

    let mut info = LnkInfo {
        icon_index,
        ..Default::default()
    };

    let mut pos = 76usize;

    // 1. Optional LinkTargetIDList (contains full UTF-16LE long names even when LinkInfo is ANSI-only)
    let mut idlist_path = None;
    if (flags & HAS_LINK_TARGET_ID_LIST) != 0 && pos + 2 <= bytes.len() {
        let id_list_size = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        let start = pos + 2;
        let end = start.saturating_add(id_list_size).min(bytes.len());
        idlist_path = parse_lnk_id_list(&bytes[start..end]);
        pos = pos.saturating_add(2).saturating_add(id_list_size);
    }

    // 2. Optional LinkInfo (LocalBasePath + CommonPathSuffix, Unicode preferred over ANSI)
    let mut linkinfo_is_unicode = false;
    if (flags & HAS_LINK_INFO) != 0 && pos + 28 <= bytes.len() {
        let li_size = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        let li_hdr_size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let li_flags = u32::from_le_bytes([bytes[pos + 8], bytes[pos + 9], bytes[pos + 10], bytes[pos + 11]]);
        if li_size >= 28 && pos.saturating_add(li_size) <= bytes.len() {
            let li = &bytes[pos..pos + li_size];
            if (li_flags & 1) != 0 {
                // VolumeIDAndLocalBasePath present
                let mut local_base = None;
                let mut suffix = None;
                if li_hdr_size >= 0x24 && li.len() >= 36 {
                    let base_uni_off = u32::from_le_bytes([li[28], li[29], li[30], li[31]]) as usize;
                    let suf_uni_off = u32::from_le_bytes([li[32], li[33], li[34], li[35]]) as usize;
                    if base_uni_off > 0 && base_uni_off < li.len() {
                        local_base = read_utf16le_z(&li[base_uni_off..]);
                        if local_base.is_some() {
                            linkinfo_is_unicode = true;
                        }
                    }
                    if suf_uni_off > 0 && suf_uni_off < li.len() {
                        suffix = read_utf16le_z(&li[suf_uni_off..]);
                    }
                }
                if local_base.is_none() {
                    let base_off = u32::from_le_bytes([li[16], li[17], li[18], li[19]]) as usize;
                    if base_off > 0 && base_off < li.len() {
                        local_base = read_cstr_lossy(&li[base_off..]);
                    }
                }
                if suffix.is_none() {
                    let suf_off = u32::from_le_bytes([li[24], li[25], li[26], li[27]]) as usize;
                    if suf_off > 0 && suf_off < li.len() {
                        suffix = read_cstr_lossy(&li[suf_off..]);
                    }
                }
                if let Some(base) = local_base.filter(|s| !s.is_empty()) {
                    let full = match suffix.filter(|s| !s.is_empty()) {
                        Some(s) => {
                            if base.ends_with('\\') || s.starts_with('\\') {
                                format!("{base}{s}")
                            } else {
                                format!("{base}\\{s}")
                            }
                        }
                        None => base,
                    };
                    info.target_path = Some(full);
                }
            }
            pos = pos.saturating_add(li_size);
        }
    }

    // Prefer Unicode LinkTargetIDList over ANSI-only LinkInfo (Wine/NSIS write ANSI LinkInfo
    // with best-fit replacements like `(R)` for `（R）` while IDList keeps exact UTF-16LE names).
    if !linkinfo_is_unicode {
        if let Some(id_path) = idlist_path {
            info.target_path = Some(id_path);
        }
    }

    // 3. Optional StringData fields in MS-SHLLINK order
    let unicode = (flags & IS_UNICODE) != 0;
    let read_string_data = |pos: &mut usize| -> Option<String> {
        if *pos + 2 > bytes.len() {
            return None;
        }
        let count = u16::from_le_bytes([bytes[*pos], bytes[*pos + 1]]) as usize;
        *pos += 2;
        if unicode {
            let byte_len = count.checked_mul(2)?;
            if *pos + byte_len > bytes.len() {
                return None;
            }
            let slice = &bytes[*pos..*pos + byte_len];
            *pos += byte_len;
            let units: Vec<u16> = slice
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            Some(String::from_utf16_lossy(&units).trim_end_matches('\0').to_string())
        } else {
            if *pos + count > bytes.len() {
                return None;
            }
            let slice = &bytes[*pos..*pos + count];
            *pos += count;
            Some(String::from_utf8_lossy(slice).trim_end_matches('\0').to_string())
        }
    };

    if (flags & HAS_NAME) != 0 {
        info.description = read_string_data(&mut pos).filter(|s| !s.is_empty());
    }
    if (flags & HAS_RELATIVE_PATH) != 0 {
        info.relative_path = read_string_data(&mut pos).filter(|s| !s.is_empty());
    }
    if (flags & HAS_WORKING_DIR) != 0 {
        info.working_dir = read_string_data(&mut pos).filter(|s| !s.is_empty());
    }
    if (flags & HAS_ARGUMENTS) != 0 {
        info.arguments = read_string_data(&mut pos).filter(|s| !s.is_empty());
    }
    if (flags & HAS_ICON_LOCATION) != 0 {
        info.icon_location = read_string_data(&mut pos).filter(|s| !s.is_empty());
    }

    // 4. Optional ExtraData blocks (EnvironmentVariableDataBlock & IconEnvironmentDataBlock)
    while pos + 8 <= bytes.len() {
        let block_size = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        if block_size < 8 || pos.saturating_add(block_size) > bytes.len() {
            break;
        }
        let sig = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]);
        let block = &bytes[pos..pos + block_size];
        if (sig == 0xA000_0001 || sig == 0xA000_0007) && block.len() >= 8 + 260 {
            let extracted = if block.len() >= 8 + 260 + 2 {
                read_utf16le_z(&block[8 + 260..])
                    .filter(|s| !s.is_empty())
                    .or_else(|| read_cstr_lossy(&block[8..8 + 260]).filter(|s| !s.is_empty()))
            } else {
                read_cstr_lossy(&block[8..8 + 260]).filter(|s| !s.is_empty())
            };
            if let Some(path_str) = extracted {
                if sig == 0xA000_0001 && info.target_path.is_none() {
                    info.target_path = Some(path_str);
                } else if sig == 0xA000_0007 && info.icon_location.is_none() {
                    info.icon_location = Some(path_str);
                }
            }
        } else if sig == 0xA000_0009 {
            read_lnk_properties(&block[8..], &mut info);
        }
        pos += block_size;
    }
    // The empty block that ends the link.
    info.size = (pos + 4).min(bytes.len());

    // 5. Fallback scan for synthetic/non-standard .lnk files (UTF-16LE and ASCII `X:\...`)
    if info.target_path.is_none() {
        info.target_path = scan_utf16_drive_path(bytes).or_else(|| scan_ascii_drive_path(bytes));
    }

    Some(info)
}

/// The property store of a link (MS-PROPSTORE): title, application id, separator.
fn read_lnk_properties(mut store: &[u8], info: &mut LnkInfo) {
    const TITLE: [u8; 16] =
        [0xE0, 0x85, 0x9F, 0xF2, 0xF9, 0x4F, 0x68, 0x10, 0xAB, 0x91, 0x08, 0x00, 0x2B, 0x27, 0xB3, 0xD9];
    const APP_MODEL: [u8; 16] =
        [0x55, 0x28, 0x4C, 0x9F, 0x79, 0x9F, 0x39, 0x4B, 0xA8, 0xD0, 0xE1, 0xD4, 0x2D, 0xE1, 0xD5, 0xF3];
    let u32_at = |b: &[u8], at: usize| b.get(at..at + 4).map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]]));

    while let Some(size) = u32_at(store, 0).map(|v| v as usize).filter(|v| (24..=store.len()).contains(v)) {
        let (set, rest) = store.split_at(size);
        store = rest;
        if &set[4..8] != b"1SPS" {
            continue;
        }
        let format = &set[8..24];
        let mut values = &set[24..];
        while let Some(size) = u32_at(values, 0).map(|v| v as usize).filter(|v| (13..=values.len()).contains(v)) {
            let (value, rest) = values.split_at(size);
            values = rest;
            let id = u32_at(value, 4).unwrap_or(0);
            let kind = u16::from_le_bytes([value[9], value[10]]);
            let text = || {
                let count = u32_at(value, 13)? as usize;
                let raw = value.get(17..17usize.checked_add(count.checked_mul(2)?)?)?;
                let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                let text = String::from_utf16_lossy(&units);
                Some(text.split('\0').next().unwrap_or("").to_string()).filter(|s| !s.is_empty())
            };
            match (id, kind) {
                (2, 31) if format == TITLE => info.title = text(),
                (5, 31) if format == APP_MODEL => info.app_id = text(),
                (6, 11) if format == APP_MODEL => {
                    info.separator = value.get(13..15).is_some_and(|v| v != [0, 0]);
                }
                _ => {}
            }
        }
    }
}

/// Reconstructs a Windows drive path from an MS-SHLLINK `LinkTargetIDList`, preferring UTF-16LE
/// long names from Wine `FileStructW` or Windows `0xBEEF0004` extension blocks over ANSI short names.
fn parse_lnk_id_list(list: &[u8]) -> Option<String> {
    let mut pos = 0usize;
    let mut drive: Option<String> = None;
    let mut parts: Vec<String> = Vec::new();

    while pos + 2 <= list.len() {
        let cb = u16::from_le_bytes([list[pos], list[pos + 1]]) as usize;
        if cb < 2 || pos + cb > list.len() {
            break;
        }
        let item = &list[pos + 2..pos + cb];
        pos += cb;
        if item.is_empty() {
            continue;
        }
        let kind = item[0];
        if (kind & 0x70) == 0x20 && item.len() >= 3 {
            // Volume / drive root item (e.g. 0x23 / 0x2F: "C:\")
            if let Some(root) = read_cstr_lossy(&item[1..]) {
                let b = root.as_bytes();
                if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                    drive = Some(root.trim_end_matches('\\').to_string());
                }
            }
        } else if (kind & 0x70) == 0x30 && item.len() > 12 {
            // File / directory entry (0x31 dir, 0x32 file, 0x35/0x36 Unicode)
            let mut name: Option<String> = None;
            if item.len() >= 24 {
                let ext_rel = u16::from_le_bytes([item[item.len() - 2], item[item.len() - 1]]) as usize;
                if ext_rel >= 14 && ext_rel - 2 + 20 <= item.len() {
                    let ext = &item[ext_rel - 2..];
                    let ext_size = u16::from_le_bytes([ext[0], ext[1]]) as usize;
                    let ver = u16::from_le_bytes([ext[2], ext[3]]);
                    let sig = u32::from_le_bytes([ext[4], ext[5], ext[6], ext[7]]);
                    if ext_size == ext.len() {
                        let name_off = if sig == 0xBEEF_0004 {
                            match ver {
                                0..=3 => Some(20),
                                7 => Some(38),
                                8 => Some(42),
                                9.. => Some(46),
                                _ => None,
                            }
                        } else if sig == 0 && ver == 0 {
                            // Wine shell32 FileStructW extension block
                            Some(20)
                        } else {
                            None
                        };
                        if let Some(off) = name_off {
                            if off + 2 <= ext.len().saturating_sub(2) {
                                name = read_utf16le_z(&ext[off..ext.len() - 2]);
                            }
                        }
                    }
                }
            }
            if name.is_none() {
                if (kind & 0x04) != 0 {
                    name = read_utf16le_z(&item[12..]);
                } else {
                    name = read_cstr_lossy(&item[12..]);
                }
            }
            if let Some(seg) = name.filter(|s| !s.is_empty()) {
                parts.push(seg);
            }
        }
    }

    let drive = drive?;
    if parts.is_empty() {
        return None;
    }
    Some(format!("{drive}\\{}", parts.join("\\")))
}

fn read_cstr_lossy(slice: &[u8]) -> Option<String> {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    if end == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&slice[..end]).into_owned())
}

fn read_utf16le_z(slice: &[u8]) -> Option<String> {
    let mut units = Vec::new();
    for chunk in slice.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    if units.is_empty() {
        return None;
    }
    Some(String::from_utf16_lossy(&units))
}

fn scan_ascii_drive_path(bytes: &[u8]) -> Option<String> {
    for i in 76..bytes.len().saturating_sub(6) {
        if bytes[i].is_ascii_alphabetic() && bytes[i + 1] == b':' && bytes[i + 2] == b'\\' {
            let end = bytes[i..]
                .iter()
                .position(|&b| b == 0 || b < 0x20 || b > 0x7E)
                .unwrap_or(bytes.len() - i);
            if end >= 4 {
                return Some(String::from_utf8_lossy(&bytes[i..i + end]).into_owned());
            }
        }
    }
    None
}

fn scan_utf16_drive_path(bytes: &[u8]) -> Option<String> {
    for i in 76..bytes.len().saturating_sub(12) {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == 0
            && bytes[i + 2] == b':'
            && bytes[i + 3] == 0
            && bytes[i + 4] == b'\\'
            && bytes[i + 5] == 0
        {
            let mut units = Vec::new();
            let mut j = i;
            while j + 1 < bytes.len() {
                let u = u16::from_le_bytes([bytes[j], bytes[j + 1]]);
                if u == 0 || u < 0x20 {
                    break;
                }
                units.push(u);
                j += 2;
            }
            if units.len() >= 4 {
                return Some(String::from_utf16_lossy(&units));
            }
        }
    }
    None
}

/// Lightweight parser for Microsoft Shell Link (`.lnk`) target path hint.
pub fn extract_lnk_target_hint(bytes: &[u8]) -> Option<String> {
    let info = parse_lnk(bytes)?;
    info.target_path.or(info.relative_path)
}

/// The entry of `dir` called `name`, whatever the case of its letters.
fn entry_ignoring_case(dir: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
    let exact = dir.join(name);
    if fs::symlink_metadata(&exact).is_ok() {
        return Some(exact);
    }
    let name = name.to_string_lossy().to_lowercase();
    fs::read_dir(dir).ok()?.flatten().find(|e| e.file_name().to_string_lossy().to_lowercase() == name).map(|e| e.path())
}

/// Brings `Windows`, `WINDOWS`, … in `dir` together in the one folder `name`: on a disk without
/// casefold a program that asks for the other spelling would find half of the files. Nothing is
/// overwritten: a second file of the same name stays beside the first as `<name>.favoros-old`.
fn one_folder(dir: &Path, name: &str) {
    if is_casefold_enabled(dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    let kept = dir.join(name);
    for other in entries.flatten().filter(|e| {
        let n = e.file_name();
        n.to_string_lossy().eq_ignore_ascii_case(name) && n != *name && e.file_type().is_ok_and(|t| t.is_dir())
    }) {
        if fs::symlink_metadata(&kept).is_err() {
            let _ = fs::rename(other.path(), &kept);
        } else {
            move_into(&other.path(), &kept);
        }
    }
}

fn move_into(from: &Path, to: &Path) {
    let Ok(entries) = fs::read_dir(from) else { return };
    for e in entries.flatten() {
        let (src, name) = (e.path(), e.file_name());
        let is_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        match entry_ignoring_case(to, &name) {
            None => drop(fs::rename(&src, to.join(&name))),
            Some(there) if is_dir(&src) && is_dir(&there) => move_into(&src, &there),
            // The same file in both: one is enough.
            Some(there) if same_file(&src, &there) => drop(fs::remove_file(&src)),
            Some(_) => {
                let mut aside = name.clone();
                aside.push(".favoros-old");
                if fs::symlink_metadata(to.join(&aside)).is_err() {
                    let _ = fs::rename(&src, to.join(&aside));
                }
            }
        }
    }
    // Only when it is empty.
    let _ = fs::remove_dir(from);
}

/// Two links to one place, or two files with the same content.
fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) else { return false };
    if ma.is_symlink() || mb.is_symlink() {
        return matches!((fs::read_link(a), fs::read_link(b)), (Ok(x), Ok(y)) if x == y);
    }
    ma.is_file() && mb.is_file() && ma.len() == mb.len() && matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

/// Checks whether Linux `FS_CASEFOLD_FL` is active on a directory.
pub fn is_casefold_enabled(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut flags: libc::c_long = 0;
    // SAFETY: standard Linux FS_IOC_GETFLAGS ioctl on an open directory fd.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_GETFLAGS as _, &mut flags) };
    rc == 0 && (flags & FS_CASEFOLD_FL) != 0
}

/// Attempts to set `FS_CASEFOLD_FL` on an empty directory (succeeds on ext4/f2fs mounted with `-O casefold`).
pub fn try_enable_casefold(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut flags: libc::c_long = 0;
    // SAFETY: standard Linux FS_IOC_GETFLAGS / FS_IOC_SETFLAGS ioctl on an open directory fd.
    unsafe {
        if libc::ioctl(file.as_raw_fd(), FS_IOC_GETFLAGS as _, &mut flags) != 0 {
            return false;
        }
        flags |= FS_CASEFOLD_FL;
        libc::ioctl(file.as_raw_fd(), FS_IOC_SETFLAGS as _, &mut flags) == 0
    }
}

pub mod crypt;

/// Login accounts for console/SSH: the system password from Settings or the installer is stored
/// as a crypt hash (`linux_password_hash` in favor-install.toml) and applied to `root`, `user`
/// and an administrator account named after the FavorOS user (e.g. `ssh sotiomake@pc`).
pub mod accounts {
    use std::fs;

    /// SHA-512 crypt hash for `/etc/shadow` (`None` for an empty password).
    pub fn crypt_password(password: &str) -> Option<String> {
        crate::crypt::hash_password(password)
    }

    /// Linux login name derived from the FavorOS user name (lowercase ASCII), if usable.
    pub fn login_name(user_name: &str) -> Option<String> {
        let n: String = user_name.trim().to_lowercase();
        let ok = !n.is_empty()
            && n.len() <= 32
            && n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
            && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        (ok && !matches!(n.as_str(), "root" | "user" | "messagebus")).then_some(n)
    }

    /// The desktop account (uid 1000) takes the person's login name (`alex`); an old root
    /// alias with that name (earlier FavorOS versions) goes away. Returns new passwd and group.
    pub fn rewrite_accounts(passwd: &str, group: &str, user_name: &str, login: &str) -> (String, String) {
        let gecos: String = user_name.chars().filter(|c| *c != ':' && *c != '\n').collect();
        let mut out = vec![];
        for l in passwd.lines() {
            // fish is gone since FavorOS moved to bash: accounts from older images follow.
            let l = l.replace(":/usr/bin/fish", ":/usr/bin/bash");
            let l = l.as_str();
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 7 {
                out.push(l.to_string());
                continue;
            }
            if f[0] == login && f[2] == "0" {
                continue; // old root alias
            }
            if f[2] == "1000" {
                out.push(format!("{login}:{}:1000:{}:{gecos}:{}:{}", f[1], f[3], f[5], f[6]));
                continue;
            }
            out.push(l.to_string());
        }
        // The installer's account is an administrator and a desktop user: its login is a member
        // of the desktop and admin groups (sudo asks for its own password).
        let groups: Vec<String> = group
            .lines()
            .map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                if f.len() >= 3 && f[2] == "1000" {
                    format!("{login}:{}", f[1..].join(":"))
                } else if f.len() >= 4 && (DESKTOP_GROUPS.contains(&f[0]) || ADMIN_GROUPS.contains(&f[0])) {
                    let mut members: Vec<&str> = f[3].split(',').filter(|m| !m.is_empty()).collect();
                    if !members.contains(&login) {
                        members.push(login);
                    }
                    format!("{}:{}:{}:{}", f[0], f[1], f[2], members.join(","))
                } else {
                    l.to_string()
                }
            })
            .collect();
        (out.join("\n") + "\n", groups.join("\n") + "\n")
    }

    /// Names the desktop account after the person and sets the password hash in /etc/shadow
    /// (root and the desktop account share it: SSH, console, lock screen).
    pub fn apply(user_name: &str, hash: &str) {
        let login = login_name(user_name).unwrap_or_else(|| "user".into());
        let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
        let group = fs::read_to_string("/etc/group").unwrap_or_default();
        let (p, g) = rewrite_accounts(&passwd, &group, user_name, &login);
        if p != passwd {
            let _ = fs::write("/etc/passwd", p);
        }
        if g != group {
            let _ = fs::write("/etc/group", g);
        }
        if hash.is_empty() {
            return;
        }
        let shadow = fs::read_to_string("/etc/shadow").unwrap_or_default();
        let names: Vec<String> = vec!["root".into(), login];
        let mut out: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for line in shadow.lines() {
            let mut parts: Vec<&str> = line.split(':').collect();
            if let Some(name) = parts.first().map(|s| s.to_string()) {
                if names.contains(&name) && parts.len() > 1 {
                    parts[1] = hash;
                    seen.push(name);
                }
            }
            out.push(parts.join(":"));
        }
        for n in names {
            if !seen.contains(&n) {
                out.push(format!("{n}:{hash}:19000:0:99999:7:::"));
            }
        }
        let _ = fs::write("/etc/shadow", format!("{}\n", out.join("\n")));
    }

    /// Groups every person on the desktop is in (sound, graphics, input devices, virtual machines).
    const DESKTOP_GROUPS: [&str; 5] = ["audio", "video", "input", "render", "kvm"];
    /// Administrators also are in these.
    const ADMIN_GROUPS: [&str; 2] = ["wheel", "sudo"];

    /// Puts the added accounts (`users`) into passwd / group / shadow text: their lines are
    /// written fresh, accounts of removed people (uid 1001…59999 not in `users`) go away, and
    /// group memberships follow (`home(user)` = their home directory).
    pub fn rewrite_extra(
        passwd: &str,
        group: &str,
        shadow: &str,
        users: &[favor_config::users::Account],
        home: &dyn Fn(&favor_config::users::Account) -> String,
    ) -> (String, String, String) {
        let extra_uid = |uid: u32| (1001..60000).contains(&uid);
        let logins: Vec<&str> = users.iter().map(|u| u.login.as_str()).collect();
        // Logins of accounts being dropped (stale) or rewritten.
        let mut drop_names: Vec<String> = Vec::new();
        let mut p: Vec<String> = Vec::new();
        for l in passwd.lines() {
            let f: Vec<&str> = l.split(':').collect();
            let uid: Option<u32> = f.get(2).and_then(|u| u.parse().ok());
            if uid.is_some_and(extra_uid) || logins.contains(&f[0]) {
                drop_names.push(f[0].to_string());
                continue;
            }
            p.push(l.to_string());
        }
        for u in users {
            let gecos: String = u.name.chars().filter(|c| *c != ':' && *c != '\n').collect();
            p.push(format!("{}:x:{}:{}:{}:{}:/usr/bin/bash", u.login, u.uid, u.uid, gecos, home(u)));
        }
        let mut g: Vec<String> = Vec::new();
        for l in group.lines() {
            let mut f: Vec<String> = l.split(':').map(str::to_string).collect();
            if f.len() < 3 {
                g.push(l.to_string());
                continue;
            }
            let gid: Option<u32> = f[2].parse().ok();
            if gid.is_some_and(extra_uid) || logins.contains(&f[0].as_str()) {
                continue; // personal groups are written fresh below
            }
            while f.len() < 4 {
                f.push(String::new());
            }
            let mut members: Vec<String> = f[3].split(',').filter(|m| !m.is_empty()).map(str::to_string).collect();
            members.retain(|m| !drop_names.contains(m) || logins.contains(&m.as_str()));
            for u in users {
                let wanted = DESKTOP_GROUPS.contains(&f[0].as_str()) || (u.admin && ADMIN_GROUPS.contains(&f[0].as_str()));
                members.retain(|m| m != &u.login);
                if wanted {
                    members.push(u.login.clone());
                }
            }
            f[3] = members.join(",");
            g.push(f.join(":"));
        }
        for u in users {
            g.push(format!("{}:x:{}:", u.login, u.uid));
        }
        let mut sh: Vec<String> = shadow
            .lines()
            .filter(|l| {
                let n = l.split(':').next().unwrap_or("");
                !drop_names.iter().any(|d| d == n) && !logins.contains(&n)
            })
            .map(str::to_string)
            .collect();
        for u in users {
            let h = if u.linux_hash.is_empty() { "*" } else { u.linux_hash.as_str() };
            sh.push(format!("{}:{h}:19000:0:99999:7:::", u.login));
        }
        (p.join("\n") + "\n", g.join("\n") + "\n", sh.join("\n") + "\n")
    }

    /// Home of an added person: `C:\Users\<Name>` (seen as `/home/<Name>`), created and owned.
    pub fn extra_home(favor_root: &std::path::Path, u: &favor_config::users::Account) -> String {
        let dir: String = u.name.chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '\0')).collect();
        let dir = if dir.trim().is_empty() { u.login.clone() } else { dir.trim().to_string() };
        let real = favor_root.join("drive_c/Users").join(&dir);
        if !real.exists() {
            let _ = fs::create_dir_all(&real);
            for sub in ["Desktop", "Documents", "Downloads", "Music", "Pictures", "Videos"] {
                let _ = fs::create_dir_all(real.join(sub));
            }
            let _ = std::os::unix::fs::chown(&real, Some(u.uid), Some(u.uid));
            if let Ok(rd) = fs::read_dir(&real) {
                for e in rd.flatten() {
                    let _ = std::os::unix::fs::chown(e.path(), Some(u.uid), Some(u.uid));
                }
            }
        }
        let home = std::path::Path::new("/home").join(&dir);
        if home.exists() { home.to_string_lossy().into_owned() } else { real.to_string_lossy().into_owned() }
    }

    /// Writes the added accounts into /etc (at boot and when Settings adds or removes one).
    pub fn apply_extra(favor_root: &std::path::Path) {
        let users = favor_config::users::load(favor_root);
        let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
        let group = fs::read_to_string("/etc/group").unwrap_or_default();
        let shadow = fs::read_to_string("/etc/shadow").unwrap_or_default();
        let home = |u: &favor_config::users::Account| extra_home(favor_root, u);
        let (p, g, s) = rewrite_extra(&passwd, &group, &shadow, &users, &home);
        if p != passwd {
            let _ = fs::write("/etc/passwd", p);
        }
        if g != group {
            let _ = fs::write("/etc/group", g);
        }
        if s != shadow {
            let _ = fs::write("/etc/shadow", s);
        }
        // A removed person's session does not come back.
        if let Some(l) = favor_config::users::session_login(favor_root) {
            if !users.iter().any(|u| u.login == l) {
                let _ = favor_config::users::set_session_login(favor_root, None);
            }
        }
    }
}

#[cfg(test)]
mod extra_account_tests {
    use super::accounts::rewrite_extra;
    use favor_config::users::Account;

    #[test]
    fn accounts_are_added_and_removed() {
        let passwd = "root:x:0:0:root:/root:/usr/bin/bash\nalex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash\nold:x:1005:1005:Old:/home/Old:/usr/bin/bash\n";
        let group = "root:x:0:\naudio:x:29:alex,old\nvideo:x:44:alex\nwheel:x:10:alex\nalex:x:1000:\nold:x:1005:\n";
        let shadow = "root:$6$r:19000:0:99999:7:::\nalex:$6$a:19000:0:99999:7:::\nold:$6$o:19000:0:99999:7:::\n";
        let anna = Account { login: "anna".into(), name: "Анна".into(), uid: 1001, admin: false, linux_hash: "$6$n".into(), ..Default::default() };
        let (p, g, s) = rewrite_extra(passwd, group, shadow, &[anna], &|_| "/home/Анна".into());
        assert!(p.contains("anna:x:1001:1001:Анна:/home/Анна:/usr/bin/bash"));
        assert!(p.contains("alex:x:1000") && !p.contains("old:"));
        assert!(g.contains("audio:x:29:alex,anna") && g.contains("video:x:44:alex,anna"));
        assert!(g.contains("wheel:x:10:alex") && g.contains("anna:x:1001:") && !g.contains("old"));
        assert!(s.contains("anna:$6$n:") && s.contains("alex:$6$a") && !s.contains("old:"));
    }
}

#[cfg(test)]
mod account_tests {
    use super::accounts::rewrite_accounts;

    #[test]
    fn desktop_account_takes_the_login_name() {
        let pw = "root:x:0:0:FavorOS Administrator:/root:/usr/bin/fish\nalex:x:0:0:Alex:/root:/bin/sh\nuser:x:1000:1000:FavorOS User:/home/Alex:/usr/bin/fish\n";
        let gr = "root:x:0:\nsudo:x:27:\nvideo:x:44:\nuser:x:1000:\n";
        let (p, g) = rewrite_accounts(pw, gr, "Alex", "alex");
        assert_eq!(p, "root:x:0:0:FavorOS Administrator:/root:/usr/bin/bash\nalex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash\n");
        // The installer's account: desktop groups and administrator (sudo).
        assert_eq!(g, "root:x:0:\nsudo:x:27:alex\nvideo:x:44:alex\nalex:x:1000:\n");
        // Idempotent.
        assert_eq!(rewrite_accounts(&p, &g, "Alex", "alex"), (p.clone(), g.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_font_files_link_to_free_fonts_and_keep_real_ones() {
        let tmp = std::env::temp_dir().join(format!("favor-winfonts-{}", std::process::id()));
        let free = tmp.join("free");
        fs::create_dir_all(free.join("dejavu")).unwrap();
        fs::write(free.join("dejavu/DejaVuSans.ttf"), b"dv").unwrap();
        let sys = WinSysroot::new(tmp.join("root"), "Anna");
        let fonts = sys.drive_c().join("windows/Fonts");
        fs::create_dir_all(&fonts).unwrap();
        fs::write(fonts.join("verdanai.ttf"), b"real").unwrap();
        sys.ensure_windows_fonts_from(&free);
        assert_eq!(fs::read(fonts.join("verdana.ttf")).unwrap(), b"dv");
        assert_eq!(fs::read(fonts.join("verdanai.ttf")).unwrap(), b"real");
        assert!(fs::symlink_metadata(fonts.join("arial.ttf")).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn two_windows_folders_become_one() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        let c = sys.drive_c();
        fs::create_dir_all(&c).unwrap();
        if is_casefold_enabled(&c) {
            return;
        }
        let put = |p: &str, text: &str| {
            fs::create_dir_all(c.join(p).parent().unwrap()).unwrap();
            fs::write(c.join(p), text).unwrap();
        };
        put("windows/system32/kernel32.dll", "wine");
        put("windows/system32/zlib1.dll", "first");
        put("Windows/System32/ZLIB1.dll", "second");
        put("Windows/System32/spool/own.dll", "own");
        put("Windows/Fonts/arial.ttf", "font");
        put("WINDOWS/setup.log", "log");
        for _ in 0..2 {
            sys.initialize().unwrap();
            let names: Vec<_> = fs::read_dir(&c).unwrap().flatten().map(|e| e.file_name()).filter(|n| n.eq_ignore_ascii_case("windows")).collect();
            assert_eq!(names, ["windows"]);
            let read = |p: &str| fs::read_to_string(c.join("windows").join(p)).unwrap();
            assert_eq!(read("system32/kernel32.dll"), "wine");
            assert_eq!((read("system32/zlib1.dll"), read("system32/ZLIB1.dll.favoros-old")), ("first".into(), "second".into()));
            assert_eq!((read("system32/spool/own.dll"), read("Fonts/arial.ttf"), read("setup.log")), ("own".into(), "font".into(), "log".into()));
            assert!(!c.join("windows/System32").exists());
        }
    }

    #[test]
    fn wine_prefix_links_shared_c_and_migrates_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        fs::create_dir_all(sys.drive_c()).unwrap();
        fs::write(sys.root_dir().join("system.reg"), "WINE REGISTRY").unwrap();
        let pfx = sys.ensure_wine_prefix().unwrap();
        assert_eq!(fs::read_to_string(pfx.join("system.reg")).unwrap(), "WINE REGISTRY");
        assert!(!sys.root_dir().join("system.reg").exists());
        assert!(pfx.join("drive_c").exists());
        assert_eq!(fs::read_link(pfx.join("dosdevices")).unwrap(), PathBuf::from("../dosdevices"));
        // Idempotent.
        sys.ensure_wine_prefix().unwrap();
    }

    #[test]
    fn initializes_unified_drive_c_and_resolves_case_insensitively() {
        let tmp = tempfile::tempdir().unwrap();
        let mut sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        let usb = tmp.path().join("usb_drive");
        fs::create_dir_all(&usb).unwrap();
        sys.register_drive('D', &usb);

        let status = sys.initialize().unwrap();
        assert!(status.drive_c.join("windows/system32").is_dir());
        assert!(status.drive_c.join("Program Files").is_dir());
        assert!(status.drive_z_hidden);
        assert_eq!(status.mounted_drives.get(&'D'), Some(&usb));

        // Create a mixed-case file and resolve with different casing
        let app_dir = status.drive_c.join("Program Files/MyApp");
        fs::create_dir_all(&app_dir).unwrap();
        let cfg = app_dir.join("Config.ini");
        fs::write(&cfg, b"ok=1").unwrap();

        let resolved = sys
            .win_to_linux(r"c:\program files\MYAPP\CONFIG.INI")
            .unwrap();
        assert_eq!(resolved, cfg);

        let win_back = sys.linux_to_win(&cfg).unwrap();
        assert_eq!(win_back, r"C:\Program Files\MyApp\Config.ini");

        // `..` never leaves the drive.
        let up = sys.win_to_linux(r"C:\..\..\etc\passwd").unwrap();
        assert!(up.starts_with(&status.drive_c), "{}", up.display());
        let up = sys.win_to_linux(r"D:\..\x").unwrap();
        assert!(up.starts_with(&usb), "{}", up.display());
    }

    #[test]
    fn scans_start_menu_and_parses_lnk_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        let mut lnk = vec![0u8; 80];
        lnk[0..4].copy_from_slice(&[0x4C, 0x00, 0x00, 0x00]);
        lnk.extend_from_slice(br"C:\Program Files\Demo\demo.exe");
        lnk.push(0);

        let menu = sys
            .drive_c()
            .join("ProgramData/Microsoft/Windows/Start Menu/Programs/Demo.lnk");
        fs::write(&menu, &lnk).unwrap();

        let items = sys.scan_start_menu();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "Demo");
        assert!(items[0].is_shortcut);
        assert_eq!(
            items[0].target_hint.as_deref(),
            Some(r"C:\Program Files\Demo\demo.exe")
        );
    }

    #[test]
    fn parses_unicode_lnk_with_icon_and_scans_all_users() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        // Create FL Studio 2026 under Program Files and a real MS-SHLLINK under another user profile.
        let fl_exe = sys
            .drive_c()
            .join("Program Files/Image-Line/FL Studio 2026/FL64.exe");
        fs::create_dir_all(fl_exe.parent().unwrap()).unwrap();
        fs::write(&fl_exe, b"MZ").unwrap();

        let user_sm = sys
            .drive_c()
            .join("Users/Alex/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Image-Line");
        fs::create_dir_all(&user_sm).unwrap();
        let lnk_path = user_sm.join("FL Studio 2026.lnk");

        // Build a structured MS-SHLLINK with HasLinkInfo + HasIconLocation + IsUnicode.
        let mut lnk = vec![0u8; 76];
        lnk[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        let flags: u32 = (1 << 1) | (1 << 6) | (1 << 7); // HasLinkInfo | HasIconLocation | IsUnicode
        lnk[20..24].copy_from_slice(&flags.to_le_bytes());
        lnk[56..60].copy_from_slice(&0i32.to_le_bytes()); // IconIndex = 0

        // LinkInfo with Unicode LocalBasePath
        let target_w: Vec<u16> = r"C:\Program Files\Image-Line\FL Studio 2026\FL64.exe"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let li_hdr_size: u32 = 0x24;
        let base_uni_off: u32 = li_hdr_size;
        let li_size: u32 = li_hdr_size + (target_w.len() * 2) as u32;
        lnk.extend_from_slice(&li_size.to_le_bytes());
        lnk.extend_from_slice(&li_hdr_size.to_le_bytes());
        lnk.extend_from_slice(&1u32.to_le_bytes()); // VolumeIDAndLocalBasePath
        lnk.extend_from_slice(&0u32.to_le_bytes()); // VolumeIDOffset
        lnk.extend_from_slice(&0u32.to_le_bytes()); // LocalBasePathOffset (ANSI)
        lnk.extend_from_slice(&0u32.to_le_bytes()); // CommonNetworkRelativeLinkOffset
        lnk.extend_from_slice(&0u32.to_le_bytes()); // CommonPathSuffixOffset
        lnk.extend_from_slice(&base_uni_off.to_le_bytes());
        lnk.extend_from_slice(&0u32.to_le_bytes()); // CommonPathSuffixOffsetUnicode
        for u in &target_w {
            lnk.extend_from_slice(&u.to_le_bytes());
        }

        // StringData: IconLocation (UTF-16LE)
        let icon_str: Vec<u16> = r"%ProgramFiles%\Image-Line\FL Studio 2026\FL64.exe"
            .encode_utf16()
            .collect();
        lnk.extend_from_slice(&(icon_str.len() as u16).to_le_bytes());
        for u in &icon_str {
            lnk.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&lnk_path, &lnk).unwrap();

        let parsed = parse_lnk(&lnk).expect("valid lnk");
        assert_eq!(
            parsed.target_path.as_deref(),
            Some(r"C:\Program Files\Image-Line\FL Studio 2026\FL64.exe")
        );
        assert_eq!(
            parsed.icon_location.as_deref(),
            Some(r"%ProgramFiles%\Image-Line\FL Studio 2026\FL64.exe")
        );
        assert_eq!(sys.resolve_lnk_target(&lnk_path, &parsed).as_deref(), Some(fl_exe.as_path()));
        assert_eq!(sys.resolve_lnk_icon(&lnk_path, &parsed), Some((fl_exe.clone(), 0)));

        let items = sys.scan_start_menu_programs();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "FL Studio 2026");
        assert_eq!(
            items[0].target_hint.as_deref(),
            Some(r"C:\Program Files\Image-Line\FL Studio 2026\FL64.exe")
        );
    }

    #[test]
    fn parses_unicode_idlist_over_mangled_ansi_linkinfo() {
        let mut lnk = vec![0u8; 76];
        lnk[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        let flags: u32 = (1 << 0) | (1 << 1) | (1 << 4) | (1 << 7); // IDList | LinkInfo | WorkDir | Unicode
        lnk[20..24].copy_from_slice(&flags.to_le_bytes());

        // Helper to build a Wine FileStructW ItemID with mangled ANSI + exact UTF-16LE name.
        let make_item = |kind: u8, ansi: &str, wide: &str| -> Vec<u8> {
            let mut item = vec![kind, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            item.extend_from_slice(ansi.as_bytes());
            item.push(0);
            if item.len() % 2 != 0 {
                item.push(0);
            }
            let ext_rel = (item.len() + 2) as u16;
            let mut ext = vec![0u8; 20]; // size(2) + ver(2=0) + sig(4=0) + timestamps(8) + reserved(4)
            for u in wide.encode_utf16().chain(std::iter::once(0)) {
                ext.extend_from_slice(&u.to_le_bytes());
            }
            ext.extend_from_slice(&ext_rel.to_le_bytes());
            let ext_size = ext.len() as u16;
            ext[0..2].copy_from_slice(&ext_size.to_le_bytes());
            item.extend_from_slice(&ext);
            let mut sh = Vec::with_capacity(item.len() + 2);
            sh.extend_from_slice(&((item.len() + 2) as u16).to_le_bytes());
            sh.extend_from_slice(&item);
            sh
        };

        let mut idlist = Vec::new();
        // Drive item: C:\
        let mut drv = vec![0x23u8];
        drv.extend_from_slice(b"C:\\\0");
        idlist.extend_from_slice(&((drv.len() + 2) as u16).to_le_bytes());
        idlist.extend_from_slice(&drv);
        idlist.extend_from_slice(&make_item(0x31, "AJAZZ Driver(R)", "AJAZZ Driver（R）"));
        idlist.extend_from_slice(&make_item(0x32, "AJAZZ Driver(R).exe", "AJAZZ Driver（R）.exe"));
        idlist.extend_from_slice(&0u16.to_le_bytes());
        lnk.extend_from_slice(&(idlist.len() as u16).to_le_bytes());
        lnk.extend_from_slice(&idlist);

        // ANSI-only LinkInfo (hdr=0x1c) with mangled "(R)"
        let ansi_path = b"C:\\AJAZZ Driver(R)\\AJAZZ Driver(R).exe\0";
        let li_hdr: u32 = 0x1c;
        let li_sz: u32 = li_hdr + ansi_path.len() as u32;
        lnk.extend_from_slice(&li_sz.to_le_bytes());
        lnk.extend_from_slice(&li_hdr.to_le_bytes());
        lnk.extend_from_slice(&1u32.to_le_bytes());
        lnk.extend_from_slice(&0u32.to_le_bytes());
        lnk.extend_from_slice(&li_hdr.to_le_bytes()); // LocalBasePathOffset
        lnk.extend_from_slice(&0u32.to_le_bytes());
        lnk.extend_from_slice(&0u32.to_le_bytes());
        lnk.extend_from_slice(ansi_path);

        // StringData: WorkingDir with trailing NUL (as Wine shell32 writes)
        let wd: Vec<u16> = "C:\\AJAZZ Driver（R）\0".encode_utf16().collect();
        lnk.extend_from_slice(&(wd.len() as u16).to_le_bytes());
        for u in &wd {
            lnk.extend_from_slice(&u.to_le_bytes());
        }

        let parsed = parse_lnk(&lnk).expect("valid lnk");
        assert_eq!(
            parsed.target_path.as_deref(),
            Some("C:\\AJAZZ Driver（R）\\AJAZZ Driver（R）.exe")
        );
        assert_eq!(parsed.working_dir.as_deref(), Some("C:\\AJAZZ Driver（R）"));
    }

    #[test]
    fn linked_user_folder_keeps_c_path() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        let home = tmp.path().join("home/Downloads");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("setup.exe"), b"MZ").unwrap();
        let user = sys.drive_c().join("users/User");
        fs::create_dir_all(&user).unwrap();
        std::os::unix::fs::symlink(&home, user.join("Downloads")).unwrap();
        assert_eq!(
            sys.linux_to_win(&home.join("setup.exe")).as_deref(),
            Some("C:\\users\\User\\Downloads\\setup.exe")
        );
    }

    #[test]
    fn home_mounted_over_users_keeps_the_c_path() {
        let tmp = tempfile::tempdir().unwrap();
        let users = tmp.path().join("drive_c/Users");
        let home = tmp.path().join("home");
        fs::create_dir_all(users.join("Alex/Games")).unwrap();
        // A link reaches the same folder by another name, like the bind mount does.
        std::os::unix::fs::symlink(&users, &home).unwrap();
        assert_eq!(
            home_to_win(&home.join("Alex/Games/Setup.exe"), &home, &users).as_deref(),
            Some(r"C:\Users\Alex\Games\Setup.exe")
        );
        let other = tmp.path().join("other");
        fs::create_dir_all(&other).unwrap();
        assert_eq!(home_to_win(&other.join("Alex/a.exe"), &other, &users), None);
        assert_eq!(home_to_win(Path::new("/opt/a.exe"), &home, &users), None);
    }
}
