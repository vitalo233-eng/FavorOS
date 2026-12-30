use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use smithay::{
    desktop::space::SpaceElement,
    output::Mode as OutputMode,
    reexports::{
        calloop::{
            generic::Generic, Interest, LoopHandle, Mode as TriggerMode, PostAction, Readiness,
            RegistrationToken,
        },
        rustix::{net::sockopt::socket_peercred, process::geteuid},
    },
};
use tracing::{debug, info, warn};

use crate::{
    display::{parse_output_command, OutputCommand},
    state::{Backend, FavorState},
    supervisor::split_command,
    wm::SnapZone,
};

const MAX_READ_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutCommand {
    Next,
    Index(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub enum IpcCommand {
    Screenshot(PathBuf),
    /// The active window, scrolled; the long picture goes to the place of this one.
    LongScreenshot(PathBuf),
    /// The bar of a screen recording.
    RecordPanel,
    /// Unlock the built-in lock screen (the remote session manager, after its own sign-in).
    Unlock,
    /// Lock the screen (same as Super+L).
    Lock,
    /// Ends the shell so the session starts anew (favor-init brings it back up): for settings
    /// read at start, like the shell's graphics card. Open programs are closed.
    RestartSession,
    /// `screens [extend|mirror]`: several monitors as one wide desktop or the same picture.
    Screens(Option<bool>),
    Stats,
    Status,
    Outputs,
    Output(OutputCommand),
    OutputConfirm,
    OutputRevert,
    Layout(LayoutCommand),
    /// `remote-help start <token> view|control <name>` answers `ok <port>`; `remote-help stop`.
    RemoteHelp(Option<(String, bool, String)>),
    Subscribe,
    Windows,
    /// A program records a key combination (Settings → Keyboard): while its window has the
    /// keyboard, system shortcuts and the layout switch go to it. `None` ends it.
    CaptureKeys(Option<u32>),
    Exec(String),
    Workspace(u32),
    Focus(u64),
    /// Tablet mode: on, off, or the other one.
    TabletMode(Option<bool>),
    /// `type <text>`: into the text field that has the keys.
    Type(String),
    /// `word <old>TAB<new>`: the word before the cursor gives way to another.
    /// `word-back <old>TAB<new>TAB<code>`: a correction is taken back; the sign after it stays.
    Word { old: String, new: String, back: bool },
    /// `word-new <0|1> <word>`: a word drawn in one stroke. Whether a space goes before it the text
    /// says, or the keyboard, if the program keeps it to itself.
    NewWord { word: String, near: bool },
    /// The on-screen keyboard: come, go away, the other of the two.
    ScreenKeyboard(Option<bool>),
    Close(u64),
    Maximize(u64),
    /// The menu of a window, as Alt+Space opens it.
    WindowMenu(u64),
    Bubble(u64),
    Hint(String),
    Minimize(u64),
    Snap(u64, Option<SnapZone>),
    MoveWorkspace(u64, u32),
    /// `brightness` lists the displays as `name<TAB>percent` lines;
    /// `brightness <index|all> <percent>` sets one display or all of them.
    Brightness(Option<(Option<usize>, f32)>),
    /// `overview [windows|apps|close]` — open/close the overview (tests, scripts, hot keys).
    Overview(i32),
    /// `key <evdev code> [shift] [ctrl] [alt] [super] [altgr]` — types one chord into the focused
    /// window (on-screen keyboard).
    Key(u32, Vec<u32>),
    /// `clipboard paste|delete|pin <id>`, `clipboard clear`, `clipboard type <text>`.
    Clipboard(ClipCommand),
    /// `launch-feedback <id>` — start cursor launch indicator for external launchers.
    LaunchFeedback(String),
    /// `launch-feedback-done <id>` — finish cursor launch indicator for `<id>`.
    LaunchFeedbackDone(String),
    /// `tablet-state` — live pen/pad telemetry JSON for Settings Pen Test Pad.
    TabletState,
    /// `tablet-list` — connected tablets (`name\twidth_mm\theight_mm\toutput\trelative`).
    TabletList,
    /// `tablet-calibrate [name]` — opens the pen calibration on the tablet's screen.
    TabletCalibrate(String),
    /// `pen-connect` — the card that looks for the pen and connects it.
    PenConnect,
    /// `finger-spot <on|off>`: Settings adds a finger to a reader under the screen.
    FingerSpot(bool),
    /// `tablet-gestures` — teaches the gestures of tablet mode again.
    TabletGestures,
    /// `feel [sample] <what>` — a finger did this in a program; `sample` for Settings.
    Feel(crate::feel::Feel, bool),
    /// `feel` — what was felt lately.
    Felt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipCommand {
    /// The text of the clipboard editor.
    Edited,
    Paste(u64),
    Delete(u64),
    Pin(u64),
    Clear,
    Type(String),
    /// `clipboard files copy|cut <uri>...`: files from Files.
    Files(bool, Vec<String>),
    /// `clipboard drag <uri>...`: files dragged out of the Files window.
    Drag(Vec<String>),
}

/// evdev codes of the modifiers accepted by `key`.
fn modifier_code(name: &str) -> Option<u32> {
    Some(match name {
        "shift" => 42,
        "ctrl" => 29,
        "alt" => 56,
        "super" => 125,
        "altgr" => 100,
        _ => return None,
    })
}

/// Resolve the control socket path: `$XDG_RUNTIME_DIR/favor-comp.sock` or `/run/favor-comp.sock`.
pub fn default_socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir).join("favor-comp.sock");
        }
    }
    PathBuf::from("/run/favor-comp.sock")
}

/// Parse one line of the text IPC protocol into a typed command.
pub fn parse_command(line: &str) -> Result<IpcCommand, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty command".to_string());
    }

    let (cmd, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };

    match cmd {
        "unlock" => Ok(IpcCommand::Unlock),
        "lock" => Ok(IpcCommand::Lock),
        "restart-session" => Ok(IpcCommand::RestartSession),
        "screens" => match rest.trim() {
            "" => Ok(IpcCommand::Screens(None)),
            "extend" => Ok(IpcCommand::Screens(Some(false))),
            "mirror" => Ok(IpcCommand::Screens(Some(true))),
            _ => Err("usage: screens [extend|mirror]".to_string()),
        },
        "screenshot" => {
            if rest.is_empty() {
                Err("usage: screenshot <path.png>".to_string())
            } else {
                Ok(IpcCommand::Screenshot(PathBuf::from(rest)))
            }
        }
        "record-panel" => Ok(IpcCommand::RecordPanel),
        "long-screenshot" if !rest.is_empty() => Ok(IpcCommand::LongScreenshot(PathBuf::from(rest))),
        "stats" => {
            if rest.is_empty() {
                Ok(IpcCommand::Stats)
            } else {
                Err("stats takes no arguments".to_string())
            }
        }
        "status" => {
            if rest.is_empty() {
                Ok(IpcCommand::Status)
            } else {
                Err("status takes no arguments".to_string())
            }
        }
        "outputs" => {
            if rest.is_empty() {
                Ok(IpcCommand::Outputs)
            } else {
                Err("outputs takes no arguments".to_string())
            }
        }
        "output" => parse_output_command(rest).map(IpcCommand::Output),
        "output-confirm" => {
            if rest.is_empty() {
                Ok(IpcCommand::OutputConfirm)
            } else {
                Err("output-confirm takes no arguments".to_string())
            }
        }
        "output-revert" => {
            if rest.is_empty() {
                Ok(IpcCommand::OutputRevert)
            } else {
                Err("output-revert takes no arguments".to_string())
            }
        }
        "layout" => {
            let mut parts = rest.split_whitespace();
            let Some(arg) = parts.next() else {
                return Err("usage: layout <next|index>".to_string());
            };
            if parts.next().is_some() {
                return Err("usage: layout <next|index>".to_string());
            }
            if arg.eq_ignore_ascii_case("next") {
                Ok(IpcCommand::Layout(LayoutCommand::Next))
            } else {
                let idx = arg
                    .parse::<u32>()
                    .map_err(|_| format!("invalid layout index: {arg}"))?;
                Ok(IpcCommand::Layout(LayoutCommand::Index(idx)))
            }
        }
        "remote-help" => {
            let mut p = rest.splitn(4, ' ');
            match (p.next(), p.next(), p.next(), p.next()) {
                (Some("stop"), None, ..) => Ok(IpcCommand::RemoteHelp(None)),
                (Some("start"), Some(t), Some(m @ ("view" | "control")), name) => {
                    Ok(IpcCommand::RemoteHelp(Some((t.into(), m == "view", name.unwrap_or("").chars().filter(|c| !c.is_control()).take(40).collect()))))
                }
                _ => Err("usage: remote-help start <token> view|control <name> | stop".to_string()),
            }
        }
        "subscribe" => {
            if rest.is_empty() {
                Ok(IpcCommand::Subscribe)
            } else {
                Err("subscribe takes no arguments".to_string())
            }
        }
        "capture-keys" => match rest {
            "off" => Ok(IpcCommand::CaptureKeys(None)),
            pid => pid.parse().map(|p| IpcCommand::CaptureKeys(Some(p))).map_err(|_| "usage: capture-keys <pid> | off".to_string()),
        },
        "windows" => {
            if rest.is_empty() {
                Ok(IpcCommand::Windows)
            } else {
                Err("windows takes no arguments".to_string())
            }
        }
        "exec" => {
            if rest.is_empty() {
                Err("usage: exec <command>".to_string())
            } else {
                Ok(IpcCommand::Exec(rest.to_string()))
            }
        }
        "launch-feedback" => {
            if rest.is_empty() {
                Err("usage: launch-feedback <id>".to_string())
            } else {
                Ok(IpcCommand::LaunchFeedback(rest.to_string()))
            }
        }
        "launch-feedback-done" => {
            if rest.is_empty() {
                Err("usage: launch-feedback-done <id>".to_string())
            } else {
                Ok(IpcCommand::LaunchFeedbackDone(rest.to_string()))
            }
        }
        "clipboard" => {
            let (sub, arg) = match rest.find(char::is_whitespace) {
                Some(i) => (&rest[..i], rest[i..].trim_start()),
                None => (rest, ""),
            };
            let id = || arg.trim().parse::<u64>().map_err(|_| "usage: clipboard paste|delete|pin <id>".to_string());
            Ok(IpcCommand::Clipboard(match sub {
                "paste" => ClipCommand::Paste(id()?),
                "delete" => ClipCommand::Delete(id()?),
                "pin" => ClipCommand::Pin(id()?),
                "clear" => ClipCommand::Clear,
                "edited" => ClipCommand::Edited,
                "type" if !arg.is_empty() => ClipCommand::Type(arg.to_string()),
                "files" => {
                    let mut it = arg.split_whitespace();
                    let cut = match it.next() {
                        Some("copy") => false,
                        Some("cut") => true,
                        _ => return Err("usage: clipboard files copy|cut <file-uri>...".to_string()),
                    };
                    let uris: Vec<String> = it.filter(|u| u.starts_with("file://")).map(str::to_string).collect();
                    if uris.is_empty() {
                        return Err("usage: clipboard files copy|cut <file-uri>...".to_string());
                    }
                    ClipCommand::Files(cut, uris)
                }
                "drag" => {
                    let uris: Vec<String> = arg.split_whitespace().filter(|u| u.starts_with("file://")).map(str::to_string).collect();
                    if uris.is_empty() {
                        return Err("usage: clipboard drag <file-uri>...".to_string());
                    }
                    ClipCommand::Drag(uris)
                }
                _ => return Err("usage: clipboard paste|delete|pin <id> | clear | type <text>".to_string()),
            }))
        }
        "key" => {
            let mut parts = rest.split_whitespace();
            let code: u32 = parts
                .next()
                .and_then(|c| c.parse().ok())
                .filter(|c| *c > 0 && *c < 0x300)
                .ok_or_else(|| "usage: key <evdev code> [shift|ctrl|alt|super|altgr]...".to_string())?;
            let mods = parts
                .map(|m| modifier_code(m).ok_or_else(|| format!("unknown modifier {m}")))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(IpcCommand::Key(code, mods))
        }
        "word" => match rest.split_once('\t') {
            Some((old, new)) if !old.is_empty() => Ok(IpcCommand::Word { old: old.into(), new: new.into(), back: false }),
            _ => Err("usage: word <old>TAB<new>".to_string()),
        },
        "word-back" => match rest.split('\t').collect::<Vec<_>>()[..] {
            [old, new, sign] => {
                let sign = sign.parse().ok().and_then(char::from_u32).ok_or("not a sign")?;
                Ok(IpcCommand::Word { old: format!("{old}{sign}"), new: format!("{new}{sign}"), back: true })
            }
            _ => Err("usage: word-back <old>TAB<new>TAB<code>".to_string()),
        },
        "word-erase" if !rest.is_empty() => Ok(IpcCommand::Word { old: rest.into(), new: String::new(), back: true }),
        "word-new" => match rest.split_once(' ') {
            Some((near, word)) if !word.is_empty() => Ok(IpcCommand::NewWord { word: word.into(), near: near == "1" }),
            _ => Err("usage: word-new <0|1> <word>".to_string()),
        },
        "type" if !rest.is_empty() => Ok(IpcCommand::Type(rest.to_string())),
        "tablet-state" => Ok(IpcCommand::TabletState),
        "tablet-list" => Ok(IpcCommand::TabletList),
        "tablet-gestures" => Ok(IpcCommand::TabletGestures),
        "feel" => {
            let what = rest.trim();
            if what.is_empty() {
                return Ok(IpcCommand::Felt);
            }
            let (what, sample) = what.strip_prefix("sample ").map_or((what, false), |w| (w, true));
            crate::feel::Feel::parse(what).map(|w| IpcCommand::Feel(w, sample)).ok_or_else(|| format!("unknown touch: {what}"))
        }
        "finger-spot" => match rest.trim() {
            "on" => Ok(IpcCommand::FingerSpot(true)),
            "off" => Ok(IpcCommand::FingerSpot(false)),
            _ => Err("usage: finger-spot <on|off>".to_string()),
        },
        "pen-connect" => Ok(IpcCommand::PenConnect),
        "tablet-calibrate" => Ok(IpcCommand::TabletCalibrate(rest.trim().to_string())),
        "overview" => match rest.trim() {
            "" | "windows" => Ok(IpcCommand::Overview(0)),
            "apps" => Ok(IpcCommand::Overview(1)),
            "close" => Ok(IpcCommand::Overview(-1)),
            other => Err(format!("usage: overview [windows|apps|close], got {other}")),
        },
        "workspace" => {
            let mut parts = rest.split_whitespace();
            let Some(ws_str) = parts.next() else {
                return Err("usage: workspace <n>".to_string());
            };
            if parts.next().is_some() {
                return Err("usage: workspace <n>".to_string());
            }
            let ws = ws_str
                .parse::<u32>()
                .map_err(|_| format!("invalid workspace number: {ws_str}"))?;
            Ok(IpcCommand::Workspace(ws))
        }
        "focus" => parse_window_id_cmd("focus", rest).map(IpcCommand::Focus),
        "touch-mode" | "tablet-mode" => match rest.trim() {
            "on" => Ok(IpcCommand::TabletMode(Some(true))),
            "off" => Ok(IpcCommand::TabletMode(Some(false))),
            "toggle" => Ok(IpcCommand::TabletMode(None)),
            _ => Err("usage: touch-mode <on|off|toggle>".to_string()),
        },
        "screen-keyboard" => match rest.trim() {
            "show" => Ok(IpcCommand::ScreenKeyboard(Some(true))),
            "hide" => Ok(IpcCommand::ScreenKeyboard(Some(false))),
            "toggle" => Ok(IpcCommand::ScreenKeyboard(None)),
            _ => Err("usage: screen-keyboard <show|hide|toggle>".to_string()),
        },
        "close" => parse_window_id_cmd("close", rest).map(IpcCommand::Close),
        "bubble" => parse_window_id_cmd("bubble", rest).map(IpcCommand::Bubble),
        "hint" if !rest.trim().is_empty() => Ok(IpcCommand::Hint(rest.trim().chars().take(200).collect())),
        "hint" => Err("usage: hint <text>".to_string()),
        "window-menu" => parse_window_id_cmd("window-menu", rest).map(IpcCommand::WindowMenu),
        "maximize" => parse_window_id_cmd("maximize", rest).map(IpcCommand::Maximize),
        "minimize" => parse_window_id_cmd("minimize", rest).map(IpcCommand::Minimize),
        "snap" => {
            let mut parts = rest.split_whitespace();
            let (Some(id_str), Some(zone_str)) = (parts.next(), parts.next()) else {
                return Err(
                    "usage: snap <id> <left|right|top-left|top-right|bottom-left|bottom-right|maximize|none>"
                        .to_string(),
                );
            };
            if parts.next().is_some() {
                return Err(
                    "usage: snap <id> <left|right|top-left|top-right|bottom-left|bottom-right|maximize|none>"
                        .to_string(),
                );
            }
            let id = id_str
                .parse::<u64>()
                .map_err(|_| format!("invalid window id: {id_str}"))?;
            let zone = match zone_str.to_ascii_lowercase().as_str() {
                "none" | "float" | "restore" => None,
                other => Some(
                    SnapZone::parse(other)
                        .ok_or_else(|| format!("unknown snap zone: {zone_str}"))?,
                ),
            };
            Ok(IpcCommand::Snap(id, zone))
        }
        "move" => {
            let mut parts = rest.split_whitespace();
            let (Some(id_str), Some(ws_str)) = (parts.next(), parts.next()) else {
                return Err("usage: move <id> <ws>".to_string());
            };
            if parts.next().is_some() {
                return Err("usage: move <id> <ws>".to_string());
            }
            let id = id_str
                .parse::<u64>()
                .map_err(|_| format!("invalid window id: {id_str}"))?;
            let ws = ws_str
                .parse::<u32>()
                .map_err(|_| format!("invalid workspace number: {ws_str}"))?;
            Ok(IpcCommand::MoveWorkspace(id, ws))
        }
        "brightness" => {
            let mut parts = rest.split_whitespace();
            match (parts.next(), parts.next()) {
                (None, _) => Ok(IpcCommand::Brightness(None)),
                (Some(which), Some(pct)) => {
                    let pct = pct
                        .parse::<f32>()
                        .map_err(|_| format!("invalid percent: {pct}"))?;
                    let index = match which {
                        "all" => None,
                        n => Some(n.parse::<usize>().map_err(|_| format!("invalid display: {n}"))?),
                    };
                    Ok(IpcCommand::Brightness(Some((index, pct))))
                }
                _ => Err("usage: brightness [<index|all> <percent>]".to_string()),
            }
        }
        other => Err(format!("unknown command: {other}")),
    }
}

fn parse_window_id_cmd(name: &str, rest: &str) -> Result<u64, String> {
    let mut parts = rest.split_whitespace();
    let Some(id_str) = parts.next() else {
        return Err(format!("usage: {name} <id>"));
    };
    if parts.next().is_some() {
        return Err(format!("usage: {name} <id>"));
    }
    id_str
        .parse::<u64>()
        .map_err(|_| format!("invalid window id: {id_str}"))
}

#[derive(Debug)]
struct IpcClient {
    stream: UnixStream,
    read_buf: Vec<u8>,
    write_buf: VecDeque<u8>,
    read_eof: bool,
    write_interest: bool,
    subscribed: bool,
    token: Option<RegistrationToken>,
}

impl IpcClient {
    fn queue_response(&mut self, response: &str) {
        self.write_buf.extend(response.as_bytes());
        self.write_buf.push_back(b'\n');
    }

    fn try_flush(&mut self) -> io::Result<()> {
        while !self.write_buf.is_empty() {
            let (front, _) = self.write_buf.as_slices();
            if front.is_empty() {
                self.write_buf.make_contiguous();
                continue;
            }
            match self.stream.write(front) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "IPC socket closed during write",
                    ));
                }
                Ok(n) => {
                    self.write_buf.drain(..n);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}

/// Non-blocking Unix socket IPC state embedded into `FavorState`.
#[derive(Debug)]
pub struct IpcState {
    socket_path: Option<PathBuf>,
    next_client_id: u64,
    clients: HashMap<u64, IpcClient>,
}

impl Drop for IpcState {
    fn drop(&mut self) {
        if let Some(path) = self.socket_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl IpcState {
    /// Inactive IPC state for headless protocol tests.
    pub fn disabled() -> Self {
        Self {
            socket_path: None,
            next_client_id: 1,
            clients: HashMap::new(),
        }
    }

    /// Bind the control Unix socket and register it with calloop.
    pub fn start<BackendData: Backend + 'static>(
        handle: &LoopHandle<'static, FavorState<BackendData>>,
    ) -> Self {
        let path = default_socket_path();
        let listener = match bind_secured_listener(&path) {
            Ok(listener) => listener,
            Err(err) => {
                warn!(path = %path.display(), "Failed to bind secured IPC socket: {err}");
                return Self {
                    socket_path: None,
                    next_client_id: 1,
                    clients: HashMap::new(),
                };
            }
        };

        let insert_res = handle.insert_source(
            Generic::new(listener, Interest::READ, TriggerMode::Level),
            |_, listener, state: &mut FavorState<BackendData>| {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => accept_client(state, stream),
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            warn!("IPC accept error: {err}");
                            break;
                        }
                    }
                }
                Ok(PostAction::Continue)
            },
        );

        start_open_requests(handle);

        match insert_res {
            Ok(_) => {
                info!(path = %path.display(), "Listening on control IPC socket");
                Self {
                    socket_path: Some(path),
                    next_client_id: 1,
                    clients: HashMap::new(),
                }
            }
            Err(err) => {
                warn!("Failed to register IPC listener in calloop: {err}");
                let _ = std::fs::remove_file(&path);
                Self {
                    socket_path: None,
                    next_client_id: 1,
                    clients: HashMap::new(),
                }
            }
        }
    }

    fn alloc_client_id(&mut self) -> u64 {
        let id = self.next_client_id;
        self.next_client_id = self.next_client_id.wrapping_add(1).max(1);
        id
    }
}

/// Listens for system windows started without rights that ask to be started as the system
/// (see `favor_config::open_request`). Open to everyone: a request can only name one of the
/// system's own windows and one full path, nothing the person could not open from the dock.
fn start_open_requests<BackendData: Backend + 'static>(handle: &LoopHandle<'static, FavorState<BackendData>>) {
    // SAFETY: geteuid is always safe. A shell without rights has nothing to give.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let path = Path::new(favor_config::open_request::SOCKET);
    let _ = std::fs::remove_file(path);
    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(err) => {
            warn!(path = %path.display(), "open requests: {err}");
            return;
        }
    };
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666));
    let _ = listener.set_nonblocking(true);
    let res = handle.insert_source(
        Generic::new(listener, Interest::READ, TriggerMode::Level),
        |_, listener, state: &mut FavorState<BackendData>| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        use std::io::Read;
                        // One short line, sent at once: a slow or silent sender is dropped.
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(150)));
                        let mut buf = Vec::new();
                        let _ = (&stream).take(64 * 1024).read_to_end(&mut buf);
                        let request = String::from_utf8_lossy(&buf).into_owned();
                        if request == favor_config::open_request::FRONT_ANDROID {
                            if asked_by_session_user(&stream) {
                                let _ = (&stream).write_all(front_android(state).as_bytes());
                            }
                            continue;
                        }
                        if let Some(how) = request.trim_end().strip_prefix(favor_config::open_request::SCREENSHOT) {
                            if asked_by_session_user(&stream) {
                                let uid = socket_peercred(&stream).map_or(0, |c| c.uid.as_raw());
                                state.take_picture_for_program(how, uid, stream);
                            }
                            continue;
                        }
                        if let Some(list) = request.strip_prefix(favor_config::open_request::HOTKEYS) {
                            if asked_by_session_user(&stream) {
                                state.hotkeys.add(stream, list);
                            }
                            continue;
                        }
                        if let Some(line) = request.trim_end().strip_prefix(favor_config::open_request::LINK_INPUT) {
                            if asked_by_session_user(&stream) {
                                if let Ok(c) = socket_peercred(&stream) {
                                    state.start_link_input(line, c.uid.as_raw(), c.pid.as_raw_pid());
                                }
                            }
                            continue;
                        }
                        if let Some(path) = request.trim_end().strip_prefix(favor_config::open_request::WALLPAPER) {
                            let home = favor_config::session_account().map(|a| std::path::PathBuf::from(a.3));
                            let kept = home.is_some_and(|h| favor_config::open_request::is_kept_wallpaper(path, &h));
                            if kept && asked_by_session_user(&stream) {
                                let root = state.wm.config_root().to_path_buf();
                                let mut s = favor_config::Settings::load(&root);
                                s.appearance.wallpaper_image = path.to_string();
                                let _ = (&stream).write_all(if s.save(&root).is_ok() { b"ok" } else { b"no" });
                            }
                            continue;
                        }
                        if let Some(line) = request.trim_end().strip_prefix(favor_config::open_request::DIALOG_OF) {
                            let of = line.split_once('\t').and_then(|(p, w)| Some((p.parse().ok()?, w)));
                            if let Some((pid, parent)) = of.filter(|_| asked_by_session_user(&stream)) {
                                state.dialog_of_program(pid, parent);
                            }
                            continue;
                        }
                        if let Some(list) = request.strip_prefix(favor_config::open_request::DRAG_FILES) {
                            if let Some(c) = socket_peercred(&stream).ok().filter(|_| asked_by_session_user(&stream)) {
                                let uris = favor_config::open_request::dragged_files(list);
                                let answer = match state.start_file_drag_of(c.pid.as_raw_pid(), uris) {
                                    Ok(()) => "ok",
                                    Err(why) => {
                                        warn!(why, "a program drags files");
                                        "no"
                                    }
                                };
                                let _ = (&stream).write_all(answer.as_bytes());
                            }
                            continue;
                        }
                        if request == favor_config::open_request::PROGRAMS_OPEN {
                            if asked_by_session_user(&stream) {
                                let wm = &state.wm;
                                let line = |e: &crate::wm::WmWindow| {
                                    let word = if wm.is_window_active(e.id) { "front" } else { "window" };
                                    format!("{word}\t{}\n", e.window.app_id_and_title().0.replace(char::is_control, " "))
                                };
                                let list: String = wm.windows.iter().map(line).collect();
                                let _ = (&stream).write_all(list.as_bytes());
                            }
                            continue;
                        }
                        if request == favor_config::open_request::RECORD_KEYS {
                            // Settings, a system window, asks as root.
                            let cred = socket_peercred(&stream).ok();
                            let root = cred.as_ref().is_some_and(|c| c.uid.is_root());
                            if let Some(c) = cred.filter(|_| root || asked_by_session_user(&stream)) {
                                state.record_hotkey(stream, c.pid.as_raw_nonzero().get());
                            }
                            continue;
                        }
                        match favor_config::open_request::command_for(&request) {
                            Ok(argv) => {
                                info!(?argv, "open request");
                                state.spawn_shell_command(&argv);
                            }
                            Err(why) => warn!(why, "open request refused"),
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            Ok(PostAction::Continue)
        },
    );
    if let Err(err) = res {
        warn!("open requests: {err}");
    }
}

/// What is on the screen is the business of the person signed in, not of other users of the PC.
fn asked_by_session_user(stream: &UnixStream) -> bool {
    let Ok(cred) = socket_peercred(stream) else { return false };
    let root = favor_config::favor_root();
    let login = favor_config::users::session_login(&root).unwrap_or_else(|| favor_config::users::primary_login(&root));
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    favor_config::users::parse_passwd(&passwd)
        .iter()
        .any(|e| e.login == login && e.uid == cred.uid.as_raw())
}

/// The window in front if it is of an Android program: the game bar offers to press its screen
/// with keys. Other windows stay unnamed.
fn front_android<BackendData: Backend>(state: &FavorState<BackendData>) -> String {
    let active = state.wm.windows.iter().find(|e| state.wm.is_window_active(e.id));
    active
        .filter(|e| e.window.app_id_and_title().0.starts_with("favordroid-"))
        .map(|e| format_window(state, e))
        .unwrap_or_default()
}

/// Binds a Unix control socket, enforces explicit `0600` permissions (independent of umask),
/// and puts the listener into non-blocking mode.
fn bind_secured_listener(path: &Path) -> io::Result<UnixListener> {
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    let bound = favor_config::sock::bind_private(path);
    let listener = bound?;
    if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_file(path);
        return Err(err);
    }
    if let Err(err) = listener.set_nonblocking(true) {
        let _ = std::fs::remove_file(path);
        return Err(err);
    }
    Ok(listener)
}

/// Returns `true` when `peer_uid` is authorized to talk to the compositor control socket
/// (same UID as the session compositor, or root UID 0).
fn is_peer_uid_allowed(peer_uid: u32, session_uid: u32) -> bool {
    peer_uid == session_uid || peer_uid == 0
}

/// Verifies `SO_PEERCRED` on an accepted IPC client stream.
fn verify_peer_credentials(stream: &UnixStream) -> Result<u32, String> {
    let cred = socket_peercred(stream).map_err(|err| format!("SO_PEERCRED failed: {err}"))?;
    let peer_uid = cred.uid.as_raw();
    let session_uid = geteuid().as_raw();
    if is_peer_uid_allowed(peer_uid, session_uid) {
        Ok(peer_uid)
    } else {
        Err(format!(
            "unauthorized peer uid {peer_uid} (expected {session_uid} or 0)"
        ))
    }
}

fn accept_client<BackendData: Backend + 'static>(state: &mut FavorState<BackendData>, stream: UnixStream) {
    if let Err(reason) = verify_peer_credentials(&stream) {
        warn!("Rejected IPC client: {reason}");
        return;
    }
    if let Err(err) = stream.set_nonblocking(true) {
        warn!("Failed to set IPC client non-blocking: {err}");
        return;
    }

    let source_stream = match stream.try_clone() {
        Ok(cloned) => cloned,
        Err(err) => {
            warn!("Failed to clone IPC client stream: {err}");
            return;
        }
    };

    let client_id = state.ipc.alloc_client_id();
    let token = match register_client_source(&state.handle, client_id, source_stream, Interest::READ) {
        Ok(token) => token,
        Err(err) => {
            warn!("Failed to register IPC client source: {err}");
            return;
        }
    };

    state.ipc.clients.insert(
        client_id,
        IpcClient {
            stream,
            read_buf: Vec::new(),
            write_buf: VecDeque::new(),
            read_eof: false,
            write_interest: false,
            subscribed: false,
            token: Some(token),
        },
    );
    debug!(client_id, "Accepted IPC client");
}

fn register_client_source<BackendData: Backend + 'static>(
    handle: &LoopHandle<'static, FavorState<BackendData>>,
    client_id: u64,
    stream: UnixStream,
    interest: Interest,
) -> Result<RegistrationToken, smithay::reexports::calloop::InsertError<Generic<UnixStream>>> {
    handle.insert_source(
        Generic::new(stream, interest, TriggerMode::Level),
        move |readiness, _, state: &mut FavorState<BackendData>| {
            Ok(handle_client_event(state, client_id, readiness))
        },
    )
}

fn handle_client_event<BackendData: Backend + 'static>(
    state: &mut FavorState<BackendData>,
    client_id: u64,
    readiness: Readiness,
) -> PostAction {
    let mut lines = Vec::new();
    let mut fatal_error = false;
    let mut overflow = false;

    if readiness.readable {
        if let Some(client) = state.ipc.clients.get_mut(&client_id) {
            let mut chunk = [0u8; 4096];
            loop {
                match client.stream.read(&mut chunk) {
                    Ok(0) => {
                        client.read_eof = true;
                        break;
                    }
                    Ok(n) => {
                        if client.read_buf.len() + n > MAX_READ_BUFFER_BYTES {
                            overflow = true;
                            client.read_buf.clear();
                            client.read_eof = true;
                            break;
                        }
                        client.read_buf.extend_from_slice(&chunk[..n]);
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        debug!(client_id, "IPC client read error: {err}");
                        fatal_error = true;
                        break;
                    }
                }
            }

            while let Some(pos) = client.read_buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = client.read_buf.drain(..=pos).collect();
                lines.push(raw);
            }
            if client.read_eof && !client.read_buf.is_empty() && !overflow {
                lines.push(std::mem::take(&mut client.read_buf));
            }
        } else {
            return PostAction::Remove;
        }
    }

    if overflow {
        if let Some(client) = state.ipc.clients.get_mut(&client_id) {
            client.queue_response("err command too long");
        }
    }

    for raw_line in lines {
        let response = match String::from_utf8(raw_line) {
            Ok(line) => dispatch_line(state, client_id, &line),
            Err(_) => Some("err invalid utf-8".to_string()),
        };
        if let Some(resp) = response {
            if let Some(client) = state.ipc.clients.get_mut(&client_id) {
                client.queue_response(&resp);
            }
        }
    }

    let has_pending_shot = state.screenshots.has_pending_for_client(client_id);

    if !fatal_error {
        if let Some(client) = state.ipc.clients.get_mut(&client_id) {
            if let Err(err) = client.try_flush() {
                debug!(client_id, "IPC client write error: {err}");
                fatal_error = true;
            }
        }
    }

    if fatal_error {
        state.ipc.clients.remove(&client_id);
        state.screenshots.cancel_client(client_id);
        return PostAction::Remove;
    }

    let Some(client) = state.ipc.clients.get(&client_id) else {
        return PostAction::Remove;
    };

    let write_pending = !client.write_buf.is_empty();
    let read_eof = client.read_eof;
    let write_interest = client.write_interest;
    let keep_alive = has_pending_shot || client.subscribed;

    if read_eof && !write_pending && !keep_alive {
        state.ipc.clients.remove(&client_id);
        return PostAction::Remove;
    }

    if read_eof && !write_pending && keep_alive {
        // Avoid level-triggered EOF wakeups while waiting for an async screenshot or events.
        if let Some(client) = state.ipc.clients.get_mut(&client_id) {
            client.token = None;
            client.write_interest = false;
        }
        return PostAction::Remove;
    }

    let desired_interest = match (read_eof, write_pending) {
        (false, false) => Interest::READ,
        (false, true) => Interest::BOTH,
        (true, true) => Interest::WRITE,
        (true, false) => unreachable!(),
    };
    let desired_write = write_pending;

    if desired_write != write_interest || (read_eof && write_pending) {
        let cloned = match client.stream.try_clone() {
            Ok(s) => s,
            Err(err) => {
                warn!(client_id, "Failed to clone IPC stream for interest update: {err}");
                state.ipc.clients.remove(&client_id);
                state.screenshots.cancel_client(client_id);
                return PostAction::Remove;
            }
        };
        match register_client_source(&state.handle, client_id, cloned, desired_interest) {
            Ok(new_token) => {
                if let Some(client) = state.ipc.clients.get_mut(&client_id) {
                    client.token = Some(new_token);
                    client.write_interest = desired_write;
                }
                return PostAction::Remove;
            }
            Err(err) => {
                warn!(client_id, "Failed to re-register IPC client source: {err}");
                state.ipc.clients.remove(&client_id);
                state.screenshots.cancel_client(client_id);
                return PostAction::Remove;
            }
        }
    }

    PostAction::Continue
}

/// Queue and flush an asynchronous IPC response (e.g. after screenshot capture completes).
pub fn send_response<BackendData: Backend + 'static>(
    state: &mut FavorState<BackendData>,
    client_id: u64,
    response: &str,
) {
    let flush_result = {
        let Some(client) = state.ipc.clients.get_mut(&client_id) else {
            return;
        };
        client.queue_response(response);
        client.try_flush()
    };

    if let Err(err) = flush_result {
        debug!(client_id, "Failed to flush async IPC response: {err}");
        if let Some(client) = state.ipc.clients.remove(&client_id) {
            if let Some(token) = client.token {
                state.handle.remove(token);
            }
        }
        state.screenshots.cancel_client(client_id);
        return;
    }

    let has_pending_shot = state.screenshots.has_pending_for_client(client_id);
    let Some(client) = state.ipc.clients.get(&client_id) else {
        return;
    };
    let write_pending = !client.write_buf.is_empty();
    let read_eof = client.read_eof;
    let write_interest = client.write_interest;
    let keep_alive = has_pending_shot || client.subscribed;

    if read_eof && !write_pending && !keep_alive {
        if let Some(client) = state.ipc.clients.remove(&client_id) {
            if let Some(token) = client.token {
                state.handle.remove(token);
            }
        }
        return;
    }

    if write_pending && (!write_interest || client.token.is_none()) {
        let interest = if read_eof {
            Interest::WRITE
        } else {
            Interest::BOTH
        };
        let cloned = match client.stream.try_clone() {
            Ok(s) => s,
            Err(err) => {
                warn!(client_id, "Failed to clone IPC stream for async write: {err}");
                if let Some(client) = state.ipc.clients.remove(&client_id) {
                    if let Some(token) = client.token {
                        state.handle.remove(token);
                    }
                }
                return;
            }
        };
        let old_token = state.ipc.clients.get_mut(&client_id).and_then(|c| c.token.take());
        if let Some(old_token) = old_token {
            state.handle.remove(old_token);
        }
        match register_client_source(&state.handle, client_id, cloned, interest) {
            Ok(new_token) => {
                if let Some(client) = state.ipc.clients.get_mut(&client_id) {
                    client.token = Some(new_token);
                    client.write_interest = true;
                }
            }
            Err(err) => {
                warn!(client_id, "Failed to register IPC write interest: {err}");
                state.ipc.clients.remove(&client_id);
            }
        }
    }
}

/// Broadcast an event line (e.g. `layout 0 us`, `workspace 2`, `focus 7`, `lock`, `power-menu`)
/// to all clients currently subscribed via `subscribe`.
pub fn broadcast_event<BackendData: Backend + 'static>(
    state: &mut FavorState<BackendData>,
    event_line: &str,
) {
    let subscriber_ids: Vec<u64> = state
        .ipc
        .clients
        .iter()
        .filter_map(|(&id, c)| c.subscribed.then_some(id))
        .collect();
    for client_id in subscriber_ids {
        send_response(state, client_id, event_line);
    }
}

fn dispatch_line<BackendData: Backend + 'static>(
    state: &mut FavorState<BackendData>,
    client_id: u64,
    line: &str,
) -> Option<String> {
    let is_output_cmd = line.trim_start().starts_with("output");
    let cmd = match parse_command(line) {
        Ok(cmd) => cmd,
        Err(err) => {
            return Some(if is_output_cmd {
                format!("error: {err}")
            } else {
                format!("err {err}")
            });
        }
    };

    match cmd {
        IpcCommand::RemoteHelp(Some((token, view_only, name))) => Some(match state.start_remote_help(&token, view_only, &name) {
            Ok(a) => format!("ok {}", a.port()),
            Err(e) => format!("err {e}"),
        }),
        IpcCommand::RemoteHelp(None) => {
            state.stop_remote_help();
            Some("ok".to_string())
        }
        IpcCommand::Unlock => {
            state.unlock_builtin_session();
            state.mark_dirty();
            Some("ok".to_string())
        }
        IpcCommand::Screens(mode) => {
            if let Some(mirror) = mode {
                state.set_screens_mirror(mirror);
                state.mark_dirty();
            }
            Some(if state.display_state.mirror { "ok mirror" } else { "ok extend" }.to_string())
        }
        IpcCommand::RestartSession => {
            info!("Session restart requested");
            // The screen fades to black first, as on sign-out.
            state.run_switch_fade(1.0, Some(Box::new(|st| st.running.store(false, std::sync::atomic::Ordering::SeqCst))));
            state.mark_dirty();
            Some("ok".to_string())
        }
        IpcCommand::Lock => {
            state.lock_builtin_session();
            state.mark_dirty();
            Some("ok".to_string())
        }
        IpcCommand::RecordPanel => {
            // A recording begins only by the finger of the person, the bar just waits for it.
            state.open_record_panel();
            Some("ok".to_string())
        }
        IpcCommand::LongScreenshot(path) => {
            let shown = state.space.outputs().map(|o| o.name()).find_map(|o| Some((state.long_shot_window(&o)?, o)));
            match shown {
                Some((window, output)) => {
                    state.begin_long_shot(window, &output, path);
                    Some("ok".to_string())
                }
                None => Some("err no window to scroll".to_string()),
            }
        }
        IpcCommand::Screenshot(path) => {
            let output_names: Vec<String> = state.space.outputs().map(|o| o.name()).collect();
            match state.screenshots.enqueue(client_id, path, &output_names) {
                Ok(()) => {
                    state.mark_dirty();
                    None
                }
                Err(err) => Some(format!("err {err}")),
            }
        }
        IpcCommand::Stats => Some(format_stats(state)),
        IpcCommand::Status => Some(format_status(state)),
        IpcCommand::Outputs => Some(state.display_state.format_outputs_json()),
        IpcCommand::Output(out_cmd) => Some(match state.apply_output_command(out_cmd) {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("error: {err}"),
        }),
        IpcCommand::OutputConfirm => Some(match state.confirm_display_trial() {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("error: {err}"),
        }),
        IpcCommand::OutputRevert => Some(match state.revert_display_trial() {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("error: {err}"),
        }),
        IpcCommand::Layout(lcmd) => Some(match lcmd {
            LayoutCommand::Next => {
                let (idx, short) = state.switch_layout_next();
                format!("ok {idx} {short}")
            }
            LayoutCommand::Index(idx) => match state.switch_layout_index(idx) {
                Ok((i, short)) => format!("ok {i} {short}"),
                Err(err) => format!("error: {err}"),
            },
        }),
        IpcCommand::Clipboard(c) => Some(match c {
            ClipCommand::Paste(id) => match state.paste_clip_entry(id) {
                Ok(()) => "ok".to_string(),
                Err(e) => format!("err {e}"),
            },
            ClipCommand::Edited => {
                // Written by the editor beside the history: the text may have lines.
                let text = std::fs::read(crate::clip_history::ClipHistory::default_dirs().0.join("edited.txt"));
                let _ = std::fs::remove_file(crate::clip_history::ClipHistory::default_dirs().0.join("edited.txt"));
                match text {
                    Ok(t) => {
                        if let Ok(mut h) = state.clip_history.lock() {
                            h.add(crate::clip_history::Kind::Text, &t);
                        }
                        state.copy_text_to_clipboard(String::from_utf8_lossy(&t).into_owned());
                        "ok".to_string()
                    }
                    Err(e) => format!("err {e}"),
                }
            }
            ClipCommand::Type(text) => {
                state.paste_text(text);
                "ok".to_string()
            }
            ClipCommand::Files(cut, uris) => {
                state.copy_files_to_clipboard(cut, uris);
                "ok".to_string()
            }
            ClipCommand::Drag(uris) => match state.start_file_drag(uris) {
                Ok(()) => "ok".to_string(),
                Err(e) => format!("err {e}"),
            },
            ClipCommand::Delete(id) => {
                if let Ok(mut h) = state.clip_history.lock() {
                    h.remove(id);
                }
                "ok".to_string()
            }
            ClipCommand::Pin(id) => {
                if let Ok(mut h) = state.clip_history.lock() {
                    h.toggle_pin(id);
                }
                "ok".to_string()
            }
            ClipCommand::Clear => {
                if let Ok(mut h) = state.clip_history.lock() {
                    h.clear();
                }
                "ok".to_string()
            }
        }),
        IpcCommand::Key(code, mods) => {
            state.type_key(code, &mods);
            Some("ok".to_string())
        }
        IpcCommand::Word { old, new, back } => {
            state.osk_replace(&old, &new, back);
            Some("ok".to_string())
        }
        IpcCommand::NewWord { word, near } => {
            state.osk_new_word(&word, near);
            Some("ok".to_string())
        }
        IpcCommand::Type(text) => {
            state.type_text(&text);
            Some("ok".to_string())
        }
        IpcCommand::Subscribe => {
            let field = state.osk_field_line();
            let (layout_idx, layout_short) = state.current_layout_info();
            let ws = state.wm.workspaces.active();
            let focus = state.wm.active_window_id.unwrap_or(0);
            if let Some(client) = state.ipc.clients.get_mut(&client_id) {
                client.subscribed = true;
                client.queue_response(&format!("layout {layout_idx} {layout_short}"));
                client.queue_response(&format!("workspace {ws}"));
                client.queue_response(&format!("focus {focus}"));
                client.queue_response(&field);
            }
            None
        }
        IpcCommand::CaptureKeys(pid) => {
            state.key_capture = pid.map(|p| (p, std::time::Instant::now()));
            Some("ok".to_string())
        }
        IpcCommand::Windows => Some(format_windows(state)),
        IpcCommand::Exec(cmd_line) => Some(handle_exec(state, &cmd_line)),
        IpcCommand::LaunchFeedback(id) => {
            state.start_launch_feedback(id.clone(), id);
            Some("ok".to_string())
        }
        IpcCommand::LaunchFeedbackDone(id) => {
            state.finish_launch_feedback(&id);
            Some("ok".to_string())
        }
        IpcCommand::TabletState => Some(state.tablet_rt.live.to_json_line()),
        IpcCommand::TabletList => Some(state.format_tablet_list()),
        IpcCommand::Felt => Some(state.feeler.lately.iter().map(|w| format!("{w:?}")).collect::<Vec<_>>().join(" ")),
        IpcCommand::Feel(what, sample) => {
            if sample {
                state.feel_sample(what);
            } else {
                state.feel(what);
            }
            Some("ok".to_string())
        }
        IpcCommand::TabletGestures => Some(match state.show_tour() {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::FingerSpot(on) => Some(if state.ask_finger_spot(on) { "ok" } else { "err no reader at the screen" }.to_string()),
        IpcCommand::PenConnect => Some(match state.start_pen_card() {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::TabletCalibrate(name) => Some(match state.start_pen_calibration(&name) {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::Overview(mode) => {
            if mode < 0 {
                if state.builtin_shell.is_overview_open() {
                    state.toggle_overview(0);
                }
            } else {
                state.open_overview(mode);
            }
            state.mark_dirty();
            Some("ok".to_string())
        }
        IpcCommand::Workspace(ws) => Some(match state.wm_switch_workspace(ws) {
            Ok(()) => format!("ok workspace={}", state.wm.workspaces.active()),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::ScreenKeyboard(on) => {
            state.osk_call(on);
            Some("ok".to_string())
        }
        IpcCommand::TabletMode(on) => {
            state.set_tablet_mode(on.unwrap_or(!state.tablet_mode.is_on()));
            Some("ok".to_string())
        }
        IpcCommand::Focus(id) => Some(match state.wm_focus_window(id) {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::Close(id) => Some(match state.wm_close_window(id) {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::Hint(text) => {
            state.hint_words(text);
            Some("ok".to_string())
        }
        IpcCommand::Bubble(id) => {
            state.run_window_command(id, &crate::window_menu::WindowCommand::Bubble);
            Some(if state.wm.window_by_id(id).is_some() { "ok" } else { "err no such window" }.to_string())
        }
        IpcCommand::WindowMenu(id) => {
            state.open_window_menu(id, None);
            Some(if state.builtin_shell.is_context_menu_open() { "ok" } else { "err no such window" }.to_string())
        }
        IpcCommand::Maximize(id) => Some(match state.wm_toggle_maximize(id) {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::Minimize(id) => Some(match state.wm_toggle_minimize(id) {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::Snap(id, zone) => {
            let res = match zone {
                Some(z) => state.wm_snap_window(id, z),
                None => state.wm_restore_window(id),
            };
            Some(match res {
                Ok(()) => "ok".to_string(),
                Err(err) => format!("err {err}"),
            })
        }
        IpcCommand::MoveWorkspace(id, ws) => Some(match state.wm_move_window_to_workspace(id, ws, false) {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err {err}"),
        }),
        IpcCommand::Brightness(None) => Some(state.brightness_listing()),
        IpcCommand::Brightness(Some((index, pct))) => {
            state.ipc_set_brightness(index, pct);
            Some("ok".to_string())
        }
    }
}

fn format_status<BackendData: Backend + 'static>(state: &FavorState<BackendData>) -> String {
    let (layout_idx, layout_name) = state.current_layout_info();
    let layouts = state.wm.input_config.layouts.join(",");
    let ws = state.wm.workspaces.active();
    let focus = state
        .wm
        .active_window_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| "none".to_string());
    let primary = state.display_state.primary_name().unwrap_or("none");
    format!(
        "ok workspace={ws} focus={focus} layout={layout_idx} layout_name={layout_name} layouts={layouts} primary={primary} locked={} dark={}",
        state.is_session_locked(),
        state.idle.is_screen_off()
    )
}

fn format_stats<BackendData: Backend>(state: &mut FavorState<BackendData>) -> String {
    let snap = state.frame_stats.snapshot();
    let outputs = state
        .space
        .outputs()
        .map(|output| {
            let mode = output
                .current_mode()
                .map(format_mode)
                .unwrap_or_else(|| "0x0@0".to_string());
            format!("{}:{mode}", output.name())
        })
        .collect::<Vec<_>>()
        .join(",");
    let windows = state.wm.windows.len();
    let rss_kb = read_process_rss_kb();
    let moving: Vec<&str> = state.moving().filter(|(_, moves)| *moves).map(|(name, _)| name).collect();

    format!(
        "ok frames={} avg_ms={:.2} max_ms={:.2} backend={} outputs={} windows={} rss_kb={} anim_frames={} late_frames={} missed={} drawn={} moving={} dirty_by={}",
        snap.frames,
        snap.avg_ms,
        snap.max_ms,
        snap.backend.as_str(),
        outputs,
        windows,
        rss_kb,
        snap.streak_frames,
        snap.late_frames,
        snap.missed,
        snap.drawn,
        if moving.is_empty() { "none".to_string() } else { moving.join(",") },
        state.dirty_by.map_or("none".to_string(), |l| format!("{}:{}", l.file().rsplit('/').next().unwrap_or(""), l.line())),
    )
}

/// One window as `key=value` words.
fn format_window<BackendData: Backend>(state: &FavorState<BackendData>, entry: &crate::wm::WmWindow) -> String {
    let (app_id, title) = entry.window.app_id_and_title();
    let loc = state
        .space
        .element_location(&entry.window)
        .unwrap_or(entry.location);
    let size = entry.window.geometry().size;
    // Where the program itself draws: the window without our title bar.
    let bar = if entry.window.decoration_state().is_ssd { crate::decorations::HEADER_BAR_HEIGHT } else { 0 };
    let active = state.wm.is_window_active(entry.id);
    // Owning client's pid (SO_PEERCRED of its Wayland connection): the task manager
    // groups processes under their windows. 0 when unknown (X11/gone).
    let pid = entry
        .window
        .wl_surface()
        .and_then(|surface| smithay::reexports::wayland_server::Resource::client(surface.as_ref()))
        .and_then(|client| client.get_credentials(&state.display_handle).ok())
        .map(|c| c.pid)
        .unwrap_or(0);
    format!(
        "id={} pid={} app_id={} title={} workspace={} active={} minimized={} snap={} client={},{},{}x{} geo={},{},{}x{}",
        entry.id,
        pid,
        escape_quoted(&app_id),
        escape_quoted(&title),
        entry.workspace,
        active,
        entry.minimized,
        entry.snap_state.as_str(),
        loc.x,
        loc.y + bar,
        size.w,
        size.h - bar,
        loc.x,
        loc.y,
        size.w,
        size.h
    )
}

fn format_windows<BackendData: Backend>(state: &FavorState<BackendData>) -> String {
    let entries = state.wm.windows.iter().map(|entry| format_window(state, entry)).collect::<Vec<_>>();

    if entries.is_empty() {
        "ok".to_string()
    } else {
        format!("ok {}", entries.join("; "))
    }
}

fn handle_exec<BackendData: Backend>(state: &mut FavorState<BackendData>, cmd_line: &str) -> String {
    let Some((program, args)) = split_command(cmd_line) else {
        return "err empty command".to_string();
    };
    let argv: Vec<String> = std::iter::once(program.clone()).chain(args.iter().cloned()).collect();
    let (program, args) = match favor_fileops::trust_apps::instead(&argv) {
        Some(mut v) => (v.remove(0), v),
        None => (program, args),
    };

    match Command::new(&program)
        .args(&args)
        .env("WAYLAND_DISPLAY", &state.socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "favor")
        .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
        .stdin(Stdio::null())
        .spawn()
    {
        Ok(child) => {
            let pid = child.id();
            info!(cmd = %cmd_line, pid, wayland_display = %state.socket_name, "Spawned client via IPC exec");
            state.track_child(child);
            let exec_name = crate::launch_fx::exec_name_from_command(&program, &args);
            state.start_launch_feedback(exec_name.clone(), exec_name);
            format!("ok pid={pid}")
        }
        Err(err) => format!("err failed to execute {program}: {err}"),
    }
}

pub fn format_mode(mode: OutputMode) -> String {
    let hz = ((mode.refresh as f64) / 1000.0).round() as i32;
    format!("{}x{}@{}", mode.size.w, mode.size.h, hz)
}

pub fn escape_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn read_process_rss_kb() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    parse_vm_rss_kb(&status).unwrap_or(0)
}

fn parse_vm_rss_kb(proc_status: &str) -> Option<u64> {
    for line in proc_status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let value = rest.split_whitespace().next()?;
            return value.parse::<u64>().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_commands() {
        assert_eq!(
            parse_command("screenshot /tmp/a.png\n"),
            Ok(IpcCommand::Screenshot(PathBuf::from("/tmp/a.png")))
        );
        assert_eq!(
            parse_command("  screenshot   /tmp/my shot.png \r\n"),
            Ok(IpcCommand::Screenshot(PathBuf::from("/tmp/my shot.png")))
        );
        let word = |old: &str, new: &str, back| Ok(IpcCommand::Word { old: old.into(), new: new.into(), back });
        assert_eq!(parse_command("word thsi\tthis\n"), word("thsi", "this", false));
        assert_eq!(parse_command("word-back this\tthsi\t32\n"), word("this ", "thsi ", true));
        assert_eq!(parse_command("word-erase world\n"), word("world", "", true));
        assert_eq!(parse_command("word-new 1 world\n"), Ok(IpcCommand::NewWord { word: "world".into(), near: true }));
        assert!(parse_command("word-new 1").is_err());
        assert_eq!(parse_command("stats"), Ok(IpcCommand::Stats));
        assert_eq!(parse_command("stats\n"), Ok(IpcCommand::Stats));
        assert_eq!(parse_command("outputs"), Ok(IpcCommand::Outputs));
        assert_eq!(parse_command("windows"), Ok(IpcCommand::Windows));
        assert_eq!(
            parse_command("exec foot --title \"FavorOS Term\""),
            Ok(IpcCommand::Exec("foot --title \"FavorOS Term\"".to_string()))
        );
        assert_eq!(
            parse_command("launch-feedback notepad.exe"),
            Ok(IpcCommand::LaunchFeedback("notepad.exe".to_string()))
        );
        assert_eq!(
            parse_command("  launch-feedback-done   org.mozilla.firefox \n"),
            Ok(IpcCommand::LaunchFeedbackDone("org.mozilla.firefox".to_string()))
        );
        assert_eq!(parse_command("workspace 2"), Ok(IpcCommand::Workspace(2)));
        assert_eq!(parse_command("focus 7"), Ok(IpcCommand::Focus(7)));
        assert_eq!(parse_command("close 3"), Ok(IpcCommand::Close(3)));
        assert_eq!(parse_command("maximize 4"), Ok(IpcCommand::Maximize(4)));
        assert_eq!(parse_command("window-menu 4"), Ok(IpcCommand::WindowMenu(4)));
        assert_eq!(parse_command("minimize 5"), Ok(IpcCommand::Minimize(5)));
        assert_eq!(
            parse_command("snap 2 top-left"),
            Ok(IpcCommand::Snap(2, Some(SnapZone::TopLeft)))
        );
        assert_eq!(
            parse_command("snap 2 none"),
            Ok(IpcCommand::Snap(2, None))
        );
        assert_eq!(parse_command("move 2 3"), Ok(IpcCommand::MoveWorkspace(2, 3)));
        assert_eq!(parse_command("status"), Ok(IpcCommand::Status));
        assert_eq!(parse_command("key 30 shift ctrl"), Ok(IpcCommand::Key(30, vec![42, 29])));
        assert!(parse_command("key 30 hyper").is_err());
        assert!(parse_command("key").is_err());
        assert_eq!(parse_command("clipboard paste 7"), Ok(IpcCommand::Clipboard(ClipCommand::Paste(7))));
        assert_eq!(parse_command("clipboard type 😀 hi"), Ok(IpcCommand::Clipboard(ClipCommand::Type("😀 hi".into()))));
        assert!(parse_command("clipboard paste x").is_err());
        assert_eq!(parse_command("subscribe"), Ok(IpcCommand::Subscribe));
        assert_eq!(parse_command("output-confirm"), Ok(IpcCommand::OutputConfirm));
        assert_eq!(parse_command("output-revert"), Ok(IpcCommand::OutputRevert));
        assert_eq!(
            parse_command("layout next"),
            Ok(IpcCommand::Layout(LayoutCommand::Next))
        );
        assert_eq!(
            parse_command("layout 2"),
            Ok(IpcCommand::Layout(LayoutCommand::Index(2)))
        );
        assert_eq!(
            parse_command("output eDP-1 mode 1920x1080@60 --try 15"),
            Ok(IpcCommand::Output(OutputCommand {
                name: "eDP-1".into(),
                action: crate::display::OutputAction::Mode {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: Some(60_000),
                },
                try_secs: Some(15),
            }))
        );
        assert_eq!(
            parse_command("output HDMI-A-1 position 1920,0"),
            Ok(IpcCommand::Output(OutputCommand {
                name: "HDMI-A-1".into(),
                action: crate::display::OutputAction::Position(1920, 0),
                try_secs: None,
            }))
        );
    }

    #[test]
    fn parse_invalid_commands() {
        assert!(parse_command("").is_err());
        assert!(parse_command("   \r\n").is_err());
        assert!(parse_command("screenshot").is_err());
        assert!(parse_command("screenshot   ").is_err());
        assert!(parse_command("stats extra").is_err());
        assert!(parse_command("status extra").is_err());
        assert!(parse_command("subscribe extra").is_err());
        assert!(parse_command("outputs extra").is_err());
        assert!(parse_command("output").is_err());
        assert!(parse_command("output eDP-1").is_err());
        assert!(parse_command("output-confirm extra").is_err());
        assert!(parse_command("output-revert extra").is_err());
        assert!(parse_command("layout").is_err());
        assert!(parse_command("layout invalid").is_err());
        assert!(parse_command("windows extra").is_err());
        assert!(parse_command("exec").is_err());
        assert!(parse_command("exec   ").is_err());
        assert!(parse_command("launch-feedback").is_err());
        assert!(parse_command("launch-feedback   ").is_err());
        assert!(parse_command("launch-feedback-done").is_err());
        assert!(parse_command("launch-feedback-done   ").is_err());
        assert!(parse_command("workspace").is_err());
        assert!(parse_command("workspace abc").is_err());
        assert!(parse_command("focus").is_err());
        assert!(parse_command("close 1 extra").is_err());
        assert!(parse_command("snap 1").is_err());
        assert!(parse_command("snap 1 invalid-zone").is_err());
        assert!(parse_command("move 1").is_err());
        assert!(parse_command("unknown_cmd").is_err());
    }

    #[test]
    fn format_mode_rounds_millihertz() {
        let m60 = OutputMode {
            size: (1920, 1200).into(),
            refresh: 60_000,
        };
        let m5994 = OutputMode {
            size: (1920, 1080).into(),
            refresh: 59_940,
        };
        assert_eq!(format_mode(m60), "1920x1200@60");
        assert_eq!(format_mode(m5994), "1920x1080@60");
    }

    #[test]
    fn escape_quoted_sanitizes_control_and_quotes() {
        assert_eq!(escape_quoted("plain"), "\"plain\"");
        assert_eq!(
            escape_quoted("a \"quote\"\\path\nline2"),
            "\"a \\\"quote\\\"\\\\path\\nline2\""
        );
    }

    #[test]
    fn parse_vm_rss_extracts_kilobytes() {
        let sample = "Name:\twili-comp\nVmPeak:\t200000 kB\nVmRSS:\t  48216 kB\nThreads:\t2\n";
        assert_eq!(parse_vm_rss_kb(sample), Some(48_216));
        assert_eq!(parse_vm_rss_kb("Name:\tfoo\n"), None);
    }

    #[test]
    fn peer_uid_policy_allows_session_and_root_only() {
        assert!(is_peer_uid_allowed(1000, 1000));
        assert!(is_peer_uid_allowed(0, 1000));
        assert!(is_peer_uid_allowed(0, 0));
        assert!(!is_peer_uid_allowed(1001, 1000));
        assert!(!is_peer_uid_allowed(65534, 0));
    }

    #[test]
    fn secured_listener_enforces_0600_and_verifies_peercred() {
        let sock_path = std::env::temp_dir().join(format!(
            "favor-comp-ipc-sec-{}.sock",
            std::process::id()
        ));
        let listener = bind_secured_listener(&sock_path).expect("bind secured socket");
        let mode = std::fs::metadata(&sock_path)
            .expect("stat socket")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "IPC socket permissions must be 0600");

        let _client = UnixStream::connect(&sock_path).expect("connect to secured socket");
        listener.set_nonblocking(false).expect("blocking accept");
        let (server_stream, _) = listener.accept().expect("accept client");
        let peer_uid = verify_peer_credentials(&server_stream).expect("same-uid peer accepted");
        assert_eq!(peer_uid, geteuid().as_raw());

        drop(listener);
        let _ = std::fs::remove_file(&sock_path);
    }
}
