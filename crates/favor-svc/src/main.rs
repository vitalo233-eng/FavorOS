//! favor-svc — FavorOS service manager.
//!
//! One binary, several names (symlinks in the image):
//!   favor-svc daemon            supervisor, started by favor-init
//!   systemctl …                 start/stop/restart/reload/status/enable/disable/is-active/…
//!   service NAME start|…        SysV-style; `service --status-all`
//!   journalctl -u NAME [-f] [-n N]
//!   reboot / poweroff / halt / shutdown

mod auth;
mod bus;
mod daemon;
mod unit;

use std::io::{IsTerminal, Seek, SeekFrom, Read};
use std::path::Path;
use std::time::Duration;

fn main() {
    favor_config::i18n::init_from_settings();
    // `journalctl | head`: die quietly on a closed pipe like the C tools.
    // SAFETY: resetting a signal disposition.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let args: Vec<String> = std::env::args().collect();
    let argv0 = Path::new(args.first().map(String::as_str).unwrap_or("favor-svc"))
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let code = match argv0.as_str() {
        "systemctl" => systemctl(&rest),
        "service" => service(&rest),
        "journalctl" => journalctl(&rest),
        "reboot" | "poweroff" | "halt" | "shutdown" => power(&argv0, &rest),
        _ => match rest.first().map(String::as_str) {
            Some("daemon") => daemon::run(),
            Some("journal") => journalctl(&rest[1..]),
            Some("service") => service(&rest[1..]),
            Some("-h" | "--help") | None => {
                println!(
                    "{}",
                    favor_config::i18n::pick(
                        "favor-svc — менеджер служб FavorOS\n\n  favor-svc daemon\n  favor-svc <команда systemctl> [служба…]\n  service <служба> start|stop|restart|status\n  journalctl -u <служба> [-f] [-n N]",
                        "favor-svc — FavorOS service manager\n\n  favor-svc daemon\n  favor-svc <systemctl command> [service…]\n  service <service> start|stop|restart|status\n  journalctl -u <service> [-f] [-n N]",
                        "favor-svc — менеджер служб FavorOS\n\n  favor-svc daemon\n  favor-svc <команда systemctl> [служба…]\n  service <служба> start|stop|restart|status\n  journalctl -u <служба> [-f] [-n N]",
                    )
                );
                0
            }
            _ => systemctl(&rest),
        },
    };
    std::process::exit(code);
}

fn send(flags: &[&str], verb: &str, names: &[String]) -> i32 {
    match daemon::request(flags, verb, names) {
        Ok((out, code)) => {
            print!("{out}");
            code
        }
        Err(e) => {
            eprintln!("{}", favor_config::tr!("Менеджер служб FavorOS не отвечает ({}: {1}).", "The FavorOS service manager is not responding ({}: {1}).", "Менеджер служб FavorOS не відповідає ({}: {1}).", daemon::SOCK, e));
            eprintln!("{}", favor_config::i18n::pick("Запустите его: favor-svc daemon &", "Start it: favor-svc daemon &", "Запустіть його: favor-svc daemon &"));
            1
        }
    }
}

fn power(cmd: &str, args: &[String]) -> i32 {
    let want_reboot = cmd == "reboot" || (cmd == "shutdown" && args.iter().any(|a| a == "-r" || a == "--reboot"));
    if cmd == "shutdown" && args.iter().any(|a| a == "-c") {
        return 0;
    }
    // favor-init: SIGTERM = reboot, SIGUSR2 = power off, SIGUSR1 = halt.
    let sig = if want_reboot {
        libc::SIGTERM
    } else if cmd == "halt" {
        libc::SIGUSR1
    } else {
        libc::SIGUSR2
    };
    // SAFETY: plain kill to PID 1.
    if unsafe { libc::kill(1, sig) } != 0 {
        eprintln!("{cmd}: {}", std::io::Error::last_os_error());
        return 1;
    }
    0
}

fn systemctl(args: &[String]) -> i32 {
    let mut flags: Vec<&str> = vec![];
    if std::io::stdout().is_terminal() {
        flags.push("tty");
    }
    let mut pos: Vec<String> = vec![];
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--now" => flags.push("now"),
            "--no-ask-password" => flags.push("noask"),
            "-q" | "--quiet" => flags.push("quiet"),
            "-a" | "--all" => flags.push("all"),
            // Accepted and ignored: everything runs as one system here.
            "--user" | "--system" | "--global" | "--no-pager" | "--no-block" | "-l" | "--full"
            | "--no-legend" | "--plain" | "--force" | "-f" | "--runtime" | "--no-reload" => {}
            "-t" | "--type" | "--state" | "-p" | "--property" | "-n" | "--lines" | "-o" | "--output" => {
                it.next();
            }
            s if s.starts_with("--") => {} // --type=service etc.
            _ => pos.push(a.clone()),
        }
    }
    let Some(verb) = pos.first().cloned() else {
        return send(&flags, "list-units", &[]);
    };
    let names: Vec<String> = pos[1..].to_vec();
    match verb.as_str() {
        "reboot" | "poweroff" | "halt" => return power(&verb, &[]),
        "suspend" | "hibernate" | "hybrid-sleep" | "suspend-then-hibernate" => {
            // Hibernation writes memory to the swap file favor-init prepared (`resume` set);
            // hybrid sleep also keeps it in RAM. Without that, and for the rest: sleep to RAM.
            if matches!(verb.as_str(), "hibernate" | "hybrid-sleep") && hibernation_ready() {
                let mode = if verb == "hybrid-sleep" { "suspend" } else { "shutdown" };
                let _ = std::fs::write("/sys/power/disk", mode);
                match std::fs::write("/sys/power/state", "disk") {
                    Ok(_) => return 0,
                    Err(e) => eprintln!("hibernate: {e}; sleeping instead"),
                }
            }
            return match std::fs::write("/sys/power/state", "mem") {
                Ok(_) => 0,
                Err(e) => {
                    eprintln!("suspend: {e}");
                    1
                }
            }
        }
        "is-system-running" => {
            println!("running");
            return 0;
        }
        "list-timers" | "list-sockets" => {
            println!("0 {} listed.", if verb == "list-timers" { "timers" } else { "sockets" });
            return 0;
        }
        "cat" => {
            let mut code = 0;
            for n in &names {
                match unit::load(&unit::normalize(n)) {
                    Some(u) if !u.is_builtin() => {
                        println!("# {}", u.path.display());
                        print!("{}", std::fs::read_to_string(&u.path).unwrap_or_default());
                    }
                    _ => {
                        eprintln!("No files found for {n}.");
                        code = 1;
                    }
                }
            }
            return code;
        }
        "mask" | "unmask" => {
            let v = if verb == "mask" { "disable" } else { "enable" };
            eprintln!("{}", favor_config::tr!("Примечание: «{0}» выполняется как «{1}».", "Note: \"{0}\" is run as \"{1}\".", "Примітка: «{0}» виконується як «{1}».", verb, v));
            return send(&flags, v, &names);
        }
        _ => {}
    }
    // Targets and other unit types: harmless no-ops, so install scripts keep going.
    let (svc, other): (Vec<String>, Vec<String>) = names.into_iter().partition(|n| unit::other_type(n).is_none());
    for o in &other {
        match unit::other_type(o) {
            Some("target") => {}
            _ => eprintln!("{}", favor_config::tr!("{0}: этот тип юнитов в FavorOS не поддерживается, пропускаю.", "{0}: this unit type is not supported in FavorOS, skipping.", "{0}: цей тип юнітів у FavorOS не підтримується, пропускаю.", o)),
        }
    }
    if svc.is_empty() && !other.is_empty() {
        if matches!(verb.as_str(), "is-active" | "status") {
            println!("active");
        }
        return 0;
    }
    let needs_names = !matches!(
        verb.as_str(),
        "list-units" | "list-unit-files" | "daemon-reload" | "daemon-reexec" | "reset-failed" | "status" | "show-environment"
    );
    if needs_names && svc.is_empty() {
        eprintln!("Too few arguments.");
        return 1;
    }
    send(&flags, &verb, &svc)
}

fn service(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("--status-all") => {
            let names = unit::list_all();
            for n in names {
                let st = daemon::request(&["quiet"], "is-active", &[n.clone()]).map(|r| r.1).unwrap_or(3);
                println!(" [ {} ]  {n}", if st == 0 { "+" } else { "-" });
            }
            0
        }
        Some("-h" | "--help") | None => {
            println!("{}", favor_config::i18n::pick("Использование: service <служба> start|stop|restart|reload|status | service --status-all", "Usage: service <service> start|stop|restart|reload|status | service --status-all", "Використання: service <служба> start|stop|restart|reload|status | service --status-all"));
            if args.is_empty() { 1 } else { 0 }
        }
        Some(name) => {
            let verb = args.get(1).map(String::as_str).unwrap_or("status");
            let mut flags = vec![];
            if std::io::stdout().is_terminal() {
                flags.push("tty");
            }
            send(&flags, verb, &[name.to_string()])
        }
    }
}

fn journalctl(args: &[String]) -> i32 {
    let mut units: Vec<String> = vec![];
    let mut follow = false;
    let mut lines: usize = 0;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-u" | "--unit" => {
                if let Some(u) = it.next() {
                    units.push(unit::normalize(u));
                }
            }
            "-f" | "--follow" => follow = true,
            "-n" | "--lines" => lines = it.next().and_then(|n| n.parse().ok()).unwrap_or(10),
            "-e" | "--pager-end" => lines = lines.max(1000),
            s if s.starts_with("--unit=") => units.push(unit::normalize(&s[7..])),
            s if s.starts_with("-u") && s.len() > 2 => units.push(unit::normalize(&s[2..])),
            s if s.starts_with("--lines=") => lines = s[8..].parse().unwrap_or(10),
            s if s.starts_with("-n") && s.len() > 2 => lines = s[2..].parse().unwrap_or(10),
            _ => {} // -b, -x, --no-pager, -l …
        }
    }
    if units.is_empty() {
        // All services, file by file.
        let mut v: Vec<String> = std::fs::read_dir(daemon::LOG_DIR)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.strip_suffix(".log").map(String::from))
            .collect();
        v.sort();
        units = v;
        if units.is_empty() {
            println!("-- No entries --");
            return 0;
        }
    }
    if lines == 0 && follow {
        lines = 10;
    }
    for u in &units {
        let p = daemon::log_path(u);
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        let all: Vec<&str> = text.lines().collect();
        let from = if lines > 0 { all.len().saturating_sub(lines) } else { 0 };
        for l in &all[from..] {
            println!("{l}");
        }
    }
    if follow {
        let mut pos: Vec<u64> = units.iter().map(|u| std::fs::metadata(daemon::log_path(u)).map(|m| m.len()).unwrap_or(0)).collect();
        loop {
            std::thread::sleep(Duration::from_millis(300));
            for (i, u) in units.iter().enumerate() {
                let p = daemon::log_path(u);
                let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                if len < pos[i] {
                    pos[i] = 0; // rotated
                }
                if len > pos[i] {
                    if let Ok(mut f) = std::fs::File::open(&p) {
                        let _ = f.seek(SeekFrom::Start(pos[i]));
                        let mut s = String::new();
                        let _ = f.read_to_string(&mut s);
                        print!("{s}");
                    }
                    pos[i] = len;
                }
            }
        }
    }
    0
}

/// The kernel can hibernate and knows where to resume from (favor-init sets it at boot).
fn hibernation_ready() -> bool {
    let states = std::fs::read_to_string("/sys/power/state").unwrap_or_default();
    let resume = std::fs::read_to_string("/sys/power/resume").unwrap_or_default();
    states.split_whitespace().any(|s| s == "disk") && !resume.trim().is_empty() && resume.trim() != "0:0"
}
