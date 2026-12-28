//! The system comes from a computer: a page in its browser, by Wi-Fi or by the cable. The code on
//! the screen of this device says that whoever sends sees it.
//!
//! Without a browser: `curl -T favor-rootfs.sqsh -H 'X-Code: 123456' http://ADDRESS/system`.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use favor_config::i18n::pick;

/// Guesses before the transfer is given up.
const GUESSES: u32 = 5;
/// The checksum list and its signature are small.
const SMALL: u64 = 64 << 10;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Proof {
    pub sums: Vec<u8>,
    pub signature: String,
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub length: u64,
    pub code: String,
    waits: bool,
}

/// The head of a request; lines and their number are limited.
fn head(r: &mut impl BufRead) -> Option<Request> {
    let mut line = || {
        let mut l = Vec::new();
        r.by_ref().take(4096).read_until(b'\n', &mut l).ok().filter(|n| *n > 0)?;
        l.ends_with(b"\n").then(|| String::from_utf8_lossy(&l).trim_end().to_string())
    };
    let first = line()?;
    let mut parts = first.split(' ');
    let mut q = Request { method: parts.next()?.into(), path: parts.next()?.into(), length: 0, code: String::new(), waits: false };
    for _ in 0..64 {
        let l = line()?;
        if l.is_empty() {
            return Some(q);
        }
        let Some((k, v)) = l.split_once(':') else { continue };
        match k.to_ascii_lowercase().as_str() {
            "content-length" => q.length = v.trim().parse().ok()?,
            "x-code" => q.code = v.trim().into(),
            "expect" => q.waits = true,
            _ => {}
        }
    }
    None
}

fn say(c: &mut TcpStream, status: &str, kind: &str, body: &str) {
    let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}", body.len());
}

fn page() -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
    include_str!("page.html")
        .replace("@TITLE@", &esc(pick("Установка FavorOS", "Install FavorOS", "Встановлення FavorOS")))
        .replace("@CODE@", &esc(pick("Код с экрана устройства", "Code on the device's screen", "Код з екрана пристрою")))
        .replace("@FILE@", &esc(pick("Файл системы (favor-rootfs.sqsh)", "System file (favor-rootfs.sqsh)", "Файл системи (favor-rootfs.sqsh)")))
        .replace("@HINT@", &esc(pick("Рядом с ним можно выбрать SHA256SUMS.txt и SHA256SUMS.txt.sig: по ним проверяется подпись.", "SHA256SUMS.txt and SHA256SUMS.txt.sig can be chosen with it: they prove the signature.", "Разом із ним можна вибрати SHA256SUMS.txt і SHA256SUMS.txt.sig: за ними перевіряється підпис.")))
        .replace("@SEND@", &esc(pick("Отправить", "Send", "Надіслати")))
        .replace("@DONE@", &esc(pick("Готово. Дальше — на экране устройства.", "Done. Go on with the device.", "Готово. Далі — на екрані пристрою.")))
        .replace("@WRONG@", &esc(pick("Код не подошёл", "The code is wrong", "Код не підійшов")))
        .replace("@FAILED@", &esc(pick("Не удалось отправить", "Could not send", "Не вдалося надіслати")))
}

/// Waits for the system file and writes it to `to`. `room`: bytes it may take.
pub fn receive(listener: &TcpListener, code: &str, to: &Path, room: u64, stop: &AtomicBool, mut progress: impl FnMut(u64, u64)) -> Result<Proof, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let (mut wrong, mut proof) = (0, Proof::default());
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(String::new());
        }
        let Ok((mut c, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(60));
            continue;
        };
        let _ = c.set_nonblocking(false);
        let _ = c.set_read_timeout(Some(Duration::from_secs(20)));
        let Ok(copy) = c.try_clone() else { continue };
        let mut r = BufReader::with_capacity(1 << 20, copy);
        let Some(q) = head(&mut r) else { continue };
        if q.method == "GET" {
            if q.path == "/" { say(&mut c, "200 OK", "text/html", &page()) } else { say(&mut c, "404 Not Found", "text/plain", "") }
            continue;
        }
        if q.method != "PUT" || !matches!(q.path.as_str(), "/system" | "/sums" | "/signature") {
            say(&mut c, "404 Not Found", "text/plain", "");
            continue;
        }
        if q.code.replace(' ', "") != code {
            say(&mut c, "403 Forbidden", "text/plain", "code");
            wrong += 1;
            if wrong >= GUESSES {
                return Err(pick("Слишком много неверных кодов. Начните заново", "Too many wrong codes. Start again", "Забагато невірних кодів. Почніть знову").into());
            }
            continue;
        }
        if q.waits {
            let _ = c.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        if q.path != "/system" {
            let mut body = Vec::new();
            if q.length > SMALL || r.take(q.length).read_to_end(&mut body).is_err() {
                say(&mut c, "413 Content Too Large", "text/plain", "");
                continue;
            }
            if q.path == "/sums" { proof.sums = body } else { proof.signature = String::from_utf8_lossy(&body).into_owned() }
            say(&mut c, "200 OK", "text/plain", "ok");
            continue;
        }
        if q.length == 0 || q.length > room {
            say(&mut c, "413 Content Too Large", "text/plain", "");
            continue;
        }
        match save(&mut r, to, q.length, stop, &mut progress) {
            Ok(()) => {
                say(&mut c, "200 OK", "text/plain", "ok");
                return Ok(proof);
            }
            // The connection broke: the sender may try again.
            Err(e) => {
                eprintln!("favor-rescue: receive: {e}");
                say(&mut c, "500 Internal Server Error", "text/plain", "");
                progress(0, 0);
            }
        }
    }
}

fn save(r: &mut impl Read, to: &Path, size: u64, stop: &AtomicBool, progress: &mut impl FnMut(u64, u64)) -> std::io::Result<()> {
    let mut out = File::create(to)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0;
    while done < size {
        if stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("stopped"));
        }
        let part = buf.len().min(usize::try_from(size - done).unwrap_or(usize::MAX));
        let n = r.read(&mut buf[..part])?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        progress(done, size);
    }
    out.sync_all()
}

/// Six digits nobody can foresee.
pub fn new_code() -> String {
    let mut b = [0u8; 8];
    let _ = File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
    format!("{:06}", u64::from_le_bytes(b) % 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(at: std::net::SocketAddr, method: &str, path: &str, code: &str, body: &[u8]) -> String {
        let mut c = TcpStream::connect(at).unwrap();
        write!(c, "{method} {path} HTTP/1.1\r\nHost: x\r\nX-Code: {code}\r\nContent-Length: {}\r\n\r\n", body.len()).unwrap();
        let _ = c.write_all(body);
        let mut s = String::new();
        let _ = c.read_to_string(&mut s);
        s
    }

    #[test]
    fn only_who_sees_the_code_can_send() {
        let d = tempfile::tempdir().unwrap();
        let to = d.path().join("system");
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let t = std::thread::spawn({
            let to = to.clone();
            move || receive(&l, "123456", &to, 1 << 20, &AtomicBool::new(false), |_, _| {})
        });
        assert!(send(at, "GET", "/", "", b"").contains("<input"));
        assert!(send(at, "GET", "/etc/passwd", "", b"").starts_with("HTTP/1.1 404"));
        assert!(send(at, "PUT", "/system", "000000", b"evil").starts_with("HTTP/1.1 403"));
        assert!(send(at, "PUT", "/../x", "123456", b"evil").starts_with("HTTP/1.1 404"));
        assert!(send(at, "PUT", "/system", "123456", &vec![0; (1 << 20) + 1]).is_empty() || !to.exists());
        assert!(!to.exists());
        assert!(send(at, "PUT", "/sums", "123456", b"abc  favor-rootfs.sqsh").contains("200 OK"));
        assert!(send(at, "PUT", "/system", "123 456", b"hsqs system").contains("200 OK"));
        let proof = t.join().unwrap().unwrap();
        assert_eq!(proof.sums, b"abc  favor-rootfs.sqsh");
        assert_eq!(std::fs::read(&to).unwrap(), b"hsqs system");
    }

    #[test]
    fn guessing_the_code_ends_the_transfer() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let t = std::thread::spawn(move || receive(&l, "123456", Path::new("/nonexistent"), 10, &AtomicBool::new(false), |_, _| {}));
        for i in 0..GUESSES {
            assert!(send(at, "PUT", "/system", &format!("{i:06}"), b"").contains("403"));
        }
        assert!(t.join().unwrap().is_err());
    }

    #[test]
    fn heads_of_requests_are_limited() {
        let q = head(&mut "PUT /system HTTP/1.1\r\ncontent-length: 5\r\nX-CODE: 1\r\n\r\nhello".as_bytes()).unwrap();
        assert_eq!((q.method.as_str(), q.path.as_str(), q.length, q.code.as_str()), ("PUT", "/system", 5, "1"));
        let long = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(9000));
        let many = format!("GET / HTTP/1.1\r\n{}\r\n", "A: b\r\n".repeat(100));
        for bad in ["", "GET", "GET / HTTP/1.1\r\nContent-Length: -4\r\n\r\n", &long, &many] {
            assert!(head(&mut bad.as_bytes()).is_none());
        }
    }
}
