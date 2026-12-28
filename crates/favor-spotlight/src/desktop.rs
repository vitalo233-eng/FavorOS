//! What the bar asks of the desktop (favor-comp's socket) and how it starts things.

use crate::apps::App;
use favor_config::tr;
use favor_fileops::apps::{as_user_argv, gpu_env};
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

#[path = "../../favor-profiles/src/comp.rs"]
#[allow(dead_code)]
mod comp;
pub use comp::{parse_windows, runtime_dir, Window as OpenWindow};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clip {
    pub id: u64,
    pub text: String,
    pub pinned: bool,
}

/// One command to favor-comp; its answer without the leading `ok`.
pub fn ask(cmd: &str) -> Result<String, String> {
    ask_at(&runtime_dir().join("favor-comp.sock"), cmd)
}

pub fn ask_at(sock: &Path, cmd: &str) -> Result<String, String> {
    let line = comp::line(sock, cmd).ok_or_else(|| tr!("Рабочий стол не отвечает.", "The desktop does not answer.", "Робочий стіл не відповідає."))?;
    match line.strip_prefix("ok") {
        Some(rest) => Ok(rest.trim_start().to_string()),
        None => Err(line.strip_prefix("error:").or_else(|| line.strip_prefix("err ")).unwrap_or(&line).trim().to_string()),
    }
}

/// The text part of the clipboard history (`index.tsv`: id, pinned, kind; newest first).
pub fn read_clips(dir: &Path) -> Vec<Clip> {
    let Ok(index) = std::fs::read_to_string(dir.join("index.tsv")) else { return vec![] };
    index
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let id: u64 = f.next()?.parse().ok()?;
            let pinned = f.next()? == "1";
            if f.next()? != "text" {
                return None;
            }
            let mut head = Vec::new();
            std::fs::File::open(dir.join(format!("{id}.txt"))).ok()?.take(2048).read_to_end(&mut head).ok()?;
            let text = crate::one_line(&String::from_utf8_lossy(&head));
            (!text.is_empty()).then_some(Clip { id, text, pinned })
        })
        .collect()
}

/// The argv the menu would start for `app`: a terminal program opens in the terminal.
pub fn launch_argv(app: &App) -> Vec<String> {
    let mut argv = Vec::new();
    if app.terminal {
        argv.extend(["favor-terminal".to_string(), "-e".to_string()]);
    }
    argv.extend(app.exec.iter().cloned());
    argv
}

/// Starts a menu entry as the shell does: as the person, on the graphics card chosen for it.
pub fn launch(app: &App) -> Result<(), String> {
    let argv = launch_argv(app);
    let program = app.exec.first().cloned().unwrap_or_default();
    let env = gpu_env(&app.exec, &[app.id.as_str(), program.as_str()], None);
    let full = as_user_argv(&argv);
    let mut c = Command::new(&full[0]);
    c.args(&full[1..]).envs(env);
    start(c, &app.name)?;
    let _ = ask(&format!("launch-feedback {}", app.id));
    Ok(())
}

/// Opens a file with the program chosen for it, as a double click in Files does.
pub fn open(path: &Path, is_dir: bool) -> Result<(), String> {
    let mut c = Command::new("favor-files");
    if !is_dir {
        c.arg("--open");
    }
    c.arg(path);
    start(c, &path.file_name().unwrap_or(OsStr::new("/")).to_string_lossy())
}

pub fn show_in_folder(path: &Path) -> Result<(), String> {
    open(path.parent().unwrap_or(Path::new("/")), true)
}

pub fn settings_page(page: &str) -> Result<(), String> {
    let mut c = Command::new("favor-settings");
    c.args(["--page", page]);
    start(c, &tr!("Настройки", "Settings", "Налаштування"))
}

/// Turns a profile on and waits for what came of it.
pub fn profile(id: &str) -> Result<(), String> {
    let out = Command::new("favor-profiles")
        .args(["apply", id])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| tr!("Профиль не включён: {}", "The profile was not turned on: {}", "Профіль не ввімкнено: {}", e))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(said.trim().to_string())
}

fn start(mut c: Command, name: &str) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    // The bar chose its own drawing for itself; the programs choose theirs.
    if std::env::var_os(OWN_BACKEND).is_some() {
        c.env_remove("SLINT_BACKEND").env_remove(OWN_BACKEND);
    }
    c.stdin(Stdio::null()).process_group(0);
    c.spawn().map(|_| ()).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => tr!("«{}» не запускается: программа не найдена.", "“{}” does not start: its program is missing.", "«{}» не запускається: програму не знайдено.", name),
        _ => tr!("«{}» не запускается: {}", "“{}” does not start: {}", "«{}» не запускається: {}", name, e),
    })
}

/// Set when `SLINT_BACKEND` was chosen by this program and not by the person.
pub const OWN_BACKEND: &str = "FAVOR_OWN_BACKEND";

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    #[test]
    fn talks_to_the_desktop() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s");
        assert!(ask_at(&p, "windows").is_err(), "no desktop");
        let l = std::os::unix::net::UnixListener::bind(&p).unwrap();
        std::thread::spawn(move || {
            for answer in ["ok id=1 app_id=\"a\"\n", "error: no such window\n"] {
                let (mut s, _) = l.accept().unwrap();
                let mut line = String::new();
                BufReader::new(s.try_clone().unwrap()).read_line(&mut line).unwrap();
                s.write_all(answer.as_bytes()).unwrap();
            }
        });
        assert_eq!(ask_at(&p, "windows").unwrap(), "id=1 app_id=\"a\"");
        assert_eq!(ask_at(&p, "focus 3"), Err("no such window".into()));
        assert!(ask_at(&p, "a\nb").is_err(), "one command, one line");
    }

    #[test]
    fn reads_the_clipboard_history() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("index.tsv"), "7\t1\ttext\n8\t0\timage\n9\t0\ttext\n10\t0\ttext\n").unwrap();
        std::fs::write(d.path().join("7.txt"), "two\n  lines ").unwrap();
        std::fs::write(d.path().join("9.txt"), "я".repeat(5000)).unwrap();
        let c = read_clips(d.path());
        assert_eq!(c[0], Clip { id: 7, text: "two lines".into(), pinned: true });
        assert_eq!(c.len(), 2, "pictures and lost entries are left out");
        assert!(c[1].text.chars().count() <= 200);
    }

    #[test]
    fn terminal_programs_open_in_the_terminal() {
        let a = |t: &str| crate::apps::parse_desktop("top", &format!("[Desktop Entry]\nType=Application\nName=Top\nExec=\"/opt/my top\" -d 1 %f\nTerminal={t}\n"), "en").unwrap();
        assert_eq!(launch_argv(&a("true")), ["favor-terminal", "-e", "/opt/my top", "-d", "1"]);
        assert_eq!(launch_argv(&a("false")), ["/opt/my top", "-d", "1"]);
    }
}
