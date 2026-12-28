//! FavorOS Notes: the library of notes (`favor-notes`).
//!
//! One note is one Markdown file in the person's `~/Documents/Notes` (or `$FAVOR_NOTES_DIR`),
//! mode 0600: a small header between `---` lines (title, pin, folder, tags) and the text as it was
//! typed. Files of other programs (`.md` without a header, plain `.txt`) are notes too and are
//! never rewritten until the person edits them. Every write is atomic (temporary file, fsync,
//! rename, fsync of the folder), a file changed by someone else since it was read is never
//! overwritten (the text goes to a copy), a deleted note waits in `.deleted` for undo.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Larger files are listed but not opened in the editor (it would crawl).
pub const MAX_EDIT_BYTES: u64 = 1024 * 1024;
/// Search looks at this many bytes of a note.
const HAYSTACK_BYTES: usize = 256 * 1024;
/// How long a deleted note can still be brought back from `.deleted`.
pub const KEEP_DELETED: Duration = Duration::from_secs(30 * 24 * 3600);
const DELETED_DIR: &str = ".deleted";
const IMPORTED_MARK: &str = ".imported-notes-toml";

/// What a file looked like when it was read or written: another program changing it shows here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub mtime_ns: i128,
    pub len: u64,
}

impl Stamp {
    pub fn of(meta: &fs::Metadata) -> Stamp {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i128)
            .unwrap_or(0);
        Stamp { mtime_ns, len: meta.len() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// File name without the extension.
    pub id: String,
    pub title: String,
    pub body: String,
    pub folder: String,
    pub tags: Vec<String>,
    pub pinned: bool,
    /// `.txt` and files without our header keep their form until edited.
    pub plain: bool,
    pub ext: String,
    pub modified: u64,
    /// File too large for the editor: shown, not opened.
    pub too_large: bool,
    /// Header lines this program does not know: kept as they were.
    pub extra_header: Vec<String>,
    /// Is on disk, with this stamp (None for a draft).
    pub stamp: Option<Stamp>,
    haystack: String,
    pub preview: String,
}

impl Note {
    pub fn draft(id: String) -> Note {
        let mut n = Note {
            id,
            title: String::new(),
            body: String::new(),
            folder: String::new(),
            tags: Vec::new(),
            pinned: false,
            plain: false,
            ext: "md".into(),
            modified: now_unix(),
            too_large: false,
            extra_header: Vec::new(),
            stamp: None,
            haystack: String::new(),
            preview: String::new(),
        };
        n.reindex();
        n
    }

    pub fn is_empty(&self) -> bool {
        self.title.trim().is_empty() && self.body.trim().is_empty()
    }

    /// The title, or the first line of the text when there is no title.
    pub fn display_title(&self) -> String {
        let t = self.title.trim();
        if !t.is_empty() {
            return one_line(t, 120);
        }
        first_line(&self.body).map(|l| one_line(l.trim_start_matches('#').trim(), 120)).unwrap_or_default()
    }

    pub fn file_name(&self) -> String {
        format!("{}.{}", self.id, self.ext)
    }

    /// Done and total items of the `- [ ]` / `- [x]` lines of the text.
    pub fn checklist_progress(&self) -> (usize, usize) {
        let (mut done, mut total) = (0, 0);
        for line in self.body.lines() {
            let t = line.trim_start();
            if t.starts_with("- [x] ") || t.starts_with("- [X] ") {
                done += 1;
                total += 1;
            } else if t.starts_with("- [ ] ") {
                total += 1;
            }
        }
        (done, total)
    }

    /// Call after the title, text, folder or tags changed.
    pub fn reindex(&mut self) {
        let mut h = String::with_capacity(self.body.len().min(HAYSTACK_BYTES) + 64);
        h.push_str(&self.title.to_lowercase());
        h.push('\n');
        h.push_str(&self.folder.to_lowercase());
        for t in &self.tags {
            h.push('\n');
            h.push_str(&t.to_lowercase());
        }
        h.push('\n');
        let mut end = self.body.len().min(HAYSTACK_BYTES);
        while !self.body.is_char_boundary(end) {
            end -= 1;
        }
        h.push_str(&self.body[..end].to_lowercase());
        self.haystack = h;
        // The first line of text that is not the title, for the list.
        let title = self.display_title();
        self.preview = self
            .body
            .lines()
            .take(50)
            .map(|l| l.trim().trim_start_matches('#').trim())
            .filter(|l| !l.is_empty())
            .find(|l| one_line(l, 120) != title)
            .map(|l| one_line(l, 120))
            .unwrap_or_default();
    }

    /// The bytes of the file.
    pub fn render(&self) -> String {
        if self.plain {
            return self.body.clone();
        }
        let mut out = String::from("---\n");
        if !self.title.trim().is_empty() {
            out.push_str(&format!("title: {}\n", one_line(self.title.trim(), 500)));
        }
        if self.pinned {
            out.push_str("pinned: true\n");
        }
        if !self.folder.trim().is_empty() {
            out.push_str(&format!("folder: {}\n", one_line(self.folder.trim(), 200)));
        }
        if !self.tags.is_empty() {
            let tags: Vec<String> = self.tags.iter().map(|t| t.replace([',', '\n'], " ")).collect();
            out.push_str(&format!("tags: {}\n", tags.join(", ")));
        }
        for l in &self.extra_header {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str("---\n");
        out.push_str(&self.body);
        out
    }

    /// A note from the contents of a file.
    pub fn parse(id: &str, ext: &str, raw: &[u8], modified: u64, stamp: Stamp) -> Note {
        let text = String::from_utf8_lossy(raw);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let mut n = Note::draft(id.to_string());
        n.ext = ext.to_string();
        n.modified = modified;
        n.stamp = Some(stamp);
        let md = ext == "md";
        let mut rest = text;
        if md {
            if let Some(after) = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) {
                // The header ends at the next line that is exactly `---`.
                let mut pos = 0usize;
                let mut closing = None;
                for line in after.split_inclusive('\n') {
                    if line.trim_end_matches(['\n', '\r']) == "---" {
                        closing = Some((pos, pos + line.len()));
                        break;
                    }
                    pos += line.len();
                }
                if let Some((hdr_end, body_start)) = closing {
                    for line in after[..hdr_end].lines() {
                        let Some((k, v)) = line.split_once(':') else {
                            if !line.trim().is_empty() {
                                n.extra_header.push(line.to_string());
                            }
                            continue;
                        };
                        let v = v.trim();
                        match k.trim() {
                            "title" => n.title = v.to_string(),
                            "pinned" => n.pinned = v.eq_ignore_ascii_case("true"),
                            "folder" => n.folder = v.to_string(),
                            "tags" => n.tags = v.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
                            _ => n.extra_header.push(line.to_string()),
                        }
                    }
                    rest = &after[body_start..];
                }
            }
        }
        // Only a `.md` file gets a header; `.txt` stays what it is. A `.md` of another program
        // without a header is written back with one only when the person changes it.
        n.plain = !md;
        n.body = rest.to_string();
        n.reindex();
        n
    }

    fn matches(&self, words: &[String]) -> bool {
        words.iter().all(|w| self.haystack.contains(w.as_str()))
    }
}

fn one_line(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).map(|c| if c.is_control() { ' ' } else { c }).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

fn first_line(s: &str) -> Option<&str> {
    s.lines().map(str::trim).find(|l| !l.is_empty())
}

/// Ticks the checklist item of the line at byte `offset`: `- [ ]` becomes `- [x]` and back; a plain
/// line becomes an open item. Returns the new text and where the cursor should stand.
pub fn toggle_checkbox(text: &str, offset: usize) -> (String, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    let line = &text[start..end];
    let indent = line.len() - line.trim_start().len();
    let (head, rest) = line.split_at(indent);
    let new_line = if let Some(r) = rest.strip_prefix("- [ ] ") {
        format!("{head}- [x] {r}")
    } else if let Some(r) = rest.strip_prefix("- [x] ").or_else(|| rest.strip_prefix("- [X] ")) {
        format!("{head}- [ ] {r}")
    } else {
        format!("{head}- [ ] {rest}")
    };
    let delta = new_line.len() as isize - line.len() as isize;
    let mut out = String::with_capacity(text.len() + 8);
    out.push_str(&text[..start]);
    out.push_str(&new_line);
    out.push_str(&text[end..]);
    let cursor = if delta > 0 && offset >= start + indent { offset + delta as usize } else { offset };
    let cursor = cursor.min(out.len());
    (out, cursor)
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Where the notes live: `$FAVOR_NOTES_DIR`, else `Documents/Notes` in the person's home.
pub fn notes_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("FAVOR_NOTES_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    favor_config::user_home().join("Documents").join("Notes")
}

/// A new, unused note id: time in milliseconds, process, counter.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    format!("note-{ms:x}-{:x}-{:x}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

fn ensure_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::DirBuilder::new().recursive(true).mode(0o755).create(dir)
}

/// Writes `bytes` to `path` so that a crash leaves either the old file or the new one.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<Stamp> {
    let dir = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no folder"))?;
    ensure_dir(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let result = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        let stamp = Stamp::of(&f.metadata()?);
        fs::rename(&tmp, path)?;
        // The rename itself must survive a power cut.
        fs::File::open(dir).and_then(|d| d.sync_all()).ok();
        Ok(stamp)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved(Stamp),
    /// Somebody else changed the file after it was read: the text was saved as this new note.
    Copy { id: String, stamp: Stamp },
}

/// Saves a note's file. The note's stamp is from when the file was read or last written.
pub fn save_note(dir: &Path, note: &Note) -> io::Result<SaveOutcome> {
    let path = dir.join(note.file_name());
    let bytes = note.render();
    let current = fs::metadata(&path).ok().map(|m| Stamp::of(&m));
    let clash = match (note.stamp, current) {
        (None, None) => false,
        (Some(known), Some(now)) => known != now && fs::read(&path).map(|b| b != bytes.as_bytes()).unwrap_or(true),
        // A new note and a file of that name already exist.
        (None, Some(_)) => true,
        // Ours was removed meanwhile: written again.
        (Some(_), None) => false,
    };
    if !clash {
        return write_atomic(&path, bytes.as_bytes()).map(SaveOutcome::Saved);
    }
    let mut copy = note.clone();
    copy.id = new_id();
    copy.plain = false;
    copy.ext = "md".into();
    if copy.title.trim().is_empty() {
        copy.title = one_line(&note.display_title(), 100);
    }
    let cpath = dir.join(copy.file_name());
    write_atomic(&cpath, copy.render().as_bytes()).map(|stamp| SaveOutcome::Copy { id: copy.id, stamp })
}

/// Reads one note file; `None` for hidden files, other types, folders and unreadable files.
pub fn read_note(path: &Path) -> Option<Note> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with('.') {
        return None;
    }
    let (id, ext) = name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    if id.is_empty() || !matches!(ext.as_str(), "md" | "txt") {
        return None;
    }
    let meta = fs::metadata(path).ok().filter(|m| m.is_file())?;
    let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    let stamp = Stamp::of(&meta);
    if meta.len() > MAX_EDIT_BYTES {
        let mut head = Vec::new();
        fs::File::open(path).ok()?.take(4096).read_to_end(&mut head).ok()?;
        let mut n = Note::parse(id, &ext, &head, modified, stamp);
        n.too_large = true;
        n.body.clear();
        if n.title.trim().is_empty() {
            n.title = id.to_string();
        }
        n.reindex();
        return Some(n);
    }
    let raw = fs::read(path).ok()?;
    Some(Note::parse(id, &ext, &raw, modified, stamp))
}

#[derive(Default)]
pub struct Library {
    pub dir: PathBuf,
    pub notes: Vec<Note>,
}

impl Library {
    /// Reads every note of the folder. Missing folder = no notes. Also brings in the notes of the
    /// old `notes.toml` once, if the folder has no notes yet.
    pub fn scan(dir: &Path, old_toml: Option<&Path>) -> Library {
        let mut lib = Library { dir: dir.to_path_buf(), notes: Vec::new() };
        if let Ok(rd) = fs::read_dir(dir) {
            lib.notes = rd.flatten().filter_map(|e| read_note(&e.path())).collect();
        }
        if lib.notes.is_empty() {
            if let Some(toml) = old_toml {
                lib.import_old_toml(toml);
            }
        }
        lib.purge_deleted(KEEP_DELETED);
        lib.sort();
        lib
    }

    fn import_old_toml(&mut self, toml_path: &Path) {
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct Old {
            title: String,
            body: String,
            folder: String,
            tags: Vec<String>,
            pinned: bool,
            updated_unix: u64,
        }
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct OldStore {
            notes: Vec<Old>,
        }
        if self.dir.join(IMPORTED_MARK).exists() {
            return;
        }
        let Ok(raw) = fs::read_to_string(toml_path) else { return };
        let Ok(old) = toml::from_str::<OldStore>(&raw) else { return };
        let mut all_ok = true;
        for o in old.notes {
            let mut n = Note::draft(new_id());
            n.title = o.title;
            n.body = o.body;
            n.folder = o.folder;
            n.tags = o.tags;
            n.pinned = o.pinned;
            n.reindex();
            match save_note(&self.dir, &n) {
                Ok(SaveOutcome::Saved(stamp)) => {
                    n.stamp = Some(stamp);
                    n.modified = if o.updated_unix > 0 { o.updated_unix } else { now_unix() };
                    self.notes.push(n);
                }
                _ => all_ok = false,
            }
        }
        if all_ok {
            let _ = write_atomic(&self.dir.join(IMPORTED_MARK), b"");
        }
    }

    /// Pinned first, then the most recently changed.
    pub fn sort(&mut self) {
        self.notes.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| b.modified.cmp(&a.modified)).then_with(|| a.id.cmp(&b.id)));
    }

    pub fn get(&self, id: &str) -> Option<&Note> {
        self.notes.iter().find(|n| n.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Note> {
        self.notes.iter_mut().find(|n| n.id == id)
    }

    /// A new empty note, only in memory until it has text.
    pub fn new_draft(&mut self) -> String {
        let id = new_id();
        self.notes.push(Note::draft(id.clone()));
        self.sort();
        id
    }

    /// The notes that contain every word of `query` (any case, any language), in list order.
    pub fn search(&self, query: &str) -> Vec<&Note> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.notes.iter().filter(|n| words.is_empty() || n.matches(&words)).collect()
    }

    /// Drops an empty draft that was never written (what is left of a note nobody typed in).
    pub fn discard_if_empty(&mut self, id: &str) -> bool {
        let Some(i) = self.notes.iter().position(|n| n.id == id) else { return false };
        if self.notes[i].is_empty() && self.notes[i].stamp.is_none() {
            self.notes.remove(i);
            return true;
        }
        false
    }

    /// Moves the note's file to `.deleted` (where undo finds it) and forgets the note.
    pub fn delete(&mut self, id: &str) -> io::Result<Option<Note>> {
        let Some(i) = self.notes.iter().position(|n| n.id == id) else { return Ok(None) };
        let note = self.notes[i].clone();
        if note.stamp.is_some() {
            let from = self.dir.join(note.file_name());
            let to_dir = self.dir.join(DELETED_DIR);
            ensure_dir(&to_dir)?;
            if from.exists() {
                fs::rename(&from, to_dir.join(note.file_name()))?;
                fs::File::open(&self.dir).and_then(|d| d.sync_all()).ok();
            }
        }
        self.notes.remove(i);
        Ok(Some(note))
    }

    /// Brings a deleted note back, as it was when it was deleted.
    pub fn undelete(&mut self, mut note: Note) -> io::Result<()> {
        if note.stamp.is_some() {
            let from = self.dir.join(DELETED_DIR).join(note.file_name());
            let mut to = self.dir.join(note.file_name());
            if to.exists() {
                // Something took the name since: keep both.
                note.id = new_id();
                to = self.dir.join(note.file_name());
            }
            if from.exists() {
                fs::rename(&from, &to)?;
                if let Ok(m) = fs::metadata(&to) {
                    note.stamp = Some(Stamp::of(&m));
                }
            } else {
                // The kept copy is gone: write the note again from memory.
                note.stamp = None;
                match save_note(&self.dir, &note)? {
                    SaveOutcome::Saved(s) => note.stamp = Some(s),
                    SaveOutcome::Copy { id, stamp } => {
                        note.id = id;
                        note.stamp = Some(stamp);
                    }
                }
            }
        }
        self.notes.push(note);
        self.sort();
        Ok(())
    }

    /// Removes what was deleted more than `keep` ago.
    pub fn purge_deleted(&self, keep: Duration) {
        let Ok(rd) = fs::read_dir(self.dir.join(DELETED_DIR)) else { return };
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= keep);
            if old {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

/// Single instance: the first process listens, later ones hand their wish over and leave.
pub mod instance {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};

    pub fn socket_path() -> PathBuf {
        match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
            Some(d) => PathBuf::from(d).join("favor-notes.sock"),
            // SAFETY: getuid cannot fail.
            None => PathBuf::from(format!("/tmp/favor-notes-{}.sock", unsafe { libc::getuid() })),
        }
    }

    pub enum Claim {
        /// This process is the program: listen here.
        Primary(UnixListener),
        /// A running program took the request.
        Handed,
    }

    /// `wish` is `quick` or `show`.
    pub fn claim(path: &Path, wish: &str) -> std::io::Result<Claim> {
        for _ in 0..3 {
            if let Ok(mut s) = UnixStream::connect(path) {
                s.set_write_timeout(Some(std::time::Duration::from_secs(2))).ok();
                if s.write_all(format!("{wish}\n").as_bytes()).is_ok() {
                    return Ok(Claim::Handed);
                }
            }
            // Nobody answers: a leftover of a program that died.
            let _ = std::fs::remove_file(path);
            match favor_config::sock::bind_private(path) {
                Ok(l) => return Ok(Claim::Primary(l)),
                // Another process bound it at the same moment: ask it.
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::other("could not reach the running Notes"))
    }

    /// Reads the wishes of later starts: calls `on_wish` with each (`quick`, `show`).
    pub fn serve(listener: UnixListener, on_wish: impl Fn(String) + Send + 'static) {
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                conn.set_read_timeout(Some(std::time::Duration::from_secs(2))).ok();
                let mut line = String::new();
                if BufReader::new(conn.take(64)).read_line(&mut line).is_ok() {
                    on_wish(line.trim().to_string());
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use instance::Claim;
    use std::os::unix::fs::PermissionsExt;

    fn lib(dir: &Path) -> Library {
        Library::scan(dir, None)
    }

    fn write_note(l: &mut Library, title: &str, body: &str) -> String {
        let id = l.new_draft();
        let n = l.get_mut(&id).unwrap();
        n.title = title.into();
        n.body = body.into();
        n.reindex();
        let n = n.clone();
        let SaveOutcome::Saved(s) = save_note(&l.dir, &n).unwrap() else { panic!("clash") };
        l.get_mut(&id).unwrap().stamp = Some(s);
        id
    }

    #[test]
    fn text_and_header_survive_a_round_trip_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = lib(dir.path());
        let body = "---\nnot a header\n\n  - [x] done\r\n- [ ] open\tтаб\n\nlast line without newline";
        let id = write_note(&mut l, "Заголовок: with colon", body);
        l.get_mut(&id).unwrap().pinned = true;
        let n = l.get(&id).unwrap().clone();
        save_note(dir.path(), &n).unwrap();
        let back = read_note(&dir.path().join(format!("{id}.md"))).unwrap();
        assert_eq!(back.body, body);
        assert_eq!(back.title, "Заголовок: with colon");
        assert!(back.pinned);
        assert_eq!(back.checklist_progress(), (1, 2));
        let mode = fs::metadata(dir.path().join(format!("{id}.md"))).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(fs::read_dir(dir.path()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains(".tmp")));
    }

    #[test]
    fn foreign_files_are_read_and_not_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("План.md"), "# План недели\n\n- [ ] один\n- [x] два\n").unwrap();
        fs::write(dir.path().join("list.txt"), b"milk\neggs\n").unwrap();
        fs::write(dir.path().join("pic.png"), b"x").unwrap();
        fs::write(dir.path().join(".hidden.md"), b"x").unwrap();
        let l = lib(dir.path());
        assert_eq!(l.notes.len(), 2);
        let plan = l.get("План").unwrap();
        assert_eq!(plan.display_title(), "План недели");
        assert_eq!(plan.checklist_progress(), (1, 2));
        let txt = l.get("list").unwrap();
        assert!(txt.plain);
        assert_eq!(txt.render(), "milk\neggs\n");
        assert_eq!(fs::read_to_string(dir.path().join("План.md")).unwrap(), "# План недели\n\n- [ ] один\n- [x] два\n");
    }

    #[test]
    fn a_file_changed_by_someone_else_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = lib(dir.path());
        let id = write_note(&mut l, "Shared", "mine");
        std::thread::sleep(Duration::from_millis(5));
        fs::write(dir.path().join(format!("{id}.md")), "---\ntitle: Shared\n---\ntheirs").unwrap();
        let n = l.get_mut(&id).unwrap();
        n.body = "mine, edited".into();
        let n = n.clone();
        match save_note(dir.path(), &n).unwrap() {
            SaveOutcome::Copy { id: copy, .. } => {
                assert_ne!(copy, id);
                assert!(fs::read_to_string(dir.path().join(format!("{copy}.md"))).unwrap().contains("mine, edited"));
            }
            other => panic!("expected a copy, got {other:?}"),
        }
        assert!(fs::read_to_string(dir.path().join(format!("{id}.md"))).unwrap().contains("theirs"));
    }

    #[test]
    fn a_crash_before_the_rename_leaves_the_old_note() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = lib(dir.path());
        let id = write_note(&mut l, "T", "old text");
        fs::write(dir.path().join(format!(".{id}.md.tmp-1")), "---\ntitle: T\n---\nnew te").unwrap();
        let l2 = lib(dir.path());
        assert_eq!(l2.get(&id).unwrap().body, "old text");
        assert_eq!(l2.notes.len(), 1);
    }

    #[test]
    fn delete_undo_and_empty_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = lib(dir.path());
        let id = write_note(&mut l, "Gone", "text");
        let note = l.delete(&id).unwrap().unwrap();
        assert!(l.get(&id).is_none());
        assert!(!dir.path().join(format!("{id}.md")).exists());
        assert!(dir.path().join(".deleted").join(format!("{id}.md")).exists());
        assert!(lib(dir.path()).notes.is_empty(), "deleted notes are not listed");
        l.undelete(note).unwrap();
        assert!(dir.path().join(format!("{id}.md")).exists());
        assert_eq!(lib(dir.path()).get(&id).unwrap().body, "text");

        let draft = l.new_draft();
        assert!(l.discard_if_empty(&draft));
        let kept = l.new_draft();
        l.get_mut(&kept).unwrap().body = "x".into();
        assert!(!l.discard_if_empty(&kept));
    }

    #[test]
    fn purge_removes_only_old_deleted_notes() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = lib(dir.path());
        let id = write_note(&mut l, "A", "a");
        l.delete(&id).unwrap();
        l.purge_deleted(KEEP_DELETED);
        assert!(dir.path().join(".deleted").join(format!("{id}.md")).exists());
        std::thread::sleep(Duration::from_millis(2));
        l.purge_deleted(Duration::ZERO);
        assert!(!dir.path().join(".deleted").join(format!("{id}.md")).exists());
    }

    #[test]
    fn search_is_unicode_aware_and_matches_all_words() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = lib(dir.path());
        write_note(&mut l, "Список ПОКУПОК", "Молоко и хлеб");
        write_note(&mut l, "Work", "Release ISO build");
        assert_eq!(l.search("покупок").len(), 1);
        assert_eq!(l.search("МОЛОКО хлеб").len(), 1);
        assert_eq!(l.search("iso release").len(), 1);
        assert_eq!(l.search("iso молоко").len(), 0);
        assert_eq!(l.search("  ").len(), 2);
    }

    #[test]
    fn many_long_notes_stay_fast() {
        let big = "слово ".repeat(80_000);
        let mut l = Library { dir: PathBuf::new(), notes: Vec::new() };
        for i in 0..3000 {
            let mut n = Note::draft(format!("n{i}"));
            n.body = if i == 2999 { format!("{big}needle") } else { format!("note x{i}x lorem ipsum") };
            n.reindex();
            l.notes.push(n);
        }
        let t = std::time::Instant::now();
        assert_eq!(l.search("needle").len(), 0, "text past the search limit is not searched");
        assert_eq!(l.search("x77x lorem").len(), 1);
        assert!(t.elapsed() < Duration::from_millis(400), "{:?}", t.elapsed());
    }

    #[test]
    fn large_files_are_listed_but_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = fs::File::create(dir.path().join("log.txt")).unwrap();
        f.write_all(&vec![b'a'; (MAX_EDIT_BYTES + 10) as usize]).unwrap();
        let l = lib(dir.path());
        let n = l.get("log").unwrap();
        assert!(n.too_large && n.body.is_empty());
    }

    #[test]
    fn old_notes_toml_is_imported_once() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("notes.toml");
        fs::write(
            &old,
            "next_id = 3\n[[notes]]\nid = \"note-1\"\ntitle = \"Old one\"\nbody = \"- [x] a\"\nfolder = \"Work\"\ntags = [\"t\"]\npinned = true\nupdated_unix = 1700000000\n",
        )
        .unwrap();
        let nd = dir.path().join("Notes");
        let mut l = Library::scan(&nd, Some(&old));
        assert_eq!(l.notes.len(), 1);
        assert!(l.notes[0].pinned && l.notes[0].tags == ["t"] && l.notes[0].folder == "Work");
        // deleted by the person: it must not come back from the old file
        let id = l.notes[0].id.clone();
        l.delete(&id).unwrap();
        assert!(Library::scan(&nd, Some(&old)).notes.is_empty());
        assert!(old.exists(), "the old file is not touched");
    }

    #[test]
    fn second_start_hands_over_to_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("n.sock");
        let Claim::Primary(listener) = instance::claim(&sock, "show").unwrap() else { panic!("first must be primary") };
        let (tx, rx) = std::sync::mpsc::channel();
        instance::serve(listener, move |w| {
            let _ = tx.send(w);
        });
        assert!(matches!(instance::claim(&sock, "quick").unwrap(), Claim::Handed));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "quick");
        let dead = dir.path().join("d.sock");
        drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
        assert!(matches!(instance::claim(&dead, "show").unwrap(), Claim::Primary(_)));
    }

    #[test]
    fn ticking_a_checklist_line() {
        assert_eq!(toggle_checkbox("a\n- [ ] buy\nb", 5).0, "a\n- [x] buy\nb");
        assert_eq!(toggle_checkbox("a\n- [x] buy\nb", 5).0, "a\n- [ ] buy\nb");
        assert_eq!(toggle_checkbox("  - [X] x", 0).0, "  - [ ] x");
        let (t, c) = toggle_checkbox("milk", 4);
        assert_eq!((t.as_str(), c), ("- [ ] milk", 10));
        assert_eq!(toggle_checkbox("", 0).0, "- [ ] ");
        // A cursor in the middle of a letter of another script never splits it.
        assert_eq!(toggle_checkbox("яблоко", 3).0, "- [ ] яблоко");
    }
}
