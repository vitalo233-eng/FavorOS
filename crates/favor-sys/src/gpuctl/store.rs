//! Profiles of the cards, kept by the service for the whole computer
//! (`system/gpu-tuning.json`), and the mark that tells an unlucky start from a good one.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Tuning;

pub const MOST_PROFILES: usize = 12;
pub const LONGEST_NAME: usize = 40;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CardConfig {
    /// The profile in use; empty: factory settings.
    pub active: String,
    pub profiles: BTreeMap<String, Tuning>,
    pub at_start: bool,
}

impl Default for CardConfig {
    fn default() -> Self {
        CardConfig { active: String::new(), profiles: BTreeMap::new(), at_start: true }
    }
}

impl CardConfig {
    pub fn tuning(&self) -> Tuning {
        self.profiles.get(&self.active).cloned().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub cards: BTreeMap<String, CardConfig>,
    /// The computer stopped soon after the last start with the tuning: it is not set again
    /// until the person says so.
    pub held: bool,
}

pub fn path(root: &Path) -> PathBuf {
    root.join("system/gpu-tuning.json")
}

fn mark_path(root: &Path) -> PathBuf {
    root.join("system/gpu-tuning.trying")
}

fn save_synced(p: &Path, text: &str) -> std::io::Result<()> {
    let dir = p.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(dir)?;
    let tmp = p.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, p)?;
    fs::File::open(dir)?.sync_all()
}

impl Config {
    pub fn load(root: &Path) -> Self {
        fs::read_to_string(path(root)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        save_synced(&path(root), &serde_json::to_string_pretty(self)?)
    }
}

/// Is there a mark of a start that did not end well?
pub fn is_marked(root: &Path) -> bool {
    mark_path(root).exists()
}

/// The mark is on the disk before the card is touched.
pub fn mark(root: &Path) -> std::io::Result<()> {
    save_synced(&mark_path(root), "")
}

pub fn unmark(root: &Path) {
    if fs::remove_file(mark_path(root)).is_ok() {
        let _ = fs::File::open(root.join("system")).and_then(|d| d.sync_all());
    }
}
