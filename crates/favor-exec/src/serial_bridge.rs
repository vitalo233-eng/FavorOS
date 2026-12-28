//! `favor-win serial-bridge` (task 58.6): COM ports made by Windows drivers (USB-serial adapters
//! in Windows mode) as Linux terminals. Runs as the session user next to the Windows drivers;
//! for each such port it opens a pty and starts `favor-combridge.exe COMn` in Wine, which moves
//! data and port settings (baud rate, data bits, parity, stop bits) between the two. favor-init
//! links the pty as `/dev/ttyFavorN` (request files in `/run/favor-serial`).

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub const HELPER: &str = "/usr/lib/favoros/favor-combridge.exe";
pub const LINK_DIR: &str = "/run/favor-serial";

/// Port settings sent to the helper: baud, data bits, parity (0 none, 1 odd, 2 even), stop bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineSettings {
    pub baud: u32,
    pub bits: u8,
    pub parity: u8,
    pub stop: u8,
}

impl LineSettings {
    pub fn frame(&self) -> Vec<u8> {
        let mut f = vec![1, 7, 0];
        f.extend_from_slice(&self.baud.to_le_bytes());
        f.extend_from_slice(&[self.bits, self.parity, self.stop]);
        f
    }
}

pub fn data_frames(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 3);
    for chunk in data.chunks(u16::MAX as usize) {
        out.push(0);
        out.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out
}

/// Splits complete frames off the front of `buf`: (type, payload).
pub fn take_frames(buf: &mut Vec<u8>) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while buf.len() >= pos + 3 {
        let len = u16::from_le_bytes([buf[pos + 1], buf[pos + 2]]) as usize;
        if buf.len() < pos + 3 + len {
            break;
        }
        out.push((buf[pos], buf[pos + 3..pos + 3 + len].to_vec()));
        pos += 3 + len;
    }
    buf.drain(..pos);
    out
}

fn baud_of(speed: libc::speed_t) -> u32 {
    match speed {
        libc::B50 => 50, libc::B75 => 75, libc::B110 => 110, libc::B134 => 134, libc::B150 => 150,
        libc::B200 => 200, libc::B300 => 300, libc::B600 => 600, libc::B1200 => 1200,
        libc::B1800 => 1800, libc::B2400 => 2400, libc::B4800 => 4800, libc::B9600 => 9600,
        libc::B19200 => 19200, libc::B38400 => 38400, libc::B57600 => 57600,
        libc::B115200 => 115200, libc::B230400 => 230400, libc::B460800 => 460800,
        libc::B500000 => 500000, libc::B576000 => 576000, libc::B921600 => 921600,
        libc::B1000000 => 1000000, libc::B1152000 => 1152000, libc::B1500000 => 1500000,
        libc::B2000000 => 2000000, libc::B2500000 => 2500000, libc::B3000000 => 3000000,
        libc::B3500000 => 3500000, libc::B4000000 => 4000000,
        _ => 9600,
    }
}

fn settings_of(t: &libc::termios) -> LineSettings {
    // SAFETY: reading the speed of an initialised termios.
    let speed = unsafe { libc::cfgetospeed(t) };
    let bits = match t.c_cflag & libc::CSIZE {
        libc::CS5 => 5,
        libc::CS6 => 6,
        libc::CS7 => 7,
        _ => 8,
    };
    let parity = if t.c_cflag & libc::PARENB == 0 {
        0
    } else if t.c_cflag & libc::PARODD != 0 {
        1
    } else {
        2
    };
    let stop = if t.c_cflag & libc::CSTOPB != 0 { 2 } else { 1 };
    LineSettings { baud: baud_of(speed), bits, parity, stop }
}

/// A Windows-mode USB device is connected (usb_mode opens its usbfs node to the user).
fn any_windows_device() -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(buses) = fs::read_dir("/dev/bus/usb") else { return false };
    buses.flatten().any(|b| {
        fs::read_dir(b.path()).is_ok_and(|devs| {
            devs.flatten().any(|d| d.metadata().is_ok_and(|m| m.permissions().mode() & 0o777 == 0o666))
        })
    })
}

fn apply_session_display(c: &mut Command) {
    // SAFETY: getuid is always safe.
    let uid = unsafe { libc::getuid() };
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{uid}"));
    if Path::new(&runtime_dir).exists() {
        c.env("XDG_RUNTIME_DIR", &runtime_dir);
    }
    // Prefer XWayland (DISPLAY=:0) when available so Wine's explorer.exe uses winex11.drv,
    // matching compat-db.toml (use_wayland = false) and bridging Windows tray icons through
    // favor-tray's XEmbed systray (_NET_SYSTEM_TRAY_S0). Only fall back to WAYLAND_DISPLAY
    // when XWayland is unavailable (otherwise Wine prefers winewayland.drv over winex11.drv).
    let has_x11 = std::env::var_os("DISPLAY").is_some() || Path::new("/tmp/.X11-unix/X0").exists();
    if has_x11 {
        if std::env::var_os("DISPLAY").is_none() {
            c.env("DISPLAY", ":0");
        }
        c.env_remove("WAYLAND_DISPLAY");
    } else if std::env::var_os("WAYLAND_DISPLAY").is_none() && Path::new(&runtime_dir).join("wayland-0").exists() {
        c.env("WAYLAND_DISPLAY", "wayland-0");
    }
}

/// Wine command for background device-bridge helpers. Keeps the session display (XWayland
/// `DISPLAY=:0` with Wayland fallback) so `explorer.exe /desktop` initializes a real display
/// driver + system tray instead of `nulldrv`.
pub fn wine(runtime: &Path, prefix: &Path) -> Command {
    let mut c = Command::new(runtime);
    apply_session_display(&mut c);
    c.env("WINEPREFIX", prefix)
        .env("WINEARCH", "win64")
        .env("WINEDEBUG", "-all");
    c
}

/// COM ports registered by Windows drivers, without Wine's own (mapped to Linux ports in
/// dosdevices).
fn driver_ports(runtime: &Path, prefix: &Path) -> Vec<String> {
    let Ok(out) = wine(runtime, prefix).arg(HELPER).arg("list").stdin(Stdio::null()).stderr(Stdio::null()).output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|p| p.to_ascii_uppercase().starts_with("COM"))
        .filter(|p| fs::symlink_metadata(prefix.join("dosdevices").join(p.to_ascii_lowercase())).is_err())
        .collect()
}

struct Bridge {
    child: Child,
    link: PathBuf,
}

fn start(runtime: &Path, prefix: &Path, port: &str) -> Option<Bridge> {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty fills two descriptors on success.
    if unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) } != 0 {
        return None;
    }
    // SAFETY: both descriptors were just opened and are owned here.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // Raw by default, like a serial port; programs set their own mode.
    // SAFETY: termios of a valid tty.
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    unsafe {
        libc::tcgetattr(slave.as_raw_fd(), &mut t);
        libc::cfmakeraw(&mut t);
        libc::cfsetspeed(&mut t, libc::B9600);
        libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &t);
    }
    let pts = fs::read_link(format!("/proc/self/fd/{}", slave.as_raw_fd())).ok()?;

    let mut child = wine(runtime, prefix)
        .arg(HELPER)
        .arg(port)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdin = Arc::new(Mutex::new(child.stdin.take()?));
    let mut stdout = child.stdout.take()?;

    let _ = fs::create_dir_all(LINK_DIR);
    let link = Path::new(LINK_DIR).join(port.to_ascii_uppercase());
    let _ = fs::write(&link, pts.to_string_lossy().as_bytes());

    let mut master_r = fs::File::from(master.try_clone().ok()?);
    let mut master_w = fs::File::from(master);

    // Linux program -> port.
    {
        let stdin = stdin.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match master_r.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        if stdin.lock().map(|mut s| s.write_all(&data_frames(&buf[..n]))).is_err() {
                            break;
                        }
                    }
                    // EIO while no program has the terminal open: wait for one.
                    _ => thread::sleep(Duration::from_millis(100)),
                }
            }
        });
    }
    // Port -> Linux program.
    let name = port.to_string();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut chunk) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            for (kind, payload) in take_frames(&mut buf) {
                match kind {
                    0 => {
                        let _ = master_w.write_all(&payload);
                    }
                    2 => eprintln!("favor-win serial-bridge: {name}: {}", String::from_utf8_lossy(&payload)),
                    _ => {}
                }
            }
        }
    });
    // Port settings the program chose on its side of the terminal.
    thread::spawn(move || {
        let mut last = None;
        loop {
            // SAFETY: termios of the slave we keep open.
            let mut t: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut t) } != 0 {
                break;
            }
            let now = settings_of(&t);
            if last != Some(now) {
                if stdin.lock().map(|mut s| s.write_all(&now.frame())).is_err() {
                    break;
                }
                last = Some(now);
            }
            thread::sleep(Duration::from_millis(200));
        }
    });
    Some(Bridge { child, link })
}

/// NDIS, kernel streaming, and KMDF from the standard driver set replace Wine's stubs
/// for network, audio, video, HID, and KMDF drivers of Windows-mode devices.
fn kernel_libraries(runtime: &Path, prefix: &Path) {
    let std = Path::new(crate::print_bridge::STANDARD_DRIVERS);
    let drivers = prefix.join("drive_c/windows/system32/drivers");
    for lib in [
        "ndis.sys",
        "ks.sys",
        "ndisuio.sys",
        "portcls.sys",
        "drmk.sys",
        "wdfldr.sys",
        "wdf01000.sys",
        "mshidkmdf.sys",
    ] {
        let src = std.join(lib);
        if !src.exists() {
            continue;
        }
        let dst = drivers.join(lib);
        if fs::read(&src).ok() != fs::read(&dst).ok() {
            let _ = fs::create_dir_all(&drivers);
            let _ = fs::copy(&src, &dst);
        }
        let _ = wine(runtime, prefix)
            .args(["reg", "add", r"HKCU\Software\Wine\DllOverrides", "/v", lib, "/t", "REG_SZ", "/d", "native,builtin", "/f"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    // Standard USB class drivers (HID, composite, WinUSB, USB Audio/Video, USB Ethernet).
    // Wine's PnP looks for a device's driver only in C:\windows\inf and copies its files from
    // the INF's own folder, so each INF goes there as favor-<name>.inf with its .sys next to it.
    let inf_dir = prefix.join("drive_c/windows/inf");
    for (inf, sys) in [
        ("input.inf", "hidusb.sys"),
        ("usbccgp.inf", "usbccgp.sys"),
        ("winusb.inf", "winusb.sys"),
        ("usbaudio.inf", "usbaudio.sys"),
        ("usbvideo.inf", "lntuvc.sys"),
        ("usbrndis.inf", "usbrndis.sys"),
        ("usbasix.inf", "usbasix.sys"),
        ("smsc95xx.inf", "smsc95xx.sys"),
        ("wpdmtp.inf", "wpdmtp.sys"),
        ("bthusb.inf", "bthusb.sys"),
    ] {
        if !std.join(inf).exists() || !std.join(sys).exists() {
            continue;
        }
        let _ = fs::create_dir_all(&inf_dir);
        let _ = fs::create_dir_all(&drivers);
        for (src, dst) in [
            (std.join(inf), inf_dir.join(format!("favor-{inf}"))),
            (std.join(sys), inf_dir.join(sys)),
            (std.join(sys), drivers.join(sys)),
        ] {
            if fs::read(&src).ok() != fs::read(&dst).ok() {
                let _ = fs::copy(&src, &dst);
            }
        }
    }
    let reg_set = |key: &str, name: &str, kind: &str, data: &str| {
        let _ = wine(runtime, prefix)
            .args(["reg", "add", key, "/v", name, "/t", kind, "/d", data, "/f"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    };
    // ndisuio: NDIS protocol that favor-netbridge.exe reads adapters through, started with Wine.
    if drivers.join("ndisuio.sys").exists() {
        let key = r"HKLM\System\CurrentControlSet\Services\Ndisuio";
        reg_set(key, "Type", "REG_DWORD", "1");
        reg_set(key, "Start", "REG_DWORD", "2");
        reg_set(key, "ErrorControl", "REG_DWORD", "1");
        reg_set(key, "ImagePath", "REG_EXPAND_SZ", r"System32\drivers\ndisuio.sys");
    }
    // Wdf01000 (KMDF 1.33): demand-start (Start=3) so wdfldr.sys loads it via ZwLoadDriver
    // into the same winedevice.exe process as the requesting KMDF driver.
    if drivers.join("wdf01000.sys").exists() {
        let svc = r"HKLM\System\CurrentControlSet\Services\Wdf01000";
        reg_set(svc, "Type", "REG_DWORD", "1");
        reg_set(svc, "Start", "REG_DWORD", "3");
        reg_set(svc, "ErrorControl", "REG_DWORD", "1");
        reg_set(svc, "DisplayName", "REG_SZ", "Kernel Mode Driver Frameworks service");
        reg_set(svc, "ImagePath", "REG_EXPAND_SZ", r"System32\drivers\wdf01000.sys");
        let params = r"HKLM\System\CurrentControlSet\Services\Wdf01000\Parameters";
        reg_set(params, "MajorVersion", "REG_DWORD", "1");
        reg_set(params, "MinorVersion", "REG_DWORD", "33");
        reg_set(params, "BuildNumber", "REG_DWORD", "22000");
        reg_set(r"HKLM\System\CurrentControlSet\Control\Wdf\Kmdf\1", "Version", "REG_SZ", "1.33");
        reg_set(
            r"HKLM\System\CurrentControlSet\Control\Wdf\Kmdf\KmdfLibrary\Versions\1",
            "Service",
            "REG_SZ",
            "Wdf01000",
        );
    }
    // mshidkmdf: HID-to-KMDF pass-through minidriver for modern KMDF HID drivers.
    if drivers.join("mshidkmdf.sys").exists() {
        let svc = r"HKLM\System\CurrentControlSet\Services\mshidkmdf";
        reg_set(svc, "Type", "REG_DWORD", "1");
        reg_set(svc, "Start", "REG_DWORD", "3");
        reg_set(svc, "ErrorControl", "REG_DWORD", "1");
        reg_set(svc, "ImagePath", "REG_EXPAND_SZ", r"System32\drivers\mshidkmdf.sys");
    }
}

fn acquire_bridge_lock(prefix: &Path) -> Option<fs::File> {
    let _ = fs::create_dir_all(prefix);
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(prefix.join(".favor-device-bridge.lock"))
        .ok()?;
    // SAFETY: valid open file descriptor passed to flock.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    (rc == 0).then_some(file)
}

fn start_persistent_server(runtime: &Path, prefix: &Path) {
    let server = runtime.with_file_name("wineserver");
    if !server.exists() {
        return;
    }
    let mut s = Command::new(&server);
    apply_session_display(&mut s);
    let _ = s
        .arg("-p=15")
        .env("WINEPREFIX", prefix)
        .env("WINEARCH", "win64")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub fn run(runtime: &Path, prefix: &Path) -> ! {
    let Some(_lock) = acquire_bridge_lock(prefix) else {
        std::process::exit(0);
    };
    if any_windows_device() {
        start_persistent_server(runtime, prefix);
    }
    kernel_libraries(runtime, prefix);
    crate::theme_sync::sync_if_changed(runtime, prefix);
    if let Some(root) = prefix.parent() {
        let sys = favor_sysroot::WinSysroot::new(root, "User");
        let _ = crate::autorun_sync::sync_autorun(&sys);
    }
    let mut bridges: HashMap<String, Bridge> = HashMap::new();
    let mut printer_ports = Vec::new();
    let mut nets: HashMap<String, crate::net_bridge::NetBridge> = HashMap::new();
    let mut sounds: HashMap<String, crate::audio_bridge::AudioBridge> = HashMap::new();
    loop {
        crate::theme_sync::sync_if_changed(runtime, prefix);
        nets.retain(|_, b| b.alive());
        sounds.retain(|_, b| b.alive());
        crate::print_bridge::sync(runtime, prefix, &mut printer_ports);
        bridges.retain(|_, b| {
            let alive = matches!(b.child.try_wait(), Ok(None));
            if !alive {
                let _ = fs::remove_file(&b.link);
            }
            alive
        });
        if any_windows_device() {
            // Keep wineserver alive for 15s after each client exits (refreshed every 5s loop),
            // so winedevice.exe and its /dev/uhid bridges stay up continuously even with no
            // Windows GUI app open, without spawning a console window.
            start_persistent_server(runtime, prefix);
            for (i, dev) in crate::audio_bridge::devices(runtime, prefix).into_iter().enumerate() {
                if !sounds.contains_key(&dev.path) {
                    if let Some(b) = crate::audio_bridge::start(runtime, prefix, i, &dev) {
                        sounds.insert(dev.path.clone(), b);
                    }
                }
            }
            for dev in crate::net_bridge::adapters(runtime, prefix) {
                if !nets.contains_key(&dev) {
                    if let Some(b) = crate::net_bridge::start(runtime, prefix, &dev) {
                        nets.insert(dev, b);
                    }
                }
            }
            if Path::new(HELPER).exists() {
                for port in driver_ports(runtime, prefix) {
                    if !bridges.contains_key(&port) {
                        if let Some(b) = start(runtime, prefix, &port) {
                            bridges.insert(port, b);
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_roundtrip_and_settings() {
        let mut buf = data_frames(b"hello");
        buf.extend(LineSettings { baud: 115200, bits: 8, parity: 2, stop: 1 }.frame());
        buf.extend_from_slice(&[0, 4]); // incomplete
        let frames = take_frames(&mut buf);
        assert_eq!(frames[0], (0, b"hello".to_vec()));
        assert_eq!(frames[1], (1, vec![0x00, 0xc2, 0x01, 0x00, 8, 2, 1]));
        assert_eq!(buf, vec![0, 4]);
    }

    #[test]
    fn reads_termios_settings() {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        unsafe { libc::cfsetspeed(&mut t, libc::B57600) };
        t.c_cflag |= libc::CS7 | libc::PARENB | libc::PARODD | libc::CSTOPB;
        assert_eq!(settings_of(&t), LineSettings { baud: 57600, bits: 7, parity: 1, stop: 2 });
    }
}
