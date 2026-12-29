//! The first start of a program that came from elsewhere: who made it and whether it is still what
//! they signed, shown before anything of it runs. Asked when a person opens a file whose origin is
//! not this computer (`favor_fileops::scripts::origin`): Windows programs, AppImage and other
//! Linux programs, shortcuts. What programs start themselves never comes here.
//!
//! `favor-win` often runs as root, so the question is a child of the desktop user
//! (`favor-win ask-first-start`). Both read one open file: the parent opens it, the child checks
//! it, and the Windows layer gets the same one (`WINE_MAIN_EXE_FILE`), not whatever is at the path
//! then.

use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use favor_authenticode::{self as authenticode, Revocation, Trust, Verdict};
use favor_fileops::trust::{self, About, Event, FileId, Origin, Stop, Store, System};
use favor_fileops::remember::{self, What};
use favor_fileops::trust_apps;

use crate::ask_ui::{self, Facts, State};

/// Set for the first process of the program: `<fd>:<nt path>` (Wine patch 0177).
pub const MAIN_EXE: &str = "WINE_MAIN_EXE_FILE";

const START: i32 = 0;
const CANCEL: i32 = 10;
const NO_WINDOW: i32 = 11;
const CHANGED: i32 = 12;
/// The person pressed "Run" in the window just now.
const ASKED: i32 = 13;

/// Whether the program wants to change what belongs to all programs: the folders of programs, the
/// registry of the machine, services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admin {
    No,
    /// Said in the window about the first start, which then answers both.
    Also,
    /// The window is about this alone.
    Only,
}

impl Admin {
    fn word(self) -> &'static str {
        match self {
            Self::No => "no",
            Self::Also => "also",
            Self::Only => "only",
        }
    }

    fn of(word: &str) -> Option<Self> {
        [Self::No, Self::Also, Self::Only].into_iter().find(|a| a.word() == word)
    }
}

/// The file the person agreed to start.
pub struct Program {
    file: File,
    id: FileId,
    path: PathBuf,
    /// The window about it was answered now, not some time before.
    asked: bool,
}

impl Program {
    fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let id = FileId::of(&file.metadata()?);
        Ok(Self { file, id, path: path.to_path_buf(), asked: false })
    }

    /// Neither written to nor replaced since it was checked.
    pub fn same(&self) -> bool {
        self.file.metadata().is_ok_and(|m| FileId::of(&m) == self.id) && fs::metadata(&self.path).is_ok_and(|m| FileId::of(&m) == self.id)
    }

    /// Gives this very file to the Windows layer for `nt_path`.
    pub fn hand_over(&self, cmd: &mut Command, nt_path: &str) {
        let fd = self.file.as_raw_fd();
        cmd.env(MAIN_EXE, format!("{fd}:{nt_path}"));
        inherit(cmd, fd);
    }
}

/// Lets `cmd` keep `fd`, and nothing else this process starts.
fn inherit(cmd: &mut Command, fd: RawFd) {
    // SAFETY: only fcntl between fork and exec, on a descriptor the caller keeps open.
    unsafe {
        cmd.pre_exec(move || if libc::fcntl(fd, libc::F_SETFD, 0) == -1 { Err(io::Error::last_os_error()) } else { Ok(()) });
    }
}

pub enum Answer {
    /// Made or installed here.
    NotAsked,
    Start(Program),
    Cancel,
}

fn has_ext(path: &Path, all: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| all.iter().any(|k| e.eq_ignore_ascii_case(k)))
}

/// A package is unpacked before it can run, so it is asked about before that.
pub fn is_package(path: &Path) -> bool {
    has_ext(path, &["msix", "appx", "msixbundle", "appxbundle"])
}

/// Which file to ask about when `opened` starts `target`, and where it came from. A shortcut from
/// elsewhere may start a program of the system with any arguments: then it is the shortcut.
fn subject(opened: &Path, target: &Path) -> Option<(PathBuf, Origin)> {
    let shortcut = has_ext(opened, &["lnk"]);
    // The Terminal asks about batch files, and .reg and .inf have their own question.
    if !has_ext(target, &["reg", "inf"]) && !(opened == target && has_ext(target, &["bat", "cmd"])) {
        let from = if shortcut && opened != target { trust::asks_behind_shortcut(target) } else { trust::asks(target) };
        if let Some(o) = from.filter(|_| !(shortcut && opened == target)) {
            return Some((target.to_path_buf(), o));
        }
    }
    shortcut.then(|| trust::asks_shortcut(opened)).flatten().map(|o| (opened.to_path_buf(), o))
}

/// Asks about the file `opened` that is going to start `target` (the same, but for shortcuts).
/// `runs` is the command of a shortcut; `admin`: the program wants to change the system.
pub fn ask(opened: &Path, target: &Path, runs: &str, admin: bool) -> Answer {
    match subject(opened, target) {
        Some((path, from)) => {
            let runs = if path == opened && path != target { runs } else { "" };
            question(&path, &from, System::Windows, runs, if admin { Admin::Also } else { Admin::No })
        }
        None => Answer::NotAsked,
    }
}

/// Asks before a program changes the system, unless the window about its first start has just told
/// of it. Without an answer it does not start.
pub fn ask_admin(target: &Path, before: Option<Program>) -> Option<Program> {
    if before.as_ref().is_some_and(|p| p.asked && p.same() && p.path == target) {
        return before;
    }
    match question(target, &favor_fileops::scripts::origin(target), System::Windows, "", Admin::Only) {
        Answer::Start(p) => Some(p),
        _ => None,
    }
}

fn about(path: &Path, from: &Origin, system: System) -> About {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    About { name, system, from: Some(from.clone()), publisher: String::new(), signature: trust::Signature::Unchecked }
}

fn question(path: &Path, from: &Origin, system: System, runs: &str, admin: Admin) -> Answer {
    let store = Store::system();
    for _ in 0..3 {
        let mut program = match Program::open(path) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("favor-win: {}: {e}", path.display());
                return Answer::Cancel;
            }
        };
        let known = if admin == Admin::Only { remember::is_known(&store, What::Admin, &program.id) } else { trust::is_known(&store, &program.id) };
        if known {
            return Answer::Start(program);
        }
        match child(&program, from, system, runs, admin) {
            code @ (START | ASKED) if program.same() => {
                program.asked = code == ASKED;
                return Answer::Start(program);
            }
            // Written to in the meantime: that is another file.
            START | ASKED | CHANGED => continue,
            NO_WINDOW if admin == Admin::Only => {
                eprintln!(
                    "{}",
                    favor_config::tr!(
                        "Программа {0} хочет менять систему, и это нужно разрешить. Откройте её на рабочем столе.",
                        "{0} wants to change the system, which has to be allowed. Open it on the desktop.",
                        "Програма {0} хоче змінювати систему, і це потрібно дозволити. Відкрийте її на робочому столі.",
                        path.display()
                    )
                );
                return Answer::Cancel;
            }
            NO_WINDOW => {
                trust::note(&store, Event::Unasked, &about(path, from, system), path);
                eprintln!(
                    "{}",
                    favor_config::tr!(
                        "Файл {0} ещё не запускался, и нужно подтвердить его запуск. Откройте его на рабочем столе.",
                        "{0} has not run yet and its start has to be confirmed. Open it on the desktop.",
                        "Файл {0} ще не запускався, і потрібно підтвердити його запуск. Відкрийте його на робочому столі.",
                        path.display()
                    )
                );
                return Answer::Cancel;
            }
            _ => return Answer::Cancel,
        }
    }
    trust::note(&store, Event::Changed, &about(path, from, system), path);
    eprintln!("favor-win: {}: changes while it is being checked", path.display());
    Answer::Cancel
}

// ───────────────────────────── Blocked programs ─────────────────────────────

/// The exit code of a start that was blocked, as shells have it for "cannot be run".
pub const BLOCKED: i32 = 126;
/// A launcher that tries again and again gets one window.
const AGAIN: i64 = 10;

fn blocked_text(stop: &Stop) -> String {
    let name = favor_fileops::scripts::visible(&stop.entry.about.name);
    if stop.entry.by == trust::By::Admin {
        favor_config::tr!(
            "Программа «{0}» заблокирована администратором (Настройки → Приложения → Favor Trust).",
            "“{0}” is blocked by the administrator (Settings → Apps → Favor Trust).",
            "Програму «{0}» заблоковано адміністратором (Налаштування → Програми → Favor Trust).",
            name
        )
    } else {
        favor_config::tr!(
            "Программа «{0}» заблокирована вами (Настройки → Приложения → Favor Trust).",
            "You blocked “{0}” (Settings → Apps → Favor Trust).",
            "Програму «{0}» заблоковано вами (Налаштування → Програми → Favor Trust).",
            name
        )
    }
}

/// Writes into the journal and on the terminal. `false` when the same was told a moment ago.
fn tell(store: &Store, stop: &Stop, path: &Path) -> bool {
    eprintln!("{}", blocked_text(stop));
    let last = trust::journal(store).into_iter().rev().find(|l| l.about.name == stop.entry.about.name);
    if last.is_some_and(|l| l.event == Event::Stopped && trust::now() - l.when < AGAIN) {
        return false;
    }
    trust::note_by(store, Event::Stopped, stop.entry.by, &stop.entry.about, path);
    true
}

/// Is a Windows program blocked, opened as `opened` (perhaps a shortcut)? With `window` the
/// person is told in one.
pub fn is_stopped(opened: &Path, target: &Path, window: bool) -> bool {
    let store = Store::system();
    let files = [target.to_path_buf(), opened.to_path_buf()];
    let Some(stop) = trust::stop(&store, &[], &files) else { return false };
    if !window {
        tell(&store, &stop, target);
        return true;
    }
    // As the person: this process may be root.
    let file = files.iter().find(|f| trust::stop(&store, &[], std::slice::from_ref(f)).is_some()).unwrap_or(&files[0]);
    if let Some(argv) = trust_apps::instead(&[file.to_string_lossy().into_owned()]) {
        let _ = Command::new(&argv[0]).args(&argv[1..]).status();
    }
    true
}

/// `favor-win blocked -- COMMAND…`: tells who blocked the program of this command line.
pub fn blocked(argv: &[String]) -> i32 {
    let store = Store::system();
    let Some(stop) = trust_apps::stopped(&store, argv) else { return 1 };
    let file = trust_apps::launch_of(argv).files.into_iter().next().unwrap_or_default();
    if !tell(&store, &stop, &file) || !has_screen() {
        return BLOCKED;
    }
    let document = argv.iter().skip(1).rev().find_map(|a| {
        let p = favor_fileops::xbel::file_uri_to_path(a).unwrap_or_else(|| PathBuf::from(a));
        (p.is_absolute() && p.is_file() && p != file).then_some(p)
    });
    let other = document.and_then(|d| Some((other_program(&store, &d)?, d)));
    match ask_ui::blocked(&stop, other.as_ref().map(|(a, _)| a.name.as_str())) {
        Some(ask_ui::After::Trust) => {
            let _ = Command::new("favor-settings").args(["--page", "trust"]).stdin(Stdio::null()).spawn();
        }
        Some(ask_ui::After::Other) => {
            if let Some((app, d)) = &other {
                if let Err(e) = favor_fileops::apps::launch_with_app(app, d) {
                    eprintln!("favor-win: {e}");
                }
            }
        }
        _ => {}
    }
    BLOCKED
}

fn has_screen() -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY"].iter().any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()))
}

/// Another program for a document whose own one is blocked.
fn other_program(store: &Store, document: &Path) -> Option<favor_fileops::apps::AppEntry> {
    use favor_fileops::apps;
    let mime = apps::mime_for_path(document, favor_fileops::fsops::kind_of(document, false));
    let (first, rest) = apps::apps_for_mime(&apps::default_desktop_dirs(), &apps::default_mimeapps_path(), &mime, favor_config::i18n::lang());
    first.into_iter().chain(rest).filter(|a| a.desktop_id != "favor-open.desktop").find(|a| {
        let argv = apps::expand_exec(&a.exec, document).map(|(p, rest)| std::iter::once(p).chain(rest).collect::<Vec<_>>());
        argv.is_some_and(|v| trust_apps::stopped(store, &v).is_none())
    })
}

/// Seconds the check may stand still.
const ANSWER_IN: u32 = 10;

/// The check never stands in the way: when it hangs, the alarm ends this process, and who asked
/// starts the program. Called before anything else is read.
pub fn limit_the_check(args: &[String]) {
    if !matches!(args.get(1).map(String::as_str), Some("may-run" | "may-start")) {
        return;
    }
    // SAFETY: plain calls; the mask may come from a program that blocked the signal.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGALRM);
        libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
        libc::signal(libc::SIGALRM, libc::SIG_DFL);
    }
    trust::limit_standstill(ANSWER_IN);
}

/// `favor-win may-start -- COMMAND…`, for scripts: 126 when the program is blocked, after the
/// window about it. Any other end, a crash too, means that it starts.
pub fn may_start(argv: &[String]) -> i32 {
    let Some(v) = trust_apps::instead(argv) else { return 0 };
    // The person reads the window as long as they like.
    trust::limit_standstill(0);
    let _ = Command::new(&v[0]).args(&v[1..]).status();
    BLOCKED
}

/// `favor-win start -- COMMAND…`: starts it unless it is blocked. The check runs apart.
pub fn start(argv: &[String]) -> i32 {
    use std::os::unix::process::CommandExt;
    let Some(first) = argv.first() else { return 1 };
    let me = std::env::current_exe().unwrap_or_else(|_| "favor-win".into());
    if Command::new(me).args(["may-start", "--"]).args(argv).status().is_ok_and(|s| s.code() == Some(BLOCKED)) {
        return BLOCKED;
    }
    let e = Command::new(first).args(&argv[1..]).exec();
    eprintln!("{first}: {e}");
    127
}

/// `favor-win may-run FILE`: the Windows layer asks before every new process while something is
/// blocked. The answer does not wait for the window.
pub fn may_run(file: &Path) -> i32 {
    use std::os::unix::process::CommandExt;
    let store = Store::system();
    if trust::stop(&store, &[], &[file.to_path_buf()]).is_none() {
        return 0;
    }
    if let Some(argv) = trust_apps::instead(&[file.to_string_lossy().into_owned()]) {
        let _ = Command::new(&argv[0]).args(&argv[1..]).process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }
    BLOCKED
}

/// `favor-win open-file`: a Linux program or a shortcut from Files, the desktop or the search.
/// `choice` is the graphics card picked for this start, or "as administrator".
pub fn open_linux(path: &Path, choice: &str) -> i32 {
    use favor_fileops::apps;
    let start = || -> io::Result<()> {
        if apps::is_desktop_shortcut(path) {
            apps::start_desktop_shortcut(path)
        } else if choice == apps::AS_ADMIN {
            apps::start_as_admin(path)
        } else if let Some(watch) = apps::start_linux_program(path)? {
            // It offers missing libraries when the program ends without them.
            let _ = watch.join();
            Ok(())
        } else {
            Ok(())
        }
    };
    if let Some(v) = trust_apps::instead(&[path.to_string_lossy().into_owned()]) {
        return Command::new(&v[0]).args(&v[1..]).status().ok().and_then(|s| s.code()).unwrap_or(BLOCKED);
    }
    let checked = match apps::first_start_subject(path) {
        None => None,
        Some((file, from)) => {
            let shortcut = file == path && apps::is_desktop_shortcut(path);
            let runs = if shortcut { apps::parse_desktop_shortcut(path, "en").map(|s| s.exec).unwrap_or_default() } else { String::new() };
            match question(&file, &from, System::Linux, &runs, Admin::No) {
                Answer::Start(p) => Some(p),
                Answer::NotAsked => None,
                Answer::Cancel => return 1,
            }
        }
    };
    if checked.as_ref().is_some_and(|p| !p.same()) {
        eprintln!("{}", changed_text(path));
        return 1;
    }
    let done = if choice.is_empty() || choice == apps::AS_ADMIN { start() } else { apps::with_gpu_choice(choice, start) };
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("favor-win: {}: {e}", path.display());
            1
        }
    }
}

pub fn changed_text(path: &Path) -> String {
    favor_config::tr!(
        "Файл {0} изменился после проверки и не запущен.",
        "{0} has changed since it was checked and was not started.",
        "Файл {0} змінився після перевірки, його не запущено.",
        path.display()
    )
}

fn child(program: &Program, from: &Origin, system: System, runs: &str, admin: Admin) -> i32 {
    let (Ok(from), Ok(system)) = (serde_json::to_string(from), serde_json::to_string(&system)) else { return CANCEL };
    let Ok(me) = std::env::current_exe() else { return NO_WINDOW };
    // SAFETY: getuid is always safe.
    let mut cmd = if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && crate::fixer::session_user_exists() {
        let mut c = Command::new("/usr/bin/favor-box");
        c.args(["as-user", "--"]).arg(me);
        c
    } else {
        Command::new(me)
    };
    let fd = program.file.as_raw_fd();
    cmd.arg("ask-first-start").arg(format!("--fd={fd}"));
    cmd.arg(joined("--path=", program.path.as_os_str())).arg(format!("--from={from}")).arg(format!("--system={system}")).arg(format!("--runs={runs}")).arg(format!("--admin={}", admin.word()));
    inherit(&mut cmd, fd);
    cmd.stdin(Stdio::null()).stdout(Stdio::null());
    cmd.status().ok().and_then(|s| s.code()).unwrap_or(NO_WINDOW)
}

fn joined(option: &str, value: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut s = std::ffi::OsString::from(option);
    s.push(value);
    s
}

// ───────────────────────────── The child of the desktop user ─────────────────────────────

/// News of the check for the window.
pub(crate) enum News {
    /// Bytes read so far.
    Read(u64),
    /// SHA-256 and what the signature says; `None` for kinds of files without a check.
    Checked(io::Result<(String, Option<Verdict>)>),
    Revocation(Revocation),
}

/// `favor-win ask-first-start`: the exit code is the answer.
pub fn answer(fd: RawFd, path: &Path, from: &str, system: &str, runs: &str, admin: &str) -> i32 {
    let (Ok(from), Ok(system), Some(admin)) = (serde_json::from_str::<Origin>(from), serde_json::from_str::<System>(system), Admin::of(admin)) else { return CANCEL };
    if fd < 3 {
        return CANCEL;
    }
    // SAFETY: the parent passed this descriptor to us alone; fcntl fails if there is none.
    let file = unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
            return CANCEL;
        }
        File::from_raw_fd(fd)
    };
    let Ok(meta) = file.metadata() else { return CANCEL };
    let id = FileId::of(&meta);
    let store = Store::system();
    let only = admin == Admin::Only;
    if !only && trust::is_known(&store, &id) {
        return START;
    }
    let allowed = move |store: &Store, hash: &str| if only { remember::has(store, What::Admin, hash) } else { trust::is_allowed(store, hash) };
    let Ok(copy) = file.try_clone() else { return CANCEL };
    let news = start_check(copy, is_package(path), Trust::system());
    // A small file is checked before a window could open, and one allowed under another name or on
    // another disk needs none.
    let first = first_news(&news);
    let unchanged = || file.metadata().is_ok_and(|m| FileId::of(&m) == id);
    let again = |hash: &str| {
        if !unchanged() {
            return CHANGED;
        }
        let kept = if only { remember::keep(&store, What::Admin, path, hash, id) } else { trust::seen_again(&store, hash, id) };
        if let Err(e) = kept {
            eprintln!("favor-win: {e}");
        }
        START
    };
    if let Some(Ok((hash, _))) = &first {
        if allowed(&store, hash) {
            return again(hash);
        }
    }
    let mut about = about(path, &from, system);
    let visible = favor_fileops::scripts::visible;
    let facts = Facts {
        name: visible(&about.name),
        size: meta.len(),
        from,
        runs: visible(runs),
        installer: has_ext(path, &["msi"]) || is_package(path),
        blocked_before: !only && trust::blocked_before(&store, path),
        admin,
    };
    let known = store.clone();
    let answer = ask_ui::show(facts, State::from_first(first), news, Box::new(move |hash| allowed(&known, hash)));
    let Some(answer) = answer else { return NO_WINDOW };
    if let ask_ui::Answer::Known(hash) = &answer {
        return again(hash);
    }
    if only {
        // Here the third button is "Always allow".
        return match answer {
            ask_ui::Answer::Run { .. } | ask_ui::Answer::Always(_) if !unchanged() => CHANGED,
            ask_ui::Answer::Run { .. } => ASKED,
            ask_ui::Answer::Always(hash) => {
                if let Err(e) = remember::keep(&store, What::Admin, path, &hash, id) {
                    eprintln!("favor-win: {e}");
                }
                ASKED
            }
            _ => CANCEL,
        };
    }
    let block = matches!(answer, ask_ui::Answer::Block { .. });
    let (hash, signature, publisher) = match answer {
        ask_ui::Answer::Run { hash, signature, publisher } => (Some(hash), signature, publisher),
        ask_ui::Answer::No { signature, publisher } | ask_ui::Answer::Block { signature, publisher } => (None, signature, publisher),
        ask_ui::Answer::Known(_) | ask_ui::Answer::Always(_) => return CANCEL,
    };
    about.signature = signature;
    about.publisher = publisher;
    trust::note(&store, Event::Asked, &about, path);
    match hash {
        None if block => {
            if let Err(e) = trust::block(&store, &trust::Subject::File(path.to_path_buf()), about, false) {
                eprintln!("favor-win: {e}");
            }
            CANCEL
        }
        None => {
            trust::note(&store, Event::Refused, &about, path);
            CANCEL
        }
        Some(_) if !unchanged() => CHANGED,
        Some(hash) => {
            if let Err(e) = trust::allow(&store, path, &hash, id, about) {
                eprintln!("favor-win: {e}");
            }
            ASKED
        }
    }
}

type Checked = io::Result<(String, Option<Verdict>)>;

fn first_news(news: &Receiver<News>) -> Option<Checked> {
    let end = Instant::now() + Duration::from_millis(300);
    while let Ok(n) = news.recv_timeout(end.saturating_duration_since(Instant::now())) {
        if let News::Checked(r) = n {
            return Some(r);
        }
    }
    None
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Reads and checks the file, then asks the network whether the certificates are revoked.
pub(crate) fn start_check(file: File, package: bool, trust: Trust) -> Receiver<News> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let progress = tx.clone();
        let r = authenticode::check(&file, &trust, now(), &mut |n| progress.send(News::Read(n)).is_ok());
        let signed = match &r {
            Ok(r) if !package => match &r.verdict {
                Verdict::Signed(s) if s.problem.is_none() => Some(s.clone()),
                _ => None,
            },
            _ => None,
        };
        // The signature of a package is of another kind, which is not checked here yet.
        if tx.send(News::Checked(r.map(|r| (r.sha256, (!package).then_some(r.verdict))))).is_err() {
            return;
        }
        if let Some(s) = signed {
            let _ = tx.send(News::Revocation(s.revocation(&trust, now(), &mut fetch_list)));
        }
    });
    rx
}

/// A list of revoked certificates from its authority, kept until it is out of date or a day old.
/// The authority sees a request for its list, nothing about the file.
fn fetch_list(url: &str) -> Option<Vec<u8>> {
    use std::hash::{Hash, Hasher};
    const LARGEST: u64 = 32 << 20;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    let dir = favor_config::user_home().join(".cache/favoros/revocation");
    let kept = dir.join(format!("{:016x}.crl", h.finish()));
    let old = fs::read(&kept).ok().filter(|l| authenticode::list_good_until(l).is_some_and(|t| t > now()));
    let fresh = fs::metadata(&kept).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e < Duration::from_secs(86_400)));
    if old.is_some() && fresh {
        return old;
    }
    let out = Command::new("curl")
        .args(["-fsSL", "--proto", "=http,https", "--proto-redir", "=http,https", "--connect-timeout", "4", "--max-time", "12"])
        .args(["--max-filesize", &LARGEST.to_string(), "--"])
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success() && !o.stdout.is_empty() && o.stdout.len() as u64 <= LARGEST);
    let Some(out) = out else { return old };
    if authenticode::list_good_until(&out.stdout).is_some_and(|t| t > now()) && fs::create_dir_all(&dir).is_ok() {
        let new = kept.with_extension(format!("new-{}", std::process::id()));
        let _ = fs::write(&new, &out.stdout).and_then(|()| fs::rename(&new, &kept));
    }
    Some(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(p: &Path, site: &str) {
        let (p, v) = (std::ffi::CString::new(p.to_str().unwrap()).unwrap(), format!("https://{site}/x"));
        // SAFETY: valid C strings and a buffer of the length given.
        let r = unsafe { libc::setxattr(p.as_ptr(), c"user.xdg.origin.url".as_ptr(), v.as_ptr().cast(), v.len(), 0) };
        assert_eq!(r, 0, "the folder of the test keeps no attributes");
    }

    fn folder() -> tempfile::TempDir {
        // /tmp may be of a kind without attributes.
        tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
    }

    #[test]
    fn asks_about_downloads_only() {
        let d = folder();
        let put = |n: &str, site: &str| {
            let p = d.path().join(n);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, n).unwrap();
            if !site.is_empty() {
                mark(&p, site);
            }
            p
        };
        let (own, exe, msi) = (put("own.exe", ""), put("a.exe", "a.com"), put("b.MSI", "b.com"));
        let net = |s: &str| Origin::Internet(s.into());
        fs::set_permissions(&own, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(matches!(ask(&own, &own, "", false), Answer::NotAsked));
        assert_eq!(subject(&exe, &exe), Some((exe.clone(), net("a.com"))));
        assert_eq!(subject(&msi, &msi), Some((msi, net("b.com"))));
        // Nobody knows where it is from: asked too, but not behind a shortcut of an installer.
        let lost = put("lost.exe", "");
        assert_eq!(subject(&lost, &lost), Some((lost.clone(), Origin::Unknown)));
        // A shortcut of one's own to a downloaded program, and one from the internet to anything.
        let (lnk, bad) = (put("Desktop/own.lnk", ""), put("bad.lnk", "c.com"));
        assert_eq!(subject(&lnk, &exe), Some((exe, net("a.com"))));
        assert_eq!(subject(&bad, &own), Some((bad.clone(), net("c.com"))));
        assert_eq!(subject(&lnk, &own), None);
        assert_eq!(subject(&lnk, &lost), None);
        // One that lies in Downloads without a mark is not from an installer.
        let odd = put("odd.lnk", "");
        assert_eq!(subject(&odd, &own), Some((odd.clone(), Origin::Unknown)));
        // The Terminal and the windows of these files ask themselves.
        for n in ["s.bat", "k.reg", "d.inf"] {
            let p = put(n, "d.com");
            assert_eq!(subject(&p, &p), None, "{n}");
        }
    }

    #[test]
    fn a_swapped_file_is_noticed() {
        let d = folder();
        let (exe, new) = (d.path().join("a.exe"), d.path().join("new"));
        fs::write(&exe, "one").unwrap();
        fs::write(&new, "two").unwrap();
        let p = Program::open(&exe).unwrap();
        assert!(p.same());
        fs::rename(&new, &exe).unwrap();
        assert!(!p.same());
        // The one that was checked is what gets handed over.
        let mut c = Command::new("sh");
        c.args(["-c", "cat /proc/self/fd/${WINE_MAIN_EXE_FILE%%:*}; printf ' %s\\n' \"${WINE_MAIN_EXE_FILE#*:}\""]);
        p.hand_over(&mut c, r"\??\C:\a.exe");
        assert_eq!(String::from_utf8(c.output().unwrap().stdout).unwrap(), "one \\??\\C:\\a.exe\n");

        let p = Program::open(&exe).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&exe, "six").unwrap();
        assert!(!p.same());
    }

    #[test]
    fn check_tells_all() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../favor-authenticode/tests/data");
        let news = |n: &str, package| -> Vec<News> { start_check(File::open(data.join(n)).unwrap(), package, Trust::from_certs([].into_iter())).into_iter().collect() };
        let last = |v: Vec<News>| match v.into_iter().last() {
            Some(News::Checked(Ok((h, v)))) => (h.len(), v),
            _ => panic!("no answer"),
        };
        assert!(matches!(last(news("plain.exe", false)), (64, Some(Verdict::Unsigned))));
        // Not signed by anyone this trust knows: nothing is fetched for it.
        assert!(matches!(last(news("good.exe", false)), (64, Some(Verdict::Signed(_)))));
        assert!(matches!(last(news("plain.exe", true)), (64, None)));
        assert!(fetch_list("file:///etc/passwd").is_none() && fetch_list("ldap://x").is_none());
    }
}
