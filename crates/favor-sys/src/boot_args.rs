//! Arguments of the kernel in the boot settings of an installed system: found, added, taken out.

/// Kernel argument unlocking AMD GPU powerplay overclocking / undervolting features (e.g. LACT).
pub const AMDGPU_OVERCLOCK_ARG: &str = "amdgpu.ppfeaturemask=0xffffffff";

/// Checks whether a kernel command line contains the exact whitespace-delimited token `param`.
pub fn kernel_cmdline_has_param(cmdline: &str, param: &str) -> bool {
    !param.is_empty() && cmdline.split_whitespace().any(|tok| tok == param)
}

/// Adds or removes a kernel command-line parameter (`key=value` or bare flag), deduplicating any
/// previous assignment to the same key.
pub fn set_kernel_cmdline_param(cmdline: &str, param: &str, enabled: bool) -> String {
    let param = param.trim();
    if param.is_empty() {
        return cmdline.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let key_prefix = param.split_once('=').map(|(k, _)| format!("{k}="));
    let mut tokens: Vec<&str> = cmdline
        .split_whitespace()
        .filter(|tok| {
            if *tok == param {
                return false;
            }
            if let Some(prefix) = &key_prefix {
                if tok.starts_with(prefix.as_str()) {
                    return false;
                }
            }
            true
        })
        .collect();
    if enabled {
        tokens.push(param);
    }
    tokens.join(" ")
}

fn is_normal_grub_linux_line(trimmed: &str) -> bool {
    trimmed.starts_with("linux ") && !trimmed.split_whitespace().any(|tok| tok == "favoros.nogui")
}

/// Returns whether the normal (non-recovery) `linux` entry in `grub.cfg` contains `param`.
pub fn grub_cfg_has_param(grub_cfg: &str, param: &str) -> bool {
    for line in grub_cfg.lines() {
        let trimmed = line.trim_start();
        if !is_normal_grub_linux_line(trimmed) {
            continue;
        }
        let rest = trimmed.strip_prefix("linux").unwrap_or("").trim_start();
        let args = rest
            .split_once(char::is_whitespace)
            .map(|(_, a)| a)
            .unwrap_or("");
        if kernel_cmdline_has_param(args, param) {
            return true;
        }
    }
    false
}

/// Adds or removes `param` on the normal (non-recovery) `linux` line(s) in `grub.cfg`.
pub fn update_grub_cfg_param(grub_cfg: &str, param: &str, enabled: bool) -> String {
    let trailing_newline = grub_cfg.ends_with('\n');
    let mut out: Vec<String> = Vec::new();
    for line in grub_cfg.lines() {
        let trimmed = line.trim_start();
        if is_normal_grub_linux_line(trimmed) {
            let indent = &line[..line.len() - trimmed.len()];
            let rest = trimmed.strip_prefix("linux").unwrap_or("").trim_start();
            let (kernel, args) = rest
                .split_once(char::is_whitespace)
                .unwrap_or((rest, ""));
            let new_args = set_kernel_cmdline_param(args, param, enabled);
            if new_args.is_empty() {
                out.push(format!("{indent}linux {kernel}"));
            } else {
                out.push(format!("{indent}linux {kernel} {new_args}"));
            }
        } else {
            out.push(line.to_string());
        }
    }
    let mut joined = out.join("\n");
    if trailing_newline {
        joined.push('\n');
    }
    joined
}

/// Updates `CMDLINE=...` in `favor-boot.cfg` if present.
pub fn update_boot_cfg_param(boot_cfg: &str, param: &str, enabled: bool) -> String {
    let trailing_newline = boot_cfg.ends_with('\n');
    let mut out: Vec<String> = Vec::new();
    for line in boot_cfg.lines() {
        if let Some(args) = line.strip_prefix("CMDLINE=") {
            let new_args = set_kernel_cmdline_param(args, param, enabled);
            out.push(format!("CMDLINE={new_args}"));
        } else {
            out.push(line.to_string());
        }
    }
    let mut joined = out.join("\n");
    if trailing_newline {
        joined.push('\n');
    }
    joined
}

/// Unlocks the tuning of Radeons in the installed system, or locks it again. Counts from the next
/// start. Needs root.
pub fn unlock_amd_tuning(on: bool) -> Result<usize, String> {
    crate::gpu::update_installed_grub_cfgs(
        |cfg| update_grub_cfg_param(cfg, AMDGPU_OVERCLOCK_ARG, on),
        |cfg| update_boot_cfg_param(cfg, AMDGPU_OVERCLOCK_ARG, on),
    )
}
