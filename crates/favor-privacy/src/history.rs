//! Who used what and when: one line of JSON for each start and stop, readable by root only.

use crate::{Sensor, Use};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Beyond this only the last [`KEPT`] lines stay.
const MAX_BYTES: u64 = 256 * 1024;
const KEPT: usize = 600;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub ts_ms: u64,
    #[serde(alias = "display_name")]
    pub app: String,
    #[serde(default)]
    pub program: String,
    pub sensor: Sensor,
    /// The end of a use, not its beginning.
    #[serde(default)]
    pub stop: bool,
}

/// A use from beginning to end, as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub what: Use,
    pub from_ms: u64,
    pub to_ms: Option<u64>,
}

pub fn path(favor_root: &Path) -> PathBuf {
    favor_root.join("system").join("privacy-audit.jsonl")
}

fn open(p: &Path, how: &mut std::fs::OpenOptions) -> std::io::Result<std::fs::File> {
    // A link put there does not lead root's pen elsewhere.
    how.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p)
}

pub fn append(p: &Path, events: &[Event]) -> std::io::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut text = String::new();
    for e in events {
        text += &serde_json::to_string(e).map_err(std::io::Error::other)?;
        text.push('\n');
    }
    let mut f = open(p, std::fs::OpenOptions::new().append(true).create(true))?;
    let m = f.metadata()?;
    if m.permissions().mode() & 0o077 != 0 {
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(text.as_bytes())?;
    if m.len() + text.len() as u64 > MAX_BYTES {
        let old = lines(p);
        let keep: String = old[old.len().saturating_sub(KEPT)..].iter().map(|l| format!("{l}\n")).collect();
        crate::write_atomic(p, keep.as_bytes(), 0o600)?;
    }
    Ok(())
}

fn lines(p: &Path) -> Vec<String> {
    use std::io::{Seek, SeekFrom};
    let Ok(mut f) = open(p, std::fs::OpenOptions::new().read(true)) else { return Vec::new() };
    let len = f.metadata().map_or(0, |m| m.len());
    let cut = len > MAX_BYTES * 2 && f.seek(SeekFrom::End(-(MAX_BYTES as i64 * 2))).is_ok();
    let mut raw = Vec::new();
    let _ = f.take(MAX_BYTES * 2).read_to_end(&mut raw);
    String::from_utf8_lossy(&raw).lines().skip(usize::from(cut)).map(str::to_string).collect()
}

/// The newest first.
pub fn read(p: &Path, limit: usize) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for e in lines(p).iter().filter_map(|l| serde_json::from_str::<Event>(l).ok()) {
        let what = Use { sensor: e.sensor, app: e.app, program: e.program };
        if e.stop {
            if let Some(s) = spans.iter_mut().rev().find(|s| s.what == what && s.to_ms.is_none()) {
                s.to_ms = Some(e.ts_ms.max(s.from_ms));
            }
        } else {
            spans.push(Span { what, from_ms: e.ts_ms, to_ms: None });
        }
    }
    spans.reverse();
    spans.truncate(limit);
    spans
}

pub fn clear(p: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(ts_ms: u64, app: &str, stop: bool) -> Event {
        Event { ts_ms, app: app.into(), program: app.to_lowercase(), sensor: Sensor::Microphone, stop }
    }

    #[test]
    fn start_and_stop_become_one_line_and_old_lines_are_read() {
        let d = tempfile::tempdir().unwrap();
        let p = path(d.path());
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "{\"ts_ms\":5,\"app_id\":\"obs\",\"display_name\":\"OBS\",\"sensor\":\"screen_capture\",\"decision\":\"allow\",\"note\":\"\"}\nbroken\n").unwrap();
        append(&p, &[event(10, "Firefox", false), event(11, "Zoom", false)]).unwrap();
        append(&p, &[event(20, "Firefox", true)]).unwrap();
        let s = read(&p, 10);
        assert_eq!(s.iter().map(|s| (s.what.app.as_str(), s.from_ms, s.to_ms)).collect::<Vec<_>>(), [("Zoom", 11, None), ("Firefox", 10, Some(20)), ("OBS", 5, None)]);
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        clear(&p).unwrap();
        clear(&p).unwrap();
        assert!(read(&p, 10).is_empty());
    }

    #[test]
    fn it_does_not_grow_without_end() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("log");
        let many: Vec<Event> = (0..500).map(|i| event(i, "A program with a rather long name", i % 2 == 1)).collect();
        for _ in 0..20 {
            append(&p, &many).unwrap();
        }
        assert!(std::fs::metadata(&p).unwrap().len() < MAX_BYTES + 60_000);
        assert_eq!(read(&p, 5).len(), 5);
    }

    #[test]
    fn a_link_is_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let other = d.path().join("other");
        std::fs::write(&other, "keep").unwrap();
        std::os::unix::fs::symlink(&other, d.path().join("log")).unwrap();
        assert!(append(&d.path().join("log"), &[event(1, "A", false)]).is_err());
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep");
    }
}
