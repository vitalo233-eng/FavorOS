//! "Always" and "do not show again" for Windows programs: kept for the contents of a file, so
//! another file at the same place is asked about again.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::trust::{self, FileId, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum What {
    /// May change programs and settings of Windows without a question.
    Admin,
    /// The person knows that a part of this program does not work.
    Limits,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    what: What,
    sha256: String,
    id: FileId,
    /// Of the program, for `forget`.
    path: PathBuf,
}

type All = BTreeMap<String, Entry>;

fn file(store: &Store) -> PathBuf {
    store.own.join("trust").join("windows.json")
}

fn load(store: &Store) -> All {
    trust::read(&file(store)).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn change(store: &Store, f: impl FnOnce(&mut All) + Send) -> io::Result<()> {
    let path = file(store);
    trust::as_owner(&store.own, move || {
        let dir = path.parent().unwrap_or(Path::new("/"));
        fs::create_dir_all(dir)?;
        let _one = trust::Lock::take(&dir.join("windows.lock"))?;
        let mut all = load(store);
        f(&mut all);
        let text = serde_json::to_vec(&all).map_err(io::Error::other)?;
        trust::replace(&path, &text, 0o600)
    })?
}

fn name(what: What, sha256: &str) -> String {
    format!("{what:?}-{sha256}")
}

/// Known without reading the file: nothing touched it since.
pub fn is_known(store: &Store, what: What, id: &FileId) -> bool {
    load(store).values().any(|e| e.what == what && e.id == *id)
}

/// Known by its contents.
pub fn has(store: &Store, what: What, sha256: &str) -> bool {
    load(store).contains_key(&name(what, sha256))
}

pub fn keep(store: &Store, what: What, path: &Path, sha256: &str, id: FileId) -> io::Result<()> {
    let e = Entry { what, sha256: sha256.into(), id, path: path.into() };
    change(store, move |all| {
        all.insert(name(what, sha256), e);
    })
}

/// Asked about again, as if nothing had been answered.
pub fn forget(store: &Store, path: &Path) -> io::Result<()> {
    let id = FileId::at(path).ok();
    if !load(store).values().any(|e| e.path == path || Some(e.id) == id) {
        return Ok(());
    }
    change(store, move |all| all.retain(|_, e| e.path != path && Some(e.id) != id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_for_the_contents() {
        let d = tempfile::tempdir().unwrap();
        let (s, p) = (Store::at(d.path()), d.path().join("a.exe"));
        fs::write(&p, "one").unwrap();
        let id = FileId::at(&p).unwrap();
        keep(&s, What::Admin, &p, "aa", id).unwrap();
        assert!(is_known(&s, What::Admin, &id) && has(&s, What::Admin, "aa"));
        assert!(!is_known(&s, What::Limits, &id) && !has(&s, What::Limits, "aa") && !has(&s, What::Admin, "bb"));
        fs::write(d.path().join("new"), "two").unwrap();
        fs::rename(d.path().join("new"), &p).unwrap();
        assert!(!is_known(&s, What::Admin, &FileId::at(&p).unwrap()));
        forget(&s, &p).unwrap();
        assert!(!has(&s, What::Admin, "aa"));
        fs::write(file(&s), "{broken").unwrap();
        assert!(!has(&s, What::Admin, "aa"));
    }
}
