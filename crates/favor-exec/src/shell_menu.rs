//! `favor-win shell-menu`: what Windows programs add to the menu of files (7-Zip, WinRAR, editors).
//! The commands from the registry are read by `favor_fileops::winmenu`; here the shell extensions
//! are asked, by a small program inside the Windows layer, and the chosen entry is carried out.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use favor_fileops::trust::{self, Store};
use favor_fileops::winmenu::{self, clean_label, Handler, Item, On, Picture, Registry};
use favor_sysroot::WinSysroot;

use crate::autorun_sync::{expand_windows_vars, split_windows_args, split_windows_command};
use crate::planner::{convert_user_arg, find_runtime_binary};

pub const HELPER: &str = "/usr/lib/favoros/favor-shellmenu.exe";
/// The first answer may have to wait for the start of the Windows layer.
const ANSWER_IN: Duration = Duration::from_secs(20);
/// Extensions that crash are left out one by one; after so many the rest is not asked.
const TRIES: usize = 6;

/// This command again as the desktop user when it runs as root: programs of the person, their
/// files and their registry are never touched by root.
pub fn as_person() -> Option<i32> {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } != 0 || !Path::new("/usr/bin/favor-box").exists() || !crate::fixer::session_user_exists() {
        return None;
    }
    let me = std::env::current_exe().ok()?;
    let s = Command::new("/usr/bin/favor-box").args(["as-user", "--"]).arg(me).args(std::env::args_os().skip(1)).status();
    Some(s.ok().and_then(|s| s.code()).unwrap_or(1))
}

struct Layer {
    runtime: PathBuf,
    prefix: PathBuf,
    helper: PathBuf,
}

impl Layer {
    fn of(sysroot: &WinSysroot) -> Option<Self> {
        let helper = PathBuf::from(HELPER);
        helper.exists().then_some(())?;
        Some(Self { runtime: find_runtime_binary(sysroot)?, prefix: sysroot.wine_prefix(), helper })
    }

    fn command(&self, mode: &str) -> Command {
        let mut c = crate::serial_bridge::wine(&self.runtime, &self.prefix);
        c.arg(&self.helper).arg(mode);
        c
    }
}

/// The registry as it is now, of the machine and of the user, in the format of `system.reg`: the
/// layer writes its files only twice a minute. `None`: no helper, or it was not finished.
pub fn live_registry(sysroot: &WinSysroot) -> Option<(String, String)> {
    let out = Layer::of(sysroot)?.command("registry").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8(out.stdout).ok().filter(|_| out.status.success())?;
    let (machine, user) = text.strip_suffix("\nEND\n")?.split_once("\nHKCU\n")?;
    Some((machine.to_string(), user.to_string()))
}

fn request(sysroot: &WinSysroot, paths: &[PathBuf], on: On, handlers: &[Handler], extra: &str) -> Option<String> {
    let mut r = String::from(if on == On::Background { "B\n" } else { "I\n" });
    for h in handlers {
        r.push_str(&format!("H {}\n", h.clsid));
    }
    r.push_str(extra);
    for p in paths {
        // Wine reads Unix names as UTF-8 and has no name for others.
        let name = convert_user_arg(sysroot, p.to_str()?);
        if name.contains(['\n', '\r']) {
            return None;
        }
        r.push_str(&format!("F {name}\n"));
    }
    Some(r)
}

/// Runs the helper; what it had printed until the end, a crash or the limit.
fn ask(mut c: Command, request: &str, limit: Duration) -> Option<String> {
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let (mut stdin, mut stdout) = (child.stdin.take()?, child.stdout.take()?);
    let text = request.to_string();
    std::thread::spawn(move || {
        let _ = stdin.write_all(text.as_bytes());
    });
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0; 8192];
        while let Ok(n @ 1..) = stdout.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let end = std::time::Instant::now() + limit;
    let mut out = Vec::new();
    while let Ok(b) = rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
        out.extend(b);
    }
    let _ = child.kill();
    let _ = child.wait();
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn picture(s: &str) -> Option<Picture> {
    let (size, hex) = s.split_once(':')?;
    let (w, h) = size.split_once('x')?;
    let (width, height) = (w.parse().ok()?, h.parse().ok()?);
    let digits = hex.as_bytes();
    let rgba: Vec<u8> = digits.chunks_exact(2).map(|p| std::str::from_utf8(p).ok().and_then(|p| u8::from_str_radix(p, 16).ok())).collect::<Option<_>>()?;
    (width <= 48 && height <= 48 && rgba.len() == (width * height * 4) as usize).then_some(Picture { width, height, rgba })
}

/// No line at the ends, none after another, nothing without a text.
fn tidy(items: Vec<Item>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    for i in items {
        let skip = if i.is_line() { out.last().is_none_or(Item::is_line) } else { i.label.is_empty() };
        if !skip {
            out.push(i);
        }
    }
    while out.last().is_some_and(Item::is_line) {
        out.pop();
    }
    out
}

/// What the helper printed: the entries, and the extension it did not get through, if any.
fn read_answer(text: &str) -> (Vec<Item>, Option<String>) {
    /// Lines of one extension, the depth of each first.
    fn tree(lines: &mut std::iter::Peekable<std::vec::IntoIter<(usize, Item)>>, depth: usize) -> Vec<Item> {
        let mut out: Vec<Item> = Vec::new();
        while let Some((d, item)) = lines.next_if(|(d, _)| *d >= depth) {
            if d > depth {
                continue;
            }
            let mut item = item;
            if lines.peek().is_some_and(|(n, _)| *n > depth) {
                item.sub = tree(lines, depth + 1);
            }
            out.push(item);
        }
        tidy(out)
    }
    let (mut out, mut open) = (Vec::new(), None::<(String, Vec<(usize, Item)>, Vec<String>)>);
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match (f[0], open.as_mut()) {
            ("H", _) if f.len() == 2 => open = Some((f[1].to_string(), Vec::new(), Vec::new())),
            ("E", Some((clsid, lines, path))) if f.len() >= 5 => {
                let Ok(depth) = f[1].parse::<usize>() else { continue };
                path.truncate(depth);
                path.push(f[2].to_string());
                let has = |c| f[3].contains(c);
                let raw = f[4];
                let line = has('l');
                lines.push((
                    depth,
                    Item {
                        id: if line { String::new() } else { format!("ext:{clsid}|{}|{raw}", path.join("/")) },
                        label: if line { String::new() } else { clean_label(raw) },
                        enabled: !has('g') && !line,
                        checked: has('c'),
                        picture: f.get(5).and_then(|p| picture(p)),
                        sub: Vec::new(),
                    },
                ));
            }
            ("D", Some(_)) => {
                if let Some((_, lines, _)) = open.take() {
                    out.extend(tree(&mut lines.into_iter().peekable(), 0));
                }
            }
            _ => {}
        }
    }
    (tidy(out), open.map(|(c, ..)| c))
}

/// Extensions of programs that are not blocked in Favor Trust.
fn allowed(sysroot: &WinSysroot, handlers: Vec<Handler>) -> Vec<Handler> {
    let store = Store::system();
    handlers
        .into_iter()
        .filter(|h| {
            let path = sysroot.win_to_linux(&expand_windows_vars(&h.library, &account(sysroot)));
            path.is_ok_and(|p| p.is_file() && trust::stop(&store, &[], &[p]).is_none())
        })
        .collect()
}

fn account(sysroot: &WinSysroot) -> String {
    favor_config::session_account().map(|(_, _, _, h)| h).and_then(|h| Path::new(&h).file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| sysroot.user_name().to_string())
}

/// The entries of all shell extensions for these files.
pub fn list(sysroot: &WinSysroot, paths: &[PathBuf], on: On) -> Vec<Item> {
    let Some(layer) = Layer::of(sysroot) else { return Vec::new() };
    list_with(&layer, sysroot, paths, on)
}

fn list_with(layer: &Layer, sysroot: &WinSysroot, paths: &[PathBuf], on: On) -> Vec<Item> {
    let mut left = allowed(sysroot, Registry::of(sysroot).handlers(paths, on));
    let mut out = Vec::new();
    for _ in 0..TRIES {
        if left.is_empty() {
            break;
        }
        let Some(r) = request(sysroot, paths, on, &left, "") else { break };
        let Some(text) = ask(layer.command("list"), &r, ANSWER_IN) else { break };
        let (items, bad) = read_answer(&text);
        out.extend(items);
        // The ones after the bad one were not asked yet.
        let Some(at) = bad.and_then(|b| left.iter().position(|h| h.clsid == b)) else { break };
        eprintln!("favor-win: {}: the shell extension did not answer", left[at].library);
        left.drain(..=at);
    }
    out
}

/// What an entry starts.
#[derive(Debug, PartialEq, Eq)]
enum Start {
    /// `favor-win run -- …` for each file.
    Programs(Vec<Vec<String>>),
    /// An entry of a shell extension: its id, the place in the menu, the text.
    Extension(String, String, String),
}

fn plan(sysroot: &WinSysroot, id: &str, paths: &[PathBuf], on: On) -> Option<Start> {
    let r = Registry::of(sysroot);
    if let Some(ext) = id.strip_prefix("ext:") {
        let mut p = ext.splitn(3, '|');
        let (clsid, path, label) = (p.next()?, p.next()?, p.next()?);
        let known = allowed(sysroot, r.handlers(paths, on)).iter().any(|h| h.clsid == clsid);
        let plain = path.chars().all(|c| c.is_ascii_digit() || c == '/') && !label.contains(['\n', '\r', '\t']);
        return (known && plain).then(|| Start::Extension(clsid.into(), path.into(), label.into()));
    }
    let command = expand_windows_vars(&r.command_for(id, paths, on)?, &account(sysroot));
    let (program, rest) = split_windows_command(&command)?;
    let program = if program.contains(['\\', '/']) {
        program
    } else {
        let name = if program.to_lowercase().ends_with(".exe") { program } else { format!("{program}.exe") };
        format!("C:\\windows\\system32\\{name}")
    };
    let mut words = vec![program];
    words.extend(split_windows_args(&rest));
    let each = |p: &PathBuf| {
        let file = convert_user_arg(sysroot, p.to_str()?);
        let folder = if on == On::Background { file.clone() } else { convert_user_arg(sysroot, p.parent()?.to_str()?) };
        Some(winmenu::fill(&words, &file, &folder))
    };
    paths.iter().map(each).collect::<Option<_>>().map(Start::Programs)
}

/// Carries out the entry `id`, if it is offered for these files; an exit code.
pub fn run(sysroot: &WinSysroot, id: &str, paths: &[PathBuf], on: On) -> i32 {
    match plan(sysroot, id, paths, on) {
        Some(Start::Programs(all)) => {
            let Ok(me) = std::env::current_exe() else { return 1 };
            // The usual start: with the questions of Favor Trust and the settings of the program.
            let started: Vec<_> = all
                .iter()
                .filter_map(|argv| {
                    let mut c = Command::new(&me);
                    c.arg("--root").arg(sysroot.root_dir()).arg("run").arg("--").args(argv);
                    c.stdin(Stdio::null()).spawn().map_err(|e| eprintln!("favor-win: {e}")).ok()
                })
                .collect();
            let ok = started.len() == all.len();
            let codes: Vec<bool> = started.into_iter().map(|mut c| c.wait().is_ok_and(|s| s.success())).collect();
            i32::from(!ok || codes.contains(&false))
        }
        Some(Start::Extension(clsid, path, label)) => match Layer::of(sysroot) {
            Some(layer) => run_extension(&layer, sysroot, (&clsid, &path, &label), paths, on),
            None => 1,
        },
        None => {
            eprintln!("favor-win: no such entry for these files");
            2
        }
    }
}

fn run_extension(layer: &Layer, sysroot: &WinSysroot, (clsid, path, label): (&str, &str, &str), paths: &[PathBuf], on: On) -> i32 {
    let h = [Handler { clsid: clsid.into(), library: String::new() }];
    let Some(r) = request(sysroot, paths, on, &h, &format!("R {clsid}\t{path}\t{label}\n")) else { return 1 };
    let Ok(mut child) = layer.command("run").stdin(Stdio::piped()).stdout(Stdio::null()).spawn() else { return 1 };
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(r.as_bytes());
    }
    // Its windows may stay open for as long as the person likes.
    child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "{5A1F0E52-7C0B-4E1B-9B0E-FA70F05E57E1}";

    #[test]
    fn the_menu_of_an_extension() {
        let text = format!(
            "H\t{ID}\nE\t0\t0\tl\t\nE\t0\t1\tm\tTest-&Zip\t1x1:0080ffff\nE\t1\t0\t\tAdd…\nE\t1\t1\tc\tCompress to \"a.zip\"\nE\t1\t2\tl\t\nE\t0\t2\tl\t\nE\t0\t3\tl\t\nE\t0\t4\tg\tNot now\nD\t{ID}\nH\t{{x}}\nE\t0\t0\t\tlost\n"
        );
        let (items, bad) = read_answer(&text);
        assert_eq!(bad.as_deref(), Some("{x}"));
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["Test-Zip", "", "Not now"]);
        assert_eq!(items[0].picture.as_ref().unwrap().rgba, [0, 128, 255, 255]);
        let sub = &items[0].sub;
        assert_eq!(sub.len(), 2);
        assert_eq!(sub[1].id, format!("ext:{ID}|1/1|Compress to \"a.zip\""));
        assert!(sub[1].checked && !items[2].enabled);
        assert!(picture("16x16:00").is_none() && picture("1x1:zz000000").is_none());
    }

    fn drive() -> (tempfile::TempDir, WinSysroot) {
        let d = tempfile::tempdir().unwrap();
        let s = WinSysroot::new(d.path().join("favoros"), "User");
        s.initialize().unwrap();
        s.ensure_wine_prefix().unwrap();
        std::fs::create_dir_all(s.drive_c().join("Program Files/TestZip")).unwrap();
        std::fs::write(s.drive_c().join("Program Files/TestZip/shellext.dll"), "MZ").unwrap();
        std::fs::write(s.drive_c().join("a b.txt"), "x").unwrap();
        let reg = format!(
            r#"
[Software\\Classes\\*\\shell\\Edit with Pad\\command] 1
@=str(2):"\"%ProgramFiles%\\TestZip\\pad.exe\" \"%1\""

[Software\\Classes\\*\\shellex\\ContextMenuHandlers\\TestZip] 1
@="{ID}"

[Software\\Classes\\*\\shellex\\ContextMenuHandlers\\Gone] 1
@="{{00000000-0000-0000-0000-000000000009}}"

[Software\\Classes\\CLSID\\{ID}\\InprocServer32] 1
@="C:\\Program Files\\TestZip\\shellext.dll"

[Software\\Classes\\CLSID\\{{00000000-0000-0000-0000-000000000009}}\\InprocServer32] 1
@="C:\\Program Files\\Gone\\gone.dll"
"#
        );
        std::fs::write(s.wine_prefix().join("system.reg"), reg).unwrap();
        (d, s)
    }

    #[test]
    fn only_what_is_offered_starts() {
        let (_d, s) = drive();
        let files = [s.drive_c().join("a b.txt")];
        let id = "verb:software\\classes\\*\\shell\\edit with pad";
        let argv = vec!["C:\\Program Files\\TestZip\\pad.exe".to_string(), "C:\\a b.txt".to_string()];
        assert_eq!(plan(&s, id, &files, On::Items), Some(Start::Programs(vec![argv])));
        assert_eq!(plan(&s, "verb:software\\classes\\*\\shell\\other", &files, On::Items), None);
        let ext = |c: &str| format!("ext:{c}|0/1|Add & go");
        assert_eq!(plan(&s, &ext(ID), &files, On::Items), Some(Start::Extension(ID.into(), "0/1".into(), "Add & go".into())));
        // Its library is not there any more; another one is not registered for files at all.
        assert_eq!(plan(&s, &ext("{00000000-0000-0000-0000-000000000009}"), &files, On::Items), None);
        assert_eq!(plan(&s, &ext(ID), &files, On::Background), None);
        assert_eq!(plan(&s, &format!("ext:{ID}|0;1|x"), &files, On::Items), None);
    }

    /// With FAVOR_TEST_WINE=<bin/wine>, FAVOR_TEST_PREFIX=<prefix> (TestZip registered there) and
    /// FAVOR_TEST_HELPER=<favor-shellmenu.exe>.
    #[test]
    fn asks_a_real_extension() {
        let v = |n: &str| std::env::var_os(n).map(PathBuf::from);
        let (Some(runtime), Some(prefix), Some(helper)) = (v("FAVOR_TEST_WINE"), v("FAVOR_TEST_PREFIX"), v("FAVOR_TEST_HELPER")) else { return };
        let layer = Layer { runtime, prefix, helper };
        let (_d, s) = drive();
        let files = [s.drive_c().join("a b.txt")];
        let items = list_with(&layer, &s, &files, On::Items);
        assert_eq!(items[0].label, "Test-Zip");
        let zip = items[0].sub.iter().find(|i| i.label.contains("a b.txt.zip")).unwrap();
        let Some(Start::Extension(c, p, l)) = plan(&s, &zip.id, &files, On::Items) else { panic!() };
        assert_eq!(run_extension(&layer, &s, (&c, &p, &l), &files, On::Items), 0);
        assert_eq!(run_extension(&layer, &s, (&c, &p, "Something else"), &files, On::Items), 2);
        std::env::set_var("FAVOR_SELFTEST_CRASH", "1");
        assert!(list_with(&layer, &s, &files, On::Items).is_empty());
    }
}
