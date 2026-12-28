//! Shortcuts of programs that work whatever window is in front («push to talk», «start
//! recording»). A program asks for them through the desktop portal, the person chooses the keys.
//! The list lies in the person's own folder; the shell learns it from the portal
//! (see [`crate::open_request::HOTKEYS`]).

use std::io::Write;
use std::path::PathBuf;

/// A program may not ask for more.
pub const MOST: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProgramKey {
    /// The program, by the id of its desktop file; may be empty when it is not known.
    pub program: String,
    pub id: String,
    /// `Ctrl+Alt+M`, empty = no keys.
    pub combo: String,
    /// What it does, in the program's words.
    pub title: String,
}

pub fn path() -> PathBuf {
    crate::user_home().join(".config/favor/program-shortcuts")
}

/// Fit for one line of the list.
pub fn is_plain(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

fn parse(text: &str) -> Vec<ProgramKey> {
    let key = |l: &str| {
        let mut f = l.splitn(4, '\t').map(str::to_string);
        Some(ProgramKey { program: f.next()?, id: f.next()?, combo: f.next()?, title: f.next()? })
    };
    text.lines().filter_map(key).collect()
}

fn serialize(list: &[ProgramKey]) -> String {
    list.iter().map(|k| format!("{}\t{}\t{}\t{}\n", k.program, k.id, k.combo, k.title)).collect()
}

pub fn load() -> Vec<ProgramKey> {
    parse(&std::fs::read_to_string(path()).unwrap_or_default())
}

/// Written in place: the file stays the person's when Settings, a system program, changes it.
pub fn save(list: &[ProgramKey]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    f.write_all(serialize(list).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_comes_back() {
        let k = |id: &str, combo: &str| ProgramKey {
            program: "com.discordapp.Discord".into(),
            id: id.into(),
            combo: combo.into(),
            title: "Push to talk, now".into(),
        };
        let list = vec![k("ptt", "Mouse4"), k("mute", "")];
        assert_eq!(parse(&serialize(&list)), list);
        assert!(parse("broken line\n").is_empty());
        assert!(is_plain("a b") && !is_plain("a\tb"));
    }
}
