//! Built-in Interactive Terminal («Терминал WiLi OS») backend for `winos-shell`.
//!
//! Runs real `/bin/sh` commands asynchronously with persistent working directory (`cd`),
//! stdout/stderr streaming output, command history, and hardware diagnostic shortcuts.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct TerminalEntry {
    pub prompt: String,
    pub command: String,
    pub output: String,
    pub exit_code: i32,
}

#[derive(Debug, Clone)]
pub struct CommandExecResult {
    pub command: String,
    pub output: String,
    pub exit_code: i32,
    pub new_cwd: PathBuf,
}

/// Quick diagnostic chips displayed at the top of the built-in Terminal window.
pub const QUICK_COMMANDS: &[(&str, &str)] = &[
    ("winos doctor", "winos doctor"),
    ("Обновления", "winos update"),
    ("GPU / PCI", "lspci | grep -iE 'vga|3d|display|network|audio' || lspci"),
    ("NVIDIA", "nvidia-smi 2>&1 || lsmod | grep -iE 'nvidia|nouveau|i915|amdgpu|xe'"),
    ("Wi-Fi", "iw dev 2>&1; ip -br a"),
    ("Bluetooth", "bluetoothctl show 2>&1; ls /sys/class/bluetooth 2>&1"),
    ("Диски", "lsblk 2>&1 || df -h"),
];

/// Executes a shell command in `cwd` via `/bin/sh`, capturing stdout+stderr and the updated `pwd`.
pub fn execute_shell_command(command: &str, cwd: &PathBuf) -> CommandExecResult {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return CommandExecResult {
            command: String::new(),
            output: String::new(),
            exit_code: 0,
            new_cwd: cwd.clone(),
        };
    }

    const MARKER: &str = "__WINOS_TERM_CWD__=";
    // Preserve exit code across `pwd` probe so exit status reflects the user's command accurately
    let wrapped = format!(
        "{trimmed}\n__rc=$?\nprintf '\\n{MARKER}%s\\n' \"$PWD\"\nexit $__rc"
    );

    let shell = if std::path::Path::new("/bin/sh").exists() {
        "/bin/sh"
    } else {
        "sh"
    };

    let mut cmd = Command::new(shell);
    cmd.arg("-c").arg(&wrapped);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    if std::path::Path::new("/etc/wili-release").exists()
        || std::path::Path::new("/etc/winos-release").exists()
    {
        cmd.env("WINOS_ROOT", "/var/lib/winos")
            .env("FLATPAK_USER_DIR", "/var/lib/winos/flatpak")
            .env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt")
            .env("GIO_EXTRA_MODULES", "/usr/lib/x86_64-linux-gnu/gio/modules")
            .env(
                "PATH",
                "/opt/winos/runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            );
    }

    match cmd.output() {
        Ok(out) => {
            let exit_code = out.status.code().unwrap_or(-1);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);

            let mut new_cwd = cwd.clone();
            let mut clean_lines: Vec<&str> = Vec::new();
            for line in stdout.lines() {
                if let Some(p) = line.strip_prefix(MARKER) {
                    let candidate = PathBuf::from(p.trim());
                    if candidate.is_dir() {
                        new_cwd = candidate;
                    }
                } else {
                    clean_lines.push(line);
                }
            }

            let mut combined = clean_lines.join("\n").trim_end().to_string();
            let err_clean = stderr.trim_end();
            if !err_clean.is_empty() {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(err_clean);
            }
            // Keep scrollback snappy for very large outputs
            if combined.len() > 16_384 {
                let start = combined.len() - 16_384;
                let safe_start = combined.ceil_char_boundary(start);
                combined = format!("... [вывод обрезан] ...\n{}", &combined[safe_start..]);
            }

            CommandExecResult {
                command: trimmed.to_string(),
                output: combined,
                exit_code,
                new_cwd,
            }
        }
        Err(e) => CommandExecResult {
            command: trimmed.to_string(),
            output: format!("Ошибка запуска оболочки {shell}: {e}"),
            exit_code: 127,
            new_cwd: cwd.clone(),
        },
    }
}

fn find_wezterm_gui() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/usr/bin/wezterm-gui"),
        PathBuf::from("/usr/local/bin/wezterm-gui"),
        PathBuf::from("build/extra-drivers/usr/bin/wezterm-gui"),
    ];
    if let Some(p) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            let cand = PathBuf::from(dir).join("wezterm-gui");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn find_wezterm_config() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/etc/wezterm/wezterm.lua"),
        PathBuf::from("/etc/xdg/wezterm/wezterm.lua"),
        PathBuf::from("config/wezterm/wezterm.lua"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn find_fish_shell() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/usr/bin/fish"),
        PathBuf::from("/bin/fish"),
        PathBuf::from("build/extra-drivers/usr/bin/fish"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// Launches the styled WiLi OS Aurora **WezTerm** terminal emulator running **Fish 4.x**
/// as a native floating Wayland window on `winos-dwm`.
pub fn launch_wezterm(
    initial_command: Option<&str>,
    cwd: Option<&Path>,
) -> Result<String, String> {
    let bin = find_wezterm_gui()
        .ok_or_else(|| "WezTerm (wezterm-gui) не найден в системе".to_string())?;

    let mut cmd = Command::new(&bin);
    if let Some(cfg) = find_wezterm_config() {
        cmd.arg("--config-file").arg(cfg);
    }
    cmd.arg("start");
    if let Some(dir) = cwd {
        if dir.is_dir() {
            cmd.arg("--cwd").arg(dir);
        }
    }

    let fish_bin = find_fish_shell();
    if let Some(init_cmd) = initial_command {
        cmd.arg("--");
        if let Some(ref fish) = fish_bin {
            cmd.arg(fish).args(["-l", "-C", init_cmd]);
        } else {
            cmd.args(["/bin/sh", "-c", &format!("{init_cmd}; exec /bin/sh")]);
        }
    }

    if let Some(ref fish) = fish_bin {
        cmd.env("WILI_FISH_BIN", fish);
        cmd.env("SHELL", fish);
    }
    cmd.env("TERM", "xterm-256color");

    if std::env::var("WINOS_DESKTOP_SESSION").as_deref() == Ok("1") {
        cmd.env_remove("DISPLAY");
    }
    for key in [
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "WINOS_ROOT",
        "FLATPAK_USER_DIR",
        "SSL_CERT_FILE",
        "GIO_EXTRA_MODULES",
        "FONTCONFIG_FILE",
    ] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }
    if Path::new("/usr/share/wezterm/wili-aurora-dark.png").is_file() {
        cmd.env("WILI_WEZTERM_ASSETS", "/usr/share/wezterm");
    }

    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    cmd.spawn()
        .map_err(|e| format!("Не удалось запустить WezTerm ({}): {e}", bin.display()))?;
    Ok("Запущен терминал WezTerm Aurora (оболочка Fish)".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executes_command_and_tracks_working_directory() {
        let start = PathBuf::from("/tmp");
        let res = execute_shell_command("cd / && echo WINOS_TERM_OK", &start);
        assert_eq!(res.exit_code, 0);
        assert!(res.output.contains("WINOS_TERM_OK"));
        assert_eq!(res.new_cwd, PathBuf::from("/"));
    }
}
