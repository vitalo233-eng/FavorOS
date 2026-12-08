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
    let mut v: Vec<String> = fs::read_dir("/sys/class/net")
        .ok()?
        .flatten()
        .filter(|e| {
            let p = e.path();
            p.join("device").exists() && !p.join("wireless").exists() && !p.join("phy80211").exists()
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
}
