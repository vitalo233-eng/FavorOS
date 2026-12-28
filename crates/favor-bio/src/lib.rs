//! Biometric sign-in of FavorOS. One client for the lock screen, "Run as administrator" and
//! Settings, on every kind of device.
//!
//! - [`reader`]: the fingerprint reader through `net.reactivated.Fprint` (fprintd and libfprint,
//!   or any other service with that interface). Prints stay in the service and in the reader.
//! - [`face`]: a face before the camera, through the `favor-face` program. It only ever unlocks
//!   the screen.
//! - [`policy`]: per person, what a finger may do and the names of the fingers.
//! - [`code`]: a PIN or a pattern in place of the password on the lock screen.
//! - [`tries`]: when only the password will do: after a start and after [`tries::MAX`] wrong tries.
//!
//! Only root talks to the reader: polkit refuses everyone else. Nothing here logs who tried or
//! with what result, and no password is ever kept for a finger to replace.

pub mod code;
pub mod face;
pub mod policy;
pub mod reader;
pub mod tries;

pub use policy::{Finger, Policy, Use};
pub use reader::{enroll, reader, verify, BioError, Event, Hint, Reader, Session};
pub use tries::PasswordFirst;

use std::path::Path;

/// Whether a finger of `login` may be asked for `what` right now. Reads two small files, never
/// the service.
pub fn ready(root: &Path, login: &str, what: Use) -> bool {
    Policy::load(root).allows(login, what) && tries::password_first(root, login).is_none()
}

/// The person is gone from this computer: their prints, names and switches go too, or the next
/// person with the same login would be let in by them. The switches are gone at once; the prints
/// follow in the background, for the reader may be slow to answer.
pub fn forget(root: &Path, login: &str) -> std::thread::JoinHandle<()> {
    let mut policy = Policy::load(root);
    let known = policy.users.remove(login).is_some();
    if known {
        let _ = policy.save(root);
    }
    tries::forget(root, login);
    let _ = code::forget(root, login);
    face::forget(root, login);
    let files = policy::is_plain(login).then(|| root.join(policy::PRINTS).join(login));
    let login = login.to_string();
    std::thread::spawn(move || {
        // The service first: only it can empty the reader's own memory, and it needs the files.
        if known {
            let _ = reader::remove_all(&login);
        }
        if let Some(dir) = files {
            let _ = std::fs::remove_dir_all(dir);
        }
    })
}
