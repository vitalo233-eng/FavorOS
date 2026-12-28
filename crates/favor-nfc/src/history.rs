//! What was read, on this device only. Passwords of networks are not kept.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use favor_nfcore::content::Content;
use serde::{Deserialize, Serialize};

const MOST: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub at: i64,
    pub contents: Vec<Content>,
}

pub fn file() -> PathBuf {
    favor_config::user_data_dir().join("favor-nfc/history.json")
}

pub fn load(file: &Path) -> Vec<Entry> {
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(file: &Path, all: &[Entry]) -> std::io::Result<()> {
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("/")))?;
    let new = file.with_extension("new");
    let _ = std::fs::remove_file(&new);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    f.write_all(&serde_json::to_vec(all)?)?;
    std::fs::rename(new, file)
}

/// Puts it on top; the same thing read again moves up.
pub fn add(file: &Path, at: i64, contents: &[Content]) -> std::io::Result<Vec<Entry>> {
    let mut contents = contents.to_vec();
    for c in &mut contents {
        if let Content::Wifi { password, .. } = c {
            password.clear();
        }
    }
    let mut all = load(file);
    all.retain(|e| e.contents != contents);
    all.insert(0, Entry { at, contents });
    all.truncate(MOST);
    save(file, &all)?;
    Ok(all)
}

pub fn clear(file: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_nfcore::content::WifiKind;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn passwords_are_not_kept() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a/history.json");
        let net = Content::Wifi { name: "Home".into(), password: "secret password".into(), kind: WifiKind::Personal };
        add(&f, 1, &[net.clone()]).unwrap();
        add(&f, 2, &[Content::Text { text: "x".into() }]).unwrap();
        let all = add(&f, 3, &[net]).unwrap();
        assert_eq!((all.len(), all[0].at), (2, 3));
        assert_eq!(load(&f), all);
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("Home") && !text.contains("secret"));
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        clear(&f).unwrap();
        clear(&f).unwrap();
        assert!(load(&f).is_empty());
    }
}
