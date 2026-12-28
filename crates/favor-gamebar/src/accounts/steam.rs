//! Steam: the signed-in user from `loginusers.vdf`, whether Steam runs, and a button that
//! opens its friends list. Steam offers other programs no friends or invite API.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{AccountCard, CardState, ProviderKind};

const FLATPAK_ID: &str = "com.valvesoftware.Steam";

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn vdf_candidates() -> Vec<PathBuf> {
    let h = home();
    vec![
        h.join(".local/share/Steam/config/loginusers.vdf"),
        h.join(".steam/steam/config/loginusers.vdf"),
        h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/config/loginusers.vdf"),
    ]
}

fn native_steam() -> Option<&'static str> {
    ["/usr/bin/steam", "/usr/games/steam", "/usr/local/bin/steam"].into_iter().find(|p| Path::new(p).exists())
}

fn flatpak_installed() -> bool {
    let user = home().join(".local/share/flatpak/app").join(FLATPAK_ID);
    let system = Path::new("/var/lib/flatpak/app").join(FLATPAK_ID);
    let favor = Path::new("/var/lib/favoros/flatpak/app").join(FLATPAK_ID);
    user.exists() || system.exists() || favor.exists()
}

/// Splits a VDF line into its quoted tokens.
fn quoted_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut buf = String::new();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(esc) = chars.next() {
                        buf.push(esc);
                    }
                }
                '"' => break,
                _ => buf.push(ch),
            }
        }
        out.push(buf);
    }
    out
}

/// Persona name of the `MostRecent` user in `loginusers.vdf` (else the first one).
pub fn parse_loginusers_vdf(raw: &str) -> Option<String> {
    let (mut depth, mut in_user) = (0i32, false);
    let (mut persona, mut account, mut most_recent) = (None::<String>, None::<String>, false);
    let mut fallback = None;
    for line in raw.lines() {
        let t = line.trim();
        if t == "{" {
            depth += 1;
            continue;
        }
        if t == "}" {
            if depth == 2 && in_user {
                let name = persona.take().or_else(|| account.take());
                if most_recent && name.is_some() {
                    return name;
                }
                if fallback.is_none() {
                    fallback = name;
                }
                most_recent = false;
                in_user = false;
            }
            depth -= 1;
            continue;
        }
        let tok = quoted_tokens(t);
        if depth == 1 && tok.len() == 1 && tok[0].chars().all(|c| c.is_ascii_digit()) {
            in_user = true;
        } else if depth == 2 && tok.len() >= 2 {
            match tok[0].to_ascii_lowercase().as_str() {
                "personaname" => persona = Some(tok[1].clone()),
                "accountname" => account = Some(tok[1].clone()),
                "mostrecent" => most_recent = tok[1] == "1",
                _ => {}
            }
        }
    }
    fallback
}

/// True when a process with this exact command name runs.
pub fn process_running(comm: &str) -> bool {
    let Ok(rd) = fs::read_dir("/proc") else { return false };
    rd.flatten().any(|e| {
        e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit())
            && fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == comm)
    })
}

pub fn card() -> AccountCard {
    let installed = native_steam().is_some() || flatpak_installed();
    let running = process_running("steam") || process_running("steamwebhelper");
    let name = vdf_candidates().iter().find_map(|p| fs::read_to_string(p).ok().and_then(|r| parse_loginusers_vdf(&r)));
    let state = match (&name, installed) {
        (_, false) => CardState::NotInstalled,
        (Some(_), true) => CardState::Connected,
        (None, true) => CardState::Idle,
    };
    AccountCard { kind: ProviderKind::Steam, state, name: name.unwrap_or_default(), detail: String::new(), running }
}

/// Opens Steam's friends list (starts Steam if needed).
pub fn open_friends() -> Result<(), String> {
    let mut cmd = if let Some(bin) = native_steam() {
        // Not when it is blocked in Favor Trust.
        let mut c = Command::new("favor-win");
        c.args(["start", "--", bin, "steam://open/friends"]);
        c
    } else if flatpak_installed() {
        let mut c = Command::new("flatpak");
        c.args(["run", FLATPAK_ID, "steam://open/friends"]);
        c
    } else {
        return Err("Steam is not installed".into());
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_most_recent_steam_user_from_loginusers_vdf() {
        let sample = r#"
"users"
{
	"76561198000000001"
	{
		"AccountName"		"olduser"
		"PersonaName"		"Old Persona"
		"MostRecent"		"0"
	}
	"76561198000000002"
	{
		"AccountName"		"gamer"
		"PersonaName"		"Gamer \"Pro\""
		"MostRecent"		"1"
	}
}
"#;
        assert_eq!(parse_loginusers_vdf(sample).as_deref(), Some("Gamer \"Pro\""));
    }

    #[test]
    fn falls_back_to_first_user() {
        let sample = "\"users\"\n{\n\"1\"\n{\n\"AccountName\" \"a\"\n}\n}\n";
        assert_eq!(parse_loginusers_vdf(sample).as_deref(), Some("a"));
        assert_eq!(parse_loginusers_vdf(""), None);
    }
}
