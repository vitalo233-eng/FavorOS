use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};
use winos_dwm::display::{DisplayBackendKind, DisplaySurface};
use winos_dwm::input::{EvdevManager, InputEvent};
use winos_dwm::vnc::RemoteDesktopHost;
use winos_dwm::{OutputGeometry, WinOsCompositor};

/// Wallpaper frame published by `winos-shell` (see `DisplaySurface::load_wallpaper_file`).
const WALLPAPER_FILE: &str = "/run/wili-wallpaper.bgra";
/// Shell -> compositor commands (workspace switch, layout, shortcut capture).
const DWM_FIFO: &str = "/run/wili-dwm.fifo";
/// Compositor -> shell commands (global shortcuts).
const SHELL_FIFO: &str = "/run/wili-shell.fifo";

mod ipc {
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;

    /// Non-blocking reader of a FIFO we own (opened read-write so it never reports EOF).
    pub struct CommandFifo {
        file: std::fs::File,
        buf: Vec<u8>,
    }

    impl CommandFifo {
        pub fn open(path: &str) -> Option<Self> {
            let c = std::ffi::CString::new(path).ok()?;
            let _ = std::fs::remove_file(path);
            unsafe {
                libc::mkfifo(c.as_ptr(), 0o622);
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)
                .ok()?;
            Some(Self { file, buf: Vec::new() })
        }

        pub fn read_lines(&mut self) -> Vec<String> {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = self.file.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                self.buf.extend_from_slice(&chunk[..n]);
            }
            let mut out = Vec::new();
            while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                let s = String::from_utf8_lossy(&line).trim().to_string();
                if !s.is_empty() {
                    out.push(s);
                }
            }
            out
        }
    }

    /// Writes commands to the shell FIFO; silently drops them when the shell is not listening.
    pub fn send_to_shell(path: &str, cmds: &[String]) {
        let Ok(mut f) = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        else {
            return;
        };
        let mut payload = cmds.join("\n");
        payload.push('\n');
        let _ = f.write_all(payload.as_bytes());
    }
}

/// `mode = 1920x1080@60` from display.conf (`@0` or no rate = any refresh).
fn read_display_mode(path: &std::path::Path) -> Option<(u32, u32, u32)> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() != "mode" {
            continue;
        }
        let v = v.trim();
        let (res, hz) = v.split_once('@').unwrap_or((v, "0"));
        let (w, h) = res.split_once('x')?;
        return Some((w.trim().parse().ok()?, h.trim().parse().ok()?, hz.trim().parse().unwrap_or(0)));
    }
    None
}

/// Lists monitor modes for Settings in `/run/wili-display-modes` (`WxH@Hz [current] [preferred]`).
fn publish_display_modes(surf: &DisplaySurface) {
    let mut out = String::new();
    for m in &surf.modes {
        out.push_str(&format!("{}x{}@{}", m.width, m.height, m.refresh));
        if m.current {
            out.push_str(" current");
        }
        if m.preferred {
            out.push_str(" preferred");
        }
        out.push('\n');
    }
    if out.is_empty() {
        out = format!("{}x{}@{} current preferred\n", surf.width, surf.height, surf.refresh_mhz / 1000);
    }
    let _ = std::fs::write("/run/wili-display-modes", out);
}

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

    let wallpaper_file =
        std::env::var("WILI_DWM_WALLPAPER").unwrap_or_else(|_| WALLPAPER_FILE.to_string());

    let display_conf = winos_dwm::winos_root().join("system").join("display.conf");
    let mut display_surf = if headless {
        DisplaySurface::new_memory(headless_w, headless_h)
    } else {
        DisplaySurface::open_auto_with_mode(1280, 800, read_display_mode(&display_conf))
    };
    publish_display_modes(&display_surf);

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
            .env("WILI_DWM_WALLPAPER", &wallpaper_file)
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

    let input_conf = winos_dwm::keyboard::InputConfig::path(&winos_dwm::winos_root());
    let mut input_stamp = std::fs::metadata(&input_conf).and_then(|m| m.modified()).ok();
    compositor.state.publish_input_state();
    let mut display_stamp = std::fs::metadata(&display_conf).and_then(|m| m.modified()).ok();
    let shortcuts_conf = winos_dwm::shortcuts::Shortcuts::path(&winos_dwm::winos_root());
    let mut shortcuts_stamp = std::fs::metadata(&shortcuts_conf).and_then(|m| m.modified()).ok();
    let mut cmd_in = ipc::CommandFifo::open(DWM_FIFO);
    let mut last_wp_check = Instant::now();
    let wallpaper_path = std::path::PathBuf::from(&wallpaper_file);
    let mut wp_stamp: Option<(std::time::SystemTime, u64)> = None;

    loop {
        // The desktop shell publishes its wallpaper here and draws its UI with transparency.
        if last_wp_check.elapsed() >= Duration::from_millis(30) {
            last_wp_check = Instant::now();
            // Resolution/refresh changed in Settings -> re-modeset in place.
            let dstamp = std::fs::metadata(&display_conf).and_then(|m| m.modified()).ok();
            if dstamp != display_stamp && !headless {
                display_stamp = dstamp;
                let want = read_display_mode(&display_conf);
                let current = display_surf.modes.iter().find(|m| m.current).copied();
                let differs = match (want, current) {
                    (Some((w, h, hz)), Some(c)) => (w, h) != (c.width, c.height) || (hz != 0 && hz != c.refresh),
                    (None, Some(c)) => !c.preferred,
                    _ => false,
                };
                if differs {
                    // Release the old scanout (and DRM master) before opening the new mode.
                    display_surf.release_scanout();
                    display_surf = DisplaySurface::open_auto_with_mode(1280, 800, want);
                    println!(
                        "[winos-dwm] Display mode: {}x{}@{}Hz",
                        display_surf.width,
                        display_surf.height,
                        display_surf.refresh_mhz / 1000
                    );
                    compositor.state.set_output_mode(
                        display_surf.width as i32,
                        display_surf.height as i32,
                        display_surf.refresh_mhz,
                    );
                    evdev.set_screen_size(display_surf.width, display_surf.height);
                    wp_stamp = None;
                    publish_display_modes(&display_surf);
                    compositor.invalidate_all();
                }
            }
            let stamp = std::fs::metadata(&shortcuts_conf).and_then(|m| m.modified()).ok();
            if stamp != shortcuts_stamp {
                shortcuts_stamp = stamp;
                compositor.state.shortcuts =
                    winos_dwm::shortcuts::Shortcuts::load(&winos_dwm::winos_root());
            }
            // Keyboard settings changed in the shell -> recompile the keymap.
            let stamp = std::fs::metadata(&input_conf).and_then(|m| m.modified()).ok();
            if stamp != input_stamp {
                input_stamp = stamp;
                compositor.state.reload_keyboard();
            }
            if let Ok(meta) = std::fs::metadata(&wallpaper_path) {
                let stamp = (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len());
                if wp_stamp != Some(stamp) {
                    wp_stamp = Some(stamp);
                    if display_surf.load_wallpaper_file(&wallpaper_path) {
                        compositor.invalidate_all();
                    }
                }
            }
        }

        if let Some(ref mut fifo) = cmd_in {
            for line in fifo.read_lines() {
                compositor.state.handle_shell_command(&line);
            }
        }
        if compositor.state.screenshot_requested {
            compositor.state.screenshot_requested = false;
            let path = "/run/wili-screenshot.bgra";
            if display_surf.dump_bgra(std::path::Path::new(path)).is_ok() {
                compositor.state.shell_commands.push(format!("screenshot_ready {path}"));
            }
        }
        if !compositor.state.shell_commands.is_empty() {
            let cmds = std::mem::take(&mut compositor.state.shell_commands);
            ipc::send_to_shell(SHELL_FIFO, &cmds);
        }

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
            .env("WILI_DWM_WALLPAPER", &wallpaper_file)
                        .spawn()
                        .ok();
                }
            }
        }

        thread::sleep(Duration::from_millis(4));
    }
}
