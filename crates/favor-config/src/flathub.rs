//! The key Flathub signs its catalogue with. A device whose clock starts in 1970 registered the
//! repository before the network gave it the time: GnuPG does not take a key made "in the
//! future", Flatpak says nothing, and the store never gets a catalogue. The key is put back
//! whenever it is not there.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub const REMOTE: &str = "flathub";

/// The `.flatpakrepo` files an image brings, in the order they are looked for.
pub const REPO_FILES: [&str; 2] = ["/etc/favoros/flathub.flatpakrepo", "/etc/favor/flathub.flatpakrepo"];

/// The signing key inside a `.flatpakrepo` file.
pub fn signing_key(repo_file: &str) -> Option<Vec<u8>> {
    crate::base64::decode(repo_file.lines().find_map(|l| l.trim().strip_prefix("GPGKey="))?.trim())
}

/// Flathub is registered in `installation` without the key to check it with.
pub fn key_missing(installation: &Path) -> bool {
    let repo = installation.join("repo");
    let config = std::fs::read_to_string(repo.join("config")).unwrap_or_default();
    let mut ours = false;
    let mut verify = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            ours = line == format!("[remote \"{REMOTE}\"]");
        } else if ours {
            verify |= line.replace(' ', "") == "gpg-verify=true";
        }
    }
    verify && std::fs::metadata(repo.join(format!("{REMOTE}.trustedkeys.gpg"))).map_or(true, |m| m.len() == 0)
}

/// Puts the key back if it is missing. `flatpak` is the command without arguments, set up for
/// the owner of `installation`. True when a key was added.
pub fn restore_key(installation: &Path, mut flatpak: Command) -> Result<bool, String> {
    if !key_missing(installation) {
        return Ok(false);
    }
    let key = REPO_FILES
        .iter()
        .find_map(|f| signing_key(&std::fs::read_to_string(f).ok()?))
        .ok_or("the image has no Flathub key")?;
    let mut child = flatpak
        .args(["--user", "remote-modify", "--gpg-import=-", REMOTE])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Closed at the end of the statement: Flatpak reads the key to its end.
    let written = child.stdin.take().map_or(Ok(()), |mut i| i.write_all(&key));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    written.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(!key_missing(installation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_without_its_key_is_noticed() {
        let dir = std::env::temp_dir().join(format!("favor-flathub-{}", std::process::id()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(!key_missing(&dir), "nothing registered yet");
        std::fs::write(repo.join("config"), "[core]\nrepo_version=1\n\n[remote \"other\"]\ngpg-verify=true\n").unwrap();
        assert!(!key_missing(&dir), "another repository");
        std::fs::write(repo.join("config"), "[remote \"flathub\"]\nurl=https://dl.flathub.org/repo/\ngpg-verify=true\n").unwrap();
        assert!(key_missing(&dir));
        std::fs::write(repo.join("flathub.trustedkeys.gpg"), "").unwrap();
        assert!(key_missing(&dir), "an empty key file");
        std::fs::write(repo.join("flathub.trustedkeys.gpg"), "key").unwrap();
        assert!(!key_missing(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_key_of_the_image_is_read() {
        let file = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/flathub.flatpakrepo")).unwrap();
        let key = signing_key(&file).unwrap();
        // An OpenPGP public key packet.
        assert!(key.len() > 1000 && key[0] & 0xbc == 0x98, "{:x}", key[0]);
        assert!(signing_key("[Flatpak Repo]\nTitle=Flathub\n").is_none());
    }
}
