//! The shelf: files from any folders, put aside for a while. It keeps where they are, never the
//! files themselves: taking one off the shelf leaves it where it was.

pub mod clip;
pub mod jobs;
pub mod pack;
pub mod place;

use favor_config::tr;
use favor_fileops::fsops::{self, Kind};
use favor_fileops::xbel::{file_uri_to_path, path_to_file_uri};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// More than anybody looks through; every one of them is looked at on every change.
pub const MOST: usize = 500;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    files: Vec<String>,
}

/// The shelf of the first versions, one for all people of the computer.
#[derive(Deserialize)]
struct OldFile {
    #[serde(default)]
    items: Vec<OldItem>,
}

#[derive(Deserialize)]
struct OldItem {
    path: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shelf {
    paths: Vec<PathBuf>,
}

/// Each person has their own, beside their settings; a program without rights keeps it at home.
pub fn store_path(root: &Path) -> PathBuf {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        return data.unwrap_or_else(|| favor_config::user_home().join(".local/share")).join("favor/shelf.json");
    }
    beside_settings(root)
}

fn beside_settings(root: &Path) -> PathBuf {
    let settings = favor_config::settings_path(root);
    let who = settings.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "favor".into());
    settings.with_file_name(format!("{who}-shelf.json"))
}

impl Shelf {
    /// The shelf and, when its file could not be read, what was done about it.
    pub fn load(path: &Path, root: &Path) -> (Self, Option<String>) {
        let raw = match std::fs::read(path) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let old = std::fs::read_to_string(root.join("shelf.toml")).ok().and_then(|s| toml::from_str::<OldFile>(&s).ok());
                let mut s = Self::default();
                s.add(old.into_iter().flat_map(|o| o.items).map(|i| i.path));
                return (s, None);
            }
            Err(e) => return (Self::default(), Some(tr!("Полка не читается: {}", "The shelf cannot be read: {}", "Полиця не читається: {}", e))),
        };
        match serde_json::from_slice::<File>(&raw) {
            Ok(f) => {
                let mut s = Self::default();
                s.add(f.files.iter().filter_map(|u| file_uri_to_path(u)));
                (s, None)
            }
            Err(_) => {
                // Kept: somebody may still want to look into it.
                let aside = fsops::unique_name(path.parent().unwrap_or(Path::new("/")), "shelf-damaged.json");
                let _ = std::fs::rename(path, &aside);
                (Self::default(), Some(tr!("Список полки был повреждён. Он отложен в {}, сами файлы целы.", "The list of the shelf was damaged. It is kept as {}, the files themselves are whole.", "Список полиці був пошкоджений. Його відкладено в {}, самі файли цілі.", aside.display())))
            }
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().unwrap_or(Path::new("/"));
        std::fs::create_dir_all(dir)?;
        let file = File { files: self.paths.iter().map(|p| path_to_file_uri(p)).collect() };
        let body = serde_json::to_vec_pretty(&file).map_err(std::io::Error::other)?;
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let done = f.write_all(&body).and_then(|()| f.sync_all()).and_then(|()| std::fs::rename(&tmp, path));
        if done.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        done
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// New ones come to the end. Returns how many were not there yet.
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let before = self.paths.len();
        for p in paths {
            if p.is_absolute() && p.file_name().is_some() && self.paths.len() < MOST && !self.paths.contains(&p) {
                self.paths.push(p);
            }
        }
        self.paths.len() - before
    }

    pub fn take_off(&mut self, path: &Path) {
        self.paths.retain(|p| p != path);
    }

    pub fn clear(&mut self) {
        self.paths.clear();
    }
}

/// What is known about a file on the shelf right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub path: PathBuf,
    /// `None`: it is not there any more (moved, deleted, or its drive is not plugged in).
    pub kind: Option<Kind>,
    /// Of a file; folders are not counted, that may take minutes.
    pub size: u64,
}

pub fn look(paths: &[PathBuf]) -> Vec<Seen> {
    paths
        .iter()
        .map(|p| {
            let m = std::fs::metadata(p).ok();
            Seen {
                path: p.clone(),
                kind: m.as_ref().map(|m| fsops::kind_of(p, m.is_dir())),
                size: m.filter(|m| m.is_file()).map_or(0, |m| m.len()),
            }
        })
        .collect()
}

/// `1,4 ГБ`.
pub fn size(bytes: u64) -> String {
    favor_config::i18n::size(bytes)
}

/// "3 files", without the plural forms of 47 languages.
pub fn count(n: usize) -> String {
    tr!("Файлов: {}", "Files: {}", "Файлів: {}", n)
}

/// A name as it can be shown: line breaks and letters that turn the text around are visible.
pub fn shown_name(p: &Path) -> String {
    let name = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy();
    name.chars().map(|c| if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') { '\u{fffd}' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn keeps_any_names_private_and_whole() {
        let d = tempfile::tempdir().unwrap();
        let odd = d.path().join(std::ffi::OsString::from_vec(b"a \"b\"\n\xff.txt".to_vec()));
        std::fs::write(&odd, "12345").unwrap();
        let file = d.path().join("x/me-shelf.json");
        let mut s = Shelf::default();
        assert_eq!(s.add([odd.clone(), odd.clone(), "/".into(), "relative".into(), d.path().join("gone")]), 2);
        s.save(&file).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        let (back, note) = Shelf::load(&file, d.path());
        assert!(back == s && note.is_none());
        let seen = look(back.paths());
        assert_eq!((seen[0].size, seen[0].kind.is_some(), seen[1].kind), (5, true, None));
        s.take_off(&odd);
        s.clear();
        s.save(&file).unwrap();
        assert!(odd.exists(), "the shelf never deletes files");
        assert_eq!(shown_name(&odd), "a \"b\"\u{fffd}\u{fffd}.txt");
    }

    #[test]
    fn a_damaged_list_is_kept_aside_and_an_old_one_is_read() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("me-shelf.json");
        std::fs::write(d.path().join("shelf.toml"), "stack_name = \"Quick Shelf\"\n[[items]]\npath = \"/a/b\"\nname = \"b\"\nis_dir = false\nsize_bytes = 1\nadded_unix = 2\n").unwrap();
        assert_eq!(Shelf::load(&file, d.path()).0.paths(), [PathBuf::from("/a/b")]);
        std::fs::write(&file, "{ broken").unwrap();
        let (s, note) = Shelf::load(&file, d.path());
        assert!(s.paths().is_empty() && note.is_some() && !file.exists());
        assert_eq!(std::fs::read_to_string(d.path().join("shelf-damaged.json")).unwrap(), "{ broken");
    }

    #[test]
    fn not_without_end() {
        let mut s = Shelf::default();
        assert_eq!(s.add((0..2000).map(|n| PathBuf::from(format!("/{n}")))), MOST);
    }
}
