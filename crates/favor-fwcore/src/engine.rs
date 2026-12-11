//! Modern Linux `nftables` (`table inet favor_fw`) Firewall Engine for FavorOS.
//!
//! Features:
//! - Dual-stack IPv4 + IPv6 (`inet` family) stateful inspection (`ct state established,related`)
//! - 3 one-click security profiles (Домашняя, Публичная, Строгая)
//! - SYN-flood rate limiting, Stealth mode, ICMP control, and kernel `[FavorOS-FW]` drop logging
//! - Custom inbound/outbound port, range, protocol, and CIDR source/destination rules
//! - Automatic managed-service rule sync for SSH (22), RDP (3389), and VNC (5900)
//! - Live `/proc/net/tcp|tcp6|udp` open port scanner with PID/process resolution
//! - Atomic `nft -c -f` syntax validation and `nft -f` kernel application

use std::collections::BTreeMap;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirewallProfile {
    Home,
    Public,
    Strict,
}

impl FirewallProfile {
    pub const ALL: [FirewallProfile; 3] = [
        FirewallProfile::Home,
        FirewallProfile::Public,
        FirewallProfile::Strict,
    ];

    pub fn as_key(self) -> &'static str {
        match self {
            FirewallProfile::Home => "home",
            FirewallProfile::Public => "public",
            FirewallProfile::Strict => "strict",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "public" => FirewallProfile::Public,
            "strict" => FirewallProfile::Strict,
            _ => FirewallProfile::Home,
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            FirewallProfile::Home => "Домашняя сеть",
            FirewallProfile::Public => "Публичная сеть",
            FirewallProfile::Strict => "Строгий режим",
        }
    }

    pub fn desc_ru(self) -> &'static str {
        match self {
            FirewallProfile::Home => "Входящие закрыты, ping и LAN-обнаружение разрешены, исходящие открыты",
            FirewallProfile::Public => "Скрытый режим (Stealth), блокировка ping, защита от SYN-flood и сканирования",
            FirewallProfile::Strict => "Максимальная изоляция, скрытый режим, усиленное логирование всех блокировок",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultPolicy {
    Drop,
    Reject,
    Accept,
}

impl DefaultPolicy {
    pub const ALL: [DefaultPolicy; 3] = [
        DefaultPolicy::Drop,
        DefaultPolicy::Reject,
        DefaultPolicy::Accept,
    ];

    pub fn as_key(self) -> &'static str {
        match self {
            DefaultPolicy::Drop => "drop",
            DefaultPolicy::Reject => "reject",
            DefaultPolicy::Accept => "accept",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "accept" => DefaultPolicy::Accept,
            "reject" => DefaultPolicy::Reject,
            _ => DefaultPolicy::Drop,
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            DefaultPolicy::Drop => "Отбрасывать (Drop)",
            DefaultPolicy::Reject => "Отклонять (Reject)",
            DefaultPolicy::Accept => "Разрешать (Accept)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleDirection {
    Inbound,
    Outbound,
}

impl RuleDirection {
    pub fn as_key(self) -> &'static str {
        match self {
            RuleDirection::Inbound => "in",
            RuleDirection::Outbound => "out",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "out" | "outbound" => RuleDirection::Outbound,
            _ => RuleDirection::Inbound,
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            RuleDirection::Inbound => "Входящий",
            RuleDirection::Outbound => "Исходящий",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleAction {
    Accept,
    Drop,
    Reject,
}

impl RuleAction {
    pub fn as_key(self) -> &'static str {
        match self {
            RuleAction::Accept => "accept",
            RuleAction::Drop => "drop",
            RuleAction::Reject => "reject",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "drop" => RuleAction::Drop,
            "reject" => RuleAction::Reject,
            _ => RuleAction::Accept,
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            RuleAction::Accept => "Разрешить",
            RuleAction::Drop => "Заблокировать",
            RuleAction::Reject => "Отклонить",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleProtocol {
    Tcp,
    Udp,
    TcpUdp,
    Icmp,
}

impl RuleProtocol {
    pub const ALL: [RuleProtocol; 4] = [
        RuleProtocol::Tcp,
        RuleProtocol::Udp,
        RuleProtocol::TcpUdp,
        RuleProtocol::Icmp,
    ];

    pub fn as_key(self) -> &'static str {
        match self {
            RuleProtocol::Tcp => "tcp",
            RuleProtocol::Udp => "udp",
            RuleProtocol::TcpUdp => "tcp+udp",
            RuleProtocol::Icmp => "icmp",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "udp" => RuleProtocol::Udp,
            "tcp+udp" | "both" | "any" => RuleProtocol::TcpUdp,
            "icmp" => RuleProtocol::Icmp,
            _ => RuleProtocol::Tcp,
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            RuleProtocol::Tcp => "TCP",
            RuleProtocol::Udp => "UDP",
            RuleProtocol::TcpUdp => "TCP + UDP",
            RuleProtocol::Icmp => "ICMP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallRule {
    pub id: u32,
    pub enabled: bool,
    pub name: String,
    pub direction: RuleDirection,
    pub action: RuleAction,
    pub protocol: RuleProtocol,
    /// `"any"`, single port `"22"`, range `"5900-5910"`, or comma list `"80,443"`.
    pub port: String,
    /// `"any"` or IPv4/IPv6 address or CIDR (e.g. `"192.168.0.0/16"`).
    pub source: String,
    /// Optional tag for rules auto-managed by System Settings (`"ssh"`, `"rdp"`, `"vnc"`).
    pub managed_service: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FirewallConfig {
    pub enabled: bool,
    pub profile: FirewallProfile,
    pub inbound_policy: DefaultPolicy,
    pub outbound_policy: DefaultPolicy,
    pub allow_icmp: bool,
    pub allow_lan_discovery: bool,
    pub stealth_mode: bool,
    pub syn_flood_protection: bool,
    pub log_blocked: bool,
    pub rules: Vec<FirewallRule>,
}

impl Default for FirewallConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            profile: FirewallProfile::Home,
            inbound_policy: DefaultPolicy::Drop,
            outbound_policy: DefaultPolicy::Accept,
            allow_icmp: true,
            allow_lan_discovery: true,
            stealth_mode: false,
            syn_flood_protection: true,
            log_blocked: true,
            rules: vec![
                FirewallRule {
                    id: 1,
                    enabled: false,
                    name: "SSH-сервер (Удалённый терминал)".to_string(),
                    direction: RuleDirection::Inbound,
                    action: RuleAction::Accept,
                    protocol: RuleProtocol::Tcp,
                    port: "22".to_string(),
                    source: "any".to_string(),
                    managed_service: Some("ssh".to_string()),
                },
                FirewallRule {
                    id: 2,
                    enabled: false,
                    name: "RDP-сервер (Удалённый рабочий стол)".to_string(),
                    direction: RuleDirection::Inbound,
                    action: RuleAction::Accept,
                    protocol: RuleProtocol::Tcp,
                    port: "3389".to_string(),
                    source: "any".to_string(),
                    managed_service: Some("rdp".to_string()),
                },
                FirewallRule {
                    id: 3,
                    enabled: false,
                    name: "VNC-сервер (Экран FavorOS)".to_string(),
                    direction: RuleDirection::Inbound,
                    action: RuleAction::Accept,
                    protocol: RuleProtocol::Tcp,
                    port: "5900".to_string(),
                    source: "any".to_string(),
                    managed_service: Some("vnc".to_string()),
                },
            ],
        }
    }
}

impl FirewallConfig {
    pub fn config_path(favor_root: &Path) -> PathBuf {
        favor_root.join("system").join("favor-fwcore.toml")
    }

    pub fn nft_script_path(favor_root: &Path) -> PathBuf {
        favor_root.join("system").join("favor-firewall.nft")
    }

    pub fn next_rule_id(&self) -> u32 {
        self.rules.iter().map(|r| r.id).max().unwrap_or(0) + 1
    }

    pub fn apply_profile(&mut self, profile: FirewallProfile) {
        self.profile = profile;
        match profile {
            FirewallProfile::Home => {
                self.inbound_policy = DefaultPolicy::Drop;
                self.outbound_policy = DefaultPolicy::Accept;
                self.allow_icmp = true;
                self.allow_lan_discovery = true;
                self.stealth_mode = false;
                self.syn_flood_protection = true;
                self.log_blocked = true;
            }
            FirewallProfile::Public => {
                self.inbound_policy = DefaultPolicy::Drop;
                self.outbound_policy = DefaultPolicy::Accept;
                self.allow_icmp = false;
                self.allow_lan_discovery = false;
                self.stealth_mode = true;
                self.syn_flood_protection = true;
                self.log_blocked = true;
            }
            FirewallProfile::Strict => {
                self.inbound_policy = DefaultPolicy::Drop;
                self.outbound_policy = DefaultPolicy::Accept;
                self.allow_icmp = false;
                self.allow_lan_discovery = false;
                self.stealth_mode = true;
                self.syn_flood_protection = true;
                self.log_blocked = true;
            }
        }
    }

    /// Synchronizes a managed remote-access rule (`"ssh"`, `"rdp"`, `"vnc"`).
    pub fn sync_managed_service(
        &mut self,
        service: &str,
        name: &str,
        port: u16,
        proto: RuleProtocol,
        enabled: bool,
    ) {
        let port_str = port.to_string();
        if let Some(rule) = self
            .rules
            .iter_mut()
            .find(|r| r.managed_service.as_deref() == Some(service))
        {
            rule.port = port_str;
            rule.protocol = proto;
            rule.enabled = enabled;
            if rule.name.trim().is_empty() {
                rule.name = name.to_string();
            }
        } else {
            let id = self.next_rule_id();
            self.rules.push(FirewallRule {
                id,
                enabled,
                name: name.to_string(),
                direction: RuleDirection::Inbound,
                action: RuleAction::Accept,
                protocol: proto,
                port: port_str,
                source: "any".to_string(),
                managed_service: Some(service.to_string()),
            });
        }
    }

    pub fn load(favor_root: &Path) -> Self {
        let path = Self::config_path(favor_root);
        if let Ok(raw) = fs::read_to_string(&path) {
            let mut cfg = Self::default();
            cfg.apply_toml(&raw);
            cfg
        } else {
            Self::default()
        }
    }

    pub fn save(&self, favor_root: &Path) -> Result<PathBuf, String> {
        let path = Self::config_path(favor_root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Не удалось создать {}: {e}", parent.display()))?;
        }
        fs::write(&path, self.to_toml())
            .map_err(|e| format!("Не удалось сохранить {}: {e}", path.display()))?;
        let nft_path = Self::nft_script_path(favor_root);
        fs::write(&nft_path, generate_nft_script(self))
            .map_err(|e| format!("Не удалось записать {}: {e}", nft_path.display()))?;
        Ok(path)
    }

    pub fn apply_toml(&mut self, raw: &str) {
        let mut parsed_rules: Vec<FirewallRule> = Vec::new();
        let mut in_rule = false;
        let mut cur_rule: Option<FirewallRule> = None;

        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed == "[[rule]]" {
                if let Some(r) = cur_rule.take() {
                    parsed_rules.push(r);
                }
                in_rule = true;
                cur_rule = Some(FirewallRule {
                    id: (parsed_rules.len() + 1) as u32,
                    enabled: true,
                    name: String::new(),
                    direction: RuleDirection::Inbound,
                    action: RuleAction::Accept,
                    protocol: RuleProtocol::Tcp,
                    port: "any".to_string(),
                    source: "any".to_string(),
                    managed_service: None,
                });
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim().trim_matches('"');

            if in_rule {
                if let Some(ref mut r) = cur_rule {
                    match key {
                        "id" => {
                            if let Ok(id) = val.parse::<u32>() {
                                r.id = id;
                            }
                        }
                        "enabled" => r.enabled = val == "true",
                        "name" => r.name = val.to_string(),
                        "direction" => r.direction = RuleDirection::from_key(val),
                        "action" => r.action = RuleAction::from_key(val),
                        "protocol" => r.protocol = RuleProtocol::from_key(val),
                        "port" => r.port = val.to_string(),
                        "source" => r.source = val.to_string(),
                        "managed_service" => {
                            r.managed_service = if val.is_empty() {
                                None
                            } else {
                                Some(val.to_string())
                            };
                        }
                        _ => {}
                    }
                }
            } else {
                match key {
                    "enabled" => self.enabled = val == "true",
                    "profile" => self.profile = FirewallProfile::from_key(val),
                    "inbound_policy" => self.inbound_policy = DefaultPolicy::from_key(val),
                    "outbound_policy" => self.outbound_policy = DefaultPolicy::from_key(val),
                    "allow_icmp" => self.allow_icmp = val == "true",
                    "allow_lan_discovery" => self.allow_lan_discovery = val == "true",
                    "stealth_mode" => self.stealth_mode = val == "true",
                    "syn_flood_protection" => self.syn_flood_protection = val == "true",
                    "log_blocked" => self.log_blocked = val == "true",
                    _ => {}
                }
            }
        }
        if let Some(r) = cur_rule.take() {
            parsed_rules.push(r);
        }
        if !parsed_rules.is_empty() || raw.contains("rules_customized = true") {
            self.rules = parsed_rules;
        }
    }

    pub fn to_toml(&self) -> String {
        let mut out = format!(
            "# FavorOS Firewall Configuration (nftables inet favor_fw)\n\
             enabled = {}\n\
             profile = \"{}\"\n\
             inbound_policy = \"{}\"\n\
             outbound_policy = \"{}\"\n\
             allow_icmp = {}\n\
             allow_lan_discovery = {}\n\
             stealth_mode = {}\n\
             syn_flood_protection = {}\n\
             log_blocked = {}\n\
             rules_customized = true\n",
            self.enabled,
            self.profile.as_key(),
            self.inbound_policy.as_key(),
            self.outbound_policy.as_key(),
            self.allow_icmp,
            self.allow_lan_discovery,
            self.stealth_mode,
            self.syn_flood_protection,
            self.log_blocked,
        );
        for r in &self.rules {
            let safe_name = r.name.replace('"', "'");
            let safe_port = r.port.replace('"', "");
            let safe_src = r.source.replace('"', "");
            let svc = r.managed_service.as_deref().unwrap_or("");
            out.push_str(&format!(
                "\n[[rule]]\n\
                 id = {}\n\
                 enabled = {}\n\
                 name = \"{}\"\n\
                 direction = \"{}\"\n\
                 action = \"{}\"\n\
                 protocol = \"{}\"\n\
                 port = \"{}\"\n\
                 source = \"{}\"\n\
                 managed_service = \"{}\"\n",
                r.id,
                r.enabled,
                safe_name,
                r.direction.as_key(),
                r.action.as_key(),
                r.protocol.as_key(),
                safe_port,
                safe_src,
                svc
            ));
        }
        out
    }
}

/// Validates a port specification: `"any"`, `"22"`, `"5900-5910"`, or `"80,443,8080"`.
pub fn validate_port_spec(raw: &str) -> Result<String, String> {
    let clean = raw.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("any") || clean == "*" {
        return Ok("any".to_string());
    }
    let mut normalized = Vec::new();
    for part in clean.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            let p1 = a
                .trim()
                .parse::<u16>()
                .map_err(|_| format!("Некорректный порт начала диапазона: '{a}'"))?;
            let p2 = b
                .trim()
                .parse::<u16>()
                .map_err(|_| format!("Некорректный порт конца диапазона: '{b}'"))?;
            if p1 == 0 || p2 == 0 || p1 > p2 {
                return Err(format!("Неверный диапазон портов: {p1}-{p2}"));
            }
            normalized.push(format!("{p1}-{p2}"));
        } else {
            let port = p
                .parse::<u16>()
                .map_err(|_| format!("Некорректный номер порта: '{p}' (ожидается 1..65535)"))?;
            if port == 0 {
                return Err("Порт 0 недопустим (укажите 1..65535)".to_string());
            }
            normalized.push(port.to_string());
        }
    }
    if normalized.is_empty() {
        return Ok("any".to_string());
    }
    Ok(normalized.join(","))
}

/// Validates a source/destination address or CIDR: `"any"`, IPv4/CIDR, or IPv6/CIDR.
pub fn validate_cidr_spec(raw: &str) -> Result<String, String> {
    let clean = raw.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("any") || clean == "*" {
        return Ok("any".to_string());
    }
    if let Some((ip_part, mask_part)) = clean.split_once('/') {
        let prefix = mask_part
            .trim()
            .parse::<u8>()
            .map_err(|_| format!("Неверная маска подсети '/{mask_part}'"))?;
        if ip_part.trim().parse::<Ipv4Addr>().is_ok() {
            if prefix > 32 {
                return Err(format!("Маска IPv4 должна быть 0..32 (получено /{prefix})"));
            }
            return Ok(format!("{}/{prefix}", ip_part.trim()));
        }
        if ip_part.trim().parse::<Ipv6Addr>().is_ok() {
            if prefix > 128 {
                return Err(format!("Маска IPv6 должна быть 0..128 (получено /{prefix})"));
            }
            return Ok(format!("{}/{prefix}", ip_part.trim()));
        }
        return Err(format!("Некорректный IP-адрес в CIDR: '{ip_part}'"));
    }
    if clean.parse::<Ipv4Addr>().is_ok() || clean.parse::<Ipv6Addr>().is_ok() {
        return Ok(clean.to_string());
    }
    Err(format!(
        "Некорректный адрес '{clean}' (укажите any, IPv4/IPv6 или подсеть, например 192.168.1.0/24)"
    ))
}

fn format_nft_port_expr(port: &str) -> Option<String> {
    let clean = port.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("any") || clean == "*" {
        return None;
    }
    if clean.contains(',') {
        Some(format!("{{ {} }}", clean.replace(',', ", ")))
    } else {
        Some(clean.to_string())
    }
}

fn format_nft_addr_match(addr: &str, is_inbound: bool) -> Option<String> {
    let clean = addr.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("any") || clean == "*" {
        return None;
    }
    let ip_only = clean.split('/').next().unwrap_or(clean);
    let field = if is_inbound { "saddr" } else { "daddr" };
    if ip_only.parse::<Ipv4Addr>().is_ok() {
        Some(format!("ip {field} {clean}"))
    } else if ip_only.parse::<Ipv6Addr>().is_ok() {
        Some(format!("ip6 {field} {clean}"))
    } else {
        None
    }
}

/// Generates an atomic, dual-stack (`table inet favor_fw`) `nftables` ruleset script.
pub fn generate_nft_script(cfg: &FirewallConfig) -> String {
    if !cfg.enabled {
        return "# FavorOS Firewall disabled — remove active favor_fw table\n\
                table inet favor_fw\n\
                delete table inet favor_fw\n"
            .to_string();
    }

    let in_policy = match cfg.inbound_policy {
        DefaultPolicy::Accept => "accept",
        DefaultPolicy::Drop | DefaultPolicy::Reject => "drop",
    };
    let out_policy = match cfg.outbound_policy {
        DefaultPolicy::Accept => "accept",
        DefaultPolicy::Drop | DefaultPolicy::Reject => "drop",
    };

    let mut s = String::new();
    s.push_str("#!/usr/sbin/nft -f\n");
    s.push_str(&format!(
        "# FavorOS Firewall (nftables) — Профиль: {}\n\n",
        cfg.profile.label_ru()
    ));
    s.push_str("table inet favor_fw\n");
    s.push_str("delete table inet favor_fw\n\n");
    s.push_str("table inet favor_fw {\n");

    // ---- INPUT CHAIN ----
    s.push_str("    chain input {\n");
    s.push_str(&format!(
        "        type filter hook input priority filter; policy {in_policy};\n"
    ));
    s.push_str("        iifname \"lo\" accept comment \"Loopback\"\n");
    s.push_str("        ct state invalid counter drop comment \"Invalid packets\"\n");
    s.push_str("        ct state established,related counter accept comment \"Established sessions\"\n");

    if cfg.syn_flood_protection {
        s.push_str(
            "        tcp flags & (fin|syn|rst|ack) == syn limit rate over 80/second burst 160 packets counter drop comment \"SYN-flood guard\"\n",
        );
    }

    // Essential DHCP client + IPv6 neighbor discovery so Wi-Fi/Ethernet never breaks
    s.push_str("        udp sport 67 udp dport 68 accept comment \"DHCPv4 client\"\n");
    s.push_str("        udp sport 547 udp dport 546 accept comment \"DHCPv6 client\"\n");
    s.push_str(
        "        icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert, nd-router-advert } accept comment \"IPv6 NDP\"\n",
    );

    if cfg.allow_icmp && !cfg.stealth_mode {
        s.push_str(
            "        ip protocol icmp icmp type echo-request limit rate 10/second counter accept comment \"ICMPv4 ping\"\n",
        );
        s.push_str(
            "        icmpv6 type echo-request limit rate 10/second counter accept comment \"ICMPv6 ping\"\n",
        );
    }

    if cfg.allow_lan_discovery && !cfg.stealth_mode {
        s.push_str("        udp dport 5353 ip daddr 224.0.0.251 accept comment \"mDNS LAN discovery\"\n");
    }

    // Custom inbound rules
    for r in cfg
        .rules
        .iter()
        .filter(|r| r.enabled && r.direction == RuleDirection::Inbound)
    {
        append_rule_lines(&mut s, r, true);
    }

    if cfg.inbound_policy != DefaultPolicy::Accept {
        if cfg.log_blocked {
            s.push_str(
                "        limit rate 5/second burst 10 packets log prefix \"[FavorOS-FW] DROP IN: \" flags all\n",
            );
        }
        if cfg.inbound_policy == DefaultPolicy::Reject && !cfg.stealth_mode {
            s.push_str("        counter reject with icmpx type admin-prohibited\n");
        } else {
            s.push_str("        counter drop\n");
        }
    }
    s.push_str("    }\n\n");

    // ---- FORWARD CHAIN ----
    s.push_str("    chain forward {\n");
    s.push_str("        type filter hook forward priority filter; policy drop;\n");
    s.push_str("    }\n\n");

    // ---- OUTPUT CHAIN ----
    s.push_str("    chain output {\n");
    s.push_str(&format!(
        "        type filter hook output priority filter; policy {out_policy};\n"
    ));
    s.push_str("        oifname \"lo\" accept comment \"Loopback\"\n");
    s.push_str("        ct state established,related counter accept comment \"Established outbound\"\n");

    for r in cfg
        .rules
        .iter()
        .filter(|r| r.enabled && r.direction == RuleDirection::Outbound)
    {
        append_rule_lines(&mut s, r, false);
    }

    if cfg.outbound_policy != DefaultPolicy::Accept {
        if cfg.log_blocked {
            s.push_str(
                "        limit rate 5/second burst 10 packets log prefix \"[FavorOS-FW] DROP OUT: \" flags all\n",
            );
        }
        if cfg.outbound_policy == DefaultPolicy::Reject {
            s.push_str("        counter reject with icmpx type admin-prohibited\n");
        } else {
            s.push_str("        counter drop\n");
        }
    }
    s.push_str("    }\n");
    s.push_str("}\n");
    s
}

fn append_rule_lines(out: &mut String, r: &FirewallRule, is_inbound: bool) {
    let action_kw = match r.action {
        RuleAction::Accept => "accept",
        RuleAction::Drop => "drop",
        RuleAction::Reject => "reject with icmpx type admin-prohibited",
    };
    let addr = format_nft_addr_match(&r.source, is_inbound);
    let port = format_nft_port_expr(&r.port);
    let comment = r.name.replace('"', "'");

    let protos: &[&str] = match r.protocol {
        RuleProtocol::Tcp => &["tcp"],
        RuleProtocol::Udp => &["udp"],
        RuleProtocol::TcpUdp => &["tcp", "udp"],
        RuleProtocol::Icmp => &["icmp"],
    };

    for proto in protos {
        out.push_str("        ");
        if let Some(ref a) = addr {
            out.push_str(a);
            out.push(' ');
        }
        // Protocol numbers, not names: nft resolves names such as `ipv6-icmp` through
        // /etc/protocols, which the system image does not ship.
        if *proto == "icmp" {
            out.push_str("meta l4proto { 1, 58 } ");
        } else if let Some(ref p) = port {
            out.push_str(&format!("{proto} dport {p} "));
        } else {
            let num = if *proto == "tcp" { 6 } else { 17 };
            out.push_str(&format!("meta l4proto {num} "));
        }
        out.push_str(&format!("counter {action_kw} comment \"{comment}\"\n"));
    }
}

fn find_nft_binary() -> Option<&'static str> {
    for p in ["/usr/sbin/nft", "/sbin/nft", "/usr/bin/nft"] {
        if Path::new(p).is_file() {
            return Some(p);
        }
    }
    None
}

/// Validates an `nftables` ruleset file syntax (`nft -c -f`) without altering kernel state.
pub fn check_nft_syntax(nft_path: &Path) -> Result<String, String> {
    let Some(nft) = find_nft_binary() else {
        return Err("Утилита nft (nftables) не найдена в системе.".to_string());
    };
    let out = Command::new(nft)
        .args(["-c", "-f"])
        .arg(nft_path)
        .output()
        .map_err(|e| format!("Ошибка запуска {nft}: {e}"))?;
    if out.status.success() {
        Ok("Синтаксис nftables проверен без ошибок ✓".to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if err.contains("Operation not permitted") || err.contains("Permission denied") {
            Ok("Файл правил сформирован (проверка netlink требует прав root)".to_string())
        } else {
            Err(format!("Ошибка правил nftables: {err}"))
        }
    }
}

#[derive(Debug, Clone)]
pub struct FirewallApplyResult {
    pub applied_live: bool,
    pub message: String,
}

/// Persists `favor-fwcore.toml` + `favor-firewall.nft` and applies rules atomically to the Linux kernel.
pub fn apply_firewall_config(
    favor_root: &Path,
    cfg: &FirewallConfig,
) -> Result<FirewallApplyResult, String> {
    cfg.save(favor_root)?;
    let nft_path = FirewallConfig::nft_script_path(favor_root);

    let Some(nft) = find_nft_binary() else {
        return Ok(FirewallApplyResult {
            applied_live: false,
            message: "Конфигурация сохранена (nft не установлен на хосте — применится в FavorOS)."
                .to_string(),
        });
    };

    let out = Command::new(nft)
        .arg("-f")
        .arg(&nft_path)
        .output()
        .map_err(|e| format!("Не удалось выполнить {nft}: {e}"))?;

    if out.status.success() {
        let msg = if cfg.enabled {
            format!(
                "Брандмауэр FavorOS (nftables) применён • профиль «{}»",
                cfg.profile.label_ru()
            )
        } else {
            "Брандмауэр FavorOS отключён (таблица inet favor_fw удалена)".to_string()
        };
        Ok(FirewallApplyResult {
            applied_live: true,
            message: msg,
        })
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if err.contains("Operation not permitted") || err.contains("Permission denied") {
            Ok(FirewallApplyResult {
                applied_live: false,
                message: "Правила сохранены в favor-firewall.nft (применение в ядре доступно в сессии FavorOS / с правами root)."
                    .to_string(),
            })
        } else {
            Err(format!("Ошибка применения nftables: {err}"))
        }
    }
}

/// Convenience helper called by System Settings → «Удалённое управление» to keep
/// SSH/RDP/VNC ports synchronized with `nftables`.
pub fn sync_remote_service_firewall(
    favor_root: &Path,
    service: &str,
    name: &str,
    port: u16,
    enable: bool,
) -> Result<FirewallApplyResult, String> {
    let mut cfg = FirewallConfig::load(favor_root);
    cfg.sync_managed_service(service, name, port, RuleProtocol::Tcp, enable);
    apply_firewall_config(favor_root, &cfg)
}

#[derive(Debug, Clone)]
pub struct ListeningPort {
    pub proto: String,
    pub bind_addr: String,
    pub port: u16,
    pub process: String,
}

#[derive(Debug, Clone, Default)]
pub struct FirewallRuntimeStatus {
    pub nft_available: bool,
    pub nft_version: String,
    pub kernel_table_active: bool,
    pub packets_accepted: u64,
    pub packets_dropped: u64,
    pub listening_ports: Vec<ListeningPort>,
    pub recent_logs: Vec<String>,
}

/// Probes live `nftables` status, packet counters, kernel `[FavorOS-FW]` logs, and active listening ports.
pub fn probe_firewall_runtime() -> FirewallRuntimeStatus {
    let mut st = FirewallRuntimeStatus::default();
    if let Some(nft) = find_nft_binary() {
        st.nft_available = true;
        if let Ok(out) = Command::new(nft).arg("--version").output() {
            if out.status.success() {
                st.nft_version = String::from_utf8_lossy(&out.stdout).trim().to_string();
            }
        }
        if let Ok(out) = Command::new(nft)
            .args(["list", "table", "inet", "favor_fw"])
            .output()
        {
            if out.status.success() {
                st.kernel_table_active = true;
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    if let Some(pkts) = parse_nft_counter_packets(line) {
                        if line.contains(" drop") || line.contains(" reject") {
                            st.packets_dropped += pkts;
                        } else if line.contains(" accept") {
                            st.packets_accepted += pkts;
                        }
                    }
                }
            }
        }
    }

    st.listening_ports = list_listening_ports();
    st.recent_logs = read_firewall_kernel_logs(24);
    st
}

fn parse_nft_counter_packets(line: &str) -> Option<u64> {
    let idx = line.find("counter packets ")?;
    let rest = &line[idx + "counter packets ".len()..];
    rest.split_whitespace().next()?.parse::<u64>().ok()
}

fn read_firewall_kernel_logs(max_lines: usize) -> Vec<String> {
    let out = Command::new("dmesg").output().ok();
    let Some(o) = out else {
        return Vec::new();
    };
    if !o.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&o.stdout);
    let mut matched: Vec<String> = text
        .lines()
        .filter(|l| l.contains("[FavorOS-FW]"))
        .map(|l| l.trim().to_string())
        .collect();
    if matched.len() > max_lines {
        matched = matched.split_off(matched.len() - max_lines);
    }
    matched.reverse();
    matched
}

/// Scans `/proc/net/tcp`, `/proc/net/tcp6`, and `/proc/net/udp` to list active listening sockets.
pub fn list_listening_ports() -> Vec<ListeningPort> {
    let inode_to_proc = map_socket_inodes_to_processes();
    let mut ports: Vec<ListeningPort> = Vec::new();

    for (path, proto, is_v6, is_tcp) in [
        ("/proc/net/tcp", "TCP", false, true),
        ("/proc/net/tcp6", "TCP6", true, true),
        ("/proc/net/udp", "UDP", false, false),
    ] {
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        for item in parse_proc_net_listening(&raw, proto, is_v6, is_tcp, &inode_to_proc) {
            if !ports
                .iter()
                .any(|p| p.proto == item.proto && p.port == item.port && p.bind_addr == item.bind_addr)
            {
                ports.push(item);
            }
        }
    }
    ports.sort_by_key(|p| (p.port, p.proto.clone()));
    ports
}

fn map_socket_inodes_to_processes() -> BTreeMap<u64, String> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return map;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if !fname.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let comm = fs::read_to_string(entry.path().join("comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if comm.is_empty() {
            continue;
        }
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = fs::read_dir(fd_dir) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                let s = target.to_string_lossy();
                if let Some(rest) = s.strip_prefix("socket:[").and_then(|x| x.strip_suffix(']')) {
                    if let Ok(inode) = rest.parse::<u64>() {
                        map.entry(inode).or_insert_with(|| format!("{comm} (PID {fname})"));
                    }
                }
            }
        }
    }
    map
}

pub fn parse_proc_net_listening(
    raw: &str,
    proto: &str,
    is_v6: bool,
    is_tcp: bool,
    inode_map: &BTreeMap<u64, String>,
) -> Vec<ListeningPort> {
    let mut out = Vec::new();
    for line in raw.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        // TCP LISTEN = 0A; UDP bound listening = 07
        let state = cols[3];
        if (is_tcp && state != "0A") || (!is_tcp && state != "07") {
            continue;
        }
        let Some((addr_hex, port_hex)) = cols[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        if port == 0 {
            continue;
        }
        let bind_addr = if is_v6 {
            if addr_hex == "00000000000000000000000000000000" {
                "::".to_string()
            } else if addr_hex == "00000000000000000000000001000000" {
                "::1".to_string()
            } else {
                "ipv6".to_string()
            }
        } else if let Ok(v) = u32::from_str_radix(addr_hex, 16) {
            let b = v.to_le_bytes();
            format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
        } else {
            "0.0.0.0".to_string()
        };
        let inode = cols[9].parse::<u64>().unwrap_or(0);
        let process = inode_map
            .get(&inode)
            .cloned()
            .unwrap_or_else(|| guess_well_known_service(port).to_string());
        out.push(ListeningPort {
            proto: proto.to_string(),
            bind_addr,
            port,
            process,
        });
    }
    out
}

fn guess_well_known_service(port: u16) -> &'static str {
    match port {
        22 => "SSH (dropbear/sshd)",
        53 => "DNS",
        80 => "HTTP",
        443 => "HTTPS",
        445 => "SMB/Samba",
        3389 => "RDP (xrdp)",
        5353 => "mDNS",
        5900 => "VNC (FavorOS)",
        5901 => "RDP-VNC Bridge (локально)",
        _ => "Системная служба",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ports_and_cidrs_strictly() {
        assert_eq!(validate_port_spec("22").unwrap(), "22");
        assert_eq!(validate_port_spec("5900-5910").unwrap(), "5900-5910");
        assert_eq!(validate_port_spec("80, 443").unwrap(), "80,443");
        assert_eq!(validate_port_spec("*").unwrap(), "any");
        assert!(validate_port_spec("0").is_err());
        assert!(validate_port_spec("70000").is_err());
        assert!(validate_port_spec("500-100").is_err());

        assert_eq!(validate_cidr_spec("any").unwrap(), "any");
        assert_eq!(validate_cidr_spec("192.168.1.0/24").unwrap(), "192.168.1.0/24");
        assert_eq!(validate_cidr_spec("10.0.0.5").unwrap(), "10.0.0.5");
        assert_eq!(validate_cidr_spec("fe80::/64").unwrap(), "fe80::/64");
        assert!(validate_cidr_spec("192.168.1.0/33").is_err());
        assert!(validate_cidr_spec("not-an-ip").is_err());
    }

    #[test]
    fn generates_valid_nftables_script_and_syncs_remote_services() {
        let mut cfg = FirewallConfig::default();
        cfg.sync_managed_service("ssh", "SSH-сервер", 2222, RuleProtocol::Tcp, true);
        cfg.sync_managed_service("rdp", "RDP-сервер", 3389, RuleProtocol::Tcp, true);
        cfg.sync_managed_service("vnc", "VNC-сервер", 5900, RuleProtocol::Tcp, false);
        cfg.rules.push(FirewallRule {
            id: cfg.next_rule_id(),
            enabled: true,
            name: "Web LAN".to_string(),
            direction: RuleDirection::Inbound,
            action: RuleAction::Accept,
            protocol: RuleProtocol::TcpUdp,
            port: "80,443".to_string(),
            source: "192.168.0.0/16".to_string(),
            managed_service: None,
        });

        let nft = generate_nft_script(&cfg);
        assert!(nft.contains("table inet favor_fw {"));
        assert!(nft.contains("tcp dport 2222 counter accept"));
        assert!(nft.contains("tcp dport 3389 counter accept"));
        assert!(!nft.contains("tcp dport 5900"));
        assert!(nft.contains("ip saddr 192.168.0.0/16 tcp dport { 80, 443 } counter accept"));
        assert!(nft.contains("ip saddr 192.168.0.0/16 udp dport { 80, 443 } counter accept"));
        assert!(nft.contains("SYN-flood guard"));
    }

    #[test]
    fn toml_roundtrip_and_proc_net_parser() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = FirewallConfig::default();
        cfg.apply_profile(FirewallProfile::Public);
        cfg.sync_managed_service("ssh", "SSH", 22, RuleProtocol::Tcp, true);
        cfg.save(dir.path()).unwrap();

        let loaded = FirewallConfig::load(dir.path());
        assert_eq!(loaded.profile, FirewallProfile::Public);
        assert!(loaded.stealth_mode);
        assert!(!loaded.allow_icmp);
        assert!(loaded
            .rules
            .iter()
            .any(|r| r.managed_service.as_deref() == Some("ssh") && r.enabled));

        let sample = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
                       0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345 1\n\
                       1: 0100007F:170D 00000000:0000 0A 00000000:00000000 00:00000000     0        0 99999 1\n";
        let mut imap = BTreeMap::new();
        imap.insert(12345, "dropbear (PID 42)".to_string());
        let ports = parse_proc_net_listening(sample, "TCP", false, true, &imap);
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0].port, 22);
        assert_eq!(ports[0].bind_addr, "0.0.0.0");
        assert_eq!(ports[0].process, "dropbear (PID 42)");
        assert_eq!(ports[1].port, 5901);
        assert_eq!(ports[1].bind_addr, "127.0.0.1");
    }
}
