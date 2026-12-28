//! `favor-filetransfer PATH...` — hands files to a sandboxed (Flatpak) program that a file was
//! dropped or pasted into, the way GTK and Qt do it: registers the files with the document portal
//! (`org.freedesktop.portal.FileTransfer`) and prints the transfer key, which the compositor
//! offers as `application/vnd.portal.filetransfer`. The receiver exchanges the key for paths it
//! can open (`/run/user/<uid>/doc/…`).
//!
//! The portal ends a transfer when its owner leaves the bus, so this stays connected until the
//! receiver has taken the files (`TransferClosed`) or for at most ten minutes. Runs as the
//! desktop user (the compositor starts it with `favor-box as-user`).

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{FromRawFd, OwnedFd};
use std::time::Duration;
use zbus::zvariant::{Fd, Value};

const DEST: &str = "org.freedesktop.portal.Documents";
const PATH: &str = "/org/freedesktop/portal/documents";
const IFACE: &str = "org.freedesktop.portal.FileTransfer";

fn main() {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        eprintln!("usage: favor-filetransfer PATH...");
        std::process::exit(2);
    }
    match run(&paths) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("favor-filetransfer: {e}");
            std::process::exit(1);
        }
    }
}

fn run(paths: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let conn = zbus::blocking::Connection::session()?;
    let proxy = zbus::blocking::Proxy::new(&conn, DEST, PATH, IFACE)?;
    // Subscribe before the key exists anywhere, so the close cannot be missed.
    let closed = proxy.receive_signal("TransferClosed")?;
    let mut opts: HashMap<&str, Value> = HashMap::new();
    opts.insert("writable", Value::from(false));
    opts.insert("autostop", Value::from(true));
    let key: String = proxy.call("StartTransfer", &(opts,))?;

    let files: Vec<OwnedFd> = paths
        .iter()
        .map(|p| {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc_o_path())
                .open(p)
                .map(OwnedFd::from)
        })
        .collect::<Result<_, _>>()?;
    // The portal takes at most 16 descriptors a call.
    for chunk in files.chunks(16) {
        let fds: Vec<Fd> = chunk.iter().map(Fd::from).collect();
        let none: HashMap<&str, Value> = HashMap::new();
        proxy.call::<_, _, ()>("AddFiles", &(key.as_str(), fds, none))?;
    }

    // Hand the key over and close stdout: the receiver reads until end of file.
    {
        let mut out = std::io::stdout().lock();
        out.write_all(key.as_bytes())?;
        out.flush()?;
    }
    // SAFETY: fd 1 is ours and nothing writes to stdout after this.
    drop(unsafe { OwnedFd::from_raw_fd(1) });

    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(600));
        std::process::exit(0);
    });
    for msg in closed {
        if msg.body().deserialize::<String>().is_ok_and(|k| k == key) {
            break;
        }
    }
    Ok(())
}

use std::os::unix::fs::OpenOptionsExt;

/// `O_PATH`: the portal only needs to know which file, not to read it through this descriptor.
fn libc_o_path() -> i32 {
    0o10000000
}
