//! VPN connections: WireGuard (`ip` + `wg`), OpenVPN (`openvpn` daemon) and PPTP
//! (`pppd` + `pptp`, MPPE). Connections live in `<favor_root>/system/vpn/<id>.conf`
//! (`key = value`, secrets readable by root only); imported WireGuard/OpenVPN files are copied
//! next to them. All functions block (spawning `ip`, `wg`, `pppd`…): call them off the UI thread.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpnKind {
    WireGuard,
    OpenVpn,
    Pptp,
}

impl VpnKind {
    pub fn as_str(self) -> &'static str {
        match self {
            VpnKind::WireGuard => "wireguard",
            VpnKind::OpenVpn => "openvpn",
            VpnKind::Pptp => "pptp",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "wireguard" => Some(VpnKind::WireGuard),
            "openvpn" => Some(VpnKind::OpenVpn),
            "pptp" => Some(VpnKind::Pptp),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            VpnKind::WireGuard => "WireGuard",
            VpnKind::OpenVpn => "OpenVPN",
            VpnKind::Pptp => "PPTP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpnConnection {
    /// File stem, `[a-z0-9-]`.
    pub id: String,
    pub name: String,
    pub kind: VpnKind,
    /// PPTP server or OpenVPN `remote` (informational for imported files).
    pub server: String,
    pub username: String,
    pub password: String,
    /// PPTP: require 128-bit MPPE encryption.
    pub mppe: bool,
    /// Route all traffic through the VPN (PPTP; WireGuard/OpenVPN follow their config).
    pub default_route: bool,
    /// Imported config (`<id>.wg.conf`, `<id>.ovpn`) next to the connection file.
    pub config_file: Option<PathBuf>,
}

impl VpnConnection {
    pub fn new(kind: VpnKind, name: &str) -> Self {
        VpnConnection {
            id: String::new(),
            name: name.to_string(),
            kind,
            server: String::new(),
            username: String::new(),
            password: String::new(),
            mppe: true,
            default_route: true,
            config_file: None,
        }
    }

    pub fn serialize(&self) -> String {
        let mut s = format!(
            "# FavorOS VPN connection\nname = {}\nkind = {}\nserver = {}\nusername = {}\npassword = {}\nmppe = {}\ndefault_route = {}\n",
            self.name.replace('\n', " "),
            self.kind.as_str(),
            self.server.trim(),
            self.username.replace('\n', ""),
            self.password.replace('\n', ""),
            self.mppe,
            self.default_route
        );
        if let Some(f) = &self.config_file {
            s.push_str(&format!("config = {}\n", f.display()));
        }
        s
    }

    pub fn parse(id: &str, text: &str) -> Option<Self> {
        let mut c = VpnConnection::new(VpnKind::Pptp, id);
        c.id = id.to_string();
        let mut kind = None;
        for l in text.lines() {
            let l = l.trim();
            if l.starts_with('#') {
                continue;
            }
            let Some((k, v)) = l.split_once('=') else { continue };
            let v = v.trim().to_string();
            match k.trim() {
                "name" => c.name = v,
                "kind" => kind = VpnKind::parse(&v),
                "server" => c.server = v,
                "username" => c.username = v,
                "password" => c.password = v,
                "mppe" => c.mppe = v == "true",
                "default_route" => c.default_route = v == "true",
                "config" if !v.is_empty() => c.config_file = Some(PathBuf::from(v)),
                _ => {}
            }
        }
        c.kind = kind?;
        Some(c)
    }

    /// Network interface while connected.
    pub fn iface(&self) -> String {
        match self.kind {
            VpnKind::WireGuard => format!("wg-{}", short(&self.id)),
            VpnKind::OpenVpn => format!("tun-{}", short(&self.id)),
            VpnKind::Pptp => format!("ppp-{}", short(&self.id)),
        }
    }
}

/// Interface names are at most 15 bytes.
fn short(id: &str) -> String {
    id.chars().take(10).collect()
}

pub fn vpn_dir(favor_root: &Path) -> PathBuf {
    favor_root.join("system").join("vpn")
}

fn run_dir() -> PathBuf {
    PathBuf::from("/run/favor-vpn")
}

/// `id` from a display name: lowercase ASCII letters/digits, unique within `dir`.
pub fn make_id(dir: &Path, name: &str) -> String {
    let translit = |c: char| -> String {
        const RU: &[(char, &str)] = &[
            ('а', "a"), ('б', "b"), ('в', "v"), ('г', "g"), ('д', "d"), ('е', "e"), ('ё', "e"), ('ж', "zh"), ('з', "z"),
            ('и', "i"), ('й', "y"), ('к', "k"), ('л', "l"), ('м', "m"), ('н', "n"), ('о', "o"), ('п', "p"), ('р', "r"),
            ('с', "s"), ('т', "t"), ('у', "u"), ('ф', "f"), ('х', "h"), ('ц', "c"), ('ч', "ch"), ('ш', "sh"), ('щ', "sh"),
            ('ы', "y"), ('э', "e"), ('ю', "yu"), ('я', "ya"), ('і', "i"), ('ї', "i"), ('є', "e"), ('ґ', "g"),
        ];
        let l = c.to_lowercase().next().unwrap_or(c);
        if l.is_ascii_alphanumeric() {
            l.to_string()
        } else if let Some((_, t)) = RU.iter().find(|(r, _)| *r == l) {
            t.to_string()
        } else {
            "-".to_string()
        }
    };
    let mut base: String = name.chars().map(translit).collect();
    while base.contains("--") {
        base = base.replace("--", "-");
    }
    let base = base.trim_matches('-').chars().take(10).collect::<String>();
    let base = if base.is_empty() { "vpn".to_string() } else { base };
    let mut id = base.clone();
    let mut n = 2;
    while dir.join(format!("{id}.conf")).exists() {
        id = format!("{}{n}", base.chars().take(8).collect::<String>());
        n += 1;
    }
    id
}

pub fn list(favor_root: &Path) -> Vec<VpnConnection> {
    let mut v: Vec<VpnConnection> = fs::read_dir(vpn_dir(favor_root))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?.to_string();
            let id = name.strip_suffix(".conf")?;
            if id.contains('.') {
                return None; // imported «x.wg.conf» files
            }
            VpnConnection::parse(id, &fs::read_to_string(&p).ok()?)
        })
        .collect();
    v.sort_by_key(|c| c.name.to_lowercase());
    v
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode_600().open(&tmp)?;
        f.write_all(text.as_bytes())?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(tmp, path)
}

trait Mode600 {
    fn mode_600(&mut self) -> &mut Self;
}
impl Mode600 for fs::OpenOptions {
    fn mode_600(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.mode(0o600)
    }
}

/// Saves (creating `id` and copying an imported file when needed).
pub fn save(favor_root: &Path, mut c: VpnConnection, import: Option<&Path>) -> Result<VpnConnection, String> {
    let dir = vpn_dir(favor_root);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if c.id.is_empty() {
        c.id = make_id(&dir, &c.name);
    }
    if let Some(src) = import {
        let text = fs::read_to_string(src).map_err(|e| format!("{}: {e}", src.display()))?;
        let ext = if c.kind == VpnKind::WireGuard { "wg.conf" } else { "ovpn" };
        let dst = dir.join(format!("{}.{ext}", c.id));
        write_private(&dst, &text).map_err(|e| e.to_string())?;
        if c.kind == VpnKind::OpenVpn && c.server.is_empty() {
            c.server = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("remote ").map(|r| r.split_whitespace().next().unwrap_or("").to_string()))
                .unwrap_or_default();
        }
        if c.kind == VpnKind::WireGuard && c.server.is_empty() {
            c.server = parse_wg(&text).endpoint.unwrap_or_default();
        }
        c.config_file = Some(dst);
    }
    write_private(&dir.join(format!("{}.conf", c.id)), &c.serialize()).map_err(|e| e.to_string())?;
    Ok(c)
}

pub fn remove(favor_root: &Path, c: &VpnConnection) {
    let _ = disconnect(c);
    let dir = vpn_dir(favor_root);
    let _ = fs::remove_file(dir.join(format!("{}.conf", c.id)));
    if let Some(f) = &c.config_file {
        let _ = fs::remove_file(f);
    }
}

// ───────────────────────────── State ─────────────────────────────

pub fn is_connected(c: &VpnConnection) -> bool {
    let up = Path::new("/sys/class/net").join(c.iface());
    up.exists() && fs::read_to_string(up.join("operstate")).map(|s| s.trim() != "down").unwrap_or(true)
}

/// Status line: connecting / connected / last error.
pub fn last_error(c: &VpnConnection) -> Option<String> {
    let t = fs::read_to_string(run_dir().join(format!("{}.error", c.id))).ok()?;
    let t = t.trim().to_string();
    (!t.is_empty()).then_some(t)
}

fn set_error(c: &VpnConnection, msg: &str) {
    let _ = fs::create_dir_all(run_dir());
    let _ = fs::write(run_dir().join(format!("{}.error", c.id)), msg);
}

fn clear_error(c: &VpnConnection) {
    let _ = fs::remove_file(run_dir().join(format!("{}.error", c.id)));
}

fn run(cmd: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(cmd).args(args).stdin(Stdio::null()).output().map_err(|e| format!("{cmd}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Current default gateway and its device (`ip route show default`).
pub fn default_gateway() -> Option<(String, String)> {
    let out = run("ip", &["-4", "route", "show", "default"]).ok()?;
    parse_default_route(&out)
}

pub fn parse_default_route(out: &str) -> Option<(String, String)> {
    let l = out.lines().find(|l| l.starts_with("default"))?;
    let f: Vec<&str> = l.split_whitespace().collect();
    let gw = f.iter().position(|w| *w == "via").and_then(|i| f.get(i + 1))?;
    let dev = f.iter().position(|w| *w == "dev").and_then(|i| f.get(i + 1))?;
    Some((gw.to_string(), dev.to_string()))
}

/// Resolves a host name to IPv4 (literal IPs pass through).
fn resolve4(host: &str) -> Option<String> {
    use std::net::ToSocketAddrs;
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return Some(host.to_string());
    }
    (host, 0).to_socket_addrs().ok()?.find(|a| a.is_ipv4()).map(|a| a.ip().to_string())
}

// DNS: the VPN's servers replace /etc/resolv.conf while connected; the original comes back on
// disconnect.
fn push_dns(c: &VpnConnection, servers: &[String]) {
    if servers.is_empty() {
        return;
    }
    let _ = fs::create_dir_all(run_dir());
    let backup = run_dir().join("resolv.conf.orig");
    if !backup.exists() {
        let _ = fs::copy("/etc/resolv.conf", &backup);
    }
    let body: String = servers.iter().map(|s| format!("nameserver {s}\n")).collect();
    let _ = fs::write("/etc/resolv.conf", format!("# FavorOS VPN {}\n{body}", c.name));
    let _ = fs::write(run_dir().join(format!("{}.dns", c.id)), body);
}

fn pop_dns(c: &VpnConnection) {
    let mark = run_dir().join(format!("{}.dns", c.id));
    if mark.exists() {
        let _ = fs::remove_file(&mark);
        let backup = run_dir().join("resolv.conf.orig");
        if let Ok(t) = fs::read_to_string(&backup) {
            let _ = fs::write("/etc/resolv.conf", t);
            let _ = fs::remove_file(&backup);
        }
    }
}

fn wait_iface(iface: &str, timeout: Duration) -> bool {
    let t = Instant::now();
    while t.elapsed() < timeout {
        if Path::new("/sys/class/net").join(iface).exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

// ───────────────────────────── WireGuard ─────────────────────────────

#[derive(Debug, Default, PartialEq)]
pub struct WgConfig {
    pub addresses: Vec<String>,
    pub dns: Vec<String>,
    pub mtu: Option<u32>,
    pub allowed_ips: Vec<String>,
    pub endpoint: Option<String>,
    /// Config for `wg setconf` (wg-quick-only keys removed).
    pub wg_conf: String,
}

/// Splits a wg-quick file into interface settings and the `wg setconf` part.
pub fn parse_wg(text: &str) -> WgConfig {
    let mut c = WgConfig::default();
    let mut out = Vec::new();
    for raw in text.lines() {
        let l = raw.trim();
        let Some((k, v)) = l.split_once('=') else {
            out.push(raw.to_string());
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        let list = || v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>();
        match k.to_ascii_lowercase().as_str() {
            "address" => c.addresses.extend(list()),
            "dns" => c.dns.extend(list().into_iter().filter(|d| d.parse::<std::net::IpAddr>().is_ok())),
            "mtu" => c.mtu = v.parse().ok(),
            "table" | "preup" | "postup" | "predown" | "postdown" | "saveconfig" => {}
            "allowedips" => {
                c.allowed_ips.extend(list());
                out.push(raw.to_string());
            }
            "endpoint" => {
                c.endpoint = Some(v.rsplit_once(':').map(|(h, _)| h.trim_matches(['[', ']']).to_string()).unwrap_or(v.to_string()));
                out.push(raw.to_string());
            }
            _ => out.push(raw.to_string()),
        }
    }
    c.wg_conf = out.join("\n") + "\n";
    c
}

fn connect_wireguard(c: &VpnConnection) -> Result<(), String> {
    let file = c.config_file.as_ref().ok_or("no WireGuard config")?;
    let cfg = parse_wg(&fs::read_to_string(file).map_err(|e| e.to_string())?);
    let dev = c.iface();
    let gw = default_gateway();
    run("ip", &["link", "add", "dev", &dev, "type", "wireguard"])?;
    let tmp = run_dir().join(format!("{}.wg", c.id));
    write_private(&tmp, &cfg.wg_conf).map_err(|e| e.to_string())?;
    let res = run("wg", &["setconf", &dev, &tmp.to_string_lossy()]);
    let _ = fs::remove_file(&tmp);
    res?;
    for a in &cfg.addresses {
        let fam = if a.contains(':') { "-6" } else { "-4" };
        run("ip", &[fam, "address", "add", a, "dev", &dev])?;
    }
    if let Some(m) = cfg.mtu {
        run("ip", &["link", "set", "mtu", &m.to_string(), "dev", &dev])?;
    }
    run("ip", &["link", "set", "up", "dev", &dev])?;
    // Full tunnel: keep the server reachable through the old gateway, then cover the whole
    // address space with two /1 routes (more specific than the default route).
    let full = cfg.allowed_ips.iter().any(|a| a == "0.0.0.0/0");
    if full {
        if let (Some((gw, gdev)), Some(ep)) = (gw, cfg.endpoint.as_deref().and_then(resolve4)) {
            let _ = run("ip", &["route", "replace", &format!("{ep}/32"), "via", &gw, "dev", &gdev]);
        }
        run("ip", &["-4", "route", "replace", "0.0.0.0/1", "dev", &dev])?;
        run("ip", &["-4", "route", "replace", "128.0.0.0/1", "dev", &dev])?;
    }
    for a in cfg.allowed_ips.iter().filter(|a| *a != "0.0.0.0/0" && *a != "::/0") {
        let fam = if a.contains(':') { "-6" } else { "-4" };
        let _ = run("ip", &[fam, "route", "replace", a, "dev", &dev]);
    }
    push_dns(c, &cfg.dns);
    Ok(())
}

// ───────────────────────────── OpenVPN ─────────────────────────────

/// `--up`/`--down` helper: OpenVPN passes pushed DNS as `foreign_option_N=dhcp-option DNS x`.
const OVPN_DNS_SCRIPT: &str = r#"#!/bin/sh
# FavorOS: apply DNS pushed by an OpenVPN server (and restore it on disconnect).
RUN=/run/favor-vpn
case "$script_type" in
  up)
    [ -f "$RUN/resolv.conf.orig" ] || cp /etc/resolv.conf "$RUN/resolv.conf.orig"
    NS=""
    for v in $(env | sed -n 's/^foreign_option_[0-9]*=dhcp-option DNS //p'); do NS="${NS}nameserver $v
"; done
    if [ -n "$NS" ]; then printf '# FavorOS VPN\n%s' "$NS" > /etc/resolv.conf; fi ;;
  down)
    [ -f "$RUN/resolv.conf.orig" ] && cp "$RUN/resolv.conf.orig" /etc/resolv.conf && rm -f "$RUN/resolv.conf.orig" ;;
esac
exit 0
"#;

fn connect_openvpn(c: &VpnConnection) -> Result<(), String> {
    let file = c.config_file.as_ref().ok_or("no OpenVPN config")?;
    let rd = run_dir();
    fs::create_dir_all(&rd).map_err(|e| e.to_string())?;
    let script = rd.join("ovpn-dns.sh");
    fs::write(&script, OVPN_DNS_SCRIPT).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&script, fs::Permissions::from_mode(0o755));
    let pid = rd.join(format!("{}.pid", c.id));
    let log = rd.join(format!("{}.log", c.id));
    let _ = fs::remove_file(&log);
    let mut args: Vec<String> = vec![
        "--config".into(),
        file.to_string_lossy().into_owned(),
        "--dev".into(),
        c.iface(),
        "--dev-type".into(),
        "tun".into(),
        "--daemon".into(),
        format!("favor-vpn-{}", c.id),
        "--writepid".into(),
        pid.to_string_lossy().into_owned(),
        "--log".into(),
        log.to_string_lossy().into_owned(),
        "--script-security".into(),
        "2".into(),
        "--up".into(),
        script.to_string_lossy().into_owned(),
        "--down".into(),
        script.to_string_lossy().into_owned(),
        "--auth-nocache".into(),
    ];
    if !c.username.is_empty() {
        let auth = rd.join(format!("{}.auth", c.id));
        write_private(&auth, &format!("{}\n{}\n", c.username, c.password)).map_err(|e| e.to_string())?;
        args.push("--auth-user-pass".into());
        args.push(auth.to_string_lossy().into_owned());
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run("openvpn", &refs)?;
    if !wait_iface(&c.iface(), Duration::from_secs(25)) {
        let tail = fs::read_to_string(&log).unwrap_or_default();
        let last = tail.lines().rev().find(|l| l.contains("AUTH_FAILED") || l.contains("ERROR") || l.contains("error")).unwrap_or("timeout");
        let _ = disconnect(c);
        return Err(last.to_string());
    }
    Ok(())
}

// ───────────────────────────── PPTP ─────────────────────────────

/// A host name or address with nothing a shell would read: pppd runs the `pty` line through
/// `sh -c`.
pub fn valid_server(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.len() <= 253 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

/// One config line's worth of text: no line breaks or other control characters (a line break
/// in a name would start a pppd option or a chap-secrets entry of its own).
fn one_line(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// `/etc/ppp/peers/favor-<id>` for pppd + pptp.
pub fn pptp_peer(c: &VpnConnection) -> String {
    let server = if valid_server(&c.server) { c.server.trim() } else { "invalid" };
    let mut s = format!(
        "# FavorOS PPTP «{}»\npty \"pptp {} --nolaunchpppd\"\nname \"{}\"\nremotename favor-{}\nipparam favor-{}\nlinkname favor-{}\nifname {}\n",
        one_line(&c.name),
        server,
        one_line(&c.username).replace('"', ""),
        c.id,
        c.id,
        c.id,
        c.iface()
    );
    s.push_str("noauth\nnobsdcomp\nnodeflate\nrefuse-eap\nrefuse-pap\nrefuse-chap\nusepeerdns\nmaxfail 2\nlcp-echo-interval 15\nlcp-echo-failure 4\n");
    if c.mppe {
        s.push_str("require-mppe-128\n");
    } else {
        s.push_str("nomppe\n");
    }
    if c.default_route {
        s.push_str("defaultroute\nreplacedefaultroute\n");
    }
    s
}

/// chap-secrets line set for one connection (`client server secret ip`).
pub fn chap_secrets_with(existing: &str, c: &VpnConnection) -> String {
    let tag = format!("favor-{}", c.id);
    let mut lines: Vec<String> = existing.lines().filter(|l| !l.contains(&format!(" {tag} "))).map(String::from).collect();
    let q = |s: &str| format!("\"{}\"", one_line(s).replace('"', ""));
    lines.push(format!("{} {tag} {} *", q(&c.username), q(&c.password)));
    lines.join("\n") + "\n"
}

fn connect_pptp(c: &VpnConnection) -> Result<(), String> {
    if !c.server.trim().is_empty() && !valid_server(&c.server) {
        return Err(favor_config::i18n::pick(
            "Адрес сервера: только буквы, цифры, точки, дефисы и двоеточия",
            "Server address: letters, digits, dots, hyphens and colons only",
            "Адреса сервера: лише літери, цифри, крапки, дефіси й двокрапки",
        )
        .to_string());
    }
    if c.server.trim().is_empty() {
        return Err("no server".into());
    }
    fs::create_dir_all("/etc/ppp/peers").map_err(|e| e.to_string())?;
    fs::write(format!("/etc/ppp/peers/favor-{}", c.id), pptp_peer(c)).map_err(|e| e.to_string())?;
    let secrets = fs::read_to_string("/etc/ppp/chap-secrets").unwrap_or_default();
    write_private(Path::new("/etc/ppp/chap-secrets"), &chap_secrets_with(&secrets, c)).map_err(|e| e.to_string())?;
    // Keep the server reachable through the current gateway once the default route moves.
    if let (Some((gw, gdev)), Some(ip)) = (default_gateway(), resolve4(c.server.trim())) {
        let _ = fs::create_dir_all(run_dir());
        let _ = fs::write(run_dir().join(format!("{}.host", c.id)), &ip);
        let _ = run("ip", &["route", "replace", &format!("{ip}/32"), "via", &gw, "dev", &gdev]);
    }
    let _ = fs::remove_file("/etc/ppp/resolv.conf");
    run("pppd", &["call", &format!("favor-{}", c.id)]).map_err(|e| {
        let detail = e.rsplit(": ").next().unwrap_or("").trim().to_string();
        if detail.is_empty() { "PPTP: pppd could not start".to_string() } else { format!("PPTP: {detail}") }
    })?;
    if !wait_iface(&c.iface(), Duration::from_secs(30)) {
        let _ = disconnect(c);
        return Err("PPTP: no answer from the server or wrong login".into());
    }
    // `usepeerdns` leaves the server's DNS here.
    for _ in 0..20 {
        if let Ok(t) = fs::read_to_string("/etc/ppp/resolv.conf") {
            let servers: Vec<String> =
                t.lines().filter_map(|l| l.strip_prefix("nameserver ").map(|s| s.trim().to_string())).collect();
            push_dns(c, &servers);
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

// ───────────────────────────── Connect / disconnect ─────────────────────────────

pub fn connect(c: &VpnConnection) -> Result<(), String> {
    clear_error(c);
    let _ = fs::create_dir_all(run_dir());
    if is_connected(c) {
        return Ok(());
    }
    let r = match c.kind {
        VpnKind::WireGuard => connect_wireguard(c),
        VpnKind::OpenVpn => connect_openvpn(c),
        VpnKind::Pptp => connect_pptp(c),
    };
    if let Err(e) = &r {
        // Undo whatever got half set up (link, host route, DNS, daemons).
        let _ = disconnect(c);
        set_error(c, e);
    }
    r
}

fn kill_pidfile(p: &Path) {
    if let Some(pid) = fs::read_to_string(p).ok().and_then(|s| s.lines().next()?.trim().parse::<i32>().ok()) {
        // SAFETY: plain kill(2) on a pid read from our own pid file.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let _ = fs::remove_file(p);
}

pub fn disconnect(c: &VpnConnection) -> Result<(), String> {
    match c.kind {
        VpnKind::WireGuard => {
            let _ = run("ip", &["link", "del", "dev", &c.iface()]);
        }
        VpnKind::OpenVpn => {
            kill_pidfile(&run_dir().join(format!("{}.pid", c.id)));
            let _ = fs::remove_file(run_dir().join(format!("{}.auth", c.id)));
        }
        VpnKind::Pptp => {
            kill_pidfile(Path::new(&format!("/run/ppp-favor-{}.pid", c.id)));
            kill_pidfile(Path::new(&format!("/var/run/ppp-favor-{}.pid", c.id)));
        }
    }
    if let Ok(ip) = fs::read_to_string(run_dir().join(format!("{}.host", c.id))) {
        let _ = run("ip", &["route", "del", &format!("{}/32", ip.trim())]);
        let _ = fs::remove_file(run_dir().join(format!("{}.host", c.id)));
    }
    let t = Instant::now();
    while is_connected(c) && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(150));
    }
    pop_dns(c);
    Ok(())
}

/// Tools the kinds need (shown in Settings when something is missing).
pub fn kind_available(kind: VpnKind) -> bool {
    let has = |b: &str| ["/usr/bin", "/usr/sbin", "/bin", "/sbin"].iter().any(|d| Path::new(d).join(b).exists());
    match kind {
        VpnKind::WireGuard => has("wg") && has("ip"),
        VpnKind::OpenVpn => has("openvpn"),
        VpnKind::Pptp => has("pppd") && has("pptp"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_roundtrip_and_ids() {
        let d = tempfile::tempdir().unwrap();
        let mut c = VpnConnection::new(VpnKind::Pptp, "Офис Киев");
        c.server = "vpn.example.com".into();
        c.username = "user".into();
        c.password = "p=ss \"x\"".into();
        let saved = save(d.path(), c.clone(), None).unwrap();
        assert_eq!(saved.id, "ofis-kiev");
        let list = list(d.path());
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].password, "p=ss \"x\"");
        let mode = fs::metadata(vpn_dir(d.path()).join("ofis-kiev.conf")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(make_id(&vpn_dir(d.path()), "Офис Киев"), "ofis-kie2");
        assert_eq!(saved.iface(), "ppp-ofis-kiev");
    }

    #[test]
    fn wireguard_split_and_import() {
        let t = "[Interface]\nPrivateKey = abc\nAddress = 10.0.0.2/32, fd00::2/128\nDNS = 1.1.1.1, example.lan\nMTU = 1380\nPostUp = iptables -A x\n\n[Peer]\nPublicKey = def\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = vpn.example.com:51820\n";
        let w = parse_wg(t);
        assert_eq!(w.addresses, vec!["10.0.0.2/32", "fd00::2/128"]);
        assert_eq!(w.dns, vec!["1.1.1.1"]);
        assert_eq!(w.mtu, Some(1380));
        assert_eq!(w.endpoint.as_deref(), Some("vpn.example.com"));
        assert!(!w.wg_conf.contains("Address") && !w.wg_conf.contains("PostUp") && w.wg_conf.contains("PrivateKey = abc"));
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("home.conf");
        fs::write(&src, t).unwrap();
        let c = save(d.path(), VpnConnection::new(VpnKind::WireGuard, "Home"), Some(&src)).unwrap();
        assert_eq!(c.server, "vpn.example.com");
        assert!(c.config_file.as_ref().unwrap().ends_with("home.wg.conf"));
        assert_eq!(list(d.path()).len(), 1, "imported file is not a connection");
    }

    #[test]
    fn pptp_peer_and_secrets() {
        let mut c = VpnConnection::new(VpnKind::Pptp, "Work");
        c.id = "work".into();
        c.server = "1.2.3.4".into();
        c.username = "ivan".into();
        c.password = "secret".into();
        let p = pptp_peer(&c);
        assert!(valid_server("vpn.example.com") && valid_server("1.2.3.4") && valid_server("[::1]"));
        assert!(!valid_server("x; reboot") && !valid_server("a b") && !valid_server("$(id)"));
        let mut bad = c.clone();
        bad.server = "x; reboot".into();
        bad.name = "a\nplugin /tmp/x.so".into();
        bad.username = "u\nnoauth".into();
        let bp = pptp_peer(&bad);
        assert!(!bp.contains("reboot") && !bp.contains("\nplugin") && !bp.contains("\nnoauth\"\n"), "{bp}");
        assert!(p.contains("pty \"pptp 1.2.3.4 --nolaunchpppd\""));
        assert!(p.contains("require-mppe-128") && p.contains("replacedefaultroute") && p.contains("ifname ppp-work"));
        let s = chap_secrets_with("\"other\" favor-x \"y\" *\n\"ivan\" favor-work \"old\" *\n", &c);
        assert!(s.contains("\"ivan\" favor-work \"secret\" *") && !s.contains("old") && s.contains("favor-x"));
        c.mppe = false;
        assert!(pptp_peer(&c).contains("nomppe"));
        assert_eq!(parse_default_route("default via 192.168.1.1 dev wlan0 proto dhcp metric 600\n"), Some(("192.168.1.1".into(), "wlan0".into())));
    }
}
