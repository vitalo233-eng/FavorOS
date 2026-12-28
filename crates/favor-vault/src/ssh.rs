//! SSH keys in the format OpenSSH itself writes (`openssh-key-v1`).

use crate::store::random;
use crate::VaultError;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use ring::signature::{Ed25519KeyPair, KeyPair};
use zeroize::Zeroizing;

const BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
const END: &str = "-----END OPENSSH PRIVATE KEY-----";
const MAGIC: &[u8] = b"openssh-key-v1\0";
const TYPE: &[u8] = b"ssh-ed25519";

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// One line without what would break the format of the public key.
fn clean_comment(c: &str) -> String {
    c.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string()
}

fn public_line(blob: &[u8], kind: &str, comment: &str) -> String {
    format!("{kind} {} {comment}", STANDARD.encode(blob)).trim_end().to_string()
}

fn encode(seed: &[u8; 32], comment: &str) -> Result<(String, String), VaultError> {
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| VaultError::Crypto)?;
    let public = pair.public_key().as_ref();
    let comment = clean_comment(comment);
    let mut blob = Vec::with_capacity(51);
    put(&mut blob, TYPE);
    put(&mut blob, public);

    let mut inner = Zeroizing::new(Vec::with_capacity(256 + comment.len()));
    let check: [u8; 4] = random()?;
    inner.extend_from_slice(&check);
    inner.extend_from_slice(&check);
    put(&mut inner, TYPE);
    put(&mut inner, public);
    inner.extend_from_slice(&64u32.to_be_bytes());
    inner.extend_from_slice(seed);
    inner.extend_from_slice(public);
    put(&mut inner, comment.as_bytes());
    let mut n = 1u8;
    while inner.len() % 8 != 0 {
        inner.push(n);
        n += 1;
    }

    let mut all = Zeroizing::new(Vec::with_capacity(512 + comment.len()));
    all.extend_from_slice(MAGIC);
    put(&mut all, b"none");
    put(&mut all, b"none");
    put(&mut all, b"");
    all.extend_from_slice(&1u32.to_be_bytes());
    put(&mut all, &blob);
    put(&mut all, &inner);

    let body = Zeroizing::new(STANDARD.encode(&*all));
    let mut text = String::with_capacity(body.len() + body.len() / 70 + 100);
    text.push_str(BEGIN);
    for line in body.as_bytes().chunks(70) {
        text.push('\n');
        text.push_str(std::str::from_utf8(line).unwrap_or_default());
    }
    text.push('\n');
    text.push_str(END);
    text.push('\n');
    Ok((text, public_line(&blob, "ssh-ed25519", &comment)))
}

/// A new Ed25519 key: the private file and the public line.
pub fn generate(comment: &str) -> Result<(String, String), VaultError> {
    let seed = Zeroizing::new(random::<32>()?);
    encode(&seed, comment)
}

/// The first version of the vault kept keys as PKCS#8 in hex, which no program takes.
pub fn from_pkcs8_hex(text: &str, comment: &str) -> Option<(String, String)> {
    if text.len() < 96 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let der = Zeroizing::new(hex::decode(text).ok()?);
    // OCTET STRING of 34 bytes with an OCTET STRING of 32 in it: the seed of Ed25519.
    let at = der.windows(4).position(|w| w == [0x04, 0x22, 0x04, 0x20])? + 4;
    let seed = Zeroizing::new(<[u8; 32]>::try_from(der.get(at..at + 32)?).ok()?);
    encode(&seed, comment).ok()
}

fn take<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
    let v = b.get(4..4usize.checked_add(n)?)?;
    *b = &b[4 + n..];
    Some(v)
}

/// The public line of a private key in the format of OpenSSH, one with a passphrase too.
pub fn public_of(private: &str, comment: &str) -> Option<String> {
    let body: Zeroizing<String> = Zeroizing::new(private.lines().map(str::trim).filter(|l| !l.starts_with("-----")).collect());
    if !private.contains(BEGIN) {
        return None;
    }
    let raw = Zeroizing::new(STANDARD.decode(body.as_bytes()).ok()?);
    let mut b = raw.strip_prefix(MAGIC)?;
    for _ in 0..3 {
        take(&mut b)?;
    }
    b = b.get(4..)?;
    let blob = take(&mut b)?;
    let kind = std::str::from_utf8(take(&mut &*blob)?).ok()?;
    kind.bytes().all(|c| c.is_ascii_alphanumeric() || b"-@.".contains(&c)).then(|| public_line(blob, kind, &clean_comment(comment)))
}

/// Text of a private key of any kind OpenSSH reads.
pub fn is_private_key(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("-----BEGIN ") && t.contains("PRIVATE KEY-----") && t.contains("-----END ")
}

/// `SHA256:…` as `ssh` shows it.
pub fn fingerprint(public: &str) -> Option<String> {
    let blob = STANDARD.decode(public.split_whitespace().nth(1)?).ok()?;
    Some(format!("SHA256:{}", STANDARD_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, &blob))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_key_is_read_back() {
        let (private, public) = generate("alex@pc\nevil line").unwrap();
        assert!(public.starts_with("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5") && public.ends_with(" alex@pc evil line"));
        assert_eq!(public.lines().count(), 1);
        assert_eq!(public_of(&private, "alex@pc evil line").as_deref(), Some(public.as_str()));
        assert!(is_private_key(&private));
        assert!(fingerprint(&public).unwrap().starts_with("SHA256:"));
        assert_ne!(generate("").unwrap().0, private);
    }

    /// OpenSSH itself accepts the file and names the same public key.
    #[test]
    fn openssh_takes_the_key() {
        if std::process::Command::new("ssh-keygen").arg("-?").output().is_err() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        for comment in ["", "a", "alex@favor", "имя с пробелом"] {
            let (private, public) = generate(comment).unwrap();
            let f = d.path().join(format!("k{}", comment.len()));
            crate::store::write_new_private(&f, private.as_bytes()).unwrap();
            let out = std::process::Command::new("ssh-keygen").arg("-y").arg("-P").arg("").arg("-f").arg(&f).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), public);
            let fp = std::process::Command::new("ssh-keygen").arg("-l").arg("-f").arg(&f).output().unwrap();
            assert!(String::from_utf8_lossy(&fp.stdout).contains(&fingerprint(&public).unwrap()));
        }
        // And a key made by OpenSSH with a passphrase shows its public half here.
        let f = d.path().join("other");
        let made = std::process::Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "phrase", "-C", "c", "-f"]).arg(&f).status().unwrap();
        assert!(made.success());
        let public = std::fs::read_to_string(d.path().join("other.pub")).unwrap();
        assert_eq!(public_of(&std::fs::read_to_string(&f).unwrap(), "c").unwrap(), public.trim_end());
    }

    #[test]
    fn broken_keys_do_not_panic() {
        assert!(from_pkcs8_hex("zz", "").is_none() && from_pkcs8_hex(&"00".repeat(60), "").is_none());
        assert!(from_pkcs8_hex(&format!("{}04220420aa", "00".repeat(60)), "").is_none());
        for bad in ["", BEGIN, "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEA/////w==\n-----END OPENSSH PRIVATE KEY-----"] {
            assert!(public_of(bad, "").is_none());
        }
        assert!(fingerprint("x").is_none());
    }
}
