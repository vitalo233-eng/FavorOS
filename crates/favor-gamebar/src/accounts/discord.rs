//! Discord: installed / running (its local IPC socket exists) and a button that opens it.
//! Friends, voice and invites need a Discord-approved application, so the bar offers none.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{AccountCard, CardState, ProviderKind};

const FLATPAK_ID: &str = "com.discordapp.Discord";

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| {
        // SAFETY: getuid has no preconditions.
        PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
    })
}

/// The IPC socket of a running Discord client (native, Flatpak or Snap).
pub fn ipc_socket(runtime: &Path) -> Option<PathBuf> {
    let roots = [runtime.to_path_buf(), runtime.join("app").join(FLATPAK_ID), runtime.join("snap.discord")];
    roots.iter().flat_map(|r| (0..10).map(move |i| r.join(format!("discord-ipc-{i}")))).find(|p| p.exists())
}

fn native_discord() -> Option<&'static str> {
    ["/usr/bin/discord", "/usr/bin/Discord", "/opt/discord/Discord", "/usr/share/discord/Discord"]
        .into_iter()
        .find(|p| Path::new(p).exists())
}

fn flatpak_installed() -> bool {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    [
        home.join(".local/share/flatpak/app").join(FLATPAK_ID),
        Path::new("/var/lib/flatpak/app").join(FLATPAK_ID),
        Path::new("/var/lib/favoros/flatpak/app").join(FLATPAK_ID),
    ]
    .iter()
    .any(|p| p.exists())
}

pub fn card() -> AccountCard {
    let running = ipc_socket(&runtime_dir()).is_some();
    let installed = running || native_discord().is_some() || flatpak_installed();
    let state = if !installed {
        CardState::NotInstalled
    } else if running {
        CardState::Connected
    } else {
        CardState::Idle
    };
    AccountCard { kind: ProviderKind::Discord, state, name: String::new(), detail: String::new(), running }
}

pub fn open() -> Result<(), String> {
    let mut cmd = if let Some(bin) = native_discord() {
        // Not when it is blocked in Favor Trust.
        let mut c = Command::new("favor-win");
        c.args(["start", "--", bin]);
        c
    } else if flatpak_installed() {
        let mut c = Command::new("flatpak");
        c.args(["run", FLATPAK_ID]);
        c
    } else {
        return Err("Discord is not installed".into());
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_flatpak_ipc_socket() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ipc_socket(dir.path()).is_none());
        let app = dir.path().join("app").join(FLATPAK_ID);
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("discord-ipc-0"), b"").unwrap();
        assert_eq!(ipc_socket(dir.path()), Some(app.join("discord-ipc-0")));
    }
}
