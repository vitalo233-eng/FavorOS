//! Running programs as the administrator (root): who may, and what is asked first.
//!
//! The shell and Files run as root and start ordinary programs as the desktop user. "Run as
//! administrator" skips that drop — after `favor-admin` has checked this policy and, by default,
//! asked the person to confirm with their password. Every person has their own entry.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One person's entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPolicy {
    /// May run programs as the administrator. Unset = administrators may, others may not.
    pub allowed: Option<bool>,
    /// Show the confirmation window before the program starts.
    pub confirm: bool,
    /// Ask for the person's password in that window.
    pub ask_password: bool,
}

impl Default for UserPolicy {
    fn default() -> Self {
        Self { allowed: None, confirm: true, ask_password: true }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdminPolicy {
    /// By Linux login.
    pub users: BTreeMap<String, UserPolicy>,
}

/// What happens when a person asks to run a program as the administrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// This person may not: a message says so.
    Denied,
    /// The program starts at once.
    Run,
    /// A window asks first; `password`: with the person's password.
    Ask { password: bool },
}

pub fn path(root: &Path) -> PathBuf {
    root.join("system").join("admin-policy.toml")
}

impl AdminPolicy {
    pub fn load(root: &Path) -> Self {
        fs::read_to_string(path(root)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let p = path(root);
        if let Some(dir) = p.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        // Written whole and only readable by root: it decides who becomes root.
        let tmp = p.with_extension("toml.tmp");
        fs::write(&tmp, text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(tmp, p)
    }

    pub fn user(&self, login: &str) -> UserPolicy {
        self.users.get(login).cloned().unwrap_or_default()
    }

    pub fn set_user(&mut self, login: &str, policy: UserPolicy) {
        if policy == UserPolicy::default() {
            self.users.remove(login);
        } else {
            self.users.insert(login.to_string(), policy);
        }
    }
}

impl UserPolicy {
    pub fn is_allowed(&self, is_admin: bool) -> bool {
        self.allowed.unwrap_or(is_admin)
    }

    /// `is_admin`: the person is an administrator of the computer. `has_password`: they have a
    /// password to ask for (a person without one can only be asked to confirm).
    pub fn decide(&self, is_admin: bool, has_password: bool) -> Decision {
        if !self.is_allowed(is_admin) {
            return Decision::Denied;
        }
        let password = self.ask_password && has_password;
        if self.confirm || password {
            Decision::Ask { password }
        } else {
            Decision::Run
        }
    }
}

/// A program the item is not offered for: Windows programs already have Windows administrator
/// rights inside their prefix (and Wine as root would take the prefix's files away from the
/// person), Flatpak refuses to run as root.
pub fn offered_for(argv: &[String]) -> bool {
    let Some(first) = argv.first() else { return false };
    let name = Path::new(first).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if matches!(name.as_str(), "favor-win" | "flatpak" | "favor-admin") {
        return false;
    }
    let ext = Path::new(first).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    !matches!(ext.as_str(), "exe" | "msi" | "bat" | "cmd" | "lnk" | "com" | "scr")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn administrators_are_asked_for_the_password_by_default() {
        let p = UserPolicy::default();
        assert_eq!(p.decide(true, true), Decision::Ask { password: true });
        // No password to ask for: confirmation only.
        assert_eq!(p.decide(true, false), Decision::Ask { password: false });
        assert_eq!(p.decide(false, true), Decision::Denied);
    }

    #[test]
    fn each_switch_does_its_own_thing() {
        let p = UserPolicy { allowed: Some(true), ..Default::default() };
        assert_eq!(p.decide(false, true), Decision::Ask { password: true });
        let p = UserPolicy { allowed: Some(false), ..Default::default() };
        assert_eq!(p.decide(true, true), Decision::Denied);
        let p = UserPolicy { ask_password: false, ..Default::default() };
        assert_eq!(p.decide(true, true), Decision::Ask { password: false });
        // Confirmation off, password on: the window still asks for the password.
        let p = UserPolicy { confirm: false, ..Default::default() };
        assert_eq!(p.decide(true, true), Decision::Ask { password: true });
        assert_eq!(p.decide(true, false), Decision::Run);
        let p = UserPolicy { confirm: false, ask_password: false, ..Default::default() };
        assert_eq!(p.decide(true, true), Decision::Run);
        assert_eq!(p.decide(false, true), Decision::Denied);
    }

    #[test]
    fn policy_is_kept_per_person() {
        let t = tempfile::tempdir().unwrap();
        let mut pol = AdminPolicy::load(t.path());
        assert_eq!(pol.user("anna"), UserPolicy::default());
        pol.set_user("anna", UserPolicy { allowed: Some(true), confirm: true, ask_password: false });
        pol.set_user("ivan", UserPolicy::default());
        pol.save(t.path()).unwrap();
        let back = AdminPolicy::load(t.path());
        assert_eq!(back.user("anna").allowed, Some(true));
        assert!(!back.user("anna").ask_password);
        assert!(!back.users.contains_key("ivan"));
        assert_eq!(back.user("boris"), UserPolicy::default());
    }

    #[test]
    fn not_offered_for_windows_and_flatpak_programs() {
        let v = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        assert!(offered_for(&v(&["gparted"])));
        assert!(offered_for(&v(&["/home/a/tool.AppImage"])));
        assert!(!offered_for(&v(&["favor-win", "/g/game.exe"])));
        assert!(!offered_for(&v(&["/usr/bin/flatpak", "run", "org.x"])));
        assert!(!offered_for(&v(&["/g/setup.EXE"])));
        assert!(!offered_for(&v(&[])));
    }
}
