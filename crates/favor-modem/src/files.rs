//! Files for the modem: TFTP over QRTR (service 4096). It takes the settings of carriers from the
//! firmware folder and keeps notes of its own in a folder that is lost at the next start.

use crate::qrtr::{Address, Socket};
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const SERVICE: u32 = 4096;
const RRQ: u16 = 1;
const WRQ: u16 = 2;
const DATA: u16 = 3;
const ACK: u16 = 4;
const ERROR: u16 = 5;
const OACK: u16 = 6;
const NOT_FOUND: u16 = 1;
/// A note of the modem is small; it must not fill the memory.
const WRITTEN_MAX: u64 = 16 << 20;

pub struct Places {
    pub firmware: PathBuf,
    pub notes: PathBuf,
}

impl Places {
    /// The file behind a name of the modem, and whether it may be written.
    fn find(&self, name: &str) -> Option<(PathBuf, bool)> {
        let inside = |root: &Path, rest: &str| {
            let rest = Path::new(rest.trim_start_matches('/'));
            rest.components().all(|c| matches!(c, std::path::Component::Normal(_))).then(|| root.join(rest))
        };
        for p in ["/readonly/firmware/image/", "/readonly/vendor/firmware_mnt/image/", "/readonly/vendor/firmware/"] {
            if let Some(rest) = name.strip_prefix(p) {
                return Some((inside(&self.firmware, rest)?, false));
            }
        }
        Some((inside(&self.notes, name.strip_prefix("/readwrite/")?)?, true))
    }
}

#[derive(Debug, PartialEq, Clone)]
struct Request {
    write: bool,
    name: String,
    block: usize,
    window: u64,
    /// At most this much is wanted; 0: all of it.
    limit: u64,
    seek: u64,
    /// How much is to be written.
    size: Option<u64>,
    /// As they came, to be confirmed.
    options: Vec<(String, u64)>,
}

fn parse(m: &[u8]) -> Option<Request> {
    let write = match u16::from_be_bytes([*m.first()?, *m.get(1)?]) {
        RRQ => false,
        WRQ => true,
        _ => return None,
    };
    let mut words = m[2..].split(|&b| b == 0).map(|w| String::from_utf8_lossy(w).into_owned());
    let name = words.next()?;
    if !words.next()?.eq_ignore_ascii_case("octet") {
        return None;
    }
    let mut r = Request { write, name, block: 512, window: 1, limit: 0, seek: 0, size: None, options: Vec::new() };
    while let (Some(k), Some(v)) = (words.next(), words.next()) {
        let Ok(v) = v.parse::<u64>() else { continue };
        match k.as_str() {
            "blksize" => r.block = usize::try_from(v).ok().filter(|b| (1..=60000).contains(b))?,
            "wsize" => r.window = v.clamp(1, 1024),
            "rsize" => r.limit = v,
            "seek" => r.seek = v,
            "tsize" => r.size = Some(v),
            "timeoutms" => {}
            _ => continue,
        }
        r.options.push((k, v));
    }
    Some(r)
}

fn failure(code: u16, text: &str) -> Vec<u8> {
    [&ERROR.to_be_bytes()[..], &code.to_be_bytes(), text.as_bytes(), &[0]].concat()
}

fn confirm(r: &Request, size: u64) -> Vec<u8> {
    let mut m = OACK.to_be_bytes().to_vec();
    for (k, v) in &r.options {
        let v = if k == "tsize" && !r.write { size } else { *v };
        m.extend_from_slice(format!("{k}\0{v}\0").as_bytes());
    }
    m
}

/// Block `n` (from 1) of what was asked for; empty past the end.
fn block(file: &File, r: &Request, size: u64, n: u64) -> Result<Vec<u8>> {
    let end = if r.limit > 0 { size.min(r.seek + r.limit) } else { size };
    let at = r.seek + (n - 1) * r.block as u64;
    let mut data = vec![0; usize::try_from(end.saturating_sub(at)).unwrap_or(r.block).min(r.block)];
    file.read_exact_at(&mut data, at)?;
    Ok([&DATA.to_be_bytes()[..], &(n as u16).to_be_bytes(), &data].concat())
}

fn head(m: &[u8]) -> Option<(u16, u16)> {
    Some((u16::from_be_bytes([*m.first()?, *m.get(1)?]), u16::from_be_bytes([*m.get(2)?, *m.get(3)?])))
}

fn transfer(places: &Places, r: &Request, to: &Address) -> Result<()> {
    let socket = Socket::new()?;
    socket.patience(Duration::from_secs(10))?;
    let found = places.find(&r.name).filter(|(_, may_write)| *may_write || !r.write);
    let file = found.ok_or(Error::from(ErrorKind::NotFound)).and_then(|(path, _)| {
        if !r.write {
            return File::open(path);
        }
        std::fs::create_dir_all(path.parent().unwrap_or(&places.notes))?;
        File::options().read(true).write(true).create(true).truncate(r.seek == 0).open(path)
    });
    let file = match file.and_then(|f| Ok((f.metadata()?, f))) {
        Ok((m, f)) if m.is_file() => f,
        _ => return socket.send(&failure(NOT_FOUND, "file not found"), to),
    };
    let size = file.metadata()?.len();
    let mut buf = vec![0; 65536];
    if r.write {
        // An acknowledgement of block 0 when there is nothing to confirm.
        let first = if r.options.is_empty() { [ACK.to_be_bytes(), [0, 0]].concat() } else { confirm(r, size) };
        socket.send(&first, to)?;
        let mut n = 0u64;
        let mut written = 0;
        loop {
            let (m, _) = match socket.receive(&mut buf) {
                // Everything announced is there, and the modem says nothing more.
                Err(e) if e.kind() == ErrorKind::WouldBlock && r.size.is_some_and(|s| written >= s) => return Ok(()),
                x => x?,
            };
            let Some((DATA, number)) = head(m) else { return Ok(()) };
            let data = &m[4..];
            if number != (n + 1) as u16 {
                continue;
            }
            let at = r.seek + n * r.block as u64;
            if at + data.len() as u64 > WRITTEN_MAX {
                return socket.send(&failure(3, "disk full"), to);
            }
            file.write_all_at(data, at)?;
            written += data.len() as u64;
            n += 1;
            let last = data.len() < r.block;
            if last || n.is_multiple_of(r.window) {
                socket.send(&[ACK.to_be_bytes(), (n as u16).to_be_bytes()].concat(), to)?;
            }
            if last {
                return Ok(());
            }
        }
    }
    let total = {
        let wanted = size.saturating_sub(r.seek);
        let wanted = if r.limit > 0 { wanted.min(r.limit) } else { wanted };
        // The last block is a short one, if need be an empty one; a part that was asked for by its
        // size ends with it.
        if r.limit > 0 && wanted == r.limit { wanted.div_ceil(r.block as u64) } else { wanted / r.block as u64 + 1 }
    };
    let mut done = 0u64;
    if r.options.is_empty() {
        socket.send(&block(&file, r, size, 1)?, to)?;
    } else {
        socket.send(&confirm(r, size), to)?;
    }
    while done < total {
        let (m, _) = socket.receive(&mut buf)?;
        let Some((ACK, number)) = head(m) else { return Ok(()) };
        // Block numbers wrap around after 65535.
        done += u64::from(number.wrapping_sub(done as u16));
        for n in done + 1..=(done + r.window).min(total) {
            socket.send(&block(&file, r, size, n)?, to)?;
        }
    }
    Ok(())
}

/// Announces the service and returns what runs it.
pub fn start(places: Places) -> Result<impl FnOnce() -> Error + Send> {
    std::fs::create_dir_all(&places.notes)?;
    let socket = Socket::serve(SERVICE, 1)?;
    let places = Arc::new(places);
    Ok(move || {
        let mut buf = vec![0; 65536];
        loop {
            let (m, from) = match socket.receive(&mut buf) {
                Ok(x) => x,
                Err(e) => return e,
            };
            let Some(r) = (!from.is_control()).then(|| parse(m)).flatten() else { continue };
            let places = places.clone();
            std::thread::spawn(move || {
                if let Err(e) = transfer(&places, &r, &from) {
                    eprintln!("favor-modem: {}: {e}", r.name);
                }
            });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_read() {
        let r = parse(b"\0\x01/readonly/firmware/image/a\0octet\0blksize\x007680\0rsize\x00100\0tsize\x000\0wsize\x0010\0new\x001\0").unwrap();
        assert_eq!((r.write, r.name.as_str(), r.block, r.window, r.limit), (false, "/readonly/firmware/image/a", 7680, 10, 100));
        assert_eq!(confirm(&r, 5), b"\0\x06blksize\x007680\0rsize\x00100\0tsize\x005\0wsize\x0010\0");
        assert_eq!(parse(b"\0\x01a\0netascii\0"), None);
        assert_eq!(parse(b"\0\x04\0\x01"), None);
        assert_eq!(parse(b"\0"), None);
    }

    #[test]
    fn only_its_own_folders_are_open() {
        let p = Places { firmware: "/fw".into(), notes: "/notes".into() };
        assert_eq!(p.find("/readonly/firmware/image/modem_pr/x.mbn"), Some(("/fw/modem_pr/x.mbn".into(), false)));
        assert_eq!(p.find("/readwrite/server_check.txt"), Some(("/notes/server_check.txt".into(), true)));
        for bad in ["/etc/shadow", "/readwrite/../etc/shadow", "/readonly/firmware/image/../../x", "readwrite/x"] {
            assert_eq!(p.find(bad), None, "{bad}");
        }
    }

    #[test]
    fn blocks_end_where_the_part_ends() {
        let path = std::env::temp_dir().join(format!("favor-modem-{}", std::process::id()));
        std::fs::write(&path, [1u8; 1000]).unwrap();
        let f = File::open(&path).unwrap();
        let mut r = parse(b"\0\x01x\0octet\0blksize\x00400\0").unwrap();
        let len = |r: &Request, n| block(&f, r, 1000, n).unwrap().len() - 4;
        assert_eq!([len(&r, 1), len(&r, 3), len(&r, 4)], [400, 200, 0]);
        (r.seek, r.limit) = (100, 500);
        assert_eq!([len(&r, 1), len(&r, 2), len(&r, 3)], [400, 100, 0]);
        std::fs::remove_file(path).unwrap();
    }
}
