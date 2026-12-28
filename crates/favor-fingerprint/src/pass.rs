//! Permissions to add a finger ([`Passes`]) from the password check of the secure world.
//!
//! Every account that adds a finger gets a number of its own there, far from those of Android,
//! and the password of the account is set for it. That takes one of the 46 places for good: they
//! are never given back here, because the command for it is next to the one that erases all. A
//! new password for the same number stays in its place; with no place left the secure world
//! refuses and puts nobody out. Wrong passwords are counted in the place of that number alone.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::keymaster::{Checks, Keymaster, Refused, Secret, HANDLE_LEN, TOKEN_LEN};
use crate::rpmb::{self, Permit, Storage, Table, PLACES};
use crate::side::Passes;
use crate::tee::Tee;

/// What the secure world gives us to keep.
pub const FOLDER: &str = "/var/lib/favoros/secure-world";
/// As long as Settings does not ask for the password again.
pub const PROOF: Duration = Duration::from_secs(300);
pub const LONGEST: usize = 1024;

/// Where the table of the password check is, until the next start: it is read once per start.
const TABLE: &str = "/run/favor-fingerprint/table";
/// Never given to an account.
const NOBODY: u32 = 0x46ff_ffff;

/// The number of an account in the password check. Android counts from 0 and from 100000 and
/// uses numbers below 0 for itself.
pub fn user(uid: u32) -> Option<u32> {
    (uid < 0xff_ffff).then_some(0x4600_0000 | uid)
}

fn uid(login: &str) -> Option<u32> {
    let name = std::ffi::CString::new(login).ok()?;
    let mut buffer = vec![0; 16384];
    // SAFETY: an all-zero passwd is valid (null pointers); it is filled in below.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: all pointers are to live memory of the stated size.
    let r = unsafe { libc::getpwnam_r(name.as_ptr(), &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found) };
    (r == 0 && !found.is_null()).then_some(entry.pw_uid)
}

fn handle_file(folder: &Path, user: u32) -> PathBuf {
    folder.join(format!("password-{user:08x}"))
}

fn handle(folder: &Path, user: u32) -> Result<Option<[u8; HANDLE_LEN]>, String> {
    match std::fs::read(handle_file(folder, user)) {
        // Damaged is as good as none: the password is set again.
        Ok(b) => Ok(b.try_into().ok()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", folder.display())),
    }
}

fn keep(folder: &Path, user: u32, handle: &[u8; HANDLE_LEN]) -> std::io::Result<()> {
    let to = handle_file(folder, user);
    let new = to.with_extension("new");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
    f.write_all(handle)?;
    f.sync_all()?;
    std::fs::rename(new, to)?;
    std::fs::File::open(folder)?.sync_all()
}

/// Sets the password of `user` and keeps the handle.
pub fn set(folder: &Path, checks: &mut dyn Checks, user: u32, password: &[u8]) -> Result<[u8; HANDLE_LEN], Refused> {
    // First of all, whether the handle can be kept: the place there is taken for good.
    let kept = |e: std::io::Error| Refused::Broken(format!("{}: {e}", folder.display()));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder).map_err(kept)?;
    let trial = folder.join("trial");
    std::fs::write(&trial, [0; HANDLE_LEN]).and_then(|()| std::fs::remove_file(&trial)).map_err(kept)?;
    // «Not right» means here that there is no place.
    let full = |e| if e == Refused::Wrong { Refused::Broken("the secure world has no place for another account".into()) } else { e };
    let h = checks.enroll(user, password).map_err(full)?;
    keep(folder, user, &h).map_err(kept)?;
    Ok(h)
}

/// A permission for `challenge`. `password` is known to be that of the account: when the secure
/// world has another one, the account has got a new password meanwhile, and it is set anew.
fn permission(folder: &Path, checks: &mut dyn Checks, user: u32, password: &[u8], challenge: u64) -> Result<[u8; TOKEN_LEN], Refused> {
    if let Some(h) = handle(folder, user).map_err(Refused::Broken)? {
        match checks.verify(user, challenge, &h, password) {
            Err(Refused::Wrong) => {}
            r => return r,
        }
    }
    let h = set(folder, checks, user, password)?;
    checks.verify(user, challenge, &h, password)
}

/// The key application with its storage within reach.
pub struct World {
    keymaster: Keymaster,
    pub version: [u32; 4],
    pub seen: rpmb::Record,
    /// Writes to the storage so far when this began.
    pub before: u32,
    allowed: rpmb::Allowed,
}

impl World {
    /// Writes nothing: whatever the secure world wants to write now is refused, and then this
    /// fails. So it can never set up a storage of its own through us.
    pub fn open(tee: &Arc<Tee>, step: &mut dyn FnMut(&str)) -> Result<Self, String> {
        let unreachable = |e: std::io::Error| format!("RPMB: {e}; keymaster is not asked");
        let mut storage = rpmb::Ufs::open().map_err(unreachable)?;
        let (size, frames) = storage.size();
        let before = rpmb::write_counter(&mut storage).map_err(unreachable)?;
        step(&format!("RPMB, {} KB, {frames} frames at once, write counter {before}", size / 2));
        let allowed = rpmb::Allowed::default();
        let (listener, seen) = rpmb::Listener::new(storage, allowed.clone());
        let asked = Keymaster::open(tee).and_then(|mut k| {
            step("keymaster64 runs");
            k.serve(rpmb::ID, rpmb::BLOCK, Box::new(listener))?;
            step("listener for RPMB, reading only");
            k.version().map(|v| (k, v))
        });
        let refused = {
            let s = seen.lock().unwrap_or_else(|e| e.into_inner());
            s.log.iter().for_each(|l| step(&format!("  {l}")));
            s.refused
        };
        let (keymaster, version) = asked.map_err(|e| e.to_string())?;
        step(&format!("keymaster64 version {}.{}, {}.{}", version[0], version[1], version[2], version[3]));
        if refused > 0 {
            return Err("the secure world wanted to write before it was asked for anything; nothing more is asked of it".into());
        }
        Ok(Self { keymaster, version, seen, before, allowed })
    }

    fn table(&self) -> Option<Table> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).table.clone().filter(Table::is_whole)
    }

    /// Whether all that was refused is one note in a place of a user.
    fn only_a_try(&self, t: &Table) -> bool {
        let s = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        s.refused == 1 && s.writes == 0 && matches!(s.wanted[..], [(from, blocks)] if t.is_places(from, blocks))
    }

    /// Lets the password check open its table and finds out where it is. Nothing is written: a
    /// user that is not there is asked about, and a table it would want to make anew is refused.
    /// An older key application notes a try even for such a user: that is refused as well, and it
    /// has read its table by then.
    pub fn look(&mut self) -> Result<Table, Refused> {
        if let Some(t) = self.table() {
            return Ok(t);
        }
        // It is read once per start: where it is, was kept then.
        let kept = || std::fs::read_to_string(TABLE).ok().and_then(|s| s.trim().parse().ok()).map(Table::at);
        if let Some(t) = kept().filter(|_| self.keymaster.notes_strangers()) {
            // Asking would only bring the same refused note again, right before a real writing.
            self.seen.lock().unwrap_or_else(|e| e.into_inner()).table = Some(t.clone());
            return Ok(t);
        }
        let reads = |w: &Self| w.seen.lock().unwrap_or_else(|e| e.into_inner()).reads;
        let before = reads(self);
        let answer = self.keymaster.verify(NOBODY, 0, &[0; HANDLE_LEN], b"nobody");
        let noted = self.keymaster.notes_strangers() && self.table().is_some_and(|t| self.only_a_try(&t));
        match answer {
            Err(Refused::Wrong) => {}
            Err(Refused::Broken(_)) if noted => {}
            Err(e) => return Err(e),
            Ok(_) => return Err(Refused::Broken("the secure world accepts a user that is not there".into())),
        }
        if !noted && self.seen.lock().unwrap_or_else(|e| e.into_inner()).refused > 0 {
            return Err(Refused::Broken("the secure world wanted to write for a question; nothing more is asked of it".into()));
        }
        if let Some(t) = self.table() {
            if let Some(d) = Path::new(TABLE).parent() {
                let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d);
            }
            let _ = std::fs::write(TABLE, t.start.to_string());
            return Ok(t);
        }
        if !noted && reads(self) > before {
            return Err(Refused::Broken("the table of passwords is not recognised in what was read; nothing is written".into()));
        }
        // It was read before, by us.
        let t = kept().ok_or_else(|| Refused::Broken("the secure world had read the table of passwords before we could see where it is; nothing is written".into()))?;
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).table = Some(t.clone());
        Ok(t)
    }

    fn writing<T>(&mut self, user: u32, writes: u32, work: impl FnOnce(&mut Keymaster) -> Result<T, Refused>) -> Result<T, Refused> {
        self.look()?;
        let allow = |w: &Self, p| *w.allowed.lock().unwrap_or_else(|e| e.into_inner()) = p;
        allow(self, Some(Permit { user, writes }));
        let r = work(&mut self.keymaster);
        allow(self, None);
        r
    }
}

/// Only for these two the secure world may write to its storage.
impl Checks for World {
    fn enroll(&mut self, user: u32, password: &[u8]) -> Result<[u8; HANDLE_LEN], Refused> {
        self.writing(user, 1, |k| k.enroll(user, password))
    }

    fn verify(&mut self, user: u32, challenge: u64, handle: &[u8; HANDLE_LEN], password: &[u8]) -> Result<[u8; TOKEN_LEN], Refused> {
        // Without the common key the check is done, and counted, for nothing.
        self.keymaster.share_key()?;
        // A try is counted before the check, and the count set back after a right password.
        self.writing(user, 2, |k| k.verify(user, challenge, handle, password))
    }
}

struct Proof {
    login: String,
    password: Secret,
    until: Instant,
}

pub struct Gatekeeper {
    folder: PathBuf,
    /// Opened when it is first needed. The secure world asks for its storage at any time later.
    world: Mutex<Option<World>>,
    proof: Mutex<Option<Proof>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Gatekeeper {
    pub fn new(folder: &Path) -> Self {
        Self { folder: folder.into(), world: Mutex::default(), proof: Mutex::default() }
    }

    /// What the secure world did with its storage: the counter before, and the requests.
    pub fn seen(&self) -> Option<(u32, rpmb::Record)> {
        lock(&self.world).as_ref().map(|w| (w.before, w.seen.clone()))
    }

    fn user(login: &str) -> Result<u32, String> {
        uid(login).and_then(user).ok_or_else(|| format!("no account {login}"))
    }

    fn with<T>(&self, work: impl FnOnce(&mut World) -> Result<T, Refused>) -> Result<T, String> {
        let mut w = lock(&self.world);
        let world = match &mut *w {
            Some(w) => w,
            none => none.insert(World::open(&Tee::open().map_err(|e| e.to_string())?, &mut |_| {})?),
        };
        work(world).map_err(|e| e.to_string())
    }

    /// How many of the places are taken, and whether the account has one. None: they were counted
    /// at an earlier question since the start.
    pub fn places(&self, login: &str) -> Result<Option<(u16, u16, bool)>, String> {
        let user = Self::user(login)?;
        let counted = || std::fs::exists(TABLE).unwrap_or(false);
        let before = counted();
        let t = self.with(World::look)?;
        Ok((!before || !t.users.is_empty()).then(|| (t.users.len() as u16, PLACES, t.users.contains(&user))))
    }

    /// Asks for a place for the account with a random password while no writing is allowed, to see
    /// what would be written. `true`: it was refused, as it has to be.
    pub fn rehearse(&self, login: &str) -> Result<bool, String> {
        let user = Self::user(login)?;
        let mut password = Secret(vec![0; 16]);
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut password.0)).map_err(|e| e.to_string())?;
        self.with(|w| {
            w.look()?;
            Ok(w.keymaster.enroll(user, &password.0).is_err())
        })
    }

    /// Sets the password of the account in the secure world.
    pub fn set(&self, login: &str, password: &Secret) -> Result<(), String> {
        let user = Self::user(login)?;
        self.with(|w| set(&self.folder, w, user, &password.0)).map(|_| ())
    }

    /// Whether a password was set for the account.
    pub fn is_set(&self, login: &str) -> Result<bool, String> {
        Ok(handle(&self.folder, Self::user(login)?)?.is_some())
    }

    /// A permission, only if the secure world knows this very password.
    pub fn check(&self, login: &str, password: &Secret, challenge: u64) -> Result<[u8; TOKEN_LEN], String> {
        let user = Self::user(login)?;
        let h = handle(&self.folder, user)?.ok_or("no password was set for this account")?;
        self.with(|w| w.verify(user, challenge, &h, &password.0))
    }
}

impl Passes for Gatekeeper {
    fn available(&self) -> Result<(), String> {
        Ok(())
    }

    /// The storage is not needed for it, so nothing is written.
    fn key(&self) -> Result<Option<Secret>, String> {
        let ask = |k: &Keymaster| {
            k.share_key()?;
            k.token_key()
        };
        if let Some(w) = &*lock(&self.world) {
            return ask(&w.keymaster).map(Some).map_err(|e| e.to_string());
        }
        let tee = Tee::open().map_err(|e| e.to_string())?;
        let k = Keymaster::open(&tee).map_err(|e| e.to_string())?;
        ask(&k).map(Some).map_err(|e| e.to_string())
    }

    fn prove(&self, login: &str, password: Secret) {
        *lock(&self.proof) = Some(Proof { login: login.into(), password, until: Instant::now() + PROOF });
    }

    fn proved(&self, login: &str) -> bool {
        let mut p = lock(&self.proof);
        if p.as_ref().is_some_and(|p| p.until <= Instant::now()) {
            *p = None;
        }
        p.as_ref().is_some_and(|p| p.login == login)
    }

    fn pass(&self, challenge: u64) -> Result<[u8; TOKEN_LEN], String> {
        let p = lock(&self.proof);
        let p = p.as_ref().filter(|p| p.until > Instant::now()).ok_or("the password is needed")?;
        let user = Self::user(&p.login)?;
        self.with(|w| permission(&self.folder, w, user, &p.password.0, challenge))
    }
}

/// A password from a pipe, to its end or the end of the line.
pub fn read_password(from: impl Read) -> Result<Secret, String> {
    let mut b = Secret(Vec::with_capacity(LONGEST + 1));
    from.take(LONGEST as u64 + 1).read_to_end(&mut b.0).map_err(|e| e.to_string())?;
    if b.0.last() == Some(&b'\n') {
        b.0.pop();
    }
    if b.0.is_empty() || b.0.len() > LONGEST { Err("no password, or it is too long".into()) } else { Ok(b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A password check in memory.
    #[derive(Default)]
    struct Fake {
        set: Vec<(u32, u8, Vec<u8>)>,
        tries: u32,
        wait: bool,
    }

    impl Checks for Fake {
        fn enroll(&mut self, user: u32, password: &[u8]) -> Result<[u8; HANDLE_LEN], Refused> {
            let n = self.set.len() as u8 + 1;
            self.set.push((user, n, password.into()));
            Ok([n; HANDLE_LEN])
        }
        fn verify(&mut self, user: u32, challenge: u64, handle: &[u8; HANDLE_LEN], password: &[u8]) -> Result<[u8; TOKEN_LEN], Refused> {
            self.tries += 1;
            if self.wait {
                return Err(Refused::Wait(Duration::from_secs(30)));
            }
            let (_, n, p) = self.set.iter().rfind(|s| s.0 == user).ok_or(Refused::Wrong)?;
            if *n != handle[0] || p != password {
                return Err(Refused::Wrong);
            }
            let mut t = [0; TOKEN_LEN];
            t[1..9].copy_from_slice(&challenge.to_le_bytes());
            Ok(t)
        }
    }

    #[test]
    fn numbers_far_from_android() {
        assert_eq!(user(1000), Some(0x4600_03e8));
        assert_eq!(user(0xff_ffff), None);
        assert_eq!(uid("root"), Some(0));
        assert_eq!(uid("nobody-of-this-name"), None);
    }

    #[test]
    fn the_password_is_set_once_and_again_when_it_changes() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("a/b");
        let mut f = Fake::default();
        for (password, sets) in [("one", 1), ("one", 1), ("two", 2), ("two", 2)] {
            let t = permission(&folder, &mut f, 5, password.as_bytes(), 0x77).unwrap();
            assert_eq!((t[1], f.set.len()), (0x77, sets), "{password}");
        }
        // Damaged file.
        std::fs::write(handle_file(&folder, 5), "x").unwrap();
        permission(&folder, &mut f, 5, b"two", 1).unwrap();
        assert_eq!(f.set.len(), 3);
    }

    #[test]
    fn no_new_password_while_one_has_to_wait() {
        let d = tempfile::tempdir().unwrap();
        let mut f = Fake::default();
        permission(d.path(), &mut f, 5, b"one", 1).unwrap();
        f.wait = true;
        assert_eq!(permission(d.path(), &mut f, 5, b"two", 1), Err(Refused::Wait(Duration::from_secs(30))));
        assert_eq!(f.set.len(), 1);
    }

    #[test]
    fn nothing_is_set_when_the_handle_cannot_be_kept() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("file"), "").unwrap();
        let mut f = Fake::default();
        assert!(matches!(permission(&d.path().join("file/x"), &mut f, 5, b"one", 1), Err(Refused::Broken(_))));
        assert!(f.set.is_empty());
    }

    #[test]
    fn a_proof_is_for_one_account() {
        let g = Gatekeeper::new(Path::new("/nowhere"));
        assert!(!g.proved("anna"));
        assert!(g.pass(1).is_err());
        g.prove("anna", Secret(b"x".to_vec()));
        assert_eq!((g.proved("anna"), g.proved("bob")), (true, false));
        if let Some(p) = &mut *lock(&g.proof) {
            p.until = Instant::now();
        }
        assert!(!g.proved("anna"));
        assert!(lock(&g.proof).is_none());
    }

    #[test]
    fn passwords_from_a_pipe() {
        assert_eq!(read_password(&b"a b\n"[..]).unwrap().0, b"a b");
        assert!(read_password(&b"\n"[..]).is_err());
        assert!(read_password(&[b'x'; LONGEST + 1][..]).is_err());
        assert_eq!(read_password(&[b'x'; LONGEST][..]).unwrap().0.len(), LONGEST);
    }
}
