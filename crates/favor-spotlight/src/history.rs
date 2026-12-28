//! How often the programs were started from the bar: the used ones come first.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const KEEP: usize = 200;
const WEEK: u64 = 7 * 24 * 3600;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Use {
    pub count: u32,
    /// Seconds since 1970.
    pub last: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub apps: BTreeMap<String, Use>,
}

/// Beside the person's settings, so each person has their own.
pub fn path(root: &Path) -> PathBuf {
    let settings = favor_config::settings_path(root);
    let who = settings.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "favor".into());
    settings.with_file_name(format!("{who}-quickbar.toml"))
}

impl History {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn used(&mut self, id: &str, now: u64) {
        let newest = self.apps.values().map(|u| u.last).max().unwrap_or(0);
        // Old habits fade: after a pause of a week every count is halved.
        if newest > 0 && now > newest + WEEK {
            self.apps.values_mut().for_each(|u| u.count /= 2);
            self.apps.retain(|_, u| u.count > 0);
        }
        let u = self.apps.entry(id.to_string()).or_default();
        u.count = u.count.saturating_add(1).min(1000);
        u.last = now;
        while self.apps.len() > KEEP {
            let Some(oldest) = self.apps.iter().min_by_key(|(_, u)| u.last).map(|(k, _)| k.clone()) else { break };
            self.apps.remove(&oldest);
        }
    }

    pub fn weight(&self, id: &str) -> i32 {
        self.apps.get(id).map(|u| 20 + (u.count.min(40) as i32) * 4).unwrap_or(0)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let body = toml::to_string(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(body.as_bytes())?;
        drop(f);
        std::fs::rename(&tmp, path).inspect_err(|_| drop(std::fs::remove_file(&tmp)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn counts_fade_and_survive_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("favor-quickbar.toml");
        let mut h = History::load(&p);
        for i in 0..4 {
            h.used("a", 1000 + i);
        }
        h.used("b", 1100);
        assert!(h.weight("a") > h.weight("b") && h.weight("c") == 0);
        h.save(&p).unwrap();
        assert_eq!(History::load(&p), h);
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        h.used("c", 1100 + WEEK + 1);
        assert_eq!(h.apps.get("a").unwrap().count, 2);
        assert!(!h.apps.contains_key("b"));
        std::fs::write(&p, "not toml [").unwrap();
        assert_eq!(History::load(&p), History::default());
    }
}
