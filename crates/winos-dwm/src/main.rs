use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};
use winos_dwm::display::{DisplayBackendKind, DisplaySurface};
use winos_dwm::input::{EvdevManager, InputEvent};
use winos_dwm::vnc::RemoteDesktopHost;
use winos_dwm::{OutputGeometry, WinOsCompositor};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut socket_name =
        std::env::var("WINOS_WAYLAND_SOCKET").unwrap_or_else(|_| "winos-0".to_string());
    let mut exec_cmd: Option<String> = None;
    let mut headless = false;
    let mut headless_w: u32 = 1280;
    let mut headless_h: u32 = 800;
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
            "--width" if i + 1 < args.len() => {
                if let Ok(v) = args[i + 1].parse::<u32>() {
                    headless_w = v.clamp(320, 7680);
                }
                i += 2;
            }
            "--height" if i + 1 < args.len() => {
                if let Ok(v) = args[i + 1].parse::<u32>() {
                    headless_h = v.clamp(240, 4320);
                }
                i += 2;
            }
            "--dump-ppm" if i + 1 < args.len() => {
                dump_ppm = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let mut display_surf = if headless {
        DisplaySurface::new_memory(headless_w, headless_h)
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

    // Native RFB 3.8 VNC Server & xrdp loopback bridge (live-configured via winos-remote.toml)
    let mut remote_host = if !headless {
        let host = RemoteDesktopHost::start(display_surf.width, display_surf.height);
        host.publish_frame(display_surf.width, display_surf.height, display_surf.pixels());
        Some(host)
    } else {
        None
    };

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
    let frame_period_ms = (1_000_000 / output.refresh_mhz.max(60_000) as u64).clamp(7, 16);
    let frame_period = Duration::from_millis(frame_period_ms);
    let mut last_present = Instant::now() - frame_period;
    let mut last_frame_cb = Instant::now() - frame_period;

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
        let mut raw_events = evdev.poll_events();
        if let Some(ref mut rhost) = remote_host {
            rhost.poll_config_reload();
            for rev in rhost.drain_input_events() {
                if let InputEvent::PointerMotion { x, y } = rev {
                    evdev.cursor_x = x.clamp(0.0, (display_surf.width.saturating_sub(1)) as f64);
                    evdev.cursor_y = y.clamp(0.0, (display_surf.height.saturating_sub(1)) as f64);
                }
                raw_events.push(rev);
            }
        }
        let had_input = !raw_events.is_empty();
        if had_input {
            let mods = evdev.modifiers_depressed();
            // Coalesce consecutive 1000 Hz PointerMotion bursts into a single Wayland motion
            // event while preserving exact ordering around clicks, keys, and scroll ticks!
            let mut pending_motion: Option<(f64, f64)> = None;
            for ev in raw_events {
                match ev {
                    InputEvent::PointerMotion { x, y } => {
                        pending_motion = Some((x, y));
                    }
                    other => {
                        if let Some((mx, my)) = pending_motion.take() {
                            compositor.state.handle_input_event(
                                InputEvent::PointerMotion { x: mx, y: my },
                                evdev.alt_down,
                                evdev.shift_down,
                                mods,
                                time_ms,
                            );
                        }
                        compositor.state.handle_input_event(
                            other,
                            evdev.alt_down,
                            evdev.shift_down,
                            mods,
                            time_ms,
                        );
                    }
                }
            }
            if let Some((mx, my)) = pending_motion {
                compositor.state.handle_input_event(
                    InputEvent::PointerMotion { x: mx, y: my },
                    evdev.alt_down,
                    evdev.shift_down,
                    mods,
                    time_ms,
                );
            }
            let _ = compositor.display.flush_clients();
        }

        // Advance liquid metaball cursor busy droplet & spinner physics at 60Hz when active
        compositor.tick_cursor();

        // Pace DRM/VRAM scanout & Wayland frame callbacks to the monitor refresh rate
        // (prevents 250Hz DIRTYFB stalls on AMD/Intel eDP PSR and kills unthrottled spin loops)
        let present_due = last_present.elapsed() >= frame_period;
        if compositor.state.dirty && present_due {
            compositor.composite_into(
                &mut display_surf,
                (evdev.cursor_x as i32, evdev.cursor_y as i32),
                true,
            );
            if let Some(ref rhost) = remote_host {
                if rhost.has_clients() {
                    rhost.publish_frame(
                        display_surf.width,
                        display_surf.height,
                        display_surf.pixels(),
                    );
                }
            }
            last_present = Instant::now();
            compositor.fire_frame_callbacks(time_ms);
            last_frame_cb = last_present;
            let _ = compositor.display.flush_clients();
        } else if compositor.state.dirty_cursor && present_due {
            compositor.present_cursor_only(
                &mut display_surf,
                (evdev.cursor_x as i32, evdev.cursor_y as i32),
                true,
            );
            if let Some(ref rhost) = remote_host {
                if rhost.has_clients() {
                    rhost.publish_frame(
                        display_surf.width,
                        display_surf.height,
                        display_surf.pixels(),
                    );
                }
            }
            last_present = Instant::now();
            let _ = compositor.display.flush_clients();
        }

        // Always release queued wl_surface::frame callbacks at monitor cadence even if a
        // client requested a frame callback without attaching a new buffer.
        if !compositor.state.pending_frame_callbacks.is_empty()
            && last_frame_cb.elapsed() >= frame_period
        {
            compositor.fire_frame_callbacks(time_ms);
            last_frame_cb = Instant::now();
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
