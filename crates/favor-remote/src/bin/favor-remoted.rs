//! `favor-remoted`: remote desktop session manager.
//!
//! Owns the public VNC port and the xrdp bridge port (`127.0.0.1:5901`). Each viewer first
//! sees a sign-in screen (a monitorless `favor-comp` in greeter mode); once someone signs in
//! with their account password, the viewer is switched to that person's desktop:
//! - the local desktop, when that person is the one signed in at the computer;
//! - otherwise their own monitorless session, started on first sign-in and kept running
//!   after the viewer disconnects, so the next sign-in returns to it.
//!
//! Desktops are reached over loopback RFB with a per-session token as the VNC password;
//! this process relays RFB messages between the viewer and the current desktop.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use favor_remote::{
    new_token, vnc_des_encrypt_challenge, RemoteVncConfig, MAIN_TOKEN_PATH, RDP_BRIDGE_PORT, RUN_DIR,
    SESSION_BRIDGE_PORT,
};

const PID_FILE: &str = "/run/favor-remoted.pid";
const COMP: &str = "/usr/bin/favor-comp";
const SESSION_SIZE: &str = "1920x1080";
const PSEUDO_DESKTOP_SIZE: i32 = -223;

struct Session {
    child: Child,
    port: u16,
    token: String,
    /// Sound server of the session (PipeWire, WirePlumber, Pulse, xrdp output module).
    audio: Vec<Child>,
}

const CHANSRV: &str = "/usr/sbin/xrdp-chansrv";
/// xrdp channel helper (sound, clipboard) for the virtual display number 50; xrdp reaches it
/// through `chansrvport` in its config, sound modules through its audio socket.
const XRDP_SOCKET_PATH: &str = "/run/xrdp/sockdir";
const CHANSRV_DISPLAY: &str = ":50";

fn ensure_chansrv(slot: &mut Option<Child>) {
    if slot.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None))) || !Path::new(CHANSRV).exists() {
        return;
    }
    // chansrv expects its socket dir from sesman, which FavorOS does not run.
    let dir = format!("{XRDP_SOCKET_PATH}/0");
    let _ = fs::create_dir_all(&dir);
    let _ = fs::set_permissions(XRDP_SOCKET_PATH, fs::Permissions::from_mode(0o1777));
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o755));
    let mut c = Command::new(CHANSRV);
    c.env("DISPLAY", CHANSRV_DISPLAY)
        .env("XRDP_SOCKET_PATH", XRDP_SOCKET_PATH)
        .env("CHANSRV_LOG_PATH", "/run/xrdp")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    *slot = c.spawn().ok();
}

/// Own sound server for a remote session in `runtime`, playing into the RDP viewer.
fn start_session_audio(runtime: &Path) -> Vec<Child> {
    let mut out = Vec::new();
    if !Path::new("/usr/bin/pipewire").exists() {
        return out;
    }
    // WirePlumber here must leave the real sound cards to the local desktop.
    let conf = runtime.join("config/wireplumber/wireplumber.conf.d");
    let _ = fs::create_dir_all(&conf);
    let _ = fs::write(
        conf.join("50-remote-session.conf"),
        "wireplumber.profiles = {\n  main = {\n    monitor.alsa = disabled\n    monitor.alsa-midi = disabled\n    \
         monitor.bluez = disabled\n    monitor.bluez-midi = disabled\n    monitor.v4l2 = disabled\n    monitor.libcamera = disabled\n  }\n}\n",
    );
    let spawn = |prog: &str, args: &[&str]| -> Option<Child> {
        if !Path::new(prog).exists() {
            return None;
        }
        Command::new(prog)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("HOME", "/root")
            .env("XDG_RUNTIME_DIR", runtime)
            .env("XDG_CONFIG_HOME", runtime.join("config"))
            .env("XRDP_SESSION", "1")
            .env("XRDP_SOCKET_PATH", XRDP_SOCKET_PATH)
            .env("DISPLAY", CHANSRV_DISPLAY)
            .env("PIPEWIRE_LOG_SYSTEMD", "false")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    };
    out.extend(spawn("/usr/bin/pipewire", &[]));
    thread::sleep(Duration::from_millis(400));
    out.extend(spawn("/usr/bin/wireplumber", &[]));
    out.extend(spawn("/usr/bin/pipewire-pulse", &[]));
    thread::sleep(Duration::from_millis(400));
    // The xrdp sink lives in this pw-cli process (-m), which keeps running.
    out.extend(spawn(
        "/usr/bin/pw-cli",
        &["-m", "load-module", "libpipewire-module-xrdp", "sink.node.latency=2048", "sink.stream.props={node.name=xrdp-sink}"],
    ));
    // The session's programs run as the person: let them reach the sound sockets.
    let rt = runtime.to_path_buf();
    thread::spawn(move || {
        for _ in 0..50 {
            let pw = rt.join("pipewire-0");
            let pulse = rt.join("pulse/native");
            if pw.exists() && pulse.exists() {
                let _ = fs::set_permissions(&pw, fs::Permissions::from_mode(0o666));
                let _ = fs::set_permissions(rt.join("pulse"), fs::Permissions::from_mode(0o711));
                let _ = fs::set_permissions(&pulse, fs::Permissions::from_mode(0o666));
                return;
            }
            thread::sleep(Duration::from_millis(200));
        }
    });
    out
}

fn stop_children(children: &mut Vec<Child>) {
    for c in children.iter_mut() {
        let _ = c.kill();
        let _ = c.wait();
    }
    children.clear();
}

static SESSIONS: Mutex<Option<HashMap<String, Session>>> = Mutex::new(None);
static GREETER_SEQ: AtomicU32 = AtomicU32::new(0);

fn log(msg: &str) {
    eprintln!("[favor-remoted] {msg}");
}

fn main() {
    if let Ok(pid) = fs::read_to_string(PID_FILE) {
        if let Ok(pid) = pid.trim().parse::<i32>() {
            // SAFETY: signal 0 only checks that the process exists.
            if pid != std::process::id() as i32 && unsafe { libc::kill(pid, 0) } == 0 {
                let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
                if comm.trim() == "favor-remoted" {
                    return; // already running
                }
            }
        }
    }
    let _ = fs::write(PID_FILE, format!("{}\n", std::process::id()));
    let _ = fs::create_dir_all(RUN_DIR);
    let _ = fs::set_permissions(RUN_DIR, fs::Permissions::from_mode(0o711));
    // SAFETY: ignoring SIGPIPE so a closed viewer socket returns an error instead of killing us.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    let cfg_path = favor_config::favor_root().join("system").join("favor-remote.toml");
    let mut vnc: Option<(u16, Arc<AtomicBool>)> = None;
    let mut rdp: Option<Arc<AtomicBool>> = None;
    let mut chansrv: Option<Child> = None;
    loop {
        reap_sessions();
        if rdp.is_some() {
            ensure_chansrv(&mut chansrv);
        }
        let cfg = RemoteVncConfig::load_from_path(&cfg_path);
        if vnc.as_ref().is_some_and(|(p, _)| !cfg.vnc_enabled || *p != cfg.vnc_port) {
            if let Some((_, stop)) = vnc.take() {
                stop.store(true, Ordering::Relaxed);
            }
        }
        if cfg.vnc_enabled && vnc.is_none() {
            vnc = listen(&[format!("0.0.0.0:{}", cfg.vnc_port)]).map(|s| (cfg.vnc_port, s));
        }
        if !cfg.rdp_enabled {
            if let Some(stop) = rdp.take() {
                stop.store(true, Ordering::Relaxed);
            }
        } else if rdp.is_none() {
            rdp = listen(&[format!("127.0.0.1:{RDP_BRIDGE_PORT}"), format!("[::1]:{RDP_BRIDGE_PORT}")]);
        }
        if !cfg.vnc_enabled && !cfg.rdp_enabled {
            if let Some(mut c) = chansrv.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            stop_all_sessions();
            let _ = fs::remove_file(PID_FILE);
            return;
        }
        thread::sleep(Duration::from_secs(2));
    }
}

/// Accepts viewers on `addrs` until the returned flag is set.
fn listen(addrs: &[String]) -> Option<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    let mut any = false;
    for addr in addrs {
        let listener = match TcpListener::bind(addr) {
            Ok(l) => l,
            Err(e) => {
                log(&format!("cannot listen on {addr}: {e}"));
                continue;
            }
        };
        let _ = listener.set_nonblocking(true);
        any = true;
        let stop = stop.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, peer)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = s.set_nodelay(true);
                        thread::spawn(move || {
                            if let Err(e) = serve_viewer(s) {
                                log(&format!("viewer {peer}: {e}"));
                            }
                        });
                    }
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        });
    }
    any.then_some(stop)
}

type Res<T> = Result<T, String>;

fn io<T>(r: std::io::Result<T>) -> Res<T> {
    r.map_err(|e| e.to_string())
}

fn read_n(s: &mut impl Read, n: usize) -> Res<Vec<u8>> {
    let mut b = vec![0u8; n];
    io(s.read_exact(&mut b))?;
    Ok(b)
}

/// A connected desktop: socket and its ServerInit (24-byte header + name).
struct Desktop {
    stream: TcpStream,
    init: Vec<u8>,
}

impl Desktop {
    fn dims(&self) -> (u16, u16) {
        (u16::from_be_bytes([self.init[0], self.init[1]]), u16::from_be_bytes([self.init[2], self.init[3]]))
    }
}

/// Connects to a loopback desktop and signs in with its token (RFB 3.8, VNC authentication).
fn connect_desktop(port: u16, token: &str, wait: Duration) -> Res<Desktop> {
    let deadline = Instant::now() + wait;
    let mut s = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(e) if Instant::now() >= deadline => return Err(format!("desktop :{port}: {e}")),
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    };
    let _ = s.set_nodelay(true);
    io(s.set_read_timeout(Some(Duration::from_secs(10))))?;
    read_n(&mut s, 12)?;
    io(s.write_all(b"RFB 003.008\n"))?;
    let n = read_n(&mut s, 1)?[0] as usize;
    let types = read_n(&mut s, n)?;
    if !types.contains(&2) {
        return Err("desktop does not ask for its token".into());
    }
    io(s.write_all(&[2]))?;
    let ch: [u8; 16] = read_n(&mut s, 16)?.try_into().unwrap_or([0; 16]);
    io(s.write_all(&vnc_des_encrypt_challenge(token, &ch)))?;
    if read_n(&mut s, 4)? != [0, 0, 0, 0] {
        return Err("desktop token rejected".into());
    }
    io(s.write_all(&[1]))?; // shared
    let mut init = read_n(&mut s, 24)?;
    let name_len = u32::from_be_bytes([init[20], init[21], init[22], init[23]]) as usize;
    init.extend(read_n(&mut s, name_len.min(4096))?);
    io(s.set_read_timeout(None))?;
    Ok(Desktop { stream: s, init })
}

/// What the viewer asked for so far, replayed to the next desktop after a switch.
#[derive(Default)]
struct ViewerState {
    pixel_format: Option<Vec<u8>>,
    encodings: Option<Vec<u8>>,
    desktop_size: bool,
    bpp: u8,
}

fn serve_viewer(mut viewer: TcpStream) -> Res<()> {
    // 1. Handshake with the viewer: no RFB-level password, the sign-in screen is the gate.
    io(viewer.write_all(b"RFB 003.008\n"))?;
    let ver = read_n(&mut viewer, 12)?;
    if &ver[..11] == b"RFB 003.003" {
        io(viewer.write_all(&1u32.to_be_bytes()))?;
    } else {
        io(viewer.write_all(&[1, 1]))?;
        if read_n(&mut viewer, 1)?[0] != 1 {
            return Ok(());
        }
        io(viewer.write_all(&0u32.to_be_bytes()))?;
    }
    read_n(&mut viewer, 1)?; // ClientInit

    // 2. Sign-in screen.
    let (mut greeter, login_rx) = spawn_greeter()?;
    let mut desktop = match connect_desktop(greeter.1, &greeter.2, Duration::from_secs(20)) {
        Ok(d) => d,
        Err(e) => {
            let _ = greeter.0.kill();
            let _ = greeter.0.wait();
            return Err(e);
        }
    };
    io(viewer.write_all(&desktop.init))?;
    let mut shown = desktop.dims();

    let state = Arc::new(Mutex::new(ViewerState { bpp: desktop.init[4], ..Default::default() }));
    let writer: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(io(desktop.stream.try_clone()).ok()));
    let viewer_gone = Arc::new(AtomicBool::new(false));
    {
        let mut vr = io(viewer.try_clone())?;
        let (state, writer, gone) = (state.clone(), writer.clone(), viewer_gone.clone());
        thread::spawn(move || {
            let _ = relay_viewer_input(&mut vr, &state, &writer);
            gone.store(true, Ordering::Relaxed);
            if let Some(w) = writer.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = w.shutdown(Shutdown::Both);
            }
        });
    }

    let mut in_greeter = true;
    loop {
        let bpp = state.lock().unwrap_or_else(|e| e.into_inner()).bpp;
        let _ = relay_desktop_output(&mut desktop.stream, &mut viewer, &state, bpp);
        if viewer_gone.load(Ordering::Relaxed) || !in_greeter {
            break;
        }
        // The sign-in screen closed: who signed in?
        in_greeter = false;
        let login = login_rx.recv_timeout(Duration::from_secs(3)).ok();
        let _ = greeter.0.kill();
        let _ = greeter.0.wait();
        let _ = fs::remove_dir_all(&greeter.3);
        let Some(login) = login else { break };
        log(&format!("{login} signed in remotely"));
        *writer.lock().unwrap_or_else(|e| e.into_inner()) = None;
        desktop = open_desktop_for(&login)?;
        // Same picture size for the viewer, or tell it the new one.
        let dims = desktop.dims();
        let st = state.lock().unwrap_or_else(|e| e.into_inner());
        if dims != shown && st.desktop_size {
            let mut m = vec![0u8, 0, 0, 1, 0, 0, 0, 0];
            m.extend_from_slice(&dims.0.to_be_bytes());
            m.extend_from_slice(&dims.1.to_be_bytes());
            m.extend_from_slice(&PSEUDO_DESKTOP_SIZE.to_be_bytes());
            io(viewer.write_all(&m))?;
            shown = dims;
        }
        let mut d = io(desktop.stream.try_clone())?;
        if let Some(pf) = &st.pixel_format {
            io(d.write_all(pf))?;
        }
        if let Some(enc) = &st.encodings {
            io(d.write_all(enc))?;
        }
        let mut req = vec![3u8, 0, 0, 0, 0, 0];
        req.extend_from_slice(&dims.0.to_be_bytes());
        req.extend_from_slice(&dims.1.to_be_bytes());
        io(d.write_all(&req))?;
        drop(st);
        *writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(d);
    }
    if in_greeter {
        let _ = greeter.0.kill();
        let _ = greeter.0.wait();
        let _ = fs::remove_dir_all(&greeter.3);
    }
    let _ = viewer.shutdown(Shutdown::Both);
    let _ = desktop.stream.shutdown(Shutdown::Both);
    Ok(())
}

/// Viewer → desktop: whole messages only, so the desktop can be swapped between two of them.
fn relay_viewer_input(v: &mut TcpStream, state: &Mutex<ViewerState>, writer: &Mutex<Option<TcpStream>>) -> Res<()> {
    loop {
        let t = read_n(v, 1)?[0];
        let mut msg = vec![t];
        match t {
            0 => {
                msg.extend(read_n(v, 19)?);
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.bpp = msg[4];
                st.pixel_format = Some(msg.clone());
            }
            2 => {
                let hdr = read_n(v, 3)?;
                let n = u16::from_be_bytes([hdr[1], hdr[2]]) as usize;
                msg.extend(hdr);
                let encs = read_n(v, n * 4)?;
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.desktop_size = encs.chunks(4).any(|c| i32::from_be_bytes([c[0], c[1], c[2], c[3]]) == PSEUDO_DESKTOP_SIZE);
                msg.extend(encs);
                st.encodings = Some(msg.clone());
            }
            3 => msg.extend(read_n(v, 9)?),
            4 => msg.extend(read_n(v, 7)?),
            5 => msg.extend(read_n(v, 5)?),
            6 => {
                let hdr = read_n(v, 7)?;
                let n = u32::from_be_bytes([hdr[3], hdr[4], hdr[5], hdr[6]]) as usize;
                msg.extend(hdr);
                msg.extend(read_n(v, n.min(16 << 20))?);
            }
            other => return Err(format!("unknown viewer message {other}")),
        }
        if let Some(w) = writer.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = w.write_all(&msg);
        }
    }
}

/// Desktop → viewer: whole messages only; returns when the desktop closes.
fn relay_desktop_output(d: &mut TcpStream, v: &mut TcpStream, state: &Mutex<ViewerState>, mut bpp: u8) -> Res<()> {
    loop {
        let t = read_n(d, 1)?[0];
        let mut msg = vec![t];
        match t {
            0 => {
                bpp = state.lock().unwrap_or_else(|e| e.into_inner()).bpp.max(8);
                let hdr = read_n(d, 3)?;
                let n = u16::from_be_bytes([hdr[1], hdr[2]]) as usize;
                msg.extend(hdr);
                for _ in 0..n {
                    let r = read_n(d, 12)?;
                    let w = u16::from_be_bytes([r[4], r[5]]) as usize;
                    let h = u16::from_be_bytes([r[6], r[7]]) as usize;
                    let enc = i32::from_be_bytes([r[8], r[9], r[10], r[11]]);
                    msg.extend(&r);
                    match enc {
                        0 => msg.extend(read_n(d, w * h * (bpp as usize / 8))?),
                        PSEUDO_DESKTOP_SIZE => {}
                        other => return Err(format!("unsupported encoding {other}")),
                    }
                }
            }
            1 => {
                let hdr = read_n(d, 5)?;
                let n = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
                msg.extend(hdr);
                msg.extend(read_n(d, n * 6)?);
            }
            2 => {}
            3 => {
                let hdr = read_n(d, 7)?;
                let n = u32::from_be_bytes([hdr[3], hdr[4], hdr[5], hdr[6]]) as usize;
                msg.extend(hdr);
                msg.extend(read_n(d, n.min(16 << 20))?);
            }
            other => return Err(format!("unknown desktop message {other}")),
        }
        let _ = bpp;
        io(v.write_all(&msg))?;
    }
}

fn free_port() -> Res<u16> {
    let l = io(TcpListener::bind("127.0.0.1:0"))?;
    Ok(io(l.local_addr())?.port())
}

/// Base command for a monitorless compositor with its own runtime dir and bridge.
fn comp_command(runtime: &Path, port: u16, token: &str, log_file: &str) -> Command {
    let _ = fs::remove_dir_all(runtime);
    let _ = fs::create_dir_all(runtime);
    let _ = fs::set_permissions(runtime, fs::Permissions::from_mode(0o711));
    let mut c = Command::new(COMP);
    c.args(["--headless", SESSION_SIZE, "--socket", "wayland-0"])
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env_remove("FAVOR_SESSION_USER")
        .env_remove("FAVOR_REMOTE_GREETER")
        .env("XDG_RUNTIME_DIR", runtime)
        .env("FAVOR_REMOTE_BRIDGE_PORT", port.to_string())
        .env("FAVOR_REMOTE_BRIDGE_TOKEN", token)
        .env("FAVOR_COMP_LOG_FILE", log_file)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid only, between fork and exec: the session outlives this viewer.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c
}

/// Starts a sign-in screen; returns (process, port, token, runtime dir) and the login channel.
fn spawn_greeter() -> Res<((Child, u16, String, std::path::PathBuf), mpsc::Receiver<String>)> {
    let port = free_port()?;
    let token = new_token();
    let n = GREETER_SEQ.fetch_add(1, Ordering::Relaxed);
    let runtime = Path::new(RUN_DIR).join(format!("greeter-{n}"));
    let mut c = comp_command(&runtime, port, &token, "/var/log/favor-remote-greeter.log");
    c.env("FAVOR_REMOTE_GREETER", "1").stdout(Stdio::piped());
    let mut child = io(c.spawn())?;
    let (tx, rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(l) = line.strip_prefix("LOGIN ") {
                    let _ = tx.send(l.trim().to_string());
                }
            }
        });
    }
    Ok(((child, port, token, runtime), rx))
}

/// The desktop `login` should see: the local one when they are signed in at the computer,
/// else their own monitorless session (started now if needed).
/// The person already proved who they are on the sign-in screen: open their lock screen.
fn unlock_desktop(runtime: &Path) {
    use std::os::unix::net::UnixStream;
    for _ in 0..50 {
        if let Ok(mut s) = UnixStream::connect(runtime.join("favor-comp.sock")) {
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = s.write_all(b"unlock\n");
            let mut buf = [0u8; 16];
            let _ = s.read(&mut buf);
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn open_desktop_for(login: &str) -> Res<Desktop> {
    let local = favor_config::session_account().map(|a| a.0);
    if local.as_deref() == Some(login) {
        if let Ok(token) = fs::read_to_string(MAIN_TOKEN_PATH) {
            if let Ok(d) = connect_desktop(SESSION_BRIDGE_PORT, token.trim(), Duration::from_secs(2)) {
                unlock_desktop(Path::new("/run/user/0"));
                return Ok(d);
            }
        }
    }
    // Their desktop on another terminal of this computer (fast user switching).
    if let Some((port, token, runtime)) = local_desktop(login) {
        if let Ok(d) = connect_desktop(port, &token, Duration::from_secs(2)) {
            unlock_desktop(Path::new(&runtime));
            return Ok(d);
        }
    }
    let (port, token) = {
        let mut guard = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        let alive = map.get_mut(login).is_some_and(|s| matches!(s.child.try_wait(), Ok(None)));
        if !alive {
            let port = free_port()?;
            let token = new_token();
            let safe: String = login.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
            let runtime = Path::new(RUN_DIR).join(format!("session-{safe}"));
            let mut c = comp_command(&runtime, port, &token, &format!("/var/log/favor-remote-{safe}.log"));
            let audio = start_session_audio(&runtime);
            c.env("FAVOR_SESSION_USER", login)
                .env("PIPEWIRE_REMOTE", runtime.join("pipewire-0"))
                .env("PULSE_SERVER", format!("unix:{}", runtime.join("pulse/native").display()))
                .stdout(Stdio::null());
            let child = io(c.spawn())?;
            log(&format!("started a desktop for {login} (pid {})", child.id()));
            map.insert(login.to_string(), Session { child, port, token, audio });
        }
        let s = &map[login];
        (s.port, s.token.clone())
    };
    let d = connect_desktop(port, &token, Duration::from_secs(30))?;
    let safe: String = login.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    unlock_desktop(&Path::new(RUN_DIR).join(format!("session-{safe}")));
    Ok(d)
}

/// `/run/favor-sessions/<login>`: `pid vt runtime port token` of a desktop on this computer.
fn local_desktop(login: &str) -> Option<(u16, String, String)> {
    let safe: String = login.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    let raw = fs::read_to_string(Path::new("/run/favor-sessions").join(safe)).ok()?;
    let f: Vec<&str> = raw.split_whitespace().collect();
    let pid: i32 = f.first()?.parse().ok()?;
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    if comm.trim() != "favor-comp" {
        return None;
    }
    let port: u16 = f.get(3)?.parse().ok()?;
    let token = f.get(4).filter(|t| **t != "-")?.to_string();
    Some((port, token, f.get(2)?.to_string()))
}

fn reap_sessions() {
    let mut guard = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = guard.as_mut() {
        map.retain(|login, s| {
            let alive = matches!(s.child.try_wait(), Ok(None));
            if !alive {
                log(&format!("desktop of {login} ended"));
                stop_children(&mut s.audio);
            }
            alive
        });
    }
}

fn stop_all_sessions() {
    let mut guard = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = guard.as_mut() {
        for (_, mut s) in map.drain() {
            let _ = s.child.kill();
            let _ = s.child.wait();
            stop_children(&mut s.audio);
        }
    }
}
