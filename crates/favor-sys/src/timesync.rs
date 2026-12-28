//! Network time: a small SNTP client (RFC 4330) that sets the system clock and the hardware
//! clock, plus manual clock setting. favor-init syncs at boot and every hour; Settings shows the
//! last result from `/run/favoros/timesync` and can sync on demand.

use std::io;
use std::net::{ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Public servers tried in order.
pub const SERVERS: &[&str] = &["pool.ntp.org", "time.cloudflare.com", "time.google.com", "europe.pool.ntp.org"];

/// Seconds between 1900-01-01 (NTP era 0) and 1970-01-01.
const NTP_UNIX_DELTA: f64 = 2_208_988_800.0;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Status {
    pub ok: bool,
    /// Unix time of the attempt.
    pub at: u64,
    pub server: String,
    /// How far the clock was off, in milliseconds (positive: it was behind).
    pub offset_ms: i64,
    pub error: String,
}

pub fn status_file() -> PathBuf {
    PathBuf::from("/run/favoros/timesync")
}

impl Status {
    fn to_text(&self) -> String {
        format!(
            "ok={}\nat={}\nserver={}\noffset_ms={}\nerror={}\n",
            self.ok,
            self.at,
            self.server,
            self.offset_ms,
            self.error.replace('\n', " ")
        )
    }

    fn from_text(t: &str) -> Self {
        let mut s = Status::default();
        for line in t.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "ok" => s.ok = v == "true",
                "at" => s.at = v.parse().unwrap_or(0),
                "server" => s.server = v.into(),
                "offset_ms" => s.offset_ms = v.parse().unwrap_or(0),
                "error" => s.error = v.into(),
                _ => {}
            }
        }
        s
    }

    pub fn save(&self, path: &Path) {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(path, self.to_text());
    }

    pub fn load(path: &Path) -> Option<Self> {
        std::fs::read_to_string(path).ok().map(|t| Self::from_text(&t))
    }
}

fn now_f64() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn put_ts(buf: &mut [u8], unix: f64) {
    let ntp = unix + NTP_UNIX_DELTA;
    let secs = ntp.trunc() as u64 as u32;
    let frac = (ntp.fract() * 4_294_967_296.0) as u64 as u32;
    buf[..4].copy_from_slice(&secs.to_be_bytes());
    buf[4..8].copy_from_slice(&frac.to_be_bytes());
}

fn get_ts(buf: &[u8]) -> f64 {
    let secs = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as f64;
    let frac = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as f64 / 4_294_967_296.0;
    // Era 1 starts in 2036: small values mean the next era.
    let secs = if secs < 2_147_483_648.0 { secs + 4_294_967_296.0 } else { secs };
    secs + frac - NTP_UNIX_DELTA
}

fn request(t1: f64) -> [u8; 48] {
    let mut req = [0u8; 48];
    req[0] = 0x23; // LI 0, version 4, mode 3 (client)
    put_ts(&mut req[40..48], t1);
    req
}

/// Clock offset in seconds from a server reply (`t1` sent, `t4` received, both local time).
fn offset_from(req: &[u8; 48], resp: &[u8], t1: f64, t4: f64) -> Result<f64, String> {
    if resp.len() < 48 {
        return Err("short reply".into());
    }
    if resp[0] & 0x07 != 4 && resp[0] & 0x07 != 5 {
        return Err("not a server reply".into());
    }
    if resp[0] >> 6 == 3 || resp[1] == 0 || resp[1] > 15 {
        return Err("server is not synchronised".into());
    }
    if resp[24..32] != req[40..48] {
        return Err("reply does not match the request".into());
    }
    let t2 = get_ts(&resp[32..40]);
    let t3 = get_ts(&resp[40..48]);
    Ok(((t2 - t1) + (t3 - t4)) / 2.0)
}

/// Asks one server how far the local clock is off (seconds, positive: local clock is behind).
pub fn query(server: &str, timeout: Duration) -> Result<f64, String> {
    let addr = (server, 123)
        .to_socket_addrs()
        .map_err(|e| format!("{server}: {e}"))?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| format!("{server}: no address"))?;
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    let t1 = now_f64();
    let req = request(t1);
    sock.send_to(&req, addr).map_err(|e| format!("{server}: {e}"))?;
    let mut buf = [0u8; 68];
    let (n, _) = sock.recv_from(&mut buf).map_err(|e| format!("{server}: {e}"))?;
    let t4 = now_f64();
    offset_from(&req, &buf[..n], t1, t4).map_err(|e| format!("{server}: {e}"))
}

/// Sets the system clock to `unix` seconds and stores it in the hardware clock (UTC).
pub fn set_clock(unix: f64) -> io::Result<()> {
    let ts = libc::timespec { tv_sec: unix.trunc() as libc::time_t, tv_nsec: (unix.fract() * 1e9) as libc::c_long };
    // SAFETY: plain syscall with a valid timespec.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let _ = write_rtc();
    Ok(())
}

/// The newest moment known to have passed: when `files` were last written.
fn latest(files: &[&Path]) -> Option<SystemTime> {
    files.iter().filter_map(|f| std::fs::metadata(f).ok()?.modified().ok()).max()
}

/// A clock behind the last moment known to have passed is moved up to it, before the network
/// tells the time. Tablets keep no time of their own: they start in 1970, where every
/// certificate and signing key is "not valid yet". The hardware clock is left alone. True when moved.
pub fn raise_clock(files: &[&Path]) -> bool {
    let Some(at) = latest(files).filter(|t| *t > SystemTime::now()) else { return false };
    let Ok(d) = at.duration_since(UNIX_EPOCH) else { return false };
    let ts = libc::timespec { tv_sec: d.as_secs() as libc::time_t, tv_nsec: d.subsec_nanos() as libc::c_long };
    // SAFETY: plain syscall with a valid timespec.
    unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) == 0 }
}

/// Remembers that this moment has passed, for `raise_clock` of the next start.
pub fn remember_time(file: &Path) {
    if let Some(d) = file.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(file, "");
}

/// System time → hardware clock (UTC) through the kernel RTC driver, so the next boot starts
/// with the right time. True when written.
pub fn write_rtc() -> bool {
    use std::os::fd::AsRawFd;
    // struct rtc_time from <linux/rtc.h>: nine ints.
    #[repr(C)]
    struct RtcTime([libc::c_int; 9]);
    const RTC_SET_TIME: libc::c_ulong = 0x4024_700a; // _IOW('p', 0x0a, struct rtc_time)
    let Some(dev) = ["/dev/rtc0", "/dev/rtc"].into_iter().find(|d| Path::new(d).exists()) else { return false };
    let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(dev) else { return false };
    // SAFETY: time/gmtime_r fill our zeroed tm; the ioctl reads a valid rtc_time.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&t, &mut tm);
        let rt = RtcTime([tm.tm_sec, tm.tm_min, tm.tm_hour, tm.tm_mday, tm.tm_mon, tm.tm_year, tm.tm_wday, tm.tm_yday, 0]);
        libc::ioctl(f.as_raw_fd(), RTC_SET_TIME as _, &rt) == 0
    }
}

/// Queries the servers in turn and corrects the clock with the first answer. The result is
/// written to `status_file()` either way.
pub fn sync() -> Status {
    let mut errors = vec![];
    for server in SERVERS {
        match query(server, Duration::from_secs(3)) {
            Ok(off) => {
                let mut st = Status { ok: true, server: (*server).into(), offset_ms: (off * 1000.0).round() as i64, ..Default::default() };
                if off.abs() > 0.05 {
                    if let Err(e) = set_clock(now_f64() + off) {
                        st.ok = false;
                        st.error = e.to_string();
                    }
                }
                st.at = now_f64() as u64;
                st.save(&status_file());
                return st;
            }
            Err(e) => errors.push(e),
        }
    }
    let st = Status { ok: false, at: now_f64() as u64, error: errors.join("; "), ..Default::default() };
    st.save(&status_file());
    st
}

extern "C" {
    fn tzset();
}

/// Services answering the caller's time zone by IP address as plain text ("Europe/Kyiv").
pub const GEO_SERVICES: &[&str] = &["https://ipapi.co/timezone", "https://ipinfo.io/timezone"];

/// A zone id that exists in the system zone database.
pub fn valid_zone(zone: &str) -> bool {
    !zone.is_empty()
        && !zone.contains("..")
        && zone.chars().all(|c| c.is_ascii_alphanumeric() || "/_-+".contains(c))
        && Path::new("/usr/share/zoneinfo").join(zone).is_file()
}

/// The time zone of the network the computer is on (by its public IP), if it can be found.
pub fn detect_timezone() -> Option<String> {
    for url in GEO_SERVICES {
        let out = std::process::Command::new("curl")
            .args(["-fsS", "--max-time", "6", "-A", "FavorOS", url])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            continue;
        }
        let zone = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if valid_zone(&zone) {
            return Some(zone);
        }
    }
    None
}

/// Makes `zone` the system time zone (/etc/localtime, /etc/timezone). False for unknown zones.
pub fn link_timezone(zone: &str) -> bool {
    if !valid_zone(zone) {
        return false;
    }
    let file = Path::new("/usr/share/zoneinfo").join(zone);
    if std::fs::read_link("/etc/localtime").ok().as_deref() != Some(file.as_path()) {
        let _ = std::fs::remove_file("/etc/localtime");
        let _ = std::os::unix::fs::symlink(&file, "/etc/localtime");
        let _ = std::fs::write("/etc/timezone", format!("{zone}\n"));
    }
    true
}

/// Local calendar time → Unix seconds (honours /etc/localtime).
pub fn local_to_unix(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Option<i64> {
    if !(1970..=2200).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // SAFETY: tm is zero-initialised and filled before mktime reads it.
    unsafe {
        tzset();
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = year - 1900;
        tm.tm_mon = month as i32 - 1;
        tm.tm_mday = day as i32;
        tm.tm_hour = hour as i32;
        tm.tm_min = minute as i32;
        tm.tm_sec = second as i32;
        tm.tm_isdst = -1;
        let t = libc::mktime(&mut tm);
        // mktime normalises 31.02 to 03.03: refuse dates that do not exist.
        (t != -1 && tm.tm_mday == day as i32 && tm.tm_mon == month as i32 - 1).then_some(t as i64)
    }
}

/// Current local time: (year, month, day, hour, minute, second).
pub fn local_now() -> (i32, u32, u32, u32, u32, u32) {
    // SAFETY: localtime_r writes into our tm.
    unsafe {
        tzset();
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        (tm.tm_year + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_round_trip() {
        let mut b = [0u8; 8];
        put_ts(&mut b, 1_800_000_000.25);
        assert!((get_ts(&b) - 1_800_000_000.25).abs() < 1e-6);
        // After the 2036 NTP era rollover.
        put_ts(&mut b, 2_100_000_000.5);
        assert!((get_ts(&b) - 2_100_000_000.5).abs() < 1e-6);
    }

    #[test]
    fn the_newest_file_tells_the_time() {
        let dir = std::env::temp_dir().join(format!("favor-clock-{}", std::process::id()));
        let (old, new) = (dir.join("image"), dir.join("system/clock"));
        remember_time(&new);
        std::fs::write(&old, "").unwrap();
        let then = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(then).unwrap();
        assert_eq!(latest(&[&old, &dir.join("none")]), Some(then));
        assert!(latest(&[&old, &new]).unwrap() > then);
        assert_eq!(latest(&[&dir.join("none")]), None);
        // A clock that is right is not touched.
        assert!(!raise_clock(&[&old]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn offset_from_reply() {
        let t1 = 1_800_000_000.0;
        let req = request(t1);
        let mut resp = [0u8; 48];
        resp[0] = 0x24; // v4 server
        resp[1] = 2;
        resp[24..32].copy_from_slice(&req[40..48]);
        // Server is 10 s ahead; 0.2 s round trip.
        put_ts(&mut resp[32..40], t1 + 10.1);
        put_ts(&mut resp[40..48], t1 + 10.1);
        let off = offset_from(&req, &resp, t1, t1 + 0.2).unwrap();
        assert!((off - 10.0).abs() < 1e-3, "{off}");
        let mut bad = resp;
        bad[1] = 0;
        assert!(offset_from(&req, &bad, t1, t1 + 0.2).is_err());
        let mut forged = resp;
        forged[24] ^= 1;
        assert!(offset_from(&req, &forged, t1, t1 + 0.2).is_err());
    }

    #[test]
    fn status_and_local_time() {
        let s = Status { ok: true, at: 5, server: "pool.ntp.org".into(), offset_ms: -42, error: String::new() };
        assert_eq!(Status::from_text(&s.to_text()), s);
        assert!(local_to_unix(2026, 2, 31, 10, 0, 0).is_none());
        let t = local_to_unix(2026, 12, 8, 12, 30, 0).unwrap();
        assert!(t > 1_790_000_000);
    }
}
