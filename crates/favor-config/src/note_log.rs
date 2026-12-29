//! The notifications of the last day, kept when the person asks for it: the desktop writes them
//! down, Settings show them (`NotificationHistoryDatabase` of Android).

use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// `HISTORY_RETENTION_DAYS`
pub const KEPT_SECS: u64 = 24 * 3600;
/// `MAX_RECENT_DISMISS_ITEM_COUNT`
const DISMISSED: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggedNote {
    pub id: u32,
    /// Seconds since 1970; with the id it names a note also after a restart.
    pub time: u64,
    pub app: String,
    pub desktop: String,
    pub summary: String,
    pub body: String,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Gone { gone: u32, time: u64, at: u64 },
    Came(LoggedNote),
}

fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(base.join("favoros"))
}

pub fn file() -> Option<PathBuf> {
    Some(state_dir()?.join("notes-history"))
}

/// When each sleeping note wakes, its id and when it came: a line for each.
pub fn snoozed_file() -> Option<PathBuf> {
    Some(state_dir()?.join("notes-snoozed"))
}

/// What was kept, the newest first.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub notes: Vec<LoggedNote>,
    /// Taken away by the person or their program, the last one first.
    pub dismissed: Vec<LoggedNote>,
}

fn lines(path: &Path, now: u64) -> Vec<Line> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let young = |l: &Line| match l {
        Line::Gone { at: t, .. } | Line::Came(LoggedNote { time: t, .. }) => t + KEPT_SECS > now,
    };
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).filter(young).collect()
}

pub fn read(path: &Path, now: u64) -> Kept {
    let mut out = Kept::default();
    let mut gone: Vec<(u32, u64)> = Vec::new();
    for l in lines(path, now) {
        match l {
            Line::Came(n) => {
                // A new text of the same note.
                out.notes.retain(|o| (o.id, o.time) != (n.id, n.time));
                gone.retain(|g| *g != (n.id, n.time));
                out.notes.push(n);
            }
            Line::Gone { gone: id, time, .. } => gone.push((id, time)),
        }
    }
    out.notes.sort_by_key(|n| std::cmp::Reverse(n.time));
    out.dismissed = gone.iter().rev().filter_map(|g| out.notes.iter().find(|n| (n.id, n.time) == *g).cloned()).take(DISMISSED).collect();
    out
}

/// The notes that sleep and when they wake, the first to wake first.
pub fn snoozed(path: &Path, kept: &Kept) -> Vec<(LoggedNote, u64)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut out: Vec<(LoggedNote, u64)> = text
        .lines()
        .filter_map(|l| {
            let mut n = l.split(' ').map(|w| w.parse::<u64>().ok());
            let (until, id, time) = (n.next()??, n.next()??, n.next()??);
            Some((kept.notes.iter().find(|n| u64::from(n.id) == id && n.time == time)?.clone(), until))
        })
        .collect();
    out.sort_by_key(|(_, until)| *until);
    out
}

/// The end of the desktop that writes.
#[derive(Debug)]
pub struct NoteLog {
    path: PathBuf,
    /// When the old ones were taken out.
    cleaned: u64,
}

impl NoteLog {
    pub fn new(path: PathBuf) -> Self {
        Self { path, cleaned: 0 }
    }

    pub fn came(&mut self, note: LoggedNote, now: u64) {
        self.write(&Line::Came(note), now);
    }

    pub fn gone(&mut self, id: u32, time: u64, now: u64) {
        self.write(&Line::Gone { gone: id, time, at: now }, now);
    }

    fn write(&mut self, line: &Line, now: u64) {
        if let Err(err) = self.try_write(line, now) {
            eprintln!("the history of notifications: {err}");
        }
    }

    fn try_write(&mut self, line: &Line, now: u64) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let open = |p: &Path, fresh: bool| std::fs::OpenOptions::new().create(true).append(!fresh).write(true).truncate(fresh).mode(0o600).open(p);
        let mut text = String::new();
        if now > self.cleaned + 3600 {
            for l in lines(&self.path, now) {
                text += &(serde_json::to_string(&l)? + "\n");
            }
            let new = self.path.with_extension("new");
            open(&new, true)?.write_all(text.as_bytes())?;
            std::fs::rename(&new, &self.path)?;
            self.cleaned = now;
        }
        open(&self.path, false)?.write_all((serde_json::to_string(line)? + "\n").as_bytes())
    }
}

/// Nothing is kept once the person turned it off.
pub fn forget(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_day_of_notes_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep/notes-history");
        let day = 1_800_000_000;
        let note = |id: u32, time: u64, text: &str| LoggedNote { id, time, app: "Mail".into(), summary: text.into(), ..Default::default() };
        let mut log = NoteLog::new(path.clone());
        log.came(note(1, day, "one"), day);
        log.came(note(2, day + 10, "two"), day + 10);
        log.came(note(2, day + 10, "two, more\nof it"), day + 11);
        log.gone(1, day, day + 20);
        log.gone(7, day, day + 21);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let k = read(&path, day + 30);
        assert_eq!(k.notes.iter().map(|n| n.summary.as_str()).collect::<Vec<_>>(), ["two, more\nof it", "one"]);
        assert_eq!(k.dismissed, [note(1, day, "one")]);
        // Which of them sleep.
        let sleeping = dir.path().join("notes-snoozed");
        std::fs::write(&sleeping, format!("{} 2 {}\n5 9 9\nx\n", day + 900, day + 10)).unwrap();
        assert_eq!(snoozed(&sleeping, &k), [(k.notes[0].clone(), day + 900)]);
        // A day later they are not told about, and the next one takes them out of the file.
        assert_eq!(read(&path, day + 5 + KEPT_SECS).notes.len(), 1);
        log.came(note(3, day + 2 * KEPT_SECS, "three"), day + 2 * KEPT_SECS);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        forget(&path);
        assert_eq!(read(&path, day), Kept::default());
    }
}
