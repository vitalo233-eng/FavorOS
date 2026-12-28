use std::{
    collections::HashMap,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    sync::Arc,
    time::Duration,
};

use smithay::{
    input::keyboard::LedState,
    output::Output,
    reexports::{
        calloop::EventLoop,
        wayland_server::{backend::ClientId, protocol::wl_surface::WlSurface, Display},
    },
    wayland::security_context::SecurityContext,
};

use favor_comp::{
    frame_stats::BackendKind,
    protocols::security::ProtocolGlobal,
    state::{Backend, ClientState, FavorState},
};

struct HeadlessBackend;

impl Backend for HeadlessBackend {
    const HAS_RELATIVE_MOTION: bool = true;
    const HAS_GESTURES: bool = true;

    fn seat_name(&self) -> String {
        String::from("seat-headless")
    }
    fn reset_buffers(&mut self, _output: &Output) {}
    fn early_import(&mut self, _surface: &WlSurface) {}
    fn update_led_state(&mut self, _led_state: LedState) {}
}

/// Minimal Wayland wire message encoder (host endianness, 32-bit word aligned).
fn write_wl_msg(stream: &mut UnixStream, object_id: u32, opcode: u16, payload: &[u32]) {
    let total_bytes = (8 + payload.len() * 4) as u16;
    let size_and_op = ((total_bytes as u32) << 16) | (opcode as u32);
    let mut bytes = Vec::with_capacity(total_bytes as usize);
    bytes.extend_from_slice(&object_id.to_ne_bytes());
    bytes.extend_from_slice(&size_and_op.to_ne_bytes());
    for word in payload {
        bytes.extend_from_slice(&word.to_ne_bytes());
    }
    stream.write_all(&bytes).expect("write wayland message");
}

fn encode_wl_string(s: &str) -> Vec<u32> {
    let mut raw = s.as_bytes().to_vec();
    raw.push(0); // NUL terminator
    let len = raw.len() as u32;
    while !raw.len().is_multiple_of(4) {
        raw.push(0);
    }
    let mut words = Vec::with_capacity(1 + raw.len() / 4);
    words.push(len);
    for chunk in raw.as_chunks::<4>().0 {
        words.push(u32::from_ne_bytes(*chunk));
    }
    words
}

/// Collect all `(interface_name -> (global_name, version))` events from `wl_registry`
/// using a `wl_display.get_registry` + `wl_display.sync` roundtrip over a `UnixStream` pair.
fn fetch_registry_globals(
    event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
    state: &mut FavorState<HeadlessBackend>,
    client_state: ClientState,
) -> (ClientId, UnixStream, HashMap<String, (u32, u32)>) {
    let (server_sock, mut client_sock) = UnixStream::pair().expect("UnixStream::pair");
    client_sock
        .set_nonblocking(true)
        .expect("set client socket nonblocking");

    let client = state
        .display_handle
        .insert_client(server_sock, Arc::new(client_state))
        .expect("insert_client");
    let client_id = client.id();

    // wl_display (id=1): opcode 1 = get_registry(new_id=2), opcode 0 = sync(new_id=3)
    write_wl_msg(&mut client_sock, 1, 1, &[2]);
    write_wl_msg(&mut client_sock, 1, 0, &[3]);

    let mut globals = HashMap::new();
    let mut buf = Vec::new();
    let mut done = false;

    for _ in 0..32 {
        event_loop
            .dispatch(Some(Duration::from_millis(5)), state)
            .expect("dispatch event loop");
        state
            .display_handle
            .flush_clients()
            .expect("flush clients");

        let mut chunk = [0u8; 4096];
        loop {
            match client_sock.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("read from client socket failed: {err}"),
            }
        }

        let mut cursor = 0usize;
        while buf.len().saturating_sub(cursor) >= 8 {
            let obj_id = u32::from_ne_bytes(buf[cursor..cursor + 4].try_into().unwrap());
            let word1 = u32::from_ne_bytes(buf[cursor + 4..cursor + 8].try_into().unwrap());
            let opcode = (word1 & 0xFFFF) as u16;
            let size = (word1 >> 16) as usize;
            if size < 8 || buf.len().saturating_sub(cursor) < size {
                break;
            }
            let payload = &buf[cursor + 8..cursor + size];
            cursor += size;

            // wl_registry (id=2), opcode 0 = global(name: u32, interface: string, version: u32)
            if obj_id == 2 && opcode == 0 && payload.len() >= 12 {
                let name = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                let str_len = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as usize;
                let padded = (str_len + 3) & !3;
                if 8 + padded + 4 <= payload.len() && str_len > 0 {
                    let iface_bytes = &payload[8..8 + str_len - 1];
                    let iface = String::from_utf8_lossy(iface_bytes).into_owned();
                    let version =
                        u32::from_ne_bytes(payload[8 + padded..8 + padded + 4].try_into().unwrap());
                    globals.insert(iface, (name, version));
                }
            } else if obj_id == 3 && opcode == 0 {
                // wl_callback.done
                done = true;
            }
        }
        buf.drain(..cursor);

        if done {
            break;
        }
    }

    assert!(done, "wl_display.sync callback did not complete");
    (client_id, client_sock, globals)
}

#[test]
fn headless_registry_advertises_all_protocols_and_filters_sandboxed_clients() {
    let mut event_loop: EventLoop<'static, FavorState<HeadlessBackend>> =
        EventLoop::try_new().expect("create event loop");
    let display: Display<FavorState<HeadlessBackend>> =
        Display::new().expect("create wayland display");
    let mut state = FavorState::init_headless(
        display,
        event_loop.handle(),
        HeadlessBackend,
        BackendKind::Pixman,
    );

    // 1. Trusted (unsandboxed) client sees every protocol global.
    let (trusted_client_id, _trusted_sock, trusted_globals) =
        fetch_registry_globals(&mut event_loop, &mut state, ClientState::default());

    let expected_trusted = [
        "wl_compositor",
        "wl_shm",
        "wl_seat",
        "wl_data_device_manager",
        "zwp_primary_selection_device_manager_v1",
        "zwlr_data_control_manager_v1",
        "zwlr_layer_shell_v1",
        "xdg_wm_base",
        "zxdg_decoration_manager_v1",
        "xdg_activation_v1",
        "zxdg_exporter_v2",
        "zxdg_importer_v2",
        "xdg_wm_dialog_v1",
        "xdg_toplevel_icon_manager_v1",
        "wp_viewporter",
        "wp_fractional_scale_manager_v1",
        "wp_single_pixel_buffer_manager_v1",
        "wp_presentation",
        "wp_content_type_manager_v1",
        "wp_cursor_shape_manager_v1",
        "zwp_pointer_constraints_v1",
        "zwp_relative_pointer_manager_v1",
        "zwp_pointer_gestures_v1",
        "ext_idle_notifier_v1",
        "zwp_idle_inhibit_manager_v1",
        "ext_session_lock_manager_v1",
        "ext_foreign_toplevel_list_v1",
        "zwlr_foreign_toplevel_manager_v1",
        "zwlr_screencopy_manager_v1",
        "ext_output_image_capture_source_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_image_copy_capture_manager_v1",
        "zwp_tablet_manager_v2",
        "zwp_text_input_manager_v3",
        "zwp_input_method_manager_v2",
        "zwp_virtual_keyboard_manager_v1",
        "wp_security_context_manager_v1",
    ];
    for iface in expected_trusted {
        assert!(
            trusted_globals.contains_key(iface),
            "trusted client missing expected global '{iface}'"
        );
    }

    // Pixman/headless backend must NOT advertise zwp_linux_dmabuf_v1.
    assert!(
        !trusted_globals.contains_key("zwp_linux_dmabuf_v1"),
        "Pixman/headless mode must not advertise zwp_linux_dmabuf_v1"
    );

    // 2. Sandboxed (Flatpak) client attached to wp_security_context_v1 must NOT see privileged globals.
    let sandboxed_state = ClientState {
        security_context: Some(SecurityContext {
            sandbox_engine: Some("flatpak".into()),
            app_id: Some("org.example.Sandboxed".into()),
            instance_id: Some("42".into()),
            creator_client_id: trusted_client_id,
        }),
        ..ClientState::default()
    };
    let (_sandboxed_id, _sandboxed_sock, sandboxed_globals) =
        fetch_registry_globals(&mut event_loop, &mut state, sandboxed_state);

    for &(proto, allowed) in ProtocolGlobal::SANDBOX_POLICY_TABLE {
        let iface = proto.interface_name();
        // Skip globals that depend on hardware outputs or GLES dmabuf.
        if matches!(proto, ProtocolGlobal::LinuxDmabuf | ProtocolGlobal::Output) {
            continue;
        }
        if allowed {
            assert!(
                sandboxed_globals.contains_key(iface),
                "sandboxed client should still see unprivileged global '{iface}'"
            );
        } else {
            assert!(
                !sandboxed_globals.contains_key(iface),
                "SECURITY VIOLATION: sandboxed client saw privileged global '{iface}'"
            );
        }
    }
}

#[test]
fn headless_session_lock_stays_locked_when_locker_client_crashes() {
    let mut event_loop: EventLoop<'static, FavorState<HeadlessBackend>> =
        EventLoop::try_new().expect("create event loop");
    let display: Display<FavorState<HeadlessBackend>> =
        Display::new().expect("create wayland display");
    let mut state = FavorState::init_headless(
        display,
        event_loop.handle(),
        HeadlessBackend,
        BackendKind::Pixman,
    );

    let (_client_id, mut client_sock, globals) =
        fetch_registry_globals(&mut event_loop, &mut state, ClientState::default());

    let &(lock_global_name, lock_version) = globals
        .get("ext_session_lock_manager_v1")
        .expect("ext_session_lock_manager_v1 must be advertised");

    // wl_registry.bind(name, interface_str, version, new_id=4) -> opcode 0 on id=2
    let mut bind_payload = vec![lock_global_name];
    bind_payload.extend(encode_wl_string("ext_session_lock_manager_v1"));
    bind_payload.push(lock_version.min(1));
    bind_payload.push(4);
    write_wl_msg(&mut client_sock, 2, 0, &bind_payload);

    // ext_session_lock_manager_v1.lock(id=5) -> opcode 1 on id=4
    write_wl_msg(&mut client_sock, 4, 1, &[5]);
    // wl_display.sync(callback=6)
    write_wl_msg(&mut client_sock, 1, 0, &[6]);

    let mut received_locked = false;
    let mut sync_done = false;
    let mut buf = Vec::new();
    for _ in 0..32 {
        event_loop
            .dispatch(Some(Duration::from_millis(5)), &mut state)
            .expect("dispatch");
        state.display_handle.flush_clients().expect("flush");

        let mut chunk = [0u8; 4096];
        loop {
            match client_sock.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("read error: {err}"),
            }
        }

        let mut cursor = 0usize;
        while buf.len().saturating_sub(cursor) >= 8 {
            let obj_id = u32::from_ne_bytes(buf[cursor..cursor + 4].try_into().unwrap());
            let word1 = u32::from_ne_bytes(buf[cursor + 4..cursor + 8].try_into().unwrap());
            let opcode = (word1 & 0xFFFF) as u16;
            let size = (word1 >> 16) as usize;
            if size < 8 || buf.len().saturating_sub(cursor) < size {
                break;
            }
            cursor += size;
            // ext_session_lock_v1 (id=5), opcode 0 = locked
            if obj_id == 5 && opcode == 0 {
                received_locked = true;
            } else if obj_id == 6 && opcode == 0 {
                sync_done = true;
            }
        }
        buf.drain(..cursor);
        if sync_done {
            break;
        }
    }

    assert!(received_locked, "client did not receive ext_session_lock_v1.locked");
    assert!(state.session_lock.is_locked(), "compositor must be locked");

    // Simulate lock client crash by closing the socket without unlock_and_destroy.
    drop(client_sock);
    for _ in 0..8 {
        event_loop
            .dispatch(Some(Duration::from_millis(5)), &mut state)
            .expect("dispatch after crash");
    }

    assert!(
        state.session_lock.is_locked(),
        "session must remain locked after locker client crashes"
    );
}

#[test]
fn headless_xdg_toplevel_icon_client_disconnect_with_live_shm_buffer_does_not_panic() {
    use std::os::fd::AsFd;

    let mut event_loop: EventLoop<'static, FavorState<HeadlessBackend>> =
        EventLoop::try_new().expect("create event loop");
    let display: Display<FavorState<HeadlessBackend>> =
        Display::new().expect("create wayland display");
    let mut state = FavorState::init_headless(
        display,
        event_loop.handle(),
        HeadlessBackend,
        BackendKind::Pixman,
    );

    let (_client_id, mut client_sock, globals) =
        fetch_registry_globals(&mut event_loop, &mut state, ClientState::default());

    let &(shm_name, shm_ver) = globals.get("wl_shm").expect("wl_shm global");
    let &(icon_name, icon_ver) = globals
        .get("xdg_toplevel_icon_manager_v1")
        .expect("xdg_toplevel_icon_manager_v1 global");

    // Bind wl_shm (id=4) and xdg_toplevel_icon_manager_v1 (id=5)
    let mut bind_shm = vec![shm_name];
    bind_shm.extend(encode_wl_string("wl_shm"));
    bind_shm.push(shm_ver.min(1));
    bind_shm.push(4);
    write_wl_msg(&mut client_sock, 2, 0, &bind_shm);

    let mut bind_icon = vec![icon_name];
    bind_icon.extend(encode_wl_string("xdg_toplevel_icon_manager_v1"));
    bind_icon.push(icon_ver.min(1));
    bind_icon.push(5);
    write_wl_msg(&mut client_sock, 2, 0, &bind_icon);

    // Create a 32x32 ARGB8888 memfd for wl_shm.create_pool(id=6, fd, size=4096)
    let memfd = smithay::reexports::rustix::fs::memfd_create(
        c"icon-test",
        smithay::reexports::rustix::fs::MemfdFlags::CLOEXEC,
    )
    .expect("memfd_create");
    smithay::reexports::rustix::fs::ftruncate(&memfd, 4096).expect("ftruncate");

    // Send wl_shm.create_pool (object=4, opcode=0, payload=[new_id=6, size=4096]) with SCM_RIGHTS fd
    {
        let payload = [6u32, 4096u32];
        let total_bytes = (8 + payload.len() * 4) as u16;
        let size_and_op = ((total_bytes as u32) << 16) | 0u32;
        let mut bytes = Vec::with_capacity(total_bytes as usize);
        bytes.extend_from_slice(&4u32.to_ne_bytes());
        bytes.extend_from_slice(&size_and_op.to_ne_bytes());
        for w in payload {
            bytes.extend_from_slice(&w.to_ne_bytes());
        }
        let iov = [smithay::reexports::rustix::io::IoSlice::new(&bytes)];
        let fds = [memfd.as_fd()];
        let mut cmsg_space = [std::mem::MaybeUninit::uninit();
            smithay::reexports::rustix::cmsg_space!(ScmRights(1))];
        let mut cmsg_buf = smithay::reexports::rustix::net::SendAncillaryBuffer::new(&mut cmsg_space);
        assert!(cmsg_buf.push(smithay::reexports::rustix::net::SendAncillaryMessage::ScmRights(&fds)));
        smithay::reexports::rustix::net::sendmsg(
            &client_sock,
            &iov,
            &mut cmsg_buf,
            smithay::reexports::rustix::net::SendFlags::empty(),
        )
        .expect("sendmsg create_pool");
    }

    // wl_shm_pool.create_buffer (object=6, opcode=0):
    // new_id=7 (lower ID than icon id=8!), offset=0, width=32, height=32, stride=128, format=0 (ARGB8888)
    write_wl_msg(&mut client_sock, 6, 0, &[7, 0, 32, 32, 128, 0]);

    // xdg_toplevel_icon_manager_v1.create_icon (object=5, opcode=1): new_id=8
    write_wl_msg(&mut client_sock, 5, 1, &[8]);
    // xdg_toplevel_icon_v1.add_buffer (object=8, opcode=2): buffer=7, scale=1
    write_wl_msg(&mut client_sock, 8, 2, &[7, 1]);
    // wl_display.sync(callback=9)
    write_wl_msg(&mut client_sock, 1, 0, &[9]);

    for _ in 0..16 {
        event_loop
            .dispatch(Some(Duration::from_millis(5)), &mut state)
            .expect("dispatch icon setup");
        state.display_handle.flush_clients().expect("flush");
    }

    // Abruptly disconnect client with buffer (id=7) still attached to icon (id=8).
    // Previously Smithay's ShmBufferUserData destruction hook called icon.post_error()
    // during wl_client_destroy, panicking in wayland-backend.
    drop(client_sock);
    for _ in 0..8 {
        event_loop
            .dispatch(Some(Duration::from_millis(5)), &mut state)
            .expect("dispatch after client disconnect");
    }
}
