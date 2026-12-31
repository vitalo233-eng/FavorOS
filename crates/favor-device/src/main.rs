//! favor-device — hardware setup steps of phones and tablets.
//!
//!   favor-device bt-address FILE    give a Bluetooth controller without its own address one
//!   favor-device wlan-address INTERFACE
//!                                   the factory address of a Wi-Fi card that has none itself, from
//!                                   the partition of the maker (Xiaomi: persist)
//!   favor-device thp PANEL_VENDOR FILE
//!                                   the calibration of a touch screen that sends raw frames, from
//!                                   the factory partition of the tablet, unless FILE is there
//!   favor-device speakers           put the protection of the speakers into their amplifiers
//!   favor-device kernel FOLDER      put in the kernel for this board from FOLDER/NAME
//!                                   (kernel.json, Image.gz), on trial; once more after the
//!                                   restart: keep it. favor-init does both by itself.
//!   favor-device systems FOLDER     look at the systems on this device and tell Settings
//!                                   (/run/favor-systems.json)
//!   favor-device start FOLDER PARTITION
//!                                   the system on PARTITION starts by itself from now on
//!
//! Such a controller (Qualcomm WCN) stays "unconfigured" and invisible to BlueZ until a public
//! address arrives through the kernel's management socket. FILE holds the factory address; when
//! there is none, a random locally administered one is made and kept there.

mod thp;

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const NO_INDEX: u16 = 0xffff;
const READ_UNCONFIGURED: u16 = 0x0036;
const READ_CONFIG: u16 = 0x0037;
const SET_PUBLIC_ADDRESS: u16 = 0x0039;
const PUBLIC_ADDRESS: u32 = 2;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["bt-address", file] => bt_address(Path::new(file)),
        ["wlan-address", interface] => wlan_address(interface, Path::new("/var/lib/favoros/device/wlan-address")),
        ["thp", vendor, file] => thp::write(Path::new(vendor), Path::new(file)),
        ["speakers"] => favor_sys::speaker_protection::start().map(|on| println!("Speakers: {}", if on { "protected" } else { "nothing to do" })),
        ["kernel", boards] => {
            favor_sys::board_kernel::tend(Path::new(boards), Path::new("/var/lib/favoros/system/board-kernel"))
                .map(|o| println!("{o:?}"))
                .map_err(Error::other)
        }
        ["systems", boards] => {
            favor_sys::systems::publish(Path::new(boards)).map_err(Error::other).map(|()| match favor_sys::systems::known() {
                Some(s) => s.all.iter().for_each(|x| println!("{} {}\t{}", if x.partition == s.first { '*' } else { ' ' }, x.partition, x.name)),
                None => println!("nothing to choose"),
            })
        }
        ["start", boards, partition] => favor_sys::systems::start_with(Path::new(boards), partition)
            .and_then(|()| favor_sys::systems::publish(Path::new(boards)))
            .map_err(Error::other),
        _ => {
            eprintln!("favor-device bt-address FILE | wlan-address INTERFACE | thp PANEL_VENDOR FILE | speakers | kernel FOLDER | systems FOLDER | start FOLDER PARTITION");
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("favor-device: {e}");
        std::process::exit(1);
    }
}

fn bad(m: &str) -> Error {
    Error::new(ErrorKind::InvalidData, m.to_string())
}

/// "AA:BB:CC:DD:EE:FF" → the six octets as written.
fn parse_address(s: &str) -> Option<[u8; 6]> {
    let p: Vec<&str> = s.trim().split(':').collect();
    if p.len() != 6 || p.iter().any(|x| x.len() != 2 || !x.bytes().all(|b| b.is_ascii_hexdigit())) {
        return None;
    }
    let mut a = [0u8; 6];
    for (o, x) in a.iter_mut().zip(p) {
        *o = u8::from_str_radix(x, 16).ok()?;
    }
    (a != [0; 6] && a != [0xff; 6]).then_some(a)
}

/// "wlan0=0011AABBCCDD" among the lines of the maker's file.
fn factory_address(text: &str) -> Option<String> {
    let digits = text.lines().find_map(|l| l.trim().strip_prefix("wlan0="))?.trim();
    let pairs: Vec<&str> = digits.as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
    let address = pairs.join(":");
    (parse_address(&address)?[0] & 1 == 0).then_some(address)
}

fn wlan_address(interface: &str, file: &Path) -> Result<()> {
    if !file.exists() {
        let text = favor_sys::maker_partition::with("persist", |p| std::fs::read_to_string(p.join("wlan/wlan_mac.bin")))?;
        let a = factory_address(&text).ok_or_else(|| bad("the maker's file has no address"))?;
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(file, a + "\n")?;
    }
    let text = std::fs::read_to_string(file)?;
    parse_address(&text).ok_or_else(|| bad("the address file is damaged"))?;
    let ip = |args: &[&str]| std::process::Command::new("ip").args(["link", "set", "dev", interface]).args(args).status();
    let up = std::fs::read_to_string(format!("/sys/class/net/{interface}/flags")).is_ok_and(|f| u32::from_str_radix(f.trim().trim_start_matches("0x"), 16).is_ok_and(|f| f & 1 != 0));
    if up {
        ip(&["down"])?;
    }
    let done = ip(&["address", text.trim()])?;
    if up {
        ip(&["up"])?;
    }
    if done.success() { Ok(()) } else { Err(bad("the card did not take the address")) }
}

fn address(file: &Path) -> Result<[u8; 6]> {
    match std::fs::read_to_string(file) {
        Ok(t) => return parse_address(&t).ok_or_else(|| bad("the address file is damaged")),
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        Err(_) => {}
    }
    let mut a = [0u8; 6];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut a)?;
    a[0] = (a[0] & 0xfc) | 0x02; // locally administered, unicast
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let text = a.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    // Two may come for the first address at once: the one written stays.
    match std::fs::File::create_new(file) {
        Ok(mut f) => f.write_all((text + "\n").as_bytes())?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return address(file),
        Err(e) => return Err(e),
    }
    Ok(a)
}

struct Mgmt {
    fd: i32,
}

impl Mgmt {
    fn open() -> Result<Mgmt> {
        // struct sockaddr_hci: family, device (none), channel (control).
        let addr: [u16; 3] = [libc::AF_BLUETOOTH as u16, NO_INDEX, 3];
        let tv = libc::timeval { tv_sec: 5, tv_usec: 0 };
        // SAFETY: plain socket calls with a correctly sized address and timeout.
        unsafe {
            let fd = libc::socket(libc::AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, 1);
            if fd < 0 {
                return Err(Error::last_os_error());
            }
            let m = Mgmt { fd };
            if libc::bind(fd, addr.as_ptr().cast(), 6) != 0
                || libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&raw const tv).cast(), size_of_val(&tv) as u32) != 0
            {
                return Err(Error::last_os_error());
            }
            Ok(m)
        }
    }

    fn command(&self, op: u16, index: u16, data: &[u8]) -> Result<Vec<u8>> {
        let mut p = Vec::with_capacity(6 + data.len());
        for v in [op, index, data.len() as u16] {
            p.extend(v.to_le_bytes());
        }
        p.extend(data);
        // SAFETY: the buffer and its length match.
        if unsafe { libc::send(self.fd, p.as_ptr().cast(), p.len(), 0) } != p.len() as isize {
            return Err(Error::last_os_error());
        }
        let mut buf = [0u8; 4096];
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            // SAFETY: the buffer and its length match.
            let n = unsafe { libc::recv(self.fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                return Err(Error::last_os_error());
            }
            if let Some(r) = reply(&buf[..n as usize], op, index) {
                return r;
            }
        }
        Err(Error::new(ErrorKind::TimedOut, "no answer from the Bluetooth controller"))
    }
}

impl Drop for Mgmt {
    fn drop(&mut self) {
        // SAFETY: our own descriptor.
        unsafe { libc::close(self.fd) };
    }
}

/// The answer to command `op`, or None when the packet is some other event.
fn reply(p: &[u8], op: u16, index: u16) -> Option<Result<Vec<u8>>> {
    let w = |i: usize| p.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let (event, target, rop, status) = (w(0)?, w(2)?, w(6)?, *p.get(8)?);
    if target != index || rop != op || !matches!(event, 1 | 2) {
        return None;
    }
    if status != 0 {
        return Some(Err(Error::other(format!("Bluetooth command {op:#06x} failed ({status:#04x})"))));
    }
    (event == 1).then(|| Ok(p[9..].to_vec()))
}

fn u32_at(d: &[u8], i: usize) -> u32 {
    d.get(i..i + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn bt_address(file: &Path) -> Result<()> {
    let m = Mgmt::open()?;
    // The controller appears a few seconds after its driver, once the firmware is loaded.
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        let list = m.command(READ_UNCONFIGURED, NO_INDEX, &[])?;
        for c in list.get(2..).unwrap_or_default().chunks_exact(2) {
            let index = u16::from_le_bytes([c[0], c[1]]);
            let cfg = m.command(READ_CONFIG, index, &[])?;
            let (supported, missing) = (u32_at(&cfg, 2), u32_at(&cfg, 6));
            if missing & PUBLIC_ADDRESS == 0 || supported & PUBLIC_ADDRESS == 0 {
                continue;
            }
            let mut a = address(file)?;
            a.reverse(); // bdaddr_t starts with the last octet
            m.command(SET_PUBLIC_ADDRESS, index, &a)?;
            println!("hci{index}: Bluetooth address set");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    println!("no Bluetooth controller needs an address");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_factory_address_is_read() {
        assert_eq!(factory_address("x=1\nwlan0=0011AABBCCDD\n").as_deref(), Some("00:11:AA:BB:CC:DD"));
        for t in ["", "wlan0=", "wlan0=0011AABBCC", "wlan0=0111AABBCCDD", "wlan0=000000000000"] {
            assert_eq!(factory_address(t), None, "{t}");
        }
    }

    #[test]
    fn addresses() {
        assert_eq!(parse_address("02:1a:FF:00:10:9c\n"), Some([2, 0x1a, 0xff, 0, 0x10, 0x9c]));
        for s in ["", "02:1a:ff:00:10", "02:1a:ff:00:10:+c", "00:00:00:00:00:00", "ff:ff:ff:ff:ff:ff"] {
            assert_eq!(parse_address(s), None, "{s}");
        }
    }

    #[test]
    fn made_up_address_is_kept() {
        let f = std::env::temp_dir().join(format!("favor-bt-{}", std::process::id()));
        let a = address(&f).unwrap();
        assert_eq!(a[0] & 3, 2);
        assert_eq!(address(&f).unwrap(), a);
        std::fs::remove_file(f).unwrap();
    }

    #[test]
    fn replies() {
        let ok = [1, 0, 0xff, 0xff, 5, 0, 0x36, 0, 0, 1, 0];
        assert_eq!(reply(&ok, 0x36, NO_INDEX).unwrap().unwrap(), [1, 0]);
        assert!(reply(&ok, 0x37, NO_INDEX).is_none());
        assert!(reply(&[2, 0, 0, 0, 3, 0, 0x39, 0, 0x0d], 0x39, 0).unwrap().is_err());
        assert!(reply(&[4, 0], 0x39, 0).is_none());
    }
}
