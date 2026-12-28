//! Xbox: talks to `xodus-service` over `$XDG_RUNTIME_DIR/xodus.sock`.
//!
//! Frame: magic `"JSDX"` (`0x5844534A`, LE), `u32` LE length, JSON; the reply is `u32` LE
//! length + JSON with `ok`.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

use super::{AccountCard, AchievementEntry, CardState, FriendEntry, InviteSession, PresenceState, ProviderKind};

const XODUS_JSON_MAGIC: u32 = 0x5844_534A;

fn socket_path() -> PathBuf {
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| {
        // SAFETY: getuid has no preconditions.
        format!("/run/user/{}", unsafe { libc::getuid() })
    });
    PathBuf::from(runtime).join("xodus.sock")
}

/// One request/reply on `sock` (`timeout` covers the Xbox Live round trip).
pub fn rpc_at(sock: &Path, req: &Value, timeout: Duration) -> Result<Value, String> {
    let mut stream = UnixStream::connect(sock).map_err(|e| format!("xodus-service: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    let mut frame = Vec::with_capacity(body.len() + 8);
    frame.extend_from_slice(&XODUS_JSON_MAGIC.to_le_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    stream.write_all(&frame).map_err(|e| e.to_string())?;
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).map_err(|e| e.to_string())?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > 8 * 1024 * 1024 {
        return Err(format!("xodus-service: bad reply length {len}"));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).map_err(|e| e.to_string())?;
    serde_json::from_slice(&buf).map_err(|e| e.to_string())
}

/// `rpc_at` on the user's socket; `Err` also for replies with `ok: false`.
fn call(req: Value, timeout: Duration) -> Result<Value, String> {
    let resp = rpc_at(&socket_path(), &req, timeout)?;
    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(resp)
    } else {
        Err(resp.get("error").and_then(Value::as_str).unwrap_or("xodus-service error").to_string())
    }
}

fn str_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Current Xbox account state.
pub fn card() -> AccountCard {
    let mut card = AccountCard { kind: ProviderKind::Xbox, state: CardState::Idle, name: String::new(), detail: String::new(), running: true };
    if !socket_path().exists() {
        card.state = CardState::NotInstalled;
        card.running = false;
        return card;
    }
    match rpc_at(&socket_path(), &json!({ "op": "account_status" }), Duration::from_secs(10)) {
        Ok(resp) if resp.get("connected").and_then(Value::as_bool) == Some(true) => {
            card.state = CardState::Connected;
            card.name = str_of(&resp, "gamertag");
        }
        // Not signed in: xodus answers `connected: false` (with an error about missing tokens).
        Ok(_) => {}
        Err(e) => {
            card.state = CardState::Error;
            card.detail = e;
        }
    }
    card
}

/// Starts the Microsoft sign-in in the browser (`xodus-cli login`).
pub fn start_sign_in() -> Result<(), String> {
    let cli = ["/usr/libexec/favoros/xodus-cli", "/usr/bin/xodus-cli"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .ok_or_else(|| "xodus-cli is not installed".to_string())?;
    Command::new(cli)
        .arg("login")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{cli}: {e}"))
}

fn parse_presence(s: &str) -> PresenceState {
    match s {
        "in_game" => PresenceState::InGame,
        "online" => PresenceState::Online,
        "away" => PresenceState::Away,
        _ => PresenceState::Offline,
    }
}

/// Parses the `list_friends` reply, online friends first.
pub fn parse_friends(resp: &Value) -> Vec<FriendEntry> {
    let mut out: Vec<FriendEntry> = resp
        .get("friends")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|f| {
                    let id = str_of(f, "id");
                    (!id.is_empty()).then(|| FriendEntry {
                        display_name: Some(str_of(f, "display_name")).filter(|s| !s.is_empty()).unwrap_or_else(|| id.clone()),
                        id,
                        presence: parse_presence(f.get("presence").and_then(Value::as_str).unwrap_or("offline")),
                        current_game: f.get("current_game").and_then(Value::as_str).map(str::to_string),
                        joinable: f.get("joinable").and_then(Value::as_bool).unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|f| {
        let rank = match f.presence {
            PresenceState::InGame => 0,
            PresenceState::Online => 1,
            PresenceState::Away => 2,
            PresenceState::Offline => 3,
        };
        (rank, f.display_name.to_lowercase())
    });
    out
}

pub fn friends() -> Result<Vec<FriendEntry>, String> {
    call(json!({ "op": "list_friends" }), Duration::from_secs(20)).map(|r| parse_friends(&r))
}

pub fn parse_achievements(resp: &Value) -> Vec<AchievementEntry> {
    resp.get("achievements")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| AchievementEntry {
                    id: str_of(a, "id"),
                    name: str_of(a, "name"),
                    description: str_of(a, "description"),
                    unlocked: a.get("unlocked").and_then(Value::as_bool).unwrap_or(false),
                    progress_percent: a.get("progress_percent").and_then(Value::as_u64).unwrap_or(0).min(100) as u8,
                    gamerscore: a.get("gamerscore").and_then(Value::as_u64).map(|n| n as u32),
                    title_name: str_of(a, "title_name"),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn achievements(title_id: Option<&str>) -> Result<Vec<AchievementEntry>, String> {
    call(json!({ "op": "list_achievements", "title_id": title_id.unwrap_or("") }), Duration::from_secs(20))
        .map(|r| parse_achievements(&r))
}

/// Invites `targets` (XUIDs) to the game's session; `Ok(n)` = invites Xbox Live accepted.
pub fn send_invite(targets: &[String], session: &InviteSession) -> Result<usize, String> {
    if targets.is_empty() {
        return Err("no players selected".into());
    }
    if !session.is_complete() {
        return Err("no multiplayer session".into());
    }
    let resp = call(
        json!({
            "op": "send_game_invite",
            "target_xuids": targets,
            "scid": session.service_config_id,
            "template_name": session.session_template_name,
            "session_name": session.session_id,
            "title_id": session.title_id,
            "invitation_text": session.invitation_text,
            "custom_activation_context": session.custom_activation_context,
        }),
        Duration::from_secs(30),
    )?;
    let sent = resp.get("sent").and_then(Value::as_u64).unwrap_or(0) as usize;
    if sent == 0 {
        return Err("Xbox Live accepted no invites".into());
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn friends_sorted_online_first() {
        let resp = json!({"ok": true, "friends": [
            {"id": "1", "display_name": "zed", "presence": "offline"},
            {"id": "2", "display_name": "amy", "presence": "in_game", "current_game": "Forza"},
            {"id": "3", "display_name": "Bob", "presence": "online", "joinable": true},
            {"id": "", "display_name": "broken"}
        ]});
        let f = parse_friends(&resp);
        assert_eq!(f.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["2", "3", "1"]);
        assert_eq!(f[0].current_game.as_deref(), Some("Forza"));
        assert!(f[1].joinable);
    }

    #[test]
    fn rpc_frame_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("xodus.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut head = [0u8; 8];
            s.read_exact(&mut head).unwrap();
            assert_eq!(u32::from_le_bytes(head[0..4].try_into().unwrap()), XODUS_JSON_MAGIC);
            let len = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
            let mut body = vec![0u8; len];
            s.read_exact(&mut body).unwrap();
            let req: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(req["op"], "account_status");
            let out = serde_json::to_vec(&json!({"ok": true, "connected": true, "gamertag": "Tester"})).unwrap();
            s.write_all(&(out.len() as u32).to_le_bytes()).unwrap();
            s.write_all(&out).unwrap();
        });
        let resp = rpc_at(&sock, &json!({"op": "account_status"}), Duration::from_secs(2)).unwrap();
        assert_eq!(resp["gamertag"], "Tester");
        server.join().unwrap();
    }

    #[test]
    fn invite_without_session_is_refused_locally() {
        assert!(send_invite(&["1".into()], &InviteSession::default()).is_err());
        assert!(send_invite(&[], &InviteSession::default()).is_err());
    }
}
