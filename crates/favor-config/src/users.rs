//! Several people on one computer. The first account comes from the installer (uid 1000,
//! `system/favor-install.toml`); more are kept in `system/users.toml` and created / removed in
//! Settings → Users. Which of them the desktop session belongs to is in `system/session-user`
//! (a login); the lock / sign-in screen switches it. favor-init writes the accounts into
//! `/etc/passwd`, `/etc/shadow` and `/etc/group` at every boot (the root file system is an image).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// One more person on the computer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Account {
    /// Linux login (`anna`).
    pub login: String,
    /// Name shown on the sign-in screen and in the greeting (`Анна`).
    pub name: String,
    pub uid: u32,
    /// May change system settings and install software for everyone.
    pub admin: bool,
    /// Lock-screen hash (`favor-sha256:…`), empty = no password.
    pub password_hash: String,
    /// `/etc/shadow` hash (SHA-512 crypt), empty = no password sign-in.
    pub linux_hash: String,
    /// Live picture index (-1 = none) and the still picture's file (empty = initial letter).
    pub live_avatar: i32,
    pub avatar: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    user: Vec<Account>,
    /// The installer's account while another person's session runs: its name and avatar,
    /// put back into the settings when it signs in again.
    primary_name: String,
    primary_live_avatar: i32,
}

pub fn users_path(root: &Path) -> PathBuf {
    root.join("system").join("users.toml")
}

pub fn session_user_path(root: &Path) -> PathBuf {
    root.join("system").join("session-user")
}

fn load_file(root: &Path) -> File {
    fs::read_to_string(users_path(root)).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
}

fn save_file(root: &Path, f: &File) -> std::io::Result<()> {
    let p = users_path(root);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    let text = toml::to_string_pretty(f).map_err(|e| std::io::Error::other(e.to_string()))?;
    let tmp = p.with_extension("toml.tmp");
    fs::write(&tmp, text)?;
    // Hashes inside: root only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(tmp, p)
}

/// Accounts added after installation.
pub fn load(root: &Path) -> Vec<Account> {
    load_file(root).user
}

pub fn save(root: &Path, users: &[Account]) -> std::io::Result<()> {
    let mut f = load_file(root);
    f.user = users.to_vec();
    save_file(root, &f)
}

/// Remembers / returns the installer account's name and live avatar during other sessions.
pub fn stash_primary(root: &Path, name: &str, live_avatar: i32) {
    let mut f = load_file(root);
    f.primary_name = name.to_string();
    f.primary_live_avatar = live_avatar;
    let _ = save_file(root, &f);
}

pub fn primary_stash(root: &Path) -> Option<(String, i32)> {
    let f = load_file(root);
    (!f.primary_name.is_empty()).then_some((f.primary_name, f.primary_live_avatar))
}

/// Login of the session's person; `None` = the installer's account.
pub fn session_login(root: &Path) -> Option<String> {
    let l = fs::read_to_string(session_user_path(root)).ok()?;
    let l = l.trim().to_string();
    (!l.is_empty()).then_some(l)
}

pub fn set_session_login(root: &Path, login: Option<&str>) -> std::io::Result<()> {
    match login {
        Some(l) => fs::write(session_user_path(root), format!("{l}\n")),
        None => match fs::remove_file(session_user_path(root)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

/// The added account the session belongs to, if it is not the installer's.
pub fn session_extra(root: &Path) -> Option<Account> {
    let login = session_login(root)?;
    load(root).into_iter().find(|a| a.login == login)
}

/// Next free uid for a new account (1001, 1002, …).
pub fn next_uid(users: &[Account], passwd: &str) -> u32 {
    let mut uid = 1001;
    loop {
        let taken = users.iter().any(|a| a.uid == uid)
            || passwd.lines().any(|l| l.split(':').nth(2) == Some(uid.to_string().as_str()));
        if !taken {
            return uid;
        }
        uid += 1;
    }
}

/// A Linux login from a display name: Latin letters as they are, Cyrillic transliterated,
/// the rest dropped; `fallback` when nothing usable is left. Unique against `taken`.
pub fn login_from_name(name: &str, taken: &[String], fallback: &str) -> String {
    const MAP: &[(char, &str)] = &[
        ('а', "a"), ('б', "b"), ('в', "v"), ('г', "g"), ('д', "d"), ('е', "e"), ('ё', "e"), ('ж', "zh"), ('з', "z"),
        ('и', "i"), ('й', "y"), ('к', "k"), ('л', "l"), ('м', "m"), ('н', "n"), ('о', "o"), ('п', "p"), ('р', "r"),
        ('с', "s"), ('т', "t"), ('у', "u"), ('ф', "f"), ('х', "h"), ('ц', "ts"), ('ч', "ch"), ('ш', "sh"), ('щ', "sch"),
        ('ъ', ""), ('ы', "y"), ('ь', ""), ('э', "e"), ('ю', "yu"), ('я', "ya"), ('і', "i"), ('ї', "yi"), ('є', "ye"),
        ('ґ', "g"), ('ў', "u"),
    ];
    let mut s = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if let Some((_, t)) = MAP.iter().find(|(k, _)| *k == c) {
            s.push_str(t);
        } else if (c == ' ' || c == '-' || c == '_') && !s.is_empty() && !s.ends_with('_') {
            s.push('_');
        }
    }
    let mut s: String = s.trim_matches('_').chars().take(24).collect();
    if s.is_empty() || !s.starts_with(|c: char| c.is_ascii_lowercase()) || matches!(s.as_str(), "root" | "user" | "messagebus" | "nobody") {
        s = fallback.to_string();
    }
    let mut out = s.clone();
    let mut n = 2;
    while taken.iter().any(|t| *t == out) {
        out = format!("{s}{n}");
        n += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins_and_uids() {
        assert_eq!(login_from_name("Анна", &[], "user"), "anna");
        assert_eq!(login_from_name("Юрий Петров", &[], "user"), "yuriy_petrov");
        assert_eq!(login_from_name("Max", &["max".into()], "user"), "max2");
        assert_eq!(login_from_name("🙂", &[], "guest"), "guest");
        let passwd = "root:x:0:0::/root:/bin/bash\nalex:x:1000:1000::/home/alex:/bin/bash\nb:x:1001:1001::/h:/bin/bash\n";
        assert_eq!(next_uid(&[], passwd), 1002);
    }

    #[test]
    fn roundtrip_and_session() {
        let d = tempfile::tempdir().unwrap();
        let a = Account { login: "anna".into(), name: "Анна".into(), uid: 1001, ..Default::default() };
        save(d.path(), &[a.clone()]).unwrap();
        assert_eq!(load(d.path()), vec![a.clone()]);
        assert_eq!(session_extra(d.path()), None);
        set_session_login(d.path(), Some("anna")).unwrap();
        assert_eq!(session_extra(d.path()), Some(a));
        set_session_login(d.path(), None).unwrap();
        assert_eq!(session_login(d.path()), None);
    }
}
