//! The encrypted file: `FAVVAULT | version | rounds | salt(32) | nonce(12) | ciphertext + tag`.

use crate::{VaultData, VaultError};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::num::NonZeroU32;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use zeroize::{Zeroize, Zeroizing};

const MAGIC: &[u8; 8] = b"FAVVAULT";
const VERSION: u32 = 1;
const HEADER: usize = 60;
const TAG: usize = 16;
pub const ROUNDS: u32 = 600_000;
/// What is accepted from a file: a hostile one could ask for hours of work, or for so few rounds
/// that it was never made by this program.
const ROUNDS_ACCEPTED: std::ops::RangeInclusive<u32> = 10_000..=10_000_000;
pub const MAX_FILE: u64 = 64 << 20;

/// The derived key: locked in memory, wiped when dropped.
pub struct Key {
    bytes: Box<[u8; 32]>,
    salt: [u8; 32],
    rounds: u32,
}

impl Key {
    fn derive(password: &str, salt: [u8; 32], rounds: u32) -> Self {
        let mut bytes = Box::new([0u8; 32]);
        // SAFETY: the range is this allocation; failing (a low limit) only means it may be swapped.
        unsafe { libc::mlock(bytes.as_ptr().cast(), 32) };
        let n = NonZeroU32::new(rounds).unwrap_or(NonZeroU32::MIN);
        pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, n, &salt, password.as_bytes(), &mut *bytes);
        Self { bytes, salt, rounds }
    }

    pub(crate) fn new(password: &str, rounds: u32) -> Result<Self, VaultError> {
        Ok(Self::derive(password, random()?, rounds))
    }

    fn cipher(&self) -> Result<LessSafeKey, VaultError> {
        UnboundKey::new(&AES_256_GCM, &*self.bytes).map(LessSafeKey::new).map_err(|_| VaultError::Crypto)
    }

    fn seal(&self, data: &VaultData) -> Result<Vec<u8>, VaultError> {
        // The exact size first: a growing buffer would leave copies of the secrets behind.
        let mut size = Count(0);
        serde_json::to_writer(&mut size, data).map_err(|_| VaultError::Crypto)?;
        let mut plain = Zeroizing::new(Vec::with_capacity(size.0 + TAG));
        serde_json::to_writer(&mut *plain, data).map_err(|_| VaultError::Crypto)?;
        self.seal_bytes(MAGIC, plain)
    }

    pub(crate) fn seal_bytes(&self, mark: &[u8; 8], mut plain: Zeroizing<Vec<u8>>) -> Result<Vec<u8>, VaultError> {
        let nonce: [u8; 12] = random()?;
        let mut out = Vec::with_capacity(HEADER + plain.len() + TAG);
        out.extend_from_slice(mark);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&self.rounds.to_le_bytes());
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&nonce);
        self.cipher()?
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(&out[..HEADER]), &mut *plain)
            .map_err(|_| VaultError::Crypto)?;
        out.extend_from_slice(&plain);
        if out.len() as u64 > MAX_FILE {
            return Err(VaultError::TooLarge);
        }
        Ok(out)
    }

    /// The key a file was made with, if the password is right.
    pub(crate) fn for_blob(mark: &[u8; 8], password: &str, blob: &[u8]) -> Result<Self, VaultError> {
        let h = Header::parse(mark, blob)?;
        Ok(Self::derive(password, h.salt, h.rounds))
    }

    pub(crate) fn open_bytes(&self, mark: &[u8; 8], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        let h = Header::parse(mark, blob)?;
        let mut buf = Zeroizing::new(blob[HEADER..].to_vec());
        let n = self
            .cipher()?
            .open_in_place(Nonce::assume_unique_for_key(h.nonce), Aad::from(&blob[..HEADER]), &mut buf)
            .map_err(|_| VaultError::WrongPassword)?
            .len();
        buf.truncate(n);
        Ok(buf)
    }

    fn open(&self, blob: &[u8]) -> Result<VaultData, VaultError> {
        let plain = self.open_bytes(MAGIC, blob)?;
        // It decrypted, so this program wrote it: what it cannot read is newer.
        let mut data: VaultData = serde_json::from_slice(&plain).map_err(|_| VaultError::Newer)?;
        data.repair();
        Ok(data)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        self.bytes.zeroize();
        // SAFETY: as in `derive`.
        unsafe { libc::munlock(self.bytes.as_ptr().cast(), 32) };
    }
}

struct Count(usize);

impl Write for Count {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len();
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], VaultError> {
    let mut b = [0u8; N];
    SystemRandom::new().fill(&mut b).map_err(|_| VaultError::Crypto)?;
    Ok(b)
}

struct Header {
    rounds: u32,
    salt: [u8; 32],
    nonce: [u8; 12],
}

impl Header {
    fn parse(mark: &[u8; 8], blob: &[u8]) -> Result<Self, VaultError> {
        if blob.len() < HEADER + TAG || &blob[..8] != mark {
            return Err(VaultError::Damaged);
        }
        let number = |at: usize| u32::from_le_bytes([blob[at], blob[at + 1], blob[at + 2], blob[at + 3]]);
        match number(8) {
            VERSION => {}
            0 => return Err(VaultError::Damaged),
            _ => return Err(VaultError::Newer),
        }
        let rounds = number(12);
        if !ROUNDS_ACCEPTED.contains(&rounds) {
            return Err(VaultError::Damaged);
        }
        let mut h = Self { rounds, salt: [0; 32], nonce: [0; 12] };
        h.salt.copy_from_slice(&blob[16..48]);
        h.nonce.copy_from_slice(&blob[48..60]);
        Ok(h)
    }
}

pub(crate) fn check_header(mark: &[u8; 8], blob: &[u8]) -> Result<(), VaultError> {
    Header::parse(mark, blob).map(|_| ())
}

/// A regular file of a sane size; a pipe or a device put there does not hang the program.
pub fn read_limited(path: &Path, max: u64) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let f = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(VaultError::Damaged);
    }
    if m.len() > max {
        return Err(VaultError::TooLarge);
    }
    let mut v = Zeroizing::new(Vec::with_capacity(m.len() as usize + 1));
    f.take(max + 1).read_to_end(&mut v)?;
    if v.len() as u64 > max {
        return Err(VaultError::TooLarge);
    }
    Ok(v)
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut n = path.file_name().unwrap_or_default().to_os_string();
    n.push(suffix);
    path.with_file_name(n)
}

/// The copy from before the last change.
pub fn previous_path(path: &Path) -> PathBuf {
    beside(path, ".previous")
}

/// Creates a new file only its owner can read, from the first moment on; never an existing one.
pub fn write_new_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    let done = f.write_all(bytes).and_then(|()| f.sync_all());
    if done.is_err() {
        let _ = std::fs::remove_file(path);
    }
    done
}

pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

fn sync_dir(path: &Path) {
    if let Some(d) = path.parent().and_then(|d| File::open(d).ok()) {
        let _ = d.sync_all();
    }
}

fn write_atomic(path: &Path, bytes: &[u8], keep_previous: bool) -> std::io::Result<()> {
    let tmp = beside(path, &format!(".{}.tmp", std::process::id()));
    // Left by a crash of a process with the same number.
    let _ = std::fs::remove_file(&tmp);
    write_new_private(&tmp, bytes)?;
    let put = || -> std::io::Result<()> {
        if keep_previous && path.exists() {
            let link = beside(path, &format!(".{}.old", std::process::id()));
            let _ = std::fs::remove_file(&link);
            // Not every file system has hard links.
            if std::fs::hard_link(path, &link).is_err() {
                let old = read_limited(path, MAX_FILE).map_err(std::io::Error::other)?;
                write_new_private(&link, &old)?;
            }
            std::fs::set_permissions(&link, std::fs::Permissions::from_mode(0o600))?;
            std::fs::rename(&link, previous_path(path))?;
        }
        std::fs::rename(&tmp, path)
    };
    put().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    sync_dir(path);
    Ok(())
}

/// Vaults of other devices, put beside this one by `favor-sync` to be taken over.
pub fn incoming(path: &Path) -> Vec<PathBuf> {
    let Some(dir) = path.parent() else { return Vec::new() };
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(INCOMING) && n.ends_with(".fvault")))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

const INCOMING: &str = "incoming-";

/// Puts a vault of another device beside this one; where there is none yet it becomes the vault.
/// `true` when it still has to be taken over in the window.
pub fn receive(path: &Path, blob: &[u8]) -> Result<bool, VaultError> {
    check_header(MAGIC, blob)?;
    if let Some(d) = path.parent() {
        private_dir(d)?;
    }
    if status(path) == Status::None {
        write_new_private(path, blob)?;
        return Ok(false);
    }
    if read_limited(path, MAX_FILE).is_ok_and(|b| b[..] == *blob) {
        return Ok(false);
    }
    for n in 0..1000 {
        match write_new_private(&path.with_file_name(format!("{INCOMING}{}-{n}.fvault", crate::now())), blob) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            r => return r.map(|()| true).map_err(Into::into),
        }
    }
    Err(VaultError::Exists)
}

/// The entries of a vault of another device.
pub fn read_other(path: &Path, password: &str) -> Result<VaultData, VaultError> {
    let blob = read_limited(path, MAX_FILE)?;
    Key::for_blob(MAGIC, password, &blob)?.open(&blob)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Nothing there yet: a vault can be made.
    None,
    Locked,
    /// The file cannot be used or is gone; `previous`: the copy before it looks good.
    Damaged { previous: bool },
    Newer,
    /// It cannot be read at all (rights, a disk that is not there).
    Unreadable,
}

fn header_ok(path: &Path) -> Result<bool, VaultError> {
    match read_limited(path, MAX_FILE) {
        Ok(b) => Header::parse(MAGIC, &b).map(|_| true),
        Err(VaultError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// What is there, told without a password.
pub fn status(path: &Path) -> Status {
    let previous = || matches!(header_ok(&previous_path(path)), Ok(true));
    match header_ok(path) {
        Ok(true) => Status::Locked,
        Ok(false) if previous_path(path).exists() => Status::Damaged { previous: previous() },
        Ok(false) => Status::None,
        Err(VaultError::Newer) => Status::Newer,
        Err(VaultError::Io(_)) => Status::Unreadable,
        Err(_) => Status::Damaged { previous: previous() },
    }
}

/// An open vault: the file, its key, and the right to write it.
pub struct Vault {
    path: PathBuf,
    key: Key,
    /// Held while open: a second window would save over the changes of the first.
    _lock: Lock,
}

struct Lock(File);

impl Drop for Lock {
    /// Let go by name: a program being started at this moment holds the same open file for an
    /// instant, and closing alone would leave the lock with it.
    fn drop(&mut self) {
        // SAFETY: a descriptor of our own.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn take_lock(path: &Path) -> Result<Lock, VaultError> {
    if let Some(d) = path.parent() {
        private_dir(d)?;
    }
    let f = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(beside(path, ".lock"))?;
    // SAFETY: a descriptor of our own.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(VaultError::InUse);
    }
    Ok(Lock(f))
}

impl Vault {
    /// A new, empty vault. Never over an existing one, damaged or not.
    pub fn create(path: &Path, password: &str) -> Result<(Self, VaultData), VaultError> {
        Self::create_with(path, password, ROUNDS)
    }

    pub(crate) fn create_with(path: &Path, password: &str, rounds: u32) -> Result<(Self, VaultData), VaultError> {
        let lock = take_lock(path)?;
        if status(path) != Status::None {
            return Err(VaultError::Exists);
        }
        let v = Self { path: path.to_path_buf(), key: Key::new(password, rounds)?, _lock: lock };
        let data = VaultData::default();
        v.save(&data)?;
        Ok((v, data))
    }

    pub fn open(path: &Path, password: &str) -> Result<(Self, VaultData), VaultError> {
        let lock = take_lock(path)?;
        let blob = read_limited(path, MAX_FILE)?;
        let h = Header::parse(MAGIC, &blob)?;
        let key = Key::derive(password, h.salt, h.rounds);
        let data = match key.open(&blob) {
            Ok(d) => d,
            Err(VaultError::WrongPassword) => {
                // A wrong password and a damaged file look the same, unless the password still
                // opens the copy before it.
                let old = read_limited(&previous_path(path), MAX_FILE).ok();
                let good = old.and_then(|b| Header::parse(MAGIC, &b).ok().filter(|o| o.salt == h.salt && o.rounds == h.rounds).map(|_| key.open(&b).is_ok()));
                return Err(if good == Some(true) { VaultError::OnlyPreviousGood } else { VaultError::WrongPassword });
            }
            Err(e) => return Err(e),
        };
        let mut v = Self { path: path.to_path_buf(), key, _lock: lock };
        // Made with fewer rounds than now: a stronger key takes its place while the password is here.
        if v.key.rounds < ROUNDS && ROUNDS_ACCEPTED.contains(&ROUNDS) && !cfg!(test) {
            let old = std::mem::replace(&mut v.key, Key::new(password, ROUNDS)?);
            if v.save(&data).is_err() {
                v.key = old;
            }
        }
        Ok((v, data))
    }

    /// Opens the copy from before the last change and makes it the vault again. What was in its
    /// place is kept under another name.
    pub fn open_previous(path: &Path, password: &str) -> Result<(Self, VaultData), VaultError> {
        let lock = take_lock(path)?;
        let blob = read_limited(&previous_path(path), MAX_FILE)?;
        let h = Header::parse(MAGIC, &blob)?;
        let key = Key::derive(password, h.salt, h.rounds);
        let data = key.open(&blob)?;
        if path.symlink_metadata().is_ok() {
            let mut to = beside(path, &format!(".damaged-{}", crate::now()));
            let mut n = 1;
            while to.symlink_metadata().is_ok() {
                to = beside(path, &format!(".damaged-{}-{n}", crate::now()));
                n += 1;
            }
            std::fs::rename(path, to)?;
        }
        let v = Self { path: path.to_path_buf(), key, _lock: lock };
        v.save(&data)?;
        Ok((v, data))
    }

    /// Writes everything; on an error the file on the disk is as it was.
    pub fn save(&self, data: &VaultData) -> Result<(), VaultError> {
        let blob = self.key.seal(data)?;
        // What goes to the disk can be read back: the only copy of somebody's passwords.
        if self.key.open(&blob)?.entries.len() != data.entries.len() {
            return Err(VaultError::Crypto);
        }
        // A link to a synced folder or another disk stays a link.
        let real = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
        write_atomic(&real, &blob, true)?;
        Ok(())
    }

    /// Sets a new master password. The previous copy is written anew too: the old password, maybe
    /// known to somebody, opens nothing afterwards.
    pub fn change_password(&mut self, old: &str, new: &str, data: &VaultData) -> Result<(), VaultError> {
        self.change_password_with(old, new, data, ROUNDS)
    }

    pub(crate) fn change_password_with(&mut self, old: &str, new: &str, data: &VaultData, rounds: u32) -> Result<(), VaultError> {
        let was = Key::derive(old, self.key.salt, self.key.rounds);
        // Compared through the cipher, not byte by byte in time an observer could measure.
        was.open(&self.key.seal(&VaultData::default())?)?;
        let before = std::mem::replace(&mut self.key, Key::new(new, rounds)?);
        if let Err(e) = self.save(data) {
            self.key = before;
            return Err(e);
        }
        let real = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
        write_atomic(&previous_path(&real), &self.key.seal(data)?, false)?;
        Ok(())
    }

    /// Something half-written in the window, encrypted: it survives locking, but not in the clear.
    pub fn seal_draft(&self, data: &VaultData) -> Option<Vec<u8>> {
        self.key.seal(data).ok()
    }

    pub fn open_draft(&self, blob: &[u8]) -> Option<VaultData> {
        self.key.open(blob).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EntryKind, VaultEntry};

    const FAST: u32 = 10_000;

    fn login(title: &str, secret: &str) -> VaultEntry {
        let mut e = VaultEntry::new(EntryKind::Login);
        e.title = title.into();
        e.secret = secret.into();
        e
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn made_saved_and_opened_again() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("vault dir/default.fvault");
        assert_eq!(status(&p), Status::None);
        let (v, mut data) = Vault::create_with(&p, "correct horse", FAST).unwrap();
        data.put(login("Mail", "s3cret-one"));
        v.save(&data).unwrap();
        data.put(login("Bank", "s3cret-two"));
        v.save(&data).unwrap();
        drop(v);
        assert_eq!(status(&p), Status::Locked);
        assert_eq!((mode(&p), mode(&previous_path(&p)), mode(p.parent().unwrap())), (0o600, 0o600, 0o700));
        let raw = std::fs::read(&p).unwrap();
        assert!(!raw.windows(6).any(|w| w == b"s3cret"));
        let (_v, back) = Vault::open(&p, "correct horse").unwrap();
        assert_eq!(back, data);
        // No temporary files are left.
        let names: Vec<String> = std::fs::read_dir(p.parent().unwrap()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 3, "{names:?}");
    }

    #[test]
    fn wrong_password_opens_nothing_and_makes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v");
        // A mistyped password used to make a new vault: opening never creates.
        assert!(matches!(Vault::open(&p, "x"), Err(VaultError::Io(_))));
        assert!(!p.exists());
        drop(Vault::create_with(&p, "right", FAST).unwrap());
        assert!(matches!(Vault::open(&p, "wrong"), Err(VaultError::WrongPassword)));
        assert!(matches!(Vault::create_with(&p, "other", FAST), Err(VaultError::Exists)));
        Vault::open(&p, "right").unwrap();
    }

    #[test]
    fn hostile_and_broken_files_are_refused_at_once() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v");
        drop(Vault::create_with(&p, "pw", FAST).unwrap());
        let good = std::fs::read(&p).unwrap();
        let start = std::time::Instant::now();
        for rounds in [0u32, 1, 9_999, 10_000_001, u32::MAX] {
            let mut b = good.clone();
            b[12..16].copy_from_slice(&rounds.to_le_bytes());
            std::fs::write(&p, &b).unwrap();
            assert!(matches!(Vault::open(&p, "pw"), Err(VaultError::Damaged)), "{rounds}");
        }
        assert!(start.elapsed().as_secs() < 2);
        for cut in [0, 7, 59, 75] {
            std::fs::write(&p, &good[..cut]).unwrap();
            assert!(matches!(Vault::open(&p, "pw"), Err(VaultError::Damaged)));
        }
        std::fs::File::create(&p).unwrap().set_len(MAX_FILE + 1).unwrap();
        assert!(matches!(Vault::open(&p, "pw"), Err(VaultError::TooLarge)));
        let mut b = good.clone();
        b[8] = 9;
        std::fs::write(&p, &b).unwrap();
        assert_eq!(status(&p), Status::Newer);
        std::fs::remove_file(&p).unwrap();
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(matches!(Vault::open(&p, "pw"), Err(VaultError::Damaged)));
    }

    #[test]
    fn a_damaged_file_gives_way_to_the_previous_copy_and_is_kept() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v");
        let (v, mut data) = Vault::create_with(&p, "pw", FAST).unwrap();
        data.put(login("Mail", "one"));
        v.save(&data).unwrap();
        let before = data.clone();
        data.put(login("Bank", "two"));
        v.save(&data).unwrap();
        drop(v);
        let mut b = std::fs::read(&p).unwrap();
        *b.last_mut().unwrap() ^= 1;
        std::fs::write(&p, &b).unwrap();
        assert!(matches!(Vault::open(&p, "pw"), Err(VaultError::OnlyPreviousGood)));
        assert!(matches!(Vault::open(&p, "no"), Err(VaultError::WrongPassword)));
        let (_v, back) = Vault::open_previous(&p, "pw").unwrap();
        assert_eq!(back, before);
        let kept = std::fs::read_dir(d.path()).unwrap().flatten().find(|e| e.file_name().to_string_lossy().contains("damaged")).unwrap();
        assert_eq!(std::fs::read(kept.path()).unwrap(), b);
        // The file itself lost: no new vault is offered over the copy.
        drop(_v);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(status(&p), Status::Damaged { previous: true });
        assert!(matches!(Vault::create_with(&p, "pw", FAST), Err(VaultError::Exists)));
    }

    #[test]
    fn a_vault_of_another_device_is_put_beside_and_never_over() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a/v.fvault"), d.path().join("b/v.fvault"));
        let (v, mut data) = Vault::create_with(&a, "pw", FAST).unwrap();
        data.put(login("Mail", "one"));
        v.save(&data).unwrap();
        let blob = std::fs::read(&a).unwrap();
        assert!(!receive(&b, &blob).unwrap());
        assert!(!receive(&b, &blob).unwrap());
        assert!(incoming(&b).is_empty());
        std::fs::remove_file(&b).unwrap();
        Vault::create_with(&b, "other", FAST).unwrap();
        let mine = std::fs::read(&b).unwrap();
        assert!(receive(&b, &blob).unwrap() && receive(&b, &blob).unwrap());
        assert_eq!(std::fs::read(&b).unwrap(), mine);
        let got = incoming(&b);
        assert_eq!(got.len(), 2);
        assert_eq!(read_other(&got[0], "pw").unwrap(), data);
        assert!(matches!(read_other(&got[0], "other"), Err(VaultError::WrongPassword)));
        assert!(receive(&b, b"nonsense").is_err());
    }

    #[test]
    fn the_later_change_wins_when_two_devices_meet() {
        let (mut here, mut there) = (VaultData::default(), VaultData::default());
        let mut mail = login("Mail", "old");
        mail.changed = 10;
        here.entries.push(mail.clone());
        mail.secret = "new".into();
        mail.changed = 20;
        there.entries.push(mail);
        let mut bank = login("Bank", "here");
        bank.changed = 30;
        here.entries.push(bank.clone());
        bank.secret = "before".into();
        bank.changed = 5;
        there.entries.push(bank);
        there.entries.push(login("Forum", "x"));
        let mut twin = login("Shop", "same");
        here.entries.push(twin.clone());
        twin.id = "another".into();
        there.entries.push(twin);
        assert_eq!(here.merge(&there), (1, 1));
        let secret = |t: &str| here.entries.iter().find(|e| e.title == t).unwrap().secret.clone();
        assert_eq!([secret("Mail"), secret("Bank"), secret("Forum")], ["new", "here", "x"]);
        assert_eq!(here.entries.len(), 4);
        assert_eq!(here.clone().merge(&there), (0, 0));
    }

    #[test]
    fn a_failed_save_leaves_the_file_alone() {
        // Root writes anywhere, so the check says nothing for it.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("in");
        let p = dir.join("v");
        let (v, mut data) = Vault::create_with(&p, "pw", FAST).unwrap();
        let old = std::fs::read(&p).unwrap();
        data.put(login("Mail", "one"));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(matches!(v.save(&data), Err(VaultError::Io(_))));
        assert_eq!(std::fs::read(&p).unwrap(), old);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        v.save(&data).unwrap();
    }

    #[test]
    fn two_windows_do_not_write_over_each_other() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v");
        let first = Vault::create_with(&p, "pw", FAST).unwrap();
        assert!(matches!(Vault::open(&p, "pw"), Err(VaultError::InUse)));
        drop(first);
        Vault::open(&p, "pw").unwrap();
    }

    #[test]
    fn a_new_password_ends_the_old_one_everywhere() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v");
        let (mut v, mut data) = Vault::create_with(&p, "old", FAST).unwrap();
        data.put(login("Mail", "one"));
        v.save(&data).unwrap();
        assert!(matches!(v.change_password_with("guess", "new", &data, FAST), Err(VaultError::WrongPassword)));
        v.change_password_with("old", "new", &data, FAST).unwrap();
        data.put(login("Bank", "two"));
        v.save(&data).unwrap();
        drop(v);
        for f in [p.clone(), previous_path(&p)] {
            let b = std::fs::read(&f).unwrap();
            let h = Header::parse(MAGIC, &b).unwrap();
            assert!(Key::derive("old", h.salt, h.rounds).open(&b).is_err());
            assert!(Key::derive("new", h.salt, h.rounds).open(&b).is_ok());
        }
        assert_eq!(Vault::open(&p, "new").unwrap().1.entries.len(), 2);
    }

    #[test]
    fn a_link_to_another_place_stays_a_link() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("disk/real.fvault");
        let (v, _) = Vault::create_with(&real, "pw", FAST).unwrap();
        drop(v);
        let link = d.path().join("v");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (v, mut data) = Vault::open(&link, "pw").unwrap();
        data.put(login("Mail", "one"));
        v.save(&data).unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(Vault::open(&real, "pw").unwrap_err_or_len(), 1);
    }

    trait Len {
        fn unwrap_err_or_len(self) -> usize;
    }
    impl Len for Result<(Vault, VaultData), VaultError> {
        fn unwrap_err_or_len(self) -> usize {
            self.unwrap().1.entries.len()
        }
    }

    /// The bytes of the first version of the file: its entries without the newer fields, with a
    /// passkey, ids used twice and an SSH key in hex.
    #[test]
    fn the_old_format_is_read() {
        let hex_key = "302e020100300506032b6570042204209d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
        let json = format!(
            r#"{{"entries":[{{"id":"ssh-1","kind":"ssh_key","title":"Ed25519 Key #1","username":"ssh-ed25519","secret":"{hex_key}","url":"","totp_secret":"","public_key":"ssh-ed25519 AAAA favoros-vault","notes":""}},
            {{"id":"ssh-1","kind":"login","title":"Mail","username":"a","secret":"p"}},{{"id":"3","kind":"passkey","title":"Key","username":"u","secret":"raw"}}]}}"#
        );
        let key = Key::derive("pw", [7; 32], FAST);
        let nonce = [9u8; 12];
        let mut blob = Vec::new();
        blob.extend_from_slice(b"FAVVAULT");
        blob.extend_from_slice(&1u32.to_le_bytes());
        blob.extend_from_slice(&FAST.to_le_bytes());
        blob.extend_from_slice(&[7; 32]);
        blob.extend_from_slice(&nonce);
        let mut body = json.into_bytes();
        key.cipher().unwrap().seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(&blob[..]), &mut body).unwrap();
        blob.extend_from_slice(&body);

        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v");
        std::fs::write(&p, &blob).unwrap();
        let (_v, data) = Vault::open(&p, "pw").unwrap();
        assert_eq!(data.entries.len(), 3);
        assert!(data.entries[0].secret.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"));
        assert_ne!(data.entries[0].id, data.entries[1].id);
        assert_eq!((data.entries[2].kind, data.entries[2].secret.as_str()), (EntryKind::SecureNote, "raw"));
        assert_eq!(data.options.lock_minutes, 5);
    }

    #[test]
    fn a_draft_survives_locking_only_encrypted() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v");
        let (v, _) = Vault::create_with(&p, "pw", FAST).unwrap();
        let mut draft = VaultData::default();
        draft.entries.push(login("Half", "typed-secret"));
        let sealed = v.seal_draft(&draft).unwrap();
        assert!(!sealed.windows(5).any(|w| w == b"typed"));
        drop(v);
        let (v, _) = Vault::open(&p, "pw").unwrap();
        assert_eq!(v.open_draft(&sealed).unwrap(), draft);
    }
}
