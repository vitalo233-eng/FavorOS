//! «Users» page: the administrator account created by the installer.
//! The account lives in `<root>/system/winos-install.toml` (name, host name, password hashes)
//! and is applied to `/etc/passwd` + `/etc/shadow` by `winos-init` at boot; we update both the
//! file and the running system so a new password works immediately (lock screen, console, SSH).

use crate::SettingsWindow;
use slint::ComponentHandle;
use std::fs;
use std::path::{Path, PathBuf};
use wili_install::auth;

/// Minutes offered on the page (last = never).
pub const MINUTES: [u32; 5] = [1, 5, 10, 30, 0];

fn install_toml(root: &Path) -> PathBuf {
    root.join("system").join("winos-install.toml")
}

/// Reads `key = "value"` from the installer file.
pub fn read_key(content: &str, key: &str) -> Option<String> {
    content.lines().find_map(|l| {
        let rest = l.trim().strip_prefix(key)?.trim_start().strip_prefix('=')?;
        Some(rest.trim().trim_matches('"').to_string())
    })
}

/// Sets (or appends) `key = "value"` keeping every other line untouched.
pub fn set_key(content: &str, key: &str, value: &str) -> String {
    let line = format!("{key} = \"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""));
    let mut found = false;
    let mut out: Vec<String> = content
        .lines()
        .map(|l| {
            let t = l.trim_start();
            if t.strip_prefix(key).is_some_and(|r| r.trim_start().starts_with('=')) {
                found = true;
                line.clone()
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        out.push(line);
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// Replaces the password field of `names` in shadow text; adds missing entries.
pub fn update_shadow(shadow: &str, names: &[String], hash: &str) -> String {
    let mut seen = Vec::new();
    let mut out: Vec<String> = shadow
        .lines()
        .map(|l| {
            let mut parts: Vec<&str> = l.split(':').collect();
            if parts.len() > 1 && names.iter().any(|n| n == parts[0]) {
                seen.push(parts[0].to_string());
                parts[1] = hash;
            }
            parts.join(":")
        })
        .collect();
    for n in names {
        if !seen.contains(n) {
            out.push(format!("{n}:{hash}:19000:0:99999:7:::"));
        }
    }
    format!("{}\n", out.join("\n"))
}

/// Result codes understood by the page (see `password-status`).
#[derive(Debug, PartialEq, Eq)]
pub enum PasswordChange {
    Changed,
    Removed,
    WrongOld,
    TooShort,
    Mismatch,
}

/// Validates a password change against the stored hash. Returns the new web/lock hash and the
/// Linux crypt hash on success (both empty when the password is removed).
pub fn check_change(stored: &str, old: &str, new: &str, repeat: &str) -> Result<PasswordChange, PasswordChange> {
    if !stored.trim().is_empty() && !auth::verify_password(old, stored) {
        return Err(PasswordChange::WrongOld);
    }
    if new != repeat {
        return Err(PasswordChange::Mismatch);
    }
    if new.is_empty() {
        return Ok(PasswordChange::Removed);
    }
    if new.chars().count() < 4 {
        return Err(PasswordChange::TooShort);
    }
    Ok(PasswordChange::Changed)
}

fn status_code(p: &PasswordChange) -> i32 {
    match p {
        PasswordChange::Changed => 1,
        PasswordChange::WrongOld => 2,
        PasswordChange::TooShort => 3,
        PasswordChange::Mismatch => 4,
        PasswordChange::Removed => 5,
    }
}

fn apply_password(root: &Path, new: &str) -> Result<bool, String> {
    let path = install_toml(root);
    let content = fs::read_to_string(&path).unwrap_or_default();
    let (hash, crypt) = if new.is_empty() {
        (String::new(), String::new())
    } else {
        (auth::hash_password(new), auth::linux_crypt(new).unwrap_or_default())
    };
    let content = set_key(&content, "password_hash", &hash);
    let content = set_key(&content, "linux_password_hash", &crypt);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    fs::write(&path, content).map_err(|e| e.to_string())?;
    // Running system: root, "user" and the login alias get the same hash ("*" = no password
    // sign-in; SSH keys keep working).
    if Path::new("/etc/shadow").exists() {
        let user = read_key(&fs::read_to_string(&path).unwrap_or_default(), "user").unwrap_or_default();
        let mut names = vec!["root".to_string(), "user".to_string()];
        names.extend(winos_login_name(&user));
        let shadow = fs::read_to_string("/etc/shadow").unwrap_or_default();
        let linux = if crypt.is_empty() { "*" } else { crypt.as_str() };
        fs::write("/etc/shadow", update_shadow(&shadow, &names, linux)).map_err(|e| e.to_string())?;
    }
    Ok(!hash.is_empty())
}

/// Same rule as `winos_sysroot::accounts::login_name`.
fn winos_login_name(user_name: &str) -> Option<String> {
    let n: String = user_name.trim().to_lowercase();
    let ok = !n.is_empty()
        && n.len() <= 32
        && n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    (ok && !matches!(n.as_str(), "root" | "user" | "messagebus")).then_some(n)
}

fn minutes_index(m: u32) -> i32 {
    MINUTES.iter().position(|x| *x == m).unwrap_or(1) as i32
}

pub fn load(ui: &SettingsWindow, root: &Path, s: &wili_config::Settings) {
    let content = fs::read_to_string(install_toml(root)).unwrap_or_default();
    let user = read_key(&content, "user").filter(|u| !u.is_empty()).unwrap_or_else(|| s.session.user_name.clone());
    ui.set_user_name(user.into());
    let host = read_key(&content, "hostname")
        .filter(|h| !h.is_empty())
        .or_else(|| fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|h| h.trim().to_string()))
        .unwrap_or_default();
    ui.set_hostname(host.into());
    ui.set_has_password(read_key(&content, "password_hash").is_some_and(|h| !h.is_empty()));
    ui.set_auto_login(s.session.auto_login);
    ui.set_lock_after(minutes_index(s.session.lock_after_min));
    ui.set_screen_off(minutes_index(s.session.screen_off_min));
}

pub fn store(ui: &SettingsWindow, s: &mut wili_config::Settings) {
    s.session.auto_login = ui.get_auto_login();
    s.session.lock_after_min = MINUTES[ui.get_lock_after().clamp(0, 4) as usize];
    s.session.screen_off_min = MINUTES[ui.get_screen_off().clamp(0, 4) as usize];
}

pub fn wire(ui: &SettingsWindow, root: &Path) {
    let weak = ui.as_weak();
    let r = root.to_path_buf();
    ui.on_save_names(move || {
        let Some(ui) = weak.upgrade() else { return };
        let path = install_toml(&r);
        let content = fs::read_to_string(&path).unwrap_or_default();
        let name = ui.get_user_name().trim().to_string();
        let host: String = ui
            .get_hostname()
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(63)
            .collect();
        ui.set_hostname(host.as_str().into());
        let mut content = content;
        if !name.is_empty() {
            content = set_key(&content, "user", &name);
        }
        if !host.is_empty() {
            content = set_key(&content, "hostname", &host);
            let _ = fs::write("/proc/sys/kernel/hostname", &host);
        }
        let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new("/")));
        let _ = fs::write(&path, content);
        let mut s = wili_config::Settings::load(&r);
        if !name.is_empty() {
            s.session.user_name = name;
            let _ = s.save(&r);
        }
        ui.invoke_changed();
    });

    let weak = ui.as_weak();
    let r = root.to_path_buf();
    ui.on_change_password(move || {
        let Some(ui) = weak.upgrade() else { return };
        let stored = read_key(&fs::read_to_string(install_toml(&r)).unwrap_or_default(), "password_hash").unwrap_or_default();
        let (old, new, rep) = (ui.get_old_password(), ui.get_new_password(), ui.get_new_password2());
        match check_change(&stored, &old, &new, &rep) {
            Ok(kind) => match apply_password(&r, &new) {
                Ok(has) => {
                    ui.set_password_status(status_code(&kind));
                    ui.set_has_password(has);
                    ui.set_old_password("".into());
                    ui.set_new_password("".into());
                    ui.set_new_password2("".into());
                }
                Err(e) => {
                    ui.set_password_status(6);
                    ui.set_password_detail(e.into());
                }
            },
            Err(kind) => ui.set_password_status(status_code(&kind)),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_replaced_or_appended() {
        let src = "user = \"Alex\"\nhostname = \"pc\"\n# note\n";
        let s = set_key(src, "hostname", "WiLi-PC");
        assert!(s.contains("hostname = \"WiLi-PC\"") && s.contains("# note") && s.contains("user = \"Alex\""));
        let s = set_key(&s, "password_hash", "x");
        assert_eq!(read_key(&s, "password_hash").as_deref(), Some("x"));
        assert_eq!(read_key(&s, "user").as_deref(), Some("Alex"));
        // A key that is only a prefix of another key is not matched.
        let s = set_key("user_name = \"a\"\n", "user", "b");
        assert!(s.contains("user_name = \"a\"") && s.contains("user = \"b\""));
    }

    #[test]
    fn shadow_update() {
        let sh = "root:old:1:0:99999:7:::\nmessagebus:!:1::::::\n";
        let out = update_shadow(sh, &["root".into(), "alex".into()], "$6$new");
        assert!(out.contains("root:$6$new:1:0:99999:7:::"));
        assert!(out.contains("messagebus:!:1::::::"));
        assert!(out.contains("alex:$6$new:19000:0:99999:7:::"));
    }

    #[test]
    fn password_rules() {
        let stored = auth::hash_password_with_salt("1234", "00ff");
        assert_eq!(check_change(&stored, "bad", "abcd", "abcd"), Err(PasswordChange::WrongOld));
        assert_eq!(check_change(&stored, "1234", "abcd", "abce"), Err(PasswordChange::Mismatch));
        assert_eq!(check_change(&stored, "1234", "abc", "abc"), Err(PasswordChange::TooShort));
        assert_eq!(check_change(&stored, "1234", "abcd", "abcd"), Ok(PasswordChange::Changed));
        assert_eq!(check_change(&stored, "1234", "", ""), Ok(PasswordChange::Removed));
        assert_eq!(check_change("", "", "abcd", "abcd"), Ok(PasswordChange::Changed));
    }
}
