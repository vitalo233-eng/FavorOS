//! Remote Access Controller («Удалённое управление») for FavorOS.
//!
//! Manages three native remote-access servers plus automatic `nftables` firewall rules
//! and launching the standalone «Брандмауэр FavorOS» GUI application:
//! 1. **SSH (`dropbear`)** — lightweight zero-systemd OpenSSH-compatible server on TCP 22 (configurable),
//!    supporting `/etc/shadow` password authentication and persistent Ed25519/RSA keys + `authorized_keys`.
//! 2. **RDP (`xrdp` + `libvnc.so` -> `favor-comp` `127.0.0.1:5901`)** — full Microsoft Remote Desktop
//!    Protocol (TLS 1.2/1.3, Fast-Path, Windows `mstsc.exe` / Remmina / FreeRDP) bridged directly to the
//!    live FavorOS Wayland/DRM desktop without X11!
//! 3. **VNC (native RFB 3.8 in `favor-comp` (crate favor-remote))** — pure-Rust live framebuffer streaming on TCP 5900
//!    with RFC 6143 DES authentication and optional view-only mode.

use favor_config::{i18n::pick, tr};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use favor_fwcore::{
    apply_firewall_config, list_listening_ports, sync_remote_service_firewall, FirewallConfig,
    RuleProtocol,
};

pub const SSH_PID_FILE: &str = "/run/favor-ssh.pid";
pub const RDP_PID_FILE: &str = "/run/favor-rdp.pid";
pub const RDP_INI_FILE: &str = "/run/favor-xrdp.ini";
pub const RDP_LOG_FILE: &str = "/run/favor-xrdp.log";
pub const RDP_BRIDGE_PORT: u16 = 5901;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAccessConfig {
    pub ssh_enabled: bool,
    pub ssh_port: u16,
    pub ssh_allow_password: bool,
    pub rdp_enabled: bool,
    pub rdp_port: u16,
    pub rdp_require_tls: bool,
    pub rdp_password: String,
    pub vnc_enabled: bool,
    pub vnc_port: u16,
    pub vnc_password: String,
    pub vnc_view_only: bool,
    pub auto_open_firewall: bool,
}

impl Default for RemoteAccessConfig {
    fn default() -> Self {
        Self {
            ssh_enabled: false,
            ssh_port: 22,
            ssh_allow_password: true,
            rdp_enabled: false,
            rdp_port: 3389,
            rdp_require_tls: true,
            rdp_password: String::new(),
            vnc_enabled: false,
            vnc_port: 5900,
            vnc_password: String::new(),
            vnc_view_only: false,
            auto_open_firewall: true,
        }
    }
}

impl RemoteAccessConfig {
    pub fn config_path(favor_root: &Path) -> PathBuf {
        favor_root.join("system").join("favor-remote.toml")
    }

    pub fn load(favor_root: &Path) -> Self {
        let mut cfg = Self::default();
        let Ok(raw) = fs::read_to_string(Self::config_path(favor_root)) else {
            return cfg;
        };
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            match key {
                "ssh_enabled" => cfg.ssh_enabled = val == "true",
                "ssh_port" => {
                    if let Ok(p) = val.parse::<u16>() {
                        if p > 0 {
                            cfg.ssh_port = p;
                        }
                    }
                }
                "ssh_allow_password" => cfg.ssh_allow_password = val != "false",
                "rdp_enabled" => cfg.rdp_enabled = val == "true",
                "rdp_port" => {
                    if let Ok(p) = val.parse::<u16>() {
                        if p > 0 {
                            cfg.rdp_port = p;
                        }
                    }
                }
                "rdp_require_tls" => cfg.rdp_require_tls = val != "false",
                "rdp_password" => cfg.rdp_password = val.to_string(),
                "vnc_enabled" => cfg.vnc_enabled = val == "true",
                "vnc_port" => {
                    if let Ok(p) = val.parse::<u16>() {
                        if p >= 1024 {
                            cfg.vnc_port = p;
                        }
                    }
                }
                "vnc_password" => cfg.vnc_password = val.to_string(),
                "vnc_view_only" => cfg.vnc_view_only = val == "true",
                "auto_open_firewall" => cfg.auto_open_firewall = val != "false",
                _ => {}
            }
        }
        cfg
    }

    pub fn save(&self, favor_root: &Path) -> Result<(), String> {
        let path = Self::config_path(favor_root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| tr!(
                    "Не удалось создать {}: {1}",
                    "Could not create {}: {1}",
                    "Не вдалося створити {}: {1}",
                    parent.display(), e
                ))?;
        }
        let clean_rdp_pw = sanitize_toml_value(&self.rdp_password);
        let clean_vnc_pw = sanitize_toml_value(&self.vnc_password);
        let body = format!(
            "# FavorOS Remote Access Configuration\n\
             ssh_enabled = {}\n\
             ssh_port = {}\n\
             ssh_allow_password = {}\n\
             rdp_enabled = {}\n\
             rdp_port = {}\n\
             rdp_require_tls = {}\n\
             rdp_password = \"{}\"\n\
             vnc_enabled = {}\n\
             vnc_port = {}\n\
             vnc_password = \"{}\"\n\
             vnc_view_only = {}\n\
             auto_open_firewall = {}\n",
            self.ssh_enabled,
            self.ssh_port,
            self.ssh_allow_password,
            self.rdp_enabled,
            self.rdp_port,
            self.rdp_require_tls,
            clean_rdp_pw,
            self.vnc_enabled,
            self.vnc_port,
            clean_vnc_pw,
            self.vnc_view_only,
            self.auto_open_firewall,
        );
        // Atomic replace: the compositor reloads this file live, and a half-written file read
        // as "everything off" tore down the RDP bridge while a client was connecting.
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, body)
            .and_then(|_| fs::rename(&tmp, &path))
            .map_err(|e| tr!(
                "Не удалось сохранить {}: {1}",
                "Could not save {}: {1}",
                "Не вдалося зберегти {}: {1}",
                path.display(), e
            ))
    }
}

fn sanitize_toml_value(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '"' && c != '\n' && c != '\r' && c != '\\')
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct RemoteRuntimeStatus {
    pub ssh_listening: bool,
    pub rdp_listening: bool,
    pub rdp_bridge_ready: bool,
    pub rdp_clients: usize,
    pub vnc_listening: bool,
    pub vnc_clients: usize,
    pub local_ips: Vec<String>,
    pub authorized_keys: Vec<String>,
    pub dropbear_installed: bool,
    pub xrdp_installed: bool,
    pub fw_enabled: bool,
    pub fw_profile_label: String,
    pub fw_active_rules: usize,
}

impl RemoteRuntimeStatus {
    pub fn primary_ip(&self) -> &str {
        self.local_ips
            .first()
            .map(String::as_str)
            .unwrap_or("127.0.0.1")
    }
}

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn find_binary(candidates: &[&'static str]) -> Option<&'static str> {
    candidates
        .iter()
        .copied()
        .find(|p| Path::new(p).is_file())
}

fn pid_matches_comm(pid: i32, expected_prefix: &str) -> bool {
    if pid <= 1 {
        return false;
    }
    let comm_path = format!("/proc/{pid}/comm");
    fs::read_to_string(comm_path)
        .map(|s| s.trim().starts_with(expected_prefix))
        .unwrap_or(false)
}

/// Starts `favor-remoted` (sign-in screen and per-user desktops for RDP / VNC viewers) unless
/// it runs already; it exits by itself once both RDP and VNC are off.
pub fn ensure_remote_session_manager() {
    let bin = "/usr/bin/favor-remoted";
    if !Path::new(bin).exists() || !is_root() {
        return;
    }
    if let Ok(raw) = fs::read_to_string("/run/favor-remoted.pid") {
        if raw.trim().parse::<i32>().is_ok_and(|pid| pid_matches_comm(pid, "favor-remoted")) {
            return;
        }
    }
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null()).stdout(Stdio::null());
    if let Ok(log) = OpenOptions::new().create(true).append(true).open("/var/log/favor-remoted.log") {
        cmd.stderr(Stdio::from(log));
    }
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid only, between fork and exec: the manager outlives Settings.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = cmd.spawn();
}

fn stop_pid_file(pid_file: &str, expected_comm: &str) {
    let Ok(raw) = fs::read_to_string(pid_file) else {
        return;
    };
    if let Ok(pid) = raw.trim().parse::<i32>() {
        if pid_matches_comm(pid, expected_comm) {
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            for _ in 0..10 {
                if !pid_matches_comm(pid, expected_comm) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            if pid_matches_comm(pid, expected_comm) {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }
    let _ = fs::remove_file(pid_file);
}

fn is_pid_file_alive(pid_file: &str, expected_comm: &str) -> bool {
    let Ok(raw) = fs::read_to_string(pid_file) else {
        return false;
    };
    raw.trim()
        .parse::<i32>()
        .map(|pid| pid_matches_comm(pid, expected_comm))
        .unwrap_or(false)
}

fn ensure_dropbear_host_keys(favor_root: &Path) -> Vec<PathBuf> {
    let key_dir = favor_root.join("system").join("ssh");
    let _ = fs::create_dir_all(&key_dir);
    let mut keys = Vec::new();
    let Some(keygen) = find_binary(&["/usr/bin/dropbearkey", "/usr/sbin/dropbearkey"]) else {
        return keys;
    };
    for (algo, filename) in [
        ("ed25519", "dropbear_ed25519_host_key"),
        ("rsa", "dropbear_rsa_host_key"),
    ] {
        let key_path = key_dir.join(filename);
        if !key_path.is_file() {
            let _ = Command::new(keygen)
                .args(["-t", algo, "-f"])
                .arg(&key_path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
        }
        if key_path.is_file() {
            keys.push(key_path);
        }
    }
    keys
}

/// Applies SSH (`dropbear`) configuration, restarts or stops the daemon, and syncs `nftables`.
pub fn apply_ssh_service(favor_root: &Path, cfg: &RemoteAccessConfig) -> Result<String, String> {
    cfg.save(favor_root)?;
    let mut fw_note = String::new();
    if cfg.auto_open_firewall {
        match sync_remote_service_firewall(
            favor_root,
            "ssh",
            "SSH-сервер (Удалённый терминал)",
            cfg.ssh_port,
            cfg.ssh_enabled,
        ) {
            Ok(_) => {
                fw_note = if cfg.ssh_enabled {
                    tr!(
                        " • порт {}/TCP открыт в брандмауэре",
                        " • port {}/TCP opened in the firewall",
                        " • порт {}/TCP відкрито в брандмауері",
                        cfg.ssh_port,
                    )
                } else {
                    pick(
                        " • правило SSH в брандмауэре отключено",
                        " • SSH firewall rule disabled",
                        " • правило SSH у брандмауері вимкнено",
                    ).to_string()
                };
            }
            Err(e) => {
                fw_note = tr!(" • брандмауэр: {0}", " • firewall: {0}", " • брандмауер: {0}", e);
            }
        }
    }

    stop_pid_file(SSH_PID_FILE, "dropbear");
    if !cfg.ssh_enabled {
        return Ok(tr!(
            "SSH-сервер остановлен{0}",
            "SSH server stopped{0}",
            "SSH-сервер зупинено{0}", fw_note
        ));
    }

    // Sync persistent authorized_keys into /root/.ssh/authorized_keys before starting dropbear
    let _ = sync_authorized_keys_to_root(favor_root);

    let Some(dropbear) = find_binary(&["/usr/sbin/dropbear", "/usr/bin/dropbear"]) else {
        return Ok(tr!(
            "SSH настроен на порт {} (демон dropbear запустится в среде FavorOS){1}",
            "SSH configured on port {} (the dropbear daemon will start in FavorOS){1}",
            "SSH налаштовано на порт {} (демон dropbear запуститься в середовищі FavorOS){1}",
            cfg.ssh_port, fw_note
        ));
    };
    if !is_root() {
        return Ok(tr!(
            "Настройки SSH (порт {}) сохранены (для живого запуска на хосте нужны права root){1}",
            "SSH settings (port {}) saved (starting it live on the host needs root){1}",
            "Налаштування SSH (порт {}) збережено (для живого запуску на хості потрібні права root){1}",
            cfg.ssh_port, fw_note
        ));
    }

    let _ = fs::create_dir_all("/etc/dropbear");
    let host_keys = ensure_dropbear_host_keys(favor_root);

    let mut cmd = Command::new(dropbear);
    cmd.args(["-E", "-p", &cfg.ssh_port.to_string(), "-P", SSH_PID_FILE]);
    if host_keys.is_empty() {
        cmd.arg("-R");
    } else {
        for k in &host_keys {
            cmd.arg("-r").arg(k);
        }
    }
    if !cfg.ssh_allow_password {
        cmd.arg("-s");
    }
    if let Ok(log) = OpenOptions::new()
        .create(true)
        .append(true)
        .open("/run/favor-ssh.log")
    {
        if let Ok(log_err) = log.try_clone() {
            cmd.stdout(Stdio::from(log));
            cmd.stderr(Stdio::from(log_err));
        }
    }
    let status = cmd
        .status()
        .map_err(|e| tr!(
            "Не удалось запустить dropbear: {0}",
            "Could not start dropbear: {0}",
            "Не вдалося запустити dropbear: {0}", e
        ))?;
    if !status.success() {
        return Err(tr!("dropbear завершился с ошибкой (код {}). Проверьте /run/favor-ssh.log", "dropbear exited with an error (code {}). Check /run/favor-ssh.log", "dropbear завершився з помилкою (код {}). Перевірте /run/favor-ssh.log", format!("{:?}", status.code())));
    }
    Ok(tr!(
        "SSH-сервер (Dropbear) запущен на порту {}{1}",
        "SSH server (Dropbear) running on port {}{1}",
        "SSH-сервер (Dropbear) запущено на порту {}{1}",
        cfg.ssh_port, fw_note
    ))
}

/// Generates a clean standalone `xrdp.ini` that bridges Microsoft RDP directly into
/// `favor-comp` native loopback VNC bridge (`127.0.0.1:5901`) via `libvnc.so`.
pub fn generate_xrdp_ini(cfg: &RemoteAccessConfig) -> String {
    let sec_layer = if cfg.rdp_require_tls {
        "tls"
    } else {
        "negotiate"
    };
    let has_pw = !cfg.rdp_password.is_empty();
    let autorun = if has_pw { "" } else { "FavorOS" };
    let pw_mode = if has_pw { "ask" } else { "" };

    format!(
        "[Globals]\n\
         ini_version=1\n\
         fork=true\n\
         port={}\n\
         tcp_nodelay=true\n\
         tcp_keepalive=true\n\
         security_layer={sec_layer}\n\
         crypt_level=high\n\
         certificate=/etc/xrdp/cert.pem\n\
         key_file=/etc/xrdp/key.pem\n\
         ssl_protocols=TLSv1.2, TLSv1.3\n\
         autorun={autorun}\n\
         allow_channels=true\n\
         allow_multimon=false\n\
         bitmap_cache=true\n\
         bitmap_compression=true\n\
         bulk_compression=true\n\
         max_bpp=32\n\
         new_cursors=true\n\
         use_fastpath=both\n\
         ls_title=FavorOS Remote Desktop\n\
         ls_top_window_bg_color=0b1220\n\
         ls_bg_color=f1f5f9\n\
         ls_width=360\n\
         ls_height=340\n\
         \n\
         [Logging]\n\
         LogFile=/run/favor-xrdp.log\n\
         LogLevel=INFO\n\
         EnableSyslog=false\n\
         \n\
         [Channels]\n\
         rdpdr=false\n\
         rdpsnd=true\n\
         drdynvc=true\n\
         cliprdr=true\n\
         rail=false\n\
         xrdpvr=false\n\
         \n\
         [FavorOS]\n\
         name=FavorOS Desktop\n\
         lib=libvnc.so\n\
         ip=127.0.0.1\n\
         port={RDP_BRIDGE_PORT}\n\
         username=na\n\
         password={pw_mode}\n\
         chansrvport=/run/xrdp/sockdir/0/xrdp_chansrv_socket_50\n",
        cfg.rdp_port
    )
}

/// Applies RDP (`xrdp` + `favor-comp` loopback bridge) configuration and syncs `nftables`.
pub fn apply_rdp_service(favor_root: &Path, cfg: &RemoteAccessConfig) -> Result<String, String> {
    cfg.save(favor_root)?;
    let mut fw_note = String::new();
    if cfg.auto_open_firewall {
        match sync_remote_service_firewall(
            favor_root,
            "rdp",
            "RDP-сервер (Удалённый рабочий стол)",
            cfg.rdp_port,
            cfg.rdp_enabled,
        ) {
            Ok(_) => {
                fw_note = if cfg.rdp_enabled {
                    tr!(
                        " • порт {}/TCP открыт в брандмауэре",
                        " • port {}/TCP opened in the firewall",
                        " • порт {}/TCP відкрито в брандмауері",
                        cfg.rdp_port,
                    )
                } else {
                    pick(
                        " • правило RDP в брандмауэре отключено",
                        " • RDP firewall rule disabled",
                        " • правило RDP у брандмауері вимкнено",
                    ).to_string()
                };
            }
            Err(e) => {
                fw_note = tr!(" • брандмауэр: {0}", " • firewall: {0}", " • брандмауер: {0}", e);
            }
        }
    }

    stop_pid_file(RDP_PID_FILE, "xrdp");
    if !cfg.rdp_enabled {
        return Ok(tr!(
            "RDP-сервер остановлен{0}",
            "RDP server stopped{0}",
            "RDP-сервер зупинено{0}", fw_note
        ));
    }

    let ini_content = generate_xrdp_ini(cfg);
    let ini_path = if Path::new("/run").is_dir() && is_root() {
        PathBuf::from(RDP_INI_FILE)
    } else {
        favor_root.join("system").join("favor-xrdp.ini")
    };
    let _ = fs::write(&ini_path, &ini_content);

    let Some(xrdp) = find_binary(&["/usr/sbin/xrdp", "/usr/bin/xrdp"]) else {
        return Ok(tr!(
            "RDP настроен на порт {} (xrdp + мост favor-comp запустятся в среде FavorOS){1}",
            "RDP configured on port {} (xrdp + the favor-comp bridge will start in FavorOS){1}",
            "RDP налаштовано на порт {} (xrdp + міст favor-comp запустяться в середовищі FavorOS){1}",
            cfg.rdp_port, fw_note
        ));
    };
    if !is_root() {
        return Ok(tr!(
            "Настройки RDP (порт {}) сохранены (для живого запуска на хосте нужны права root){1}",
            "RDP settings (port {}) saved (starting it live on the host needs root){1}",
            "Налаштування RDP (порт {}) збережено (для живого запуску на хості потрібні права root){1}",
            cfg.rdp_port, fw_note
        ));
    }

    let _ = fs::create_dir_all("/run/xrdp");
    let mut cmd = Command::new(xrdp);
    cmd.args(["--nodaemon", "-c"]).arg(&ini_path);
    if let Ok(log) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(RDP_LOG_FILE)
    {
        if let Ok(log_err) = log.try_clone() {
            cmd.stdout(Stdio::from(log));
            cmd.stderr(Stdio::from(log_err));
        }
    }
    let child = cmd
        .spawn()
        .map_err(|e| tr!(
            "Не удалось запустить xrdp: {0}",
            "Could not start xrdp: {0}",
            "Не вдалося запустити xrdp: {0}", e
        ))?;
    let _ = fs::write(RDP_PID_FILE, format!("{}\n", child.id()));
    ensure_remote_session_manager();

    Ok(tr!(
        "RDP-сервер (xrdp) запущен на порту {} (мост favor-comp :{}){2}",
        "RDP server (xrdp) running on port {} (favor-comp bridge :{}){2}",
        "RDP-сервер (xrdp) запущено на порту {} (міст favor-comp :{}){2}",
        cfg.rdp_port, RDP_BRIDGE_PORT, fw_note
    ))
}

/// Applies native VNC (RFB 3.8 inside `favor-comp`) configuration and syncs `nftables`.
pub fn apply_vnc_service(favor_root: &Path, cfg: &RemoteAccessConfig) -> Result<String, String> {
    if cfg.vnc_port < 1024 {
        return Err(pick(
            "Порт VNC должен быть в диапазоне 1024..65535 (обычно 5900).",
            "The VNC port must be in the range 1024..65535 (usually 5900).",
            "Порт VNC має бути в діапазоні 1024..65535 (зазвичай 5900).",
        ).to_string());
    }
    if cfg.rdp_enabled && cfg.vnc_port == RDP_BRIDGE_PORT {
        return Err(tr!(
            "Порт {0} зарезервирован для локального RDP-моста — выберите другой порт (например, 5900).",
            "Port {0} is reserved for the local RDP bridge — choose another port (for example, 5900).",
            "Порт {0} зарезервовано для локального RDP-мосту — виберіть інший порт (наприклад, 5900)."
        , RDP_BRIDGE_PORT));
    }
    cfg.save(favor_root)?;
    let mut fw_note = String::new();
    if cfg.auto_open_firewall {
        match sync_remote_service_firewall(
            favor_root,
            "vnc",
            "VNC-сервер (Экран FavorOS)",
            cfg.vnc_port,
            cfg.vnc_enabled,
        ) {
            Ok(_) => {
                fw_note = if cfg.vnc_enabled {
                    tr!(
                        " • порт {}/TCP открыт в брандмауэре",
                        " • port {}/TCP opened in the firewall",
                        " • порт {}/TCP відкрито в брандмауері",
                        cfg.vnc_port,
                    )
                } else {
                    pick(
                        " • правило VNC в брандмауэре отключено",
                        " • VNC firewall rule disabled",
                        " • правило VNC у брандмауері вимкнено",
                    ).to_string()
                };
            }
            Err(e) => {
                fw_note = tr!(" • брандмауэр: {0}", " • firewall: {0}", " • брандмауер: {0}", e);
            }
        }
    }

    if cfg.vnc_enabled {
        ensure_remote_session_manager();
        let auth_desc = pick("вход по учётной записи", "sign-in with an account", "вхід за обліковим записом");
        let mode = if cfg.vnc_view_only {
            pick(", только просмотр", ", view only", ", лише перегляд")
        } else {
            ""
        };
        Ok(tr!(
            "VNC-сервер (RFB 3.8) активен на порту {} ({1}{2}){3}",
            "VNC server (RFB 3.8) active on port {} ({1}{2}){3}",
            "VNC-сервер (RFB 3.8) активний на порту {} ({1}{2}){3}",
            cfg.vnc_port, auth_desc, mode, fw_note
        ))
    } else {
        Ok(tr!(
            "VNC-сервер отключён{0}",
            "VNC server disabled{0}",
            "VNC-сервер вимкнено{0}", fw_note
        ))
    }
}

/// Re-synchronizes all 3 remote access rules in `nftables` when auto-firewall is toggled ON.
pub fn sync_all_remote_firewall(
    favor_root: &Path,
    cfg: &RemoteAccessConfig,
) -> Result<String, String> {
    cfg.save(favor_root)?;
    if !cfg.auto_open_firewall {
        return Ok(pick(
            "Автосинхронизация с брандмауэром отключена",
            "Automatic firewall sync is off",
            "Автосинхронізацію з брандмауером вимкнено",
        ).to_string());
    }
    let mut fw = FirewallConfig::load(favor_root);
    fw.sync_managed_service(
        "ssh",
        "SSH-сервер (Удалённый терминал)",
        cfg.ssh_port,
        RuleProtocol::Tcp,
        cfg.ssh_enabled,
    );
    fw.sync_managed_service(
        "rdp",
        "RDP-сервер (Удалённый рабочий стол)",
        cfg.rdp_port,
        RuleProtocol::Tcp,
        cfg.rdp_enabled,
    );
    fw.sync_managed_service(
        "vnc",
        "VNC-сервер (Экран FavorOS)",
        cfg.vnc_port,
        RuleProtocol::Tcp,
        cfg.vnc_enabled,
    );
    let res = apply_firewall_config(favor_root, &fw)?;
    Ok(res.message)
}

fn authorized_keys_storage(favor_root: &Path) -> PathBuf {
    favor_root
        .join("system")
        .join("ssh")
        .join("authorized_keys")
}

pub fn load_ssh_authorized_keys(favor_root: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    for path in [
        authorized_keys_storage(favor_root),
        PathBuf::from("/root/.ssh/authorized_keys"),
    ] {
        if let Ok(raw) = fs::read_to_string(&path) {
            for line in raw.lines() {
                let clean = line.trim();
                if clean.is_empty() || clean.starts_with('#') {
                    continue;
                }
                if !keys.iter().any(|k| k == clean) {
                    keys.push(clean.to_string());
                }
            }
        }
    }
    keys
}

/// Keeps root's `~/.ssh/authorized_keys` on the system drive: keys added in place (for
/// example by `ssh-copy-id`) are merged into the persistent store, and the file becomes a
/// symlink to it, so later additions land there directly and survive reboots and updates.
pub fn link_root_authorized_keys(favor_root: &Path) -> Result<(), String> {
    let stored = authorized_keys_storage(favor_root);
    let root_ssh = Path::new("/root/.ssh");
    let root_auth = root_ssh.join("authorized_keys");
    let already_linked = fs::read_link(&root_auth).is_ok_and(|t| t == stored);
    if !already_linked {
        // Merge both sources (the store first) before replacing the file with the link.
        let keys = load_ssh_authorized_keys(favor_root);
        if let Some(p) = stored.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let body = if keys.is_empty() { String::new() } else { format!("{}\n", keys.join("\n")) };
        fs::write(&stored, body).map_err(|e| e.to_string())?;
        fs::create_dir_all(root_ssh).map_err(|e| e.to_string())?;
        let _ = fs::set_permissions(root_ssh, fs::Permissions::from_mode(0o700));
        let _ = fs::remove_file(&root_auth);
        std::os::unix::fs::symlink(&stored, &root_auth).map_err(|e| e.to_string())?;
    } else if !stored.exists() {
        if let Some(p) = stored.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        fs::write(&stored, "").map_err(|e| e.to_string())?;
    }
    // Dropbear refuses keys in a file others can write.
    let _ = fs::set_permissions(&stored, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn sync_authorized_keys_to_root(favor_root: &Path) -> Result<(), String> {
    let keys = load_ssh_authorized_keys(favor_root);
    let body = if keys.is_empty() {
        String::new()
    } else {
        format!("{}\n", keys.join("\n"))
    };
    let stored = authorized_keys_storage(favor_root);
    if let Some(p) = stored.parent() {
        fs::create_dir_all(p).map_err(|e| tr!(
            "Ошибка создания {}: {1}",
            "Error creating {}: {1}",
            "Помилка створення {}: {1}",
            p.display(), e
        ))?;
    }
    fs::write(&stored, &body).map_err(|e| tr!(
        "Ошибка записи {}: {1}",
        "Error writing {}: {1}",
        "Помилка запису {}: {1}",
        stored.display(), e
    ))?;

    if is_root() {
        let _ = link_root_authorized_keys(favor_root);
    }
    Ok(())
}

pub fn validate_ssh_public_key(line: &str) -> Result<String, String> {
    let clean = line.trim();
    if clean.is_empty() {
        return Err(pick(
            "Вставьте публичный SSH-ключ (ssh-ed25519 или ssh-rsa)",
            "Paste a public SSH key (ssh-ed25519 or ssh-rsa)",
            "Вставте публічний SSH-ключ (ssh-ed25519 або ssh-rsa)",
        ).to_string());
    }
    if clean.contains('\n') || clean.contains('\r') {
        return Err(pick(
            "Ключ должен быть в одной строке",
            "The key must be on a single line",
            "Ключ має бути в одному рядку",
        ).to_string());
    }
    let parts: Vec<&str> = clean.split_whitespace().collect();
    if parts.len() < 2 {
        return Err(pick(
            "Неполный формат SSH-ключа (ожидается: <тип> <base64> [комментарий])",
            "Incomplete SSH key format (expected: <type> <base64> [comment])",
            "Неповний формат SSH-ключа (очікується: <тип> <base64> [коментар])",
        ).to_string());
    }
    let valid_prefix = matches!(
        parts[0],
        "ssh-ed25519"
            | "ssh-rsa"
            | "ecdsa-sha2-nistp256"
            | "ecdsa-sha2-nistp384"
            | "ecdsa-sha2-nistp521"
            | "sk-ssh-ed25519@openssh.com"
    );
    if !valid_prefix {
        return Err(tr!(
            "Неподдерживаемый тип SSH-ключа: {}",
            "Unsupported SSH key type: {}",
            "Непідтримуваний тип SSH-ключа: {}",
            parts[0],
        ));
    }
    if parts[1].len() < 32 {
        return Err(pick(
            "Повреждённые данные base64 в SSH-ключе",
            "Corrupted base64 data in the SSH key",
            "Пошкоджені дані base64 у SSH-ключі",
        ).to_string());
    }
    Ok(clean.to_string())
}

pub fn add_ssh_authorized_key(favor_root: &Path, key_line: &str) -> Result<usize, String> {
    let valid = validate_ssh_public_key(key_line)?;
    let mut keys = load_ssh_authorized_keys(favor_root);
    if !keys.iter().any(|k| k == &valid) {
        keys.push(valid);
    }
    let stored = authorized_keys_storage(favor_root);
    if let Some(p) = stored.parent() {
        fs::create_dir_all(p).map_err(|e| tr!(
            "Ошибка создания {}: {1}",
            "Error creating {}: {1}",
            "Помилка створення {}: {1}",
            p.display(), e
        ))?;
    }
    let body = format!("{}\n", keys.join("\n"));
    fs::write(&stored, &body).map_err(|e| tr!(
        "Ошибка сохранения ключа: {0}",
        "Error saving the key: {0}",
        "Помилка збереження ключа: {0}", e
    ))?;
    let _ = sync_authorized_keys_to_root(favor_root);
    Ok(keys.len())
}

pub fn remove_ssh_authorized_key(favor_root: &Path, index: usize) -> Result<usize, String> {
    let mut keys = load_ssh_authorized_keys(favor_root);
    if index < keys.len() {
        keys.remove(index);
    }
    let stored = authorized_keys_storage(favor_root);
    if let Some(p) = stored.parent() {
        fs::create_dir_all(p).map_err(|e| tr!(
            "Ошибка создания {}: {1}",
            "Error creating {}: {1}",
            "Помилка створення {}: {1}",
            p.display(), e
        ))?;
    }
    let body = if keys.is_empty() {
        String::new()
    } else {
        format!("{}\n", keys.join("\n"))
    };
    fs::write(&stored, &body).map_err(|e| tr!(
        "Ошибка сохранения ключей: {0}",
        "Error saving the keys: {0}",
        "Помилка збереження ключів: {0}", e
    ))?;
    if is_root() {
        let _ = fs::write("/root/.ssh/authorized_keys", &body);
    }
    Ok(keys.len())
}

fn detect_local_ipv4_addrs() -> Vec<String> {
    let mut ips = Vec::new();
    for ip_bin in ["/bin/ip", "/sbin/ip", "/usr/sbin/ip", "/usr/bin/ip", "ip"] {
        if let Ok(out) = Command::new(ip_bin)
            .args(["-4", "-o", "addr", "show"])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    let toks: Vec<&str> = line.split_whitespace().collect();
                    if let Some(pos) = toks.iter().position(|&t| t == "inet") {
                        if let Some(cidr) = toks.get(pos + 1) {
                            let ip = cidr.split('/').next().unwrap_or("");
                            if !ip.is_empty()
                                && !ip.starts_with("127.")
                                && !ips.iter().any(|x| x == ip)
                            {
                                ips.push(ip.to_string());
                            }
                        }
                    }
                }
                break;
            }
        }
    }
    ips
}

fn read_vnc_status() -> (bool, usize, bool, usize) {
    let status_path = if Path::new("/run/favor-vnc.status").is_file() {
        PathBuf::from("/run/favor-vnc.status")
    } else {
        std::env::temp_dir().join("favor-vnc.status")
    };
    let Ok(raw) = fs::read_to_string(status_path) else {
        return (false, 0, false, 0);
    };
    let mut vnc_listening = false;
    let mut vnc_clients = 0usize;
    let mut rdp_bridge = false;
    let mut rdp_clients = 0usize;
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim();
            match k.trim() {
                "vnc_listening" => vnc_listening = val == "true",
                "vnc_clients" => vnc_clients = val.parse().unwrap_or(0),
                "rdp_bridge_listening" => rdp_bridge = val == "true",
                "rdp_bridge_clients" => rdp_clients = val.parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    (vnc_listening, vnc_clients, rdp_bridge, rdp_clients)
}

/// Probes live SSH/RDP/VNC daemon states, active ports, local IPs, SSH keys, and Firewall summary.
pub fn probe_remote_runtime(
    favor_root: &Path,
    cfg: &RemoteAccessConfig,
) -> RemoteRuntimeStatus {
    let listening = list_listening_ports();
    let port_open = |p: u16| {
        listening
            .iter()
            .any(|lp| lp.port == p && lp.proto.starts_with("TCP"))
    };
    let (vnc_stat_listen, vnc_clients, rdp_bridge_ready, rdp_clients) = read_vnc_status();

    let ssh_running = is_pid_file_alive(SSH_PID_FILE, "dropbear");
    let rdp_running = is_pid_file_alive(RDP_PID_FILE, "xrdp");

    let fw = FirewallConfig::load(favor_root);
    let fw_active_rules = fw.rules.iter().filter(|r| r.enabled).count();

    RemoteRuntimeStatus {
        ssh_listening: ssh_running || port_open(cfg.ssh_port),
        rdp_listening: rdp_running || port_open(cfg.rdp_port),
        rdp_bridge_ready: rdp_bridge_ready || port_open(RDP_BRIDGE_PORT),
        rdp_clients,
        vnc_listening: vnc_stat_listen || (cfg.vnc_enabled && port_open(cfg.vnc_port)),
        vnc_clients,
        local_ips: detect_local_ipv4_addrs(),
        authorized_keys: load_ssh_authorized_keys(favor_root),
        dropbear_installed: find_binary(&["/usr/sbin/dropbear", "/usr/bin/dropbear"]).is_some(),
        xrdp_installed: find_binary(&["/usr/sbin/xrdp", "/usr/bin/xrdp"]).is_some(),
        fw_enabled: fw.enabled,
        fw_profile_label: fw.profile.label_ru().to_string(),
        fw_active_rules,
    }
}

/// Launches the standalone «Брандмауэр FavorOS» GUI program (`/usr/bin/favor-fwcore`)
/// as an independent floating Wayland application window.
pub fn launch_firewall_app() -> Result<String, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("favor-fwcore"));
        }
    }
    candidates.push(PathBuf::from("/usr/bin/favor-fwcore"));
    candidates.push(PathBuf::from("target/release/favor-fwcore"));
    candidates.push(PathBuf::from("target/debug/favor-fwcore"));

    let Some(bin) = candidates.into_iter().find(|p| p.is_file()) else {
        return Err(pick(
            "Приложение favor-fwcore не найдено (/usr/bin/favor-fwcore)",
            "The favor-fwcore app was not found (/usr/bin/favor-fwcore)",
            "Програму favor-fwcore не знайдено (/usr/bin/favor-fwcore)",
        ).to_string());
    };

    let mut cmd = Command::new(&bin);
    cmd.env("ICED_BACKEND", "tiny-skia");
    if let Ok(v) = std::env::var("WAYLAND_DISPLAY") {
        cmd.env("WAYLAND_DISPLAY", v);
    }
    if let Ok(v) = std::env::var("XDG_RUNTIME_DIR") {
        cmd.env("XDG_RUNTIME_DIR", v);
    }
    if let Ok(v) = std::env::var("FAVOR_ROOT") {
        cmd.env("FAVOR_ROOT", v);
    }
    if let Ok(v) = std::env::var("FAVOR_DESKTOP_SESSION") {
        cmd.env("FAVOR_DESKTOP_SESSION", v);
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());

    cmd.spawn()
        .map_err(|e| tr!(
            "Не удалось запустить {}: {1}",
            "Could not start {}: {1}",
            "Не вдалося запустити {}: {1}",
            bin.display(), e
        ))?;
    Ok(pick(
        "Запущено отдельное приложение «Брандмауэр FavorOS»",
        "Started the separate “FavorOS Firewall” app",
        "Запущено окрему програму «Брандмауер FavorOS»",
    ).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_config_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = RemoteAccessConfig {
            ssh_enabled: true,
            ssh_port: 2222,
            ssh_allow_password: false,
            rdp_enabled: true,
            rdp_port: 3390,
            rdp_require_tls: true,
            rdp_password: "secret".to_string(),
            vnc_enabled: true,
            vnc_port: 5905,
            vnc_password: "vncpass".to_string(),
            vnc_view_only: true,
            auto_open_firewall: true,
        };
        cfg.save(dir.path()).unwrap();
        let loaded = RemoteAccessConfig::load(dir.path());
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn xrdp_ini_targets_favor_dwm_bridge() {
        let mut cfg = RemoteAccessConfig::default();
        cfg.rdp_port = 3389;
        cfg.rdp_require_tls = true;
        let ini = generate_xrdp_ini(&cfg);
        assert!(ini.contains("port=3389"));
        assert!(ini.contains("security_layer=tls"));
        assert!(ini.contains("autorun=FavorOS"));
        assert!(ini.contains("lib=libvnc.so"));
        assert!(ini.contains("ip=127.0.0.1"));
        assert!(ini.contains("port=5901"));
        assert!(!ini.contains("runtime_user=xrdp"));

        cfg.rdp_password = "pass".to_string();
        let ini_pw = generate_xrdp_ini(&cfg);
        assert!(ini_pw.contains("autorun=\n"));
        assert!(ini_pw.contains("password=ask"));
    }

    #[test]
    fn ssh_key_validation_works() {
        assert!(validate_ssh_public_key(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl user@pc"
        )
        .is_ok());
        assert!(validate_ssh_public_key("not-a-key").is_err());
        assert!(validate_ssh_public_key("ssh-rsa short").is_err());
    }
}
