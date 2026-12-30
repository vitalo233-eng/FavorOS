//! A system program started without rights hands its job over to the shell, which starts it
//! the way the dock does — with the rights it needs.
//!
//! The browser and other programs of the person run without rights. A downloaded `.deb` opened
//! from the browser started the package window (or Files, or the store) the same way, and
//! nothing could be installed from there. Such a program now sends its argument here and
//! leaves; the shell starts it again as the system.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;

/// The shell listens here; anyone on the computer may write.
pub const SOCKET: &str = "/run/favor-open.sock";

/// The game bar's question instead of a program to start: which window of Android is in front?
pub const FRONT_ANDROID: &str = "front-android";

/// The shell's answer to [`FRONT_ANDROID`]: the window's record, empty when another one is there.
pub fn front_android() -> Option<String> {
    use std::io::Read;
    let mut s = UnixStream::connect(SOCKET).ok()?;
    s.set_read_timeout(Some(std::time::Duration::from_millis(500))).ok()?;
    s.write_all(FRONT_ANDROID.as_bytes()).ok()?;
    s.shutdown(std::net::Shutdown::Write).ok()?;
    let mut answer = String::new();
    s.take(64 * 1024).read_to_string(&mut answer).ok()?;
    Some(answer)
}

/// A program asked the portal for a picture of the screen: `screenshot ask` opens the shell's own
/// screenshot window, `screenshot screens` takes every monitor, `screenshot here` the one with
/// the pointer.
pub const SCREENSHOT: &str = "screenshot ";

/// The portal gives the shortcuts of a program, one combination a line after this one, and keeps
/// the connection: the shell writes `down <number> <time> <token>` and `up <number> <time>`.
pub const HOTKEYS: &str = "hotkeys\n";

/// A window lets the person choose a combination: the shell answers with what is pressed there.
pub const RECORD_KEYS: &str = "record-keys";

/// The portal puts a picture of a program on the desktop: `wallpaper<TAB>path`, a file it keeps
/// in the person's own folder of wallpapers. The shell answers `ok`.
pub const WALLPAPER: &str = "wallpaper\t";

/// A dialog of the portal belongs to a window of a program: `dialog<TAB>pid<TAB>wayland:HANDLE`,
/// or `x11:HEX`.
pub const DIALOG_OF: &str = "dialog\t";

/// Tells the shell whose window the dialog of process `pid` is about, before it appears.
pub fn dialog_of(pid: u32, parent: &str) {
    if (parent.starts_with("wayland:") || parent.starts_with("x11:")) && !parent.contains(char::is_control) {
        let _ = listen(&format!("{DIALOG_OF}{pid}\t{parent}"));
    }
}

/// A paired phone wants to be the touchpad and the keyboard: `link-input<TAB>name<TAB>socket`
/// and `<TAB>allowed` when the person has allowed this device to do it without a question.
/// The shell asks and answers on that socket of the link service.
pub const LINK_INPUT: &str = "link-input\t";

/// Asks the shell for [`LINK_INPUT`].
pub fn link_input(device: &str, socket: &Path, ask: bool) -> std::io::Result<()> {
    let name = device.replace(char::is_control, " ");
    let allowed = if ask { "" } else { "\tallowed" };
    listen(&format!("{LINK_INPUT}{name}\t{}{allowed}", socket.display())).map(drop)
}

/// Which programs have windows: lines `front|window<TAB>program`.
pub const PROGRAMS_OPEN: &str = "programs";

/// A program of the person drags files out of its window, the button still pressed there:
/// `drag-files<TAB>file:///…`, one address a line. The shell carries them and answers `ok`.
pub const DRAG_FILES: &str = "drag-files\t";

/// What the shell reads of one request.
const LONGEST: usize = 64 * 1024;

/// Asks the shell for [`DRAG_FILES`].
pub fn drag_files(uris: &[String]) -> bool {
    let request = format!("{DRAG_FILES}{}", uris.join("\n"));
    // Too many files for one request: better none than a part of them.
    !uris.is_empty() && request.len() < LONGEST && ask(&request).trim() == "ok"
}

/// The addresses of a request [`DRAG_FILES`]; none when one of them is not a file.
pub fn dragged_files(list: &str) -> Vec<String> {
    let all: Vec<String> = list.lines().map(str::to_string).collect();
    let good = |u: &String| u.strip_prefix("file://").and_then(full_path).is_some() && !u.contains(char::is_whitespace);
    if all.iter().all(good) { all } else { Vec::new() }
}

/// Whether `path` is a picture the portal keeps for the person with this home.
pub fn is_kept_wallpaper(path: &str, home: &Path) -> bool {
    let dir = home.join(".local/share/favor/wallpapers");
    full_path(path).map(Path::new).is_some_and(|p| {
        p.parent() == Some(&*dir) && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
    })
}

fn ask(request: &str) -> String {
    use std::io::Read;
    let mut answer = String::new();
    if let Ok(s) = listen(request) {
        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let _ = s.take(64 * 1024).read_to_string(&mut answer);
    }
    answer
}

pub fn set_wallpaper(path: &Path) -> bool {
    path.to_str().is_some_and(|p| ask(&format!("{WALLPAPER}{p}")).trim() == "ok")
}

/// Programs with windows, by the id of the desktop file, and whether theirs is in front.
pub fn program_windows() -> Vec<(String, bool)> {
    let line = |l: &str| l.split_once('\t').map(|(w, app)| (app.to_string(), w == "front"));
    let mut all: Vec<(String, bool)> = Vec::new();
    for (app, front) in ask(PROGRAMS_OPEN).lines().filter_map(line) {
        match all.iter_mut().find(|(a, _)| *a == app) {
            Some(known) => known.1 |= front,
            None => all.push((app, front)),
        }
    }
    all
}

/// What is heard while a combination is chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAnswer {
    /// The modifiers held so far: `Ctrl+`.
    So(String),
    Keys { combo: String, used: bool },
    Clear,
    Cancel,
}

fn key_answer(line: &str) -> KeyAnswer {
    match line.split_once(' ') {
        Some(("so", t)) => KeyAnswer::So(t.into()),
        Some(("keys", t)) => {
            let (combo, used) = t.split_once('\t').map_or((t, false), |(c, w)| (c, w == "used"));
            KeyAnswer::Keys { combo: combo.into(), used }
        }
        _ if line == "clear" => KeyAnswer::Clear,
        _ => KeyAnswer::Cancel,
    }
}

/// The combination pressed in this program's window: `heard` is called for every change, the
/// last time with the choice. Waits for the person.
pub fn record_keys(mut heard: impl FnMut(KeyAnswer)) {
    use std::io::BufRead;
    if let Ok(s) = listen(RECORD_KEYS) {
        for line in std::io::BufReader::new(s).lines().map_while(Result::ok) {
            let answer = key_answer(&line);
            let more = matches!(answer, KeyAnswer::So(_));
            heard(answer);
            if !more {
                return;
            }
        }
    }
    heard(KeyAnswer::Cancel);
}

/// Sends `request`, the answers come through the stream as long as both sides live.
pub fn listen(request: &str) -> std::io::Result<UnixStream> {
    let mut s = UnixStream::connect(SOCKET)?;
    s.write_all(request.as_bytes())?;
    s.shutdown(std::net::Shutdown::Write)?;
    Ok(s)
}

/// One monitor of the picture and its place on the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShotPart {
    pub path: std::path::PathBuf,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub fn shot_answer(parts: &[ShotPart]) -> String {
    parts.iter().map(|p| format!("{} {} {} {}\t{}\n", p.x, p.y, p.w, p.h, p.path.display())).collect()
}

fn parse_shot(answer: &str) -> Vec<ShotPart> {
    let part = |l: &str| {
        let (place, path) = l.split_once('\t')?;
        let mut n = place.split(' ').map(|n| n.parse::<i32>().ok());
        let mut next = || n.next().flatten();
        Some(ShotPart { x: next()?, y: next()?, w: next()?, h: next()?, path: path.into() })
    };
    answer.lines().filter_map(part).collect()
}

/// Asks the shell for a picture (`how` as in [`SCREENSHOT`]); empty when the person changed
/// their mind or nothing may be taken now. Waits for the person.
pub fn screenshot(how: &str) -> Vec<ShotPart> {
    use std::io::Read;
    let ask = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(SOCKET)?;
        s.write_all(format!("{SCREENSHOT}{how}").as_bytes())?;
        s.shutdown(std::net::Shutdown::Write)?;
        let mut answer = String::new();
        s.take(64 * 1024).read_to_string(&mut answer)?;
        Ok(answer)
    };
    parse_shot(&ask().unwrap_or_default())
}

/// File types the store and the package window install.
const PACKAGES: &[&str] = &[".deb", ".rpm", ".flatpakref", ".flatpak", ".pkg.tar.zst", ".pkg.tar.xz", ".apk", ".apks", ".xapk"];

/// Programs the shell starts on request, and what each may be given.
const PROGRAMS: &[&str] = &["favor-store", "favor-pkg", "favor-files", "favor-settings", "favor-monitor", "favor-shelf", "favor-share"];

/// `favor-settings<TAB>page:power`.
const PAGE: &str = "page:";

/// Opens a page of Settings in place of this program; comes back only with an error.
pub fn settings_page(page: &str) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    std::process::Command::new("favor-settings").args(["--page", page]).exec()
}

fn full_path(arg: &str) -> Option<&str> {
    let path = arg.strip_prefix("file://").unwrap_or(arg);
    (path.starts_with('/') && !path.contains(['\0', '\n', '\t']) && !path.split('/').any(|c| c == "..")).then_some(path)
}

fn is_package(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    PACKAGES.iter().any(|e| lower.ends_with(e))
}

/// The command line the shell runs for a request `program<TAB>argument`: one of the system's own
/// windows, with no argument or with one full path (a package for the store and the package
/// window, any place for Files), or a page of Settings. Nothing else: no options, no other
/// programs.
pub fn command_for(request: &str) -> Result<Vec<String>, &'static str> {
    let request = request.trim_end_matches('\n');
    let (program, arg) = request.split_once('\t').unwrap_or((request, ""));
    if !PROGRAMS.contains(&program) {
        return Err("not a system window");
    }
    if arg.is_empty() {
        return if program == "favor-pkg" { Err("no package") } else { Ok(vec![program.into()]) };
    }
    if let Some(page) = arg.strip_prefix(PAGE).filter(|_| program == "favor-settings") {
        let plain = !page.is_empty() && page.len() < 40 && page.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') && !page.starts_with('-');
        return if plain { Ok(vec![program.into(), "--page".into(), page.into()]) } else { Err("no such page") };
    }
    let path = full_path(arg).ok_or("not a full path")?;
    match program {
        "favor-settings" if path.ends_with(".favorsync") => {}
        "favor-store" | "favor-pkg" if is_package(path) => {}
        "favor-files" | "favor-shelf" | "favor-share" => {}
        _ => return Err("not for this window"),
    }
    Ok(vec![program.into(), path.into()])
}

/// Called first thing by a system window. Started without rights while a shell is there to ask:
/// the job goes to the shell and `true` comes back (the caller leaves). Otherwise `false`.
pub fn handed_over(program: &str, args: &[String]) -> bool {
    // SAFETY: geteuid is always safe.
    if unsafe { libc::geteuid() } == 0 {
        return false;
    }
    // Only a plain start is handed over: a page, or one argument at most, and not an option.
    let arg = match args.get(1..).unwrap_or_default() {
        [] => String::new(),
        [option, page] if option == "--page" => format!("{PAGE}{page}"),
        [one] if !one.starts_with('-') => one.clone(),
        _ => return false,
    };
    let request = format!("{program}\t{arg}");
    command_for(&request).is_ok() && send_to(Path::new(SOCKET), &request)
}

fn send_to(socket: &Path, request: &str) -> bool {
    let Ok(mut s) = UnixStream::connect(socket) else { return false };
    s.write_all(format!("{request}\n").as_bytes()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pictures_kept_by_the_portal_become_wallpaper() {
        let home = std::env::temp_dir().join(format!("favor-kept-{}", std::process::id()));
        let dir = home.join(".local/share/favor/wallpapers");
        std::fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("program-1.png");
        std::fs::write(&kept, "x").unwrap();
        let other = home.join("other.png");
        std::fs::write(&other, "x").unwrap();
        let link = dir.join("link.png");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        let good = |p: &std::path::Path| is_kept_wallpaper(p.to_str().unwrap(), &home);
        assert!(good(&kept));
        assert!(!good(&other) && !good(&link) && !good(&dir.join("../../favor/wallpapers/program-1.png")));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn answers_while_keys_are_chosen() {
        assert_eq!(key_answer("so Ctrl+"), KeyAnswer::So("Ctrl+".into()));
        assert_eq!(key_answer("keys Ctrl+M"), KeyAnswer::Keys { combo: "Ctrl+M".into(), used: false });
        assert_eq!(key_answer("keys Super+L\tused"), KeyAnswer::Keys { combo: "Super+L".into(), used: true });
        assert_eq!((key_answer("clear"), key_answer("cancel")), (KeyAnswer::Clear, KeyAnswer::Cancel));
    }

    #[test]
    fn a_picture_of_two_monitors() {
        let parts = [
            ShotPart { path: "/run/favor-shots/1-A.png".into(), x: 0, y: 0, w: 1920, h: 1080 },
            ShotPart { path: "/home/a/Снимок 1.png".into(), x: -1920, y: 20, w: 1920, h: 1080 },
        ];
        assert_eq!(parse_shot(&shot_answer(&parts)), parts);
        assert!(parse_shot("").is_empty() && parse_shot("1 2 3\t/x\n").is_empty());
    }

    #[test]
    fn only_files_are_dragged() {
        assert_eq!(dragged_files("file:///home/a/b%20c.apk\nfile:///d"), ["file:///home/a/b%20c.apk", "file:///d"]);
        for bad in ["", "https://example.org/x", "file:///a\n--x", "file://a", "file:///a b", "file:///a/../../b"] {
            assert!(dragged_files(bad).is_empty(), "{bad}");
        }
    }

    #[test]
    fn only_system_windows_with_a_full_path() {
        let ok = |r: &str| command_for(r).unwrap();
        assert_eq!(ok("favor-store\t"), ["favor-store"]);
        assert_eq!(ok("favor-settings"), ["favor-settings"]);
        assert_eq!(ok("favor-pkg\tfile:///home/a/Downloads/steam_latest.deb\n"), ["favor-pkg", "/home/a/Downloads/steam_latest.deb"]);
        assert_eq!(ok("favor-pkg\t/home/a/Downloads/app.apk"), ["favor-pkg", "/home/a/Downloads/app.apk"]);
        assert_eq!(ok("favor-pkg\t/home/a/Downloads/game.xapk"), ["favor-pkg", "/home/a/Downloads/game.xapk"]);
        assert_eq!(ok("favor-store\t/home/a/x.flatpakref"), ["favor-store", "/home/a/x.flatpakref"]);
        assert_eq!(ok("favor-settings\tpage:device-link"), ["favor-settings", "--page", "device-link"]);
        assert_eq!(ok("favor-settings\t/home/a/PC.favorsync"), ["favor-settings", "/home/a/PC.favorsync"]);
        assert_eq!(ok("favor-files\t/home/a/Downloads"), ["favor-files", "/home/a/Downloads"]);
        for bad in [
            "sh\t/home/a/x.deb",
            "favor-pkg\t",
            "favor-pkg\tx.deb",
            "favor-pkg\t/home/a/../../etc/x.deb",
            "favor-pkg\t/usr/bin/sh",
            "favor-pkg\t--fix-deps",
            "favor-store\thttps://example.org/x.deb",
            "favor-settings\t/home/a",
            "favor-settings\tpage:--format",
            "favor-settings\tpage:",
            "favor-store\tpage:power",
            "favor-pkg\t/home/a/x.deb\n--flag",
            "favor-files\t/home/a\t--x",
        ] {
            assert!(command_for(bad).is_err(), "{bad}");
        }
    }
}
