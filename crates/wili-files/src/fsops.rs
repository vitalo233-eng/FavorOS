//! File-system side of the Files app: listing, kinds, copy/move/rename, recycle bin
//! (`C:\$Recycle.Bin`, same format as the old explorer: `<stamp>__<name>` + `.winos_meta`),
//! drives and Windows-style display paths through `winos_sysroot`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use winos_sysroot::WinSysroot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Image,
    Video,
    Audio,
    Text,
    Code,
    Archive,
    Program,
    Document,
    Other,
}

impl Kind {
    pub fn key(self) -> &'static str {
        match self {
            Kind::Folder => "folder",
            Kind::Image => "image",
            Kind::Video => "video",
            Kind::Audio => "audio",
            Kind::Text => "text",
            Kind::Code => "code",
            Kind::Archive => "archive",
            Kind::Program => "program",
            Kind::Document => "document",
            Kind::Other => "file",
        }
    }
}

pub fn kind_of(path: &Path, is_dir: bool) -> Kind {
    if is_dir {
        return Kind::Folder;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tif" | "tiff" | "avif" | "heic" => Kind::Image,
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "m4v" => Kind::Video,
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "wma" => Kind::Audio,
        "txt" | "md" | "log" | "ini" | "cfg" | "conf" | "toml" | "yaml" | "yml" | "csv" => Kind::Text,
        "rs" | "c" | "h" | "cpp" | "hpp" | "py" | "js" | "ts" | "sh" | "json" | "xml" | "html" | "css" | "slint" | "java" | "go" => Kind::Code,
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" | "zst" | "iso" => Kind::Archive,
        "exe" | "msi" | "bat" | "cmd" | "lnk" | "appimage" | "flatpakref" => Kind::Program,
        "pdf" | "doc" | "docx" | "odt" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" | "odp" | "rtf" | "epub" => Kind::Document,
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
    pub kind: Kind,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Name,
    Modified,
    Size,
    Kind,
}

/// Lists a directory: folders first, then by the sort key (names compared naturally).
pub fn list(dir: &Path, show_hidden: bool, sort: Sort, descending: bool) -> io::Result<Vec<Entry>> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // Like Windows: AppData and system files (desktop.ini, thumbs.db) are hidden too.
        let lower = name.to_ascii_lowercase();
        let hidden = name.starts_with('.')
            || name.ends_with(".winos_meta")
            || lower == "appdata"
            || lower == "desktop.ini"
            || lower == "thumbs.db"
            || lower == "ntuser.dat";
        if hidden && !show_hidden {
            continue;
        }
        let path = e.path();
        let meta = fs::metadata(&path).or_else(|_| e.metadata());
        let (is_dir, size, modified) = match meta {
            Ok(m) => (m.is_dir(), if m.is_dir() { 0 } else { m.len() }, m.modified().ok()),
            Err(_) => (false, 0, None),
        };
        let kind = kind_of(&path, is_dir);
        v.push(Entry { name, path, is_dir, size, modified, kind, hidden });
    }
    sort_entries(&mut v, sort, descending);
    Ok(v)
}

pub fn sort_entries(v: &mut [Entry], sort: Sort, descending: bool) {
    v.sort_by(|a, b| {
        let dirs = b.is_dir.cmp(&a.is_dir);
        if dirs != std::cmp::Ordering::Equal {
            return dirs;
        }
        let ord = match sort {
            Sort::Name => natural_cmp(&a.name, &b.name),
            Sort::Modified => a.modified.cmp(&b.modified).then_with(|| natural_cmp(&a.name, &b.name)),
            Sort::Size => a.size.cmp(&b.size).then_with(|| natural_cmp(&a.name, &b.name)),
            Sort::Kind => a.kind.key().cmp(b.kind.key()).then_with(|| natural_cmp(&a.name, &b.name)),
        };
        if descending {
            ord.reverse()
        } else {
            ord
        }
    });
}

/// Case-insensitive comparison where digit runs compare as numbers ("file2" < "file10").
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let mut n1 = String::new();
                while let Some(c) = x.peek().filter(|c| c.is_ascii_digit()) {
                    n1.push(*c);
                    x.next();
                }
                let mut n2 = String::new();
                while let Some(c) = y.peek().filter(|c| c.is_ascii_digit()) {
                    n2.push(*c);
                    y.next();
                }
                let (t1, t2) = (n1.trim_start_matches('0'), n2.trim_start_matches('0'));
                let ord = t1.len().cmp(&t2.len()).then_with(|| t1.cmp(t2));
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                let ord = c.to_lowercase().cmp(d.to_lowercase());
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// `name`, `name (2)`, `name (3)`… — first that does not exist in `dir`.
pub fn unique_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let (stem, ext) = match (p.file_stem().and_then(|s| s.to_str()), p.extension().and_then(|s| s.to_str())) {
        (Some(s), Some(e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (2..).map(|i| dir.join(format!("{stem} ({i}){ext}"))).find(|p| !p.exists()).expect("unbounded")
}

/// Name allowed for a file: not empty, no slash, not "." / "..", ≤ 255 bytes.
pub fn valid_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n != "." && n != ".." && !n.contains('/') && !n.contains('\0') && n.len() <= 255
}

pub fn new_folder(dir: &Path, base: &str) -> io::Result<PathBuf> {
    let p = unique_name(dir, base);
    fs::create_dir(&p)?;
    Ok(p)
}

pub fn rename(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    if !valid_name(new_name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid name"));
    }
    let target = path.with_file_name(new_name.trim());
    if target.exists() && target != path {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"));
    }
    fs::rename(path, &target)?;
    Ok(target)
}

fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    copy_progress(src, dst, &mut |_| true)
}

/// Copies with progress: `on_bytes(n)` after each chunk; returning false cancels.
pub fn copy_progress(src: &Path, dst: &Path, on_bytes: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
    use std::io::{Read, Write};
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        std::os::unix::fs::symlink(target, dst)?;
    } else if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)?.flatten() {
            copy_progress(&e.path(), &dst.join(e.file_name()), on_bytes)?;
        }
    } else {
        let mut r = fs::File::open(src)?;
        let mut w = fs::File::create(dst)?;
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
        let _ = w.set_permissions(meta.permissions());
    }
    Ok(())
}

/// Total size of files under `p` (for progress).
pub fn tree_size(p: &Path) -> u64 {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::read_dir(p).into_iter().flatten().flatten().map(|e| tree_size(&e.path())).sum(),
        Ok(m) if m.is_file() => m.len(),
        _ => 0,
    }
}

/// Copies (or moves) `src` into `dir`, never overwriting: a clash gets a « (2)» suffix.
/// Moving into the same folder is a no-op; copying a folder into itself is refused.
#[cfg(test)]
pub fn paste(src: &Path, dir: &Path, cut: bool) -> io::Result<PathBuf> {
    paste_progress(src, dir, cut, &mut |_| true)
}

/// `paste` with byte progress (moves within one file system report nothing).
pub fn paste_progress(src: &Path, dir: &Path, cut: bool, on_bytes: &mut dyn FnMut(u64) -> bool) -> io::Result<PathBuf> {
    let name = src.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no name"))?;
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

fn remove_any(p: &Path) -> io::Result<()> {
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
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "deleted".into());
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let stored = bin.join(format!("{stamp}__{name}"));
    let orig = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if fs::rename(path, &stored).is_err() {
        copy_recursive(path, &stored)?;
        remove_any(path)?;
    }
    fs::write(bin.join(format!("{stamp}__{name}.winos_meta")), orig.to_string_lossy().as_bytes())?;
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
            if stored_name.ends_with(".winos_meta") {
                return None;
            }
            let meta = e.metadata().ok();
            let original = fs::read_to_string(bin.join(format!("{stored_name}.winos_meta")))
                .map(|s| PathBuf::from(s.trim()))
                .unwrap_or_default();
            Some(Trashed {
                stored: e.path(),
                name: stored_name.split_once("__").map(|(_, n)| n.to_string()).unwrap_or(stored_name.clone()),
                original,
                is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                deleted: meta.and_then(|m| m.modified().ok()),
            })
        })
        .collect();
    out.sort_by(|a, b| b.stored.cmp(&a.stored));
    out
}

pub fn restore(t: &Trashed) -> io::Result<PathBuf> {
    let dir = t.original.parent().map(Path::to_path_buf).unwrap_or_default();
    fs::create_dir_all(&dir)?;
    let target = unique_name(&dir, &t.name);
    if fs::rename(&t.stored, &target).is_err() {
        copy_recursive(&t.stored, &target)?;
        remove_any(&t.stored)?;
    }
    let meta = t.stored.with_file_name(format!("{}.winos_meta", t.stored.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_file(meta);
    Ok(target)
}

pub fn delete_forever(t: &Trashed) -> io::Result<()> {
    remove_any(&t.stored)?;
    let meta = t.stored.with_file_name(format!("{}.winos_meta", t.stored.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_file(meta);
    Ok(())
}

pub fn empty_trash(sys: &WinSysroot) -> io::Result<()> {
    for t in trash_list(sys) {
        delete_forever(&t)?;
    }
    Ok(())
}

// ---------- Drives ----------

#[derive(Debug, Clone, PartialEq)]
pub struct Drive {
    pub label: String,
    pub path: PathBuf,
    pub total: u64,
    pub free: u64,
    pub removable: bool,
}

pub fn space(path: &Path) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0)
        .then(|| (st.f_blocks as u64 * st.f_frsize as u64, st.f_bavail as u64 * st.f_frsize as u64))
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
            let user = mp.starts_with("/media/") || mp.starts_with("/run/media/") || mp.starts_with("/mnt/");
            (user && FS.contains(&fs) && dev.starts_with("/dev/")).then(|| {
                let label = Path::new(&mp).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                (PathBuf::from(mp), label)
            })
        })
        .collect()
}

pub fn drives(sys: &WinSysroot) -> Vec<Drive> {
    let mut v = Vec::new();
    let c = sys.drive_c();
    if let Some((total, free)) = space(&c) {
        v.push(Drive { label: "C:".into(), path: c, total, free, removable: false });
    }
    for (path, label) in extra_mounts(&fs::read_to_string("/proc/mounts").unwrap_or_default()) {
        if let Some((total, free)) = space(&path) {
            v.push(Drive { label, path, total, free, removable: true });
        }
    }
    v
}

// ---------- Formatting ----------

pub fn human_size(bytes: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// `dd.mm.yyyy hh:mm` in local time.
pub fn format_time(t: SystemTime) -> String {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as libc::time_t).unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    format!("{:02}.{:02}.{} {:02}:{:02}", tm.tm_mday, tm.tm_mon + 1, tm.tm_year + 1900, tm.tm_hour, tm.tm_min)
}

/// Windows-style path when inside a mapped drive, else the Linux path.
pub fn display_path(sys: &WinSysroot, path: &Path) -> String {
    sys.linux_to_win(path).unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Path typed into the address bar: `C:\…`, `~`, or an absolute Linux path.
pub fn parse_location(sys: &WinSysroot, home: &Path, text: &str) -> Option<PathBuf> {
    let t = text.trim();
    if t.len() >= 2 && t.as_bytes()[1] == b':' {
        return sys.win_to_linux(t).ok();
    }
    if t == "~" {
        return Some(home.to_path_buf());
    }
    if let Some(rest) = t.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    t.starts_with('/').then(|| PathBuf::from(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("wili-files-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["file10", "File2", "file1", "a"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["a", "file1", "File2", "file10"]);
    }

    #[test]
    fn unique_names() {
        let d = tmp();
        fs::write(d.join("a.txt"), "x").unwrap();
        fs::write(d.join("a (2).txt"), "x").unwrap();
        assert_eq!(unique_name(&d, "a.txt"), d.join("a (3).txt"));
        assert_eq!(unique_name(&d, "b"), d.join("b"));
        fs::create_dir(d.join("New folder")).unwrap();
        assert_eq!(new_folder(&d, "New folder").unwrap(), d.join("New folder (2)"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_move_and_refuse_self() {
        let d = tmp();
        fs::create_dir_all(d.join("src/inner")).unwrap();
        fs::write(d.join("src/inner/f.txt"), "hello").unwrap();
        fs::create_dir(d.join("dst")).unwrap();
        let c = paste(&d.join("src"), &d.join("dst"), false).unwrap();
        assert_eq!(fs::read_to_string(c.join("inner/f.txt")).unwrap(), "hello");
        let c2 = paste(&d.join("src"), &d.join("dst"), false).unwrap();
        assert_eq!(c2, d.join("dst/src (2)"));
        assert!(paste(&d.join("src"), &d.join("src/inner"), true).is_err());
        let m = paste(&d.join("src"), &d.join("dst/src"), true).unwrap();
        assert!(!d.join("src").exists() && m.join("inner/f.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_progress_and_cancel() {
        let d = tmp();
        std::fs::write(d.join("big"), vec![7u8; 3 << 20]).unwrap();
        std::fs::create_dir(d.join("out")).unwrap();
        let mut seen = 0;
        paste_progress(&d.join("big"), &d.join("out"), false, &mut |n| {
            seen += n;
            true
        })
        .unwrap();
        assert_eq!(seen, 3 << 20);
        assert_eq!(tree_size(&d.join("out")), 3 << 20);
        let r = paste_progress(&d.join("big"), &d.join("out"), false, &mut |_| false);
        assert!(r.is_err());
        assert!(!d.join("out/big (2)").exists(), "cancelled copy is removed");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn trash_roundtrip() {
        let d = tmp();
        let sys = WinSysroot::new(d.join("root"), "Alex");
        let docs = sys.drive_c().join("Users/Alex/Documents");
        fs::create_dir_all(&docs).unwrap();
        fs::write(docs.join("note.txt"), "x").unwrap();
        to_trash(&sys, &docs.join("note.txt")).unwrap();
        assert!(!docs.join("note.txt").exists());
        let l = trash_list(&sys);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].name, "note.txt");
        let back = restore(&l[0]).unwrap();
        assert_eq!(fs::read_to_string(back).unwrap(), "x");
        assert!(trash_list(&sys).is_empty());
        fs::write(docs.join("b.txt"), "y").unwrap();
        to_trash(&sys, &docs.join("b.txt")).unwrap();
        empty_trash(&sys).unwrap();
        assert!(trash_list(&sys).is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn mounts_and_paths() {
        let m = "/dev/sdb1 /media/USB\\040STICK vfat rw 0 0\nproc /proc proc rw 0 0\n/dev/sda2 / ext4 rw 0 0\n";
        let v = extra_mounts(m);
        assert_eq!(v, vec![(PathBuf::from("/media/USB STICK"), "USB STICK".to_string())]);
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(12), "12 B");
        assert!(valid_name("a b.txt") && !valid_name("a/b") && !valid_name(".."));
        let d = tmp();
        let sys = WinSysroot::new(d.join("root"), "Alex");
        fs::create_dir_all(sys.drive_c().join("Users")).unwrap();
        assert_eq!(display_path(&sys, &sys.drive_c().join("Users")), "C:\\Users");
        assert_eq!(parse_location(&sys, Path::new("/home/a"), "~/x"), Some(PathBuf::from("/home/a/x")));
        let _ = fs::remove_dir_all(&d);
    }
}
