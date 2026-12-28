//! Network page → wired address, DNS servers and proxy (stored in `favor.toml [network]`,
//! applied by `favor_sys::netconfig`; the compositor passes the proxy to new apps).

use crate::SettingsWindow;
use slint::{ComponentHandle, SharedString};
use favor_sys::netconfig;

fn load(ui: &SettingsWindow) {
    let n = favor_config::Settings::load(&favor_config::favor_root()).network;
    ui.set_net_manual(n.wired_manual);
    ui.set_net_address(n.wired_address.as_str().into());
    ui.set_net_gateway(n.wired_gateway.as_str().into());
    ui.set_net_dns_auto(n.dns_servers.is_empty());
    ui.set_net_dns(n.dns_servers.join(", ").into());
    ui.set_proxy_manual(n.proxy_manual);
    ui.set_proxy_http(n.proxy_http.as_str().into());
    ui.set_proxy_https(n.proxy_https.as_str().into());
    ui.set_proxy_socks(n.proxy_socks.as_str().into());
    ui.set_proxy_ignore(n.proxy_ignore.as_str().into());
    if let Some(iface) = netconfig::wired_iface() {
        let (addr, gw) = netconfig::current(&iface);
        ui.set_wired_iface(iface.as_str().into());
        let mut cur = iface.clone();
        if !addr.is_empty() {
            cur = format!("{cur} · {addr}");
        }
        if !gw.is_empty() {
            cur = format!("{cur} · {} {gw}", ui.get_t_gateway());
        }
        ui.set_wired_current(cur.into());
    }
}

fn form(ui: &SettingsWindow) -> favor_config::Network {
    let split = |s: SharedString| s.split([',', ' ', ';']).map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect::<Vec<_>>();
    favor_config::Network {
        wired_manual: ui.get_net_manual(),
        wired_address: ui.get_net_address().trim().to_string(),
        wired_gateway: ui.get_net_gateway().trim().to_string(),
        dns_servers: if ui.get_net_dns_auto() { Vec::new() } else { split(ui.get_net_dns()) },
        proxy_manual: ui.get_proxy_manual(),
        proxy_http: ui.get_proxy_http().trim().to_string(),
        proxy_https: ui.get_proxy_https().trim().to_string(),
        proxy_socks: ui.get_proxy_socks().trim().to_string(),
        proxy_ignore: ui.get_proxy_ignore().trim().to_string(),
        wifi_country: String::new(),
    }
}

pub fn wire(ui: &SettingsWindow) {
    load(ui);
    let weak = ui.as_weak();
    ui.on_net_apply(move || {
        let Some(ui) = weak.upgrade() else { return };
        let n = form(&ui);
        if let Err(field) = netconfig::validate(&n) {
            let msg = match field {
                "address" => ui.get_t_bad_address(),
                "gateway" => ui.get_t_bad_gateway(),
                _ => ui.get_t_bad_dns(),
            };
            ui.set_net_message(msg);
            return;
        }
        let root = favor_config::favor_root();
        let mut s = favor_config::Settings::load(&root);
        s.network = favor_config::Network { wifi_country: s.network.wifi_country.clone(), ..n.clone() };
        if let Err(e) = s.save(&root) {
            ui.set_net_message(e.to_string().into());
            return;
        }
        ui.set_net_message(SharedString::new());
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let r = netconfig::apply(&root, &n);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                match r {
                    Ok(()) => ui.set_net_message(ui.get_t_net_applied()),
                    Err(e) => ui.set_net_message(e.into()),
                }
                load(&ui);
            });
        });
    });
}
