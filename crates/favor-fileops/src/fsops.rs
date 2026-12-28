//! File-system operations shared between FavorOS Files and Desktop: fast directory listing,
//! natural sorting, Finder-style grouping, recycle bin (`C:\$Recycle.Bin` + `.favor_meta`),
//! copy/move with progress and cancellation, drives and eject, `C:\` <-> Linux path translation,
//! Nautilus breadcrumbs, and Tab path autocompletion.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use favor_sysroot::WinSysroot;

/// Special virtual locations recognized throughout the app.
pub const LOC_RECENT: &str = "recent://";
pub const LOC_TRASH: &str = "trash://";
pub const LOC_TAG_PREFIX: &str = "tag://";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Folder,
    SystemFolder,
    Image,
    Video,
    Audio,
    Pdf,
    Spreadsheet,
    Presentation,
    Document,
    Text,
    Code,
    Archive,
    Program,
    /// dll, sys, ocx, cpl, so…
    Library,
    /// msi, msix, appx, deb, rpm, flatpakref…
    Installer,
    Font,
    DiskImage,
    /// bat, cmd, ps1, vbs, reg
    Script,
    Shortcut,
    Database,
    /// Certificates and keys.
    Certificate,
    Torrent,
    Other,
}

impl Kind {
    pub fn is_folder(self) -> bool {
        matches!(self, Kind::Folder | Kind::SystemFolder)
    }

    pub fn key(self) -> &'static str {
        match self {
            Kind::Folder => "folder",
            Kind::SystemFolder => "system-folder",
            Kind::Image => "image",
            Kind::Video => "video",
            Kind::Audio => "audio",
            Kind::Pdf => "pdf",
            Kind::Spreadsheet => "spreadsheet",
            Kind::Presentation => "presentation",
            Kind::Document => "document",
            Kind::Text => "text",
            Kind::Code => "code",
            Kind::Archive => "archive",
            Kind::Program => "program",
            Kind::Library => "library",
            Kind::Installer => "installer",
            Kind::Font => "font",
            Kind::DiskImage => "disk-image",
            Kind::Script => "script",
            Kind::Shortcut => "shortcut",
            Kind::Database => "database",
            Kind::Certificate => "certificate",
            Kind::Torrent => "torrent",
            Kind::Other => "file",
        }
    }

    pub fn is_document_like(self) -> bool {
        matches!(
            self,
            Kind::Pdf
                | Kind::Spreadsheet
                | Kind::Presentation
                | Kind::Document
                | Kind::Text
                | Kind::Code
        )
    }

    pub fn mime_guess(self, path: &Path) -> &'static str {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            "svg" => "image/svg+xml",
            "pdf" => "application/pdf",
            "txt" | "log" => "text/plain",
            "md" => "text/markdown",
            "rs" => "text/x-rust",
            "json" => "application/json",
            "html" | "htm" => "text/html",
            "zip" => "application/zip",
            "mp3" => "audio/mpeg",
            "flac" => "audio/flac",
            "ogg" | "opus" => "audio/ogg",
            "wav" => "audio/wav",
            "mp4" | "m4v" => "video/mp4",
            "mkv" => "video/x-matroska",
            "webm" => "video/webm",
            "xlsx" | "ods" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "docx" | "odt" => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            }
            "pptx" | "odp" => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            _ => match self {
                Kind::Folder | Kind::SystemFolder => "inode/directory",
                Kind::Image => "image/*",
                Kind::Video => "video/*",
                Kind::Audio => "audio/*",
                Kind::Text | Kind::Code => "text/plain",
                Kind::Archive => "application/x-archive",
                _ => "application/octet-stream",
            },
        }
    }
}

pub fn kind_of(path: &Path, is_dir: bool) -> Kind {
    if is_dir {
        return Kind::Folder;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Kind::Other;
    };
    if ext.len() > 16 || !ext.is_ascii() {
        return Kind::Other;
    }
    let mut buf = [0u8; 16];
    for (dst, &b) in buf.iter_mut().zip(ext.as_bytes()) {
        *dst = b.to_ascii_lowercase();
    }
    let lower = std::str::from_utf8(&buf[..ext.len()]).unwrap_or("");
    match lower {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tif" | "tiff"
        | "avif" | "heic" | "heif" | "jxl" | "svgz" => Kind::Image,
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "m4v" | "flv" => Kind::Video,
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "wma" => Kind::Audio,
        "pdf" => Kind::Pdf,
        "xls" | "xlsx" | "ods" | "csv" | "tsv" => Kind::Spreadsheet,
        "ppt" | "pptx" | "odp" => Kind::Presentation,
        "doc" | "docx" | "odt" | "rtf" | "epub" | "djvu" => Kind::Document,
        "txt" | "md" | "log" | "ini" | "cfg" | "conf" | "toml" | "yaml" | "yml" => Kind::Text,
        "rs" | "c" | "h" | "cpp" | "hpp" | "py" | "js" | "ts" | "jsx" | "tsx" | "sh" | "bash"
        | "json" | "xml" | "html" | "htm" | "css" | "slint" | "java" | "go" | "rb" | "php"
        | "sql" => Kind::Code,
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" | "cab" | "lz" | "lzma"
        | "z" | "arj" | "lha" | "tbz2" | "txz" => Kind::Archive,
        "exe" | "com" | "scr" | "appimage" | "run" | "desktop" | "jar" => Kind::Program,
        "dll" | "sys" | "ocx" | "cpl" | "drv" | "ax" | "mui" | "efi" | "so" | "dylib" | "lib" | "a"
        | "ko" | "pyd" => Kind::Library,
        "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "msp" | "msu" | "deb" | "rpm"
        | "flatpakref" | "flatpak" | "snap" | "pkg" | "apk" | "xapk" => Kind::Installer,
        "ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2" | "fon" | "fnt" | "pfb" | "pfm" => Kind::Font,
        "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" | "dmg" | "bin" | "cue" | "nrg"
        | "mdf" | "wim" | "esd" | "sqsh" | "squashfs" => Kind::DiskImage,
        "bat" | "cmd" | "ps1" | "psm1" | "vbs" | "vbe" | "js_" | "wsf" | "reg" | "ahk" => Kind::Script,
        "lnk" | "url" | "webloc" => Kind::Shortcut,
        "db" | "sqlite" | "sqlite3" | "db3" | "mdb" | "accdb" | "dbf" | "frm" | "ibd" => Kind::Database,
        "pem" | "crt" | "cer" | "der" | "key" | "pfx" | "p12" | "p7b" | "p7c" | "csr" | "gpg" | "asc"
        | "pgp" | "sig" | "pub" | "ppk" | "kdbx" => Kind::Certificate,
        "torrent" | "magnet" => Kind::Torrent,
        _ => Kind::Other,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub kind: Kind,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Name,
    Size,
    Kind,
    Modified,
    Created,
}

impl Sort {
    pub fn as_str(self) -> &'static str {
        match self {
            Sort::Name => "name",
            Sort::Size => "size",
            Sort::Kind => "kind",
            Sort::Modified => "modified",
            Sort::Created => "created",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "size" => Sort::Size,
            "kind" => Sort::Kind,
            "modified" => Sort::Modified,
            "created" => Sort::Created,
            _ => Sort::Name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupBy {
    #[default]
    None,
    Type,
    Date,
    Tag,
}

impl GroupBy {
    pub fn as_str(self) -> &'static str {
        match self {
            GroupBy::None => "none",
            GroupBy::Type => "type",
            GroupBy::Date => "date",
            GroupBy::Tag => "tag",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "type" => GroupBy::Type,
            "date" => GroupBy::Date,
            "tag" => GroupBy::Tag,
            _ => GroupBy::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DateBucket {
    Today,
    Yesterday,
    ThisWeek,
    LastWeek,
    ThisMonth,
    EarlierThisYear,
    Older,
    Unknown,
}

impl DateBucket {
    pub fn key(self) -> &'static str {
        match self {
            DateBucket::Today => "today",
            DateBucket::Yesterday => "yesterday",
            DateBucket::ThisWeek => "this_week",
            DateBucket::LastWeek => "last_week",
            DateBucket::ThisMonth => "this_month",
            DateBucket::EarlierThisYear => "earlier_year",
            DateBucket::Older => "older",
            DateBucket::Unknown => "unknown",
        }
    }
}

/// Computes local midnight and year boundary for date bucketing.
#[derive(Debug, Clone, Copy)]
pub struct TimeAnchors {
    pub today_start: i64,
    pub year_start: i64,
}

impl TimeAnchors {
    pub fn from_system_time(now: SystemTime) -> Self {
        let secs = now
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as libc::time_t)
            .unwrap_or(0);
        // SAFETY: localtime_r writes into a stack-allocated libc::tm.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&secs, &mut tm) };

        let mut day_tm = tm;
        day_tm.tm_hour = 0;
        day_tm.tm_min = 0;
        day_tm.tm_sec = 0;
        day_tm.tm_isdst = -1;
        // SAFETY: mktime reads and normalizes our stack-allocated libc::tm.
        let today_start = unsafe { libc::mktime(&mut day_tm) } as i64;

        let mut year_tm = day_tm;
        year_tm.tm_mon = 0;
        year_tm.tm_mday = 1;
        year_tm.tm_isdst = -1;
        // SAFETY: mktime reads and normalizes our stack-allocated libc::tm.
        let year_start = unsafe { libc::mktime(&mut year_tm) } as i64;

        Self {
            today_start,
            year_start,
        }
    }

    pub fn bucket_of(self, time: Option<SystemTime>) -> DateBucket {
        let Some(t) = time else {
            return DateBucket::Unknown;
        };
        let secs = match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(_) => return DateBucket::Older,
        };
        const DAY: i64 = 86_400;
        if secs >= self.today_start {
            DateBucket::Today
        } else if secs >= self.today_start - DAY {
            DateBucket::Yesterday
        } else if secs >= self.today_start - 7 * DAY {
            DateBucket::ThisWeek
        } else if secs >= self.today_start - 14 * DAY {
            DateBucket::LastWeek
        } else if secs >= self.today_start - 30 * DAY {
            DateBucket::ThisMonth
        } else if secs >= self.year_start {
            DateBucket::EarlierThisYear
        } else {
            DateBucket::Older
        }
    }
}

/// Reads optional `.hidden` file (GNOME/Nautilus standard: one filename per line).
pub fn read_dot_hidden(dir: &Path) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Ok(content) = fs::read_to_string(dir.join(".hidden")) {
        for line in content.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_string());
            }
        }
    }
    set
}

/// Checks if a file name should be hidden (dotfiles, `.hidden`, AppData, desktop.ini, etc.).
pub fn is_hidden_name(name: &str, dot_hidden: &HashSet<String>) -> bool {
    if name.starts_with('.') || name.ends_with(".favor_meta") {
        return true;
    }
    if dot_hidden.contains(name) {
        return true;
    }
    name.eq_ignore_ascii_case("appdata")
        || name.eq_ignore_ascii_case("desktop.ini")
        || name.eq_ignore_ascii_case("thumbs.db")
        || name.eq_ignore_ascii_case("ntuser.dat")
}

/// Returns true if `path` is `C:\FavorOS` (the FavorOS system directory).
pub fn is_favor_system_dir(path: &Path, drive_c: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !name.eq_ignore_ascii_case("favoros") {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let p_canon = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let c_canon = fs::canonicalize(drive_c).unwrap_or_else(|_| drive_c.to_path_buf());
    p_canon == c_canon
}

/// Returns true if `path` is `C:\Program Files\Linux` or a descendant (Flatpak apps).
pub fn is_linux_apps_path(sys: &WinSysroot, path: &Path) -> bool {
    let drive_c = fs::canonicalize(sys.drive_c()).unwrap_or_else(|_| sys.drive_c());
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Ok(rel) = canon.strip_prefix(&drive_c) else {
        return false;
    };
    let mut comps = rel.components();
    let first = comps
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .unwrap_or("");
    let second = comps
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .unwrap_or("");
    first.eq_ignore_ascii_case("program files") && second.eq_ignore_ascii_case("linux")
}

/// Resolves a numeric Unix GID to a group name using a thread-local cache and `getgrgid_r`.
pub fn group_name(gid: u32) -> String {
    thread_local! {
        static GID_CACHE: std::cell::RefCell<HashMap<u32, String>> = std::cell::RefCell::new(HashMap::new());
    }
    GID_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(name) = cache.get(&gid) {
            return name.clone();
        }
        // SAFETY: zeroed group struct filled by POSIX getgrgid_r using our owned buffer.
        let mut grp: libc::group = unsafe { std::mem::zeroed() };
        let mut buf = vec![0u8; 1024];
        let mut result: *mut libc::group = std::ptr::null_mut();
        let rc = unsafe {
            libc::getgrgid_r(
                gid,
                &mut grp,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            )
        };
        let name = if rc == 0 && !result.is_null() && !grp.gr_name.is_null() {
            // SAFETY: gr_name is a valid NUL-terminated C string inside `buf`.
            unsafe { std::ffi::CStr::from_ptr(grp.gr_name) }
                .to_string_lossy()
                .into_owned()
        } else {
            gid.to_string()
        };
        cache.insert(gid, name.clone());
        name
    })
}

/// Applies Unix permission bits (`0o7777`) to `path`.
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777))
}

/// Returns the UTF-8 byte length of the filename stem to highlight on F2 rename
/// (excludes the extension for regular files; returns full length for folders and dotfiles).
pub fn rename_stem_selection_bytes(name: &str, is_dir: bool) -> usize {
    if is_dir {
        return name.len();
    }
    let lower = name.to_ascii_lowercase();
    for compound in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if lower.ends_with(compound) && name.len() > compound.len() {
            return name.len() - compound.len();
        }
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => dot,
        _ => name.len(),
    }
}

/// Returns true if two paths reside on the same filesystem (`st_dev` matches).
pub fn same_filesystem(a: &Path, b: &Path) -> bool {
    let dev_of = |p: &Path| -> Option<u64> {
        fs::symlink_metadata(p)
            .or_else(|_| {
                p.parent()
                    .map(fs::metadata)
                    .unwrap_or_else(|| fs::metadata(p))
            })
            .ok()
            .map(|m| m.dev())
    };
    matches!((dev_of(a), dev_of(b)), (Some(da), Some(db)) if da == db)
}

/// Creates a symbolic link in `dir` pointing to `src` using a non-clashing name.
pub fn create_symlink(src: &Path, dir: &Path) -> io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no name"))?
        .to_string_lossy();
    let target = unique_name(dir, &name);
    std::os::unix::fs::symlink(src, &target)?;
    adopt_parent_owner(&target);
    Ok(target)
}

/// Lists template files from `~/Templates` and `~/Шаблоны` (both `home` and `$HOME`).
pub fn list_templates(home: &Path) -> Vec<(String, PathBuf)> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    push_unique(home.join("Templates"));
    push_unique(home.join("Шаблоны"));
    if let Ok(env_home) = std::env::var("HOME") {
        let eh = PathBuf::from(env_home);
        push_unique(eh.join("Templates"));
        push_unique(eh.join("Шаблоны"));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if seen.insert(name.clone()) {
                out.push((name, p));
            }
        }
    }
    out.sort_by(|a, b| natural_cmp(&a.0, &b.0));
    out
}

/// Creates a new document in `dir` from an optional template file (or empty text file if `None`).
pub fn create_from_template(
    dir: &Path,
    template: Option<&Path>,
    default_name: &str,
) -> io::Result<PathBuf> {
    if let Some(tpl) = template {
        let base = tpl
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| default_name.to_string());
        let dst = unique_name(dir, &base);
        fs::copy(tpl, &dst)?;
        adopt_parent_owner(&dst);
        Ok(dst)
    } else {
        let dst = unique_name(dir, default_name);
        fs::File::create(&dst)?;
        adopt_parent_owner(&dst);
        Ok(dst)
    }
}

/// Resolves a numeric Unix UID to a username using a thread-local cache and `getpwuid_r`.
pub fn owner_name(uid: u32) -> String {
    thread_local! {
        static UID_CACHE: std::cell::RefCell<HashMap<u32, String>> = std::cell::RefCell::new(HashMap::new());
    }
    UID_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(name) = cache.get(&uid) {
            return name.clone();
        }
        // SAFETY: zeroed passwd struct filled by POSIX getpwuid_r using our owned buffer.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0u8; 1024];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                &mut pwd,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            )
        };
        let name = if rc == 0 && !result.is_null() && !pwd.pw_name.is_null() {
            // SAFETY: pw_name is a valid NUL-terminated C string inside `buf`.
            unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) }
                .to_string_lossy()
                .into_owned()
        } else {
            uid.to_string()
        };
        cache.insert(uid, name.clone());
        name
    })
}

/// Formats Unix permission bits like `drwxr-xr-x` or `-rw-r--r--`.
pub fn format_mode(mode: u32, is_dir: bool) -> String {
    let mut s = String::with_capacity(10);
    s.push(if is_dir { 'd' } else { '-' });
    const FLAGS: [(u32, char); 9] = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    for (bit, ch) in FLAGS {
        s.push(if mode & bit != 0 { ch } else { '-' });
    }
    s
}

/// Reads a single path into an `Entry` (used by Recent, Tags, and Search).
pub fn entry_from_path(path: &Path) -> Option<Entry> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let meta = fs::metadata(path)
        .or_else(|_| fs::symlink_metadata(path))
        .ok()?;
    let is_dir = meta.is_dir();
    let size = if is_dir { 0 } else { meta.len() };
    let modified = meta.modified().ok();
    let created = meta.created().ok();
    let mode = meta.mode();
    let uid = meta.uid();
    let gid = meta.gid();
    let kind = kind_of(path, is_dir);
    let hidden = name.starts_with('.');
    Some(Entry {
        name,
        path: path.to_path_buf(),
        is_dir,
        size,
        modified,
        created,
        mode,
        uid,
        gid,
        kind,
        hidden,
    })
}

/// Lists a directory with full metadata, `.hidden` support, and configurable sorting.
pub fn list_with_options(
    dir: &Path,
    show_hidden: bool,
    sort: Sort,
    descending: bool,
    folders_first: bool,
) -> io::Result<Vec<Entry>> {
    list_with_sysroot(dir, None, show_hidden, sort, descending, folders_first)
}

/// Lists a directory accounting for FavorOS Drive C: rules:
/// hides `C:\Windows`, `C:\ProgramData`, and `C:\$Recycle.Bin` unless `show_hidden`,
/// and marks `C:\FavorOS` with `Kind::SystemFolder`.
pub fn list_with_sysroot(
    dir: &Path,
    drive_c: Option<&Path>,
    show_hidden: bool,
    sort: Sort,
    descending: bool,
    folders_first: bool,
) -> io::Result<Vec<Entry>> {
    let dot_hidden = read_dot_hidden(dir);
    let is_c_root = drive_c.is_some_and(|dc| {
        let a = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let b = fs::canonicalize(dc).unwrap_or_else(|_| dc.to_path_buf());
        a == b
    });
    let mut v = Vec::with_capacity(256);
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let protected_sys = is_c_root
            && (name.eq_ignore_ascii_case("windows")
                || name.eq_ignore_ascii_case("programdata")
                || name.eq_ignore_ascii_case("$recycle.bin"));
        let hidden = protected_sys || is_hidden_name(&name, &dot_hidden);
        if hidden && !show_hidden {
            continue;
        }
        let path = e.path();
        let lmeta = e.metadata();
        let meta = match lmeta {
            Ok(m) if m.file_type().is_symlink() => fs::metadata(&path).or(Ok(m)),
            other => other,
        };
        let (is_dir, size, modified, created, mode, uid, gid) = match meta {
            Ok(m) => {
                let is_dir = m.is_dir();
                (
                    is_dir,
                    if is_dir { 0 } else { m.len() },
                    m.modified().ok(),
                    m.created().ok(),
                    m.mode(),
                    m.uid(),
                    m.gid(),
                )
            }
            Err(_) => (false, 0, None, None, 0, 0, 0),
        };
        let mut kind = kind_of(&path, is_dir);
        if is_dir && is_c_root && name.eq_ignore_ascii_case("favoros") {
            kind = Kind::SystemFolder;
        }
        v.push(Entry {
            name,
            path,
            is_dir,
            size,
            modified,
            created,
            mode,
            uid,
            gid,
            kind,
            hidden,
        });
    }
    sort_entries(&mut v, sort, descending, folders_first);
    Ok(v)
}

pub fn sort_entries(v: &mut [Entry], sort: Sort, descending: bool, folders_first: bool) {
    v.sort_by(|a, b| compare_entries(a, b, sort, descending, folders_first));
}

pub fn compare_entries(
    a: &Entry,
    b: &Entry,
    sort: Sort,
    descending: bool,
    folders_first: bool,
) -> Ordering {
    if folders_first {
        let dirs = b.is_dir.cmp(&a.is_dir);
        if dirs != Ordering::Equal {
            return dirs;
        }
    }
    let ord = match sort {
        Sort::Name => natural_cmp(&a.name, &b.name),
        Sort::Size => a
            .size
            .cmp(&b.size)
            .then_with(|| natural_cmp(&a.name, &b.name)),
        Sort::Kind => a
            .kind
            .cmp(&b.kind)
            .then_with(|| natural_cmp(&a.name, &b.name)),
        Sort::Modified => a
            .modified
            .cmp(&b.modified)
            .then_with(|| natural_cmp(&a.name, &b.name)),
        Sort::Created => a
            .created
            .cmp(&b.created)
            .then_with(|| natural_cmp(&a.name, &b.name)),
    };
    if descending {
        ord.reverse()
    } else {
        ord
    }
}

/// Grouped indices over an entry slice (group key, indices into `entries`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupSection {
    pub key: String,
    pub indices: Vec<usize>,
}

/// Partitions sorted `entries` into ordered Finder-style groups.
pub fn group_entries<F>(
    entries: &[Entry],
    group_by: GroupBy,
    now: SystemTime,
    tags_of: F,
) -> Vec<GroupSection>
where
    F: Fn(&Path) -> Vec<String>,
{
    match group_by {
        GroupBy::None => vec![GroupSection {
            key: String::new(),
            indices: (0..entries.len()).collect(),
        }],
        GroupBy::Type => {
            let order = [
                Kind::Folder,
                Kind::SystemFolder,
                Kind::Image,
                Kind::Document,
                Kind::Pdf,
                Kind::Spreadsheet,
                Kind::Presentation,
                Kind::Text,
                Kind::Code,
                Kind::Audio,
                Kind::Video,
                Kind::Archive,
                Kind::DiskImage,
                Kind::Program,
                Kind::Installer,
                Kind::Shortcut,
                Kind::Script,
                Kind::Library,
                Kind::Font,
                Kind::Database,
                Kind::Certificate,
                Kind::Torrent,
                Kind::Other,
            ];
            let mut buckets: HashMap<Kind, Vec<usize>> = HashMap::new();
            for (i, e) in entries.iter().enumerate() {
                buckets.entry(e.kind).or_default().push(i);
            }
            let mut out = Vec::new();
            for k in order {
                if let Some(indices) = buckets.remove(&k) {
                    if !indices.is_empty() {
                        out.push(GroupSection {
                            key: format!("kind:{}", k.key()),
                            indices,
                        });
                    }
                }
            }
            out
        }
        GroupBy::Date => {
            let anchors = TimeAnchors::from_system_time(now);
            let order = [
                DateBucket::Today,
                DateBucket::Yesterday,
                DateBucket::ThisWeek,
                DateBucket::LastWeek,
                DateBucket::ThisMonth,
                DateBucket::EarlierThisYear,
                DateBucket::Older,
                DateBucket::Unknown,
            ];
            let mut buckets: HashMap<DateBucket, Vec<usize>> = HashMap::new();
            for (i, e) in entries.iter().enumerate() {
                let b = anchors.bucket_of(e.modified);
                buckets.entry(b).or_default().push(i);
            }
            let mut out = Vec::new();
            for b in order {
                if let Some(indices) = buckets.remove(&b) {
                    if !indices.is_empty() {
                        out.push(GroupSection {
                            key: format!("date:{}", b.key()),
                            indices,
                        });
                    }
                }
            }
            out
        }
        GroupBy::Tag => {
            let tag_order = [
                "red", "orange", "yellow", "green", "blue", "purple", "gray",
            ];
            let mut buckets: HashMap<String, Vec<usize>> = HashMap::new();
            let mut untagged = Vec::new();
            for (i, e) in entries.iter().enumerate() {
                let tags = tags_of(&e.path);
                if tags.is_empty() {
                    untagged.push(i);
                } else {
                    for t in tags {
                        buckets.entry(t).or_default().push(i);
                    }
                }
            }
            let mut out = Vec::new();
            for t in tag_order {
                if let Some(indices) = buckets.remove(t) {
                    if !indices.is_empty() {
                        out.push(GroupSection {
                            key: format!("tag:{t}"),
                            indices,
                        });
                    }
                }
            }
            if !untagged.is_empty() {
                out.push(GroupSection {
                    key: "tag:none".into(),
                    indices: untagged,
                });
            }
            out
        }
    }
}

/// Zero-allocation case-insensitive natural comparison ("файл2" < "файл10").
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        return natural_cmp_ascii(a.as_bytes(), b.as_bytes());
    }
    natural_cmp_unicode(a, b)
}

fn natural_cmp_ascii(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        let (ca, cb) = (a[i], b[j]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (sa, sb) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let mut ta = sa;
            while ta < i && a[ta] == b'0' {
                ta += 1;
            }
            let mut tb = sb;
            while tb < j && b[tb] == b'0' {
                tb += 1;
            }
            let ord = (i - ta).cmp(&(j - tb)).then_with(|| a[ta..i].cmp(&b[tb..j]));
            if ord != Ordering::Equal {
                return ord;
            }
            let len_ord = (i - sa).cmp(&(j - sb));
            if len_ord != Ordering::Equal {
                return len_ord;
            }
        } else {
            let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn natural_cmp_unicode(a: &str, b: &str) -> Ordering {
    let mut ai = a.char_indices().peekable();
    let mut bi = b.char_indices().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some((a_start, ca)), Some((b_start, cb)))
                if ca.is_ascii_digit() && cb.is_ascii_digit() =>
            {
                let mut a_end = a_start;
                while let Some((idx, c)) = ai.peek().copied() {
                    if c.is_ascii_digit() {
                        a_end = idx + c.len_utf8();
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut b_end = b_start;
                while let Some((idx, c)) = bi.peek().copied() {
                    if c.is_ascii_digit() {
                        b_end = idx + c.len_utf8();
                        bi.next();
                    } else {
                        break;
                    }
                }
                let s1 = a[a_start..a_end].trim_start_matches('0');
                let s2 = b[b_start..b_end].trim_start_matches('0');
                let ord = s1.len().cmp(&s2.len()).then_with(|| s1.cmp(s2));
                if ord != Ordering::Equal {
                    return ord;
                }
                let len_ord = (a_end - a_start).cmp(&(b_end - b_start));
                if len_ord != Ordering::Equal {
                    return len_ord;
                }
            }
            (Some((_, ca)), Some((_, cb))) => {
                let ord = if ca.is_ascii() && cb.is_ascii() {
                    ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase())
                } else {
                    ca.to_lowercase().cmp(cb.to_lowercase())
                };
                if ord != Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

/// `name`, `name (2)`, `name (3)`… — first that does not exist in `dir`.
pub fn unique_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() && fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let p = Path::new(name);
    let (stem, ext) = match (
        p.file_stem().and_then(|s| s.to_str()),
        p.extension().and_then(|s| s.to_str()),
    ) {
        (Some(s), Some(e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    // A copy of "a (2).txt" is "a (3).txt", not "a (2) (2).txt".
    let stem = match stem.strip_suffix(')').and_then(|s| s.rsplit_once(" (")) {
        Some((base, n)) if !base.is_empty() && (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()) => base.to_string(),
        _ => stem,
    };
    for i in 2u64.. {
        let candidate = dir.join(format!("{stem} ({i}){ext}"));
        if !candidate.exists() && fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    first
}

/// Name allowed for a file: not empty, no slash, not "." / "..", <= 255 bytes.
pub fn valid_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty()
        && n != "."
        && n != ".."
        && !n.contains('/')
        && !n.contains('\0')
        && n.len() <= 255
}

/// Files runs as root (a FavorOS system app): what it makes in a folder of the user must belong
/// to that user, as if they had made it, or their own programs cannot change it. It takes the
/// owner of the folder it is in; nothing changes in a folder of root or without root.
pub fn adopt_parent_owner(path: &Path) {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let Some(m) = path.parent().and_then(|p| fs::metadata(p).ok()) else { return };
    if m.uid() != 0 {
        let _ = std::os::unix::fs::lchown(path, Some(m.uid()), Some(m.gid()));
    }
}

/// A picture or a video the shell saved for the person: the file and the folder made for such
/// files («Pictures/Screenshots») are theirs.
pub fn adopt_media(path: &Path) {
    if let Some(dir) = path.parent().filter(|d| fs::metadata(d).is_ok_and(|m| m.uid() == 0)) {
        adopt_parent_owner(dir);
    }
    adopt_parent_owner(path);
}

pub fn new_folder(dir: &Path, base: &str) -> io::Result<PathBuf> {
    let p = unique_name(dir, base);
    fs::create_dir(&p)?;
    adopt_parent_owner(&p);
    Ok(p)
}

pub fn rename(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    if !valid_name(new_name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid name"));
    }
    let target = path.with_file_name(new_name.trim());
    if (target.exists() || fs::symlink_metadata(&target).is_ok()) && target != path {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"));
    }
    fs::rename(path, &target)?;
    Ok(target)
}

fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    copy_progress(src, dst, &mut |_| true)
}

/// Copies with progress: `on_bytes(n)` after each chunk; returning false cancels.
pub fn copy_progress(
    src: &Path,
    dst: &Path,
    on_bytes: &mut dyn FnMut(u64) -> bool,
) -> io::Result<()> {
    use std::io::{Read, Write};
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        std::os::unix::fs::symlink(target, dst)?;
        adopt_parent_owner(dst);
    } else if meta.is_dir() {
        fs::create_dir_all(dst)?;
        adopt_parent_owner(dst);
        for e in fs::read_dir(src)?.flatten() {
            copy_progress(&e.path(), &dst.join(e.file_name()), on_bytes)?;
        }
    } else {
        let mut r = fs::File::open(src)?;
        let mut w = fs::File::create(dst)?;
        adopt_parent_owner(dst);
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            if !on_bytes(n as u64) {
                drop(w);
                let _ = fs::remove_file(dst);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        // The marks first: without root a read-only file takes none.
        crate::scripts::mark_copy(src, dst);
        let _ = w.set_permissions(meta.permissions());
    }
    Ok(())
}

/// Whether this thread may take `path` away from its folder (move or remove it): asked before a
/// move that copies, or a refusal at the end leaves the file in both places.
pub fn may_take_away(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    // The call of the C library may look at the rights of the program, not of the thread.
    // SAFETY: a valid C string.
    let rc = unsafe { libc::syscall(libc::SYS_faccessat2, libc::AT_FDCWD, c.as_ptr(), libc::W_OK | libc::X_OK, libc::AT_EACCESS) };
    if rc != 0 {
        return io::Error::last_os_error().raw_os_error() == Some(libc::ENOSYS);
    }
    // In a sticky folder everyone takes away only their own.
    let (Ok(d), Ok(f)) = (fs::metadata(dir), fs::symlink_metadata(path)) else { return false };
    // SAFETY: only asks which id is in force.
    let me = unsafe { libc::setfsuid(u32::MAX) } as u32;
    d.mode() & 0o1000 == 0 || me == 0 || me == d.uid() || me == f.uid()
}

fn not_yours() -> io::Error {
    io::Error::from(io::ErrorKind::PermissionDenied)
}

/// Total size of files under `p` (for progress).
pub fn tree_size(p: &Path) -> u64 {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| tree_size(&e.path()))
            .sum(),
        Ok(m) if m.is_file() => m.len(),
        _ => 0,
    }
}

/// Copies (or moves) `src` into `dir`, never overwriting: a clash gets a « (2)» suffix.
pub fn paste(src: &Path, dir: &Path, cut: bool) -> io::Result<PathBuf> {
    paste_progress(src, dir, cut, &mut |_| true)
}

/// `paste` with byte progress (moves within one file system report nothing).
pub fn paste_progress(
    src: &Path,
    dir: &Path,
    cut: bool,
    on_bytes: &mut dyn FnMut(u64) -> bool,
) -> io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no name"))?;
    if cut && src.parent() == Some(dir) {
        return Ok(src.to_path_buf());
    }
    let canon_src = fs::canonicalize(src)?;
    let canon_dir = fs::canonicalize(dir)?;
    if canon_dir.starts_with(&canon_src) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "into itself"));
    }
    let target = unique_name(dir, &name.to_string_lossy());
    if cut {
        if fs::rename(src, &target).is_ok() {
            return Ok(target);
        }
        if !may_take_away(src) {
            return Err(not_yours());
        }
        if let Err(e) = copy_progress(src, &target, on_bytes) {
            let _ = remove_any(&target);
            return Err(e);
        }
        remove_any(src)?;
    } else if let Err(e) = copy_progress(src, &target, on_bytes) {
        let _ = remove_any(&target);
        return Err(e);
    }
    Ok(target)
}

pub fn remove_any(p: &Path) -> io::Result<()> {
    if fs::symlink_metadata(p)?.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
}

// ---------- Recycle bin ----------

pub fn trash_dir(sys: &WinSysroot) -> PathBuf {
    sys.drive_c().join("$Recycle.Bin")
}

pub fn to_trash(sys: &WinSysroot, path: &Path) -> io::Result<PathBuf> {
    let bin = trash_dir(sys);
    fs::create_dir_all(&bin)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "deleted".into());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut stored = bin.join(format!("{stamp}__{name}"));
    let mut seq = 1u32;
    while fs::symlink_metadata(&stored).is_ok() {
        stored = bin.join(format!("{stamp}_{seq}__{name}"));
        seq += 1;
    }
    let stored_name = stored
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("{stamp}__{name}"));
    let orig = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let note = bin.join(format!("{stored_name}.favor_meta"));
    let write_note = || fs::write(&note, orig.to_string_lossy().as_bytes());
    if fs::rename(path, &stored).is_err() {
        if !may_take_away(path) {
            return Err(not_yours());
        }
        if let Err(e) = copy_recursive(path, &stored) {
            let _ = remove_any(&stored);
            return Err(e);
        }
        write_note()?;
        if let Err(e) = remove_any(path) {
            // A file is still where it was. Of a folder a part may be gone: its copy stays.
            if fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir()) {
                let _ = remove_any(&stored);
                let _ = fs::remove_file(&note);
            }
            return Err(e);
        }
        return Ok(stored);
    }
    write_note()?;
    Ok(stored)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Trashed {
    pub stored: PathBuf,
    pub name: String,
    pub original: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub deleted: Option<SystemTime>,
}

pub fn trash_list(sys: &WinSysroot) -> Vec<Trashed> {
    let bin = trash_dir(sys);
    let mut out: Vec<Trashed> = fs::read_dir(&bin)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let stored_name = e.file_name().to_string_lossy().into_owned();
            if stored_name.ends_with(".favor_meta") {
                return None;
            }
            let meta = e.metadata().ok();
            let meta_file = bin.join(format!("{stored_name}.favor_meta"));
            let original = fs::read_to_string(&meta_file)
                .map(|s| PathBuf::from(s.trim()))
                .unwrap_or_default();
            // When it was deleted: the record written then. A rename keeps the item's own
            // modification time, which can be years older.
            let deleted = fs::metadata(&meta_file)
                .and_then(|m| m.modified())
                .ok()
                .or_else(|| meta.as_ref().and_then(|m| m.modified().ok()));
            Some(Trashed {
                stored: e.path(),
                name: stored_name
                    .split_once("__")
                    .map(|(_, n)| n.to_string())
                    .unwrap_or(stored_name.clone()),
                original,
                is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                deleted,
            })
        })
        .collect();
    out.sort_by(|a, b| b.stored.cmp(&a.stored));
    out
}

pub fn trash_count(sys: &WinSysroot) -> usize {
    let bin = trash_dir(sys);
    fs::read_dir(&bin)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().ends_with(".favor_meta"))
        .count()
}

pub fn restore(t: &Trashed) -> io::Result<PathBuf> {
    let dir = t.original.parent().map(Path::to_path_buf).unwrap_or_default();
    fs::create_dir_all(&dir)?;
    let target = unique_name(&dir, &t.name);
    if fs::rename(&t.stored, &target).is_err() {
        copy_recursive(&t.stored, &target)?;
        remove_any(&t.stored)?;
    }
    let meta = t.stored.with_file_name(format!(
        "{}.favor_meta",
        t.stored.file_name().unwrap_or_default().to_string_lossy()
    ));
    let _ = fs::remove_file(meta);
    Ok(target)
}

pub fn delete_forever(t: &Trashed) -> io::Result<()> {
    remove_any(&t.stored)?;
    let meta = t.stored.with_file_name(format!(
        "{}.favor_meta",
        t.stored.file_name().unwrap_or_default().to_string_lossy()
    ));
    let _ = fs::remove_file(meta);
    Ok(())
}

pub fn empty_trash(sys: &WinSysroot) -> io::Result<()> {
    for t in trash_list(sys) {
        delete_forever(&t)?;
    }
    Ok(())
}

/// Deletes for good what has been in the Trash longer than `max_age` ("Empty the Trash
/// automatically"). Items without a known deletion time stay. Returns how many went.
pub fn purge_old_trash(sys: &WinSysroot, max_age: Duration) -> usize {
    let now = SystemTime::now();
    trash_list(sys)
        .into_iter()
        .filter(|t| t.deleted.and_then(|d| now.duration_since(d).ok()).is_some_and(|age| age > max_age))
        .filter(|t| delete_forever(t).is_ok())
        .count()
}

// ---------- Drives ----------

pub fn space(path: &Path) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: zeroed statvfs struct passed to POSIX statvfs with valid C string pointer.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    (rc == 0).then(|| {
        (
            st.f_blocks as u64 * st.f_frsize as u64,
            st.f_bavail as u64 * st.f_frsize as u64,
        )
    })
}

/// Parses `/proc/mounts` for user-visible removable/extra file systems.
pub fn extra_mounts(mounts: &str) -> Vec<(PathBuf, String)> {
    const FS: [&str; 7] = ["vfat", "exfat", "ntfs", "ntfs3", "ext4", "btrfs", "xfs"];
    mounts
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (dev, mp, fs) = (it.next()?, it.next()?, it.next()?);
            let mp = mp.replace("\\040", " ");
            let user = mp.starts_with("/media/")
                || mp.starts_with("/run/media/")
                || mp.starts_with("/mnt/");
            (user && FS.contains(&fs) && dev.starts_with("/dev/")).then(|| {
                let label = Path::new(&mp)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (PathBuf::from(mp), label)
            })
        })
        .collect()
}

/// Safely unmounts a removable drive (`sync` + `umount`). Blocking: run off UI thread.
pub fn eject_drive(mount_point: &Path) -> Result<(), String> {
    // SAFETY: POSIX sync flushes kernel buffers; takes no arguments.
    unsafe { libc::sync() };
    let out = std::process::Command::new("umount")
        .arg(mount_point)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if msg.is_empty() {
            "umount failed".to_string()
        } else {
            msg
        })
    }
}

// ---------- Paths, Breadcrumbs & Autocomplete ----------

/// Windows-style path when inside a mapped drive or `/home` (`C:\Users`), else the Linux path.
pub fn display_path(sys: &WinSysroot, path: &Path) -> String {
    if let Some(win) = sys.linux_to_win(path) {
        return win;
    }
    if let Ok(rel) = path.strip_prefix("/home") {
        let rel_str = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\\");
        return if rel_str.is_empty() {
            "C:\\Users".to_string()
        } else {
            format!("C:\\Users\\{rel_str}")
        };
    }
    path.to_string_lossy().into_owned()
}

/// Path typed into the address bar: `C:\…`, `~`, or an absolute Linux path.
pub fn parse_location(sys: &WinSysroot, home: &Path, text: &str) -> Option<PathBuf> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if t == LOC_RECENT || t == LOC_TRASH || t.starts_with(LOC_TAG_PREFIX) {
        return Some(PathBuf::from(t));
    }
    if t.len() >= 2 && t.as_bytes()[1] == b':' {
        let win_res = sys.win_to_linux(t).ok();
        if let Some(ref p) = win_res {
            if p.exists() {
                return Some(p.clone());
            }
        }
        let lower = t.to_ascii_lowercase();
        if lower.starts_with("c:\\users") || lower.starts_with("c:/users") {
            let rest = t[8..].trim_start_matches(['\\', '/']);
            let mut home_root = PathBuf::from("/home");
            for part in rest.split(['\\', '/']).filter(|s| !s.is_empty()) {
                home_root.push(part);
            }
            if home_root.exists() || home.starts_with("/home") {
                return Some(home_root);
            }
        }
        return win_res;
    }
    if t == "~" {
        return Some(home.to_path_buf());
    }
    if let Some(rest) = t.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    t.starts_with('/').then(|| PathBuf::from(t))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbSeg {
    pub label: String,
    pub path: PathBuf,
    pub display: String,
}

/// Builds Nautilus-style breadcrumb segments for a path.
pub fn build_breadcrumbs(
    sys: &WinSysroot,
    home: &Path,
    path: &Path,
    system_drive_label: &str,
    localize_known: &dyn Fn(&str) -> Option<String>,
) -> Vec<BreadcrumbSeg> {
    let raw = path.to_string_lossy();
    if raw == LOC_RECENT || raw == LOC_TRASH || raw.starts_with(LOC_TAG_PREFIX) {
        return vec![BreadcrumbSeg {
            label: raw.into_owned(),
            path: path.to_path_buf(),
            display: path.to_string_lossy().into_owned(),
        }];
    }

    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let drive_c = fs::canonicalize(sys.drive_c()).unwrap_or_else(|_| sys.drive_c());
    let canon_home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());

    if let Ok(rel) = canon.strip_prefix(&drive_c) {
        let mut out = vec![BreadcrumbSeg {
            label: system_drive_label.to_string(),
            path: drive_c.clone(),
            display: "C:\\".to_string(),
        }];
        let mut acc = drive_c;
        let mut win_acc = String::from("C:");
        for comp in rel.components() {
            let part = comp.as_os_str().to_string_lossy().into_owned();
            let is_direct_home_child = acc == canon_home;
            acc = acc.join(&part);
            win_acc.push('\\');
            win_acc.push_str(&part);
            let label = if is_direct_home_child {
                localize_known(&part).unwrap_or_else(|| part.clone())
            } else {
                part
            };
            out.push(BreadcrumbSeg {
                label,
                path: acc.clone(),
                display: win_acc.clone(),
            });
        }
        return out;
    }

    if let Ok(rel) = canon.strip_prefix("/home") {
        let mut out = vec![
            BreadcrumbSeg {
                label: system_drive_label.to_string(),
                path: drive_c,
                display: "C:\\".to_string(),
            },
            BreadcrumbSeg {
                label: "Users".to_string(),
                path: PathBuf::from("/home"),
                display: "C:\\Users".to_string(),
            },
        ];
        let mut acc = PathBuf::from("/home");
        let mut win_acc = String::from("C:\\Users");
        for comp in rel.components() {
            let part = comp.as_os_str().to_string_lossy().into_owned();
            let is_direct_home_child = acc == canon_home;
            acc = acc.join(&part);
            win_acc.push('\\');
            win_acc.push_str(&part);
            let label = if is_direct_home_child {
                localize_known(&part).unwrap_or_else(|| part.clone())
            } else {
                part
            };
            out.push(BreadcrumbSeg {
                label,
                path: acc.clone(),
                display: win_acc.clone(),
            });
        }
        return out;
    }

    let mut out = Vec::new();
    let mut acc = PathBuf::new();
    for comp in path.components() {
        acc.push(comp.as_os_str());
        let label = match comp {
            std::path::Component::RootDir => "/".to_string(),
            other => other.as_os_str().to_string_lossy().into_owned(),
        };
        out.push(BreadcrumbSeg {
            label,
            path: acc.clone(),
            display: acc.to_string_lossy().into_owned(),
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocompleteItem {
    pub name: String,
    pub display_path: String,
    pub linux_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocompleteResult {
    pub common_prefix: Option<String>,
    pub suggestions: Vec<AutocompleteItem>,
}

/// Computes folder suggestions and Tab common-prefix completion for `C:\…`, `~/…`, or `/…`.
pub fn autocomplete_path(
    sys: &WinSysroot,
    home: &Path,
    input: &str,
    show_hidden: bool,
    limit: usize,
) -> AutocompleteResult {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return AutocompleteResult {
            common_prefix: None,
            suggestions: Vec::new(),
        };
    }

    let is_win = trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':';
    let is_tilde = trimmed == "~" || trimmed.starts_with("~/");

    let (base_dir_str, partial) = if is_win {
        if let Some(pos) = trimmed.rfind(['\\', '/']) {
            if pos <= 2 {
                (&trimmed[..=pos], &trimmed[pos + 1..])
            } else {
                (&trimmed[..pos], &trimmed[pos + 1..])
            }
        } else {
            (trimmed, "")
        }
    } else if let Some(pos) = trimmed.rfind('/') {
        if pos == 0 {
            ("/", &trimmed[1..])
        } else {
            (&trimmed[..pos], &trimmed[pos + 1..])
        }
    } else if trimmed == "~" {
        ("~", "")
    } else {
        return AutocompleteResult {
            common_prefix: None,
            suggestions: Vec::new(),
        };
    };

    let Some(base_linux) = parse_location(sys, home, base_dir_str) else {
        return AutocompleteResult {
            common_prefix: None,
            suggestions: Vec::new(),
        };
    };

    let Ok(rd) = fs::read_dir(&base_linux) else {
        return AutocompleteResult {
            common_prefix: None,
            suggestions: Vec::new(),
        };
    };

    let dot_hidden = read_dot_hidden(&base_linux);
    let partial_lower = partial.to_lowercase();
    let mut matches: Vec<(String, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !show_hidden && !partial.starts_with('.') && is_hidden_name(&name, &dot_hidden) {
            continue;
        }
        let path = e.path();
        if !path.is_dir() {
            continue;
        }
        if !partial_lower.is_empty() && !name.to_lowercase().starts_with(&partial_lower) {
            continue;
        }
        matches.push((name, path));
    }
    matches.sort_by(|a, b| natural_cmp(&a.0, &b.0));

    let format_target = |p: &Path| -> String {
        if is_win {
            let mut s = display_path(sys, p);
            if !s.ends_with('\\') {
                s.push('\\');
            }
            s
        } else if is_tilde {
            if let Ok(rel) = p.strip_prefix(home) {
                format!("~/{}/", rel.to_string_lossy())
            } else {
                format!("{}/", p.to_string_lossy())
            }
        } else {
            let mut s = p.to_string_lossy().into_owned();
            if !s.ends_with('/') {
                s.push('/');
            }
            s
        }
    };

    let common_prefix = if matches.is_empty() {
        None
    } else if matches.len() == 1 {
        Some(format_target(&matches[0].1))
    } else {
        let first = &matches[0].0;
        let mut prefix_len = first.len();
        for (name, _) in &matches[1..] {
            let mut common = 0;
            for (c1, c2) in first.chars().zip(name.chars()) {
                if c1.to_lowercase().eq(c2.to_lowercase()) {
                    common += c1.len_utf8();
                } else {
                    break;
                }
            }
            prefix_len = prefix_len.min(common);
        }
        let common_name = &first[..prefix_len];
        let joined = base_linux.join(common_name);
        let disp = if is_win {
            display_path(sys, &joined)
        } else if is_tilde {
            if let Ok(rel) = joined.strip_prefix(home) {
                format!("~/{}", rel.to_string_lossy())
            } else {
                joined.to_string_lossy().into_owned()
            }
        } else {
            joined.to_string_lossy().into_owned()
        };
        Some(disp)
    };

    let suggestions = matches
        .into_iter()
        .take(limit)
        .map(|(name, linux_path)| AutocompleteItem {
            display_path: format_target(&linux_path),
            name,
            linux_path,
        })
        .collect();

    AutocompleteResult {
        common_prefix,
        suggestions,
    }
}

// ---------- Formatting ----------

pub fn human_size_localized(bytes: u64, units: &[&str; 5], decimal: char) -> String {
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} {}", units[0])
    } else {
        let s = format!("{v:.1}");
        let s = if decimal == '.' {
            s
        } else {
            s.replace('.', &decimal.to_string())
        };
        format!("{s} {}", units[i])
    }
}

/// `dd.mm.yyyy hh:mm` in local time.
pub fn format_time(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    // SAFETY: localtime_r writes into a stack-allocated libc::tm.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    format!(
        "{:02}.{:02}.{} {:02}:{:02}",
        tm.tm_mday,
        tm.tm_mon + 1,
        tm.tm_year + 1900,
        tm.tm_hour,
        tm.tm_min
    )
}

/// Formats `SystemTime` as ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_iso_utc(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    // SAFETY: gmtime_r writes into a stack-allocated libc::tm.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&secs, &mut tm) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Parses ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS...`) into `SystemTime`.
pub fn parse_iso_utc(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let h: i64 = s.get(11..13)?.parse().ok()?;
    let mi: i64 = s.get(14..16)?.parse().ok()?;
    let se: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let m_adj = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + se;
    if secs < 0 {
        None
    } else {
        Some(UNIX_EPOCH + Duration::from_secs(secs as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "favor-fileops-fsops-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn natural_order_unicode_and_numbers() {
        let mut v = vec!["файл10", "Файл2", "файл1", "file10", "File2", "file1", "a"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            vec!["a", "file1", "File2", "file10", "файл1", "Файл2", "файл10"]
        );
    }

    #[test]
    fn sort_and_folders_first() {
        let now = SystemTime::now();
        let make = |name: &str, is_dir: bool, size: u64, age_secs: u64| Entry {
            name: name.into(),
            path: PathBuf::from(name),
            is_dir,
            size,
            modified: Some(now - Duration::from_secs(age_secs)),
            created: None,
            mode: 0o644,
            uid: 1000,
            gid: 1000,
            kind: kind_of(Path::new(name), is_dir),
            hidden: false,
        };
        let mut v = vec![
            make("b.txt", false, 500, 10),
            make("zdir", true, 0, 50),
            make("a.png", false, 100, 100),
        ];
        sort_entries(&mut v, Sort::Size, true, true);
        assert_eq!(v[0].name, "zdir");
        assert_eq!(v[1].name, "b.txt");
        assert_eq!(v[2].name, "a.png");

        sort_entries(&mut v, Sort::Name, false, false);
        assert_eq!(v[0].name, "a.png");
        assert_eq!(v[1].name, "b.txt");
        assert_eq!(v[2].name, "zdir");
    }

    #[test]
    fn group_by_type_date_and_tags() {
        let now = SystemTime::now();
        let day = Duration::from_secs(86_400);
        let make = |name: &str, is_dir: bool, mod_time: SystemTime| Entry {
            name: name.into(),
            path: PathBuf::from(format!("/tmp/{name}")),
            is_dir,
            size: 10,
            modified: Some(mod_time),
            created: None,
            mode: 0o644,
            uid: 1000,
            gid: 1000,
            kind: kind_of(Path::new(name), is_dir),
            hidden: false,
        };
        let entries = vec![
            make("Docs", true, now),
            make("photo.png", false, now - day),
            make("report.pdf", false, now - day * 10),
            make("old.txt", false, now - day * 400),
        ];

        let by_type = group_entries(&entries, GroupBy::Type, now, |_| Vec::new());
        let keys: Vec<&str> = by_type.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, vec!["kind:folder", "kind:image", "kind:pdf", "kind:text"]);

        let by_date = group_entries(&entries, GroupBy::Date, now, |_| Vec::new());
        let dkeys: Vec<&str> = by_date.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(
            dkeys,
            vec!["date:today", "date:yesterday", "date:last_week", "date:older"]
        );

        let by_tag = group_entries(&entries, GroupBy::Tag, now, |p| {
            if p.ends_with("photo.png") {
                vec!["red".into(), "blue".into()]
            } else {
                Vec::new()
            }
        });
        let tkeys: Vec<&str> = by_tag.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(tkeys, vec!["tag:red", "tag:blue", "tag:none"]);
    }

    #[test]
    fn dot_hidden_and_windows_hidden() {
        let d = tmp("hidden");
        fs::write(d.join(".hidden"), "secret.txt\n#ignored\n").unwrap();
        fs::write(d.join("secret.txt"), "1").unwrap();
        fs::write(d.join("desktop.ini"), "2").unwrap();
        fs::create_dir(d.join("AppData")).unwrap();
        fs::write(d.join("visible.txt"), "3").unwrap();

        let shown = list_with_options(&d, false, Sort::Name, false, true).unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].name, "visible.txt");

        let all = list_with_options(&d, true, Sort::Name, false, true).unwrap();
        assert!(all.len() >= 5);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn templates_discover_localized_shablony_dir() {
        let d = tmp("templates");
        fs::create_dir_all(d.join("Шаблоны")).unwrap();
        fs::write(d.join("Шаблоны/Письмо.txt"), "Здравствуйте!").unwrap();
        let list = list_templates(&d);
        assert!(list.iter().any(|(n, _)| n == "Письмо.txt"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn breadcrumbs_and_autocomplete() {
        let d = tmp("crumbs");
        let sys = WinSysroot::new(d.join("root"), "Alex");
        let home = sys.drive_c().join("Users/Alex");
        fs::create_dir_all(home.join("Documents")).unwrap();
        fs::create_dir_all(home.join("Downloads")).unwrap();
        fs::create_dir_all(home.join("Desktop")).unwrap();

        let crumbs =
            build_breadcrumbs(&sys, &home, &home.join("Documents"), "Local disk (C:)", &|n| {
                (n == "Documents").then(|| "Документы".into())
            });
        let labels: Vec<&str> = crumbs.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, vec!["Local disk (C:)", "Users", "Alex", "Документы"]);
        assert_eq!(crumbs[3].display, "C:\\Users\\Alex\\Documents");

        let ac = autocomplete_path(&sys, &home, "C:\\Users\\Alex\\Do", false, 10);
        assert_eq!(ac.suggestions.len(), 2);
        assert_eq!(ac.common_prefix.as_deref(), Some("C:\\Users\\Alex\\Do"));

        let ac_one = autocomplete_path(&sys, &home, "C:\\Users\\Alex\\Doc", false, 10);
        assert_eq!(ac_one.suggestions.len(), 1);
        assert_eq!(
            ac_one.common_prefix.as_deref(),
            Some("C:\\Users\\Alex\\Documents\\")
        );

        let ac_tilde = autocomplete_path(&sys, &home, "~/Des", false, 10);
        assert_eq!(ac_tilde.suggestions.len(), 1);
        assert_eq!(ac_tilde.common_prefix.as_deref(), Some("~/Desktop/"));

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn unique_names_and_copy_cancel_and_trash() {
        let d = tmp("ops");
        fs::write(d.join("a.txt"), "x").unwrap();
        fs::write(d.join("a (2).txt"), "x").unwrap();
        assert_eq!(unique_name(&d, "a.txt"), d.join("a (3).txt"));
        assert_eq!(unique_name(&d, "a (2).txt"), d.join("a (3).txt"));
        // A year in brackets is part of the name.
        fs::write(d.join("r (2019).txt"), "x").unwrap();
        assert_eq!(unique_name(&d, "r (2019).txt"), d.join("r (2019) (2).txt"));

        fs::create_dir_all(d.join("src/inner")).unwrap();
        fs::write(d.join("src/inner/f.txt"), "hello").unwrap();
        fs::create_dir(d.join("dst")).unwrap();
        let c = paste(&d.join("src"), &d.join("dst"), false).unwrap();
        assert_eq!(fs::read_to_string(c.join("inner/f.txt")).unwrap(), "hello");
        assert!(paste(&d.join("src"), &d.join("src/inner"), true).is_err());

        let sys = WinSysroot::new(d.join("root"), "Alex");
        let docs = sys.drive_c().join("Users/Alex/Documents");
        fs::create_dir_all(&docs).unwrap();
        fs::write(docs.join("note.txt"), "x").unwrap();
        to_trash(&sys, &docs.join("note.txt")).unwrap();
        assert_eq!(trash_count(&sys), 1);
        let l = trash_list(&sys);
        restore(&l[0]).unwrap();
        assert_eq!(trash_count(&sys), 0);

        // "Empty automatically": only what is older than the limit goes.
        fs::write(docs.join("old.txt"), "o").unwrap();
        fs::write(docs.join("new.txt"), "n").unwrap();
        // A file last changed long ago but deleted just now is not "old" in the Trash.
        let long_ago = SystemTime::now() - Duration::from_secs(400 * 86_400);
        fs::File::options().write(true).open(docs.join("new.txt")).unwrap().set_modified(long_ago).unwrap();
        let old = to_trash(&sys, &docs.join("old.txt")).unwrap();
        to_trash(&sys, &docs.join("new.txt")).unwrap();
        let meta = old.with_file_name(format!("{}.favor_meta", old.file_name().unwrap().to_string_lossy()));
        let month_ago = SystemTime::now() - Duration::from_secs(31 * 86_400);
        fs::File::options().write(true).open(&meta).unwrap().set_modified(month_ago).unwrap();
        assert_eq!(purge_old_trash(&sys, Duration::from_secs(30 * 86_400)), 1);
        let left: Vec<String> = trash_list(&sys).into_iter().map(|t| t.name).collect();
        assert_eq!(left, vec!["new.txt".to_string()]);

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn mounts_and_iso_time_roundtrip() {
        let m = "/dev/sdb1 /media/USB\\040STICK vfat rw 0 0\nproc /proc proc rw 0 0\n";
        let v = extra_mounts(m);
        assert_eq!(
            v,
            vec![(PathBuf::from("/media/USB STICK"), "USB STICK".to_string())]
        );
        assert_eq!(format_mode(0o755, true), "drwxr-xr-x");
        assert_eq!(format_mode(0o644, false), "-rw-r--r--");
        let t = UNIX_EPOCH + Duration::from_secs(1_775_500_000);
        let iso = format_iso_utc(t);
        assert_eq!(parse_iso_utc(&iso), Some(t));
    }

    #[test]
    fn performance_20k_files_under_300ms() {
        let d = tmp("perf20k");
        for i in 0..20_000 {
            let _ = fs::File::create(d.join(format!("item_{i:05}.txt")));
        }
        let start = std::time::Instant::now();
        let entries = list_with_options(&d, false, Sort::Name, false, true).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(entries.len(), 20_000);
        assert!(
            elapsed < Duration::from_millis(300),
            "20,000 files took {:?} (must be < 300ms)",
            elapsed
        );
        let _ = fs::remove_dir_all(&d);
    }
}
