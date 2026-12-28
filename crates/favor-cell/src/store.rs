//! Messages, calls and settings of the card, for root only: `<root>/system/cell/`.

use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::{Fate, Message, PastCall, Settings};

const CALLS: usize = 1000;
const MESSAGES: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Traffic {
    /// Months since year zero.
    pub month: i64,
    pub received: u64,
    pub sent: u64,
}

pub struct Store {
    dir: PathBuf,
    pub settings: Settings,
    pub messages: Vec<Message>,
    pub calls: Vec<PastCall>,
    pub traffic: Traffic,
    next: u64,
}

/// A line that makes no sense is left out, not the whole file.
fn lines<T: DeserializeOwned>(file: &Path) -> Vec<T> {
    std::fs::read_to_string(file).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn write_lines<T: Serialize>(file: &Path, all: &[T]) -> std::io::Result<()> {
    let mut out = String::new();
    for x in all {
        out.push_str(&serde_json::to_string(x)?);
        out.push('\n');
    }
    favor_sys::private_file::write(file, out.as_bytes())
}

impl Store {
    pub fn open(root: &Path) -> Self {
        let dir = root.join("system/cell");
        let _ = std::fs::create_dir_all(&dir);
        let mut messages: Vec<Message> = lines(&dir.join("messages.jsonl"));
        // Nobody sends them any more: the service was gone meanwhile.
        for m in messages.iter_mut().filter(|m| m.fate == Fate::Sending) {
            m.fate = Fate::Failed;
        }
        let calls: Vec<PastCall> = lines(&dir.join("calls.jsonl"));
        let next = messages.iter().map(|m| m.id).chain(calls.iter().map(|c| c.id)).max().unwrap_or(0) + 1;
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
        Self { settings: toml::from_str(&read("settings.toml")).unwrap_or_default(), traffic: toml::from_str(&read("traffic.toml")).unwrap_or_default(), messages, calls, next, dir }
    }

    pub fn id(&mut self) -> u64 {
        self.next += 1;
        self.next - 1
    }

    fn told(what: std::io::Result<()>) -> bool {
        what.inspect_err(|e| eprintln!("[favor-celld] not saved: {e}")).is_ok()
    }

    pub fn save_settings(&self) -> bool {
        toml::to_string(&self.settings).is_ok_and(|t| Self::told(favor_sys::private_file::write(&self.dir.join("settings.toml"), t.as_bytes())))
    }

    pub fn save_traffic(&self) -> bool {
        toml::to_string(&self.traffic).is_ok_and(|t| Self::told(favor_sys::private_file::write(&self.dir.join("traffic.toml"), t.as_bytes())))
    }

    pub fn save_messages(&mut self) -> bool {
        let extra = self.messages.len().saturating_sub(MESSAGES);
        self.messages.drain(..extra);
        Self::told(write_lines(&self.dir.join("messages.jsonl"), &self.messages))
    }

    pub fn save_calls(&mut self) -> bool {
        let extra = self.calls.len().saturating_sub(CALLS);
        self.calls.drain(..extra);
        Self::told(write_lines(&self.dir.join("calls.jsonl"), &self.calls))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn messages_outlive_the_service() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::open(d.path());
        let id = s.id();
        s.messages.push(Message { id, number: "+380440000001".into(), text: "a\nb".into(), at: 5, fate: Fate::Sending, read: true });
        assert!(s.save_messages());
        let file = d.path().join("system/cell/messages.jsonl");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        let half = std::fs::read_to_string(&file).unwrap() + "{\"id\":";
        std::fs::write(&file, half).unwrap();
        let mut s = Store::open(d.path());
        assert!(s.messages.len() == 1 && s.messages[0].text == "a\nb" && s.messages[0].fate == Fate::Failed);
        assert!(s.id() > id);
    }
}
