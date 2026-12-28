//! `favor-nfc read | watch | write …` for a terminal.

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use favor_config::i18n::pick;
use favor_nfcore::content::{self, Contact, Content, WifiKind};
use favor_nfcore::{ndef, text, Follower, News, Say, Speaker, Tag};

use crate::view;

pub const HELP: &str = "favor-nfc                        the window
favor-nfc read [--json]          reads one tag
favor-nfc watch [--json]         reads tags until it is stopped
favor-nfc write link URL
favor-nfc write text TEXT
favor-nfc write wifi NAME        asks for the password
favor-nfc write phone NUMBER
favor-nfc write mail ADDRESS [SUBJECT [TEXT]]
favor-nfc write place LATITUDE LONGITUDE [NAME]
favor-nfc write contact FILE.vcf
favor-nfc write nothing          erases the tag
  --yes      writes over what is on the tag without asking
  --secrets  shows passwords of networks";

struct Options {
    json: bool,
    yes: bool,
    secrets: bool,
}

pub fn run(args: &[String]) -> ExitCode {
    let has = |f: &str| args.iter().any(|a| a == f);
    let o = Options { json: has("--json"), yes: has("--yes"), secrets: has("--secrets") };
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| !["--json", "--yes", "--secrets"].contains(a)).collect();
    let done = match words.as_slice() {
        ["read"] => read(&o, false),
        ["watch"] => read(&o, true),
        ["write", what @ ..] => asked(what).and_then(|m| write(&o, m)),
        _ => {
            println!("{HELP}");
            return if has("help") || has("--help") { ExitCode::SUCCESS } else { ExitCode::from(2) };
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("favor-nfc: {e}");
            ExitCode::FAILURE
        }
    }
}

fn asked(what: &[&str]) -> Result<Vec<u8>, String> {
    let s = |i: usize| what.get(i).map(|w| w.to_string()).unwrap_or_default();
    let c = match what {
        ["nothing"] => return Ok(ndef::build(&[])),
        ["link", _] => Content::Link { url: s(1), title: String::new() },
        ["text", _] => Content::Text { text: s(1) },
        ["wifi", _] => Content::Wifi { name: s(1), password: password()?, kind: WifiKind::Personal },
        ["phone", _] => Content::Phone { number: s(1) },
        ["mail", _, ..] if what.len() < 5 => Content::Mail { to: s(1), subject: s(2), text: s(3) },
        ["place", _, _, ..] if what.len() < 5 => Content::Place { lat: s(1), lon: s(2), name: s(3) },
        ["contact", f] => {
            let card = std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?;
            Content::Contact(content::contact(&card).unwrap_or(Contact::default()))
        }
        _ => return Err(format!("\n{HELP}")),
    };
    Ok(ndef::build(&[content::write(&c).map_err(|w| text::wrong(w).to_string())?]))
}

/// From the terminal without showing it, or a line of what is piped in; never an argument,
/// arguments are seen by other programs.
fn password() -> Result<String, String> {
    let tty = std::io::stdin().is_terminal();
    let mut before = None;
    if tty {
        eprint!("{}: ", pick("Пароль Wi-Fi", "Wi-Fi password", "Пароль Wi-Fi"));
        // SAFETY: a zeroed termios, filled by the kernel before it is used.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) == 0 {
                before = Some(t);
                t.c_lflag &= !libc::ECHO;
                libc::tcsetattr(0, libc::TCSANOW, &t);
            }
        }
    }
    let mut p = String::new();
    let r = std::io::stdin().lock().read_line(&mut p);
    if let Some(t) = before {
        // SAFETY: what tcgetattr gave.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
        eprintln!();
    }
    r.map_err(|e| e.to_string())?;
    Ok(p.trim_end_matches(['\n', '\r']).to_string())
}

fn connect() -> Result<(Follower, Speaker), String> {
    let s = favor_nfcore::state().map_err(|f| text::failure(f).to_string())?;
    if !s.present {
        return Err(pick("На этом устройстве нет NFC.", "This device has no NFC.", "На цьому пристрої немає NFC.").into());
    }
    if !s.on {
        return Err(pick("NFC выключен. Включите его в Настройках.", "NFC is off. Turn it on in Settings.", "NFC вимкнено. Увімкніть його в Налаштуваннях.").into());
    }
    favor_nfcore::follow(false).map_err(|e| e.to_string())
}

fn hold() {
    eprintln!("{}", pick("Поднесите метку к устройству", "Hold a tag to the device", "Піднесіть мітку до пристрою"));
}

fn show(t: &Tag, o: &Options) {
    let mut contents = t.contents();
    if !o.secrets {
        for c in &mut contents {
            if let Content::Wifi { password, .. } = c {
                *password = if password.is_empty() { String::new() } else { "***".into() };
            }
        }
    }
    if o.json {
        let v = serde_json::json!({ "kind": t.kind, "room": t.room, "used": t.message.len(), "writable": t.writable, "broken": t.broken, "contents": contents });
        println!("{v}");
        return;
    }
    println!("{} · {}", view::tag_title(t), view::tag_line(t));
    if t.room > 0 {
        println!("{} / {}{}", t.message.len(), t.room, if t.writable { "" } else { " 🔒" });
    }
    for c in &contents {
        let r = view::row(c);
        println!("  [{}] {}", r.kind, r.title.replace('\n', "\n    "));
        for l in r.line.lines().chain(r.warning.lines()) {
            println!("    {l}");
        }
        if let Content::Wifi { password, .. } = c {
            println!("    {password}");
        }
    }
    let _ = std::io::stdout().flush();
}

fn read(o: &Options, on: bool) -> Result<(), String> {
    let (mut hear, _say) = connect()?;
    hold();
    while let Some(n) = hear.next() {
        match n {
            News::Tag(t) => {
                show(&t, o);
                if !on {
                    return Ok(());
                }
            }
            News::Failed(t) => eprintln!("{}", text::trouble(t)),
            _ => {}
        }
    }
    Err(text::failure(favor_nfcore::Failure::NoService).into())
}

fn write(o: &Options, message: Vec<u8>) -> Result<(), String> {
    let (mut hear, mut say) = connect()?;
    let mut order = |over| say.say(&Say::Write { message: message.clone(), over }).map_err(|e| e.to_string());
    order(None)?;
    hold();
    while let Some(n) = hear.next() {
        match n {
            News::Occupied(t) => {
                show(&t, &Options { json: false, ..*o });
                if !o.yes {
                    if !std::io::stdin().is_terminal() {
                        return Err(pick("На метке уже что-то есть. Чтобы заменить, добавьте --yes.", "There is something on the tag. Add --yes to replace it.", "На мітці вже щось є. Щоб замінити, додайте --yes.").into());
                    }
                    eprint!("{} [y/N] ", pick("Заменить?", "Replace it?", "Замінити?"));
                    let mut a = String::new();
                    let _ = std::io::stdin().lock().read_line(&mut a);
                    if !["y", "yes", "д", "да", "т", "так"].contains(&a.trim().to_lowercase().as_str()) {
                        return Ok(());
                    }
                }
                order(Some(t.token))?;
            }
            News::Written(_) => {
                eprintln!("{}", pick("Записано", "Written", "Записано"));
                return Ok(());
            }
            News::Failed(t) => eprintln!("{}", text::trouble(t)),
            _ => {}
        }
    }
    Err(text::failure(favor_nfcore::Failure::NoService).into())
}
