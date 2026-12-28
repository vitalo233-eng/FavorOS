//! Adds bookmarks to Favor Browser: to the file it keeps them in, while it is closed.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::bookmarks::{count, Mark};

#[derive(Debug)]
pub enum Problem {
    /// The browser writes its own copy when it closes.
    Open,
    Failed(String),
}

impl From<io::Error> for Problem {
    fn from(e: io::Error) -> Self {
        Problem::Failed(e.to_string())
    }
}

fn data(home: &Path) -> PathBuf {
    home.join(".config/favor-browser")
}

/// The browser keeps a link "computer-process" while it runs.
pub fn is_open(home: &Path) -> bool {
    let Ok(to) = fs::read_link(data(home).join("SingletonLock")) else { return false };
    let pid = to.to_str().and_then(|t| t.rsplit_once('-')).and_then(|(_, p)| p.parse::<u32>().ok());
    pid.is_some_and(|p| fs::read_to_string(format!("/proc/{p}/comm")).is_ok_and(|c| c.starts_with("favor-browser")))
}

/// The profile used last, else the one a first start makes.
fn profile(home: &Path) -> PathBuf {
    let state = fs::read(data(home).join("Local State")).ok().and_then(|t| serde_json::from_slice::<Value>(&t).ok());
    let last = state.as_ref().and_then(|v| v["profile"]["last_used"].as_str()).filter(|n| !n.is_empty() && !n.contains('/') && *n != "..");
    let dir = data(home).join(last.unwrap_or("Default"));
    if dir.is_dir() { dir } else { data(home).join("Default") }
}

/// Adds every (folder, bookmarks) to the bookmarks bar. What is there already stays and is not
/// added twice. Returns how many are new.
pub fn add(home: &Path, folders: &[(String, Vec<Mark>)]) -> Result<usize, Problem> {
    if is_open(home) {
        return Err(Problem::Open);
    }
    let dir = profile(home);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let file = dir.join("Bookmarks");
    let old = match fs::read(&file) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut all = match &old {
        Some(t) => serde_json::from_slice(t).map_err(|e| Problem::Failed(e.to_string()))?,
        None => empty(),
    };
    let strange = || Problem::Failed("unknown bookmarks file".into());
    if all["version"] != 1 {
        return Err(strange());
    }
    let bar = all.pointer_mut("/roots/bookmark_bar/children").and_then(Value::as_array_mut).ok_or_else(strange)?;
    let new = folders.iter().map(|(title, marks)| insert(bar, &[Mark::Folder { title: title.clone(), inside: marks.clone() }])).sum();
    if new == 0 {
        return Ok(0);
    }
    if let Some(o) = all.as_object_mut() {
        o.retain(|k, _| !k.starts_with("checksum"));
    }
    if let Some(t) = &old {
        write(&dir.join("Bookmarks.before-move"), t)?;
    }
    write(&file, &serde_json::to_vec_pretty(&all).map_err(|e| Problem::Failed(e.to_string()))?)?;
    Ok(new)
}

/// Whole or not at all.
fn write(to: &Path, text: &[u8]) -> io::Result<()> {
    let part = to.with_extension("favor-new");
    let done = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&part).and_then(|mut f| {
        f.write_all(text)?;
        f.sync_all()?;
        fs::rename(&part, to)
    });
    if done.is_err() {
        let _ = fs::remove_file(&part);
    }
    done
}

fn empty() -> Value {
    let root = |id: &str, name: &str| json!({ "children": [], "id": id, "name": name, "type": "folder" });
    json!({ "version": 1, "roots": {
        "bookmark_bar": root("1", "Bookmarks bar"), "other": root("2", "Other bookmarks"), "synced": root("3", "Mobile bookmarks"),
    }})
}

/// The browser gives the new ones their numbers itself.
fn insert(at: &mut Vec<Value>, marks: &[Mark]) -> usize {
    let mut new = 0;
    for m in marks {
        match m {
            Mark::Folder { inside, .. } if count(inside) == 0 => {}
            Mark::Folder { title, inside } => {
                let there = at.iter().position(|v| v["type"] == "folder" && v["name"] == **title && v["children"].is_array());
                let i = there.unwrap_or_else(|| {
                    at.push(json!({ "type": "folder", "name": title, "children": [] }));
                    at.len() - 1
                });
                new += at[i]["children"].as_array_mut().map_or(0, |c| insert(c, inside));
            }
            Mark::Link { title, url, added } => {
                if at.iter().any(|v| v["url"] == **url) {
                    continue;
                }
                let mut link = json!({ "type": "url", "name": title, "url": url });
                if *added > 0 {
                    // Microseconds since 1601.
                    link["date_added"] = (added + 11_644_473_600_000_000).to_string().into();
                }
                at.push(link);
                new += 1;
            }
        }
    }
    new
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bookmarks::{chromium, tests::CHROME};
    use crate::find::tests::put;

    fn marks() -> Vec<(String, Vec<Mark>)> {
        vec![("From Windows: Chrome".into(), chromium(CHROME.as_bytes()))]
    }

    #[test]
    fn a_browser_never_opened_gets_them_too() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(add(t.path(), &marks()).unwrap(), 3);
        let file = t.path().join(".config/favor-browser/Default/Bookmarks");
        let text = fs::read(&file).unwrap();
        assert_eq!(chromium(&text), vec![Mark::Folder { title: "From Windows: Chrome".into(), inside: marks().remove(0).1 }]);
        assert_eq!(add(t.path(), &marks()).unwrap(), 0);
        assert_eq!(fs::read(&file).unwrap(), text);
    }

    #[test]
    fn the_persons_own_stay() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join(".config/favor-browser");
        put(d.join("Local State"), br#"{"profile":{"last_used":"Profile 1"}}"#);
        let mut own = empty();
        own["checksum"] = "old".into();
        own["roots"]["bookmark_bar"]["children"] = json!([{ "type": "url", "id": "7", "guid": "g", "name": "Mine", "url": "https://mine.example/" }]);
        put(d.join("Profile 1/Bookmarks"), own.to_string().as_bytes());
        assert_eq!(add(t.path(), &marks()).unwrap(), 3);
        let v: Value = serde_json::from_slice(&fs::read(d.join("Profile 1/Bookmarks")).unwrap()).unwrap();
        assert_eq!(v["roots"]["bookmark_bar"]["children"][0], own["roots"]["bookmark_bar"]["children"][0]);
        assert_eq!(v["roots"]["bookmark_bar"]["children"].as_array().unwrap().len(), 2);
        assert!(v.get("checksum").is_none() && d.join("Profile 1/Bookmarks.before-move").is_file());
        assert!(!d.join("Default").exists());
    }

    #[test]
    fn a_strange_file_is_left_as_it_was() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join(".config/favor-browser/Default/Bookmarks");
        for text in ["not json", r#"{"version":2,"roots":{}}"#, r#"{"version":1,"roots":[]}"#] {
            put(file.clone(), text.as_bytes());
            assert!(matches!(add(t.path(), &marks()), Err(Problem::Failed(_))));
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
    }

    #[test]
    fn a_lock_left_by_a_crash_does_not_count() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join(".config/favor-browser");
        fs::create_dir_all(&d).unwrap();
        assert!(!is_open(t.path()));
        // This process lives, but it is no browser.
        std::os::unix::fs::symlink(format!("my-pc-{}", std::process::id()), d.join("SingletonLock")).unwrap();
        assert!(!is_open(t.path()));
    }
}
