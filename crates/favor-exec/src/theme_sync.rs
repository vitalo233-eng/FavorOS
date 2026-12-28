//! Syncs FavorOS appearance theme (dark/light) and UI scale (DPI) into the Wine registry.
//!
//! Writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
//! (`AppsUseLightTheme`, `SystemUsesLightTheme`), classic Win32 `Control Panel\Colors`,
//! and `Control Panel\Desktop\LogPixels`. A tiny stamp file (`$WINEPREFIX/.favoros-theme-sync`)
//! makes repeated checks zero-cost when settings have not changed.

use std::fs;
use std::path::Path;
use std::process::Stdio;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeState {
    pub dark: bool,
    pub dpi: u32,
}

impl ThemeState {
    /// Reads current FavorOS theme and UI scale from `favor-config`.
    /// `last` is the DPI written before: right after sign-in the X server does not tell it yet, and
    /// a program started in those seconds came up small on an enlarged screen.
    pub fn from_favor_settings(last: Option<u32>) -> Self {
        let root = favor_config::favor_root();
        let settings = favor_config::Settings::load(&root);
        let dark = settings.appearance.dark;
        // The DPI the compositor gives X11 programs for the display's real scale (Wine draws
        // through XWayland at full resolution); the old UI-scale setting only without it.
        let dpi = x11_resource_dpi().or(last).unwrap_or_else(|| {
            let pct = settings.appearance.scale_percent.clamp(100, 300);
            (96 * pct + 50) / 100
        });
        Self { dark, dpi: dpi.clamp(96, 480) }
    }

    pub fn fingerprint(&self) -> String {
        format!("{}:{}", if self.dark { "dark" } else { "light" }, self.dpi)
    }
}

/// The DPI in the stamp of the last sync ("dark:192").
fn stamped_dpi(stamp: &str) -> Option<u32> {
    stamp.trim().split_once(':')?.1.parse().ok()
}

/// `Xft.dpi` from the X server's `RESOURCE_MANAGER` (published by favor-comp).
fn x11_resource_dpi() -> Option<u32> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
    let (conn, screen) = x11rb::rust_connection::RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let reply = conn
        .get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 16)
        .ok()?
        .reply()
        .ok()?;
    parse_xft_dpi(&String::from_utf8_lossy(&reply.value))
}

fn parse_xft_dpi(resources: &str) -> Option<u32> {
    resources.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == "Xft.dpi").then(|| v.trim().parse::<f64>().ok()).flatten().map(|d| d.round() as u32)
    })
}

/// Builds a `REGEDIT4` script applying dark/light theme and DPI to the Windows layer.
pub fn build_theme_reg(state: ThemeState) -> String {
    let light = if state.dark { 0u32 } else { 1u32 };
    let colors = if state.dark {
        // Windows 11 dark-mode classic Win32 fallback palette
        "\
\"ActiveBorder\"=\"45 45 48\"\r\n\
\"ActiveTitle\"=\"32 32 32\"\r\n\
\"AppWorkSpace\"=\"30 30 30\"\r\n\
\"Background\"=\"24 24 24\"\r\n\
\"ButtonAlternateFace\"=\"45 45 48\"\r\n\
\"ButtonDkShadow\"=\"18 18 18\"\r\n\
\"ButtonFace\"=\"43 43 43\"\r\n\
\"ButtonHilight\"=\"68 68 68\"\r\n\
\"ButtonLight\"=\"56 56 56\"\r\n\
\"ButtonShadow\"=\"28 28 28\"\r\n\
\"ButtonText\"=\"240 240 240\"\r\n\
\"GradientActiveTitle\"=\"32 32 32\"\r\n\
\"GradientInactiveTitle\"=\"43 43 43\"\r\n\
\"GrayText\"=\"142 142 142\"\r\n\
\"Hilight\"=\"0 120 212\"\r\n\
\"HilightText\"=\"255 255 255\"\r\n\
\"HotTrackingColor\"=\"76 194 255\"\r\n\
\"InactiveBorder\"=\"45 45 48\"\r\n\
\"InactiveTitle\"=\"43 43 43\"\r\n\
\"InactiveTitleText\"=\"180 180 180\"\r\n\
\"InfoText\"=\"240 240 240\"\r\n\
\"InfoWindow\"=\"43 43 43\"\r\n\
\"Menu\"=\"43 43 43\"\r\n\
\"MenuBar\"=\"43 43 43\"\r\n\
\"MenuHilight\"=\"0 120 212\"\r\n\
\"MenuText\"=\"240 240 240\"\r\n\
\"Scrollbar\"=\"43 43 43\"\r\n\
\"TitleText\"=\"240 240 240\"\r\n\
\"Window\"=\"32 32 32\"\r\n\
\"WindowFrame\"=\"68 68 68\"\r\n\
\"WindowText\"=\"240 240 240\"\r\n"
    } else {
        // Windows 11 light-mode classic Win32 palette
        "\
\"ActiveBorder\"=\"180 180 180\"\r\n\
\"ActiveTitle\"=\"243 243 243\"\r\n\
\"AppWorkSpace\"=\"171 171 171\"\r\n\
\"Background\"=\"243 243 243\"\r\n\
\"ButtonAlternateFace\"=\"240 240 240\"\r\n\
\"ButtonDkShadow\"=\"105 105 105\"\r\n\
\"ButtonFace\"=\"240 240 240\"\r\n\
\"ButtonHilight\"=\"255 255 255\"\r\n\
\"ButtonLight\"=\"227 227 227\"\r\n\
\"ButtonShadow\"=\"160 160 160\"\r\n\
\"ButtonText\"=\"0 0 0\"\r\n\
\"GradientActiveTitle\"=\"243 243 243\"\r\n\
\"GradientInactiveTitle\"=\"235 235 235\"\r\n\
\"GrayText\"=\"109 109 109\"\r\n\
\"Hilight\"=\"0 120 212\"\r\n\
\"HilightText\"=\"255 255 255\"\r\n\
\"HotTrackingColor\"=\"0 102 204\"\r\n\
\"InactiveBorder\"=\"244 247 252\"\r\n\
\"InactiveTitle\"=\"235 235 235\"\r\n\
\"InactiveTitleText\"=\"96 96 96\"\r\n\
\"InfoText\"=\"0 0 0\"\r\n\
\"InfoWindow\"=\"255 255 225\"\r\n\
\"Menu\"=\"240 240 240\"\r\n\
\"MenuBar\"=\"240 240 240\"\r\n\
\"MenuHilight\"=\"0 120 212\"\r\n\
\"MenuText\"=\"0 0 0\"\r\n\
\"Scrollbar\"=\"200 200 200\"\r\n\
\"TitleText\"=\"0 0 0\"\r\n\
\"Window\"=\"255 255 255\"\r\n\
\"WindowFrame\"=\"100 100 100\"\r\n\
\"WindowText\"=\"0 0 0\"\r\n"
    };

    format!(
        "REGEDIT4\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize]\r\n\
\"AppsUseLightTheme\"=dword:{light:08x}\r\n\
\"SystemUsesLightTheme\"=dword:{light:08x}\r\n\
\"EnableTransparency\"=dword:00000001\r\n\r\n\
[HKEY_CURRENT_USER\\Control Panel\\Desktop]\r\n\
\"LogPixels\"=dword:{dpi:08x}\r\n\r\n\
[HKEY_LOCAL_MACHINE\\System\\CurrentControlSet\\Hardware Profiles\\Current\\Software\\Fonts]\r\n\
\"LogPixels\"=dword:{dpi:08x}\r\n\r\n\
[HKEY_CURRENT_USER\\Control Panel\\Colors]\r\n\
{colors}",
        dpi = state.dpi,
    )
}

/// Applies FavorOS dark/light theme and DPI to `prefix` if changed since the last sync,
/// running `regedit` via the caller-provided Wine command builder (which handles `as-user` when root).
pub fn sync_if_changed_with(
    prefix: &Path,
    run: &dyn Fn(&[String]) -> std::process::Command,
) -> bool {
    if !prefix.join("user.reg").exists() {
        return false;
    }
    let stamp = prefix.join(".favoros-theme-sync");
    let last = fs::read_to_string(&stamp).ok();
    let state = ThemeState::from_favor_settings(last.as_deref().and_then(stamped_dpi));
    let fp = state.fingerprint();
    if last.as_deref().map(str::trim) == Some(fp.as_str()) {
        return false;
    }
    let reg_path = prefix.join(".favoros-theme.reg");
    if fs::write(&reg_path, build_theme_reg(state)).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&reg_path, fs::Permissions::from_mode(0o644));
    }
    let argv = vec![
        "regedit".to_string(),
        "/S".to_string(),
        reg_path.to_string_lossy().into_owned(),
    ];
    let ok = run(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let _ = fs::remove_file(&reg_path);
    if ok {
        let _ = fs::write(&stamp, format!("{fp}\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&stamp, fs::Permissions::from_mode(0o666));
        }
    }
    ok
}

/// Applies FavorOS dark/light theme and DPI to `prefix` if changed since the last sync.
pub fn sync_if_changed(runtime: &Path, prefix: &Path) -> bool {
    sync_if_changed_with(prefix, &|argv| {
        let mut c = crate::serial_bridge::wine(runtime, prefix);
        c.args(argv);
        c
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dpi_from_x_resources() {
        assert_eq!(super::parse_xft_dpi("Xft.antialias:\t1\nXft.dpi:\t144\n"), Some(144));
        assert_eq!(super::parse_xft_dpi("Xcursor.size: 24\n"), None);
    }

    #[test]
    fn reads_the_dpi_of_the_last_sync() {
        assert_eq!(super::stamped_dpi("dark:192\n"), Some(192));
        assert_eq!(super::stamped_dpi(""), None);
        assert_eq!(super::stamped_dpi("dark"), None);
    }

    #[test]
    fn builds_dark_and_light_reg_with_dpi() {
        let dark = build_theme_reg(ThemeState { dark: true, dpi: 120 });
        assert!(dark.contains("\"AppsUseLightTheme\"=dword:00000000"));
        assert!(dark.contains("\"SystemUsesLightTheme\"=dword:00000000"));
        assert!(dark.contains("\"LogPixels\"=dword:00000078"));
        assert!(dark.contains("\"Window\"=\"32 32 32\""));

        let light = build_theme_reg(ThemeState { dark: false, dpi: 96 });
        assert!(light.contains("\"AppsUseLightTheme\"=dword:00000001"));
        assert!(light.contains("\"LogPixels\"=dword:00000060"));
        assert!(light.contains("\"Window\"=\"255 255 255\""));
    }
}
