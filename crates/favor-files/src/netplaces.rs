//! Network places storage & state helpers for FavorOS Files:
//! - Virtual location `LOC_OTHER_LOCATIONS` ("network://other")
//! - Recent servers list (`~/.local/share/favor-files/recent-servers`, up to 10 password-free addresses)
//! - Password storage matching Nautilus modes:
//!   - Forget immediately
//!   - Remember until logout (in-process RAM only)
//!   - Remember forever (`~/.local/share/favor-files/net-passwords`, mode `0600`, obscured via `rclone obscure`)

use favor_sys::netplaces::{self, Mounted};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const LOC_OTHER_LOCATIONS: &str = "network://other";
pub const MAX_RECENT_SERVERS: usize = 10;

/// Password persistence choice (matches GNOME Files / Nautilus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RememberMode {
    Forget = 0,
    Session = 1,
    Forever = 2,
}

impl RememberMode {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => RememberMode::Session,
            2 => RememberMode::Forever,
            _ => RememberMode::Forget,
        }
    }

    pub fn to_index(self) -> i32 {
        self as i32
    }
}

/// Stored credential value (plaintext only in session RAM; obscured on disk).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredPassword {
    Empty,
    Plain(String),
    Obscured(String),
}

impl StoredPassword {
    pub fn is_empty(&self) -> bool {
        match self {
            StoredPassword::Empty => true,
            StoredPassword::Plain(s) | StoredPassword::Obscured(s) => s.is_empty(),
        }
    }
}

/// Credential record associated with a canonical server address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCred {
    pub user: String,
    pub domain: String,
    pub anonymous: bool,
    pub password: StoredPassword,
    pub mode: RememberMode,
}

/// Resolves the per-user data directory (`~/.local/share/favor-files`).
pub fn default_data_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("favor-files");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".local/share/favor-files");
        }
    }
    std::env::temp_dir().join("favor-files")
}

/// Resolves the user runtime directory (`$XDG_RUNTIME_DIR` or `/run/user/<uid>`).
pub fn default_runtime_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg);
        }
    }
    // SAFETY: getuid() is always safe and returns the current process's real UID.
    let uid = unsafe { libc::getuid() };
    let candidate = PathBuf::from(format!("/run/user/{uid}"));
    if candidate.is_dir() {
        candidate
    } else {
        std::env::temp_dir().join(format!("favor-runtime-{uid}"))
    }
}

pub fn recent_servers_path(data_dir: &Path) -> PathBuf {
    data_dir.join("recent-servers")
}

pub fn net_passwords_path(data_dir: &Path) -> PathBuf {
    data_dir.join("net-passwords")
}

/// Reads currently mounted `fuse.rclone` shares under `<runtime_dir>/favor-net`.
pub fn list_mounted_now(runtime_dir: &Path) -> Vec<Mounted> {
    let proc_mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    netplaces::list_mounted(&proc_mounts, runtime_dir)
}

/// Loads up to [`MAX_RECENT_SERVERS`] recent server addresses (without passwords).
pub fn load_recent_servers(data_dir: &Path) -> Vec<String> {
    let path = recent_servers_path(data_dir);
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
        if out.len() >= MAX_RECENT_SERVERS {
            break;
        }
    }
    out
}

/// Persists the recent server list (most recent first, max 10).
pub fn save_recent_servers(data_dir: &Path, servers: &[String]) -> std::io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let path = recent_servers_path(data_dir);
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    for addr in servers.iter().take(MAX_RECENT_SERVERS) {
        let clean = addr.replace(['\r', '\n'], "");
        if !clean.is_empty() {
            writeln!(f, "{clean}")?;
        }
    }
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(())
}

/// Adds or promotes an address in the recent server list and saves it.
pub fn record_recent_server(data_dir: &Path, list: &mut Vec<String>, address: &str) {
    let clean = address.trim().to_string();
    if clean.is_empty() {
        return;
    }
    list.retain(|a| a != &clean);
    list.insert(0, clean);
    list.truncate(MAX_RECENT_SERVERS);
    let _ = save_recent_servers(data_dir, list);
}

/// Removes an address from the recent server list and saves it.
pub fn remove_recent_server(data_dir: &Path, list: &mut Vec<String>, address: &str) {
    let before = list.len();
    list.retain(|a| a != address);
    if list.len() != before {
        let _ = save_recent_servers(data_dir, list);
    }
}

/// Manages session (in-memory) and permanent (`0600` obscured file) server credentials.
pub struct PasswordStore {
    data_dir: PathBuf,
    session: HashMap<String, SavedCred>,
    forever: HashMap<String, SavedCred>,
}

impl PasswordStore {
    pub fn load(data_dir: PathBuf) -> Self {
        let forever = load_forever_passwords(&data_dir);
        Self {
            data_dir,
            session: HashMap::new(),
            forever,
        }
    }

    pub fn get(&self, address: &str) -> Option<&SavedCred> {
        self.session.get(address).or_else(|| self.forever.get(address))
    }

    pub fn has_saved(&self, address: &str) -> bool {
        self.get(address).is_some()
    }

    /// Saves or forgets credentials according to `mode`.
    /// For [`RememberMode::Forever`], `obscured_password` should be produced by `rclone obscure -`.
    pub fn apply(
        &mut self,
        address: &str,
        user: &str,
        domain: &str,
        anonymous: bool,
        plain_password: Option<&str>,
        obscured_password: Option<&str>,
        mode: RememberMode,
    ) {
        match mode {
            RememberMode::Forget => {
                self.session.remove(address);
                if self.forever.remove(address).is_some() {
                    let _ = save_forever_passwords(&self.data_dir, &self.forever);
                }
            }
            RememberMode::Session => {
                let password = if anonymous {
                    StoredPassword::Empty
                } else if let Some(p) = plain_password.filter(|s| !s.is_empty()) {
                    StoredPassword::Plain(p.to_string())
                } else if let Some(o) = obscured_password.filter(|s| !s.is_empty()) {
                    StoredPassword::Obscured(o.to_string())
                } else {
                    StoredPassword::Empty
                };
                self.session.insert(
                    address.to_string(),
                    SavedCred {
                        user: user.to_string(),
                        domain: domain.to_string(),
                        anonymous,
                        password,
                        mode: RememberMode::Session,
                    },
                );
                if self.forever.remove(address).is_some() {
                    let _ = save_forever_passwords(&self.data_dir, &self.forever);
                }
            }
            RememberMode::Forever => {
                let password = if anonymous {
                    StoredPassword::Empty
                } else if let Some(o) = obscured_password.filter(|s| !s.is_empty()) {
                    StoredPassword::Obscured(o.to_string())
                } else {
                    StoredPassword::Empty
                };
                self.session.remove(address);
                self.forever.insert(
                    address.to_string(),
                    SavedCred {
                        user: user.to_string(),
                        domain: domain.to_string(),
                        anonymous,
                        password,
                        mode: RememberMode::Forever,
                    },
                );
                let _ = save_forever_passwords(&self.data_dir, &self.forever);
            }
        }
    }

    pub fn remove(&mut self, address: &str) {
        self.session.remove(address);
        if self.forever.remove(address).is_some() {
            let _ = save_forever_passwords(&self.data_dir, &self.forever);
        }
    }
}

fn sanitize_field(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn load_forever_passwords(data_dir: &Path) -> HashMap<String, SavedCred> {
    let mut map = HashMap::new();
    let path = net_passwords_path(data_dir);
    let Ok(text) = fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = line.split('\t');
        let (Some(addr), Some(user), Some(domain), Some(anon), Some(obscured)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let addr = addr.trim();
        if addr.is_empty() {
            continue;
        }
        let anonymous = anon.trim() == "1" || anon.trim().eq_ignore_ascii_case("true");
        let obs = obscured.trim();
        let password = if obs.is_empty() || anonymous {
            StoredPassword::Empty
        } else {
            StoredPassword::Obscured(obs.to_string())
        };
        map.insert(
            addr.to_string(),
            SavedCred {
                user: user.to_string(),
                domain: domain.to_string(),
                anonymous,
                password,
                mode: RememberMode::Forever,
            },
        );
    }
    map
}

fn save_forever_passwords(
    data_dir: &Path,
    map: &HashMap<String, SavedCred>,
) -> std::io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let _ = fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700));
    let path = net_passwords_path(data_dir);
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();

    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    writeln!(f, "# FavorOS Files network passwords (rclone obscured, mode 0600)")?;
    for addr in keys {
        let Some(cred) = map.get(addr) else { continue };
        let obs = match &cred.password {
            StoredPassword::Obscured(s) => s.as_str(),
            _ => "",
        };
        writeln!(
            f,
            "{}\t{}\t{}\t{}\t{}",
            sanitize_field(addr),
            sanitize_field(&cred.user),
            sanitize_field(&cred.domain),
            if cred.anonymous { "1" } else { "0" },
            sanitize_field(obs)
        )?;
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Extracts a short protocol badge (`SFTP`, `SMB`, `FTP`, `FTPS`, `WebDAV`) from an address string.
pub fn scheme_badge(address: &str) -> &'static str {
    netplaces::parse_address(address)
        .map(|a| a.scheme.badge())
        .unwrap_or("NET")
}

/// Extracts the scheme key (`sftp`, `smb`, `ftp`, `ftps`, `dav`, `davs`) from an address string.
pub fn scheme_key(address: &str) -> &'static str {
    netplaces::parse_address(address)
        .map(|a| a.scheme.as_str())
        .unwrap_or("sftp")
}

/// Formats a nice title for a recent server address string.
pub fn display_title_for_address(address: &str) -> String {
    netplaces::parse_address(address)
        .map(|a| a.title())
        .unwrap_or_else(|_| address.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_servers_dedups_and_caps_at_ten() {
        let tmp = std::env::temp_dir().join(format!("favor-net-recent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let mut list = load_recent_servers(&tmp);
        assert!(list.is_empty());

        for i in 0..12 {
            record_recent_server(&tmp, &mut list, &format!("sftp://host{i}.local/data"));
        }
        assert_eq!(list.len(), 10);
        assert_eq!(list[0], "sftp://host11.local/data");
        assert_eq!(list[9], "sftp://host2.local/data");

        // Re-recording moves existing item to the front.
        record_recent_server(&tmp, &mut list, "sftp://host5.local/data");
        assert_eq!(list.len(), 10);
        assert_eq!(list[0], "sftp://host5.local/data");

        let reloaded = load_recent_servers(&tmp);
        assert_eq!(reloaded, list);

        remove_recent_server(&tmp, &mut list, "sftp://host5.local/data");
        assert_eq!(list.len(), 9);
        assert_eq!(load_recent_servers(&tmp), list);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn password_store_respects_modes_and_0600_permissions() {
        let tmp = std::env::temp_dir().join(format!("favor-net-pass-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let mut store = PasswordStore::load(tmp.clone());

        // Session mode stays in memory only.
        store.apply(
            "sftp://alice@srv1/home",
            "alice",
            "",
            false,
            Some("secret1"),
            None,
            RememberMode::Session,
        );
        assert!(store.has_saved("sftp://alice@srv1/home"));
        assert!(!net_passwords_path(&tmp).exists());

        // Forever mode persists obscured password with 0600 permissions.
        store.apply(
            "smb://nas.local/Media",
            "alex",
            "WORKGROUP",
            false,
            None,
            Some("OBSCURED_TOKEN"),
            RememberMode::Forever,
        );
        let pfile = net_passwords_path(&tmp);
        assert!(pfile.exists());
        let mode = fs::metadata(&pfile).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let reloaded = PasswordStore::load(tmp.clone());
        assert!(!reloaded.has_saved("sftp://alice@srv1/home"));
        let smb_cred = reloaded.get("smb://nas.local/Media").unwrap();
        assert_eq!(smb_cred.user, "alex");
        assert_eq!(smb_cred.domain, "WORKGROUP");
        assert_eq!(
            smb_cred.password,
            StoredPassword::Obscured("OBSCURED_TOKEN".into())
        );

        // Forget mode removes persisted entry.
        store.apply(
            "smb://nas.local/Media",
            "",
            "",
            false,
            None,
            None,
            RememberMode::Forget,
        );
        assert!(!PasswordStore::load(tmp.clone()).has_saved("smb://nas.local/Media"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
