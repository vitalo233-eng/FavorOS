use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};
use winos_dwm::display::{DisplayBackendKind, DisplaySurface};
use winos_dwm::input::EvdevManager;
use winos_dwm::{OutputGeometry, WinOsCompositor};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut socket_name =
        std::env::var("WINOS_WAYLAND_SOCKET").unwrap_or_else(|_| "winos-0".to_string());
    let mut exec_cmd: Option<String> = None;
    let mut headless = false;
    let mut dump_ppm: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--socket" if i + 1 < args.len() => {
                socket_name = args[i + 1].clone();
                i += 2;
            }
            "--exec" if i + 1 < args.len() => {
                exec_cmd = Some(args[i + 1].clone());
                i += 2;
            }
            "--headless" => {
                headless = true;
                i += 1;
            }
            "--dump-ppm" if i + 1 < args.len() => {
                dump_ppm = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let mut display_surf = if headless {
        DisplaySurface::new_memory(1280, 800)
    } else {
        DisplaySurface::open_auto(1280, 800)
    };

    let output = OutputGeometry {
        width: display_surf.width as i32,
        height: display_surf.height as i32,
        scale: 1,
        refresh_mhz: display_surf.refresh_mhz,
    };

    let mut compositor = match WinOsCompositor::bind(&socket_name, output) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[winos-dwm] Failed to bind Wayland display '{socket_name}': {e}");
            std::process::exit(1);
        }
    };

    let mut evdev = if headless {
        EvdevManager::empty(display_surf.width, display_surf.height)
    } else {
        EvdevManager::open_all(display_surf.width, display_surf.height)
    };

    let backend_str = match display_surf.kind {
        DisplayBackendKind::DrmKms => format!("DRM/KMS ({})", display_surf.driver_name),
        DisplayBackendKind::Fbdev => "Linux fbdev (/dev/fb0)".to_string(),
        DisplayBackendKind::Memory => "Offscreen Memory".to_string(),
    };

    println!(
        "[winos-dwm] Display backend : {backend_str} ({}x{}@{}Hz)",
        output.width,
        output.height,
        output.refresh_mhz / 1000
    );
    println!(
        "[winos-dwm] Wayland socket  : {}/{} (WAYLAND_DISPLAY={})",
        compositor.runtime_dir.display(),
        compositor.socket_name,
        compositor.socket_name
    );
    println!(
        "[winos-dwm] Input devices   : {} evdev node(s) attached",
        evdev.device_count()
    );
    for dev_desc in evdev.device_summary() {
        println!("[winos-dwm]   - {dev_desc}");
    }

    // Draw initial WiLi OS Aurora desktop immediately
    compositor.composite_into(
        &mut display_surf,
        (evdev.cursor_x as i32, evdev.cursor_y as i32),
        true,
    );

    let mut child: Option<Child> = exec_cmd.as_ref().and_then(|cmd| {
        println!("[winos-dwm] Launching desktop session client: {cmd}");
        Command::new(cmd)
            .env("WAYLAND_DISPLAY", &compositor.socket_name)
            .env("XDG_RUNTIME_DIR", &compositor.runtime_dir)
            .env("ICED_BACKEND", "tiny-skia")
            .env("WINOS_DESKTOP_SESSION", "1")
            .spawn()
            .map_err(|e| eprintln!("[winos-dwm] Failed to spawn {cmd}: {e}"))
            .ok()
    });

    let start = Instant::now();
    let mut last_dump = Instant::now();
    let mut last_input_scan = Instant::now();

    loop {
        if let Err(e) = compositor.poll_once() {
            eprintln!("[winos-dwm] Dispatch error: {e}");
        }

        // Periodically hotplug-scan /dev/input/event* for newly attached USB mice,
        // wireless dongles, USB keyboards, and late-probing I2C/PS2 laptop touchpads!
        if !headless && last_input_scan.elapsed() >= Duration::from_millis(500) {
            evdev.rescan_devices(true);
            last_input_scan = Instant::now();
        }

        let time_ms = start.elapsed().as_millis() as u32;
        for ev in evdev.poll_events() {
            let mods = evdev.modifiers_depressed();
            compositor
                .state
                .handle_input_event(ev, evdev.alt_down, evdev.shift_down, mods, time_ms);
        }

        // Advance liquid metaball cursor busy droplet & spinner physics at 60Hz when active
        compositor.tick_cursor();

        if compositor.state.dirty {
            compositor.composite_into(
                &mut display_surf,
                (evdev.cursor_x as i32, evdev.cursor_y as i32),
                true,
            );
            let _ = compositor.display.flush_clients();
        } else if compositor.state.dirty_cursor {
            compositor.present_cursor_only(
                &mut display_surf,
                (evdev.cursor_x as i32, evdev.cursor_y as i32),
                true,
            );
            let _ = compositor.display.flush_clients();
        }

        if let Some(ref ppm_path) = dump_ppm {
            if last_dump.elapsed() >= Duration::from_secs(2) {
                let _ = display_surf.dump_ppm(ppm_path);
                last_dump = Instant::now();
            }
        }

        if let Some(ref mut ch) = child {
            if let Ok(Some(status)) = ch.try_wait() {
                println!("[winos-dwm] Session client exited ({status}); restarting in 1s...");
                child = None;
                if let Some(ref cmd) = exec_cmd {
                    thread::sleep(Duration::from_secs(1));
                    child = Command::new(cmd)
                        .env("WAYLAND_DISPLAY", &compositor.socket_name)
                        .env("XDG_RUNTIME_DIR", &compositor.runtime_dir)
                        .env("ICED_BACKEND", "tiny-skia")
                        .env("WINOS_DESKTOP_SESSION", "1")
                        .spawn()
                        .ok();
                }
            }
        }

        thread::sleep(Duration::from_millis(4));
    }
}
