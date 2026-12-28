//! Applies Settings → Network: a static wired address (instead of DHCP) and own DNS servers.
//! DNS: `<favor_root>/system/dns.override` is read by `/etc/favor-dhcp.script`, so DHCP renewals
//! keep the chosen servers; an active VPN still installs its own DNS while connected.

use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use favor_config::Network;

pub fn dns_override_path(favor_root: &Path) -> PathBuf {
    favor_root.join("system").join("dns.override")
}

/// `a.b.c.d/nn` with a usable prefix.
pub fn parse_cidr(s: &str) -> Option<(Ipv4Addr, u8)> {
    let (ip, prefix) = s.trim().split_once('/').unwrap_or((s.trim(), "24"));
    let ip: Ipv4Addr = ip.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    (1..=32).contains(&prefix).then_some((ip, prefix))
}

pub fn valid_ip(s: &str) -> bool {
    s.trim().parse::<IpAddr>().is_ok()
}

/// Checks the form before anything is applied: `Err` names the first bad field.
pub fn validate(n: &Network) -> Result<(), &'static str> {
    if n.wired_manual {
        let (ip, prefix) = parse_cidr(&n.wired_address).ok_or("address")?;
        if !n.wired_gateway.trim().is_empty() {
            let gw: Ipv4Addr = n.wired_gateway.trim().parse().map_err(|_| "gateway")?;
            let mask = if prefix == 32 { u32::MAX } else { !(u32::MAX >> prefix) };
            if u32::from(ip) & mask != u32::from(gw) & mask {
                return Err("gateway");
            }
        }
    }
    if n.dns_servers.iter().any(|d| !valid_ip(d)) {
        return Err("dns");
    }
    Ok(())
}

fn ip(args: &[&str]) -> Result<(), String> {
    let out = Command::new("ip").args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// First wired interface (`/sys/class/net/*` with a device and no wireless directory).
pub fn wired_iface() -> Option<String> {
    first_wired(Path::new("/sys/class/net"))
}

/// The network of a modem (a directory of `/sys/class/net`): `favor-celld` looks after it.
pub fn is_mobile(iface: &Path) -> bool {
    let read = |f: &str| fs::read_to_string(iface.join(f)).unwrap_or_default();
    // 519: bare IP packets, nothing that a cable has.
    read("uevent").lines().any(|l| l == "DEVTYPE=wwan") || read("type").trim() == "519"
}

/// What the way to the internet costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Internet {
    None,
    /// Only the data of the mobile plan.
    Mobile,
    Free,
}

pub fn internet() -> Internet {
    let read = |f: &str| fs::read_to_string(f).unwrap_or_default();
    internet_of(&read("/proc/net/route"), &read("/proc/net/ipv6_route"), Path::new("/sys/class/net"))
}

fn internet_of(v4: &str, v6: &str, net: &Path) -> Internet {
    let v4 = v4.lines().skip(1).filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 7 && f[1] == "00000000" && f[7] == "00000000").then(|| f[0])
    });
    let v6 = v6.lines().filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 9 && f[0].bytes().all(|b| b == b'0') && f[1] == "00" && f[9] != "lo").then(|| f[9])
    });
    let ways: Vec<_> = v4.chain(v6).map(|i| net.join(i)).collect();
    if ways.is_empty() {
        return Internet::None;
    }
    // A tunnel goes over one of the others: over the modem when there is nothing else.
    let mobile = ways.iter().any(|w| is_mobile(w));
    let real = ways.iter().any(|w| !is_mobile(w) && w.join("device").exists());
    if mobile && !real { Internet::Mobile } else { Internet::Free }
}

fn first_wired(net: &Path) -> Option<String> {
    // The device's own USB port towards a computer is not a way out for it.
    let own = |d: &Path| fs::canonicalize(d).is_ok_and(|d| d.to_string_lossy().contains("/gadget"));
    let mut v: Vec<String> = fs::read_dir(net)
        .ok()?
        .flatten()
        .filter(|e| {
            let p = e.path();
            p.join("device").exists() && !is_mobile(&p) && !own(&p.join("device")) && !p.join("wireless").exists() && !p.join("phy80211").exists()
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v.into_iter().next()
}

const DHCPCD: &str = "/usr/sbin/dhcpcd";
/// DNS hook for dhcpcd: own DNS servers (Settings → Network) win over DHCP, a connected VPN keeps
/// its DNS (written by os-builder/build-image.sh).
const DHCP_SCRIPT: &str = "/etc/favor-dhcp.script";

/// A DHCP client is available on this system.
pub fn dhcp_available() -> bool {
    Path::new(DHCPCD).exists() || Path::new("/bin/udhcpc").exists()
}

/// Stops the DHCP client serving `iface` (dhcpcd, or udhcpc on older images).
pub fn stop_dhcp(iface: &str) {
    if Path::new(DHCPCD).exists() {
        let _ = Command::new(DHCPCD).args(["-x", iface]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
        let Ok(cmd) = fs::read(e.path().join("cmdline")) else { continue };
        let args: Vec<String> = cmd.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let is_udhcpc = args.first().is_some_and(|a| a.ends_with("udhcpc"));
        let serves = args.windows(2).any(|w| w[0] == "-i" && w[1] == iface);
        if is_udhcpc && serves {
            // SAFETY: kill(2) on a process id read from /proc.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
}

/// Starts DHCP on `iface` in the background (the lease is renewed while the client runs).
pub fn start_dhcp(iface: &str) {
    if Path::new(DHCPCD).exists() {
        let _ = Command::new(DHCPCD)
            .args(["-b", "-q", "-c", DHCP_SCRIPT, iface])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else if Path::new("/bin/udhcpc").exists() {
        let pid = format!("/run/udhcpc.{iface}.pid");
        let _ = Command::new("/bin/udhcpc")
            .args(["-i", iface, "-b", "-p", &pid, "-s", "/etc/udhcpc.script"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// DHCP for a way out that is taken only when there is no other.
pub fn start_dhcp_last(iface: &str, metric: &str) {
    if Path::new(DHCPCD).exists() {
        let _ = Command::new(DHCPCD)
            .args(["-b", "-q", "-m", metric, "-c", DHCP_SCRIPT, iface])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Static address or DHCP on the wired interface.
pub fn apply_wired(n: &Network) -> Result<(), String> {
    let Some(iface) = wired_iface() else { return Ok(()) };
    stop_dhcp(&iface);
    if n.wired_manual {
        let (addr, prefix) = parse_cidr(&n.wired_address).ok_or("address")?;
        let _ = ip(&["addr", "flush", "dev", &iface]);
        ip(&["link", "set", &iface, "up"])?;
        ip(&["addr", "add", &format!("{addr}/{prefix}"), "dev", &iface])?;
        if !n.wired_gateway.trim().is_empty() {
            ip(&["route", "replace", "default", "via", n.wired_gateway.trim(), "dev", &iface])?;
        }
    } else {
        start_dhcp(&iface);
    }
    Ok(())
}

/// Writes the DNS override (or removes it) and updates `/etc/resolv.conf` right away unless a
/// VPN currently owns it.
pub fn apply_dns(favor_root: &Path, n: &Network) -> Result<(), String> {
    let path = dns_override_path(favor_root);
    let vpn_active = Path::new("/run/favor-vpn/resolv.conf.orig").exists();
    if n.dns_servers.is_empty() {
        let _ = fs::remove_file(&path);
        return Ok(());
    }
    let body: String = n.dns_servers.iter().map(|d| format!("nameserver {}\n", d.trim())).collect();
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    fs::write(&path, &body).map_err(|e| e.to_string())?;
    if !vpn_active {
        fs::write("/etc/resolv.conf", format!("# FavorOS (Settings → Network)\n{body}")).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn apply(favor_root: &Path, n: &Network) -> Result<(), String> {
    validate(n).map_err(|f| format!("invalid {f}"))?;
    apply_wired(n)?;
    apply_dns(favor_root, n)
}

/// Current IPv4 address/prefix and default gateway of `iface` (for the form's placeholders).
pub fn current(iface: &str) -> (String, String) {
    let out = |args: &[&str]| Command::new("ip").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let addr = out(&["-4", "-o", "addr", "show", "dev", iface])
        .split_whitespace()
        .skip_while(|w| *w != "inet")
        .nth(1)
        .unwrap_or("")
        .to_string();
    let gw = crate::vpn::parse_default_route(&out(&["-4", "route", "show", "default"])).map(|(g, _)| g).unwrap_or_default();
    (addr, gw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_own_usb_port_is_not_a_wired_connection() {
        let d = tempfile::tempdir().unwrap();
        let dir = |p: &str| fs::create_dir_all(d.path().join(p)).unwrap();
        ["lo/gadget.0", "usb0", "wlan0/device", "wlan0/wireless"].into_iter().for_each(dir);
        std::os::unix::fs::symlink(d.path().join("lo/gadget.0"), d.path().join("usb0/device")).unwrap();
        assert_eq!(first_wired(d.path()), None);
        dir("wwan0/device");
        fs::write(d.path().join("wwan0/uevent"), "DEVTYPE=wwan\nINTERFACE=wwan0\n").unwrap();
        assert_eq!(first_wired(d.path()), None, "a modem");
        dir("usb1/device");
        assert_eq!(first_wired(d.path()).as_deref(), Some("usb1"), "a phone on a cable");
    }

    #[test]
    fn validation() {
        let mut n = Network { wired_manual: true, wired_address: "192.168.1.50/24".into(), wired_gateway: "192.168.1.1".into(), ..Default::default() };
        assert!(validate(&n).is_ok());
        n.wired_gateway = "10.0.0.1".into();
        assert_eq!(validate(&n), Err("gateway"), "gateway outside the subnet");
        n.wired_gateway = "192.168.1.1".into();
        n.wired_address = "192.168.1.300/24".into();
        assert_eq!(validate(&n), Err("address"));
        n.wired_address = "192.168.1.50".into();
        assert_eq!(parse_cidr(&n.wired_address), Some((Ipv4Addr::new(192, 168, 1, 50), 24)), "prefix defaults to /24");
        n.dns_servers = vec!["1.1.1.1".into(), "2606:4700:4700::1111".into()];
        assert!(validate(&n).is_ok());
        n.dns_servers.push("dns.google".into());
        assert_eq!(validate(&n), Err("dns"));
    }

    #[test]
    fn dns_override_file() {
        let d = tempfile::tempdir().unwrap();
        let n = Network { dns_servers: vec![], ..Default::default() };
        apply_dns(d.path(), &n).unwrap();
        assert!(!dns_override_path(d.path()).exists());
    }

    #[test]
    fn mobile_data_is_told_from_free_internet() {
        let d = tempfile::tempdir().unwrap();
        for i in ["wlan0/device", "wwan0/device", "tun0", "br0"] {
            fs::create_dir_all(d.path().join(i)).unwrap();
        }
        fs::write(d.path().join("wwan0/uevent"), "DEVTYPE=wwan\n").unwrap();
        let v4 = |on: &[&str]| {
            on.iter().fold("Iface\tDestination\n".to_string(), |t, i| t + &format!("{i}\t00000000\t0100A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n"))
        };
        let of = |on: &[&str]| internet_of(&v4(on), "", d.path());
        assert_eq!(of(&[]), Internet::None);
        assert_eq!(internet_of("Iface\nwlan0\t0000A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n", "", d.path()), Internet::None);
        assert_eq!(of(&["wwan0"]), Internet::Mobile);
        assert_eq!(of(&["tun0", "wwan0"]), Internet::Mobile);
        for on in [&["wlan0"][..], &["br0"], &["wwan0", "wlan0"], &["tun0", "wlan0"]] {
            assert_eq!(of(on), Internet::Free, "{on:?}");
        }
        let zero = "0".repeat(32);
        let v6 = |i: &str| format!("{zero} 00 {zero} 00 {zero} 00000400 00000001 00000000 00000003 {i}\n");
        assert_eq!(internet_of("", &v6("wwan0"), d.path()), Internet::Mobile);
        assert_eq!(internet_of("", &v6("lo"), d.path()), Internet::None);
    }
}
