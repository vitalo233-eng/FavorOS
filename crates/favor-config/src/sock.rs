//! Unix sockets only their owner may open.

use std::{
    io,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixListener},
    },
    path::Path,
};

/// Binds a listening socket with mode `0600` from its first moment. The mode comes from the socket
/// itself, not from umask: that belongs to the whole process, and files and folders other threads
/// made at that moment lost their permissions.
pub fn bind_private(path: &Path) -> io::Result<UnixListener> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: plain libc calls on a descriptor owned here; `addr` is zeroed and the path is copied
    // within `sun_path`, leaving its final NUL.
    unsafe {
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "socket path"));
        }
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (to, from) in addr.sun_path.iter_mut().zip(bytes) {
            *to = *from as libc::c_char;
        }
        let len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
        if libc::fchmod(raw, 0o600) != 0
            || libc::bind(raw, std::ptr::addr_of!(addr).cast(), len) != 0
            || libc::listen(raw, 128) != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(UnixListener::from(fd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::{fs::PermissionsExt, net::UnixStream},
    };

    #[test]
    fn private_socket_is_owner_only_and_works() {
        let path = std::env::temp_dir().join(format!("favor-sock-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let l = bind_private(&path).expect("bind");
        assert_eq!(std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777, 0o600);
        let mut c = UnixStream::connect(&path).expect("connect");
        c.write_all(b"hi").expect("write");
        drop(c);
        let mut got = String::new();
        l.accept().expect("accept").0.read_to_string(&mut got).expect("read");
        assert_eq!(got, "hi");
        assert!(bind_private(&path).is_err());
        let _ = std::fs::remove_file(&path);
        assert!(bind_private(Path::new(&"x".repeat(200))).is_err());
    }
}
