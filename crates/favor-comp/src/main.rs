// Based on Smithay's anvil example compositor (MIT License, see LICENSE-ANVIL).

#![warn(rust_2018_idioms)]

use std::process::ExitCode;

use favor_comp::{headless, logging, udev, winit};

#[derive(Debug)]
struct CliOptions {
    use_winit: bool,
    headless: Option<(i32, i32)>,
    installer: bool,
    socket: String,
    exec: Option<String>,
}

fn parse_args() -> Result<Option<CliOptions>, String> {
    let mut use_winit = false;
    let mut headless = None;
    let mut installer = false;
    let mut socket = String::from("favor-0");
    let mut exec: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--chvt" => {
                let vt: u32 = args.next().and_then(|v| v.parse().ok()).ok_or("--chvt needs a number")?;
                favor_comp::user_sessions::activate_vt(vt);
                std::thread::sleep(std::time::Duration::from_millis(500));
                std::process::exit(0);
            }
            "--winit" => use_winit = true,
            "--headless" => {
                let value = args.next().ok_or("--headless needs WIDTHxHEIGHT")?;
                let (w, h) = value.split_once('x').ok_or("--headless needs WIDTHxHEIGHT")?;
                headless = Some((
                    w.parse().map_err(|_| "bad width")?,
                    h.parse().map_err(|_| "bad height")?,
                ));
            }
            "--installer" => installer = true,
            "--socket" => {
                let value = args
                    .next()
                    .ok_or_else(|| "Option --socket requires a socket name".to_string())?;
                if value.is_empty() {
                    return Err("Option --socket cannot be empty".to_string());
                }
                socket = value;
            }
            "--exec" => {
                let value = args
                    .next()
                    .ok_or_else(|| "Option --exec requires a command".to_string())?;
                if value.trim().is_empty() {
                    return Err("Option --exec cannot be empty".to_string());
                }
                exec = Some(value);
            }
            "-h" | "--help" => {
                print_usage();
                return Ok(None);
            }
            other => {
                return Err(format!("Unknown argument: {other}"));
            }
        }
    }

    Ok(Some(CliOptions {
        use_winit,
        headless,
        installer,
        socket,
        exec,
    }))
}

fn print_usage() {
    println!("USAGE: favor-comp [OPTIONS]");
    println!();
    println!("OPTIONS:");
    println!("    --winit              Run nested inside an existing desktop session");
    println!("    --headless WxH       Run without a monitor, seen only over remote desktop");
    println!("    --installer          Live installer session (borderless fullscreen favor-install, no dock/overview)");
    println!("    --socket <NAME>      Wayland socket name (default: favor-0)");
    println!("    --exec <COMMAND>     Launch and supervise a client with WAYLAND_DISPLAY");
    println!("    -h, --help           Print help information");
}

fn main() -> ExitCode {
    let options = match parse_args() {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("favor-comp: {msg}");
            eprintln!("Try 'favor-comp --help' for usage.");
            return ExitCode::from(2);
        }
    };

    logging::init_logging();
    profiling::register_thread!("Main Thread");

    if std::env::var("FAVOR_COMP_CRASH").ok().as_deref() == Some("1") {
        tracing::error!("Simulated compositor crash requested via FAVOR_COMP_CRASH=1");
        return ExitCode::from(1);
    }

    if let Some((w, h)) = options.headless {
        tracing::info!(socket = %options.socket, w, h, "Starting favor-comp headless (remote session)");
        headless::run_headless(&options.socket, options.exec, w, h);
    } else if options.use_winit {
        tracing::info!(
            socket = %options.socket,
            installer = options.installer,
            "Starting favor-comp with winit backend"
        );
        winit::run_winit(&options.socket, options.exec, options.installer);
    } else {
        tracing::info!(
            socket = %options.socket,
            installer = options.installer,
            "Starting favor-comp with udev/DRM backend"
        );
        udev::run_udev(&options.socket, options.exec, options.installer);
    }

    ExitCode::SUCCESS
}
