//! Built-in Interactive Terminal («Терминал WiLi OS») backend for `winos-shell`.
//!
//! Runs real `/bin/sh` commands asynchronously with persistent working directory (`cd`),
//! stdout/stderr streaming output, command history, and hardware diagnostic shortcuts.

use std::path::PathBuf;
use std::process::Command;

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
