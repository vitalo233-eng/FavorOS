use std::os::unix::io::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_output::WlOutput,
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use winos_dwm::display::DisplaySurface;
use winos_dwm::{LayoutGroup, OutputGeometry, WinOsCompositor, WindowSnap};

#[derive(Default)]
struct ClientState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    output: Option<WlOutput>,
    wm_base: Option<XdgWmBase>,
    last_configure_size: (i32, i32),
    last_modifier_group: u32,
    configured: bool,
}

impl Dispatch<WlRegistry, ()> for ClientState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "wl_output" => {
                    state.output = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(2), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for ClientState {
    fn event(_: &mut Self, _: &WlCompositor, _: wayland_client::protocol::wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlSurface, ()> for ClientState {
    fn event(_: &mut Self, _: &WlSurface, _: wayland_client::protocol::wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlShm, ()> for ClientState {
    fn event(_: &mut Self, _: &WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlShmPool, ()> for ClientState {
    fn event(_: &mut Self, _: &WlShmPool, _: wayland_client::protocol::wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlBuffer, ()> for ClientState {
    fn event(_: &mut Self, _: &WlBuffer, _: wayland_client::protocol::wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlOutput, ()> for ClientState {
    fn event(_: &mut Self, _: &WlOutput, _: wayland_client::protocol::wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlSeat, ()> for ClientState {
    fn event(_: &mut Self, _: &WlSeat, _: wayland_client::protocol::wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlKeyboard, ()> for ClientState {
    fn event(state: &mut Self, _: &WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_keyboard::Event::Modifiers { group, .. } = event {
            state.last_modifier_group = group;
        }
    }
}
impl Dispatch<XdgWmBase, ()> for ClientState {
    fn event(_: &mut Self, wm: &XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}
impl Dispatch<XdgSurface, ()> for ClientState {
    fn event(state: &mut Self, xdg_surf: &XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surf.ack_configure(serial);
            state.configured = true;
        }
    }
}
impl Dispatch<XdgToplevel, ()> for ClientState {
    fn event(state: &mut Self, _: &XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.last_configure_size = (width, height);
        }
    }
}

fn create_shm_fd(size: usize, fill_argb: u32) -> OwnedFd {
    unsafe {
        let name = std::ffi::CString::new("winos-dwm-test").unwrap();
        let fd = libc::memfd_create(name.as_ptr(), 0);
        assert!(fd >= 0, "memfd_create failed");
        assert_eq!(libc::ftruncate(fd, size as libc::off_t), 0);
        let ptr = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        );
        assert_ne!(ptr, libc::MAP_FAILED);
        let slice = std::slice::from_raw_parts_mut(ptr as *mut u32, size / 4);
        slice.fill(fill_argb);
        libc::munmap(ptr, size);
        OwnedFd::from_raw_fd(fd)
    }
}

#[test]
fn real_wayland_client_maps_window_snaps_and_switches_layout() {
    let sock_name = format!("winos-dwm-e2e-{}", std::process::id());
    let output = OutputGeometry {
        width: 1920,
        height: 1080,
        scale: 1,
        refresh_mhz: 60_000,
    };
    let compositor = Arc::new(Mutex::new(
        WinOsCompositor::bind(&sock_name, output).expect("bind Wayland socket"),
    ));
    let sock_path = compositor.lock().unwrap().runtime_dir.join(&sock_name);

    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let srv_comp = compositor.clone();
    let srv_done = done.clone();
    let srv_thread = thread::spawn(move || {
        while !srv_done.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(mut guard) = srv_comp.lock() {
                let _ = guard.poll_once();
            }
            thread::sleep(Duration::from_millis(2));
        }
    });

    // Connect a real Wayland client over Unix socket
    let stream = UnixStream::connect(&sock_path).expect("connect to winos-dwm");
    let conn = Connection::from_socket(stream).expect("wayland client connection");
    let mut eq = conn.new_event_queue::<ClientState>();
    let qh = eq.handle();
    let mut cstate = ClientState::default();

    let display = conn.display();
    let _reg = display.get_registry(&qh, ());
    eq.roundtrip(&mut cstate).expect("registry roundtrip");

    let wl_comp = cstate.compositor.clone().expect("wl_compositor bound");
    let wl_shm = cstate.shm.clone().expect("wl_shm bound");
    let wl_seat = cstate.seat.clone().expect("wl_seat bound");
    let wm_base = cstate.wm_base.clone().expect("xdg_wm_base bound");
    assert!(cstate.output.is_some());

    let _kb = wl_seat.get_keyboard(&qh, ());
    let surface = wl_comp.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    toplevel.set_title("Notepad.exe".to_string());
    toplevel.set_app_id("notepad.exe".to_string());

    // Allocate real 640x480 ARGB8888 wl_shm framebuffer filled with WiLi OS Sapphire (0xFF2563EB) and commit it
    let (w, h) = (640, 480);
    let stride = w * 4;
    let client_color: u32 = 0xFF25_63EB;
    let shm_fd = create_shm_fd((stride * h) as usize, client_color);
    let pool = wl_shm.create_pool(shm_fd.as_fd(), stride * h, &qh, ());
    let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();

    eq.roundtrip(&mut cstate).expect("toplevel commit roundtrip");
    assert!(cstate.configured);

    // Verify compositor maps the live external window AND blits its exact wl_shm pixels onto DisplaySurface!
    let win_id = {
        let mut comp = compositor.lock().unwrap();
        assert_eq!(comp.state.windows.len(), 1);
        let win_x = comp.state.windows[0].x;
        let win_y = comp.state.windows[0].y;
        let id = comp.state.windows[0].id;
        assert_eq!(comp.state.windows[0].title, "Notepad.exe");
        assert_eq!(comp.state.windows[0].app_id, "notepad.exe");
        let buf = comp.state.windows[0]
            .committed_buffer
            .as_ref()
            .expect("buffer committed");
        assert_eq!((buf.width, buf.height), (640, 480));

        let mut disp = DisplaySurface::new_memory(1920, 1080);
        comp.composite_into(&mut disp, (10, 10), false);
        let px_idx = ((win_y + 100) as usize) * 1920 + ((win_x + 100) as usize);
        assert_eq!(disp.pixels()[px_idx], client_color);
        id
    };

    // Snap window to LeftHalf (Windows Snap!) and toggle global RU -> EN keyboard layout
    {
        let mut comp = compositor.lock().unwrap();
        assert!(comp.state.snap_window(win_id, WindowSnap::LeftHalf));
        assert_eq!(comp.state.toggle_keyboard_layout(), LayoutGroup::En);
        comp.display.flush_clients().unwrap();
    }

    eq.roundtrip(&mut cstate).expect("snap & layout roundtrip");
    assert_eq!(cstate.last_configure_size, (960, 1046)); // 1920/2 x (1080 - 34 topbar)
    assert_eq!(cstate.last_modifier_group, LayoutGroup::En as u32);

    // Switch virtual workspace 0 -> 1 and verify visibility isolation
    {
        let mut comp = compositor.lock().unwrap();
        assert_eq!(comp.state.visible_windows().len(), 1);
        comp.state.switch_workspace(1);
        assert_eq!(comp.state.visible_windows().len(), 0);
        comp.state.switch_workspace(0);
        assert_eq!(comp.state.visible_windows().len(), 1);
    }

    // Destroy window cleanly
    toplevel.destroy();
    eq.roundtrip(&mut cstate).expect("destroy roundtrip");
    assert!(compositor.lock().unwrap().state.windows.is_empty());

    done.store(true, std::sync::atomic::Ordering::Relaxed);
    srv_thread.join().unwrap();
}
