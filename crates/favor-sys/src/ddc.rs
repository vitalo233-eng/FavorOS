//! Brightness of external monitors over DDC/CI (VCP feature 0x10), the way `ddcutil` does it,
//! through `/dev/i2c-*` (kernel `I2C_CHARDEV`).
//!
//! Which monitors there are comes from the kernel (`/sys/class/drm`), without a word to the graphics
//! card: every exchange over I2C goes through the firmware of an NVIDIA card, and that has been
//! seen to crash after hours of asking every five seconds. Only a monitor that has just come, or
//! whose brightness is changed, is spoken to, and only on its own bus of its own card (never the
//! board's SMBus with memory and sensors). DDC is slow (tens of milliseconds per message), so everything runs on one
//! background thread: [`start`] probes the monitors, [`set_brightness_async`] keeps only the
//! latest value of a slider drag.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

const I2C_SLAVE: libc::c_ulong = 0x0703;
const EDID_ADDR: u16 = 0x50;
const DDC_ADDR: u16 = 0x37;
const VCP_BRIGHTNESS: u8 = 0x10;
/// Host address in DDC/CI checksums (0x37 << 1 = 0x6E as destination, 0x51 as source).
const HOST: u8 = 0x51;
const DISPLAY_WRITE: u8 = 0x6E;
const DISPLAY_READ_XOR: u8 = 0x50;

/// A monitor that answers DDC/CI.
#[derive(Debug, Clone)]
pub struct Monitor {
    pub bus: PathBuf,
    /// Manufacturer + product code from the EDID, e.g. `PHL C1A1`.
    pub id: String,
    /// The monitor's own name from the EDID (e.g. `PHL 27E1N1100A`), else `id`.
    pub name: String,
    pub max: u16,
    pub current: u16,
}

#[derive(Default)]
struct Shared {
    monitors: Vec<Monitor>,
    probed: bool,
    /// Brightness to write per monitor bus (latest wins), 0..=100.
    pending: Vec<(PathBuf, f32)>,
}

fn shared() -> &'static (Mutex<Shared>, Condvar) {
    static S: OnceLock<(Mutex<Shared>, Condvar)> = OnceLock::new();
    S.get_or_init(|| (Mutex::new(Shared::default()), Condvar::new()))
}

/// Starts the DDC thread once: probes the monitors, then writes brightness changes and
/// re-probes when monitors are plugged in or out.
pub fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = thread::Builder::new().name("ddc".into()).spawn(worker);
    });
}

/// Monitors found so far (empty until the first probe ends).
pub fn monitors() -> Vec<Monitor> {
    shared().0.lock().map(|s| s.monitors.clone()).unwrap_or_default()
}

/// Brightness of the first DDC monitor in percent, when there is one.
pub fn brightness() -> Option<f32> {
    let s = shared().0.lock().ok()?;
    let m = s.monitors.first()?;
    Some(m.current as f32 * 100.0 / m.max.max(1) as f32)
}

/// Sets every DDC monitor to `pct` (0..=100) on the DDC thread; only the latest value of a
/// burst is written.
pub fn set_brightness_async(pct: f32) {
    let n = monitors().len();
    for i in 0..n {
        set_monitor_brightness_async(i, pct);
    }
}

/// Sets monitor `index` (as in [`monitors`]) to `pct` on the DDC thread.
pub fn set_monitor_brightness_async(index: usize, pct: f32) {
    let (m, cv) = shared();
    if let Ok(mut s) = m.lock() {
        let pct = pct.clamp(0.0, 100.0);
        let Some(mon) = s.monitors.get_mut(index) else { return };
        // Shown at once (the slider and the next status read agree while the write runs).
        mon.current = percent_to_raw(pct, mon.max);
        let bus = mon.bus.clone();
        s.pending.retain(|(b, _)| *b != bus);
        s.pending.push((bus, pct));
    }
    cv.notify_one();
}

/// Brightness of every monitor in percent, with its name.
pub fn levels() -> Vec<(String, f32)> {
    monitors()
        .iter()
        .map(|m| (m.name.clone(), m.current as f32 * 100.0 / m.max.max(1) as f32))
        .collect()
}

fn percent_to_raw(pct: f32, max: u16) -> u16 {
    ((pct.clamp(0.0, 100.0) / 100.0) * max as f32).round() as u16
}

/// A connector with an external monitor, as the kernel knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plugged {
    connector: PathBuf,
    id: String,
    name: String,
}

/// How long to wait before a monitor that did not answer is asked again: it may still be waking.
const AGAIN: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(60)];
const LOOK: Duration = Duration::from_secs(5);

fn worker() {
    let (m, cv) = shared();
    let mut seen: Vec<Plugged> = Vec::new();
    let mut buses: Vec<(PathBuf, String, String)> = Vec::new();
    // Which try comes next, and when.
    let mut ask: Option<(usize, std::time::Instant)> = None;
    let mut first = true;
    loop {
        let now = plugged(Path::new("/sys/class/drm"));
        if now != seen || first {
            // Those that stay plugged in are asked too: their buses may have other numbers.
            (seen, first) = (now, false);
            buses = buses_of(&seen);
            ask = Some((0, std::time::Instant::now()));
        }
        if let Some((n, _)) = ask.filter(|(_, at)| *at <= std::time::Instant::now()) {
            let found = probe(&buses);
            ask = (found.len() < buses.len()).then(|| AGAIN.get(n)).flatten().map(|d| (n + 1, std::time::Instant::now() + *d));
            if let Ok(mut s) = m.lock() {
                s.monitors = found;
                s.probed = true;
            }
        }
        let pending = {
            let Ok(guard) = m.lock() else { return };
            let (mut s, _) = cv
                .wait_timeout_while(guard, LOOK, |s| s.pending.is_empty())
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut s.pending)
        };
        for (bus, pct) in pending {
            let max = monitors().iter().find(|m| m.bus == bus).map(|m| m.max).unwrap_or(100);
            if let Err(e) = set_vcp(&bus, VCP_BRIGHTNESS, percent_to_raw(pct, max)) {
                eprintln!("ddc: {}: brightness write failed: {e}", bus.display());
            }
        }
    }
}

/// Connectors with an external monitor. Reads what the kernel remembers; the card is not asked.
fn plugged(drm: &Path) -> Vec<Plugged> {
    let Ok(dir) = fs::read_dir(drm) else { return Vec::new() };
    let mut out: Vec<Plugged> = dir
        .flatten()
        .filter_map(|e| {
            let (_, kind) = e.file_name().to_str()?.strip_prefix("card")?.split_once('-').map(|(a, b)| (a.to_owned(), b.to_owned()))?;
            // Built-in screens have a backlight of their own.
            if ["eDP", "LVDS", "DSI", "Writeback", "Virtual"].iter().any(|k| kind.starts_with(k)) {
                return None;
            }
            let connector = e.path();
            if fs::read_to_string(connector.join("status")).ok()?.trim() != "connected" {
                return None;
            }
            let edid = fs::read(connector.join("edid")).ok()?;
            let id = parse_edid_id(&edid)?;
            let name = parse_edid_name(&edid).unwrap_or_else(|| id.clone());
            Some(Plugged { connector, id, name })
        })
        .collect();
    out.sort_by(|a, b| a.connector.cmp(&b.connector));
    out
}

/// The I2C bus of each monitor. Most drivers name it; for the others the free buses of the same
/// card are asked for their EDID, once, until every monitor is found.
fn buses_of(seen: &[Plugged]) -> Vec<(PathBuf, String, String)> {
    let mut out = Vec::new();
    let mut lost: Vec<&Plugged> = Vec::new();
    for p in seen {
        match named_bus(&p.connector) {
            Some(bus) => out.push((bus, p.id.clone(), p.name.clone())),
            None => lost.push(p),
        }
    }
    let mut asked: Vec<PathBuf> = out.iter().map(|(b, ..)| b.clone()).collect();
    while let Some(p) = lost.first().copied() {
        let card = fs::canonicalize(p.connector.join("device/device")).unwrap_or_default();
        for bus in card_buses(&card) {
            if !lost.iter().any(|l| l.connector.join("device/device").canonicalize().is_ok_and(|c| c == card)) {
                break;
            }
            if asked.contains(&bus) {
                continue;
            }
            asked.push(bus.clone());
            if let Some((id, name)) = read_edid(&bus) {
                if let Some(i) = lost.iter().position(|l| l.id == id) {
                    lost.remove(i);
                    out.push((bus, id, name));
                }
            }
        }
        // Not found on this card: brightness of these stays with their own buttons.
        lost.retain(|l| l.connector.join("device/device").canonicalize().unwrap_or_default() != card);
    }
    out
}

/// `ddc` of the connector, or the bus the connector itself carries (DisplayPort).
fn named_bus(connector: &Path) -> Option<PathBuf> {
    let link = fs::canonicalize(connector.join("ddc")).ok()?;
    let name = link.file_name()?.to_str()?;
    name.starts_with("i2c-").then(|| Path::new("/dev").join(name))
}

/// Buses of one graphics card, in order.
fn card_buses(card: &Path) -> Vec<PathBuf> {
    if card.as_os_str().is_empty() {
        return Vec::new();
    }
    let Ok(dir) = fs::read_dir("/sys/bus/i2c/devices") else { return Vec::new() };
    let mut n: Vec<u32> = dir
        .flatten()
        .filter(|e| fs::canonicalize(e.path()).is_ok_and(|p| p.starts_with(card)))
        .filter_map(|e| e.file_name().to_str()?.strip_prefix("i2c-")?.parse().ok())
        .collect();
    n.sort_unstable();
    n.into_iter().map(|n| PathBuf::from(format!("/dev/i2c-{n}"))).collect()
}

fn open_at(bus: &Path, addr: u16) -> std::io::Result<File> {
    let f = OpenOptions::new().read(true).write(true).open(bus)?;
    if unsafe { libc::ioctl(f.as_raw_fd(), I2C_SLAVE, addr as libc::c_ulong) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(f)
}

fn read_edid(bus: &Path) -> Option<(String, String)> {
    let mut f = open_at(bus, EDID_ADDR).ok()?;
    f.write_all(&[0]).ok()?;
    let mut edid = [0u8; 128];
    f.read_exact(&mut edid).ok()?;
    let id = parse_edid_id(&edid)?;
    let name = parse_edid_name(&edid).unwrap_or_else(|| id.clone());
    Some((id, name))
}

/// The monitor name descriptor (tag 0xFC) of an EDID block.
fn parse_edid_name(edid: &[u8]) -> Option<String> {
    for off in [54usize, 72, 90, 108] {
        let d = edid.get(off..off + 18)?;
        if d[..3] == [0, 0, 0] && d[3] == 0xfc {
            let name: String = d[5..]
                .iter()
                .take_while(|&&b| b != 0x0a && b != 0)
                .map(|&b| b as char)
                .collect();
            let name = name.trim().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

/// `PNP product` from an EDID block, e.g. `PHL C1A1`.
fn parse_edid_id(edid: &[u8]) -> Option<String> {
    if edid.len() < 12 || edid[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return None;
    }
    let v = u16::from_be_bytes([edid[8], edid[9]]);
    let ch = |s: u16| (b'A' - 1 + ((v >> s) & 0x1f) as u8) as char;
    let product = u16::from_le_bytes([edid[10], edid[11]]);
    Some(format!("{}{}{} {product:04X}", ch(10), ch(5), ch(0)))
}

fn probe(buses: &[(PathBuf, String, String)]) -> Vec<Monitor> {
    let mut out: Vec<Monitor> = Vec::new();
    for (bus, id, name) in buses {
        match get_vcp(bus, VCP_BRIGHTNESS) {
            Ok((cur, max)) if max > 0 => {
                eprintln!("ddc: {} ({id}): brightness {cur}/{max}", bus.display());
                // Two monitors of one model: number them.
                let same = out.iter().filter(|m| m.id == *id).count();
                let name = if same > 0 { format!("{name} {}", same + 1) } else { name.clone() };
                out.push(Monitor { bus: bus.clone(), id: id.clone(), name, max, current: cur });
            }
            Ok(_) => {}
            Err(e) => eprintln!("ddc: {} ({id}): no DDC/CI brightness: {e}", bus.display()),
        }
    }
    out
}

fn with_checksum(mut msg: Vec<u8>) -> Vec<u8> {
    let c = msg.iter().fold(DISPLAY_WRITE, |a, b| a ^ b);
    msg.push(c);
    msg
}

fn get_vcp_request(code: u8) -> Vec<u8> {
    with_checksum(vec![HOST, 0x82, 0x01, code])
}

fn set_vcp_request(code: u8, value: u16) -> Vec<u8> {
    let [hi, lo] = value.to_be_bytes();
    with_checksum(vec![HOST, 0x84, 0x03, code, hi, lo])
}

/// `(current, max)` from a VCP reply.
fn parse_vcp_reply(r: &[u8], code: u8) -> Result<(u16, u16), String> {
    if r.len() < 11 {
        return Err("short reply".into());
    }
    if r[1] & 0x7f < 8 || r[2] != 0x02 || r[4] != code {
        return Err(format!("unexpected reply {:02x?}", &r[..11]));
    }
    let sum = r[..10].iter().fold(DISPLAY_READ_XOR, |a, b| a ^ b);
    if sum != r[10] {
        return Err("bad checksum".into());
    }
    if r[3] != 0 {
        return Err("feature not supported".into());
    }
    Ok((u16::from_be_bytes([r[8], r[9]]), u16::from_be_bytes([r[6], r[7]])))
}

fn get_vcp(bus: &Path, code: u8) -> Result<(u16, u16), String> {
    let mut last = String::new();
    // Monitors often drop the first message after a while asleep: a few tries.
    for _ in 0..5 {
        let res = (|| -> Result<(u16, u16), String> {
            let mut f = open_at(bus, DDC_ADDR).map_err(|e| e.to_string())?;
            f.write_all(&get_vcp_request(code)).map_err(|e| e.to_string())?;
            thread::sleep(Duration::from_millis(45));
            let mut r = [0u8; 11];
            f.read_exact(&mut r).map_err(|e| e.to_string())?;
            parse_vcp_reply(&r, code)
        })();
        match res {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
        thread::sleep(Duration::from_millis(120));
    }
    Err(last)
}

fn set_vcp(bus: &Path, code: u8, value: u16) -> Result<(), String> {
    let mut f = open_at(bus, DDC_ADDR).map_err(|e| e.to_string())?;
    f.write_all(&set_vcp_request(code, value)).map_err(|e| e.to_string())?;
    // The minimum gap the standard asks for before the next message.
    thread::sleep(Duration::from_millis(50));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_carry_the_ddc_checksum() {
        assert_eq!(get_vcp_request(0x10), vec![0x51, 0x82, 0x01, 0x10, 0xac]);
        assert_eq!(set_vcp_request(0x10, 70), vec![0x51, 0x84, 0x03, 0x10, 0x00, 0x46, 0xee]);
    }

    #[test]
    fn monitors_come_from_the_kernel() {
        let root = std::env::temp_dir().join(format!("favor-ddc-test-{}", std::process::id()));
        let mut edid = vec![0u8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0x41, 0x0c, 0xa1, 0xc1];
        edid.resize(128, 0);
        for (name, status, edid) in [
            ("card1-HDMI-A-1", "connected", edid.as_slice()),
            ("card1-DP-1", "disconnected", &[]),
            ("card1-DP-2", "connected", &[]),
            ("card2-eDP-1", "connected", &edid),
            ("renderD128", "", &[]),
        ] {
            let d = root.join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("status"), format!("{status}\n")).unwrap();
            fs::write(d.join("edid"), edid).unwrap();
        }
        let seen = plugged(&root);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!((seen[0].connector.file_name().unwrap().to_str().unwrap(), seen[0].id.as_str()), ("card1-HDMI-A-1", "PHL C1A1"));
        assert_eq!(named_bus(&seen[0].connector), None);
        let _ = fs::remove_dir_all(&root);
    }

    /// `cargo test -p favor-sys -- --ignored --nocapture monitors_of_this_computer`: only reads.
    #[test]
    #[ignore]
    fn monitors_of_this_computer() {
        let seen = plugged(Path::new("/sys/class/drm"));
        println!("{seen:?}");
        println!("{:?}", probe(&buses_of(&seen)));
    }

    #[test]
    fn reads_brightness_reply() {
        let mut r = vec![0x6e, 0x88, 0x02, 0x00, 0x10, 0x00, 0x00, 0x64, 0x00, 0x32];
        r.push(r.iter().fold(0x50, |a, b| a ^ b));
        assert_eq!(parse_vcp_reply(&r, 0x10), Ok((50, 100)));
        let mut bad = r.clone();
        bad[10] ^= 1;
        assert!(parse_vcp_reply(&bad, 0x10).is_err());
        let mut unsupported = vec![0x6e, 0x88, 0x02, 0x01, 0x10, 0, 0, 0, 0, 0];
        unsupported.push(unsupported.iter().fold(0x50, |a, b| a ^ b));
        assert!(parse_vcp_reply(&unsupported, 0x10).is_err());
    }

    #[test]
    fn edid_id() {
        let mut e = vec![0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];
        // "PHL": P=16, H=8, L=12 -> 0b0_10000_01000_01100 = 0x410c
        e.extend_from_slice(&[0x41, 0x0c, 0xa1, 0xc1]);
        assert_eq!(parse_edid_id(&e).as_deref(), Some("PHL C1A1"));
        assert_eq!(percent_to_raw(50.0, 100), 50);
        assert_eq!(percent_to_raw(100.0, 255), 255);
        let mut full = vec![0u8; 128];
        full[..12].copy_from_slice(&e);
        full[72..77].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
        full[77..90].copy_from_slice(b"PHL 27E1N\n   ");
        assert_eq!(parse_edid_name(&full).as_deref(), Some("PHL 27E1N"));
    }
}
