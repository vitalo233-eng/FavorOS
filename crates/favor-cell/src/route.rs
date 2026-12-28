//! The way into the internet over the card. It is there beside Wi-Fi and the cable, with a longer
//! metric: as soon as those are gone the traffic goes over the card, without a wait.

use std::net::IpAddr;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::mm::{Address, Way};

/// Longer than what dhcpcd gives to Wi-Fi (3000 and the number of the interface).
pub const METRIC: &str = "20000";

pub trait Road: Send {
    fn up(&mut self, way: &Way);
    fn down(&mut self, interface: &str);
    /// Nothing better than this interface leads out.
    fn leads(&mut self, interface: &str) -> bool;
    fn names(&mut self, servers: &[IpAddr]);
    /// Bytes received and sent since the interface is there.
    fn counters(&mut self, interface: &str) -> Option<(u64, u64)>;
    /// A call or a message may end the sleep of the device.
    fn wakes(&mut self, _on: bool) {}
    fn manager_anew(&mut self) {}
}

pub struct System;

fn ip(args: &[&str]) -> bool {
    let ok = Command::new("ip").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if !ok {
        // Without the arguments: an address says where somebody is.
        eprintln!("[favor-celld] ip {} {}: refused", args.first().unwrap_or(&""), args.get(1).unwrap_or(&""));
    }
    ok
}

/// `Iface Destination Gateway Flags RefCnt Use Metric Mask …`: the default route with the
/// shortest metric.
fn best_v4(table: &str) -> Option<&str> {
    let routes = table.lines().skip(1).filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 7 && f[1] == "00000000" && f[7] == "00000000").then(|| Some((f[6].parse::<u64>().ok()?, f[0])))?
    });
    routes.min_by_key(|r| r.0).map(|r| r.1)
}

/// `Destination Prefix Source Prefix NextHop Metric RefCnt Use Flags Iface`.
fn best_v6(table: &str) -> Option<&str> {
    let routes = table.lines().filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let flags = u32::from_str_radix(f.get(8)?, 16).ok()?;
        // Up, and not the one that only refuses.
        (f[1] == "00" && flags & 1 != 0 && flags & 0x200 == 0).then(|| Some((u64::from_str_radix(f[5], 16).ok()?, *f.get(9)?)))?
    });
    routes.min_by_key(|r| r.0).map(|r| r.1)
}

impl Road for System {
    fn wakes(&mut self, on: bool) {
        crate::watch::let_modem_wake(Path::new("/sys"), on);
    }

    fn manager_anew(&mut self) {
        crate::service::start_manager_anew();
    }

    fn up(&mut self, way: &Way) {
        let dev = way.interface.as_str();
        ip(&["link", "set", dev, "up"]);
        let both = [("-4", &way.v4), ("-6", &way.v6)];
        if let Some(mtu) = both.iter().filter_map(|(_, a)| a.as_ref()).map(|a| a.mtu).filter(|m| *m >= 1280).min() {
            // What the network allows may be more than the line takes with its own headers.
            let own = std::fs::read_to_string(Path::new("/sys/class/net").join(dev).join("mtu")).ok().and_then(|m| m.trim().parse::<u32>().ok());
            if own.is_none_or(|own| mtu < own) {
                ip(&["link", "set", dev, "mtu", &mtu.to_string()]);
            }
        }
        for (family, a) in both {
            match a {
                Some(Address { fixed: Some((address, prefix)), .. }) => {
                    ip(&[family, "addr", "replace", &format!("{address}/{prefix}"), "dev", dev]);
                    // The other end is all there is on this line: no gateway to look for.
                    ip(&[family, "route", "replace", "default", "dev", dev, "metric", METRIC]);
                }
                Some(_) if family == "-4" => favor_sys::netconfig::start_dhcp_last(dev, METRIC),
                // The kernel takes what the network announces.
                _ => {}
            }
        }
    }

    fn down(&mut self, dev: &str) {
        if Path::new("/sys/class/net").join(dev).exists() {
            favor_sys::netconfig::stop_dhcp(dev);
            ip(&["addr", "flush", "dev", dev]);
        }
    }

    fn leads(&mut self, dev: &str) -> bool {
        let read = |f: &str| std::fs::read_to_string(f).unwrap_or_default();
        let (v4, v6) = (read("/proc/net/route"), read("/proc/net/ipv6_route"));
        best_v4(&v4).or_else(|| best_v6(&v6)) == Some(dev)
    }

    fn names(&mut self, servers: &[IpAddr]) {
        // The person's own servers win everywhere; a VPN gets back what is written here.
        if servers.is_empty() || Path::new("/var/lib/favoros/system/dns.override").exists() {
            return;
        }
        let vpn = Path::new("/run/favor-vpn/resolv.conf.orig");
        let file = if vpn.exists() { vpn } else { Path::new("/etc/resolv.conf") };
        let body: String = servers.iter().map(|s| format!("nameserver {s}\n")).collect();
        if std::fs::read_to_string(file).ok().as_deref() != Some(&body) {
            let _ = std::fs::write(file, body);
        }
    }

    fn counters(&mut self, dev: &str) -> Option<(u64, u64)> {
        let read = |f: &str| std::fs::read_to_string(Path::new("/sys/class/net").join(dev).join("statistics").join(f)).ok()?.trim().parse().ok();
        Some((read("rx_bytes")?, read("tx_bytes")?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shortest_metric_leads() {
        let head = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n";
        let wwan = "wwan0\t00000000\t00000000\t0001\t0\t0\t20000\t00000000\t0\t0\t0\n";
        let wlan = "wlan0\t00000000\t0101A8C0\t0003\t0\t0\t3003\t00000000\t0\t0\t0\nwlan0\t0001A8C0\t00000000\t0001\t0\t0\t3003\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(best_v4(&format!("{head}{wwan}{wlan}")), Some("wlan0"));
        assert_eq!(best_v4(&format!("{head}{wwan}")), Some("wwan0"));
        assert_eq!(best_v4(head), None);
        let zero = "0".repeat(32);
        let v6 = format!("{zero} 00 {zero} 00 {zero} 00004e20 00000001 00000000 00000001 wwan0\n{zero} 00 {zero} 00 {zero} ffffffff 00000001 00000000 00200200 lo\n");
        assert_eq!(best_v6(&v6), Some("wwan0"));
    }
}
