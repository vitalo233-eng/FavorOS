//! Shared modern `nftables` Firewall Engine for WiLi OS.
//!
//! Used both by the standalone «Брандмауэр WiLi OS» GUI application (`winos-firewall`),
//! `winos-shell` («Настройки системы → Удалённое управление»), and `winos-init` at boot.

pub mod engine;

pub use engine::{
    apply_firewall_config, check_nft_syntax, generate_nft_script, list_listening_ports,
    probe_firewall_runtime, sync_remote_service_firewall, validate_cidr_spec, validate_port_spec,
    DefaultPolicy, FirewallApplyResult, FirewallConfig, FirewallProfile, FirewallRule,
    FirewallRuntimeStatus, ListeningPort, RuleAction, RuleDirection, RuleProtocol,
};
