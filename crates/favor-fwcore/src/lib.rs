//! Shared modern `nftables` Firewall Engine for FavorOS.
//!
//! Used both by the standalone «Брандмауэр FavorOS» GUI application (`favor-fwcore`),
//! `favor-shell` («Настройки системы → Удалённое управление»), and `favor-init` at boot.

pub mod engine;

pub use engine::{
    apply_error_prefix, apply_firewall_config, check_nft_syntax, generate_nft_script, list_listening_ports,
    probe_firewall_runtime, sync_remote_service_firewall, validate_cidr_spec, validate_port_spec,
    DefaultPolicy, FirewallApplyResult, FirewallConfig, FirewallProfile, FirewallRule,
    FirewallRuntimeStatus, ListeningPort, RuleAction, RuleDirection, RuleProtocol,
};
