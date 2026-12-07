// Based on Smithay's anvil example compositor (MIT License, see LICENSE-ANVIL).

#![warn(rust_2018_idioms)]

mod anim;
mod background;
mod cursor;
mod decorations;
mod drawing;
mod focus;
mod frame_stats;
mod input_handler;
mod ipc;
mod render;
mod screenshot;
mod shell;
mod state;
mod supervisor;
mod udev;
mod winit;
mod wm;

pub use state::{ClientState, WiliState};

use std::process::ExitCode;

#[derive(Debug)]
struct CliOptions {
    use_winit: bool,
    socket: String,
    exec: Option<String>,
}

fn parse_args() -> Result<Option<CliOptions>, String> {
    let mut use_winit = false;
    let mut socket = String::from("wili-0");
    let mut exec: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--winit" => use_winit = true,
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
        socket,
        exec,
    }))
}

fn print_usage() {
    println!("USAGE: wili-comp [OPTIONS]");
    println!();
    println!("OPTIONS:");
    println!("    --winit              Run nested inside an existing desktop session");
    println!("    --socket <NAME>      Wayland socket name (default: wili-0)");
    println!("    --exec <COMMAND>     Launch and supervise a client with WAYLAND_DISPLAY");
    println!("    -h, --help           Print help information");
}

fn init_logging() {
    let filter_spec = std::env::var("WILI_COMP_LOG")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "info".to_string());

    let env_filter = tracing_subscriber::EnvFilter::try_new(&filter_spec)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    tracing_subscriber::fmt()
        .compact()
        .with_env_filter(env_filter)
        .init();
}

fn main() -> ExitCode {
    let options = match parse_args() {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("wili-comp: {msg}");
            eprintln!("Try 'wili-comp --help' for usage.");
            return ExitCode::from(2);
        }
    };

    init_logging();
    profiling::register_thread!("Main Thread");

    if options.use_winit {
        tracing::info!(socket = %options.socket, "Starting wili-comp with winit backend");
        winit::run_winit(&options.socket, options.exec);
    } else {
        tracing::info!(socket = %options.socket, "Starting wili-comp with udev/DRM backend");
        udev::run_udev(&options.socket, options.exec);
    }

    ExitCode::SUCCESS
}
