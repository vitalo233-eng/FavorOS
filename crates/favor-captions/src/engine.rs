//! The recognizer: `whisper-cli` of whisper.cpp.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::speech;

/// Where the system or the person put it.
pub fn find() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/usr/bin".into(), "/usr/local/bin".into()])
        .map(|d| d.join("whisper-cli"))
        .find(|p| p.is_file())
}

pub struct Task<'a> {
    pub program: &'a Path,
    pub model: &'a Path,
    /// `auto` or a code.
    pub language: &'a str,
    pub to_english: bool,
    /// A folder in memory only this person can read.
    pub temp: &'a Path,
}

/// The text of a piece of speech; empty when there is none in it.
pub fn recognize(t: &Task, samples: &[i16]) -> io::Result<String> {
    let file = t.temp.join("piece.wav");
    let _ = fs::remove_file(&file);
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file)?;
    f.write_all(&speech::wav(samples))?;
    drop(f);
    // Two threads less than there are: the video goes on playing beside it.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(2).clamp(1, 8);
    let mut cmd = Command::new(t.program);
    cmd.arg("-m").arg(t.model).arg("-f").arg(&file).args(["-nt", "-np", "-l", t.language, "-t", &threads.to_string()]);
    if t.to_english {
        cmd.arg("-tr");
    }
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::piped()).output();
    let _ = fs::remove_file(&file);
    let out = out?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("whisper-cli").trim().to_string()));
    }
    Ok(clean(&String::from_utf8_lossy(&out.stdout)))
}

/// Without the marks for what is not speech: "[BLANK_AUDIO]", "(music)", "*sighs*", "♪".
pub fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut inside: Option<char> = None;
    for c in text.chars() {
        match (inside, c) {
            (Some(end), c) if c == end => inside = None,
            (Some(_), _) => {}
            (None, '[') => inside = Some(']'),
            (None, '(') => inside = Some(')'),
            (None, '*') => inside = Some('*'),
            (None, '♪' | '♫') => {}
            (None, c) if c.is_whitespace() => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            (None, c) => out.push(c),
        }
    }
    let out = out.trim();
    // Only dots or dashes are no words.
    if out.chars().any(char::is_alphanumeric) { out.to_string() } else { String::new() }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Stands in for whisper-cli.
    pub fn fake(dir: &Path, script: &str) -> PathBuf {
        let p = dir.join("whisper-cli");
        fs::write(&p, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn only_words_stay() {
        assert_eq!(clean("\n [BLANK_AUDIO]\n"), "");
        assert_eq!(clean(" (gentle music) ♪ "), "");
        assert_eq!(clean("..."), "");
        assert_eq!(clean("  Привіт,\n  світе! [music] Ok"), "Привіт, світе! Ok");
    }

    #[test]
    fn it_gets_the_sound_and_the_wishes() {
        let t = tempfile::tempdir().unwrap();
        let p = fake(t.path(), "test \"$(head -c 4 \"$4\")\" = RIFF && echo \" $2 $7 $8 ${11}\"");
        let task = Task { program: &p, model: Path::new("/m o d"), language: "uk", to_english: true, temp: t.path() };
        assert_eq!(recognize(&task, &[1; 100]).unwrap(), "/m o d -l uk -tr");
        assert!(!t.path().join("piece.wav").exists());
    }

    #[test]
    fn a_failure_says_why() {
        let t = tempfile::tempdir().unwrap();
        let p = fake(t.path(), "echo 'loading' >&2; echo 'error: bad model' >&2; exit 3");
        let task = Task { program: &p, model: Path::new("/m"), language: "auto", to_english: false, temp: t.path() };
        assert_eq!(recognize(&task, &[]).unwrap_err().to_string(), "error: bad model");
        let task = Task { program: Path::new("/nonexistent"), ..task };
        assert!(recognize(&task, &[]).is_err());
    }
}
