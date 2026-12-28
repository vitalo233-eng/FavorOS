//! When only the password will do:
//! - after [`MAX`] wrong tries in a row, until the password was typed: everywhere;
//! - after a start of the computer, until the password was typed once: for a face and for "Run as
//!   administrator". A finger signs in at once ([`used_up`]).
//!
//! Kept in `<root>/system/biometrics-tries/<login>`: wrong tries and the start of the computer in
//! which the password was last typed. Never the password or anything made of it.

use std::fs;
use std::path::{Path, PathBuf};

use crate::policy::{is_plain, write_private};

/// After this many wrong tries in a row only the password is accepted.
pub const MAX: u32 = 5;

/// Why the password is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordFirst {
    AfterStart,
    TriesUsedUp,
}

fn path(root: &Path, login: &str) -> Option<PathBuf> {
    is_plain(login).then(|| root.join("system").join("biometrics-tries").join(login))
}

/// This start of the computer.
fn this_start() -> Option<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_string()).filter(|s| !s.is_empty())
}

/// Wrong tries and the start the password was typed in. Damaged: no tries are left.
fn read(root: &Path, login: &str) -> (u32, String) {
    let Some(p) = path(root, login) else { return (MAX, String::new()) };
    match fs::read_to_string(p) {
        Ok(t) => {
            let mut w = t.split_whitespace();
            let n = w.next().and_then(|n| n.parse().ok()).unwrap_or(MAX);
            (n, w.next().unwrap_or_default().to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (0, String::new()),
        Err(_) => (MAX, String::new()),
    }
}

/// `None`: biometrics may be used.
pub fn password_first(root: &Path, login: &str) -> Option<PasswordFirst> {
    let (n, start) = read(root, login);
    if n >= MAX {
        Some(PasswordFirst::TriesUsedUp)
    } else if this_start().is_none_or(|s| s != start) {
        Some(PasswordFirst::AfterStart)
    } else {
        None
    }
}

/// The only thing that stops a finger at the lock screen.
pub fn used_up(root: &Path, login: &str) -> bool {
    read(root, login).0 >= MAX
}

/// One more wrong try. `true`: it was the last one.
pub fn wrong(root: &Path, login: &str) -> bool {
    let (n, start) = read(root, login);
    let n = n.saturating_add(1);
    let kept = path(root, login).is_some_and(|p| write_private(&p, &format!("{n} {start}")).is_ok());
    // A count that cannot be kept is the last.
    n >= MAX || !kept
}

/// The right finger or face: the count starts anew.
pub fn right(root: &Path, login: &str) {
    crate::face::wake(root, login);
    let (n, start) = read(root, login);
    if n > 0 {
        if let Some(p) = path(root, login) {
            let _ = write_private(&p, &format!("0 {start}"));
        }
    }
}

/// The right password was typed.
pub fn password_typed(root: &Path, login: &str) {
    crate::face::wake(root, login);
    if let (Some(p), Some(start)) = (path(root, login), this_start()) {
        let _ = write_private(&p, &format!("0 {start}"));
    }
}

pub fn forget(root: &Path, login: &str) {
    if let Some(p) = path(root, login) {
        let _ = fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_comes_first_after_a_start() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(password_first(t.path(), "anna"), Some(PasswordFirst::AfterStart));
        password_typed(t.path(), "anna");
        assert_eq!(password_first(t.path(), "anna"), None);
        assert_eq!(password_first(t.path(), "ivan"), Some(PasswordFirst::AfterStart));
        assert!(!used_up(t.path(), "ivan"), "a finger needs no password before it");
        // The next start of the computer.
        fs::write(path(t.path(), "anna").unwrap(), "0 another").unwrap();
        assert_eq!(password_first(t.path(), "anna"), Some(PasswordFirst::AfterStart));
    }

    #[test]
    fn five_wrong_tries_leave_the_password() {
        let t = tempfile::tempdir().unwrap();
        password_typed(t.path(), "anna");
        for _ in 0..4 {
            assert!(!wrong(t.path(), "anna"));
            assert_eq!(password_first(t.path(), "anna"), None);
        }
        right(t.path(), "anna");
        for _ in 0..4 {
            assert!(!wrong(t.path(), "anna"), "the right finger starts the count anew");
        }
        assert!(wrong(t.path(), "anna"));
        // The last one is remembered too, and by the next start of the computer.
        assert!(used_up(t.path(), "anna"));
        assert_eq!(password_first(t.path(), "anna"), Some(PasswordFirst::TriesUsedUp));
        password_typed(t.path(), "anna");
        assert_eq!(password_first(t.path(), "anna"), None);
        fs::write(path(t.path(), "anna").unwrap(), "x").unwrap();
        assert_eq!(password_first(t.path(), "anna"), Some(PasswordFirst::TriesUsedUp));
        assert!(password_first(t.path(), "../anna").is_some());
    }

    #[test]
    fn a_count_that_cannot_be_kept_is_the_last() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("system"), "").unwrap();
        assert!(wrong(t.path(), "anna"));
        assert!(password_first(t.path(), "anna").is_some());
    }
}
