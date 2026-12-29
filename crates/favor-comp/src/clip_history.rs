//! Clipboard history (Super+V). The compositor copies every new clipboard selection (text and
//! PNG images) into `$XDG_RUNTIME_DIR/favor-clip/`: `index.tsv` (`id\tpinned\tkind`, newest
//! first) plus `<id>.txt` / `<id>.png`. The runtime dir is RAM-only and private, so history is
//! gone after logout like in Windows; pinned items are also kept in `~/.local/state/favor/`.
//! The `favor-clip` panel reads these files and asks the compositor to paste an entry.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Unpinned entries kept.
pub const MAX_ENTRIES: usize = 30;
const MAX_TEXT: usize = 1 << 20;
const MAX_PNG: usize = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Image,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Image => "image",
        }
    }
    fn ext(self) -> &'static str {
        match self {
            Kind::Text => "txt",
            Kind::Image => "png",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: u64,
    pub kind: Kind,
    pub pinned: bool,
    hash: u64,
}

#[derive(Debug)]
pub struct ClipHistory {
    dir: PathBuf,
    pinned_dir: Option<PathBuf>,
    entries: Vec<Entry>,
    next_id: u64,
}

pub type Shared = Arc<Mutex<ClipHistory>>;

fn hash_of(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn write_private(path: &Path, bytes: &[u8]) {
    if fs::write(path, bytes).is_ok() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

impl ClipHistory {
    pub fn new(dir: PathBuf, pinned_dir: Option<PathBuf>) -> Self {
        let _ = fs::create_dir_all(&dir);
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        let mut h = ClipHistory { dir, pinned_dir, entries: Vec::new(), next_id: 1 };
        h.restore_pinned();
        h.save_index();
        h
    }

    pub fn default_dirs() -> (PathBuf, Option<PathBuf>) {
        let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/run"));
        let pinned = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/favor/clipboard-pinned"));
        (run.join("favor-clip"), pinned)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn path_of(&self, e: &Entry) -> PathBuf {
        self.dir.join(format!("{}.{}", e.id, e.kind.ext()))
    }

    pub fn content(&self, id: u64) -> Option<(Kind, Vec<u8>)> {
        let e = self.entries.iter().find(|e| e.id == id)?;
        Some((e.kind, fs::read(self.path_of(e)).ok()?))
    }

    /// Adds an entry (an identical one moves to the top instead). Returns its id.
    pub fn add(&mut self, kind: Kind, bytes: &[u8]) -> Option<u64> {
        if bytes.is_empty() || (kind == Kind::Text && String::from_utf8_lossy(bytes).trim().is_empty()) {
            return None;
        }
        let hash = hash_of(bytes);
        if let Some(i) = self.entries.iter().position(|e| e.hash == hash && e.kind == kind) {
            let e = self.entries.remove(i);
            let id = e.id;
            self.entries.insert(0, e);
            self.save_index();
            return Some(id);
        }
        let id = self.next_id;
        self.next_id += 1;
        let e = Entry { id, kind, pinned: false, hash };
        write_private(&self.path_of(&e), bytes);
        self.entries.insert(0, e);
        // Drop the oldest unpinned entries beyond the limit.
        let mut unpinned = 0;
        let mut drop = Vec::new();
        for e in &self.entries {
            if !e.pinned {
                unpinned += 1;
                if unpinned > MAX_ENTRIES {
                    drop.push(e.id);
                }
            }
        }
        for id in drop {
            self.remove(id);
        }
        self.save_index();
        Some(id)
    }

    pub fn remove(&mut self, id: u64) {
        if let Some(i) = self.entries.iter().position(|e| e.id == id) {
            let e = self.entries.remove(i);
            let _ = fs::remove_file(self.path_of(&e));
            if e.pinned {
                self.unpin_file(&e);
            }
            self.save_index();
        }
    }

    /// Removes everything except pinned entries.
    pub fn clear(&mut self) {
        let ids: Vec<u64> = self.entries.iter().filter(|e| !e.pinned).map(|e| e.id).collect();
        for id in ids {
            self.remove(id);
        }
        self.save_index();
    }

    pub fn toggle_pin(&mut self, id: u64) {
        let Some(i) = self.entries.iter().position(|e| e.id == id) else { return };
        self.entries[i].pinned = !self.entries[i].pinned;
        let e = self.entries[i].clone();
        if e.pinned {
            if let Some(dir) = &self.pinned_dir {
                let _ = fs::create_dir_all(dir);
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
                if let Ok(bytes) = fs::read(self.path_of(&e)) {
                    write_private(&dir.join(format!("{}.{}", e.hash, e.kind.ext())), &bytes);
                }
            }
        } else {
            self.unpin_file(&e);
        }
        self.save_index();
    }

    fn unpin_file(&self, e: &Entry) {
        if let Some(dir) = &self.pinned_dir {
            let _ = fs::remove_file(dir.join(format!("{}.{}", e.hash, e.kind.ext())));
        }
    }

    fn restore_pinned(&mut self) {
        let Some(dir) = self.pinned_dir.clone() else { return };
        for f in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = f.path();
            let kind = match p.extension().and_then(|x| x.to_str()) {
                Some("txt") => Kind::Text,
                Some("png") => Kind::Image,
                _ => continue,
            };
            if let Ok(bytes) = fs::read(&p) {
                if let Some(id) = self.add(kind, &bytes) {
                    if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
                        e.pinned = true;
                    }
                }
            }
        }
    }

    fn save_index(&self) {
        let body: String =
            self.entries.iter().map(|e| format!("{}\t{}\t{}\n", e.id, u8::from(e.pinned), e.kind.as_str())).collect();
        let tmp = self.dir.join("index.tsv.tmp");
        write_private(&tmp, body.as_bytes());
        let _ = fs::rename(tmp, self.dir.join("index.tsv"));
    }
}

/// Preferred MIME type to copy out of a selection, or `None` (nothing useful / a secret).
pub fn pick_mime(mimes: &[String]) -> Option<(String, Kind)> {
    // Password managers mark secrets; never store those.
    if mimes.iter().any(|m| m == "x-kde-passwordManagerHint" || m == "application/x-favor-sensitive") {
        return None;
    }
    for m in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING", "TEXT"] {
        if mimes.iter().any(|x| x == m) {
            return Some((m.to_string(), Kind::Text));
        }
    }
    if mimes.iter().any(|x| x == "image/png") {
        return Some(("image/png".to_string(), Kind::Image));
    }
    mimes.iter().any(|x| x == "image/bmp").then(|| ("image/bmp".to_string(), Kind::Image))
}

/// The text copied last, for the fields of the shell. The file is read once per entry.
pub fn newest_text(history: Shared) -> impl Fn() -> Option<String> {
    let known = std::cell::RefCell::new(None::<(u64, String)>);
    move || {
        let history = history.lock().ok()?;
        let newest = history.entries().first().filter(|e| e.kind == Kind::Text)?;
        let mut known = known.borrow_mut();
        if known.as_ref().is_none_or(|(id, _)| *id != newest.id) {
            let (_, bytes) = history.content(newest.id)?;
            *known = Some((newest.id, String::from_utf8_lossy(&bytes).into_owned()));
        }
        known.as_ref().map(|(_, text)| text.clone())
    }
}

/// Creates a pipe; the write end goes to the selection owner, the read end is drained on a
/// thread (bounded size and time) and stored in `history`; `done` hears of the entry there.
pub fn capture(history: Shared, kind: Kind, done: impl FnOnce(u64, &[u8]) + Send + 'static) -> Option<OwnedFd> {
    let mut fds = [0i32; 2];
    // SAFETY: pipe2(2) fills two descriptors we immediately take ownership of.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return None;
    }
    // SAFETY: both descriptors were just created by pipe2 and are owned here.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let limit = if kind == Kind::Text { MAX_TEXT } else { MAX_PNG };
    let _ = std::thread::Builder::new().name("favor-clip-capture".into()).spawn(move || {
        let mut f = fs::File::from(read);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut buf = Vec::new();
        let mut chunk = [0u8; 65536];
        loop {
            if Instant::now() > deadline || buf.len() > limit {
                return;
            }
            match f.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => return,
            }
        }
        if kind == Kind::Image {
            if buf.starts_with(b"BM") {
                // Transcode Wine/X11 CF_DIB (image/bmp) clipboard images to PNG for history & Wayland apps.
                let Ok(img) = image::load_from_memory_with_format(&buf, image::ImageFormat::Bmp) else {
                    return;
                };
                let mut png_out = std::io::Cursor::new(Vec::new());
                if img.write_to(&mut png_out, image::ImageFormat::Png).is_err() {
                    return;
                }
                buf = png_out.into_inner();
            } else if !buf.starts_with(b"\x89PNG") {
                return;
            }
        }
        let id = history.lock().ok().and_then(|mut h| h.add(kind, &buf));
        if let Some(id) = id {
            done(id, &buf);
        }
    });
    Some(write)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_dedupe_limit_pin_and_clear() {
        let d = tempfile::tempdir().unwrap();
        let mut h = ClipHistory::new(d.path().join("run"), Some(d.path().join("pinned")));
        let a = h.add(Kind::Text, b"hello").unwrap();
        let b = h.add(Kind::Text, b"world").unwrap();
        assert_eq!(h.add(Kind::Text, b"hello"), Some(a), "same text moves up");
        assert_eq!(h.entries()[0].id, a);
        assert!(h.add(Kind::Text, b"   ").is_none());
        h.toggle_pin(b);
        for i in 0..40 {
            h.add(Kind::Text, format!("t{i}").as_bytes());
        }
        assert_eq!(h.entries().iter().filter(|e| !e.pinned).count(), MAX_ENTRIES);
        assert!(h.entries().iter().any(|e| e.id == b), "pinned entries survive the limit");
        let idx = fs::read_to_string(d.path().join("run/index.tsv")).unwrap();
        assert_eq!(idx.lines().count(), MAX_ENTRIES + 1);
        h.clear();
        assert_eq!(h.entries().len(), 1);
        assert_eq!(h.content(b).unwrap().1, b"world");
        // Pinned items come back in a new session.
        let h2 = ClipHistory::new(d.path().join("run2"), Some(d.path().join("pinned")));
        assert_eq!(h2.entries().len(), 1);
        assert!(h2.entries()[0].pinned);
    }

    #[test]
    fn mime_choice_skips_secrets() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(pick_mime(&v(&["text/html", "text/plain"])).unwrap().0, "text/plain");
        assert_eq!(pick_mime(&v(&["image/png"])).unwrap().1, Kind::Image);
        assert_eq!(pick_mime(&v(&["image/bmp"])).unwrap(), ("image/bmp".to_string(), Kind::Image));
        assert!(pick_mime(&v(&["text/plain", "x-kde-passwordManagerHint"])).is_none());
        assert!(pick_mime(&v(&["application/octet-stream"])).is_none());
    }
}
