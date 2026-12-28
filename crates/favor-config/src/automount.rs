//! Drives mounted when the computer starts (Settings → Disks). Every file system is mounted
//! unless the person switched it off; only the exceptions are stored, by file system UUID.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automount {
    /// UUIDs of file systems that stay unmounted at startup.
    pub off: BTreeSet<String>,
}

pub fn path(root: &Path) -> PathBuf {
    root.join("system").join("automount.toml")
}

impl Automount {
    pub fn load(root: &Path) -> Self {
        fs::read_to_string(path(root)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let p = path(root);
        if let Some(dir) = p.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(p, toml::to_string_pretty(self).map_err(std::io::Error::other)?)
    }

    pub fn enabled(&self, uuid: &str) -> bool {
        !self.off.contains(uuid)
    }

    pub fn set(&mut self, uuid: &str, on: bool) {
        if on {
            self.off.remove(uuid);
        } else if !uuid.is_empty() {
            self.off.insert(uuid.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_by_default_and_remembers_exceptions() {
        let t = tempfile::tempdir().unwrap();
        let mut a = Automount::load(t.path());
        assert!(a.enabled("1234-ABCD"));
        a.set("1234-ABCD", false);
        a.set("", false);
        a.save(t.path()).unwrap();
        let mut b = Automount::load(t.path());
        assert!(!b.enabled("1234-ABCD"));
        assert!(b.enabled("other"));
        assert_eq!(b.off.len(), 1);
        b.set("1234-ABCD", true);
        assert!(b.enabled("1234-ABCD") && b.off.is_empty());
    }
}
