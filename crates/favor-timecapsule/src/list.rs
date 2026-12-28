//! The list of one copy: a line about it, then a line for each file.

use crate::Error;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Hand,
    Auto,
    /// The present state, kept before older files were put over it.
    Before,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Head {
    pub version: u32,
    #[serde(skip)]
    pub id: String,
    pub created: u64,
    pub kind: Kind,
    pub device: String,
    #[serde(with = "crate::names::many")]
    pub folders: Vec<PathBuf>,
    pub files: u64,
    pub bytes: u64,
    /// What this copy added to the disk.
    pub added: u64,
    /// Files that could not be read, and files that changed while they were read.
    pub missed: Vec<String>,
    pub missed_count: u64,
    pub unsteady: u64,
    pub hash: String,
    #[serde(skip)]
    pub damaged: bool,
}

impl Head {
    pub(crate) fn broken(id: &str) -> Self {
        Self { id: id.into(), created: id.split('-').next().and_then(|s| s.parse().ok()).unwrap_or(0), damaged: true, ..Default::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Type {
    #[serde(rename = "f")]
    File,
    #[serde(rename = "d")]
    Dir,
    #[serde(rename = "l")]
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Which of the folders of the copy.
    #[serde(rename = "r")]
    pub root: usize,
    /// The path in it, as [`crate::names`] writes it.
    #[serde(rename = "p")]
    pub path: String,
    #[serde(rename = "t")]
    pub what: Type,
    #[serde(rename = "s", default)]
    pub size: u64,
    /// Changed, in nanoseconds, by the program and by the kernel's own clock.
    #[serde(rename = "m", default)]
    pub modified: i64,
    #[serde(rename = "c", default)]
    pub touched: i64,
    #[serde(rename = "o", default)]
    pub mode: u32,
    #[serde(rename = "h", default, skip_serializing_if = "String::is_empty")]
    pub hash: String,
    #[serde(rename = "l", default, skip_serializing_if = "String::is_empty")]
    pub link: String,
}

#[derive(Debug, Clone, Default)]
pub struct List {
    pub head: Head,
    pub entries: Vec<Entry>,
}

/// A line longer than this was not written here.
const MAX_LINE: u64 = 1 << 20;
const MAX_BODY: u64 = 2 << 30;

pub(crate) fn write(head: &mut Head, entries: &[Entry]) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let bad = |e: serde_json::Error| Error::Io(std::io::Error::other(e));
    let mut body = Vec::new();
    for e in entries {
        serde_json::to_writer(&mut body, e).map_err(bad)?;
        body.push(b'\n');
    }
    head.version = 1;
    head.hash = blake3::hash(&body).to_hex().to_string();
    let mut first = serde_json::to_vec(head).map_err(bad)?;
    first.push(b'\n');
    Ok((first, body))
}

fn first_line(r: &mut impl BufRead) -> Result<Head, Error> {
    let mut line = Vec::new();
    r.take(MAX_LINE).read_until(b'\n', &mut line)?;
    let h: Head = serde_json::from_slice(&line).map_err(|_| Error::Damaged)?;
    match h.version {
        1 => Ok(h),
        0 => Err(Error::Damaged),
        _ => Err(Error::Newer),
    }
}

pub(crate) fn read_head(p: &Path) -> Result<Head, Error> {
    first_line(&mut BufReader::new(std::fs::File::open(p)?))
}

pub(crate) fn read(p: &Path) -> Result<List, Error> {
    let mut r = BufReader::new(std::fs::File::open(p)?);
    let head = first_line(&mut r)?;
    let mut body = Vec::new();
    r.take(MAX_BODY).read_to_end(&mut body)?;
    if blake3::hash(&body).to_hex().as_str() != head.hash {
        return Err(Error::Damaged);
    }
    let entries: Vec<Entry> = body.split(|b| *b == b'\n').filter(|l| !l.is_empty()).map(serde_json::from_slice).collect::<Result<_, _>>().map_err(|_| Error::Damaged)?;
    // The hash only tells of accidents. Whoever made the list, no path leads out of its folder.
    let good = |e: &Entry| e.root < head.folders.len() && crate::names::inside(&e.path).is_some() && (e.what != Type::File || (e.hash.len() == 64 && e.hash.bytes().all(|b| b.is_ascii_hexdigit())));
    if !entries.iter().all(good) {
        return Err(Error::Damaged);
    }
    Ok(List { head, entries })
}

/// One line of a folder in the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub root: usize,
    pub path: String,
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified: i64,
}

impl List {
    fn item(&self, e: &Entry) -> Item {
        let name = if e.path.is_empty() {
            self.head.folders[e.root].file_name().map_or_else(|| self.head.folders[e.root].to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
        } else {
            crate::names::decode(e.path.rsplit('/').next().unwrap_or("")).unwrap_or_default().to_string_lossy().into_owned()
        };
        Item { root: e.root, path: e.path.clone(), name, dir: e.what == Type::Dir, size: e.size, modified: e.modified }
    }

    /// What lies directly in a folder; `None`: the folders of the copy themselves.
    pub fn children(&self, of: Option<(usize, &str)>) -> Vec<Item> {
        let mut v: Vec<Item> = self
            .entries
            .iter()
            .filter(|e| match of {
                None => e.path.is_empty(),
                Some((root, dir)) => e.root == root && !e.path.is_empty() && e.path.rsplit_once('/').map_or("", |(d, _)| d) == dir,
            })
            .map(|e| self.item(e))
            .collect();
        // A copy from before a change has single files without their folders.
        if v.is_empty() && of.is_none() {
            v = self.entries.iter().map(|e| self.item(e)).collect();
        }
        v.sort_by_cached_key(|i| (!i.dir, i.name.to_lowercase()));
        v
    }

    pub fn search(&self, what: &str, most: usize) -> Vec<Item> {
        let w = what.to_lowercase();
        self.entries.iter().filter(|e| !e.path.is_empty()).map(|e| self.item(e)).filter(|i| i.name.to_lowercase().contains(&w)).take(most).collect()
    }
}
