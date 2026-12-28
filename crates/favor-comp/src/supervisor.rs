use std::{
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use smithay::reexports::calloop::channel;
use tracing::{info, warn};

const MIN_RESTART_DELAY_MS: u64 = 1_000;
const MAX_RESTART_DELAY_MS: u64 = 60_000;
const FAST_CRASH_THRESHOLD: Duration = Duration::from_secs(3);

/// Exit status emitted by `favor-install` when the user chooses «Try FavorOS without installing».
pub const INSTALLER_TRY_DESKTOP_EXIT_CODE: i32 = 3;
pub const INSTALLER_OOBE_COMPLETE_EXIT_CODE: i32 = 4;

/// Spawns a background thread that runs `command` with `WAYLAND_DISPLAY` set to `socket_name`
/// and restarts it if it exits, with at least a 1 second pause and exponential backoff on
/// rapid crashes (up to 60 seconds).
pub fn spawn_client_supervisor(command: String, socket_name: String, running: Arc<AtomicBool>) {
    spawn_supervisor_inner(command, socket_name, running, None);
}

/// Spawns a background thread that runs the live installer client (`favor-install`) with
/// `WAYLAND_DISPLAY` set to `socket_name`. If the installer exits with code `3`
/// («Try FavorOS without installing»), signals `on_enter_desktop` and stops supervising;
/// on any other exit status, restarts the installer after backoff.
pub fn spawn_installer_supervisor(
    command: String,
    socket_name: String,
    running: Arc<AtomicBool>,
    on_enter_desktop: channel::Sender<()>,
) {
    spawn_supervisor_inner(command, socket_name, running, Some(on_enter_desktop));
}

fn spawn_supervisor_inner(
    command: String,
    socket_name: String,
    running: Arc<AtomicBool>,
    installer_enter_desktop: Option<channel::Sender<()>>,
) {
    let builder = thread::Builder::new().name("client-supervisor".to_string());
    if let Err(err) = builder.spawn(move || {
        let mut backoff_ms: u64 = MIN_RESTART_DELAY_MS;

        while running.load(Ordering::SeqCst) {
            let Some((program, args)) = split_command(&command) else {
                warn!("Empty --exec command, supervisor exiting");
                return;
            };

            info!(cmd = %command, wayland_display = %socket_name, "Launching supervised client");
            let started = Instant::now();
            let spawn_result = Command::new(&program)
                .args(&args)
                .env("WAYLAND_DISPLAY", &socket_name)
                .env("XDG_SESSION_TYPE", "wayland")
                .env("XDG_CURRENT_DESKTOP", "favor")
                .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
                .spawn();

            match spawn_result {
                Ok(mut child) => match child.wait() {
                    Ok(status) => {
                        if !running.load(Ordering::SeqCst) {
                            return;
                        }
                        if status.code() == Some(INSTALLER_OOBE_COMPLETE_EXIT_CODE)
                            && installer_enter_desktop.is_some()
                        {
                            info!(
                                cmd = %command,
                                "First-boot OOBE finished (exit code {}); restarting compositor into the new session",
                                INSTALLER_OOBE_COMPLETE_EXIT_CODE
                            );
                            running.store(false, Ordering::SeqCst);
                            return;
                        }
                        if status.code() == Some(INSTALLER_TRY_DESKTOP_EXIT_CODE) {
                            if let Some(ref tx) = installer_enter_desktop {
                                info!(
                                    cmd = %command,
                                    "Installer exited with code {} (Try FavorOS); transitioning to normal desktop session",
                                    INSTALLER_TRY_DESKTOP_EXIT_CODE
                                );
                                let _ = tx.send(());
                                return;
                            }
                        }
                        warn!(cmd = %command, %status, "Supervised client exited");
                    }
                    Err(err) => {
                        if !running.load(Ordering::SeqCst) {
                            return;
                        }
                        warn!(cmd = %command, %err, "Failed waiting for supervised client");
                    }
                },
                Err(err) => {
                    warn!(cmd = %command, %err, "Failed to spawn supervised client");
                }
            }

            if !running.load(Ordering::SeqCst) {
                return;
            }

            let delay_ms = backoff_ms;
            backoff_ms = if started.elapsed() < FAST_CRASH_THRESHOLD {
                backoff_ms.saturating_mul(2).clamp(MIN_RESTART_DELAY_MS, MAX_RESTART_DELAY_MS)
            } else {
                MIN_RESTART_DELAY_MS
            };

            info!(delay_ms, cmd = %command, "Restarting supervised client after backoff");
            sleep_interruptible(Duration::from_millis(delay_ms), &running);
        }
    }) {
        warn!("Failed to start client supervisor thread: {err}");
    }
}

fn sleep_interruptible(duration: Duration, running: &AtomicBool) {
    let deadline = Instant::now() + duration;
    let step = Duration::from_secs(1);
    while running.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep((deadline - now).min(step));
    }
}

/// Splits a command string into program and arguments, handling simple single/double quotes.
pub fn split_command(input: &str) -> Option<(String, Vec<String>)> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    let mut iter = tokens.into_iter();
    let program = iter.next()?;
    Some((program, iter.collect()))
}
