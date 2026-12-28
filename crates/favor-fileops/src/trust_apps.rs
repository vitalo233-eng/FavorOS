//! Which program a command line starts, by names that stay the same when it is updated, and the
//! one question all starts go through: is it blocked?
//!
//! Names: `flatpak:<id>`, `android:<package>`, `box:<container>/<program>`, `steam:<number>`,
//! `webapp:<id>`, `exe:<path>`, `win:<folder>|<file or *>` (below `C:`, in lower case).
//! A launch has several, the narrowest first: a web program is also its browser. A block keeps
//! the narrowest one, so blocking a site's window leaves the browser alone.
//!
//! `favor-win`, `favor-droid` and `favor-box` know best what they start and ask by themselves.

use std::path::{Path, PathBuf};

use crate::apps::expand_exec_standalone;
use crate::trust::{self, Stop, Store};

/// Without these the system could not be used or put right again.
const NEVER: &[&str] = &[
    "favor-settings", "favor-files", "favor-osk", "favor-install", "favor-init", "favor-comp", "favor-admin", "favor-splash", "favor-win",
    "favor-exec", "favor-box", "favor-droid", "favor-pkg", "favor-ctl", "favor-oobe", "favor-rescue", "favor-picker", "favor-notresponding",
    "favor-filetransfer",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
    pub ids: Vec<String>,
    /// Files outside of the system that run: the program, or the script of an interpreter.
    pub files: Vec<PathBuf>,
}

fn base(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// `gimp-3.0` → `gimp`: the version is not a part of the name.
fn plain_name(n: &str) -> &str {
    match n.rsplit_once('-') {
        Some((a, v)) if !a.is_empty() && v.starts_with(|c: char| c.is_ascii_digit()) && v.bytes().all(|b| b.is_ascii_digit() || b == b'.') => a,
        _ => n,
    }
}

/// The command behind the programs that only start another one.
fn unwrap(argv: &[String]) -> Vec<String> {
    let mut v = argv.to_vec();
    for _ in 0..8 {
        let Some(first) = v.first() else { break };
        let after = |v: &[String], n: usize| v.iter().skip(n).skip_while(|a| *a == "--").cloned().collect::<Vec<_>>();
        let second = v.get(1).map(String::as_str).unwrap_or_default();
        v = match (base(first), second) {
            ("favor-box", "as-user") | ("favor-admin", "run") => after(&v, 2),
            ("favor-terminal", "-e") => after(&v, 2),
            ("env", _) => {
                let mut i = 1;
                while let Some(a) = v.get(i) {
                    i += match a.as_str() {
                        "-u" | "-C" | "--unset" | "--chdir" => 2,
                        a if a.starts_with('-') || a.contains('=') => 1,
                        _ => break,
                    };
                }
                v.split_off(i.min(v.len()))
            }
            ("nohup" | "setsid" | "exec" | "gamemoderun" | "mangohud" | "dbus-launch" | "prime-run", s) if !s.is_empty() && !s.starts_with('-') => after(&v, 1),
            ("sh" | "bash" | "dash", "-c") => {
                let line = v.get(2).cloned().unwrap_or_default();
                if line.contains(['|', ';', '&', '`', '$', '<', '>', '(', '\n']) {
                    break;
                }
                let Some((p, a)) = expand_exec_standalone(line.trim().strip_prefix("exec ").unwrap_or(line.trim())) else { break };
                std::iter::once(p).chain(a).collect()
            }
            _ => break,
        };
    }
    v
}

fn in_path(name: &str) -> PathBuf {
    if name.contains('/') {
        return PathBuf::from(name);
    }
    // The folders of the system, whoever asks: root's list may be another one than the person's.
    ["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/usr/games", "/opt/favoros/runtime/bin"]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.exists())
        .unwrap_or_else(|| Path::new("/usr/bin").join(name))
}

fn of_the_system(p: &Path) -> bool {
    ["/usr", "/bin", "/sbin", "/lib", "/opt/favoros"].iter().any(|d| p.starts_with(d))
}

fn is_interpreter(name: &str) -> bool {
    let n = plain_name(name).trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    matches!(n, "sh" | "bash" | "dash" | "zsh" | "fish" | "python" | "perl" | "ruby" | "node" | "gjs" | "java" | "pwsh" | "wine" | "wine64")
}

/// What a command line starts.
pub fn launch_of(argv: &[String]) -> Launch {
    let v = unwrap(argv);
    let mut l = Launch::default();
    let Some(first) = v.first() else { return l };
    let program = base(first);
    let args = &v[1..];
    let named = |args: &[String]| args.iter().find(|a| !a.starts_with('-')).cloned();
    match (program, args.first().map(String::as_str)) {
        ("flatpak", Some("run")) => {
            if let Some(id) = named(&args[1..]) {
                l.ids.push(format!("flatpak:{}", id.split('/').next().unwrap_or(&id)));
            }
            web_program(args, &mut l);
            return l;
        }
        ("favor-droid", Some("run")) => {
            l.ids.extend(named(&args[1..]).map(|p| format!("android:{p}")));
            return l;
        }
        ("favor-box", Some("run")) => {
            let Some(container) = args.get(1) else { return l };
            let rest = match args.iter().position(|a| a == "--") {
                Some(i) => &args[i + 1..],
                None => args.get(2..).unwrap_or_default(),
            };
            let rest = unwrap(rest);
            web_program(&rest, &mut l);
            steam_game(&rest, &mut l);
            if rest.first().is_some_and(|p| is_interpreter(base(p))) {
                // Not the interpreter: it serves everything in the container.
                if let Some(script) = named(&rest[1..]).filter(|s| s.starts_with('/')) {
                    l.ids.push(format!("box:{container}{script}"));
                    l.files.extend(Some(PathBuf::from(script)).filter(|f| !of_the_system(f) && f.is_file()));
                }
            } else if let Some(p) = rest.first() {
                l.ids.push(format!("box:{container}/{}", plain_name(base(p))));
                // The person's own files are the same ones inside.
                l.files.extend(Some(PathBuf::from(p)).filter(|p| p.is_absolute() && !of_the_system(p)));
            }
            return l;
        }
        // Xbox and the games of its library.
        ("favor-win", Some("launch-xbox")) => {
            l.ids.push("xbox:app".into());
            return l;
        }
        ("favor-win", Some("xbox-game")) => {
            l.ids.extend(args.get(2).filter(|_| args[1] == "run").map(|id| format!("xbox:{}", id.to_uppercase())));
            return l;
        }
        ("favor-box", Some("run-app")) => {
            l.files.extend(named(&args[1..]).map(PathBuf::from));
        }
        ("favor-terminal", Some("--script")) => {
            l.files.extend(args.get(1).map(PathBuf::from));
            return l;
        }
        _ => {}
    }
    if NEVER.contains(&program) && of_the_system(&in_path(first)) {
        return l;
    }
    if is_interpreter(program) {
        if let Some(script) = named(args).map(PathBuf::from).filter(|p| p.is_absolute() && p.is_file()) {
            l.ids.push(format!("exe:{}", script.display()));
            l.files.push(script);
        } else {
            l.files.extend(named(args).map(PathBuf::from).filter(|p| p.is_file()));
        }
        return l;
    }
    web_program(args, &mut l);
    steam_game(&v, &mut l);
    let path = in_path(first);
    let shown = path.with_file_name(plain_name(program));
    l.ids.push(format!("exe:{}", shown.display()));
    let real = trust::real(&path);
    if real != path && !NEVER.contains(&real.file_name().unwrap_or_default().to_string_lossy().as_ref()) {
        l.ids.push(format!("exe:{}", real.display()));
    }
    if !of_the_system(&real) {
        l.files.push(path);
    }
    l
}

/// A site in a window of its own (Chromium, its relatives and Favor Browser).
fn web_program(args: &[String], l: &mut Launch) {
    let id = args.iter().find_map(|a| a.strip_prefix("--app-id=").or_else(|| a.strip_prefix("--app=")));
    l.ids.extend(id.map(|i| format!("webapp:{i}")));
}

fn steam_game(argv: &[String], l: &mut Launch) {
    if argv.first().is_none_or(|p| base(p) != "steam") {
        return;
    }
    let number = argv.iter().enumerate().find_map(|(i, a)| match a.as_str() {
        "-applaunch" => argv.get(i + 1).map(String::as_str),
        a => a.strip_prefix("steam://rungameid/").or_else(|| a.strip_prefix("steam://run/")),
    });
    let number = number.map(|n| n.split('/').next().unwrap_or(n)).filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    l.ids.extend(number.map(|n| format!("steam:{n}")));
}

/// The names to block a program of the menu by; empty when it cannot be blocked.
pub fn names_of(argv: &[String]) -> Vec<String> {
    launch_of(argv).ids.into_iter().take(1).collect()
}

/// The names of an installed Windows program. `others`: files of other programs of the menu; when
/// one of them lies in the same folder, only this file is meant (Word and Excel).
pub fn windows_names(exe: &Path, others: &[PathBuf]) -> Vec<String> {
    let exe = trust::real(exe);
    let (Some(folder), Some(name)) = (windows_folder(&exe), exe.file_name()) else { return vec![] };
    let shared = others.iter().map(|o| trust::real(o)).any(|o| o != exe && below(&o, &folder));
    let name = if shared { name.to_string_lossy().to_lowercase() } else { "*".into() };
    vec![format!("win:{folder}|{name}")]
}

/// The folder of a program, without those that hold a version or a part of it.
fn windows_folder(exe: &Path) -> Option<String> {
    let text = exe.to_string_lossy().to_lowercase();
    let dir = text.rsplit_once('/')?.0;
    // Games lie in a folder of their own below a common one.
    for common in ["/steamapps/common/", "/epic games/", "/gog games/", "/ea games/", "/xboxgames/"] {
        if let Some(i) = dir.find(common) {
            let rest = &dir[i + common.len()..];
            return Some(format!("{}{common}{}", &dir[..i], rest.split('/').next()?)).filter(|f| !f.ends_with('/'));
        }
    }
    let part = |n: &str| {
        let version = n.trim_start_matches("app-").trim_start_matches('v');
        matches!(n, "bin" | "bin32" | "bin64" | "x64" | "x86" | "win32" | "win64" | "arm64" | "binaries" | "current" | "application")
            || (version.starts_with(|c: char| c.is_ascii_digit()) && version.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b'-'))
    };
    let mut dir = dir;
    while let Some((up, last)) = dir.rsplit_once('/') {
        if !part(last) {
            break;
        }
        dir = up;
    }
    // Folders where many programs lie.
    let last = dir.rsplit('/').next()?;
    let many = ["drive_c", "program files", "program files (x86)", "programs", "local", "roaming", "locallow", "programdata", "downloads", "desktop", "documents", "temp", "windows", "system32", "syswow64", "common files", "games"];
    (dir.contains("/drive_c/") && !many.contains(&last) && !dir.contains("/drive_c/windows/")).then(|| dir.to_string())
}

fn below(file: &Path, folder: &str) -> bool {
    file.to_string_lossy().to_lowercase().strip_prefix(folder).is_some_and(|r| r.starts_with('/'))
}

/// The program file behind a menu entry of a Windows program (`favor-win "…/App.lnk" %f`).
pub fn windows_target(argv: &[String]) -> Option<PathBuf> {
    let v = unwrap(argv);
    if v.first().map(|p| base(p)) != Some("favor-win") {
        return None;
    }
    let root = favor_config::favor_root();
    let mut target = v.iter().skip(1).find(|a| !a.starts_with('-') && a.contains(['/', '\\']))?.clone();
    if let Some(rest) = target.strip_prefix("C:\\").or_else(|| target.strip_prefix("c:\\")) {
        target = root.join("drive_c").join(rest.replace('\\', "/")).to_string_lossy().into_owned();
    }
    let path = PathBuf::from(target);
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    match ext.as_str() {
        "exe" => Some(path),
        "lnk" => {
            let link = favor_sysroot::parse_lnk(&std::fs::read(&path).ok()?)?;
            favor_sysroot::WinSysroot::new(root, String::from("User")).resolve_lnk_target(&path, &link).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")))
        }
        _ => None,
    }
}

/// What to block for a menu entry. `others` are the program files of the other Windows programs.
pub fn subject_of(argv: &[String], others: &[PathBuf]) -> Option<trust::Subject> {
    if let Some(exe) = windows_target(argv) {
        let names = windows_names(&exe, others);
        return Some(if !names.is_empty() { trust::Subject::App(names) } else if may_block(&exe) { trust::Subject::File(exe) } else { return None });
    }
    Some(names_of(argv)).filter(|n| !n.is_empty()).map(trust::Subject::App)
}

/// Files of the system itself stay: blocking one by one would break it in ways nobody can see.
pub fn may_block(file: &Path) -> bool {
    let real = trust::real(file);
    !of_the_system(&real) && !real.to_string_lossy().to_lowercase().contains("/drive_c/windows/")
}

/// What runs now, to say that a block counts from the next start.
pub fn running() -> Launch {
    let mut all = Launch::default();
    for p in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        if !p.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(line) = std::fs::read(p.path().join("cmdline")) else { continue };
        let argv: Vec<String> = line.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let Some(first) = argv.first() else { continue };
        if first.to_lowercase().ends_with(".exe") {
            // The path of Windows says little; the file is mapped.
            let maps = std::fs::read_to_string(p.path().join("maps")).unwrap_or_default();
            all.files.extend(maps.lines().filter_map(|l| l.find('/').map(|i| &l[i..])).find(|f| f.to_lowercase().ends_with(".exe")).map(PathBuf::from));
            continue;
        }
        let l = in_a_container(&argv).unwrap_or_else(|| launch_of(&argv));
        all.ids.extend(l.ids);
        all.files.extend(l.files);
        if let Ok(exe) = std::fs::read_link(p.path().join("exe")) {
            all.ids.push(format!("exe:{}", exe.display()));
            all.files.extend(Some(exe).filter(|e| !of_the_system(e)));
        }
        if let Ok(info) = std::fs::read_to_string(p.path().join("root/.flatpak-info")) {
            all.ids.extend(info.lines().find_map(|l| l.strip_prefix("name=")).map(|n| format!("flatpak:{n}")));
        }
    }
    all.ids.sort();
    all.ids.dedup();
    all.files.sort();
    all.files.dedup();
    all
}

/// `bwrap … /var/lib/favoros/boxes/ubuntu/rootfs … -- gimp`
fn in_a_container(argv: &[String]) -> Option<Launch> {
    if base(argv.first()?) != "bwrap" {
        return None;
    }
    let name = argv.iter().find_map(|a| a.split_once("/boxes/")?.1.strip_suffix("/rootfs"))?;
    let at = argv.iter().position(|a| a == "--")?;
    let line: Vec<String> = ["favor-box", "run", name, "--"].map(String::from).into_iter().chain(argv[at + 1..].iter().cloned()).collect();
    Some(launch_of(&line))
}

/// Is the program of this block open?
pub fn is_running(e: &trust::Entry, now: &Launch) -> bool {
    match &e.what {
        trust::What::App { ids } => ids.iter().any(|i| covers(i, &now.ids, &now.files)),
        trust::What::File { path, places, .. } => now.files.iter().any(|f| f == path || trust::FileId::at(f).is_ok_and(|i| places.contains(&i))),
    }
}

/// Does the blocked name `id` mean this start?
pub(crate) fn covers(id: &str, ids: &[String], files: &[PathBuf]) -> bool {
    let Some(w) = id.strip_prefix("win:") else { return ids.iter().any(|i| i == id) };
    let Some((folder, name)) = w.rsplit_once('|') else { return false };
    files.iter().map(|f| trust::real(f)).any(|f| {
        let file = f.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        // A blocked program can still be removed.
        below(&f, folder) && if name == "*" { !file.starts_with("unins") } else { file == name }
    })
}

/// What blocks the start of a command line.
pub fn stopped(store: &Store, argv: &[String]) -> Option<Stop> {
    if !store.marker().exists() && !store.admin.exists() {
        return None;
    }
    let l = launch_of(argv);
    trust::stop(store, &l.ids, &l.files)
}

/// The command to start in place of a blocked one: a window that tells who blocked it.
pub fn instead(argv: &[String]) -> Option<Vec<String>> {
    stopped(&Store::system(), argv)?;
    let mut v: Vec<String> = Vec::new();
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() {
        v.extend(["favor-box", "as-user", "--"].map(String::from));
    }
    v.extend(["favor-win", "blocked", "--"].map(String::from));
    v.extend(argv.iter().cloned());
    Some(v)
}

/// For programs that start another one in their own place: goes on only when it is not blocked.
pub fn exec_instead(argv: &[String]) {
    use std::os::unix::process::CommandExt;
    if let Some(v) = instead(argv) {
        let e = std::process::Command::new(&v[0]).args(&v[1..]).exec();
        eprintln!("{}: {e}", v[0]);
        std::process::exit(126);
    }
}

/// Is a program that starts by itself, with the session, blocked? Then no window comes, only a
/// line in the journal.
pub fn skips(argv: &[String]) -> bool {
    let store = Store::system();
    let Some(s) = stopped(&store, argv) else { return false };
    trust::note_by(&store, trust::Event::Stopped, s.entry.by, &s.entry.about, s.entry.path());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::{About, Signature, Subject, System};
    use std::fs;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn ids(s: &str) -> Vec<String> {
        launch_of(&v(s)).ids
    }

    #[test]
    fn names_of_command_lines() {
        for (line, id) in [
            ("flatpak run org.gimp.GIMP", "flatpak:org.gimp.GIMP"),
            ("/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=gimp org.gimp.GIMP @@u /a.png @@", "flatpak:org.gimp.GIMP"),
            ("favor-box as-user -- flatpak run org.gimp.GIMP", "flatpak:org.gimp.GIMP"),
            ("favor-admin run -- env A=1 flatpak run org.gimp.GIMP", "flatpak:org.gimp.GIMP"),
            ("favor-droid run com.a.b", "android:com.a.b"),
            ("favor-box run ubuntu --as-user -- gimp-2.10 /x.png", "box:ubuntu/gimp"),
            ("favor-box run ubuntu --as-user -- env X=1 /opt/Claude/claude", "box:ubuntu/claude"),
            ("favor-box run ubuntu --as-user -- bash /home/a/ComfyUI/start.sh", "box:ubuntu/home/a/ComfyUI/start.sh"),
            ("favor-win xbox-game run 9njrx71m5x9p", "xbox:9NJRX71M5X9P"),
            ("favor-win launch-xbox", "xbox:app"),
            ("favor-terminal -e /usr/bin/no-such-htop", "exe:/usr/bin/no-such-htop"),
            ("no-such-program --new-window", "exe:/usr/bin/no-such-program"),
            ("favor-browser --app-id=abc", "webapp:abc"),
            ("steam steam://rungameid/570", "steam:570"),
            ("favor-box run ubuntu --as-user -- steam -applaunch 730", "steam:730"),
        ] {
            assert_eq!(ids(line).first().map(String::as_str), Some(id), "{line}");
        }
        // The interpreter itself serves everything and is never the name.
        for l in ["favor-box run ubuntu --as-user -- bash", "favor-box run ubuntu --as-user -- python3 -m x", "python3 -m x", "favor-win xbox-game stop A"] {
            assert_eq!(launch_of(&v(l)), Launch::default(), "{l}");
        }
        // The browser or Steam blocked as a whole stops what lives in it.
        assert!(ids("favor-browser --app-id=abc").contains(&"exe:/usr/bin/favor-browser".into()));
        assert!(ids("favor-box run ubuntu --as-user -- steam -applaunch 730").contains(&"box:ubuntu/steam".into()));
        let shell: Vec<String> = ["sh", "-c", "exec flatpak run org.x"].map(String::from).to_vec();
        assert_eq!(launch_of(&shell).ids, ["flatpak:org.x"]);
        let hard: Vec<String> = ["sh", "-c", "cd /x && ./run"].map(String::from).to_vec();
        assert_eq!(launch_of(&hard), Launch::default());
    }

    #[test]
    fn what_the_system_needs_is_not_blocked() {
        for p in ["favor-settings --page trust", "/usr/bin/favor-files /x", "favor-osk", "favor-install", "favor-comp"] {
            assert_eq!(launch_of(&v(p)), Launch::default(), "{p}");
        }
        // A program that only took the name can be.
        assert!(!ids("/home/a/favor-settings").is_empty());
    }

    #[test]
    fn scripts_and_programs_of_the_person_are_files() {
        let d = tempfile::tempdir().unwrap();
        let s = d.path().join("a.py");
        fs::write(&s, "").unwrap();
        assert_eq!(launch_of(&[ "python3".into(), s.to_string_lossy().into()]), Launch { ids: vec![format!("exe:{}", s.display())], files: vec![s.clone()] });
        let l = launch_of(&[s.to_string_lossy().into()]);
        assert_eq!((l.files, l.ids.len() > 0), (vec![s], true));
        assert!(launch_of(&v("/usr/bin/env ls")).files.is_empty());
    }

    #[test]
    fn folders_of_windows_programs() {
        let f = |p: &str| windows_folder(Path::new(&format!("/s/drive_c/{p}")));
        let s = |p: &str| Some(format!("/s/drive_c/{p}"));
        assert_eq!(f("Program Files/Google/Chrome/Application/chrome.exe"), s("program files/google/chrome"));
        assert_eq!(f("users/a/AppData/Local/Discord/app-1.0.9035/Discord.exe"), s("users/a/appdata/local/discord"));
        assert_eq!(f("Program Files/Epic Games/Fall/Fall/Binaries/Win64/x.exe"), s("program files/epic games/fall"));
        assert_eq!(f("Program Files (x86)/Steam/steamapps/common/Dota 2/bin/win64/dota2.exe"), s("program files (x86)/steam/steamapps/common/dota 2"));
        for p in ["windows/system32/notepad.exe", "users/a/Downloads/setup.exe", "Program Files/a.exe", "a.exe"] {
            assert_eq!(f(p), None, "{p}");
        }
        assert_eq!(windows_folder(Path::new("/home/a/game/a.exe")), None);
    }

    #[test]
    fn what_is_open_now() {
        let l = in_a_container(&v("bwrap --bind /var/lib/favoros/boxes/ubuntu/rootfs / --die-with-parent -- /usr/bin/gimp-2.10 a.png")).unwrap();
        assert_eq!(l.ids, ["box:ubuntu/gimp"]);
        // This test is a file outside of the system, and it runs.
        let me = std::env::current_exe().unwrap();
        let now = running();
        assert!(now.files.contains(&trust::real(&me)));
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        trust::block(&store, &Subject::File(me), about(), false).unwrap();
        trust::block(&store, &Subject::App(vec!["flatpak:not.there".into()]), about(), false).unwrap();
        let open: Vec<bool> = trust::decisions(&store).iter().map(|e| is_running(e, &now)).collect();
        assert_eq!(open.iter().filter(|o| **o).count(), 1);
        assert!(!may_block(Path::new("/usr/bin/env")) && !may_block(Path::new("/x/drive_c/Windows/notepad.exe")));
    }

    #[test]
    fn a_blocked_windows_program() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        let put = |p: &str| {
            let p = d.path().join("drive_c/Program Files").join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "").unwrap();
            p
        };
        let block = |ids| trust::block(&store, &Subject::App(ids), about(), false).unwrap();
        let stops = |p: &PathBuf| trust::stop(&store, &[], std::slice::from_ref(p)).is_some();
        let (old, new, remove) = (put("Talk/app-1.0/Talk.exe"), put("Talk/app-1.1/Talk.exe"), put("Talk/unins000.exe"));
        let (word, excel, other) = (put("Office/WINWORD.EXE"), put("Office/EXCEL.EXE"), put("Talker/Talk.exe"));
        block(windows_names(&old, &[word.clone()]));
        assert!(stops(&old) && stops(&new) && !stops(&remove) && !stops(&other) && !stops(&word));
        block(windows_names(&word, &[excel.clone(), old.clone()]));
        assert!(stops(&word) && !stops(&excel));
    }

    fn about() -> About {
        About { name: "x".into(), system: System::Linux, from: None, publisher: String::new(), signature: Signature::Unchecked }
    }

    #[test]
    fn a_blocked_program_whatever_starts_it() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::at(d.path());
        let argv = v("flatpak run org.gimp.GIMP");
        assert!(stopped(&store, &argv).is_none());
        trust::block(&store, &Subject::App(names_of(&argv)), about(), false).unwrap();
        for l in ["flatpak run --command=x org.gimp.GIMP a.png", "favor-box as-user -- flatpak run org.gimp.GIMP", "favor-terminal -e flatpak run org.gimp.GIMP"] {
            assert!(stopped(&store, &v(l)).is_some(), "{l}");
        }
        assert!(stopped(&store, &v("flatpak run org.gimp.GIMP3")).is_none());
        assert!(stopped(&store, &v("favor-win blocked -- flatpak run org.gimp.GIMP")).is_none());
        // A web program alone, then its browser.
        trust::block(&store, &Subject::App(names_of(&v("favor-browser --app-id=abc"))), about(), true).unwrap();
        assert!(stopped(&store, &v("favor-browser --app-id=abc")).is_some() && stopped(&store, &v("favor-browser")).is_none());
        trust::block(&store, &Subject::App(names_of(&v("favor-browser"))), about(), false).unwrap();
        assert!(stopped(&store, &v("favor-browser --app-id=other")).is_some());
        assert!(trust::block(&store, &Subject::App(names_of(&v("favor-settings"))), about(), false).is_err());
    }
}
