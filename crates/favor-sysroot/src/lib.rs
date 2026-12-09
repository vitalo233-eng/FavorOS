//! Unified `C:\` system root manager for FavorOS.
//!
//! Replaces the traditional Wine "prefix per app" model with a single,
//! OS-managed Windows filesystem layout (`C:\Windows`, `C:\Program Files`,
//! `C:\Users`, etc.) backed by ext4/f2fs `casefold` when available and
//! case-insensitive path resolution as a universal fallback.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use thiserror::Error;

const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
const FS_IOC_SETFLAGS: libc::c_ulong = 0x4008_6602;
const FS_CASEFOLD_FL: libc::c_long = 0x4000_0000;

#[derive(Debug, Error)]
pub enum SysrootError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid Windows path: {0}")]
    InvalidWindowsPath(String),
    #[error("unknown drive letter: {0}:")]
    UnknownDrive(char),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SysrootStatus {
    pub root_dir: PathBuf,
    pub drive_c: PathBuf,
    pub shader_cache: PathBuf,
    pub runtime_dir: PathBuf,
    pub user_name: String,
    pub casefold_enabled: bool,
    pub drive_z_hidden: bool,
    pub mounted_drives: BTreeMap<char, PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartMenuEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_shortcut: bool,
    pub target_hint: Option<String>,
}

/// Represents the unified FavorOS system disk (`C:\`) and associated drive mappings.
#[derive(Debug, Clone)]
pub struct WinSysroot {
    root_dir: PathBuf,
    user_name: String,
    extra_drives: BTreeMap<char, PathBuf>,
}

impl WinSysroot {
    pub fn new(root_dir: impl Into<PathBuf>, user_name: impl Into<String>) -> Self {
        Self {
            root_dir: root_dir.into(),
            user_name: user_name.into(),
            extra_drives: BTreeMap::new(),
        }
    }

    /// Resolves the default FavorOS root directory (`FAVOR_ROOT` env var or `/var/lib/favoros` / `~/.local/share/favoros`).
    pub fn default_root() -> PathBuf {
        if let Ok(env) = std::env::var("FAVOR_ROOT") {
            if !env.trim().is_empty() {
                return PathBuf::from(env);
            }
        }
        if Path::new("/etc/favor-release").exists() {
            return PathBuf::from("/var/lib/favoros");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".local/share/favoros");
        }
        PathBuf::from("/var/lib/favoros")
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn drive_c(&self) -> PathBuf {
        self.root_dir.join("drive_c")
    }

    pub fn dosdevices_dir(&self) -> PathBuf {
        self.root_dir.join("dosdevices")
    }

    /// Wine prefix (WINEPREFIX): registry and settings of the desktop user. Wine only runs
    /// in a prefix its user owns, so it is a folder of its own (owned by the user), with
    /// `drive_c` and `dosdevices` pointing back at the shared C:\ and drive letters.
    pub fn wine_prefix(&self) -> PathBuf {
        self.root_dir.join("wineprefix")
    }

    /// Creates the prefix layout and moves the registry of an older install (prefix = root
    /// folder) into it. Returns the prefix path.
    pub fn ensure_wine_prefix(&self) -> std::io::Result<PathBuf> {
        let pfx = self.wine_prefix();
        fs::create_dir_all(&pfx)?;
        for (name, target) in [("drive_c", "../drive_c"), ("dosdevices", "../dosdevices")] {
            let link = pfx.join(name);
            if fs::symlink_metadata(&link).is_err() {
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, &link)?;
            }
        }
        for f in ["system.reg", "user.reg", "userdef.reg", ".update-timestamp"] {
            let old = self.root_dir.join(f);
            let new = pfx.join(f);
            if old.is_file() && !new.exists() {
                fs::rename(&old, &new)?;
            }
        }
        Ok(pfx)
    }

    pub fn shader_cache_dir(&self) -> PathBuf {
        self.root_dir.join("cache/shaders")
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.root_dir.join("runtime")
    }

    pub fn compat_db_path(&self) -> PathBuf {
        self.drive_c().join("Windows/FavorOS/compat-db.toml")
    }

    /// Registers an additional Windows drive letter (e.g. `D` -> `/mnt/usb`).
    pub fn register_drive(&mut self, letter: char, target: impl Into<PathBuf>) {
        let upper = letter.to_ascii_uppercase();
        if upper != 'C' && upper.is_ascii_alphabetic() {
            self.extra_drives.insert(upper, target.into());
        }
    }

    /// Initializes the unified `C:\` tree, attempts to enable Linux `casefold`,
    /// creates clean `dosdevices` links, and explicitly hides `Z:\`.
    pub fn initialize(&self) -> Result<SysrootStatus, SysrootError> {
        fs::create_dir_all(&self.root_dir)?;
        let drive_c = self.drive_c();
        let freshly_created = !drive_c.exists();
        fs::create_dir_all(&drive_c)?;

        // Attempt to enable ext4/f2fs casefold on an empty drive_c directory.
        if freshly_created {
            let _ = try_enable_casefold(&drive_c);
        }

        let user_base = format!("Users/{}", self.user_name);
        let required_dirs = [
            "Windows/System32",
            "Windows/SysWOW64",
            "Windows/Fonts",
            "Windows/Temp",
            "Windows/FavorOS",
            "Program Files",
            "Program Files (x86)",
            "ProgramData/Microsoft/Windows/Start Menu/Programs",
        ];
        for rel in required_dirs {
            fs::create_dir_all(drive_c.join(rel))?;
        }

        let user_dirs = [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Music",
            "Videos",
            "AppData/Local/Temp",
            "AppData/Roaming/Microsoft/Windows/Start Menu/Programs",
        ];
        for rel in user_dirs {
            fs::create_dir_all(drive_c.join(&user_base).join(rel))?;
        }

        fs::create_dir_all(self.shader_cache_dir())?;
        fs::create_dir_all(self.runtime_dir())?;

        // Configure dosdevices cleanly: C:\ -> ../drive_c, remove Z:\ so Linux `/` does not leak.
        let dos = self.dosdevices_dir();
        fs::create_dir_all(&dos)?;
        let c_link = dos.join("c:");
        if !c_link.exists() && fs::symlink_metadata(&c_link).is_err() {
            symlink("../drive_c", &c_link)?;
        }
        let z_link = dos.join("z:");
        if fs::symlink_metadata(&z_link).is_ok() {
            let _ = fs::remove_file(&z_link);
        }

        // Sync extra mounted drive symlinks (D:, E:, ...)
        for (&letter, target) in &self.extra_drives {
            let link_path = dos.join(format!("{}:", letter.to_ascii_lowercase()));
            if fs::symlink_metadata(&link_path).is_ok() {
                let _ = fs::remove_file(&link_path);
            }
            symlink(target, &link_path)?;
        }

        Ok(self.status())
    }

    pub fn status(&self) -> SysrootStatus {
        let drive_c = self.drive_c();
        let casefold_enabled = is_casefold_enabled(&drive_c);
        let drive_z_hidden = fs::symlink_metadata(self.dosdevices_dir().join("z:")).is_err();

        let mut mounted_drives = BTreeMap::new();
        mounted_drives.insert('C', drive_c.clone());
        for (&k, v) in &self.extra_drives {
            mounted_drives.insert(k, v.clone());
        }

        SysrootStatus {
            root_dir: self.root_dir.clone(),
            drive_c,
            shader_cache: self.shader_cache_dir(),
            runtime_dir: self.runtime_dir(),
            user_name: self.user_name.clone(),
            casefold_enabled,
            drive_z_hidden,
            mounted_drives,
        }
    }

    /// Translates a Windows path (`C:\Program Files\App\Data.PAK`) into a Linux path,
    /// resolving each path component case-insensitively on disk if needed.
    pub fn win_to_linux(&self, win_path: &str) -> Result<PathBuf, SysrootError> {
        let trimmed = win_path.trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
            return Err(SysrootError::InvalidWindowsPath(win_path.to_string()));
        }
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let base = if drive == 'C' {
            self.drive_c()
        } else {
            self.extra_drives
                .get(&drive)
                .cloned()
                .ok_or(SysrootError::UnknownDrive(drive))?
        };

        let remainder = trimmed[2..].trim_start_matches(['\\', '/']);
        if remainder.is_empty() {
            return Ok(base);
        }

        let mut current = base;
        for part in remainder.split(['\\', '/']).filter(|p| !p.is_empty() && *p != ".") {
            if part == ".." {
                current.pop();
                continue;
            }
            let exact = current.join(part);
            if exact.exists() {
                current = exact;
                continue;
            }
            // Case-insensitive directory lookup fallback (for host FS without casefold)
            let mut matched = None;
            if let Ok(entries) = fs::read_dir(&current) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        if name.eq_ignore_ascii_case(part) {
                            matched = Some(entry.path());
                            break;
                        }
                    }
                }
            }
            current = matched.unwrap_or(exact);
        }

        Ok(current)
    }

    /// Translates a Linux path inside `C:\` (or any mapped drive) back into a Windows path.
    pub fn linux_to_win(&self, linux_path: &Path) -> Option<String> {
        let canonical = fs::canonicalize(linux_path).unwrap_or_else(|_| linux_path.to_path_buf());

        let mut candidates: Vec<(char, PathBuf)> = vec![('C', self.drive_c())];
        for (&letter, target) in &self.extra_drives {
            candidates.push((letter, target.clone()));
        }

        for (letter, base) in candidates {
            let canon_base = fs::canonicalize(&base).unwrap_or(base);
            if let Ok(rel) = canonical.strip_prefix(&canon_base) {
                let rel_str = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\\");
                return if rel_str.is_empty() {
                    Some(format!("{letter}:\\"))
                } else {
                    Some(format!("{letter}:\\{rel_str}"))
                };
            }
        }
        None
    }

    /// Scans Start Menu & Desktop folders for `.lnk` shortcuts and `.exe` apps.
    pub fn scan_start_menu(&self) -> Vec<StartMenuEntry> {
        let mut results = Vec::new();
        let search_roots = [
            self.drive_c()
                .join("ProgramData/Microsoft/Windows/Start Menu/Programs"),
            self.drive_c().join(format!(
                "Users/{}/AppData/Roaming/Microsoft/Windows/Start Menu/Programs",
                self.user_name
            )),
            self.drive_c()
                .join(format!("Users/{}/Desktop", self.user_name)),
        ];
        for dir in search_roots {
            collect_menu_entries(&dir, &mut results);
        }
        results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        results
    }
}

fn collect_menu_entries(dir: &Path, out: &mut Vec<StartMenuEntry>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_menu_entries(&path, out);
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("lnk") => {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Shortcut")
                    .to_string();
                let target_hint = fs::read(&path).ok().and_then(|b| extract_lnk_target_hint(&b));
                out.push(StartMenuEntry {
                    name,
                    path,
                    is_shortcut: true,
                    target_hint,
                });
            }
            Some("exe") => {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Application")
                    .to_string();
                out.push(StartMenuEntry {
                    name,
                    path,
                    is_shortcut: false,
                    target_hint: None,
                });
            }
            _ => {}
        }
    }
}

/// Lightweight parser for Microsoft Shell Link (`.lnk`) header + embedded ASCII path hint.
pub fn extract_lnk_target_hint(bytes: &[u8]) -> Option<String> {
    // Valid .lnk starts with HeaderSize = 0x0000004C and CLSID 00021401-0000-0000-C000-000000000046
    if bytes.len() < 76 || &bytes[0..4] != &[0x4C, 0x00, 0x00, 0x00] {
        return None;
    }
    // Scan for an embedded drive path like `C:\...\.exe` inside the LinkInfo structure.
    for i in 76..bytes.len().saturating_sub(6) {
        if bytes[i].is_ascii_alphabetic() && bytes[i + 1] == b':' && bytes[i + 2] == b'\\' {
            let end = bytes[i..]
                .iter()
                .position(|&b| b == 0 || b < 0x20 || b > 0x7E)
                .unwrap_or(bytes.len() - i);
            if end >= 4 {
                let s = String::from_utf8_lossy(&bytes[i..i + end]).into_owned();
                return Some(s);
            }
        }
    }
    None
}

/// Checks whether Linux `FS_CASEFOLD_FL` is active on a directory.
pub fn is_casefold_enabled(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut flags: libc::c_long = 0;
    // SAFETY: standard Linux FS_IOC_GETFLAGS ioctl on an open directory fd.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_GETFLAGS as _, &mut flags) };
    rc == 0 && (flags & FS_CASEFOLD_FL) != 0
}

/// Attempts to set `FS_CASEFOLD_FL` on an empty directory (succeeds on ext4/f2fs mounted with `-O casefold`).
pub fn try_enable_casefold(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut flags: libc::c_long = 0;
    // SAFETY: standard Linux FS_IOC_GETFLAGS / FS_IOC_SETFLAGS ioctl on an open directory fd.
    unsafe {
        if libc::ioctl(file.as_raw_fd(), FS_IOC_GETFLAGS as _, &mut flags) != 0 {
            return false;
        }
        flags |= FS_CASEFOLD_FL;
        libc::ioctl(file.as_raw_fd(), FS_IOC_SETFLAGS as _, &mut flags) == 0
    }
}

pub mod crypt;

/// Login accounts for console/SSH: the system password from Settings or the installer is stored
/// as a crypt hash (`linux_password_hash` in favor-install.toml) and applied to `root`, `user`
/// and an administrator account named after the FavorOS user (e.g. `ssh sotiomake@pc`).
pub mod accounts {
    use std::fs;

    /// SHA-512 crypt hash for `/etc/shadow` (`None` for an empty password).
    pub fn crypt_password(password: &str) -> Option<String> {
        crate::crypt::hash_password(password)
    }

    /// Linux login name derived from the FavorOS user name (lowercase ASCII), if usable.
    pub fn login_name(user_name: &str) -> Option<String> {
        let n: String = user_name.trim().to_lowercase();
        let ok = !n.is_empty()
            && n.len() <= 32
            && n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
            && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        (ok && !matches!(n.as_str(), "root" | "user" | "messagebus")).then_some(n)
    }

    /// The desktop account (uid 1000) takes the person's login name (`alex`); an old root
    /// alias with that name (earlier FavorOS versions) goes away. Returns new passwd and group.
    pub fn rewrite_accounts(passwd: &str, group: &str, user_name: &str, login: &str) -> (String, String) {
        let gecos: String = user_name.chars().filter(|c| *c != ':' && *c != '\n').collect();
        let mut out = vec![];
        for l in passwd.lines() {
            // fish is gone since FavorOS moved to bash: accounts from older images follow.
            let l = l.replace(":/usr/bin/fish", ":/usr/bin/bash");
            let l = l.as_str();
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 7 {
                out.push(l.to_string());
                continue;
            }
            if f[0] == login && f[2] == "0" {
                continue; // old root alias
            }
            if f[2] == "1000" {
                out.push(format!("{login}:{}:1000:{}:{gecos}:{}:{}", f[1], f[3], f[5], f[6]));
                continue;
            }
            out.push(l.to_string());
        }
        // The installer's account is an administrator and a desktop user: its login is a member
        // of the desktop and admin groups (sudo asks for its own password).
        let groups: Vec<String> = group
            .lines()
            .map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                if f.len() >= 3 && f[2] == "1000" {
                    format!("{login}:{}", f[1..].join(":"))
                } else if f.len() >= 4 && (DESKTOP_GROUPS.contains(&f[0]) || ADMIN_GROUPS.contains(&f[0])) {
                    let mut members: Vec<&str> = f[3].split(',').filter(|m| !m.is_empty()).collect();
                    if !members.contains(&login) {
                        members.push(login);
                    }
                    format!("{}:{}:{}:{}", f[0], f[1], f[2], members.join(","))
                } else {
                    l.to_string()
                }
            })
            .collect();
        (out.join("\n") + "\n", groups.join("\n") + "\n")
    }

    /// Names the desktop account after the person and sets the password hash in /etc/shadow
    /// (root and the desktop account share it: SSH, console, lock screen).
    pub fn apply(user_name: &str, hash: &str) {
        let login = login_name(user_name).unwrap_or_else(|| "user".into());
        let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
        let group = fs::read_to_string("/etc/group").unwrap_or_default();
        let (p, g) = rewrite_accounts(&passwd, &group, user_name, &login);
        if p != passwd {
            let _ = fs::write("/etc/passwd", p);
        }
        if g != group {
            let _ = fs::write("/etc/group", g);
        }
        if hash.is_empty() {
            return;
        }
        let shadow = fs::read_to_string("/etc/shadow").unwrap_or_default();
        let names: Vec<String> = vec!["root".into(), login];
        let mut out: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for line in shadow.lines() {
            let mut parts: Vec<&str> = line.split(':').collect();
            if let Some(name) = parts.first().map(|s| s.to_string()) {
                if names.contains(&name) && parts.len() > 1 {
                    parts[1] = hash;
                    seen.push(name);
                }
            }
            out.push(parts.join(":"));
        }
        for n in names {
            if !seen.contains(&n) {
                out.push(format!("{n}:{hash}:19000:0:99999:7:::"));
            }
        }
        let _ = fs::write("/etc/shadow", format!("{}\n", out.join("\n")));
    }

    /// Groups every person on the desktop is in (sound, graphics, input devices).
    const DESKTOP_GROUPS: [&str; 4] = ["audio", "video", "input", "render"];
    /// Administrators also are in these.
    const ADMIN_GROUPS: [&str; 2] = ["wheel", "sudo"];

    /// Puts the added accounts (`users`) into passwd / group / shadow text: their lines are
    /// written fresh, accounts of removed people (uid 1001…59999 not in `users`) go away, and
    /// group memberships follow (`home(user)` = their home directory).
    pub fn rewrite_extra(
        passwd: &str,
        group: &str,
        shadow: &str,
        users: &[favor_config::users::Account],
        home: &dyn Fn(&favor_config::users::Account) -> String,
    ) -> (String, String, String) {
        let extra_uid = |uid: u32| (1001..60000).contains(&uid);
        let logins: Vec<&str> = users.iter().map(|u| u.login.as_str()).collect();
        // Logins of accounts being dropped (stale) or rewritten.
        let mut drop_names: Vec<String> = Vec::new();
        let mut p: Vec<String> = Vec::new();
        for l in passwd.lines() {
            let f: Vec<&str> = l.split(':').collect();
            let uid: Option<u32> = f.get(2).and_then(|u| u.parse().ok());
            if uid.is_some_and(extra_uid) || logins.contains(&f[0]) {
                drop_names.push(f[0].to_string());
                continue;
            }
            p.push(l.to_string());
        }
        for u in users {
            let gecos: String = u.name.chars().filter(|c| *c != ':' && *c != '\n').collect();
            p.push(format!("{}:x:{}:{}:{}:{}:/usr/bin/bash", u.login, u.uid, u.uid, gecos, home(u)));
        }
        let mut g: Vec<String> = Vec::new();
        for l in group.lines() {
            let mut f: Vec<String> = l.split(':').map(str::to_string).collect();
            if f.len() < 3 {
                g.push(l.to_string());
                continue;
            }
            let gid: Option<u32> = f[2].parse().ok();
            if gid.is_some_and(extra_uid) || logins.contains(&f[0].as_str()) {
                continue; // personal groups are written fresh below
            }
            while f.len() < 4 {
                f.push(String::new());
            }
            let mut members: Vec<String> = f[3].split(',').filter(|m| !m.is_empty()).map(str::to_string).collect();
            members.retain(|m| !drop_names.contains(m) || logins.contains(&m.as_str()));
            for u in users {
                let wanted = DESKTOP_GROUPS.contains(&f[0].as_str()) || (u.admin && ADMIN_GROUPS.contains(&f[0].as_str()));
                members.retain(|m| m != &u.login);
                if wanted {
                    members.push(u.login.clone());
                }
            }
            f[3] = members.join(",");
            g.push(f.join(":"));
        }
        for u in users {
            g.push(format!("{}:x:{}:", u.login, u.uid));
        }
        let mut sh: Vec<String> = shadow
            .lines()
            .filter(|l| {
                let n = l.split(':').next().unwrap_or("");
                !drop_names.iter().any(|d| d == n) && !logins.contains(&n)
            })
            .map(str::to_string)
            .collect();
        for u in users {
            let h = if u.linux_hash.is_empty() { "*" } else { u.linux_hash.as_str() };
            sh.push(format!("{}:{h}:19000:0:99999:7:::", u.login));
        }
        (p.join("\n") + "\n", g.join("\n") + "\n", sh.join("\n") + "\n")
    }

    /// Home of an added person: `C:\Users\<Name>` (seen as `/home/<Name>`), created and owned.
    pub fn extra_home(favor_root: &std::path::Path, u: &favor_config::users::Account) -> String {
        let dir: String = u.name.chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '\0')).collect();
        let dir = if dir.trim().is_empty() { u.login.clone() } else { dir.trim().to_string() };
        let real = favor_root.join("drive_c/Users").join(&dir);
        if !real.exists() {
            let _ = fs::create_dir_all(&real);
            for sub in ["Desktop", "Documents", "Downloads", "Music", "Pictures", "Videos"] {
                let _ = fs::create_dir_all(real.join(sub));
            }
            let _ = std::os::unix::fs::chown(&real, Some(u.uid), Some(u.uid));
            if let Ok(rd) = fs::read_dir(&real) {
                for e in rd.flatten() {
                    let _ = std::os::unix::fs::chown(e.path(), Some(u.uid), Some(u.uid));
                }
            }
        }
        let home = std::path::Path::new("/home").join(&dir);
        if home.exists() { home.to_string_lossy().into_owned() } else { real.to_string_lossy().into_owned() }
    }

    /// Writes the added accounts into /etc (at boot and when Settings adds or removes one).
    pub fn apply_extra(favor_root: &std::path::Path) {
        let users = favor_config::users::load(favor_root);
        let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
        let group = fs::read_to_string("/etc/group").unwrap_or_default();
        let shadow = fs::read_to_string("/etc/shadow").unwrap_or_default();
        let home = |u: &favor_config::users::Account| extra_home(favor_root, u);
        let (p, g, s) = rewrite_extra(&passwd, &group, &shadow, &users, &home);
        if p != passwd {
            let _ = fs::write("/etc/passwd", p);
        }
        if g != group {
            let _ = fs::write("/etc/group", g);
        }
        if s != shadow {
            let _ = fs::write("/etc/shadow", s);
        }
        // A removed person's session does not come back.
        if let Some(l) = favor_config::users::session_login(favor_root) {
            if !users.iter().any(|u| u.login == l) {
                let _ = favor_config::users::set_session_login(favor_root, None);
            }
        }
    }
}

#[cfg(test)]
mod extra_account_tests {
    use super::accounts::rewrite_extra;
    use favor_config::users::Account;

    #[test]
    fn accounts_are_added_and_removed() {
        let passwd = "root:x:0:0:root:/root:/usr/bin/bash\nalex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash\nold:x:1005:1005:Old:/home/Old:/usr/bin/bash\n";
        let group = "root:x:0:\naudio:x:29:alex,old\nvideo:x:44:alex\nwheel:x:10:alex\nalex:x:1000:\nold:x:1005:\n";
        let shadow = "root:$6$r:19000:0:99999:7:::\nalex:$6$a:19000:0:99999:7:::\nold:$6$o:19000:0:99999:7:::\n";
        let anna = Account { login: "anna".into(), name: "Анна".into(), uid: 1001, admin: false, linux_hash: "$6$n".into(), ..Default::default() };
        let (p, g, s) = rewrite_extra(passwd, group, shadow, &[anna], &|_| "/home/Анна".into());
        assert!(p.contains("anna:x:1001:1001:Анна:/home/Анна:/usr/bin/bash"));
        assert!(p.contains("alex:x:1000") && !p.contains("old:"));
        assert!(g.contains("audio:x:29:alex,anna") && g.contains("video:x:44:alex,anna"));
        assert!(g.contains("wheel:x:10:alex") && g.contains("anna:x:1001:") && !g.contains("old"));
        assert!(s.contains("anna:$6$n:") && s.contains("alex:$6$a") && !s.contains("old:"));
    }
}

#[cfg(test)]
mod account_tests {
    use super::accounts::rewrite_accounts;

    #[test]
    fn desktop_account_takes_the_login_name() {
        let pw = "root:x:0:0:FavorOS Administrator:/root:/usr/bin/fish\nalex:x:0:0:Alex:/root:/bin/sh\nuser:x:1000:1000:FavorOS User:/home/Alex:/usr/bin/fish\n";
        let gr = "root:x:0:\nsudo:x:27:\nvideo:x:44:\nuser:x:1000:\n";
        let (p, g) = rewrite_accounts(pw, gr, "Alex", "alex");
        assert_eq!(p, "root:x:0:0:FavorOS Administrator:/root:/usr/bin/bash\nalex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash\n");
        // The installer's account: desktop groups and administrator (sudo).
        assert_eq!(g, "root:x:0:\nsudo:x:27:alex\nvideo:x:44:alex\nalex:x:1000:\n");
        // Idempotent.
        assert_eq!(rewrite_accounts(&p, &g, "Alex", "alex"), (p.clone(), g.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wine_prefix_links_shared_c_and_migrates_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        fs::create_dir_all(sys.drive_c()).unwrap();
        fs::write(sys.root_dir().join("system.reg"), "WINE REGISTRY").unwrap();
        let pfx = sys.ensure_wine_prefix().unwrap();
        assert_eq!(fs::read_to_string(pfx.join("system.reg")).unwrap(), "WINE REGISTRY");
        assert!(!sys.root_dir().join("system.reg").exists());
        assert!(pfx.join("drive_c").exists());
        assert_eq!(fs::read_link(pfx.join("dosdevices")).unwrap(), PathBuf::from("../dosdevices"));
        // Idempotent.
        sys.ensure_wine_prefix().unwrap();
    }

    #[test]
    fn initializes_unified_drive_c_and_resolves_case_insensitively() {
        let tmp = tempfile::tempdir().unwrap();
        let mut sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        let usb = tmp.path().join("usb_drive");
        fs::create_dir_all(&usb).unwrap();
        sys.register_drive('D', &usb);

        let status = sys.initialize().unwrap();
        assert!(status.drive_c.join("Windows/System32").is_dir());
        assert!(status.drive_c.join("Program Files").is_dir());
        assert!(status.drive_z_hidden);
        assert_eq!(status.mounted_drives.get(&'D'), Some(&usb));

        // Create a mixed-case file and resolve with different casing
        let app_dir = status.drive_c.join("Program Files/MyApp");
        fs::create_dir_all(&app_dir).unwrap();
        let cfg = app_dir.join("Config.ini");
        fs::write(&cfg, b"ok=1").unwrap();

        let resolved = sys
            .win_to_linux(r"c:\program files\MYAPP\CONFIG.INI")
            .unwrap();
        assert_eq!(resolved, cfg);

        let win_back = sys.linux_to_win(&cfg).unwrap();
        assert_eq!(win_back, r"C:\Program Files\MyApp\Config.ini");
    }

    #[test]
    fn scans_start_menu_and_parses_lnk_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        let mut lnk = vec![0u8; 80];
        lnk[0..4].copy_from_slice(&[0x4C, 0x00, 0x00, 0x00]);
        lnk.extend_from_slice(br"C:\Program Files\Demo\demo.exe");
        lnk.push(0);

        let menu = sys
            .drive_c()
            .join("ProgramData/Microsoft/Windows/Start Menu/Programs/Demo.lnk");
        fs::write(&menu, &lnk).unwrap();

        let items = sys.scan_start_menu();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "Demo");
        assert!(items[0].is_shortcut);
        assert_eq!(
            items[0].target_hint.as_deref(),
            Some(r"C:\Program Files\Demo\demo.exe")
        );
    }
}
