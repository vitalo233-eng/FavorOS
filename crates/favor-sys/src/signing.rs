//! Ed25519 signatures on update manifests.
//!
//! Every release signs its chunk index (`updates/index/<ver>.json`) and `SHA256SUMS.txt`
//! (`os-builder/publish-home-server.sh`, private key kept off the repository). Those two files
//! carry the SHA-256 of every chunk and of the whole image, so a valid signature on them
//! covers the image. The check runs through the system `openssl`; anything missing or wrong
//! refuses the update.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::Command;

/// Public keys that may sign FavorOS updates (PEM, SubjectPublicKeyInfo). A new key is added
/// here one release before the old one is dropped.
pub const UPDATE_PUBLIC_KEYS: &[&str] = &["-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEATIJPsrKbyHOjkJ9fOJy6E+VSSE3wqxGu9KyXnYRHOos=
-----END PUBLIC KEY-----
"];

/// Decodes a detached signature file: 64 bytes as hex (whitespace ignored).
pub fn parse_signature(text: &str) -> Result<Vec<u8>, String> {
    let hex: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if hex.len() != 128 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("malformed update signature".into());
    }
    Ok((0..64).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect())
}

/// Checks `sig_text` (hex) over `data` against the built-in keys.
pub fn verify_update_signature(data: &[u8], sig_text: &str) -> Result<(), String> {
    #[cfg(test)]
    if let Some((_, public)) = test_key::get() {
        if verify_with_keys(data, sig_text, &[public.as_str()]).is_ok() {
            return Ok(());
        }
    }
    verify_with_keys(data, sig_text, UPDATE_PUBLIC_KEYS)
}

/// Test-only release key: `sign_file_for_tests` writes `<file>.sig` with it, and
/// `verify_update_signature` accepts it in test builds.
#[cfg(test)]
pub(crate) mod test_key {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::OnceLock;

    static KEY: OnceLock<Option<(PathBuf, String)>> = OnceLock::new();

    pub(crate) fn get() -> Option<&'static (PathBuf, String)> {
        KEY.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("favor-test-signing-{}", std::process::id()));
            std::fs::create_dir_all(&dir).ok()?;
            let key = dir.join("k.pem");
            if !key.is_file() {
                Command::new(super::openssl_bin()).args(["genpkey", "-algorithm", "ed25519", "-out"]).arg(&key).status().ok()?.success().then_some(())?;
            }
            let out = Command::new(super::openssl_bin()).args(["pkey", "-pubout", "-in"]).arg(&key).output().ok()?;
            Some((key, String::from_utf8(out.stdout).ok()?))
        })
        .as_ref()
    }

    pub(crate) fn sign_file_for_tests(path: &Path) {
        let (key, _) = get().expect("openssl for the test key");
        let out = Command::new(super::openssl_bin()).args(["pkeyutl", "-sign", "-rawin", "-inkey"]).arg(key).arg("-in").arg(path).output().unwrap();
        assert!(out.status.success());
        let hex: String = out.stdout.iter().map(|b| format!("{b:02x}")).collect();
        let mut sig = path.as_os_str().to_owned();
        sig.push(".sig");
        std::fs::write(sig, hex).unwrap();
    }
}

pub fn verify_with_keys(data: &[u8], sig_text: &str, keys: &[&str]) -> Result<(), String> {
    let sig = parse_signature(sig_text)?;
    let dir = work_dir()?;
    let result = (|| {
        let data_path = dir.join("data");
        let sig_path = dir.join("sig");
        write_private(&data_path, data)?;
        write_private(&sig_path, &sig)?;
        for (i, key) in keys.iter().enumerate() {
            let key_path = dir.join(format!("key{i}.pem"));
            write_private(&key_path, key.as_bytes())?;
            let status = Command::new(openssl_bin())
                .args(["pkeyutl", "-verify", "-pubin", "-rawin", "-inkey"])
                .arg(&key_path)
                .arg("-in")
                .arg(&data_path)
                .arg("-sigfile")
                .arg(&sig_path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map_err(|e| format!("openssl: {e}"))?;
            if status.success() {
                return Ok(());
            }
        }
        Err("update signature does not match".to_string())
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

fn openssl_bin() -> &'static str {
    if std::path::Path::new("/usr/bin/openssl").is_file() { "/usr/bin/openssl" } else { "openssl" }
}

fn work_dir() -> Result<PathBuf, String> {
    let base = if std::path::Path::new("/run").is_dir() && unsafe { libc::geteuid() } == 0 {
        PathBuf::from("/run")
    } else {
        std::env::temp_dir()
    };
    for n in 0..16u32 {
        let dir = base.join(format!(
            "favor-sigcheck-{}-{}-{n}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0)
        ));
        let mut b = fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        if b.create(&dir).is_ok() {
            return Ok(dir);
        }
    }
    Err("could not create a folder for the signature check".into())
}

fn write_private(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openssl_ok() -> bool {
        Command::new(openssl_bin()).arg("version").output().map(|o| o.status.success()).unwrap_or(false)
    }

    fn keypair(dir: &std::path::Path) -> (PathBuf, String) {
        let key = dir.join("k.pem");
        assert!(Command::new(openssl_bin()).args(["genpkey", "-algorithm", "ed25519", "-out"]).arg(&key).status().unwrap().success());
        let out = Command::new(openssl_bin()).args(["pkey", "-pubout", "-in"]).arg(&key).output().unwrap();
        (key, String::from_utf8(out.stdout).unwrap())
    }

    fn sign(dir: &std::path::Path, key: &std::path::Path, data: &[u8]) -> String {
        let p = dir.join("d");
        fs::write(&p, data).unwrap();
        let out = Command::new(openssl_bin()).args(["pkeyutl", "-sign", "-rawin", "-inkey"]).arg(key).arg("-in").arg(&p).output().unwrap();
        assert!(out.status.success());
        out.stdout.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn signature_must_match_data_and_key() {
        if !openssl_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (key, public) = keypair(tmp.path());
        let other = tempfile::tempdir().unwrap();
        let (_, other_public) = keypair(other.path());
        let data = b"{\"version\": \"0.6.70\"}";
        let sig = sign(tmp.path(), &key, data);
        assert!(verify_with_keys(data, &sig, &[&public]).is_ok());
        assert!(verify_with_keys(data, &sig, &[&other_public, &public]).is_ok());
        assert!(verify_with_keys(b"{\"version\": \"0.6.71\"}", &sig, &[&public]).is_err());
        assert!(verify_with_keys(data, &sig, &[&other_public]).is_err());
        assert!(verify_with_keys(data, "abcd", &[&public]).is_err());
        assert!(verify_with_keys(data, &sig, UPDATE_PUBLIC_KEYS).is_err());
    }
}
