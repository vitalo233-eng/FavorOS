//! X11 XDND file-drop bridge: delivers `file://` URIs dragged from FavorOS Files or Desktop
//! directly onto XWayland windows (including Wine / Windows programs) using the Xdnd v5 protocol.
//! Runs on a short-lived helper thread so the compositor event loop is never blocked.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageData, ClientMessageEvent, ConnectionExt, CreateWindowAux,
    EventMask, PropMode, SelectionNotifyEvent, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Formats a list of `file://` URIs into an RFC 2483 `text/uri-list` payload (`\r\n`-terminated).
pub fn format_uri_list(uris: &[String]) -> Vec<u8> {
    let mut out = String::new();
    for u in uris {
        out.push_str(u);
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// Converts local filesystem paths into percent-encoded `file://` URIs suitable for `text/uri-list`.
pub fn paths_to_file_uris(paths: &[std::path::PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| {
            let s = p.to_string_lossy();
            let mut out = String::from("file://");
            for &b in s.as_bytes() {
                let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
                if keep {
                    out.push(b as char);
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            out
        })
        .collect()
}

/// Delivers `uris` as an Xdnd v5 `text/uri-list` drop onto X11 window `target_win` at screen
/// coordinates `(root_x, root_y)` on XWayland display `:display`.
pub fn drop_uris_on_x11(display: u32, target_win: u32, root_x: i32, root_y: i32, uris: Vec<String>) {
    if uris.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("favor-xdnd-drop".into())
        .spawn(move || {
            if let Err(err) = drop_uris_sync(display, target_win, root_x, root_y, &uris) {
                tracing::debug!(?err, target_win, "Xdnd file drop to X11 window failed");
            }
        });
}

fn intern(conn: &RustConnection, name: &[u8]) -> Result<Atom, Box<dyn std::error::Error>> {
    Ok(conn.intern_atom(false, name)?.reply()?.atom)
}

/// Walks down child windows from `root_target` to find the deepest `XdndAware` window (Wine's
/// `winex11.drv` sets `XdndAware` on top-level HWNDs, which may be the window itself or a child).
fn find_xdnd_aware(
    conn: &RustConnection,
    win: u32,
    xdnd_aware: Atom,
    depth: u8,
) -> Option<(u32, u32)> {
    if let Ok(cookie) = conn.get_property(false, win, xdnd_aware, AtomEnum::ANY, 0, 4) {
        if let Ok(reply) = cookie.reply() {
            if reply.value_len >= 1 {
                if let Some(ver) = reply.value32().and_then(|mut it| it.next()) {
                    if ver >= 3 {
                        return Some((win, ver.min(5)));
                    }
                }
            }
        }
    }
    if depth == 0 {
        return None;
    }
    if let Ok(cookie) = conn.query_tree(win) {
        if let Ok(tree) = cookie.reply() {
            for child in tree.children.into_iter().rev() {
                if let Some(found) = find_xdnd_aware(conn, child, xdnd_aware, depth - 1) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn send_client_msg(
    conn: &RustConnection,
    dest: u32,
    msg_type: Atom,
    data: [u32; 5],
) -> Result<(), Box<dyn std::error::Error>> {
    let ev = ClientMessageEvent {
        response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
        format: 32,
        sequence: 0,
        window: dest,
        type_: msg_type,
        data: ClientMessageData::from(data),
    };
    conn.send_event(false, dest, EventMask::NO_EVENT, ev)?;
    Ok(())
}

fn drop_uris_sync(
    display: u32,
    target_win: u32,
    root_x: i32,
    root_y: i32,
    uris: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen_num) = RustConnection::connect(Some(&format!(":{display}")))?;
    let screen = &conn.setup().roots[screen_num];

    let xdnd_aware = intern(&conn, b"XdndAware")?;
    let xdnd_enter = intern(&conn, b"XdndEnter")?;
    let xdnd_position = intern(&conn, b"XdndPosition")?;
    let xdnd_status = intern(&conn, b"XdndStatus")?;
    let xdnd_drop = intern(&conn, b"XdndDrop")?;
    let xdnd_finished = intern(&conn, b"XdndFinished")?;
    let xdnd_action_copy = intern(&conn, b"XdndActionCopy")?;
    let xdnd_selection = intern(&conn, b"XdndSelection")?;
    let xdnd_type_list = intern(&conn, b"XdndTypeList")?;
    let uri_list_atom = intern(&conn, b"text/uri-list")?;
    let targets_atom = intern(&conn, b"TARGETS")?;

    let (dest_win, version) = find_xdnd_aware(&conn, target_win, xdnd_aware, 3)
        .unwrap_or((target_win, 5));

    // Create a hidden helper window to own XdndSelection and receive XdndStatus / SelectionRequest.
    let src_win = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        src_win,
        screen.root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new(),
    )?;
    conn.change_property32(
        PropMode::REPLACE,
        src_win,
        xdnd_type_list,
        AtomEnum::ATOM,
        &[uri_list_atom],
    )?;
    conn.set_selection_owner(src_win, xdnd_selection, x11rb::CURRENT_TIME)?;

    let payload = format_uri_list(uris);

    // 1. XdndEnter: flags = (version << 24), types[0] = text/uri-list.
    send_client_msg(
        &conn,
        dest_win,
        xdnd_enter,
        [src_win, version << 24, uri_list_atom, 0, 0],
    )?;

    // 2. XdndPosition: packed (root_x << 16 | root_y), action = XdndActionCopy.
    let packed_pos = (((root_x.max(0) as u32) & 0xFFFF) << 16) | ((root_y.max(0) as u32) & 0xFFFF);
    send_client_msg(
        &conn,
        dest_win,
        xdnd_position,
        [src_win, 0, packed_pos, x11rb::CURRENT_TIME, xdnd_action_copy],
    )?;
    conn.flush()?;

    let serve_selection = |req: &x11rb::protocol::xproto::SelectionRequestEvent| {
        let prop = if req.property == 0 { req.target } else { req.property };
        let ok = if req.target == targets_atom {
            conn.change_property32(
                PropMode::REPLACE,
                req.requestor,
                prop,
                AtomEnum::ATOM,
                &[targets_atom, uri_list_atom],
            )
            .is_ok()
        } else if req.target == uri_list_atom {
            conn.change_property8(
                PropMode::REPLACE,
                req.requestor,
                prop,
                uri_list_atom,
                &payload,
            )
            .is_ok()
        } else {
            false
        };
        let notify = SelectionNotifyEvent {
            response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property: if ok { prop } else { 0 },
        };
        let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
        let _ = conn.flush();
    };

    // Wait briefly for XdndStatus (serving any early SelectionRequest Wine sends during Enter/Position).
    let status_deadline = Instant::now() + Duration::from_millis(250);
    while Instant::now() < status_deadline {
        if let Some(ev) = conn.poll_for_event()? {
            match ev {
                Event::SelectionRequest(req) => serve_selection(&req),
                Event::ClientMessage(cm) if cm.type_ == xdnd_status => break,
                _ => {}
            }
        } else {
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    // 3. XdndDrop.
    send_client_msg(
        &conn,
        dest_win,
        xdnd_drop,
        [src_win, 0, x11rb::CURRENT_TIME, 0, 0],
    )?;
    conn.flush()?;

    // Serve SelectionRequest(s) until XdndFinished arrives or 1.5s elapses.
    let drop_deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < drop_deadline {
        if let Some(ev) = conn.poll_for_event()? {
            match ev {
                Event::SelectionRequest(req) => serve_selection(&req),
                Event::ClientMessage(cm) if cm.type_ == xdnd_finished => break,
                _ => {}
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let _ = conn.destroy_window(src_win);
    let _ = conn.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn encodes_paths_and_formats_uri_list() {
        let uris = paths_to_file_uris(&[
            PathBuf::from("/home/user/My Song #1.wav"),
            PathBuf::from("/tmp/plain.txt"),
        ]);
        assert_eq!(
            uris,
            vec!["file:///home/user/My%20Song%20%231.wav", "file:///tmp/plain.txt"]
        );
        let body = format_uri_list(&uris);
        assert_eq!(
            body,
            b"file:///home/user/My%20Song%20%231.wav\r\nfile:///tmp/plain.txt\r\n"
        );
    }
}
