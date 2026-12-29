use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TIMEOUT: Duration = Duration::from_secs(30);

fn socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir).join("favor-comp.sock");
        }
    }
    PathBuf::from("/run/favor-comp.sock")
}

fn quote_exec_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '\\')
    {
        return arg.to_string();
    }

    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    for ch in arg.chars() {
        if ch == '\\' || ch == '"' {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

fn build_command_line(args: &[String]) -> Option<String> {
    if args.is_empty() {
        return None;
    }
    if args.len() == 1 {
        let line = args[0].trim();
        return (!line.is_empty()).then(|| line.to_string());
    }

    if args[0] == "exec" {
        let mut parts = Vec::with_capacity(args.len());
        parts.push(args[0].clone());
        for arg in &args[1..] {
            parts.push(quote_exec_arg(arg));
        }
        Some(parts.join(" "))
    } else if args[0] == "launch-feedback" && args.get(1).map(String::as_str) == Some("--done") {
        let rest = args[2..].join(" ");
        if rest.trim().is_empty() {
            Some("launch-feedback-done".to_string())
        } else {
            Some(format!("launch-feedback-done {rest}"))
        }
    } else {
        Some(args.join(" "))
    }
}

fn is_ok_response(response: &str) -> bool {
    response == "ok"
        || response.starts_with("ok ")
        || response.starts_with('[')
        || response.starts_with('{')
}

fn print_usage() {
    println!("USAGE: favor-ctl <COMMAND> [ARGS...]");
    println!();
    println!("COMMANDS:");
    println!("    screenshot <path.png>                      Save next rendered frame of each output");
    println!("    stats                                      Show frame stats, outputs, windows, and RSS");
    println!("    status                                     Show workspace, focus, primary output, and layout");
    println!("    outputs                                    List outputs and available modes as JSON");
    println!("    output <name> mode <w>x<h>[@<hz>] [--try N] Change output mode (with optional trial revert)");
    println!("    output <name> scale <1.0..3.0>             Change output scale (step 0.25)");
    println!("    output <name> transform <normal|90|180|270> Rotate output");
    println!("    output <name> enable|disable|primary       Enable, disable, or mark output as primary");
    println!("    output <name> position <x>,<y>             Set output logical position");
    println!("    output <name> vrr <on|off>                 Toggle Variable Refresh Rate if supported");
    println!("    output-confirm                             Confirm pending --try display changes");
    println!("    output-revert                              Revert pending --try display changes immediately");
    println!("    layout <next|index>                        Switch active keyboard layout");
    println!("    subscribe                                  Stream compositor events (layout, workspace, focus, lock, power-menu)");
    println!("    windows                                    List windows with id, app_id, title, workspace, geometry");
    println!("    exec <command...>                          Launch a program in the compositor environment");
    println!("    launch-feedback <id>                       Show cursor launch indicator for <id>");
    println!("    launch-feedback-done <id>                  Finish cursor launch indicator for <id>");
    println!("    workspace <n>                              Switch to workspace <n>");
    println!("    focus <id>                                 Focus and raise window <id>");
    println!("    close <id>                                 Close window <id>");
    println!("    maximize <id>                              Toggle maximize/restore on window <id>");
    println!("    bubble <id>                                Put window <id> into a circle at the edge, or back");
    println!("    hint <text>                                Show a few words at the bottom of the screen");
    println!("    window-menu <id>                           Open the menu of window <id>");
    println!("    minimize <id>                              Toggle minimize/restore on window <id>");
    println!("    snap <id> <zone>                           Snap window <id> (left|right|top-left|top-right|bottom-left|bottom-right|maximize|none)");
    println!("    move <id> <ws>                             Move window <id> to workspace <ws>");
    println!("    tablet-state                               Show live graphics tablet pen/pad state as JSON");
    println!("    tablet-list                                List connected graphics tablets and dimensions as JSON");
    println!("    notify <title> [body...]                   Send desktop notification via org.freedesktop.Notifications");
}

fn parse_dbus_unix_path(addr: &str) -> Option<PathBuf> {
    for part in addr.split(';') {
        if let Some(rest) = part.strip_prefix("unix:") {
            for kv in rest.split(',') {
                if let Some(raw) = kv.strip_prefix("path=") {
                    if !raw.is_empty() {
                        return Some(PathBuf::from(raw));
                    }
                }
            }
        }
    }
    None
}

fn session_dbus_socket_path() -> Result<PathBuf, String> {
    if let Ok(addr) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        if let Some(p) = parse_dbus_unix_path(&addr) {
            return Ok(p);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.trim().is_empty() {
            candidates.push(PathBuf::from(dir).join("bus"));
        }
    }
    candidates.push(PathBuf::from("/run/user/0/bus"));
    candidates.push(PathBuf::from("/run/bus"));
    for p in &candidates {
        if p.exists() {
            return Ok(p.clone());
        }
    }
    Err(format!(
        "session D-Bus socket not found (checked {:?})",
        candidates
    ))
}

fn current_uid_hex() -> String {
    let uid = std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(0);
    let dec = uid.to_string();
    let mut hex = String::with_capacity(dec.len() * 2);
    for b in dec.bytes() {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    pad_to(buf, 4);
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_i32(buf: &mut Vec<u8>, v: i32) {
    pad_to(buf, 4);
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_string(buf: &mut Vec<u8>, s: &str) {
    push_u32(buf, s.len() as u32);
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn push_signature(buf: &mut Vec<u8>, sig: &str) {
    buf.push(sig.len() as u8);
    buf.extend_from_slice(sig.as_bytes());
    buf.push(0);
}

fn push_header_field_str(fields: &mut Vec<u8>, code: u8, sig: &str, val: &str) {
    pad_to(fields, 8);
    fields.push(code);
    push_signature(fields, sig);
    if sig == "g" {
        push_signature(fields, val);
    } else {
        push_string(fields, val);
    }
}

fn build_dbus_method_call(
    serial: u32,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    body_sig: Option<&str>,
    body: &[u8],
) -> Vec<u8> {
    let mut fields = Vec::new();
    push_header_field_str(&mut fields, 1, "o", path);
    push_header_field_str(&mut fields, 2, "s", iface);
    push_header_field_str(&mut fields, 3, "s", member);
    push_header_field_str(&mut fields, 6, "s", dest);
    if let Some(sig) = body_sig {
        push_header_field_str(&mut fields, 8, "g", sig);
    }

    let mut msg = Vec::with_capacity(64 + fields.len() + body.len());
    msg.push(b'l'); // little-endian
    msg.push(1); // METHOD_CALL
    msg.push(0); // flags
    msg.push(1); // protocol version
    msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
    msg.extend_from_slice(&serial.to_le_bytes());
    msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    msg.extend_from_slice(&fields);
    pad_to(&mut msg, 8);
    msg.extend_from_slice(body);
    msg
}

const SYSTEM_APP_NAME: &str = "FavorOS";

fn build_notify_body(app_name: &str, summary: &str, body: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    push_string(&mut buf, app_name); // s: app_name
    push_u32(&mut buf, 0); // u: replaces_id
    push_string(&mut buf, ""); // s: app_icon
    push_string(&mut buf, summary); // s: summary
    push_string(&mut buf, body); // s: body
    push_u32(&mut buf, 0); // as: actions (empty)
    push_u32(&mut buf, 0); // a{sv}: hints length = 0
    pad_to(&mut buf, 8); // D-Bus spec: pad to element (dict-entry) 8-byte alignment even when empty
    push_i32(&mut buf, -1); // i: expire_timeout (-1 = server default)
    buf
}

#[derive(Debug)]
struct DbusReply {
    msg_type: u8,
    reply_serial: Option<u32>,
    error_name: Option<String>,
    body: Vec<u8>,
    little_endian: bool,
}

fn read_u32_at(data: &[u8], off: &mut usize, le: bool) -> io::Result<u32> {
    let rem = *off % 4;
    if rem != 0 {
        *off += 4 - rem;
    }
    if *off + 4 > data.len() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated u32"));
    }
    let bytes: [u8; 4] = data[*off..*off + 4]
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated u32"))?;
    *off += 4;
    Ok(if le {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

fn read_string_at(data: &[u8], off: &mut usize, le: bool) -> io::Result<String> {
    let len = read_u32_at(data, off, le)? as usize;
    if *off + len + 1 > data.len() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated string"));
    }
    let s = String::from_utf8_lossy(&data[*off..*off + len]).into_owned();
    *off += len + 1;
    Ok(s)
}

fn read_dbus_message<R: Read>(reader: &mut R) -> io::Result<DbusReply> {
    let mut fixed = [0u8; 16];
    reader.read_exact(&mut fixed)?;
    let le = match fixed[0] {
        b'l' => true,
        b'B' => false,
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid D-Bus endian byte: {other}"),
            ));
        }
    };
    let msg_type = fixed[1];
    let u32_from = |s: &[u8]| -> u32 {
        let b = [s[0], s[1], s[2], s[3]];
        if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
    };
    let body_len = u32_from(&fixed[4..8]) as usize;
    let fields_len = u32_from(&fixed[12..16]) as usize;
    let padded_fields = (fields_len + 7) & !7;
    if padded_fields > 1024 * 1024 || body_len > 4 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "D-Bus message too large"));
    }

    let mut fields = vec![0u8; padded_fields];
    reader.read_exact(&mut fields)?;
    let mut body = vec![0u8; body_len];
    reader.read_exact(&mut body)?;

    let mut reply_serial = None;
    let mut error_name = None;
    let mut off = 0usize;
    while off < fields_len {
        let rem = off % 8;
        if rem != 0 {
            off += 8 - rem;
        }
        if off >= fields_len {
            break;
        }
        let code = fields[off];
        off += 1;
        if off >= fields_len {
            break;
        }
        let sig_len = fields[off] as usize;
        off += 1;
        if off + sig_len + 1 > fields_len {
            break;
        }
        let sig = std::str::from_utf8(&fields[off..off + sig_len]).unwrap_or("");
        off += sig_len + 1;
        match sig {
            "u" => {
                let val = read_u32_at(&fields[..fields_len], &mut off, le)?;
                if code == 5 {
                    reply_serial = Some(val);
                }
            }
            "s" | "o" => {
                let val = read_string_at(&fields[..fields_len], &mut off, le)?;
                if code == 4 {
                    error_name = Some(val);
                }
            }
            "g" => {
                if off >= fields_len {
                    break;
                }
                let gl = fields[off] as usize;
                off = (off + 1 + gl + 1).min(fields_len);
            }
            _ => break,
        }
    }

    Ok(DbusReply {
        msg_type,
        reply_serial,
        error_name,
        body,
        little_endian: le,
    })
}

fn wait_dbus_reply<R: Read>(reader: &mut R, serial: u32) -> Result<DbusReply, String> {
    for _ in 0..64 {
        let msg = read_dbus_message(reader).map_err(|e| format!("D-Bus read error: {e}"))?;
        if msg.reply_serial == Some(serial) {
            if msg.msg_type == 3 {
                let mut off = 0;
                let detail = read_string_at(&msg.body, &mut off, msg.little_endian).unwrap_or_default();
                let name = msg.error_name.unwrap_or_else(|| "org.freedesktop.DBus.Error".into());
                return Err(if detail.is_empty() {
                    name
                } else {
                    format!("{name}: {detail}")
                });
            }
            return Ok(msg);
        }
    }
    Err("timed out waiting for D-Bus reply".to_string())
}

fn send_dbus_notify_over_socket(
    socket_path: &Path,
    dest: &str,
    summary: &str,
    body: &str,
) -> Result<u32, String> {
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|e| format!("connect {}: {e}", socket_path.display()))?;
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = stream.set_read_timeout(Some(WRITE_TIMEOUT));

    // SASL EXTERNAL authentication.
    let auth_line = format!("\0AUTH EXTERNAL {}\r\n", current_uid_hex());
    stream
        .write_all(auth_line.as_bytes())
        .map_err(|e| format!("D-Bus auth write: {e}"))?;
    stream.flush().map_err(|e| format!("D-Bus auth flush: {e}"))?;

    let mut reader = BufReader::new(stream.try_clone().map_err(|e| format!("clone socket: {e}"))?);
    let mut resp = String::new();
    reader
        .read_line(&mut resp)
        .map_err(|e| format!("D-Bus auth read: {e}"))?;
    if !resp.starts_with("OK ") {
        // Fallback to ANONYMOUS if EXTERNAL was rejected.
        stream
            .write_all(b"AUTH ANONYMOUS \r\n")
            .map_err(|e| format!("D-Bus anon write: {e}"))?;
        stream.flush().map_err(|e| format!("D-Bus anon flush: {e}"))?;
        resp.clear();
        reader
            .read_line(&mut resp)
            .map_err(|e| format!("D-Bus anon read: {e}"))?;
        if !resp.starts_with("OK ") {
            return Err(format!("D-Bus authentication failed: {}", resp.trim()));
        }
    }
    stream
        .write_all(b"BEGIN\r\n")
        .map_err(|e| format!("D-Bus BEGIN write: {e}"))?;

    // 1. org.freedesktop.DBus.Hello
    let hello = build_dbus_method_call(
        1,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "Hello",
        None,
        &[],
    );
    stream
        .write_all(&hello)
        .map_err(|e| format!("D-Bus Hello write: {e}"))?;
    stream.flush().map_err(|e| format!("D-Bus Hello flush: {e}"))?;
    let _ = wait_dbus_reply(&mut reader, 1)?;

    // 2. org.freedesktop.Notifications.Notify
    // Notifications of the system itself (updates, disks, favor-init) carry its name, so
    // Settings lists them as "FavorOS" rather than as a tool.
    let notify_body = build_notify_body(SYSTEM_APP_NAME, summary, body);
    let notify = build_dbus_method_call(
        2,
        dest,
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        Some("susssasa{sv}i"),
        &notify_body,
    );
    stream
        .write_all(&notify)
        .map_err(|e| format!("D-Bus Notify write: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("D-Bus Notify flush: {e}"))?;

    let reply = wait_dbus_reply(&mut reader, 2)?;
    let mut off = 0;
    let id = read_u32_at(&reply.body, &mut off, reply.little_endian).unwrap_or(0);
    Ok(id)
}

fn run_notify_command(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("err usage: favor-ctl notify <title> [body...]");
        return ExitCode::from(2);
    }
    let summary = &args[0];
    let body = if args.len() > 1 {
        args[1..].join(" ")
    } else {
        String::new()
    };
    let sock = match session_dbus_socket_path() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("err {err}");
            return ExitCode::from(1);
        }
    };
    let dest = std::env::var("FAVOR_NOTIFY_NAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "org.freedesktop.Notifications".to_string());
    match send_dbus_notify_over_socket(&sock, &dest, summary, &body) {
        Ok(id) => {
            println!("ok {id}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("err {err}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        return ExitCode::from(2);
    }
    if args.len() == 1 && (args[0] == "-h" || args[0] == "--help") {
        print_usage();
        return ExitCode::SUCCESS;
    }
    if args[0] == "notify" {
        return run_notify_command(&args[1..]);
    }

    let Some(command_line) = build_command_line(&args) else {
        eprintln!("err empty command");
        return ExitCode::from(1);
    };

    let path = socket_path();
    let mut stream = match UnixStream::connect(&path) {
        Ok(stream) => stream,
        Err(err) => {
            eprintln!("err failed to connect to {}: {err}", path.display());
            return ExitCode::from(1);
        }
    };

    let is_subscribe = command_line == "subscribe";
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = stream.set_read_timeout(if is_subscribe { None } else { Some(READ_TIMEOUT) });

    if let Err(err) = writeln!(stream, "{command_line}") {
        eprintln!("err failed to write command: {err}");
        return ExitCode::from(1);
    }
    if let Err(err) = stream.flush() {
        eprintln!("err failed to flush command: {err}");
        return ExitCode::from(1);
    }

    let mut reader = BufReader::new(stream);
    if is_subscribe {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return ExitCode::SUCCESS,
                Ok(_) => {
                    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
                    println!("{trimmed}");
                    let _ = std::io::stdout().flush();
                }
                Err(err) => {
                    eprintln!("err failed to read event stream: {err}");
                    return ExitCode::from(1);
                }
            }
        }
    }

    let mut response = String::new();
    match reader.read_line(&mut response) {
        Ok(0) => {
            eprintln!("err empty response from compositor");
            return ExitCode::from(1);
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!("err failed to read response: {err}");
            return ExitCode::from(1);
        }
    }

    let trimmed = response.trim_end_matches(&['\r', '\n'][..]);
    println!("{trimmed}");

    if is_ok_response(trimmed) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_preserves_exec_quotes() {
        let args = vec![
            "exec".to_string(),
            "sh".to_string(),
            "-c".to_string(),
            "echo hello world".to_string(),
        ];
        assert_eq!(
            build_command_line(&args),
            Some("exec sh -c \"echo hello world\"".to_string())
        );
    }

    #[test]
    fn command_line_joins_screenshot_path() {
        let args = vec!["screenshot".to_string(), "/tmp/a.png".to_string()];
        assert_eq!(
            build_command_line(&args),
            Some("screenshot /tmp/a.png".to_string())
        );
    }

    #[test]
    fn command_line_builds_launch_feedback_subcommands() {
        assert_eq!(
            build_command_line(&["launch-feedback".to_string(), "notepad.exe".to_string()]),
            Some("launch-feedback notepad.exe".to_string())
        );
        assert_eq!(
            build_command_line(&["launch-feedback-done".to_string(), "notepad.exe".to_string()]),
            Some("launch-feedback-done notepad.exe".to_string())
        );
        assert_eq!(
            build_command_line(&[
                "launch-feedback".to_string(),
                "--done".to_string(),
                "notepad.exe".to_string(),
            ]),
            Some("launch-feedback-done notepad.exe".to_string())
        );
        assert_eq!(
            build_command_line(&["launch-feedback".to_string(), "--done".to_string()]),
            Some("launch-feedback-done".to_string())
        );
    }

    #[test]
    fn response_status_check() {
        assert!(is_ok_response("ok"));
        assert!(is_ok_response("ok /tmp/a.png"));
        assert!(is_ok_response("[{\"name\":\"eDP-1\"}]"));
        assert!(is_ok_response("[]"));
        assert!(!is_ok_response("err no outputs"));
        assert!(!is_ok_response("error: unknown output"));
        assert!(!is_ok_response("okay"));
        assert!(!is_ok_response(""));
    }

    #[test]
    fn dbus_unix_path_parsing_and_notify_wire_exchange() {
        assert_eq!(
            parse_dbus_unix_path("unix:path=/run/user/0/bus,guid=deadbeef"),
            Some(PathBuf::from("/run/user/0/bus"))
        );
        assert_eq!(parse_dbus_unix_path("tcp:host=127.0.0.1"), None);

        let sock_path = std::env::temp_dir().join(format!(
            "favor-ctl-dbus-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).expect("bind mock dbus");

        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(s.try_clone().expect("clone"));
            // Read initial NUL + AUTH line, then BEGIN.
            let mut nul = [0u8; 1];
            reader.read_exact(&mut nul).expect("nul");
            assert_eq!(nul[0], 0);
            let mut auth = String::new();
            reader.read_line(&mut auth).expect("auth");
            assert!(auth.starts_with("AUTH EXTERNAL "));
            s.write_all(b"OK 0123456789abcdef\r\n").expect("ok");
            let mut begin = String::new();
            reader.read_line(&mut begin).expect("begin");
            assert_eq!(begin, "BEGIN\r\n");

            // 1. Hello call -> reply with unique name.
            let hello = read_dbus_message(&mut reader).expect("hello");
            assert_eq!(hello.msg_type, 1);
            let mut reply1_fields = Vec::new();
            pad_to(&mut reply1_fields, 8);
            reply1_fields.push(5); // REPLY_SERIAL
            push_signature(&mut reply1_fields, "u");
            push_u32(&mut reply1_fields, 1);
            let mut reply1_body = Vec::new();
            push_string(&mut reply1_body, ":1.42");
            let mut reply1 = vec![b'l', 2, 0, 1];
            reply1.extend_from_slice(&(reply1_body.len() as u32).to_le_bytes());
            reply1.extend_from_slice(&1u32.to_le_bytes());
            reply1.extend_from_slice(&(reply1_fields.len() as u32).to_le_bytes());
            reply1.extend_from_slice(&reply1_fields);
            pad_to(&mut reply1, 8);
            reply1.extend_from_slice(&reply1_body);
            s.write_all(&reply1).expect("write reply1");

            // 2. Notify call -> verify summary + body, reply with notification id 77.
            let notify = read_dbus_message(&mut reader).expect("notify");
            assert_eq!(notify.msg_type, 1);
            let mut off = 0;
            assert_eq!(read_string_at(&notify.body, &mut off, true).unwrap(), SYSTEM_APP_NAME);
            assert_eq!(read_u32_at(&notify.body, &mut off, true).unwrap(), 0);
            assert_eq!(read_string_at(&notify.body, &mut off, true).unwrap(), "");
            assert_eq!(read_string_at(&notify.body, &mut off, true).unwrap(), "Hello");
            assert_eq!(read_string_at(&notify.body, &mut off, true).unwrap(), "World message");

            let mut reply2_fields = Vec::new();
            pad_to(&mut reply2_fields, 8);
            reply2_fields.push(5); // REPLY_SERIAL
            push_signature(&mut reply2_fields, "u");
            push_u32(&mut reply2_fields, 2);
            let mut reply2_body = Vec::new();
            push_u32(&mut reply2_body, 77);
            let mut reply2 = vec![b'l', 2, 0, 1];
            reply2.extend_from_slice(&(reply2_body.len() as u32).to_le_bytes());
            reply2.extend_from_slice(&2u32.to_le_bytes());
            reply2.extend_from_slice(&(reply2_fields.len() as u32).to_le_bytes());
            reply2.extend_from_slice(&reply2_fields);
            pad_to(&mut reply2, 8);
            reply2.extend_from_slice(&reply2_body);
            s.write_all(&reply2).expect("write reply2");
        });

        let id = send_dbus_notify_over_socket(
            &sock_path,
            "org.freedesktop.Notifications",
            "Hello",
            "World message",
        )
        .expect("notify succeeds");
        assert_eq!(id, 77);
        server.join().expect("server thread");
        let _ = std::fs::remove_file(&sock_path);
    }
}
