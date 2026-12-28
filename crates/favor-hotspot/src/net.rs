//! Addresses, routes and rules of the hotspot. Everything made here is made to be taken back: the
//! rules live in a table of their own, what else was changed is written down in [`Undo`].

use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use favor_sys::wireless::HOTSPOT_IFACE as IFACE;
use serde::{Deserialize, Serialize};

use crate::{Uplink, UplinkKind};

/// Routing table and rule number of a chosen uplink.
const TABLE: &str = "7710";
/// Android containers.
const ANDROID: &str = "fd-";

/// Runs a tool; `Err` is what it said.
pub fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).output().map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub fn said(program: &str, args: &[&str]) -> String {
    run(program, args).unwrap_or_default()
}

// ───────────────────────────── The network of the hotspot ─────────────────────────────

/// A /24: the computer is its first address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subnet(pub [u8; 3]);

impl Subnet {
    pub fn host(self, n: u8) -> Ipv4Addr {
        Ipv4Addr::new(self.0[0], self.0[1], self.0[2], n)
    }
    pub fn own(self) -> Ipv4Addr {
        self.host(1)
    }
    pub fn cidr(self) -> String {
        format!("{}/24", self.host(0))
    }
    pub fn holds(self, a: Ipv4Addr) -> bool {
        a.octets()[..3] == self.0
    }
}

fn mask(len: u32) -> u32 {
    u32::MAX.checked_shl(32 - len.min(32)).unwrap_or(0)
}

/// Networks named in `ip -4 route show table all`: destinations and the computer's own addresses.
/// The default route, also cut in halves by a VPN, is not a network.
fn taken(routes: &str) -> Vec<(u32, u32)> {
    routes
        .lines()
        .flat_map(|l| {
            let mut words = l.split_whitespace();
            let first = words.next().unwrap_or("");
            let to = if first.parse::<Ipv4Addr>().is_ok() || first.contains('/') { first } else { words.next().unwrap_or("") };
            let own = l.split_whitespace().skip_while(|w| *w != "via").nth(1).unwrap_or("");
            [to, own].map(String::from)
        })
        .filter_map(|n| {
            let (a, len) = n.split_once('/').unwrap_or((&n, "32"));
            let (a, len) = (a.parse::<Ipv4Addr>().ok()?, len.parse::<u32>().ok()?);
            (len > 1).then(|| (u32::from(a) & mask(len), len))
        })
        .collect()
}

/// A network nobody here uses. `routes` is `ip -4 route show table all`; `more` are networks that
/// are known but not up now.
pub fn free_subnet(routes: &str, more: &[&str]) -> Subnet {
    let mut used = taken(routes);
    used.extend(more.iter().flat_map(|n| taken(n)));
    // Android's containers, and Docker's usual ones, may start later.
    used.extend(taken("10.200.0.0/16\n172.17.0.0/16\n172.18.0.0/16\n"));
    let clash = |s: Subnet| {
        let own = u32::from(s.host(0));
        used.iter().any(|(net, len)| {
            let m = mask((*len).min(24));
            own & m == net & m
        })
    };
    let tens = (42..=199).map(|n| Subnet([10, n, 77]));
    let homes = (60..=250).map(|n| Subnet([192, 168, n]));
    let middle = (20..=31).map(|n| Subnet([172, n, 77]));
    tens.chain(homes).chain(middle).find(|s| !clash(*s)).unwrap_or(Subnet([10, 42, 77]))
}

// ───────────────────────────── Where the internet comes from ─────────────────────────────

/// `dev X` and the gateway of the ways to everywhere, the ones this computer prefers first.
fn ways(routes: &str) -> Vec<(String, Option<String>)> {
    let word = |l: &str, k: &str| l.split_whitespace().skip_while(|w| *w != k).nth(1).map(String::from);
    let mut out: Vec<(u32, String, Option<String>)> = routes
        .lines()
        .filter_map(|l| {
            let half = l.starts_with("0.0.0.0/1 ");
            if !half && !l.starts_with("default ") {
                return None;
            }
            let metric = word(l, "metric").and_then(|m| m.parse().ok()).unwrap_or(0);
            // Half of everything is more exact than the default route and always wins.
            Some((if half { 0 } else { metric + 1 }, word(l, "dev")?, word(l, "via")))
        })
        .filter(|(_, dev, _)| dev != IFACE)
        .collect();
    out.sort_by_key(|w| w.0);
    let mut seen: Vec<(String, Option<String>)> = Vec::new();
    for (_, dev, via) in out {
        if !seen.iter().any(|(d, _)| *d == dev) {
            seen.push((dev, via));
        }
    }
    seen
}

pub fn main_routes() -> String {
    said("ip", &["-4", "route", "show"])
}

pub fn all_routes() -> String {
    said("ip", &["-4", "route", "show", "table", "all"])
}

/// The interface this computer reaches the internet over.
pub fn default_dev(routes: &str) -> Option<String> {
    ways(routes).into_iter().next().map(|(d, _)| d)
}

/// The one connection guests may leave through: the chosen one, or the one this computer itself
/// reaches the internet over. Whatever else it has a route to is not theirs.
pub fn way_out(routes: &str, chosen: &str) -> Option<String> {
    if chosen.is_empty() { default_dev(routes) } else { Some(chosen.into()) }
}

fn kind_of(iface: &str, vpns: &[(String, String)]) -> UplinkKind {
    let sys = Path::new("/sys/class/net").join(iface);
    if vpns.iter().any(|(i, _)| i == iface) || !sys.join("device").exists() && (iface.starts_with("tun") || iface.starts_with("wg")) {
        UplinkKind::Vpn
    } else if sys.join("phy80211").exists() {
        UplinkKind::Wifi
    } else if iface.starts_with("wwan") || iface.starts_with("rmnet") || iface.starts_with("ppp") {
        UplinkKind::Mobile
    } else if fs::canonicalize(sys.join("device/subsystem")).is_ok_and(|p| p.ends_with("bus/usb")) {
        UplinkKind::Usb
    } else {
        UplinkKind::Cable
    }
}

/// Connections to share: those that lead to the internet now, the VPNs of this computer, and the
/// chosen one even when it is gone. `ssids` names the Wi-Fi interfaces.
pub fn uplinks(routes: &str, ssids: &[(String, String)], chosen: &str) -> Vec<Uplink> {
    let vpns: Vec<(String, String)> =
        favor_sys::vpn::list(&favor_config::favor_root()).iter().map(|c| (c.iface(), c.name.clone())).collect();
    let up = ways(routes);
    let mut ids: Vec<String> = up.iter().map(|(d, _)| d.clone()).filter(|d| !d.starts_with(ANDROID)).collect();
    ids.sort_by_key(|d| kind_of(d, &vpns) as u8);
    for id in vpns.iter().map(|(i, _)| i.as_str()).chain([chosen]) {
        if !id.is_empty() && !ids.iter().any(|i| i == id) {
            ids.push(id.into());
        }
    }
    ids.into_iter()
        .map(|id| {
            let kind = kind_of(&id, &vpns);
            let name = vpns.iter().chain(ssids).find(|(i, _)| *i == id).map(|(_, n)| n.clone());
            Uplink { up: up.iter().any(|(d, _)| *d == id), kind, name: name.unwrap_or_default(), id }
        })
        .collect()
}

/// The internet to share comes over Wi-Fi: over the chosen connection, or over whatever is under
/// the VPN.
pub fn needs_wifi(routes: &str, uplinks: &[Uplink], chosen: &str) -> bool {
    let kind = |id: &str| uplinks.iter().find(|u| u.id == id).map(|u| u.kind);
    match kind(chosen) {
        Some(UplinkKind::Wifi) => true,
        Some(UplinkKind::Vpn) | None => {
            let real = ways(routes).into_iter().find(|(d, _)| kind(d).is_some_and(|k| k != UplinkKind::Vpn));
            real.is_some_and(|(d, _)| kind(&d) == Some(UplinkKind::Wifi))
        }
        Some(_) => false,
    }
}

// ───────────────────────────── Rules ─────────────────────────────

/// The table of the hotspot. The firewall of FavorOS (`favor_fw`) has the last word after it:
/// «accept» here only means «no objection». `out` is the [`way_out`]; without one nobody leaves.
pub fn ruleset(net: Subnet, out: Option<&str>, open_to_guests: bool) -> String {
    let own = net.own();
    let cidr = net.cidr();
    let guests = if open_to_guests { "accept" } else { "drop" };
    let way = out.map_or("drop".into(), |o| format!("oifname != \"{o}\" drop"));
    format!(
        r#"table inet favor_hotspot
delete table inet favor_hotspot
table inet favor_hotspot {{
	chain input {{
		type filter hook input priority filter - 5; policy accept;
		iifname "{IFACE}" jump to_computer
	}}
	chain to_computer {{
		udp sport 68 udp dport 67 accept
		meta nfproto ipv6 drop
		ip saddr != {cidr} drop
		ct state established,related accept
		ip daddr {own} meta l4proto {{ tcp, udp }} th dport 53 accept
		ip daddr {own} icmp type echo-request limit rate 10/second accept
		{guests}
	}}
	chain forward {{
		type filter hook forward priority filter - 5; policy accept;
		iifname "{IFACE}" jump from_guests
		oifname "{IFACE}" jump to_guests
	}}
	chain from_guests {{
		meta nfproto ipv6 drop
		ip saddr != {cidr} drop
		oifname "{ANDROID}*" drop
		{way}
		tcp flags syn tcp option maxseg size set rt mtu
		accept
	}}
	chain to_guests {{
		ct state established,related accept
		drop
	}}
	chain leave {{
		type nat hook postrouting priority srcnat; policy accept;
		ip saddr {cidr} oifname != "{IFACE}" masquerade
	}}
}}
"#
    )
}

pub fn load_rules(text: &str) -> Result<(), String> {
    use std::io::Write;
    let mut c = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("nft: {e}"))?;
    if let Some(mut i) = c.stdin.take() {
        i.write_all(text.as_bytes()).map_err(|e| format!("nft: {e}"))?;
    }
    let out = c.wait_with_output().map_err(|e| format!("nft: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(format!("nft: {}", String::from_utf8_lossy(&out.stderr).trim())) }
}

/// The firewall is on and has no place for the hotspot: it blocks everything that goes out, or was
/// loaded by an older system.
pub fn firewall_blocks() -> bool {
    run("nft", &["list", "chain", "inet", "favor_fw", "forward"]).is_ok_and(|t| !t.contains(IFACE))
}

// ───────────────────────────── What is to be put back ─────────────────────────────

/// Changes outside the table and the interface of the hotspot, kept in a file: a service that was
/// killed puts them back at its next start.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Undo {
    /// Forwarding was off.
    pub forward: bool,
    /// The client interface that was taken down.
    pub client: Option<String>,
    /// The network it was in.
    pub network: Option<String>,
    /// The uplink whose check of return paths was strict.
    pub strict: Option<String>,
}

const FORWARD: &str = "/proc/sys/net/ipv4/ip_forward";

fn return_path(iface: &str) -> PathBuf {
    Path::new("/proc/sys/net/ipv4/conf").join(iface).join("rp_filter")
}

impl Undo {
    fn file() -> PathBuf {
        crate::run_dir().join("undo.json")
    }

    pub fn load() -> Option<Self> {
        serde_json::from_str(&fs::read_to_string(Self::file()).ok()?).ok()
    }

    pub fn save(&self) {
        if let Ok(t) = serde_json::to_string(self) {
            let _ = favor_sys::private_file::write(&Self::file(), t.as_bytes());
        }
    }

    pub fn forget() {
        let _ = fs::remove_file(Self::file());
    }

    pub fn start_forwarding(&mut self) -> Result<(), String> {
        if fs::read_to_string(FORWARD).is_ok_and(|v| v.trim() == "0") {
            self.forward = true;
            self.save();
            fs::write(FORWARD, "1\n").map_err(|e| format!("ip_forward: {e}"))?;
        }
        Ok(())
    }

    /// Forwarding stays on for Android programs that started in the meantime.
    pub fn stop_forwarding(&mut self) {
        let android = fs::read_dir("/sys/class/net")
            .is_ok_and(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with(ANDROID)));
        if std::mem::take(&mut self.forward) && !android {
            let _ = fs::write(FORWARD, "0\n");
        }
        if let Some(i) = self.strict.take() {
            let _ = fs::write(return_path(&i), "1\n");
        }
    }

    /// Answers come back over the chosen uplink, though the computer itself goes another way.
    fn loosen(&mut self, uplink: &str) {
        let is_strict = |i: &str| fs::read_to_string(return_path(i)).is_ok_and(|v| v.trim() == "1");
        if self.strict.is_none() && (is_strict(uplink) || is_strict("all")) {
            if is_strict(uplink) {
                self.strict = Some(uplink.into());
                self.save();
            }
            let _ = fs::write(return_path(uplink), "2\n");
        }
    }
}

/// Sends guests over the chosen uplink and nowhere else; kept up to date while it comes and goes.
#[derive(Debug, Default)]
pub struct Way {
    set: Option<Vec<String>>,
}

impl Way {
    pub fn follow(&mut self, routes: &str, uplink: &str, undo: &mut Undo) -> Result<(), String> {
        if uplink.is_empty() {
            if self.set.is_some() {
                self.clear();
            }
            return Ok(());
        }
        let route = ways(routes).into_iter().find(|(d, _)| d == uplink).map(|(dev, via)| {
            let mut r = vec!["default".to_string()];
            r.extend(via.into_iter().flat_map(|v| ["via".to_string(), v]));
            r.extend(["dev".into(), dev]);
            r
        });
        // Without the uplink nobody goes anywhere: not past a VPN that fell.
        let route = route.unwrap_or_else(|| vec!["unreachable".into(), "default".into()]);
        if self.set.as_ref() == Some(&route) {
            return Ok(());
        }
        if self.set.is_none() {
            self.clear();
            run("ip", &["-4", "rule", "add", "priority", TABLE, "iif", IFACE, "lookup", TABLE])?;
        }
        undo.loosen(uplink);
        let _ = run("ip", &["-4", "route", "flush", "table", TABLE]);
        let mut args = vec!["-4", "route", "replace"];
        args.extend(route.iter().map(String::as_str));
        args.extend(["table", TABLE]);
        run("ip", &args)?;
        self.set = Some(route);
        Ok(())
    }

    pub fn clear(&mut self) {
        while run("ip", &["-4", "rule", "del", "priority", TABLE]).is_ok() {}
        let _ = run("ip", &["-4", "route", "flush", "table", TABLE]);
        self.set = None;
    }
}

/// Takes away the interface, the rules and the routes. What was never there is no error.
pub fn clean(way: &mut Way) {
    if Path::new("/sys/class/net").join(IFACE).exists() {
        let _ = run("iw", &["dev", IFACE, "del"]);
    }
    let _ = run("nft", &["delete", "table", "inet", "favor_hotspot"]);
    way.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTES: &str = "0.0.0.0/1 via 10.8.0.1 dev tun-dom \ndefault via 192.168.1.1 dev wlan0 proto dhcp src 192.168.1.109 metric 3003 \n10.8.0.0/24 dev tun-dom proto kernel scope link src 10.8.0.2 \n128.0.0.0/1 via 10.8.0.1 dev tun-dom \n192.168.1.0/24 dev wlan0 proto dhcp scope link src 192.168.1.109 metric 3003 \nlocal 10.8.0.2 dev tun-dom table local proto kernel scope host src 10.8.0.2 \n";

    fn up(id: &str, kind: UplinkKind) -> Uplink {
        Uplink { id: id.into(), kind, name: String::new(), up: true }
    }

    #[test]
    fn the_network_is_nobodys() {
        assert_eq!(free_subnet(ROUTES, &[]), Subnet([10, 42, 77]));
        assert_eq!(free_subnet("10.42.0.0/16 dev wlan0\n", &[]), Subnet([10, 43, 77]));
        assert_eq!(free_subnet("local 10.42.77.9 dev eth0 table local\n", &[]), Subnet([10, 43, 77]), "one address is enough");
        assert_eq!(free_subnet("default via 10.42.77.1 dev ppp0\n", &[]), Subnet([10, 43, 77]));
        // An office behind a VPN often takes all of 10.
        let office = "10.0.0.0/8 via 10.8.0.1 dev tun0\n192.168.60.0/24 dev eth0\n";
        assert_eq!(free_subnet(office, &[]), Subnet([192, 168, 61]));
        assert_eq!(free_subnet(office, &["192.168.0.0/16"]), Subnet([172, 20, 77]));
        let s = Subnet([10, 42, 77]);
        assert_eq!((s.own().to_string(), s.cidr()), ("10.42.77.1".into(), "10.42.77.0/24".into()));
        assert!(s.holds(s.host(9)) && !s.holds(Ipv4Addr::new(10, 42, 78, 9)));
    }

    #[test]
    fn the_way_out_is_the_one_of_the_computer() {
        assert_eq!(default_dev(ROUTES).as_deref(), Some("tun-dom"));
        assert_eq!(ways(ROUTES)[1], ("wlan0".into(), Some("192.168.1.1".into())));
        assert_eq!(default_dev("default dev wwan0 scope link metric 700\ndefault via 1.2.3.4 dev eth0 metric 100\n").as_deref(), Some("eth0"));
        assert_eq!(default_dev("10.42.77.0/24 dev hotspot0\n"), None);
    }

    #[test]
    fn wifi_is_needed_when_the_internet_comes_over_it() {
        let v = [up("tun-dom", UplinkKind::Vpn), up("wlan0", UplinkKind::Wifi), up("eth0", UplinkKind::Cable)];
        assert!(needs_wifi(ROUTES, &v, ""), "a VPN over Wi-Fi");
        assert!(needs_wifi(ROUTES, &v, "tun-dom"));
        assert!(needs_wifi(ROUTES, &v, "wlan0"));
        assert!(!needs_wifi(ROUTES, &v, "eth0"));
        let cable = format!("{ROUTES}default via 10.0.0.1 dev eth0 metric 100\n");
        assert!(!needs_wifi(&cable, &v, ""));
        assert!(!needs_wifi("", &v, ""));
    }

    #[test]
    fn guests_get_out_and_not_in() {
        let r = ruleset(Subnet([10, 42, 77]), Some("eth0"), false);
        assert!(r.starts_with("table inet favor_hotspot\ndelete table inet favor_hotspot\n"));
        assert!(r.contains("ip saddr 10.42.77.0/24 oifname != \"hotspot0\" masquerade"));
        assert!(r.contains("ip daddr 10.42.77.1 meta l4proto { tcp, udp } th dport 53 accept"));
        assert!(!r.contains("favor_fw") && !r.contains("flush ruleset"));
        let to_computer = r.split("chain to_computer").nth(1).unwrap().split("chain forward").next().unwrap();
        assert!(to_computer.trim_end().trim_end_matches('}').trim_end().ends_with("drop"), "{to_computer}");
        assert!(ruleset(Subnet([10, 42, 77]), Some("eth0"), true).contains("limit rate 10/second accept\n\t\taccept\n"));
    }

    #[test]
    fn guests_leave_over_one_connection_only() {
        let from_guests = |routes: &str, chosen: &str| {
            let r = ruleset(Subnet([10, 42, 77]), way_out(routes, chosen).as_deref(), false);
            r.split("chain from_guests {").nth(1).unwrap().split('}').next().unwrap().to_string()
        };
        let before_accept = |r: &str, rule: &str| {
            let at = r.find(rule).unwrap_or_else(|| panic!("no «{rule}» in {r}"));
            assert!(at < r.find("\t\taccept\n").unwrap(), "{r}");
        };
        // A VPN of the office for its own networks only, a bridge of containers, a second cable.
        let split = "default via 192.168.1.1 dev eth0 metric 100\ndefault via 192.168.5.1 dev eth1 metric 200\n10.0.0.0/8 dev tun-work\n172.17.0.0/16 dev docker0\n192.168.5.0/24 dev eth1\n";
        before_accept(&from_guests(split, ""), "\t\toifname != \"eth0\" drop\n");
        // The internet of the computer itself goes over a VPN.
        before_accept(&from_guests(ROUTES, ""), "\t\toifname != \"tun-dom\" drop\n");
        before_accept(&from_guests(split, "tun-dom"), "\t\toifname != \"tun-dom\" drop\n");
        // No way to the internet: not into the networks that are left either.
        before_accept(&from_guests("10.0.0.0/8 dev tun-work\n", ""), "\t\tdrop\n");
    }
}
