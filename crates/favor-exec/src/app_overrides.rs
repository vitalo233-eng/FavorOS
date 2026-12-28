//! Per-program compatibility overrides chosen by the user (`favor-win compat <exe>`).
//! Stored as `C:\ProgramData\FavorOS\compat\<exe name lowercase>.toml` (drive C: is writable both
//! by the desktop user and by root, whoever starts the program) and applied on top of the
//! automatic profile from compat-db.toml. The Windows version also goes to Wine's own per-program
//! setting (`HKCU\Software\Wine\AppDefaults\<exe>`), which is what programs actually see.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppOverrides {
    /// `win11`, `win10`, `win7`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_version: Option<String>,
    /// `auto`, `dxvk`, `wined3d`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics: Option<String>,
    /// `auto`, `x11` (XWayland), `wayland` (native winewayland.drv for crisp HiDPI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_driver: Option<String>,
    /// Extra arguments appended to the program command line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

pub fn overrides_dir(drive_c: &Path) -> PathBuf {
    drive_c.join("ProgramData/FavorOS/compat")
}

pub fn path_for(root: &Path, exe_name: &str) -> PathBuf {
    let name: String = exe_name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    overrides_dir(root).join(format!("{name}.toml"))
}

pub fn load(root: &Path, exe_name: &str) -> AppOverrides {
    fs::read_to_string(path_for(root, exe_name))
        .ok()
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save(root: &Path, exe_name: &str, o: &AppOverrides) -> std::io::Result<()> {
    let p = path_for(root, exe_name);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
        open_to_all(d, 0o777);
    }
    if *o == AppOverrides::default() {
        let _ = fs::remove_file(&p);
        return Ok(());
    }
    fs::write(&p, toml::to_string(o).unwrap_or_default())?;
    open_to_all(&p, 0o666);
    Ok(())
}

fn open_to_all(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(mode));
}

/// The value of Wine's `Version` setting for a choice (`winxp` is `winxp64` for 64-bit programs).
pub fn wine_version(choice: &str, x86: bool) -> String {
    if choice == "winxp" && !x86 { "winxp64".into() } else { choice.to_string() }
}

/// Splits a command line the way a shell would, with double quotes: `-w "My Save" -dx9`.
pub fn split_args(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// The reverse of `split_args`, for showing the arguments in a text field.
pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|a| if a.is_empty() || a.contains(char::is_whitespace) { format!("\"{a}\"") } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

const GRAPHICS_DLLS: [&str; 7] = ["d3d8", "d3d9", "d3d10core", "d3d11", "d3d12", "d3d12core", "dxgi"];

/// Applies overrides to a launch profile.
pub fn apply(o: &AppOverrides, prof: &mut favor_compat::LaunchProfile) {
    if let Some(v) = &o.windows_version {
        prof.windows_version = Some(v.clone());
    }
    match o.graphics.as_deref() {
        Some("dxvk") => {
            for d in GRAPHICS_DLLS {
                prof.dll_overrides.insert(d.into(), "native,builtin".into());
            }
            prof.graphics_backend = favor_compat::GraphicsBackend::Dxvk;
        }
        Some("wined3d") => {
            for d in GRAPHICS_DLLS {
                prof.dll_overrides.insert(d.into(), "builtin".into());
            }
            prof.graphics_backend = favor_compat::GraphicsBackend::WineD3d;
        }
        _ => {}
    }
    match o.display_driver.as_deref() {
        Some("wayland") => prof.use_wayland = true,
        Some("x11") => prof.use_wayland = false,
        _ => {}
    }
    for a in &o.args {
        if !prof.extra_args.contains(a) {
            prof.extra_args.push(a.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let o = AppOverrides {
            windows_version: Some("win7".into()),
            graphics: Some("wined3d".into()),
            display_driver: Some("wayland".into()),
            args: vec!["-dx9".into()],
        };
        save(dir.path(), "Game.EXE", &o).unwrap();
        assert_eq!(load(dir.path(), "game.exe"), o);
        save(dir.path(), "game.exe", &AppOverrides::default()).unwrap();
        assert!(!path_for(dir.path(), "game.exe").exists());
    }

    #[test]
    fn splits_and_joins_arguments() {
        let v = split_args("  -w \"My Save\"  -dx9 \"\" ");
        assert_eq!(v, ["-w", "My Save", "-dx9", ""]);
        assert_eq!(split_args(&join_args(&v)), v);
        assert_eq!(wine_version("winxp", false), "winxp64");
        assert_eq!(wine_version("winxp", true), "winxp");
        assert_eq!(wine_version("win7", false), "win7");
    }
}
