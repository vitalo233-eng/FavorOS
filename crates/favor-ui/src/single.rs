//! One running copy per person: a second start hands its message to the first.

use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

pub enum Start {
    /// This copy is the first. The lock is held as long as the value lives.
    First(UnixListener, std::fs::File),
    /// Another copy took the message.
    Handed,
    /// No private place for the socket: run without the check.
    Unknown,
}

const MAX_MESSAGE: u64 = 4 << 20;

/// `name` becomes `<dir>/<name>.sock` and `.lock`.
pub fn start(dir: &Path, name: &str, message: &[u8]) -> Start {
    let sock = dir.join(format!("{name}.sock"));
    let Ok(lock) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(format!("{name}.lock")))
    else {
        return Start::Unknown;
    };
    use std::os::fd::AsRawFd;
    // The first copy may be only starting (its socket is not there yet) or just leaving.
    for _ in 0..40 {
        // SAFETY: flock on a descriptor this function owns.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            let _ = std::fs::remove_file(&sock);
            let Ok(l) = UnixListener::bind(&sock) else { return Start::Unknown };
            let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
            return Start::First(l, lock);
        }
        if let Ok(mut s) = UnixStream::connect(&sock) {
            if s.write_all(message).is_ok() {
                return Start::Handed;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Start::Unknown
}

/// Calls `on` in a thread with every message of a later start.
pub fn listen(l: UnixListener, on: impl Fn(Vec<u8>) + Send + 'static) {
    let _ = std::thread::Builder::new().name("single-instance".into()).spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut m = Vec::new();
            let _ = s.take(MAX_MESSAGE).read_to_end(&mut m);
            on(m);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_start_reaches_the_first() {
        let d = tempfile::tempdir().unwrap();
        let Start::First(l, lock) = start(d.path(), "x", b"") else { panic!("first") };
        let (tx, rx) = std::sync::mpsc::channel();
        listen(l, move |m| tx.send(m).unwrap());
        assert!(matches!(start(d.path(), "x", b"a\0b"), Start::Handed));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), b"a\0b");
        drop(lock);
        // The first one ended without cleaning up: its socket does not stop the next.
        assert!(matches!(start(d.path(), "x", b""), Start::First(..)));
        assert!(matches!(start(&d.path().join("missing"), "x", b""), Start::Unknown));
    }
}
