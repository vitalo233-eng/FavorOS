//! FavorOS passwords (`favor-vault`): one encrypted file with sign-ins, one-time codes, SSH keys
//! and notes.
//!
//! - The key comes from the master password (PBKDF2-HMAC-SHA256, 600 000 rounds, random salt);
//!   the content is AES-256-GCM, the header is authenticated with it. The program keeps the key,
//!   never the password, and wipes both.
//! - A save is a new file renamed into place; the file before it stays as `*.previous`.

pub mod clip;
pub mod gen;
pub mod guard;
pub mod import;
pub mod sealed;
pub mod ssh;
pub mod store;
pub mod totp;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub use store::{status, Status, Vault};

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// Not a vault, cut short, or with absurd numbers in its header.
    #[error("the file is damaged")]
    Damaged,
    #[error("the file was made by a newer version")]
    Newer,
    #[error("wrong password")]
    WrongPassword,
    /// The password is right, but only for the copy kept before the last change.
    #[error("the file is damaged, the previous copy is good")]
    OnlyPreviousGood,
    #[error("a vault already exists")]
    Exists,
    #[error("opened by another window")]
    InUse,
    #[error("the file is too large")]
    TooLarge,
    #[error("cryptography failed")]
    Crypto,
}

impl VaultError {
    /// For the person, in their language. Never carries anything from inside the vault.
    pub fn message(&self) -> String {
        use favor_config::tr;
        match self {
            Self::Io(e) => tr!("Не удалось прочитать или записать файл: {}", "The file could not be read or written: {}", "Не вдалося прочитати або записати файл: {}", e),
            Self::Damaged => tr!("Файл с паролями повреждён.", "The password file is damaged.", "Файл із паролями пошкоджено."),
            Self::Newer => tr!("Файл с паролями создан более новой версией программы.", "The password file was made by a newer version of the program.", "Файл із паролями створено новішою версією програми."),
            Self::WrongPassword => tr!("Пароль не подходит.", "This password does not fit.", "Пароль не підходить."),
            Self::OnlyPreviousGood => tr!("Файл с паролями повреждён, но предыдущая копия цела.", "The password file is damaged, but the previous copy is good.", "Файл із паролями пошкоджено, але попередня копія ціла."),
            Self::Exists => tr!("Хранилище уже есть, новое поверх него не создаётся.", "There is a vault already; a new one is not made over it.", "Сховище вже є, нове поверх нього не створюється."),
            Self::InUse => tr!("Хранилище уже открыто в другом окне.", "The vault is open in another window.", "Сховище вже відкрито в іншому вікні."),
            Self::TooLarge => tr!("Файл слишком большой.", "The file is too large.", "Файл завеликий."),
            Self::Crypto => tr!("Шифрование не сработало, ничего не записано.", "Encryption failed, nothing was written.", "Шифрування не спрацювало, нічого не записано."),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    #[default]
    Login,
    SshKey,
    /// The first version of the file also knew "passkey", which held nothing usable.
    #[serde(alias = "passkey")]
    SecureNote,
}

#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct VaultEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    #[zeroize(skip)]
    pub kind: EntryKind,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub username: String,
    /// The password, or the private key of an SSH key in the format of OpenSSH.
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub url: String,
    /// Base32 text or a whole `otpauth://` address.
    #[serde(default)]
    pub totp_secret: String,
    #[serde(default)]
    pub public_key: String,
    #[serde(default)]
    pub notes: String,
    /// Seconds since 1970; 0 = not known.
    #[serde(default)]
    pub changed: u64,
}

// Secrets must not reach a log through `{:?}`.
impl std::fmt::Debug for VaultEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VaultEntry({:?})", self.kind)
    }
}

impl VaultEntry {
    pub fn new(kind: EntryKind) -> Self {
        let mut e = Self::default();
        e.id = gen::new_id();
        e.kind = kind;
        e
    }

    /// Whether every word of `query` is in the title, user name, address or notes.
    pub fn matches(&self, query: &str) -> bool {
        let hay = format!("{}\n{}\n{}\n{}", self.title, self.username, self.url, self.notes).to_lowercase();
        query.to_lowercase().split_whitespace().all(|w| hay.contains(w))
    }
}

/// Kept inside the encrypted file: nobody can weaken them from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    /// Lock after this many minutes without a key or the mouse.
    pub lock_minutes: u32,
    /// Take a copied secret back from the clipboard after this many seconds.
    pub clear_seconds: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self { lock_minutes: 5, clear_seconds: 30 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VaultData {
    #[serde(default)]
    pub entries: Vec<VaultEntry>,
    #[serde(default)]
    pub options: Options,
}

impl VaultData {
    /// Takes over the entries of another device: what is new and what was changed later. An entry
    /// deleted here comes back if it is still there. Returns how many were added and changed.
    pub fn merge(&mut self, other: &VaultData) -> (usize, usize) {
        let (mut added, mut changed) = (0, 0);
        for e in &other.entries {
            if let Some(m) = self.entries.iter_mut().find(|m| m.id == e.id) {
                if e.changed > m.changed && m != e {
                    *m = e.clone();
                    changed += 1;
                }
                continue;
            }
            // The same login brought to both devices on its own, from a browser for example.
            let twin = |m: &VaultEntry| m.kind == e.kind && m.title == e.title && m.username == e.username && m.url == e.url && m.secret == e.secret && m.notes == e.notes;
            if !self.entries.iter().any(twin) {
                self.entries.push(e.clone());
                added += 1;
            }
        }
        self.sort();
        (added, changed)
    }

    /// Entries of the first version could share an id, and its SSH keys were PKCS#8 in hex.
    pub(crate) fn repair(&mut self) {
        let mut seen = std::collections::HashSet::new();
        for e in &mut self.entries {
            if e.id.is_empty() || !seen.insert(e.id.clone()) {
                e.id = gen::new_id();
                seen.insert(e.id.clone());
            }
            if e.kind == EntryKind::SshKey {
                if let Some((private, public)) = ssh::from_pkcs8_hex(&e.secret, &e.title) {
                    e.secret.zeroize();
                    e.secret = private;
                    e.public_key = public;
                }
            }
        }
        self.options.lock_minutes = self.options.lock_minutes.clamp(1, 240);
        self.options.clear_seconds = self.options.clear_seconds.clamp(5, 600);
    }

    pub fn sort(&mut self) {
        self.entries.sort_by_key(|e| (e.title.to_lowercase(), e.username.to_lowercase()));
    }

    pub fn get(&self, id: &str) -> Option<&VaultEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Adds the entry, or puts it in place of the one with the same id.
    pub fn put(&mut self, mut entry: VaultEntry) {
        entry.changed = now();
        match self.entries.iter_mut().find(|e| e.id == entry.id) {
            Some(old) => *old = entry,
            None => self.entries.push(entry),
        }
        self.sort();
    }

    pub fn remove(&mut self, id: &str) {
        self.entries.retain(|e| e.id != id);
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
