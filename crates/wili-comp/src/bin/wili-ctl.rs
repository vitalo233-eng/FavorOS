use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TIMEOUT: Duration = Duration::from_secs(30);

fn socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir).join("wili-comp.sock");
        }
    }
    PathBuf::from("/run/wili-comp.sock")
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
    println!("USAGE: wili-ctl <COMMAND> [ARGS...]");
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
    println!("    workspace <n>                              Switch to workspace <n>");
    println!("    focus <id>                                 Focus and raise window <id>");
    println!("    close <id>                                 Close window <id>");
    println!("    maximize <id>                              Toggle maximize/restore on window <id>");
    println!("    minimize <id>                              Toggle minimize/restore on window <id>");
    println!("    snap <id> <zone>                           Snap window <id> (left|right|top-left|top-right|bottom-left|bottom-right|maximize|none)");
    println!("    move <id> <ws>                             Move window <id> to workspace <ws>");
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
}
