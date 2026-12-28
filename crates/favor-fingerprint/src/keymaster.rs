//! The key application of the secure world. The boot loader starts it on every start of the
//! device; here it is only asked. It holds the password check too (gatekeeper).
//!
//! There is no way here to send it a command of one's own choice: it also has commands that
//! erase the keys of the device for good. The version of the system and the state of the boot
//! loader are never told to it: that is for the boot loader, and a wrong one would make the keys
//! of Android useless.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::board;
use crate::listen::{listen, word, Listen};
use crate::qsee::{self, Offered};
use crate::tee::{Arg, Object, Tee, TeeError};

const APPS: u32 = 151;
const INTERFACE: u32 = 150;
const NAME: &str = "keymaster64";

const GET_VERSION: u32 = 0x200;
const TOKEN_KEY: u32 = 0x205;
const SHARING_PARAMETERS: u32 = 0x220e;
const SHARE_KEY: u32 = 0x220f;
const ENROLL: u32 = 0x21001;
const VERIFY: u32 = 0x21002;

/// Names of the values in requests and answers.
const USER: u64 = 3;
const CHALLENGE: u64 = 4;
const HANDLE: u64 = 6;
const NEW_PASSWORD: u64 = 8;
const PASSWORD: u64 = 9;
const TOKEN: [u64; 7] = [0xb, CHALLENGE, 0xc, 0xd, 0xe, 0xf, 0x10];
const SEED: u64 = 0x29;
const NONCE: u64 = 0x2a;
const PARAMETERS: u64 = 0x2b;

/// What the password check gives out for a password and wants back with it.
pub const HANDLE_LEN: usize = 58;
/// The permission: Android's hardware auth token.
pub const TOKEN_LEN: usize = 69;
/// The key of the permissions, readable only by the application of the reader.
pub const KEY_LEN: usize = 0x100;

const VERIFICATION_FAILED: i32 = -30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    Wrong,
    /// Too many wrong ones.
    Wait(Duration),
    Broken(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wrong => f.write_str("the secure world does not accept the password"),
            Self::Wait(t) => write!(f, "too many wrong passwords, wait {} s", t.as_secs().max(1)),
            Self::Broken(why) => f.write_str(why),
        }
    }
}

impl From<TeeError> for Refused {
    fn from(e: TeeError) -> Self {
        Self::Broken(e.to_string())
    }
}

/// Bytes that are wiped when they are no longer needed.
pub struct Secret(pub Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        for b in &mut self.0 {
            // SAFETY: a valid byte of ours; volatile, so that it is not left out as useless.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

// ---- the values: a CBOR map with numbers as names ----

enum Value<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

fn head(out: &mut Vec<u8>, kind: u8, n: u64) {
    let b = n.to_be_bytes();
    match n {
        0..=23 => out.push(kind << 5 | n as u8),
        24..=0xff => out.extend([kind << 5 | 24, b[7]]),
        0x100..=0xffff => {
            out.push(kind << 5 | 25);
            out.extend(&b[6..]);
        }
        0x1_0000..=0xffff_ffff => {
            out.push(kind << 5 | 26);
            out.extend(&b[4..]);
        }
        _ => {
            out.push(kind << 5 | 27);
            out.extend(b);
        }
    }
}

fn request(command: u32, map: &[(u64, Value<'_>)]) -> Secret {
    // Room for all, so that no copy of a password stays behind in freed memory.
    let mut out = Vec::with_capacity(64 + map.iter().map(|(_, v)| if let Value::Bytes(b) = v { 20 + b.len() } else { 20 }).sum::<usize>());
    out.extend(command.to_le_bytes());
    head(&mut out, 5, map.len() as u64);
    for (name, value) in map {
        head(&mut out, 0, *name);
        match value {
            Value::Number(n) => head(&mut out, 0, *n),
            Value::Bytes(b) => {
                head(&mut out, 2, b.len() as u64);
                out.extend_from_slice(b);
            }
        }
    }
    Secret(out)
}

struct Answer(Vec<(u64, u64, Vec<u8>)>);

impl Answer {
    fn read(b: &[u8]) -> Option<Self> {
        let mut at = 0;
        let mut head = |b: &[u8], skip: bool, extra: usize| -> Option<(u8, u64, usize)> {
            if skip {
                at += extra;
                return Some((0, 0, at));
            }
            let first = *b.get(at)?;
            at += 1;
            let n = match first & 31 {
                n @ 0..=23 => u64::from(n),
                n @ 24..=27 => {
                    let len = 1 << (n - 24);
                    let v = b.get(at..at + len)?.iter().fold(0, |v, b| v << 8 | u64::from(*b));
                    at += len;
                    v
                }
                _ => return None,
            };
            Some((first >> 5, n, at))
        };
        let (5, count, _) = head(b, false, 0)? else { return None };
        let mut out = Vec::new();
        for _ in 0..count.min(32) {
            let (0, name, _) = head(b, false, 0)? else { return None };
            match head(b, false, 0)? {
                (0, n, _) => out.push((name, n, Vec::new())),
                (2, n, at) => {
                    let n = usize::try_from(n).ok()?;
                    out.push((name, 0, b.get(at..at.checked_add(n)?)?.to_vec()));
                    head(b, true, n)?;
                }
                _ => return None,
            }
        }
        Some(Self(out))
    }

    fn number(&self, name: u64) -> Option<u64> {
        self.0.iter().find(|v| v.0 == name && v.2.is_empty()).map(|v| v.1)
    }

    fn bytes<const N: usize>(&self, name: u64) -> Option<[u8; N]> {
        self.0.iter().find(|v| v.0 == name)?.2.as_slice().try_into().ok()
    }
}

/// The permission from its parts. Numbers of the processor, except that the kind and the time are
/// big-endian already.
fn token(a: &Answer) -> Option<[u8; TOKEN_LEN]> {
    let [version, challenge, user, authenticator, kind, time, mac] = TOKEN;
    let mut t = [0; TOKEN_LEN];
    t[0] = u8::try_from(a.number(version)?).ok()?;
    t[1..9].copy_from_slice(&a.number(challenge)?.to_le_bytes());
    t[9..17].copy_from_slice(&a.number(user)?.to_le_bytes());
    t[17..25].copy_from_slice(&a.number(authenticator)?.to_le_bytes());
    t[25..29].copy_from_slice(&u32::try_from(a.number(kind)?).ok()?.to_le_bytes());
    t[29..37].copy_from_slice(&a.number(time)?.to_le_bytes());
    t[37..].copy_from_slice(&a.bytes::<32>(mac)?);
    Some(t)
}

/// The password check. Both write to the storage of the secure world.
pub trait Checks {
    /// Sets the password of `user`; whatever was set for this number before is replaced.
    fn enroll(&mut self, user: u32, password: &[u8]) -> Result<[u8; HANDLE_LEN], Refused>;
    /// A permission for `challenge`, if the password is right.
    fn verify(&mut self, user: u32, challenge: u64, handle: &[u8; HANDLE_LEN], password: &[u8]) -> Result<[u8; TOKEN_LEN], Refused>;
}

pub struct Keymaster {
    way: Box<dyn Way>,
}

/// How the application takes requests; what is in them is the same.
trait Way: Send + Sync {
    /// Offers a listener, before the first request.
    fn serve(&mut self, id: u32, block: usize, listener: Box<dyn Listen>) -> Result<(), TeeError>;
    fn call(&self, what: &'static str, request: &[u8], out: &mut [u8]) -> Result<(), TeeError>;
    /// Whether a question about a user that is not there wants to write.
    fn notes_strangers(&self) -> bool;
}

/// The interface of the running application. It is never loaded or unloaded here.
struct Interface {
    interface: Object,
    tee: Arc<Tee>,
    listening: Option<Object>,
    _from: [Object; 3],
}

impl Interface {
    fn open(tee: &Arc<Tee>) -> Result<Self, TeeError> {
        let client = tee.client()?;
        let apps = client.get("list of applications", 0, &mut [Arg::In(&APPS.to_ne_bytes()), Arg::New])?;
        let app = apps.get("keymaster64", 0, &mut [Arg::In(NAME.as_bytes()), Arg::New])?;
        let interface = app.get("interface of keymaster64", 0, &mut [Arg::In(&INTERFACE.to_ne_bytes()), Arg::New])?;
        Ok(Self { interface, tee: tee.clone(), listening: None, _from: [app, apps, client] })
    }
}

impl Way for Interface {
    fn serve(&mut self, id: u32, block: usize, listener: Box<dyn Listen>) -> Result<(), TeeError> {
        self.listening = Some(listen(&self.tee, id, block, listener)?);
        Ok(())
    }

    fn call(&self, what: &'static str, request: &[u8], out: &mut [u8]) -> Result<(), TeeError> {
        self.interface.call(what, 0, &mut [Arg::In(request), Arg::Out(out, 0)]).map(|_| ())
    }

    fn notes_strangers(&self) -> bool {
        false
    }
}

/// The older call, as Android asks there. The listener is offered for each request alone.
#[derive(Default)]
struct OlderCall(Mutex<Option<Offered>>);

impl Way for OlderCall {
    fn serve(&mut self, id: u32, block: usize, listener: Box<dyn Listen>) -> Result<(), TeeError> {
        self.0 = Mutex::new(Some(Offered { id, block, listener }));
        Ok(())
    }

    fn call(&self, what: &'static str, request: &[u8], out: &mut [u8]) -> Result<(), TeeError> {
        let mut offered = self.0.lock().unwrap_or_else(|e| e.into_inner());
        qsee::ask(NAME, request, out, offered.as_mut()).map_err(|e| TeeError::Io(what, e))
    }

    fn notes_strangers(&self) -> bool {
        true
    }
}

impl Keymaster {
    /// The running application, by the way of this device.
    pub fn open(tee: &Arc<Tee>) -> Result<Self, TeeError> {
        let way: Box<dyn Way> = if board::older_call() { Box::new(OlderCall::default()) } else { Box::new(Interface::open(tee)?) };
        Ok(Self { way })
    }

    /// Offers it a listener, before the first request.
    pub fn serve(&mut self, id: u32, block: usize, listener: Box<dyn Listen>) -> Result<(), TeeError> {
        self.way.serve(id, block, listener)
    }

    /// Whether a question about a user that is not there wants to write.
    pub fn notes_strangers(&self) -> bool {
        self.way.notes_strangers()
    }

    /// The version it states of itself: two pairs of numbers. Its storage must be reachable
    /// ([`crate::rpmb`]): it opens the storage before the first answer that needs it, and when
    /// that fails it refuses all work until the next start of the device.
    pub fn version(&self) -> Result<[u32; 4], TeeError> {
        let mut out = [0; 20];
        self.way.call("version", &GET_VERSION.to_le_bytes(), &mut out)?;
        match word(&out, 0) {
            0 => Ok([word(&out, 4), word(&out, 8), word(&out, 12), word(&out, 16)]),
            e => Err(TeeError::Other(format!("keymaster64: version: error {}", e as i32))),
        }
    }

    fn ask(&self, what: &'static str, command: u32, map: &[(u64, Value<'_>)]) -> Result<Answer, Refused> {
        let q = request(command, map);
        let mut out = vec![0; 0x1000];
        self.way.call(what, &q.0, &mut out)?;
        match word(&out, 0) as i32 {
            0 => {}
            VERIFICATION_FAILED => return Err(Refused::Wrong),
            ms if ms > 0 => return Err(Refused::Wait(Duration::from_millis(ms as u64))),
            e => return Err(Refused::Broken(format!("keymaster64: {what}: error {e}"))),
        }
        let len = word(&out, 4) as usize;
        let answer = out.get(8..8usize.saturating_add(len)).and_then(Answer::read);
        answer.ok_or_else(|| Refused::Broken(format!("keymaster64: {what}: the answer is not understood")))
    }

    /// Lets the applications of the secure world agree on the key that signs permissions, as
    /// Android does on every start. It lives in memory until the next start, whichever system comes
    /// then; the storage is not needed. Asked again, it is the same key.
    pub fn share_key(&self) -> Result<(), Refused> {
        let own = self.ask("parameters of the common key", SHARING_PARAMETERS, &[])?;
        let not = || Refused::Broken("keymaster64: no parameters of the common key".into());
        let mut all = own.bytes::<32>(SEED).ok_or_else(not)?.to_vec();
        all.extend(own.bytes::<32>(NONCE).ok_or_else(not)?);
        self.ask("common key", SHARE_KEY, &[(PARAMETERS, Value::Bytes(&all))]).map(|_| ())
    }

    /// The key, encrypted for the application of the reader, which has to run already. Handed on
    /// as it is.
    pub fn token_key(&self) -> Result<Secret, Refused> {
        const FINGERPRINT: u32 = 2;
        let mut q = TOKEN_KEY.to_le_bytes().to_vec();
        q.extend(FINGERPRINT.to_le_bytes());
        let mut out = Secret(vec![0; KEY_LEN]);
        self.way.call("key of the permissions", &q, &mut out.0)?;
        match word(&out.0, 0) {
            0 => Ok(out),
            // QTEE does not find the application it is for.
            0xff00_0ffc => Err(Refused::Broken("keymaster64: the application of the reader does not run".into())),
            e => Err(Refused::Broken(format!("keymaster64: key of the permissions: error {}", e as i32))),
        }
    }
}

impl Checks for Keymaster {
    fn enroll(&mut self, user: u32, password: &[u8]) -> Result<[u8; HANDLE_LEN], Refused> {
        let a = self.ask("setting the password", ENROLL, &[(USER, Value::Number(user.into())), (NEW_PASSWORD, Value::Bytes(password))])?;
        a.bytes(HANDLE).ok_or_else(|| Refused::Broken("keymaster64: no handle for the password".into()))
    }

    fn verify(&mut self, user: u32, challenge: u64, handle: &[u8; HANDLE_LEN], password: &[u8]) -> Result<[u8; TOKEN_LEN], Refused> {
        let map = [
            (USER, Value::Number(user.into())),
            (CHALLENGE, Value::Number(challenge)),
            (HANDLE, Value::Bytes(handle)),
            (PASSWORD, Value::Bytes(password)),
        ];
        let a = self.ask("password check", VERIFY, &map)?;
        token(&a).filter(|t| t[1..9] == challenge.to_le_bytes()).ok_or_else(|| Refused::Broken("keymaster64: no permission in the answer".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        let r = request(ENROLL, &[(USER, Value::Number(0x4600_03e8)), (NEW_PASSWORD, Value::Bytes(&[7; 30]))]);
        let mut want = vec![0x01, 0x10, 0x02, 0x00, 0xa2, 0x03, 0x1a, 0x46, 0x00, 0x03, 0xe8, 0x08, 0x58, 30];
        want.extend([7; 30]);
        assert_eq!(r.0, want);
        assert!(r.0.capacity() >= r.0.len());
        assert_eq!(request(SHARING_PARAMETERS, &[]).0, [0x0e, 0x22, 0, 0, 0xa0]);
    }

    #[test]
    fn a_permission() {
        let mac = [9; 32];
        let parts = [
            (0xb, Value::Number(0)),
            (4, Value::Number(0x1122_3344_5566_7788)),
            (0xc, Value::Number(u64::MAX)),
            (0xd, Value::Number(0)),
            (0xe, Value::Number(0x0100_0000)),
            (0xf, Value::Number(0x0201)),
            (0x10, Value::Bytes(&mac)),
        ];
        let b = request(0, &parts);
        let t = token(&Answer::read(&b.0[4..]).unwrap()).unwrap();
        assert_eq!(t[..9], [0, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]);
        assert_eq!((&t[9..17], &t[17..25]), (&[0xff; 8][..], &[0; 8][..]));
        // Kind 1, the password, big-endian.
        assert_eq!((&t[25..29], &t[29..37], &t[37..]), (&[0, 0, 0, 1][..], &[1, 2, 0, 0, 0, 0, 0, 0][..], &mac[..]));
        assert!(token(&Answer::read(&request(0, &parts[..6]).0[4..]).unwrap()).is_none());
    }

    #[test]
    fn broken_answers() {
        let whole = request(0, &[(1, Value::Bytes(&[1; 40])), (2, Value::Number(1 << 40))]).0[4..].to_vec();
        assert!(Answer::read(&whole).is_some());
        for n in 0..whole.len() {
            assert!(Answer::read(&whole[..n]).is_none(), "{n}");
        }
        assert!(Answer::read(&[0xa1, 1, 0x5b, 255, 255, 255, 255, 255, 255, 255, 255]).is_none());
        assert!(Answer::read(&[0x80]).is_none());
    }
}
