//! FavorOS Firewall: front-end for the nftables engine in `favor-fwcore`.
//! Edits are kept in memory until «Apply»; the engine writes `favor-fwcore.toml` +
//! `favor-firewall.nft` and loads the ruleset atomically. `--screenshots <dir>` renders
//! every page off-screen with demo data.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use favor_fwcore::{
    apply_firewall_config, probe_firewall_runtime, validate_cidr_spec, validate_port_spec, DefaultPolicy,
    FirewallConfig, FirewallProfile, FirewallRule, FirewallRuntimeStatus, ListeningPort, RuleAction,
    RuleDirection, RuleProtocol,
};

slint::include_modules!();

struct State {
    root: PathBuf,
    cfg: FirewallConfig,
    saved: String,
    runtime: FirewallRuntimeStatus,
}

impl State {
    fn dirty(&self) -> bool {
        self.cfg.to_toml() != self.saved
    }
}

const PROFILES: [FirewallProfile; 3] = FirewallProfile::ALL;
const PROTOCOLS: [RuleProtocol; 4] = [RuleProtocol::Tcp, RuleProtocol::Udp, RuleProtocol::TcpUdp, RuleProtocol::Icmp];

fn action_index(a: RuleAction) -> i32 {
    match a {
        RuleAction::Accept => 0,
        RuleAction::Drop => 1,
        RuleAction::Reject => 2,
    }
}

fn protocol_label(p: RuleProtocol) -> &'static str {
    match p {
        RuleProtocol::Tcp => "TCP",
        RuleProtocol::Udp => "UDP",
        RuleProtocol::TcpUdp => "TCP+UDP",
        RuleProtocol::Icmp => "ICMP",
    }
}

/// Does a port spec ("any", "22", "6000-6010", "80,443") cover `port`?
fn spec_covers(spec: &str, port: u16) -> bool {
    let spec = spec.trim();
    if spec.is_empty() || spec.eq_ignore_ascii_case("any") || spec == "*" {
        return true;
    }
    spec.split(',').map(str::trim).any(|item| match item.split_once('-') {
        Some((a, b)) => match (a.trim().parse::<u16>(), b.trim().parse::<u16>()) {
            (Ok(a), Ok(b)) => (a..=b).contains(&port),
            _ => false,
        },
        None => item.parse::<u16>() == Ok(port),
    })
}

fn protocol_covers(rule: RuleProtocol, proto: &str) -> bool {
    let tcp = proto.starts_with("TCP");
    match rule {
        RuleProtocol::Tcp => tcp,
        RuleProtocol::Udp => !tcp,
        RuleProtocol::TcpUdp => true,
        RuleProtocol::Icmp => false,
    }
}

fn is_loopback(addr: &str) -> bool {
    addr.starts_with("127.") || addr == "::1" || addr.starts_with("[::1]")
}

/// A listening port is reachable from outside when the firewall is off, the inbound policy
/// accepts, or an enabled inbound «allow» rule covers it. Loopback sockets never are.
fn port_allowed(cfg: &FirewallConfig, p: &ListeningPort) -> bool {
    if is_loopback(&p.bind_addr) || !cfg.enabled || cfg.inbound_policy == DefaultPolicy::Accept {
        return true;
    }
    cfg.rules.iter().any(|r| {
        r.enabled
            && r.direction == RuleDirection::Inbound
            && r.action == RuleAction::Accept
            && protocol_covers(r.protocol, &p.proto)
            && spec_covers(&r.port, p.port)
    })
}

fn push_state(ui: &FirewallWindow, st: &State) {
    let c = &st.cfg;
    ui.set_enabled(c.enabled);
    ui.set_profile(PROFILES.iter().position(|p| *p == c.profile).unwrap_or(0) as i32);
    ui.set_allow_icmp(c.allow_icmp);
    ui.set_lan_discovery(c.allow_lan_discovery);
    ui.set_stealth(c.stealth_mode);
    ui.set_syn_flood(c.syn_flood_protection);
    ui.set_log_blocked(c.log_blocked);
    ui.set_block_outbound(c.outbound_policy != DefaultPolicy::Accept);
    let rules: Vec<RuleItem> = c
        .rules
        .iter()
        .map(|r| RuleItem {
            id: r.id as i32,
            enabled: r.enabled,
            name: r.display_name().into(),
            inbound: r.direction == RuleDirection::Inbound,
            action: action_index(r.action),
            protocol: protocol_label(r.protocol).into(),
            port: r.port.as_str().into(),
            source: r.source.as_str().into(),
            managed: r.managed_service.clone().unwrap_or_default().into(),
        })
        .collect();
    ui.set_rules(ModelRc::new(VecModel::from(rules)));
    push_runtime(ui, st);
    ui.set_dirty(st.dirty());
}

fn push_runtime(ui: &FirewallWindow, st: &State) {
    let rt = &st.runtime;
    ui.set_nft_available(rt.nft_available);
    ui.set_active(rt.kernel_table_active);
    ui.set_accepted(group_digits(rt.packets_accepted).into());
    ui.set_dropped(group_digits(rt.packets_dropped).into());
    let ports: Vec<PortItem> = rt
        .listening_ports
        .iter()
        .map(|p| PortItem {
            proto: p.proto.as_str().into(),
            address: p.bind_addr.as_str().into(),
            port: p.port as i32,
            process: p.process.as_str().into(),
            allowed: port_allowed(&st.cfg, p),
        })
        .collect();
    ui.set_ports(ModelRc::new(VecModel::from(ports)));
    let log: Vec<SharedString> = rt.recent_logs.iter().map(|l| l.as_str().into()).collect();
    ui.set_log(ModelRc::new(VecModel::from(log)));
}

fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{202f}');
        }
        out.push(ch);
    }
    out
}

/// Reads the option toggles back from the UI into the working config.
fn pull_options(ui: &FirewallWindow, c: &mut FirewallConfig) {
    c.allow_icmp = ui.get_allow_icmp();
    c.allow_lan_discovery = ui.get_lan_discovery();
    c.stealth_mode = ui.get_stealth();
    c.syn_flood_protection = ui.get_syn_flood();
    c.log_blocked = ui.get_log_blocked();
    c.outbound_policy = if ui.get_block_outbound() { DefaultPolicy::Drop } else { DefaultPolicy::Accept };
}

/// Validates the «new rule» form. Returns the rule or the UI error code.
fn rule_from_form(
    id: u32,
    name: &str,
    direction: i32,
    action: i32,
    protocol: i32,
    port: &str,
    source: &str,
) -> Result<FirewallRule, i32> {
    let name = name.trim();
    if name.is_empty() {
        return Err(3);
    }
    let protocol = PROTOCOLS[protocol.clamp(0, 3) as usize];
    let port = if protocol == RuleProtocol::Icmp {
        if !port.trim().is_empty() && !port.trim().eq_ignore_ascii_case("any") {
            return Err(4);
        }
        "any".to_string()
    } else {
        validate_port_spec(port).map_err(|_| 1)?
    };
    let source = validate_cidr_spec(source).map_err(|_| 2)?;
    Ok(FirewallRule {
        id,
        enabled: true,
        name: name.to_string(),
        direction: if direction == 1 { RuleDirection::Outbound } else { RuleDirection::Inbound },
        action: match action {
            1 => RuleAction::Drop,
            2 => RuleAction::Reject,
            _ => RuleAction::Accept,
        },
        protocol,
        port,
        source,
        managed_service: None,
    })
}

fn wire(ui: &FirewallWindow, state: Rc<RefCell<State>>) {
    macro_rules! with {
        (|$ui:ident, $st:ident $(, $arg:ident)*| $body:block) => {{
            let weak = ui.as_weak();
            let state = state.clone();
            move |$($arg),*| {
                let Some($ui) = weak.upgrade() else { return };
                let mut guard = state.borrow_mut();
                let $st: &mut State = &mut guard;
                $body
            }
        }};
    }

    ui.on_set_enabled(with!(|ui, st, v| {
        st.cfg.enabled = v;
        push_state(&ui, st);
    }));
    ui.on_set_profile(with!(|ui, st, i| {
        st.cfg.apply_profile(PROFILES[i.clamp(0, 2) as usize]);
        push_state(&ui, st);
    }));
    ui.on_option_changed(with!(|ui, st| {
        pull_options(&ui, &mut st.cfg);
        push_state(&ui, st);
    }));
    ui.on_rule_toggled(with!(|ui, st, id, v| {
        if let Some(r) = st.cfg.rules.iter_mut().find(|r| r.id as i32 == id) {
            r.enabled = v;
        }
        push_state(&ui, st);
    }));
    ui.on_rule_delete(with!(|ui, st, id| {
        st.cfg.rules.retain(|r| r.id as i32 != id || r.managed_service.is_some());
        push_state(&ui, st);
    }));
    ui.on_rule_add(with!(|ui, st| {
        let id = st.cfg.next_rule_id();
        match rule_from_form(
            id,
            &ui.get_new_name(),
            ui.get_new_direction(),
            ui.get_new_action(),
            ui.get_new_protocol(),
            &ui.get_new_port(),
            &ui.get_new_source(),
        ) {
            Ok(rule) => {
                st.cfg.rules.push(rule);
                ui.set_form_error(0);
                ui.set_adding(false);
                ui.set_new_name("".into());
                ui.set_new_port("".into());
                ui.set_new_source("".into());
                push_state(&ui, st);
            }
            Err(code) => ui.set_form_error(code),
        }
    }));
    ui.on_allow_port(with!(|ui, st, proto, port| {
        let protocol = if proto.starts_with("TCP") { RuleProtocol::Tcp } else { RuleProtocol::Udp };
        let id = st.cfg.next_rule_id();
        let process = st
            .runtime
            .listening_ports
            .iter()
            .find(|p| p.port as i32 == port && p.proto == proto.as_str())
            .map(|p| p.process.split(" (").next().unwrap_or("").to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{proto} {port}"));
        st.cfg.rules.push(FirewallRule {
            id,
            enabled: true,
            name: process,
            direction: RuleDirection::Inbound,
            action: RuleAction::Accept,
            protocol,
            port: port.to_string(),
            source: "any".into(),
            managed_service: None,
        });
        push_state(&ui, st);
    }));
    ui.on_revert(with!(|ui, st| {
        st.cfg = FirewallConfig::load(&st.root);
        push_state(&ui, st);
    }));
    ui.on_refresh(with!(|ui, st| {
        st.runtime = probe_firewall_runtime();
        push_runtime(&ui, st);
    }));
    ui.on_apply(with!(|ui, st| {
        ui.set_busy(true);
        let result = apply_firewall_config(&st.root, &st.cfg);
        ui.set_busy(false);
        match result {
            Ok(r) => {
                st.saved = st.cfg.to_toml();
                ui.set_status(match (r.applied_live, st.cfg.enabled) {
                    (false, _) => 2,
                    (true, true) => 1,
                    (true, false) => 4,
                });
            }
            Err(e) => {
                ui.set_status(3);
                ui.set_status_detail(e.trim_start_matches(favor_fwcore::apply_error_prefix().as_str()).into());
            }
        }
        st.runtime = probe_firewall_runtime();
        push_state(&ui, st);
    }));
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        return shots::render_all(std::path::Path::new(&dir));
    }

    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let cfg = FirewallConfig::load(&root);
    let saved = if FirewallConfig::config_path(&root).exists() { cfg.to_toml() } else { String::new() };
    let state = Rc::new(RefCell::new(State { root, cfg, saved, runtime: probe_firewall_runtime() }));

    let ui = FirewallWindow::new()?;
    favor_ui::init_app("favor-firewall", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    push_state(&ui, &state.borrow());
    wire(&ui, state.clone());

    // Counters and the log change on their own; refresh them every few seconds while open.
    let timer = slint::Timer::default();
    {
        let (weak, state) = (ui.as_weak(), state.clone());
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(5), move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.runtime = probe_firewall_runtime();
            push_runtime(&ui, &st);
        });
    }
    ui.run()?;
    Ok(())
}

/// Off-screen page renders with the software renderer.
mod shots {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn demo_state() -> State {
        let mut cfg = FirewallConfig::default();
        cfg.rules[0].enabled = true;
        cfg.rules.push(FirewallRule {
            id: 4,
            enabled: true,
            name: "Steam Remote Play".into(),
            direction: RuleDirection::Inbound,
            action: RuleAction::Accept,
            protocol: RuleProtocol::Udp,
            port: "27031-27036".into(),
            source: "192.168.1.0/24".into(),
            managed_service: None,
        });
        cfg.rules.push(FirewallRule {
            id: 5,
            enabled: false,
            name: "Telemetry".into(),
            direction: RuleDirection::Outbound,
            action: RuleAction::Drop,
            protocol: RuleProtocol::TcpUdp,
            port: "any".into(),
            source: "203.0.113.0/24".into(),
            managed_service: None,
        });
        let port = |proto: &str, addr: &str, port: u16, process: &str| ListeningPort {
            proto: proto.into(),
            bind_addr: addr.into(),
            port,
            process: process.into(),
        };
        let runtime = FirewallRuntimeStatus {
            nft_available: true,
            nft_version: "nftables v1.1.1".into(),
            kernel_table_active: true,
            packets_accepted: 1_284_311,
            packets_dropped: 4_127,
            listening_ports: vec![
                port("TCP", "0.0.0.0", 22, "dropbear (PID 812)"),
                port("TCP", "127.0.0.1", 631, "cupsd (PID 640)"),
                port("UDP", "0.0.0.0", 5353, "avahi-daemon (PID 520)"),
                port("TCP", "0.0.0.0", 8080, "python3 (PID 2211)"),
            ],
            recent_logs: vec![
                "[ 812.443] [FavorOS-FW] IN=wlan0 SRC=192.168.1.77 DST=192.168.1.10 PROTO=TCP SPT=51544 DPT=445".into(),
                "[ 790.101] [FavorOS-FW] IN=wlan0 SRC=192.168.1.77 DST=192.168.1.10 PROTO=TCP SPT=51540 DPT=139".into(),
                "[ 702.990] [FavorOS-FW] IN=wlan0 SRC=45.83.64.12 DST=192.168.1.10 PROTO=TCP SPT=40112 DPT=3389".into(),
            ],
        };
        let saved = cfg.to_toml();
        State { root: PathBuf::from("/nonexistent"), cfg, saved, runtime }
    }

    pub fn render_all(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        let ui = FirewallWindow::new()?;
        ui.global::<Theme>().set_animations(false);
        let state = Rc::new(RefCell::new(demo_state()));
        push_state(&ui, &state.borrow());
        ui.set_status(1);
        let (w, h) = favor_ui::shot_size(1000, 760);
        window.set_size(slint::PhysicalSize::new(w, h));
        if std::env::var_os("FAVOR_TOUCH").is_some() {
            ui.global::<Theme>().set_touch(true);
            ui.global::<Theme>().set_finger(1.0);
        }
        ui.show()?;
        for lang in ["ru", "en", "uk"] {
            favor_ui::apply_language(lang);
            for page in 0..5 {
                for dark in [true, false] {
                    ui.set_page(page.min(3));
                    ui.set_adding(page == 4);
                    if page == 4 {
                        ui.set_page(1);
                        ui.set_new_name("Minecraft".into());
                        ui.set_new_port("70000".into());
                        ui.set_form_error(1);
                    }
                    ui.set_dark(dark);
                    slint::platform::update_timers_and_animations();
                    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
                    window.request_redraw();
                    window.draw_if_needed(|r| {
                        r.render(&mut buf, w as usize);
                    });
                    let mut img = image::RgbaImage::new(w, h);
                    for (px, c) in img.pixels_mut().zip(buf.iter()) {
                        *px = image::Rgba([c.red, c.green, c.blue, 255]);
                    }
                    img.save(dir.join(format!("firewall-{lang}-{page}-{}.png", if dark { "dark" } else { "light" })))?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_specs() {
        assert!(spec_covers("any", 22));
        assert!(spec_covers("22", 22));
        assert!(!spec_covers("2222", 22));
        assert!(spec_covers("80, 443", 443));
        assert!(spec_covers("6000-6010", 6005));
        assert!(!spec_covers("6000-6010", 6011));
    }

    #[test]
    fn allowed_ports() {
        let mut cfg = FirewallConfig::default();
        let ssh = ListeningPort { proto: "TCP".into(), bind_addr: "0.0.0.0".into(), port: 22, process: String::new() };
        let local = ListeningPort { proto: "TCP".into(), bind_addr: "127.0.0.1".into(), port: 631, process: String::new() };
        assert!(!port_allowed(&cfg, &ssh));
        assert!(port_allowed(&cfg, &local));
        cfg.rules[0].enabled = true;
        assert!(port_allowed(&cfg, &ssh));
        let udp = ListeningPort { proto: "UDP".into(), ..ssh };
        assert!(!port_allowed(&cfg, &udp));
        cfg.enabled = false;
        assert!(port_allowed(&cfg, &udp));
    }

    #[test]
    fn form_validation() {
        assert_eq!(rule_from_form(1, " ", 0, 0, 0, "22", "").unwrap_err(), 3);
        assert_eq!(rule_from_form(1, "x", 0, 0, 0, "70000", "").unwrap_err(), 1);
        assert_eq!(rule_from_form(1, "x", 0, 0, 0, "22", "300.1.1.1").unwrap_err(), 2);
        assert_eq!(rule_from_form(1, "x", 0, 0, 3, "22", "").unwrap_err(), 4);
        let r = rule_from_form(7, "Game", 1, 1, 1, "27015-27030", "10.0.0.0/8").unwrap();
        assert_eq!((r.id, r.direction, r.action, r.protocol), (7, RuleDirection::Outbound, RuleAction::Drop, RuleProtocol::Udp));
        assert_eq!(r.port, "27015-27030");
    }
}
