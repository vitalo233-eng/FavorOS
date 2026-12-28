//! When a program was last opened from the desktop: what Settings → Storage needs to know which
//! programs have not been used for long. Only the time is kept, one per program, on this computer.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Under this key: since when it is kept. Nothing can be said about the time before.
pub const SINCE: &str = "since";

const DAY: u64 = 86_400;

pub fn path(root: &Path) -> PathBuf {
    root.join("system/opened.tsv")
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn read(root: &Path) -> BTreeMap<String, u64> {
    let text = fs::read_to_string(path(root)).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once('\t').and_then(|(t, k)| Some((k.to_string(), t.parse().ok()?)))).collect()
}

/// `id`: the menu entry. Written at most once a day for each program.
pub fn note(root: &Path, id: &str) -> io::Result<()> {
    note_at(root, id, now())
}

fn note_at(root: &Path, id: &str, now: u64) -> io::Result<()> {
    if id.is_empty() || id.len() > 300 || id.contains(['\t', '\n']) || id == SINCE {
        return Ok(());
    }
    let mut all = read(root);
    if all.get(id).is_some_and(|t| now.saturating_sub(*t) < DAY && *t <= now) {
        return Ok(());
    }
    all.entry(SINCE.into()).or_insert(now);
    all.insert(id.into(), now);
    let to = path(root);
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    let text: String = all.iter().map(|(k, t)| format!("{t}\t{k}\n")).collect();
    let new = to.with_extension("new");
    fs::write(&new, text)?;
    fs::rename(new, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_time_for_each_program() {
        let t = tempfile::tempdir().unwrap();
        note_at(t.path(), "org.gimp.GIMP", 1000 * DAY).unwrap();
        note_at(t.path(), "org.gimp.GIMP", 1000 * DAY + 5).unwrap();
        note_at(t.path(), "steam", 1002 * DAY).unwrap();
        note_at(t.path(), "bad\nid", 1002 * DAY).unwrap();
        let all = read(t.path());
        assert_eq!(all.len(), 3);
        assert_eq!((all["org.gimp.GIMP"], all["steam"], all[SINCE]), (1000 * DAY, 1002 * DAY, 1000 * DAY));
        note_at(t.path(), "org.gimp.GIMP", 1003 * DAY).unwrap();
        assert_eq!(read(t.path())["org.gimp.GIMP"], 1003 * DAY);
    }
}
