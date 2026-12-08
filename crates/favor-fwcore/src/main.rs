//! Standalone Firewall GUI Application («Брандмауэр FavorOS») backed by Linux `nftables`.
//!
//! Launches as an independent Wayland application window on `favor-dwm` (or on host Linux)
//! providing real-time management of `table inet favor_fw`: security profiles, custom rules,
//! active listening ports inspector, kernel `[FavorOS-FW]` log viewer, and live `nft` ruleset.

use iced::widget::{
    button, column, container, row, scrollable, svg, text, text_input, toggler,
};
use iced::{
    clipboard, time, Alignment, Background, Border, Color, Element, Length, Padding, Subscription,
    Task, Theme,
};
use std::path::PathBuf;
use std::time::Duration;
use favor_fwcore::{
    apply_firewall_config, check_nft_syntax, generate_nft_script, probe_firewall_runtime,
    validate_cidr_spec, validate_port_spec, DefaultPolicy, FirewallConfig, FirewallProfile,
    FirewallRule, FirewallRuntimeStatus, RuleAction, RuleDirection, RuleProtocol,
};
use favor_sysroot::WinSysroot;

fn main() -> iced::Result {
    let standalone = std::env::var("FAVOR_DESKTOP_SESSION").as_deref() == Ok("1");
    iced::application(FirewallApp::boot, FirewallApp::update, FirewallApp::view)
        .title(|_: &FirewallApp| "Брандмауэр FavorOS".to_string())
        .theme(FirewallApp::theme)
        .subscription(FirewallApp::subscription)
        .decorations(!standalone)
        .window_size((1040.0, 680.0))
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Rules,
    Ports,
    LogsNft,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Overview, Tab::Rules, Tab::Ports, Tab::LogsNft];

    fn label(self) -> &'static str {
        match self {
            Tab::Overview => "Обзор и защита",
            Tab::Rules => "Правила (nftables)",
            Tab::Ports => "Открытые порты",
            Tab::LogsNft => "Журнал и nft",
        }
    }
}

#[derive(Debug, Clone)]
enum Message {
    SelectTab(Tab),
    ToggleTheme,
    RefreshRuntime,
    RuntimeRefreshed(FirewallRuntimeStatus),
    ToggleMasterEnabled(bool),
    SelectProfile(FirewallProfile),
    SetInboundPolicy(DefaultPolicy),
    SetOutboundPolicy(DefaultPolicy),
    ToggleIcmp(bool),
    ToggleLanDiscovery(bool),
    ToggleStealth(bool),
    ToggleSynGuard(bool),
    ToggleLogBlocked(bool),
    ApplyQuickPreset(&'static str, RuleProtocol, &'static str),
    RuleSearchChanged(String),
    ToggleRuleEnabled(u32),
    DeleteRule(u32),
    NewRuleNameChanged(String),
    NewRuleDirection(RuleDirection),
    NewRuleAction(RuleAction),
    NewRuleProtocol(RuleProtocol),
    NewRulePortChanged(String),
    NewRuleSourceChanged(String),
    AddRuleSubmit,
    QuickRuleForPort(u16, String, RuleAction),
    CheckSyntax,
    CopyNftScript,
    CloseApp,
}

struct FirewallApp {
    favor_root: PathBuf,
    dark_mode: bool,
    tab: Tab,
    config: FirewallConfig,
    runtime: FirewallRuntimeStatus,
    status_banner: Option<(bool, String)>,
    rule_search: String,
    // Add-rule form
    new_name: String,
    new_dir: RuleDirection,
    new_action: RuleAction,
    new_proto: RuleProtocol,
    new_port: String,
    new_source: String,
}

impl FirewallApp {
    fn boot() -> (Self, Task<Message>) {
        let favor_root = WinSysroot::default_root();
        let config = FirewallConfig::load(&favor_root);
        let runtime = probe_firewall_runtime();
        let dark_mode = std::fs::read_to_string(favor_root.join("system/favor-settings.toml"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.trim().strip_prefix("dark_mode = "))
                    .map(|v| v.trim() != "false")
            })
            .unwrap_or(true);
        let initial_tab = match std::env::var("FAVOR_INITIAL_VIEW")
            .unwrap_or_default()
            .as_str()
        {
            "rules" => Tab::Rules,
            "ports" => Tab::Ports,
            "nft" | "logs" => Tab::LogsNft,
            _ => Tab::Overview,
        };
        let app = Self {
            favor_root,
            dark_mode,
            tab: initial_tab,
            config,
            runtime,
            status_banner: None,
            rule_search: String::new(),
            new_name: String::new(),
            new_dir: RuleDirection::Inbound,
            new_action: RuleAction::Accept,
            new_proto: RuleProtocol::Tcp,
            new_port: String::new(),
            new_source: "any".to_string(),
        };
        (app, Task::none())
    }

    fn theme(&self) -> Theme {
        if self.dark_mode {
            Theme::Dark
        } else {
            Theme::Light
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        time::every(Duration::from_secs(5)).map(|_| Message::RefreshRuntime)
    }

    fn save_and_apply(&mut self) -> Task<Message> {
        match apply_firewall_config(&self.favor_root, &self.config) {
            Ok(res) => {
                self.status_banner = Some((true, res.message));
            }
            Err(err) => {
                self.status_banner = Some((false, err));
            }
        }
        Task::perform(async { probe_firewall_runtime() }, Message::RuntimeRefreshed)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SelectTab(t) => {
                self.tab = t;
                if matches!(t, Tab::Ports | Tab::LogsNft) {
                    return Task::perform(
                        async { probe_firewall_runtime() },
                        Message::RuntimeRefreshed,
                    );
                }
            }
            Message::ToggleTheme => {
                self.dark_mode = !self.dark_mode;
            }
            Message::RefreshRuntime => {
                return Task::perform(
                    async { probe_firewall_runtime() },
                    Message::RuntimeRefreshed,
                );
            }
            Message::RuntimeRefreshed(rt) => {
                self.runtime = rt;
            }
            Message::ToggleMasterEnabled(on) => {
                self.config.enabled = on;
                return self.save_and_apply();
            }
            Message::SelectProfile(prof) => {
                self.config.apply_profile(prof);
                return self.save_and_apply();
            }
            Message::SetInboundPolicy(pol) => {
                self.config.inbound_policy = pol;
                return self.save_and_apply();
            }
            Message::SetOutboundPolicy(pol) => {
                self.config.outbound_policy = pol;
                return self.save_and_apply();
            }
            Message::ToggleIcmp(on) => {
                self.config.allow_icmp = on;
                return self.save_and_apply();
            }
            Message::ToggleLanDiscovery(on) => {
                self.config.allow_lan_discovery = on;
                return self.save_and_apply();
            }
            Message::ToggleStealth(on) => {
                self.config.stealth_mode = on;
                if on {
                    self.config.allow_icmp = false;
                }
                return self.save_and_apply();
            }
            Message::ToggleSynGuard(on) => {
                self.config.syn_flood_protection = on;
                return self.save_and_apply();
            }
            Message::ToggleLogBlocked(on) => {
                self.config.log_blocked = on;
                return self.save_and_apply();
            }
            Message::ApplyQuickPreset(name, proto, port) => {
                if let Some(existing) = self
                    .config
                    .rules
                    .iter_mut()
                    .find(|r| r.port == port && r.protocol == proto && r.direction == RuleDirection::Inbound)
                {
                    existing.enabled = !existing.enabled;
                } else {
                    let id = self.config.next_rule_id();
                    self.config.rules.push(FirewallRule {
                        id,
                        enabled: true,
                        name: name.to_string(),
                        direction: RuleDirection::Inbound,
                        action: RuleAction::Accept,
                        protocol: proto,
                        port: port.to_string(),
                        source: "any".to_string(),
                        managed_service: None,
                    });
                }
                return self.save_and_apply();
            }
            Message::RuleSearchChanged(val) => {
                self.rule_search = val;
            }
            Message::ToggleRuleEnabled(id) => {
                if let Some(r) = self.config.rules.iter_mut().find(|r| r.id == id) {
                    r.enabled = !r.enabled;
                }
                return self.save_and_apply();
            }
            Message::DeleteRule(id) => {
                self.config.rules.retain(|r| r.id != id);
                return self.save_and_apply();
            }
            Message::NewRuleNameChanged(v) => self.new_name = v,
            Message::NewRuleDirection(d) => self.new_dir = d,
            Message::NewRuleAction(a) => self.new_action = a,
            Message::NewRuleProtocol(p) => self.new_proto = p,
            Message::NewRulePortChanged(v) => self.new_port = v,
            Message::NewRuleSourceChanged(v) => self.new_source = v,
            Message::AddRuleSubmit => {
                let port = match validate_port_spec(&self.new_port) {
                    Ok(p) => p,
                    Err(e) => {
                        self.status_banner = Some((false, e));
                        return Task::none();
                    }
                };
                let source = match validate_cidr_spec(&self.new_source) {
                    Ok(s) => s,
                    Err(e) => {
                        self.status_banner = Some((false, e));
                        return Task::none();
                    }
                };
                let name = if self.new_name.trim().is_empty() {
                    format!("{} {} {}", self.new_action.label_ru(), self.new_proto.label_ru(), port)
                } else {
                    self.new_name.trim().to_string()
                };
                let id = self.config.next_rule_id();
                self.config.rules.push(FirewallRule {
                    id,
                    enabled: true,
                    name,
                    direction: self.new_dir,
                    action: self.new_action,
                    protocol: self.new_proto,
                    port,
                    source,
                    managed_service: None,
                });
                self.new_name.clear();
                self.new_port.clear();
                self.new_source = "any".to_string();
                return self.save_and_apply();
            }
            Message::QuickRuleForPort(port, proto_str, action) => {
                let proto = if proto_str.eq_ignore_ascii_case("UDP") {
                    RuleProtocol::Udp
                } else {
                    RuleProtocol::Tcp
                };
                let port_s = port.to_string();
                if let Some(existing) = self
                    .config
                    .rules
                    .iter_mut()
                    .find(|r| r.port == port_s && r.protocol == proto && r.direction == RuleDirection::Inbound)
                {
                    existing.action = action;
                    existing.enabled = true;
                } else {
                    let id = self.config.next_rule_id();
                    self.config.rules.push(FirewallRule {
                        id,
                        enabled: true,
                        name: format!("Порт {port}/{proto_str}"),
                        direction: RuleDirection::Inbound,
                        action,
                        protocol: proto,
                        port: port_s,
                        source: "any".to_string(),
                        managed_service: None,
                    });
                }
                return self.save_and_apply();
            }
            Message::CheckSyntax => {
                if let Err(e) = self.config.save(&self.favor_root) {
                    self.status_banner = Some((false, e));
                } else {
                    let nft_path = FirewallConfig::nft_script_path(&self.favor_root);
                    match check_nft_syntax(&nft_path) {
                        Ok(msg) => self.status_banner = Some((true, msg)),
                        Err(err) => self.status_banner = Some((false, err)),
                    }
                }
            }
            Message::CopyNftScript => {
                let script = generate_nft_script(&self.config);
                self.status_banner = Some((true, "Скрипт nftables скопирован в буфер обмена.".to_string()));
                return clipboard::write(script);
            }
            Message::CloseApp => return iced::exit(),
        }
        Task::none()
    }

    fn palette(&self) -> FwPalette {
        FwPalette::new(self.dark_mode)
    }

    fn view(&self) -> Element<'_, Message> {
        let p = self.palette();

        let status_dot = if self.config.enabled { p.ok } else { p.danger };
        let status_text = if self.config.enabled {
            if self.runtime.kernel_table_active {
                "Защита активна • ядро nftables"
            } else {
                "Защита включена • nftables"
            }
        } else {
            "Брандмауэр отключён"
        };

        // Top Header Bar
        let header = container(
            row![
                shield_logo(34.0, self.config.enabled),
                column![
                    text("Брандмауэр FavorOS").size(16.5).color(p.text_primary),
                    row![
                        container(text(""))
                            .width(8)
                            .height(8)
                            .style(move |_| container::Style {
                                background: Some(Background::Color(status_dot)),
                                border: Border {
                                    radius: 999.0.into(),
                                    ..Default::default()
                                },
                                ..Default::default()
                            }),
                        text(status_text).size(11.5).color(p.text_secondary),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                ]
                .spacing(2)
                .width(Length::Fill),
                row![
                    text(if self.config.enabled { "Вкл" } else { "Выкл" })
                        .size(12)
                        .color(p.text_secondary),
                    toggler(self.config.enabled)
                        .on_toggle(Message::ToggleMasterEnabled)
                        .size(20.0),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                button(text("Обновить").size(12).color(p.text_primary))
                    .padding([6, 12])
                    .style(pill_btn(p, false))
                    .on_press(Message::RefreshRuntime),
                button(text(if self.dark_mode { "Светлая" } else { "Тёмная" }).size(12).color(p.text_primary))
                    .padding([6, 12])
                    .style(pill_btn(p, false))
                    .on_press(Message::ToggleTheme),
                button(text("Закрыть").size(12).color(p.text_secondary))
                    .padding([6, 12])
                    .style(pill_btn(p, false))
                    .on_press(Message::CloseApp),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .padding([12, 18]),
        )
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(p.header_bg)),
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        });

        // Navigation Sidebar
        let mut nav_col = column![
            text("РАЗДЕЛЫ").size(10.5).color(p.text_muted),
        ]
        .spacing(6);
        for t in Tab::ALL {
            let active = self.tab == t;
            nav_col = nav_col.push(
                button(
                    row![
                        text(t.label())
                            .size(13)
                            .color(if active { Color::WHITE } else { p.text_primary }),
                    ]
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([10, 12])
                .style(nav_btn(p, active))
                .on_press(Message::SelectTab(t)),
            );
        }

        let enabled_rules = self.config.rules.iter().filter(|r| r.enabled).count();
        let sidebar_stats = container(
            column![
                text("СВОДКА ЯДРА").size(10.5).color(p.text_muted),
                kv_mini(p, "Движок", "nftables (inet)"),
                kv_mini(p, "Профиль", self.config.profile.label_ru()),
                kv_mini(p, "Активных правил", &enabled_rules.to_string()),
                kv_mini(p, "Слушающих портов", &self.runtime.listening_ports.len().to_string()),
                kv_mini(p, "Принято пакетов", &self.runtime.packets_accepted.to_string()),
                kv_mini(p, "Отброшено", &self.runtime.packets_dropped.to_string()),
            ]
            .spacing(6)
            .padding(12),
        )
        .width(Length::Fill)
        .style(card_box(p));

        let sidebar = container(
            column![
                nav_col,
                container(text("")).height(Length::Fill),
                sidebar_stats,
            ]
            .spacing(12)
            .padding(14),
        )
        .width(Length::Fixed(232.0))
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(p.sidebar_bg)),
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        });

        let mut content_col = column![].spacing(14).width(Length::Fill);

        if let Some((ok, ref msg)) = self.status_banner {
            let accent = if ok { p.ok } else { p.danger };
            content_col = content_col.push(
                container(
                    row![
                        container(text(""))
                            .width(8)
                            .height(8)
                            .style(move |_| container::Style {
                                background: Some(Background::Color(accent)),
                                border: Border {
                                    radius: 999.0.into(),
                                    ..Default::default()
                                },
                                ..Default::default()
                            }),
                        text(msg).size(12).color(p.text_primary),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center)
                    .padding([10, 14]),
                )
                .width(Length::Fill)
                .style(card_box(p)),
            );
        }

        let body: Element<'_, Message> = match self.tab {
            Tab::Overview => self.view_overview(p),
            Tab::Rules => self.view_rules(p),
            Tab::Ports => self.view_ports(p),
            Tab::LogsNft => self.view_logs_nft(p),
        };
        content_col = content_col.push(body);

        let right = scrollable(
            container(content_col).padding(Padding {
                top: 18.0,
                right: 22.0,
                bottom: 22.0,
                left: 20.0,
            }),
        )
        .width(Length::Fill)
        .height(Length::Fill);

        container(
            column![
                header,
                row![sidebar, right]
                    .width(Length::Fill)
                    .height(Length::Fill),
            ]
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(p.bg)),
            ..Default::default()
        })
        .into()
    }

    fn view_overview(&self, p: FwPalette) -> Element<'_, Message> {
        let nft_ver = if self.runtime.nft_version.is_empty() {
            "nftables (встроен в Linux 7.3.8)".to_string()
        } else {
            self.runtime.nft_version.clone()
        };

        let hero = container(
            row![
                shield_logo(52.0, self.config.enabled),
                column![
                    text(if self.config.enabled {
                        "Сетевая защита FavorOS активна"
                    } else {
                        "Сетевая защита отключена"
                    })
                    .size(18)
                    .color(p.text_primary),
                    text(format!(
                        "{nft_ver} • Dual-Stack IPv4/IPv6 (table inet favor_fw) • Stateful conntrack"
                    ))
                    .size(12)
                    .color(p.text_secondary),
                    text(format!(
                        "Входящие: {}  •  Исходящие: {}",
                        self.config.inbound_policy.label_ru(),
                        self.config.outbound_policy.label_ru()
                    ))
                    .size(11.5)
                    .color(p.text_muted),
                ]
                .spacing(4)
                .width(Length::Fill),
                if self.config.enabled {
                    button(text("Отключить защиту").size(12.5).color(Color::WHITE))
                        .padding([9, 16])
                        .style(danger_btn(p))
                        .on_press(Message::ToggleMasterEnabled(false))
                } else {
                    button(text("Включить защиту").size(12.5).color(Color::WHITE))
                        .padding([9, 16])
                        .style(accent_btn(p))
                        .on_press(Message::ToggleMasterEnabled(true))
                },
            ]
            .spacing(16)
            .align_y(Alignment::Center)
            .padding(18),
        )
        .width(Length::Fill)
        .style(card_box(p));

        // 3 Profile Cards
        let mut prof_row = row![].spacing(10).width(Length::Fill);
        for prof in FirewallProfile::ALL {
            let active = self.config.profile == prof;
            prof_row = prof_row.push(
                button(
                    column![
                        text(prof.label_ru())
                            .size(13.5)
                            .color(if active { Color::WHITE } else { p.text_primary }),
                        text(prof.desc_ru()).size(11).color(if active {
                            Color::from_rgba(1.0, 1.0, 1.0, 0.85)
                        } else {
                            p.text_muted
                        }),
                    ]
                    .spacing(5)
                    .padding(12),
                )
                .width(Length::Fill)
                .style(profile_btn(p, active))
                .on_press(Message::SelectProfile(prof)),
            );
        }

        let profiles_card = container(
            column![
                text("Профиль безопасности").size(14).color(p.text_primary),
                prof_row,
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_box(p));

        // Default Policies + Advanced Protection Toggles
        let mut in_row = row![].spacing(6);
        for pol in DefaultPolicy::ALL {
            let active = self.config.inbound_policy == pol;
            in_row = in_row.push(
                button(text(pol.label_ru()).size(11.5).color(if active {
                    Color::WHITE
                } else {
                    p.text_primary
                }))
                .padding([6, 10])
                .style(pill_btn(p, active))
                .on_press(Message::SetInboundPolicy(pol)),
            );
        }

        let mut out_row = row![].spacing(6);
        for pol in DefaultPolicy::ALL {
            let active = self.config.outbound_policy == pol;
            out_row = out_row.push(
                button(text(pol.label_ru()).size(11.5).color(if active {
                    Color::WHITE
                } else {
                    p.text_primary
                }))
                .padding([6, 10])
                .style(pill_btn(p, active))
                .on_press(Message::SetOutboundPolicy(pol)),
            );
        }

        let toggles_card = container(
            column![
                text("Политики по умолчанию и модули защиты")
                    .size(14)
                    .color(p.text_primary),
                row![
                    text("Входящий трафик по умолчанию")
                        .size(12.5)
                        .color(p.text_secondary)
                        .width(Length::Fill),
                    in_row,
                ]
                .align_y(Alignment::Center),
                row![
                    text("Исходящий трафик по умолчанию")
                        .size(12.5)
                        .color(p.text_secondary)
                        .width(Length::Fill),
                    out_row,
                ]
                .align_y(Alignment::Center),
                toggle_row(
                    p,
                    "Защита от SYN-flood и сканирования портов",
                    "Ограничивает скорость новых TCP SYN-пакетов (80/сек) на уровне ядра",
                    self.config.syn_flood_protection,
                    Message::ToggleSynGuard,
                ),
                toggle_row(
                    p,
                    "Скрытый режим (Stealth Mode)",
                    "Не отвечает на ICMP ping и отбрасывает закрытые порты без ответа",
                    self.config.stealth_mode,
                    Message::ToggleStealth,
                ),
                toggle_row(
                    p,
                    "Разрешать ICMP Ping (IPv4 / IPv6)",
                    "Позволяет проверять доступность ПК в локальной сети (отключается в Stealth)",
                    self.config.allow_icmp && !self.config.stealth_mode,
                    Message::ToggleIcmp,
                ),
                toggle_row(
                    p,
                    "Обнаружение устройств в LAN (mDNS 5353/UDP)",
                    "Для сетевых принтеров, локальных имён .local и домашней сети",
                    self.config.allow_lan_discovery && !self.config.stealth_mode,
                    Message::ToggleLanDiscovery,
                ),
                toggle_row(
                    p,
                    "Журналирование заблокированных пакетов ([FavorOS-FW])",
                    "Пишет отброшенные подключения в журнал ядра с защитой от флуда",
                    self.config.log_blocked,
                    Message::ToggleLogBlocked,
                ),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_box(p));

        // Quick one-click service ports
        let presets: &[(&str, RuleProtocol, &str)] = &[
            ("SSH (22)", RuleProtocol::Tcp, "22"),
            ("RDP (3389)", RuleProtocol::Tcp, "3389"),
            ("VNC (5900)", RuleProtocol::Tcp, "5900"),
            ("HTTP/HTTPS (80,443)", RuleProtocol::Tcp, "80,443"),
            ("SMB / Общие папки (445)", RuleProtocol::Tcp, "445"),
            ("Игры LAN / KDE Connect", RuleProtocol::TcpUdp, "1714-1764"),
        ];
        let mut preset_row = row![].spacing(8);
        for &(label, proto, port) in presets {
            let is_open = self.config.rules.iter().any(|r| {
                r.enabled
                    && r.direction == RuleDirection::Inbound
                    && r.action == RuleAction::Accept
                    && r.port == port
                    && r.protocol == proto
            });
            preset_row = preset_row.push(
                button(
                    text(if is_open {
                        format!("✓ {label}")
                    } else {
                        label.to_string()
                    })
                    .size(11.5)
                    .color(if is_open { Color::WHITE } else { p.text_primary }),
                )
                .padding([7, 11])
                .style(pill_btn(p, is_open))
                .on_press(Message::ApplyQuickPreset(label, proto, port)),
            );
        }

        let quick_card = container(
            column![
                text("Быстрое открытие популярных служб (входящие)")
                    .size(14)
                    .color(p.text_primary),
                scrollable(preset_row).direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::default(),
                )),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_box(p));

        column![hero, profiles_card, toggles_card, quick_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_rules(&self, p: FwPalette) -> Element<'_, Message> {
        // Add new rule card
        let dir_btns = row![
            button(text("Входящий").size(11.5).color(if self.new_dir == RuleDirection::Inbound { Color::WHITE } else { p.text_primary }))
                .padding([6, 10])
                .style(pill_btn(p, self.new_dir == RuleDirection::Inbound))
                .on_press(Message::NewRuleDirection(RuleDirection::Inbound)),
            button(text("Исходящий").size(11.5).color(if self.new_dir == RuleDirection::Outbound { Color::WHITE } else { p.text_primary }))
                .padding([6, 10])
                .style(pill_btn(p, self.new_dir == RuleDirection::Outbound))
                .on_press(Message::NewRuleDirection(RuleDirection::Outbound)),
        ]
        .spacing(6);

        let act_btns = row![
            button(text("Разрешить").size(11.5).color(if self.new_action == RuleAction::Accept { Color::WHITE } else { p.text_primary }))
                .padding([6, 10])
                .style(pill_btn(p, self.new_action == RuleAction::Accept))
                .on_press(Message::NewRuleAction(RuleAction::Accept)),
            button(text("Заблокировать").size(11.5).color(if self.new_action == RuleAction::Drop { Color::WHITE } else { p.text_primary }))
                .padding([6, 10])
                .style(pill_btn(p, self.new_action == RuleAction::Drop))
                .on_press(Message::NewRuleAction(RuleAction::Drop)),
            button(text("Отклонить").size(11.5).color(if self.new_action == RuleAction::Reject { Color::WHITE } else { p.text_primary }))
                .padding([6, 10])
                .style(pill_btn(p, self.new_action == RuleAction::Reject))
                .on_press(Message::NewRuleAction(RuleAction::Reject)),
        ]
        .spacing(6);

        let mut proto_btns = row![].spacing(6);
        for pr in RuleProtocol::ALL {
            let active = self.new_proto == pr;
            proto_btns = proto_btns.push(
                button(text(pr.label_ru()).size(11.5).color(if active { Color::WHITE } else { p.text_primary }))
                    .padding([6, 10])
                    .style(pill_btn(p, active))
                    .on_press(Message::NewRuleProtocol(pr)),
            );
        }

        let add_card = container(
            column![
                text("Добавить новое правило nftables")
                    .size(14)
                    .color(p.text_primary),
                row![
                    text_input("Название (например: Веб-сервер)", &self.new_name)
                        .on_input(Message::NewRuleNameChanged)
                        .padding([7, 10])
                        .size(12.5)
                        .width(Length::FillPortion(3)),
                    text_input("Порт (22, 80,443, 5900-5910, any)", &self.new_port)
                        .on_input(Message::NewRulePortChanged)
                        .padding([7, 10])
                        .size(12.5)
                        .width(Length::FillPortion(2)),
                    text_input("IP/CIDR (any или 192.168.1.0/24)", &self.new_source)
                        .on_input(Message::NewRuleSourceChanged)
                        .on_submit(Message::AddRuleSubmit)
                        .padding([7, 10])
                        .size(12.5)
                        .width(Length::FillPortion(2)),
                ]
                .spacing(8),
                row![
                    text("Направление:").size(11.5).color(p.text_muted),
                    dir_btns,
                    container(text("")).width(Length::Fixed(10.0)),
                    text("Действие:").size(11.5).color(p.text_muted),
                    act_btns,
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                row![
                    text("Протокол:").size(11.5).color(p.text_muted),
                    proto_btns,
                    container(text("")).width(Length::Fill),
                    button(text("Добавить правило").size(12).color(Color::WHITE))
                        .padding([7, 16])
                        .style(accent_btn(p))
                        .on_press(Message::AddRuleSubmit),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_box(p));

        // Filter + Rules List
        let q = self.rule_search.trim().to_ascii_lowercase();
        let mut list_col = column![
            row![
                text(format!("Настроенные правила ({})", self.config.rules.len()))
                    .size(14)
                    .color(p.text_primary)
                    .width(Length::Fill),
                text_input("Поиск по имени или порту…", &self.rule_search)
                    .on_input(Message::RuleSearchChanged)
                    .padding([6, 10])
                    .size(12)
                    .width(Length::Fixed(240.0)),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(8);

        for r in &self.config.rules {
            if !q.is_empty()
                && !r.name.to_ascii_lowercase().contains(&q)
                && !r.port.to_ascii_lowercase().contains(&q)
                && !r.source.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            let badge_col = match r.action {
                RuleAction::Accept => p.ok,
                RuleAction::Drop => p.danger,
                RuleAction::Reject => p.warn,
            };
            let svc_note = match &r.managed_service {
                Some(s) => format!(" • авто-служба ({})", s.to_uppercase()),
                None => String::new(),
            };
            let rule_id = r.id;
            list_col = list_col.push(
                container(
                    row![
                        toggler(r.enabled)
                            .on_toggle(move |_| Message::ToggleRuleEnabled(rule_id))
                            .size(18.0),
                        container(text(r.action.label_ru()).size(11).color(Color::WHITE))
                            .padding([4, 9])
                            .style(move |_| container::Style {
                                background: Some(Background::Color(badge_col)),
                                border: Border {
                                    radius: 999.0.into(),
                                    ..Default::default()
                                },
                                ..Default::default()
                            }),
                        column![
                            text(&r.name).size(13).color(p.text_primary),
                            text(format!(
                                "{} • {} • порт: {} • адрес: {}{svc_note}",
                                r.direction.label_ru(),
                                r.protocol.label_ru(),
                                r.port,
                                r.source
                            ))
                            .size(11)
                            .color(p.text_muted),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        button(text("Удалить").size(11.5).color(p.danger))
                            .padding([5, 10])
                            .style(pill_btn(p, false))
                            .on_press(Message::DeleteRule(rule_id)),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .padding([10, 12]),
                )
                .width(Length::Fill)
                .style(row_box(p)),
            );
        }

        let rules_card = container(list_col.padding(16))
            .width(Length::Fill)
            .style(card_box(p));

        column![add_card, rules_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_ports(&self, p: FwPalette) -> Element<'_, Message> {
        let mut col = column![
            row![
                column![
                    text(format!(
                        "Активные слушающие порты ({})",
                        self.runtime.listening_ports.len()
                    ))
                    .size(14.5)
                    .color(p.text_primary),
                    text("Данные в реальном времени из /proc/net/tcp, tcp6 и udp")
                        .size(11.5)
                        .color(p.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
                button(text("Сканировать снова").size(12).color(Color::WHITE))
                    .padding([7, 14])
                    .style(accent_btn(p))
                    .on_press(Message::RefreshRuntime),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(8);

        if self.runtime.listening_ports.is_empty() {
            col = col.push(
                text("Нет открытых слушающих сокетов.")
                    .size(12.5)
                    .color(p.text_muted),
            );
        } else {
            for lp in &self.runtime.listening_ports {
                let port = lp.port;
                let proto = lp.proto.clone();
                let proto_b = lp.proto.clone();
                let is_local = lp.bind_addr.starts_with("127.") || lp.bind_addr == "::1";
                let scope = if is_local {
                    "Только локально"
                } else {
                    "Доступен по сети"
                };
                col = col.push(
                    container(
                        row![
                            container(text(format!("{}:{}", lp.proto, lp.port)).size(12).color(p.accent))
                                .width(Length::Fixed(110.0)),
                            column![
                                text(&lp.process).size(12.5).color(p.text_primary),
                                text(format!("Адрес: {} • {scope}", lp.bind_addr))
                                    .size(11)
                                    .color(p.text_muted),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                            button(text("Разрешить").size(11.5).color(Color::WHITE))
                                .padding([5, 10])
                                .style(accent_btn(p))
                                .on_press(Message::QuickRuleForPort(port, proto, RuleAction::Accept)),
                            button(text("Блок").size(11.5).color(p.danger))
                                .padding([5, 10])
                                .style(pill_btn(p, false))
                                .on_press(Message::QuickRuleForPort(port, proto_b, RuleAction::Drop)),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center)
                        .padding([9, 12]),
                    )
                    .width(Length::Fill)
                    .style(row_box(p)),
                );
            }
        }

        container(col.padding(16))
            .width(Length::Fill)
            .style(card_box(p))
            .into()
    }

    fn view_logs_nft(&self, p: FwPalette) -> Element<'_, Message> {
        let mut logs_col = column![
            text("Журнал заблокированных пакетов ядра ([FavorOS-FW])")
                .size(14)
                .color(p.text_primary),
        ]
        .spacing(6);

        if self.runtime.recent_logs.is_empty() {
            logs_col = logs_col.push(
                text("Заблокированных событий [FavorOS-FW] пока нет (или dmesg ограничен на хосте).")
                    .size(12)
                    .color(p.text_muted),
            );
        } else {
            for line in &self.runtime.recent_logs {
                logs_col = logs_col.push(text(line).size(11).color(p.text_secondary));
            }
        }

        let logs_card = container(logs_col.padding(16))
            .width(Length::Fill)
            .style(card_box(p));

        let nft_script = generate_nft_script(&self.config);
        let nft_card = container(
            column![
                row![
                    column![
                        text("Активная конфигурация nftables (favor-firewall.nft)")
                            .size(14)
                            .color(p.text_primary),
                        text(
                            FirewallConfig::nft_script_path(&self.favor_root)
                                .display()
                                .to_string()
                        )
                        .size(11)
                        .color(p.text_muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(text("Проверить синтаксис (nft -c)").size(11.5).color(p.text_primary))
                        .padding([6, 12])
                        .style(pill_btn(p, false))
                        .on_press(Message::CheckSyntax),
                    button(text("Копировать").size(11.5).color(Color::WHITE))
                        .padding([6, 12])
                        .style(accent_btn(p))
                        .on_press(Message::CopyNftScript),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                container(text(nft_script).size(11.5).color(p.text_secondary))
                    .width(Length::Fill)
                    .padding(12)
                    .style(row_box(p)),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_box(p));

        column![logs_card, nft_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }
}

#[derive(Clone, Copy)]
struct FwPalette {
    bg: Color,
    header_bg: Color,
    sidebar_bg: Color,
    card_bg: Color,
    row_bg: Color,
    border: Color,
    text_primary: Color,
    text_secondary: Color,
    text_muted: Color,
    accent: Color,
    ok: Color,
    warn: Color,
    danger: Color,
}

impl FwPalette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                bg: Color::from_rgb8(13, 18, 30),
                header_bg: Color::from_rgb8(18, 25, 41),
                sidebar_bg: Color::from_rgb8(16, 22, 36),
                card_bg: Color::from_rgb8(22, 31, 49),
                row_bg: Color::from_rgb8(17, 24, 39),
                border: Color::from_rgba8(148, 163, 184, 0.18),
                text_primary: Color::from_rgb8(241, 245, 249),
                text_secondary: Color::from_rgb8(203, 213, 225),
                text_muted: Color::from_rgb8(148, 163, 184),
                accent: Color::from_rgb8(14, 165, 233),
                ok: Color::from_rgb8(16, 185, 129),
                warn: Color::from_rgb8(245, 158, 11),
                danger: Color::from_rgb8(239, 68, 68),
            }
        } else {
            Self {
                bg: Color::from_rgb8(241, 245, 249),
                header_bg: Color::from_rgb8(255, 255, 255),
                sidebar_bg: Color::from_rgb8(248, 250, 252),
                card_bg: Color::from_rgb8(255, 255, 255),
                row_bg: Color::from_rgb8(248, 250, 252),
                border: Color::from_rgba8(15, 23, 42, 0.12),
                text_primary: Color::from_rgb8(15, 23, 42),
                text_secondary: Color::from_rgb8(51, 65, 85),
                text_muted: Color::from_rgb8(100, 116, 139),
                accent: Color::from_rgb8(2, 132, 199),
                ok: Color::from_rgb8(5, 150, 105),
                warn: Color::from_rgb8(217, 119, 6),
                danger: Color::from_rgb8(220, 38, 38),
            }
        }
    }
}

fn card_box(p: FwPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.card_bg)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 14.0.into(),
        },
        ..Default::default()
    }
}

fn row_box(p: FwPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.row_bg)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

fn accent_btn(p: FwPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => Color::from_rgb(
                (p.accent.r + 0.08).min(1.0),
                (p.accent.g + 0.08).min(1.0),
                (p.accent.b + 0.08).min(1.0),
            ),
            _ => p.accent,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: Color::WHITE,
            border: Border {
                radius: 9.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

fn danger_btn(p: FwPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => Color::from_rgb(
                (p.danger.r + 0.08).min(1.0),
                (p.danger.g + 0.04).min(1.0),
                (p.danger.b + 0.04).min(1.0),
            ),
            _ => p.danger,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: Color::WHITE,
            border: Border {
                radius: 9.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

fn pill_btn(p: FwPalette, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if active {
            p.accent
        } else if matches!(status, button::Status::Hovered) {
            p.border
        } else {
            p.row_bg
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active { Color::WHITE } else { p.text_primary },
            border: Border {
                color: if active { p.accent } else { p.border },
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

fn nav_btn(p: FwPalette, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if active {
            p.accent
        } else if matches!(status, button::Status::Hovered) {
            p.card_bg
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active { Color::WHITE } else { p.text_primary },
            border: Border {
                radius: 10.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

fn profile_btn(p: FwPalette, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if active {
            p.accent
        } else if matches!(status, button::Status::Hovered) {
            p.card_bg
        } else {
            p.row_bg
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active { Color::WHITE } else { p.text_primary },
            border: Border {
                color: if active { p.accent } else { p.border },
                width: if active { 1.5 } else { 1.0 },
                radius: 12.0.into(),
            },
            ..Default::default()
        }
    }
}

fn kv_mini<'a>(p: FwPalette, k: &'a str, v: impl Into<String>) -> Element<'a, Message> {
    row![
        text(k).size(11).color(p.text_muted).width(Length::Fill),
        text(v.into()).size(11.5).color(p.text_primary),
    ]
    .align_y(Alignment::Center)
    .into()
}

fn toggle_row<'a>(
    p: FwPalette,
    title: &'a str,
    subtitle: &'a str,
    value: bool,
    on_toggle: impl Fn(bool) -> Message + 'a,
) -> Element<'a, Message> {
    row![
        column![
            text(title).size(12.5).color(p.text_primary),
            text(subtitle).size(11).color(p.text_muted),
        ]
        .spacing(2)
        .width(Length::Fill),
        toggler(value).on_toggle(on_toggle).size(20.0),
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}

fn shield_logo<'a>(size: f32, active: bool) -> svg::Svg<'a> {
    const ACTIVE_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#10B981"/><stop offset="100%" stop-color="#0284C7"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <path d="M32 12 L48 18 V32 C48 42.5 41 49.5 32 53 C23 49.5 16 42.5 16 32 V18 Z" fill="#FFFFFF" fill-opacity="0.95"/>
  <path d="M24 32 L30 38 L41 25" fill="none" stroke="#059669" stroke-width="4.2" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;
    const OFF_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#64748B"/><stop offset="100%" stop-color="#334155"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <path d="M32 12 L48 18 V32 C48 42.5 41 49.5 32 53 C23 49.5 16 42.5 16 32 V18 Z" fill="#FFFFFF" fill-opacity="0.90"/>
  <line x1="25" y1="26" x2="39" y2="40" stroke="#EF4444" stroke-width="4" stroke-linecap="round"/>
  <line x1="39" y1="26" x2="25" y2="40" stroke="#EF4444" stroke-width="4" stroke-linecap="round"/>
</svg>"##;
    svg(svg::Handle::from_memory(if active {
        ACTIVE_SVG
    } else {
        OFF_SVG
    }))
    .width(Length::Fixed(size))
    .height(Length::Fixed(size))
}
