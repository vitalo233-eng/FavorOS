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
    /// Home folder name inside `drive_c/Users/` (kept stable when the display name changes).
    pub home_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct File {
    user: Vec<Account>,
    /// The installer's account while another person's session runs: its name and avatar,
    /// put back into the settings when it signs in again.
    primary_name: String,
    primary_live_avatar: i32,
}

impl Default for File {
    fn default() -> Self {
        Self {
            user: Vec::new(),
            primary_name: String::new(),
            primary_live_avatar: -1,
        }
    }
}

pub fn users_path(root: &Path) -> PathBuf {
    root.join("system").join("users.toml")
}

/// Whether `login` has a desktop running at this computer (fast user switching registry,
/// `/run/favor-sessions/<login>`, kept by the compositor).
pub fn has_running_desktop(login: &str) -> bool {
    let safe: String = login.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    let Ok(raw) = fs::read_to_string(Path::new("/run/favor-sessions").join(safe)) else { return false };
    raw.split_whitespace()
        .next()
        .and_then(|p| fs::read_to_string(format!("/proc/{p}/comm")).ok())
        .is_some_and(|c| c.trim() == "favor-comp")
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
    // A desktop started for one person (fast user switching, remote sessions).
    if let Some(l) = std::env::var("FAVOR_SESSION_USER").ok().filter(|l| !l.is_empty()) {
        return (l != primary_login(root)).then_some(l);
    }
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

/// One parsed line from `/etc/passwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswdEntry {
    pub login: String,
    pub uid: u32,
    pub gid: u32,
    pub gecos: String,
    pub home: String,
    pub shell: String,
}

/// Parses `/etc/passwd` text, ignoring blank, comment, or malformed lines.
pub fn parse_passwd(text: &str) -> Vec<PasswdEntry> {
    text.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let f: Vec<&str> = line.split(':').collect();
            if f.len() < 7 || f[0].is_empty() {
                return None;
            }
            let uid: u32 = f[2].parse().ok()?;
            let gid: u32 = f[3].parse().ok()?;
            Some(PasswdEntry {
                login: f[0].to_string(),
                uid,
                gid,
                gecos: f[4].to_string(),
                home: f[5].to_string(),
                shell: f[6].to_string(),
            })
        })
        .collect()
}

/// Returns unique login names that belong to any group in `group_names` in `/etc/group` text.
pub fn parse_group_members(text: &str, group_names: &[&str]) -> Vec<String> {
    let mut members = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split(':').collect();
        if f.len() < 4 || !group_names.contains(&f[0]) {
            continue;
        }
        for m in f[3].split(',').map(str::trim).filter(|m| !m.is_empty()) {
            if !members.iter().any(|x| x == m) {
                members.push(m.to_string());
            }
        }
    }
    members
}

/// Sanitizes a display name for the `/etc/passwd` GECOS field.
fn clean_gecos(display_name: &str) -> String {
    display_name
        .trim()
        .chars()
        .filter(|c| !matches!(c, ':' | '\n' | '\r' | '\0'))
        .collect()
}

/// Updates only the GECOS field (column 4) for `login` in `/etc/passwd` text.
pub fn rewrite_passwd_gecos(passwd: &str, login: &str, display_name: &str) -> String {
    let gecos = clean_gecos(display_name);
    let mut out = Vec::new();
    for line in passwd.lines() {
        let mut f: Vec<&str> = line.split(':').collect();
        if f.len() >= 7 && f[0] == login {
            f[4] = &gecos;
            out.push(f.join(":"));
        } else {
            out.push(line.to_string());
        }
    }
    if out.is_empty() {
        String::new()
    } else {
        format!("{}\n", out.join("\n"))
    }
}

/// Updates only the GECOS field (column 4) for `uid` in `/etc/passwd` text.
pub fn rewrite_passwd_gecos_by_uid(passwd: &str, uid: u32, display_name: &str) -> String {
    let gecos = clean_gecos(display_name);
    let uid_str = uid.to_string();
    let mut out = Vec::new();
    for line in passwd.lines() {
        let mut f: Vec<&str> = line.split(':').collect();
        if f.len() >= 7 && f[2] == uid_str {
            f[4] = &gecos;
            out.push(f.join(":"));
        } else {
            out.push(line.to_string());
        }
    }
    if out.is_empty() {
        String::new()
    } else {
        format!("{}\n", out.join("\n"))
    }
}

/// Extracts `key = "value"` from simple top-level TOML text (such as `favor-install.toml`).
fn read_install_key(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            break;
        }
        let Some(rest) = t.strip_prefix(key).and_then(|r| r.trim_start().strip_prefix('=')) else {
            continue;
        };
        let v = rest.trim().trim_matches('"').trim();
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    None
}

/// Determines the primary (uid 1000) Linux login from `/etc/passwd` text and `favor-install.toml`'s `user`.
pub fn primary_login_from(passwd: &str, install_user: Option<&str>) -> String {
    if let Some(entry) = parse_passwd(passwd).into_iter().find(|e| e.uid == crate::SESSION_UID) {
        return entry.login;
    }
    if let Some(u) = install_user {
        let n = u.trim().to_lowercase();
        let ok = !n.is_empty()
            && n.len() <= 32
            && n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
            && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if ok && !matches!(n.as_str(), "root" | "user" | "messagebus") {
            return n;
        }
    }
    "user".to_string()
}

/// Linux login of the primary (installer) account on this system.
pub fn primary_login(root: &Path) -> String {
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let install = fs::read_to_string(root.join("system").join("favor-install.toml")).unwrap_or_default();
    let install_user = read_install_key(&install, "user");
    primary_login_from(&passwd, install_user.as_deref())
}

/// Sanitizes a single path component (login or folder name), returning empty when unsafe.
pub fn safe_path_component(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '\0'))
        .collect();
    let clean = clean.trim().to_string();
    if clean.is_empty() || clean == "." || clean == ".." {
        String::new()
    } else {
        clean
    }
}

/// Per-user still avatar path: `<favor_root>/users/<login>/avatar.png`.
pub fn user_avatar_path(root: &Path, login: &str) -> PathBuf {
    let safe = safe_path_component(login);
    let safe = if safe.is_empty() { "user".to_string() } else { safe };
    root.join("users").join(safe).join("avatar.png")
}

/// Legacy single-user avatar path (`<favor_root>/system/avatar.png`), kept for primary-user compatibility.
pub fn legacy_avatar_path(root: &Path) -> PathBuf {
    root.join("system").join("avatar.png")
}

/// Resolves the still avatar file for a user.
///
/// `login == None` means the primary (installer) account, which also falls back to the legacy
/// `<favor_root>/system/avatar.png`. Added users (`Some(login)`) never fall back to `system/avatar.png`
/// so the primary user's picture does not leak onto other accounts.
pub fn resolve_avatar_path(
    root: &Path,
    login: Option<&str>,
    display_name: &str,
    account_avatar: Option<&str>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(av) = account_avatar.map(str::trim).filter(|s| !s.is_empty()) {
        let p = Path::new(av);
        candidates.push(if p.is_absolute() { p.to_path_buf() } else { root.join(p) });
    }
    match login {
        Some(l) if !l.trim().is_empty() => {
            candidates.push(user_avatar_path(root, l));
        }
        _ => {
            candidates.push(user_avatar_path(root, &primary_login(root)));
            candidates.push(legacy_avatar_path(root));
        }
    }
    if let Some(h) = home {
        candidates.push(h.join(".face"));
        candidates.push(h.join("avatar.png"));
    }
    let dir = safe_path_component(display_name);
    if !dir.is_empty() {
        let user_dir = root.join("drive_c").join("Users").join(dir);
        candidates.push(user_dir.join(".face"));
        candidates.push(user_dir.join("avatar.png"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Account metadata used by the pure deletion policy [`can_delete_user`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSummary {
    pub login: String,
    pub uid: u32,
    pub admin: bool,
    pub is_primary: bool,
}

/// Why a user account cannot be deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteBlockReason {
    NotAuthorized,
    NotFound,
    CannotDeleteSelf,
    CannotDeletePrimary,
    CannotDeleteLastAdmin,
}

/// Builds the combined list of desktop users from `/etc/passwd`, `/etc/group`, and `users.toml`.
pub fn users_from_system(
    passwd: &str,
    group: &str,
    extras: &[Account],
    primary_login: &str,
) -> Vec<UserSummary> {
    let admin_members = parse_group_members(group, &["wheel", "sudo"]);
    let passwd_entries = parse_passwd(passwd);
    let mut out = Vec::new();

    // Primary (installer) account: uid 1000.
    let primary = passwd_entries
        .iter()
        .find(|e| e.uid == crate::SESSION_UID)
        .map(|e| e.login.clone())
        .unwrap_or_else(|| primary_login.to_string());
    out.push(UserSummary {
        login: primary.clone(),
        uid: crate::SESSION_UID,
        admin: true,
        is_primary: true,
    });

    for a in extras {
        if a.login == primary {
            continue;
        }
        let in_admin_group = admin_members.iter().any(|m| m == &a.login);
        out.push(UserSummary {
            login: a.login.clone(),
            uid: a.uid,
            admin: a.admin || in_admin_group,
            is_primary: false,
        });
    }

    // Include any non-system `/etc/passwd` accounts (uid 1001..60000) not already listed.
    for e in passwd_entries {
        if (1001..60000).contains(&e.uid) && !out.iter().any(|u| u.login == e.login) {
            let is_admin = admin_members.iter().any(|m| m == &e.login);
            out.push(UserSummary {
                login: e.login,
                uid: e.uid,
                admin: is_admin,
                is_primary: false,
            });
        }
    }

    out
}

/// Pure policy deciding whether `actor_login` may delete `target_login`.
pub fn can_delete_user(
    users: &[UserSummary],
    actor_login: &str,
    actor_is_admin: bool,
    target_login: &str,
) -> Result<(), DeleteBlockReason> {
    if !actor_is_admin {
        return Err(DeleteBlockReason::NotAuthorized);
    }
    let Some(target) = users.iter().find(|u| u.login == target_login) else {
        return Err(DeleteBlockReason::NotFound);
    };
    if target.login == actor_login {
        return Err(DeleteBlockReason::CannotDeleteSelf);
    }
    let admin_count = users.iter().filter(|u| u.admin).count();
    if target.admin && admin_count <= 1 {
        return Err(DeleteBlockReason::CannotDeleteLastAdmin);
    }
    if target.is_primary {
        return Err(DeleteBlockReason::CannotDeletePrimary);
    }
    Ok(())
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
        let a = Account { login: "anna".into(), name: "Анна".into(), uid: 1001, home_dir: "Анна".into(), ..Default::default() };
        save(d.path(), &[a.clone()]).unwrap();
        assert_eq!(load(d.path()), vec![a.clone()]);
        assert_eq!(session_extra(d.path()), None);
        set_session_login(d.path(), Some("anna")).unwrap();
        assert_eq!(session_extra(d.path()), Some(a));
        set_session_login(d.path(), None).unwrap();
        assert_eq!(session_login(d.path()), None);
    }

    #[test]
    fn parses_passwd_and_groups_and_rewrites_gecos() {
        let passwd = "\
# comment
root:x:0:0:root:/root:/usr/bin/bash
alex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash
anna:x:1001:1001:Анна:/home/Анна:/usr/bin/bash
broken:line
";
        let entries = parse_passwd(passwd);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].login, "alex");
        assert_eq!(entries[1].uid, 1000);
        assert_eq!(entries[1].gecos, "Alex");
        assert_eq!(entries[1].home, "/home/Alex");
        assert_eq!(entries[2].login, "anna");
        assert_eq!(entries[2].uid, 1001);

        let group = "\
root:x:0:
wheel:x:10:alex,anna
sudo:x:27:alex,bob
video:x:44:alex,anna,bob
";
        assert_eq!(parse_group_members(group, &["wheel", "sudo"]), vec!["alex", "anna", "bob"]);
        assert_eq!(primary_login_from(passwd, Some("Fallback")), "alex");
        assert_eq!(primary_login_from("", Some("Sotiomake")), "sotiomake");
        assert_eq!(primary_login_from("", Some("Анна")), "user");

        let renamed = rewrite_passwd_gecos(passwd, "anna", "Анна:Смирнова\n");
        assert!(renamed.contains("anna:x:1001:1001:АннаСмирнова:/home/Анна:/usr/bin/bash"));
        assert!(renamed.contains("alex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash"));

        let renamed_primary = rewrite_passwd_gecos_by_uid(passwd, 1000, "Александр");
        assert!(renamed_primary.contains("alex:x:1000:1000:Александр:/home/Alex:/usr/bin/bash"));
    }

    #[test]
    fn deletion_policy_blocks_self_primary_non_admin_and_last_admin() {
        let passwd = "\
root:x:0:0:root:/root:/usr/bin/bash
alex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash
anna:x:1001:1001:Анна:/home/Анна:/usr/bin/bash
ivan:x:1002:1002:Иван:/home/Иван:/usr/bin/bash
";
        let group = "wheel:x:10:alex,anna\n";
        let extras = vec![
            Account { login: "anna".into(), name: "Анна".into(), uid: 1001, admin: true, ..Default::default() },
            Account { login: "ivan".into(), name: "Иван".into(), uid: 1002, admin: false, ..Default::default() },
        ];
        let list = users_from_system(passwd, group, &extras, "alex");
        assert_eq!(list.len(), 3);

        // Primary admin can delete both an extra standard user and an extra admin (2 admins exist).
        assert_eq!(can_delete_user(&list, "alex", true, "ivan"), Ok(()));
        assert_eq!(can_delete_user(&list, "alex", true, "anna"), Ok(()));
        // Cannot delete self.
        assert_eq!(can_delete_user(&list, "alex", true, "alex"), Err(DeleteBlockReason::CannotDeleteSelf));
        // Standard user cannot delete anyone.
        assert_eq!(can_delete_user(&list, "ivan", false, "anna"), Err(DeleteBlockReason::NotAuthorized));
        // Added admin cannot delete primary system account.
        assert_eq!(can_delete_user(&list, "anna", true, "alex"), Err(DeleteBlockReason::CannotDeletePrimary));
        // Added admin can delete another non-primary user.
        assert_eq!(can_delete_user(&list, "anna", true, "ivan"), Ok(()));
        // Missing user -> NotFound.
        assert_eq!(can_delete_user(&list, "alex", true, "ghost"), Err(DeleteBlockReason::NotFound));

        // Last admin protection (synthetic case where target is the sole admin).
        let single_admin = vec![
            UserSummary { login: "boss".into(), uid: 1001, admin: true, is_primary: false },
            UserSummary { login: "guest".into(), uid: 1002, admin: false, is_primary: false },
        ];
        assert_eq!(
            can_delete_user(&single_admin, "guest", true, "boss"),
            Err(DeleteBlockReason::CannotDeleteLastAdmin)
        );
    }

    #[test]
    fn per_user_avatar_resolution_and_legacy_fallback() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::create_dir_all(root.join("system")).unwrap();
        fs::write(legacy_avatar_path(root), b"legacy").unwrap();

        // Primary user falls back to legacy system/avatar.png.
        assert_eq!(
            resolve_avatar_path(root, None, "Alex", None, None),
            Some(legacy_avatar_path(root))
        );
        // Added user does NOT inherit legacy system/avatar.png.
        assert_eq!(resolve_avatar_path(root, Some("anna"), "Анна", None, None), None);

        // Added user's own avatar under users/<login>/avatar.png is resolved.
        let anna_av = user_avatar_path(root, "anna");
        fs::create_dir_all(anna_av.parent().unwrap()).unwrap();
        fs::write(&anna_av, b"anna-png").unwrap();
        assert_eq!(
            resolve_avatar_path(root, Some("anna"), "Анна", None, None),
            Some(anna_av)
        );

        // ~/.face works too.
        let home = root.join("drive_c/Users/Ivan");
        fs::create_dir_all(&home).unwrap();
        let face = home.join(".face");
        fs::write(&face, b"face").unwrap();
        assert_eq!(
            resolve_avatar_path(root, Some("ivan"), "Иван", None, Some(&home)),
            Some(face)
        );
    }
}
