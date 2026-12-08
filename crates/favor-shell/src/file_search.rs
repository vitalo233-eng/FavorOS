//! File search for the overview («Type to search apps and files»).
//!
//! A background thread walks the user's folders (`C:\Users\<name>` and the Linux home) into an
//! in-memory name index; it is refreshed when the overview opens and the index is older than a
//! minute. Matching runs on the compositor thread over plain strings (≈50k names in well under
//! a millisecond), so typing never waits for the disk.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_FILES: usize = 60_000;
const MAX_DEPTH: usize = 7;
const REFRESH: Duration = Duration::from_secs(60);
/// Results shown under the app grid.
pub const MAX_RESULTS: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct FileHit {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

#[derive(Debug, Default)]
struct Index {
    /// (lowercase name, entry)
    files: Vec<(String, FileHit)>,
    built: Option<Instant>,
    building: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FileSearch {
    roots: Vec<PathBuf>,
    index: Arc<Mutex<Index>>,
}

const SKIP_DIRS: [&str; 8] = ["node_modules", "target", "__pycache__", "AppData", "Application Data", "$Recycle.Bin", "site-packages", "venv"];

fn walk(dir: &Path, depth: usize, out: &mut Vec<(String, FileHit)>) {
    if depth > MAX_DEPTH || out.len() >= MAX_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.starts_with("~$") {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let is_dir = ft.is_dir();
        if is_dir && SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let path = e.path();
        out.push((name.to_lowercase(), FileHit { name, path: path.clone(), is_dir }));
        if out.len() >= MAX_FILES {
            return;
        }
        if is_dir {
            subdirs.push(path);
        }
    }
    for d in subdirs {
        walk(&d, depth + 1, out);
    }
}

/// Lower is better: exact name, name prefix, word prefix, substring; `None` = no match.
pub fn score(name_lower: &str, query: &str) -> Option<u32> {
    let stem = name_lower.rsplit_once('.').map(|(s, _)| s).unwrap_or(name_lower);
    if stem == query || name_lower == query {
        return Some(0);
    }
    if name_lower.starts_with(query) {
        return Some(1);
    }
    if name_lower.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(query)) {
        return Some(2);
    }
    name_lower.contains(query).then_some(3)
}

impl FileSearch {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots, index: Arc::default() }
    }

    /// `C:\Users\<user>` and the Linux home (when different and present).
    pub fn default_roots(favor_root: &Path, user_name: &str) -> Vec<PathBuf> {
        let user = if user_name.trim().is_empty() { "User" } else { user_name.trim() };
        let users = favor_root.join("drive_c").join("Users").join(user);
        let mut v = vec![users.clone()];
        if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
            // The Linux home is often the same folder as C:\Users\<user> (bind mount / link).
            let same = |a: &Path, b: &Path| match (std::fs::metadata(a), std::fs::metadata(b)) {
                (Ok(x), Ok(y)) => {
                    use std::os::unix::fs::MetadataExt;
                    x.dev() == y.dev() && x.ino() == y.ino()
                }
                _ => false,
            };
            if h.is_dir() && h != Path::new("/root") && !same(&h, &users) {
                v.push(h);
            }
        }
        v
    }

    /// Starts a rebuild in the background when the index is missing or stale.
    pub fn refresh_if_stale(&self) {
        {
            let Ok(mut ix) = self.index.lock() else { return };
            if ix.building || ix.built.is_some_and(|t| t.elapsed() < REFRESH) {
                return;
            }
            ix.building = true;
        }
        let (roots, index) = (self.roots.clone(), self.index.clone());
        let _ = std::thread::Builder::new().name("favor-file-index".into()).spawn(move || {
            let mut files = Vec::new();
            for r in &roots {
                walk(r, 0, &mut files);
            }
            if let Ok(mut ix) = index.lock() {
                ix.files = files;
                ix.built = Some(Instant::now());
                ix.building = false;
            }
        });
    }

    /// Best matches for `query` (case-insensitive), folders and files mixed by score.
    pub fn search(&self, query: &str) -> Vec<FileHit> {
        let q = query.trim().to_lowercase();
        if q.chars().count() < 2 {
            return Vec::new();
        }
        let Ok(ix) = self.index.try_lock() else { return Vec::new() };
        let mut hits: Vec<(u32, usize, &FileHit)> = ix
            .files
            .iter()
            .filter_map(|(n, h)| score(n, &q).map(|s| (s, h.path.as_os_str().len(), h)))
            .collect();
        hits.sort_by_key(|(s, len, _)| (*s, *len));
        hits.into_iter().take(MAX_RESULTS).map(|(_, _, h)| h.clone()).collect()
    }

    pub fn is_ready(&self) -> bool {
        self.index.lock().is_ok_and(|ix| ix.built.is_some())
    }
}

/// Program and arguments that open `hit` (folders in Files, images in Viewer, text in the
/// editor, everything else with its default app via `favor-files --open`).
pub fn open_command(hit: &FileHit) -> (String, Vec<String>) {
    let p = hit.path.to_string_lossy().into_owned();
    if hit.is_dir {
        return ("favor-files".into(), vec![p]);
    }
    let ext = hit.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tiff" | "svg" | "avif" | "heic" => ("favor-viewer".into(), vec![p]),
        "txt" | "md" | "log" | "conf" | "ini" | "toml" | "json" | "csv" | "rs" | "py" | "sh" | "c" | "h" | "js" | "ts" | "xml" | "yaml"
        | "yml" => ("favor-text".into(), vec![p]),
        "exe" | "msi" | "bat" | "cmd" => ("favor-win".into(), vec![p]),
        _ => ("favor-files".into(), vec!["--open".into(), p]),
    }
}

/// Folder shown under the file name: `C:\Users\User\Documents` style when possible.
pub fn display_parent(hit: &FileHit, favor_root: &Path) -> String {
    let parent = hit.path.parent().unwrap_or(Path::new("/"));
    let drive = favor_root.join("drive_c");
    match parent.strip_prefix(&drive) {
        Ok(rel) => format!("C:\\{}", rel.to_string_lossy().replace('/', "\\")),
        Err(_) => parent.to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoring_and_search() {
        assert_eq!(score("report.pdf", "report"), Some(0));
        assert_eq!(score("report-2024.pdf", "rep"), Some(1));
        assert_eq!(score("annual report.pdf", "rep"), Some(2));
        assert_eq!(score("myreport.pdf", "port"), Some(3));
        assert_eq!(score("photo.jpg", "zzz"), None);

        let d = tempfile::tempdir().unwrap();
        let docs = d.path().join("drive_c/Users/Іван/Documents");
        std::fs::create_dir_all(docs.join("Проект")).unwrap();
        std::fs::create_dir_all(d.path().join("drive_c/Users/Іван/.cache")).unwrap();
        std::fs::write(docs.join("Отчёт за год.odt"), "x").unwrap();
        std::fs::write(docs.join("Проект/план.txt"), "x").unwrap();
        std::fs::write(d.path().join("drive_c/Users/Іван/.cache/отчёт-скрытый"), "x").unwrap();
        let fs = FileSearch::new(vec![d.path().join("drive_c/Users/Іван")]);
        fs.refresh_if_stale();
        let t = Instant::now();
        while !fs.is_ready() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let hits = fs.search("отч");
        assert_eq!(hits.len(), 1, "hidden folders are skipped");
        assert_eq!(hits[0].name, "Отчёт за год.odt");
        assert!(fs.search("план")[0].path.ends_with("Проект/план.txt"));
        assert!(fs.search("п").is_empty(), "one letter is too short");
        assert_eq!(display_parent(&hits[0], d.path()), "C:\\Users\\Іван\\Documents");
        assert_eq!(open_command(&fs.search("план")[0]).0, "favor-text");
        assert_eq!(open_command(&fs.search("проект")[0]).0, "favor-files");
    }
}
