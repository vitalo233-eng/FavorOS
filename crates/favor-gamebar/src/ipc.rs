//! Unix domain socket IPC for Favor Game Bar (`/run/user/$UID/favor-gamebar.sock`).
//!
//! Serves three callers over a single JSON-line protocol:
//! 1. `favor-comp` / `favor-ctl` / CLI (`Toggle`, `Show`, `Hide`, `Status`, `SaveReplay`, `TakeScreenshot`)
//! 2. Wine GDK / `gamingtcui.dll` (`ShowSendGameInvite`, `ShowPlayerPicker`, `ShowProfileCard`,
//!    `ShowAchievements`, `ShowMessageDialog`, `ShowTextEntry`, `AcceptPendingInvite`)
//! 3. invite sources (`PushIncomingInvite`)
//!
//! One JSON line per connection, one JSON line back. Requests that need a decision from the
//! player (message dialog, text entry, player picker, send invite) are answered only when the
//! player answers in the bar, so their connections may stay open for minutes.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::accounts::IncomingInvite;

/// Resolves the per-user Favor Game Bar IPC socket path.
pub fn default_socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("FAVOR_GAMEBAR_SOCK") {
        if !explicit.is_empty() {
            return PathBuf::from(explicit);
        }
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| {
        // SAFETY: `getuid` has no preconditions and always returns the caller's UID.
        let uid = unsafe { libc::getuid() };
        format!("/run/user/{uid}")
    });
    PathBuf::from(runtime).join("favor-gamebar.sock")
}

/// Requests accepted by the Favor Game Bar IPC server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GameBarRequest {
    Toggle,
    Show,
    Hide,
    Status,
    SetPinnedHud {
        pinned: bool,
    },
    TakeScreenshot,
    SaveReplay,
    ShowSendGameInvite {
        title_id: Option<String>,
        service_config_id: Option<String>,
        session_template_name: Option<String>,
        session_id: Option<String>,
        invitation_text: Option<String>,
        custom_activation_context: Option<String>,
    },
    ShowPlayerPicker {
        prompt_text: String,
        candidates: Vec<String>,
        preselected: Vec<String>,
        min_selection: u32,
        max_selection: u32,
    },
    ShowPlayerProfileCard {
        target_player_id: String,
    },
    ShowAchievements {
        title_id: String,
    },
    ShowMessageDialog {
        title: String,
        content: String,
        buttons: Vec<String>,
        /// Index into `buttons` focused first.
        #[serde(default)]
        default_button: u32,
        /// Index answered when the player closes the dialog (Esc / B).
        #[serde(default)]
        cancel_button: Option<u32>,
    },
    ShowTextEntry {
        title: String,
        description: String,
        default_text: String,
        max_length: u32,
    },
    PushIncomingInvite {
        invite: IncomingInvite,
    },
    AcceptPendingInvite {
        invite_id: String,
    },
    PollPendingInvites,
}

/// Responses returned by the Favor Game Bar IPC server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GameBarResponse {
    Ok {
        #[serde(default)]
        visible: bool,
        #[serde(default)]
        hud_pinned: bool,
        #[serde(default)]
        replay_active: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Selection {
        selected_ids: Vec<String>,
    },
    DialogResult {
        button_index: u32,
    },
    TextResult {
        text: String,
    },
    PendingInvites {
        invites: Vec<IncomingInvite>,
    },
    Aborted,
    Error {
        message: String,
    },
}

/// Inbound IPC request paired with a one-shot reply channel.
pub struct IncomingIpcCommand {
    pub request: GameBarRequest,
    pub reply: mpsc::SyncSender<GameBarResponse>,
}

/// Sends a single request to a running Favor Game Bar instance.
pub fn send_request(path: &Path, req: &GameBarRequest) -> Result<GameBarResponse, String> {
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("failed to connect to {}: {e}", path.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("failed to write IPC request: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|e| format!("failed to read IPC response: {e}"))?;
    serde_json::from_str(resp_line.trim())
        .map_err(|e| format!("invalid IPC response JSON: {e}"))
}

impl GameBarRequest {
    /// True for requests answered by the player, not right away.
    pub fn waits_for_player(&self) -> bool {
        matches!(
            self,
            Self::ShowMessageDialog { .. }
                | Self::ShowTextEntry { .. }
                | Self::ShowPlayerPicker { .. }
                | Self::ShowSendGameInvite { .. }
        )
    }
}

/// Most simultaneous client connections (each holds a thread).
const MAX_CLIENTS: usize = 32;

/// Spawns the background Unix socket listener feeding commands into `tx`; `wake` is called
/// after each command so the UI loop picks it up at once. The caller must hold the
/// single-instance lock: an existing socket file is treated as stale and replaced.
pub fn spawn_ipc_server(
    path: PathBuf,
    tx: mpsc::Sender<IncomingIpcCommand>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Result<thread::JoinHandle<()>, String> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::remove_file(&path);
    let bound = favor_config::sock::bind_private(&path);
    let listener = bound.map_err(|e| format!("failed to bind {}: {e}", path.display()))?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));

    let handle = thread::Builder::new()
        .name("favor-gamebar-ipc".into())
        .spawn(move || {
            let active = Arc::new(AtomicUsize::new(0));
            for conn in listener.incoming() {
                let Ok(stream) = conn else {
                    continue;
                };
                if active.load(Ordering::Relaxed) >= MAX_CLIENTS {
                    continue; // dropped: the client sees EOF
                }
                active.fetch_add(1, Ordering::Relaxed);
                let (tx_clone, wake, active) = (tx.clone(), wake.clone(), active.clone());
                thread::spawn(move || {
                    handle_client(stream, tx_clone, wake.as_ref());
                    active.fetch_sub(1, Ordering::Relaxed);
                });
            }
        })
        .map_err(|e| format!("failed to spawn IPC thread: {e}"))?;
    Ok(handle)
}

fn handle_client(mut stream: UnixStream, tx: mpsc::Sender<IncomingIpcCommand>, wake: &(dyn Fn() + Send + Sync)) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut line = String::new();
    let read_res = {
        let mut reader = BufReader::new(&stream);
        reader.read_line(&mut line)
    };
    if read_res.is_err() || line.trim().is_empty() {
        return;
    }
    let resp = match serde_json::from_str::<GameBarRequest>(line.trim()) {
        Ok(request) => {
            let wait = if request.waits_for_player() { Duration::from_secs(15 * 60) } else { Duration::from_secs(10) };
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx.send(IncomingIpcCommand { request, reply: reply_tx }).is_ok() {
                wake();
                reply_rx
                    .recv_timeout(wait)
                    .unwrap_or(GameBarResponse::Error {
                        message: "gamebar handler timed out".into(),
                    })
            } else {
                GameBarResponse::Error {
                    message: "gamebar shutting down".into(),
                }
            }
        }
        Err(e) => GameBarResponse::Error {
            message: format!("malformed request: {e}"),
        },
    };
    if let Ok(mut out) = serde_json::to_string(&resp) {
        out.push('\n');
        let _ = stream.write_all(out.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_roundtrip_toggle_and_player_picker() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("gamebar-test.sock");
        let (tx, rx) = mpsc::channel::<IncomingIpcCommand>();
        let _srv = spawn_ipc_server(sock.clone(), tx, Arc::new(|| {})).unwrap();

        let worker = thread::spawn(move || {
            for _ in 0..2 {
                let cmd = rx.recv().unwrap();
                match cmd.request {
                    GameBarRequest::Toggle => {
                        let _ = cmd.reply.send(GameBarResponse::Ok {
                            visible: true,
                            hud_pinned: false,
                            replay_active: false,
                            message: None,
                        });
                    }
                    GameBarRequest::ShowPlayerPicker { candidates, .. } => {
                        let _ = cmd.reply.send(GameBarResponse::Selection {
                            selected_ids: candidates.into_iter().take(1).collect(),
                        });
                    }
                    _ => {}
                }
            }
        });

        let r1 = send_request(&sock, &GameBarRequest::Toggle).unwrap();
        assert!(matches!(r1, GameBarResponse::Ok { visible: true, .. }));

        let r2 = send_request(
            &sock,
            &GameBarRequest::ShowPlayerPicker {
                prompt_text: "Invite friends".into(),
                candidates: vec!["2535400000000001".into(), "2535400000000002".into()],
                preselected: vec![],
                min_selection: 1,
                max_selection: 4,
            },
        )
        .unwrap();
        assert_eq!(
            r2,
            GameBarResponse::Selection {
                selected_ids: vec!["2535400000000001".into()]
            }
        );
        worker.join().unwrap();
    }
}
