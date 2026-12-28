//! Services of distribution boxes: what FavorOS takes from them (favor-svc, favor-box).

/// Base-system services that must never run from a box: they would fight the host
/// (network, logins, logging, device management).
pub fn never_from_box(name: &str) -> bool {
    const PREFIX: [&str; 14] = [
        "systemd-", "getty", "serial-getty", "console-", "dbus", "NetworkManager", "ModemManager",
        "wpa_supplicant", "networkd", "network-manager", "udisks", "polkit", "accounts-daemon", "e2scrub",
    ];
    // Boot loader, drives of the host and their networks: the system's own business.
    const MORE: [&str; 16] = [
        "ufw", "apparmor", "snapd", "multipathd", "lxd", "cloud-", "firewalld", "iptables", "grub", "nvme", "nvmf", "lvm2", "mdadm",
        "mdmonitor", "iscsi", "open-iscsi",
    ];
    PREFIX.iter().chain(MORE.iter()).any(|p| name.starts_with(p))
        || matches!(name, "rsyslog" | "syslog" | "apport" | "unattended-upgrades" | "fstrim" | "plymouth" | "nftables" | "auditd")
}
