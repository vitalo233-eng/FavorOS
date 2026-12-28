//! favor-modem — starts the modem of a Snapdragon phone.
//!
//! The modem will not run without two services of the main processor: its own partitions (read
//! here, never written) and files. It stops with this program.
//!
//!   favor-modem           starts and serves it
//!   favor-modem --status  says whether there is a SIM card and a network
//!   favor-modem --online  turns the radio on

mod card;
mod files;
mod qrtr;
mod status;
mod storage;

use std::io::{Error, Result};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;

fn modem() -> Result<PathBuf> {
    std::fs::read_dir("/sys/class/remoteproc")?
        .flatten()
        .map(|e| e.path())
        .find(|p| std::fs::read_to_string(p.join("name")).is_ok_and(|n| n.trim() == "modem"))
        .ok_or_else(|| Error::other("no modem here"))
}

fn run() -> Result<()> {
    let modem = modem()?;
    let image = std::fs::read_to_string(modem.join("firmware"))?;
    let folder = Path::new("/lib/firmware").join(Path::new(image.trim()).parent().unwrap_or(Path::new("")));
    let storage = storage::start()?;
    let files = files::start(files::Places { firmware: folder, notes: "/run/favoros/modem".into() })?;
    let (tx, ended) = mpsc::channel();
    let t = tx.clone();
    std::thread::spawn(move || t.send(storage()));
    std::thread::spawn(move || tx.send(files()));
    let state = modem.join("state");
    if std::fs::read_to_string(&state)?.trim() == "offline" {
        std::fs::write(&state, "start")?;
    }
    std::thread::spawn(card::follow);
    println!("favor-modem: started");
    let end = ended.recv().unwrap_or_else(Error::other);
    let _ = std::fs::write(&state, "stop");
    Err(end)
}

fn main() -> ExitCode {
    let done = match std::env::args().nth(1).as_deref() {
        None => run(),
        Some("--status") => status::print(),
        Some("--online") => status::online(),
        Some(_) => Err(Error::other("usage: favor-modem [--status | --online]")),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("favor-modem: {e}");
            ExitCode::FAILURE
        }
    }
}
