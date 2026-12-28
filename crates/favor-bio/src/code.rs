//! A PIN or a pattern in place of the password on the lock screen, as on phones. It unlocks the
//! screen and signs in, also after a start of the computer; the password stays, and nothing else
//! ("Run as administrator", passwords, a remote sign-in) takes a code for it.
//!
//! `<root>/system/screen-code.toml`, readable by root only, holds a slow hash of each person's
//! code; `<root>/system/screen-code-tries/<login>` the wrong tries in a row. After [`MAX`] of them
//! only the password will do. A try is counted before it is looked at, so pulling the plug during
//! the slow check gives no free one; the right code takes the count back.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::policy::{is_plain, write_private};

pub const MAX: u32 = 10;
/// Digits of a PIN, or dots of a pattern.
pub const SHORTEST: usize = 4;
pub const LONGEST: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Pin,
    /// Dots 1 to 9 of a square, row by row, in the order they are joined.
    Pattern,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Code {
    pub kind: Kind,
    pub hash: String,
    /// How long the PIN is: its last digit lets in, without a press on anything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digits: Option<usize>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Codes {
    users: BTreeMap<String, Code>,
}

fn path(root: &Path) -> PathBuf {
    root.join("system").join("screen-code.toml")
}

fn tries_path(root: &Path, login: &str) -> Option<PathBuf> {
    is_plain(login).then(|| root.join("system").join("screen-code-tries").join(login))
}

/// One check or change at a time, also between programs: until the file is closed.
fn lock(root: &Path) -> std::io::Result<fs::File> {
    let p = root.join("system").join("screen-code.lock");
    fs::create_dir_all(root.join("system"))?;
    let f = fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(p)?;
    f.lock()?;
    Ok(f)
}

fn load(root: &Path) -> Codes {
    fs::read_to_string(path(root)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
}

fn save(root: &Path, codes: &Codes) -> std::io::Result<()> {
    write_private(&path(root), &toml::to_string_pretty(codes).map_err(std::io::Error::other)?)
}

pub fn is_good(kind: Kind, typed: &str) -> bool {
    let b = typed.as_bytes();
    match kind {
        Kind::Pin => (SHORTEST..=LONGEST).contains(&b.len()) && b.iter().all(u8::is_ascii_digit),
        Kind::Pattern => {
            (SHORTEST..=9).contains(&b.len()) && b.iter().enumerate().all(|(i, d)| (b'1'..=b'9').contains(d) && !b[..i].contains(d))
        }
    }
}

/// The code of a person, whether or not it may be used now.
pub fn of(root: &Path, login: &str) -> Option<Code> {
    load(root).users.remove(login)
}

/// Keeps a new code; `hash` makes the slow hash of it.
pub fn set(root: &Path, login: &str, kind: Kind, typed: &str, hash: impl FnOnce(&str) -> String) -> std::io::Result<()> {
    if !is_plain(login) || !is_good(kind, typed) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let digits = (kind == Kind::Pin).then_some(typed.len());
    let hash = hash(typed);
    let _one = lock(root)?;
    let mut codes = load(root);
    codes.users.insert(login.into(), Code { kind, hash, digits });
    save(root, &codes)?;
    start_anew(root, login);
    Ok(())
}

pub fn forget(root: &Path, login: &str) -> std::io::Result<()> {
    let _one = lock(root)?;
    start_anew(root, login);
    let mut codes = load(root);
    match codes.users.remove(login) {
        Some(_) => save(root, &codes),
        None => Ok(()),
    }
}

/// Wrong tries in a row. Damaged: none are left.
fn tries(root: &Path, login: &str) -> u32 {
    let Some(p) = tries_path(root, login) else { return MAX };
    match fs::read_to_string(p) {
        Ok(t) => t.trim().parse().unwrap_or(MAX),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(_) => MAX,
    }
}

/// Too many wrong tries: the password first.
pub fn used_up(root: &Path, login: &str) -> bool {
    tries(root, login) >= MAX
}

/// Whether `typed` is the code of the person; `verify` holds it against the hash, slowly.
/// The try counts from before that. One that cannot be counted is not looked at.
pub fn check(root: &Path, login: &str, typed: &str, verify: impl FnOnce(&str, &str) -> bool) -> bool {
    let (Some(p), Ok(_one)) = (tries_path(root, login), lock(root)) else { return false };
    let n = tries(root, login);
    let Some(code) = of(root, login).filter(|c| n < MAX && !c.hash.trim().is_empty()) else { return false };
    if write_private(&p, &(n + 1).to_string()).is_err() {
        return false;
    }
    let ok = verify(typed, &code.hash);
    if ok {
        start_anew(root, login);
    }
    ok
}

/// The password was typed: the count starts anew.
pub fn password_typed(root: &Path, login: &str) {
    let _one = lock(root);
    start_anew(root, login);
}

fn start_anew(root: &Path, login: &str) {
    if let Some(p) = tries_path(root, login) {
        let _ = fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_may_be_a_code() {
        for good in ["1234", "0000", "1234567890123456"] {
            assert!(is_good(Kind::Pin, good), "{good}");
        }
        for bad in ["", "123", "12a4", "12345678901234567", "١٢٣٤"] {
            assert!(!is_good(Kind::Pin, bad), "{bad}");
        }
        assert!(is_good(Kind::Pattern, "1236") && is_good(Kind::Pattern, "123456789"));
        for bad in ["123", "1231", "0123", "1234567891"] {
            assert!(!is_good(Kind::Pattern, bad), "{bad}");
        }
    }

    #[test]
    fn a_code_is_kept_hashed_and_forgotten() {
        let t = tempfile::tempdir().unwrap();
        let hash = |s: &str| format!("hash of {} digits", s.len());
        assert_eq!(of(t.path(), "anna"), None);
        set(t.path(), "anna", Kind::Pin, "1234", hash).unwrap();
        set(t.path(), "ivan", Kind::Pin, "123456", hash).unwrap();
        assert_eq!(of(t.path(), "anna").unwrap().digits, Some(4));
        assert_eq!(of(t.path(), "ivan").unwrap().digits, Some(6));
        assert!(!fs::read_to_string(path(t.path())).unwrap().contains("1234"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(path(t.path())).unwrap().permissions().mode() & 0o777, 0o600);
        set(t.path(), "anna", Kind::Pattern, "1236", hash).unwrap();
        let c = of(t.path(), "anna").unwrap();
        assert_eq!((c.kind, c.digits), (Kind::Pattern, None));
        assert!(set(t.path(), "anna", Kind::Pin, "12", hash).is_err());
        forget(t.path(), "anna").unwrap();
        assert_eq!(of(t.path(), "anna"), None);
        assert!(of(t.path(), "ivan").is_some());
    }

    #[test]
    fn ten_wrong_tries_leave_the_password() {
        let t = tempfile::tempdir().unwrap();
        let t = t.path();
        let same = |typed: &str, hash: &str| typed == hash;
        assert!(!check(t, "anna", "1234", same) && !t.join("system/screen-code-tries").exists(), "no code, no try");
        set(t, "anna", Kind::Pin, "1234", str::to_string).unwrap();
        for _ in 0..9 {
            assert!(!check(t, "anna", "4321", same));
        }
        assert!(!used_up(t, "anna") && check(t, "anna", "1234", same), "the tenth may be right");
        for _ in 0..10 {
            assert!(!used_up(t, "anna") && !check(t, "anna", "4321", same));
        }
        assert!(used_up(t, "anna"));
        assert!(!check(t, "anna", "1234", |_, _| panic!("not even looked at")));
        password_typed(t, "anna");
        assert!(!used_up(t, "anna") && check(t, "anna", "1234", same));
        write_private(&tries_path(t, "anna").unwrap(), "x").unwrap();
        assert!(used_up(t, "anna"), "damaged");
        assert!(used_up(t, "../anna") && !check(t, "../anna", "1234", same));
    }

    #[test]
    fn a_try_counts_before_it_is_looked_at() {
        let t = tempfile::tempdir().unwrap();
        let t = t.path();
        set(t, "anna", Kind::Pin, "1234", str::to_string).unwrap();
        // The power goes in the middle of the check.
        for n in 1..=MAX {
            let cut = std::panic::catch_unwind(|| check(t, "anna", "1234", |_, _| std::panic::resume_unwind(Box::new(()))));
            assert!(cut.is_err());
            assert_eq!(tries(t, "anna"), n);
        }
        assert!(!check(t, "anna", "1234", |_, _| true));
        // A try that cannot be written down.
        password_typed(t, "anna");
        fs::remove_dir_all(t.join("system/screen-code-tries")).unwrap();
        fs::write(t.join("system/screen-code-tries"), "").unwrap();
        assert!(!check(t, "anna", "1234", |_, _| panic!("not even looked at")));
    }

    #[test]
    fn tries_at_once_are_all_counted() {
        let t = tempfile::tempdir().unwrap();
        let t = t.path();
        set(t, "anna", Kind::Pin, "1234", str::to_string).unwrap();
        let looked = std::sync::atomic::AtomicU32::new(0);
        let start = std::sync::Barrier::new(16);
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    start.wait();
                    check(t, "anna", "4321", |_, _| {
                        looked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        std::thread::yield_now();
                        false
                    })
                });
            }
        });
        assert_eq!((looked.into_inner(), tries(t, "anna")), (MAX, MAX));
    }
}
