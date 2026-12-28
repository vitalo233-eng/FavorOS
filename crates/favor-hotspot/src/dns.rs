//! Names for guests: questions go on to the servers this computer uses itself (also those of a
//! VPN), read anew when they change. Nothing is kept and nothing is changed on the way.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const RESOLV: &str = "/etc/resolv.conf";
/// Questions on their way at once.
const MOST: usize = 256;
/// Conversations over TCP at once.
const MOST_TCP: usize = 16;
/// The next server is asked after this time.
const PATIENCE: Duration = Duration::from_millis(1500);

/// Servers of `resolv.conf`.
fn servers(text: &str) -> Vec<SocketAddr> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver")?.split_whitespace().next())
        .filter_map(|a| match a.split_once('%') {
            // A router that is known only on its own link: fe80::1%wlan0
            Some((ip, iface)) => {
                let index = std::fs::read_to_string(format!("/sys/class/net/{iface}/ifindex")).ok()?;
                Some(SocketAddrV6::new(ip.parse().ok()?, 53, 0, index.trim().parse().ok()?).into())
            }
            None => Some(SocketAddr::new(a.parse::<IpAddr>().ok()?, 53)),
        })
        .collect()
}

fn now_servers() -> Vec<SocketAddr> {
    servers(&std::fs::read_to_string(RESOLV).unwrap_or_default())
}

/// A question that went on to a server, over a socket of its own: a new port each time, and only
/// that server is heard.
struct Asked {
    from: SocketAddr,
    question: Vec<u8>,
    socket: UdpSocket,
    /// Servers left to ask.
    rest: Vec<SocketAddr>,
    since: Instant,
}

fn is_question(p: &[u8]) -> bool {
    p.len() >= 12 && p[2] & 0x80 == 0
}

fn send_on(question: &[u8], rest: &mut Vec<SocketAddr>) -> Option<UdpSocket> {
    while !rest.is_empty() {
        let to = rest.remove(0);
        let any: SocketAddr = if to.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { "[::]:0".parse().ok()? };
        let sent = UdpSocket::bind(any).and_then(|s| {
            s.connect(to)?;
            s.set_nonblocking(true)?;
            s.send(question)?;
            Ok(s)
        });
        if let Ok(s) = sent {
            return Some(s);
        }
    }
    None
}

/// `open` is false while guests have no way out: then they get no names either, or a question
/// would leave past the chosen VPN.
fn serve_udp(s: &UdpSocket, open: &AtomicBool, stop: &AtomicBool, ask: impl Fn() -> Vec<SocketAddr>) {
    let mut asked: Vec<Asked> = Vec::new();
    let mut buf = vec![0u8; 65535];
    while !stop.load(Ordering::Relaxed) {
        let entry = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut fds: Vec<libc::pollfd> = vec![entry(s.as_raw_fd())];
        fds.extend(asked.iter().map(|a| entry(a.socket.as_raw_fd())));
        // SAFETY: the array and its length; every descriptor lives in `asked` or `s`.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 400) };
        if n < 0 && io::Error::last_os_error().kind() != ErrorKind::Interrupted {
            std::thread::sleep(PATIENCE);
        }
        // Answers, from the last one: removing does not move those before it.
        for i in (0..asked.len()).rev() {
            let a = &mut asked[i];
            if fds[i + 1].revents != 0 {
                match a.socket.recv(&mut buf) {
                    Ok(n) if n >= 12 && buf[..2] == a.question[..2] => {
                        let _ = s.send_to(&buf[..n], a.from);
                        asked.swap_remove(i);
                        continue;
                    }
                    Ok(_) => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    // The server is not there: the next one at once.
                    Err(_) => a.since = Instant::now().checked_sub(PATIENCE).unwrap_or(a.since),
                }
            }
            if a.since.elapsed() >= PATIENCE {
                match send_on(&a.question, &mut a.rest) {
                    Some(s) => (a.socket, a.since) = (s, Instant::now()),
                    // The last server may still answer.
                    None if a.since.elapsed() < PATIENCE * 3 => {}
                    None => {
                        asked.swap_remove(i);
                    }
                }
            }
        }
        if fds[0].revents == 0 {
            continue;
        }
        while let Ok((n, from)) = s.recv_from(&mut buf) {
            if !is_question(&buf[..n]) || !open.load(Ordering::Relaxed) || asked.len() >= MOST {
                continue;
            }
            // The same question again: the device is impatient, the answer is on its way.
            if asked.iter().any(|a| a.from == from && a.question == buf[..n]) {
                continue;
            }
            let mut rest = ask();
            if let Some(socket) = send_on(&buf[..n], &mut rest) {
                asked.push(Asked { from, question: buf[..n].to_vec(), socket, rest, since: Instant::now() });
            }
        }
    }
}

/// Copies one message with its length in front.
fn pass(from: &mut TcpStream, to: &mut TcpStream) -> io::Result<()> {
    let mut len = [0u8; 2];
    from.read_exact(&mut len)?;
    let mut m = vec![0u8; usize::from(u16::from_be_bytes(len))];
    from.read_exact(&mut m)?;
    to.write_all(&[&len[..], &m].concat())
}

fn talk(mut guest: TcpStream) -> io::Result<()> {
    let limit = Some(Duration::from_secs(5));
    guest.set_read_timeout(limit)?;
    guest.set_write_timeout(limit)?;
    let mut server = now_servers()
        .iter()
        .find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(3)).ok())
        .ok_or(ErrorKind::NotConnected)?;
    server.set_read_timeout(limit)?;
    server.set_write_timeout(limit)?;
    loop {
        pass(&mut guest, &mut server)?;
        pass(&mut server, &mut guest)?;
    }
}

/// Answers guests at `own`:53 until `stop`.
pub fn serve(own: Ipv4Addr, open: Arc<AtomicBool>, stop: Arc<AtomicBool>) -> io::Result<[JoinHandle<()>; 2]> {
    let udp = UdpSocket::bind((own, 53))?;
    udp.set_nonblocking(true)?;
    let tcp = TcpListener::bind((own, 53))?;
    tcp.set_nonblocking(true)?;
    let (o, s) = (open.clone(), stop.clone());
    let first = std::thread::Builder::new().name("hotspot-dns".into()).spawn(move || serve_udp(&udp, &o, &s, now_servers))?;
    let second = std::thread::Builder::new().name("hotspot-dns-tcp".into()).spawn(move || {
        let busy = Arc::new(AtomicUsize::new(0));
        while !stop.load(Ordering::Relaxed) {
            let Ok((guest, _)) = tcp.accept() else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            if !open.load(Ordering::Relaxed) || busy.load(Ordering::Relaxed) >= MOST_TCP || guest.set_nonblocking(false).is_err() {
                continue;
            }
            busy.fetch_add(1, Ordering::Relaxed);
            let b = busy.clone();
            let started = std::thread::Builder::new().spawn(move || {
                let _ = talk(guest);
                b.fetch_sub(1, Ordering::Relaxed);
            });
            if started.is_err() {
                busy.fetch_sub(1, Ordering::Relaxed);
            }
        }
    })?;
    Ok([first, second])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_of_the_computer() {
        let s = servers("# FavorOS VPN\nsearch lan\nnameserver 1.1.1.1\n nameserver 2606:4700:4700::1111\nnameserver fe80::1%lo\nnameserver x\n");
        assert_eq!(s.len(), 3);
        assert_eq!(s[0], "1.1.1.1:53".parse().unwrap());
        assert!(matches!(s[2], SocketAddr::V6(a) if a.scope_id() == 1));
    }

    #[test]
    fn a_question_goes_on_and_the_answer_comes_back() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        // Nobody listens there: refused at once, the next one is asked.
        let dead: SocketAddr = {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            s.local_addr().unwrap()
        };
        let at = server.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut b = [0u8; 600];
            while let Ok((n, from)) = server.recv_from(&mut b) {
                b[2] |= 0x80;
                b[n] = 7;
                let _ = server.send_to(&b[..n + 1], from);
            }
        });
        let here = UdpSocket::bind("127.0.0.1:0").unwrap();
        here.set_nonblocking(true).unwrap();
        let to = here.local_addr().unwrap();
        let (open, stop) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        let (o, s) = (open.clone(), stop.clone());
        let t = std::thread::spawn(move || serve_udp(&here, &o, &s, || vec![dead, at]));
        let guest = UdpSocket::bind("127.0.0.1:0").unwrap();
        guest.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let q = [1, 2, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 3, b'a'];
        guest.send_to(&q, to).unwrap();
        let mut b = [0u8; 600];
        let (n, from) = guest.recv_from(&mut b).unwrap();
        assert_eq!((n, from, &b[..3], b[n - 1]), (q.len() + 1, to, &[1, 2, 0x81][..], 7));
        // An answer is no question, and a closed way gives no names.
        guest.set_read_timeout(Some(Duration::from_millis(700))).unwrap();
        guest.send_to(&b[..n], to).unwrap();
        assert!(guest.recv_from(&mut b).is_err());
        open.store(false, Ordering::Relaxed);
        guest.send_to(&q, to).unwrap();
        assert!(guest.recv_from(&mut b).is_err());
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap();
    }
}
