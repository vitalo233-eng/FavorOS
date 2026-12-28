//! Android's way to the internet: its wired network with a fixed address, and names answered by
//! whatever servers the PC uses at that moment (another Wi-Fi or a VPN changes them).

use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(4);
/// Questions answered at once; more are dropped, and Android asks again.
const AT_ONCE: usize = 128;

/// `ipconfig.txt` of Android's wired network (`IpConfigStore`, version 3).
pub fn android_ip_config(address: &str, prefix: i32, gateway: &str) -> Vec<u8> {
    let mut out = 3i32.to_be_bytes().to_vec();
    let text = |out: &mut Vec<u8>, s: &str| {
        out.extend((s.len() as u16).to_be_bytes());
        out.extend(s.as_bytes());
    };
    for s in ["ipAssignment", "STATIC", "linkAddress", address] {
        text(&mut out, s);
    }
    out.extend(prefix.to_be_bytes());
    text(&mut out, "gateway");
    out.extend(0i32.to_be_bytes());
    out.extend(1i32.to_be_bytes());
    for s in [gateway, "dns", gateway, "proxySettings", "NONE", "id", "eth0", "eos"] {
        text(&mut out, s);
    }
    out
}

fn name_servers(resolv_conf: &str) -> Vec<SocketAddr> {
    resolv_conf
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver")?.split_whitespace().next()?.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 53))
        .collect()
}

fn servers_now() -> Vec<SocketAddr> {
    name_servers(&fs::read_to_string("/etc/resolv.conf").unwrap_or_default())
}

fn ask(question: &[u8]) -> Option<Vec<u8>> {
    let mut answer = vec![0u8; 65535];
    for server in servers_now() {
        let any: SocketAddr = if server.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
        let Ok(s) = UdpSocket::bind(any) else { continue };
        if s.connect(server).is_err() || s.set_read_timeout(Some(WAIT)).is_err() || s.send(question).is_err() {
            continue;
        }
        if let Ok(n) = s.recv(&mut answer) {
            // The answer to this very question.
            if n >= 2 && answer[..2] == question[..2] {
                answer.truncate(n);
                return Some(answer);
            }
        }
    }
    None
}

/// Long answers: the same bytes, by TCP.
fn relay(client: TcpStream) {
    let Some(server) = servers_now().into_iter().find_map(|s| TcpStream::connect_timeout(&s, WAIT).ok()) else { return };
    for s in [&client, &server] {
        let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
    }
    let (Ok(mut from), Ok(mut to)) = (client.try_clone(), server.try_clone()) else { return };
    thread::spawn(move || copy(&mut from, &mut to));
    copy(&mut { server }, &mut { client });
}

fn copy(from: &mut TcpStream, to: &mut TcpStream) {
    let mut buf = [0u8; 8192];
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 || to.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Write);
}

/// Runs `job` in a thread of its own unless too many run already.
fn apart(running: &Arc<AtomicUsize>, job: impl FnOnce() + Send + 'static) {
    if running.fetch_add(1, Ordering::Relaxed) >= AT_ONCE {
        running.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let running = running.clone();
    thread::spawn(move || {
        job();
        running.fetch_sub(1, Ordering::Relaxed);
    });
}

/// Tries until the address appears: the network is set up a moment after the bridge starts.
fn bound<T>(mut bind: impl FnMut() -> std::io::Result<T>) -> Option<T> {
    for _ in 0..600 {
        if let Ok(s) = bind() {
            return Some(s);
        }
        thread::sleep(Duration::from_millis(100));
    }
    eprintln!("[favor-droid] name service: no address to listen on");
    None
}

/// Answers Android (`android`) at the PC's end of its network (`host`).
pub fn serve_names(host: String, android: String) {
    let Ok(android) = android.parse::<IpAddr>() else { return };
    let running = Arc::new(AtomicUsize::new(0));
    let (h, r) = (host.clone(), running.clone());
    thread::spawn(move || {
        let Some(listener) = bound(|| TcpListener::bind((h.as_str(), 53))) else { return };
        for client in listener.incoming().flatten() {
            if client.peer_addr().is_ok_and(|a| a.ip() == android) {
                apart(&r, move || relay(client));
            }
        }
    });
    thread::spawn(move || {
        let Some(socket) = bound(|| UdpSocket::bind((host.as_str(), 53))).map(Arc::new) else { return };
        let mut buf = [0u8; 4096];
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf) else {
                thread::sleep(Duration::from_millis(50));
                continue;
            };
            if from.ip() != android || n < 12 {
                continue;
            }
            let (question, socket) = (buf[..n].to_vec(), socket.clone());
            apart(&running, move || {
                if let Some(answer) = ask(&question) {
                    let _ = socket.send_to(&answer, from);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_pcs_name_servers() {
        let list = name_servers("# x\nsearch lan\nnameserver 10.0.2.3\nnameserver fe80::1%eth0\nnameserver ::1\n");
        assert_eq!(list, ["10.0.2.3:53".parse().unwrap(), "[::1]:53".parse().unwrap()]);
    }

    #[test]
    fn writes_androids_address_file() {
        let f = android_ip_config("10.200.10.2", 30, "10.200.10.1");
        assert_eq!(&f[..6], [0, 0, 0, 3, 0, 12]);
        assert_eq!(&f[6..18], b"ipAssignment");
        assert!(f.ends_with(b"\x00\x02id\x00\x04eth0\x00\x03eos"));
        let at = f.windows(11).position(|w| w == b"10.200.10.2").unwrap();
        assert_eq!(&f[at + 11..at + 15], [0, 0, 0, 30]);
    }
}
