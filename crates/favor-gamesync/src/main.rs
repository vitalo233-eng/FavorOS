//! Xbox game dialogs for Wine (Windows.Gaming.XboxLive.Storage, Xbox Live sign-in):
//!
//! * `favor-gamesync account --game G --gamertag T --xuid X` — who is playing: the signed-in
//!   account and the other accounts saved on this computer, plus "Add account" (Microsoft
//!   sign-in through `xodus-cli login`). Prints `continue` (same account) or `switched` (the
//!   keyring now holds another account; xodus-service follows it). With one saved account there
//!   is nothing to choose: `continue` without a window (accounts are added in the Game Bar and
//!   the Xbox app). A game's launcher and the game itself share one answer.
//! * `favor-gamesync sync --game G` — "syncing saved data" card; closes when stdin closes,
//!   after at least 3 seconds.
//! * `favor-gamesync conflict --game G --local FILETIME --cloud FILETIME` — prints `local` or
//!   `cloud`.
//! * `favor-gamesync offline --game G [--detail TEXT]` — prints `retry` or `offline`.
//!
//! Exit code 0 with the choice on stdout; 1 when closed without a choice.

use slint::ComponentHandle;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

slint::include_modules!();

#[derive(Default)]
struct Opts {
    mode: String,
    game: String,
    gamertag: String,
    xuid: String,
    local: i64,
    cloud: i64,
    detail: String,
}

/// Accounts saved on this computer: a copy of the xodus keyring per account
/// (`~/.local/share/favoros/xbox-accounts/<xuid>.ron`) and `accounts.tsv` (xuid, gamertag).
#[derive(Clone)]
struct Account {
    xuid: String,
    gamertag: String,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn keyring() -> PathBuf {
    home().join(".xodus-keyring.ron")
}

fn store_dir() -> PathBuf {
    home().join(".local/share/favoros/xbox-accounts")
}

fn load_accounts() -> Vec<Account> {
    std::fs::read_to_string(store_dir().join("accounts.tsv"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(x, _)| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()))
        .filter(|(x, _)| store_dir().join(format!("{x}.ron")).is_file())
        .map(|(x, g)| Account { xuid: x.to_string(), gamertag: g.to_string() })
        .collect()
}

fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Keeps a copy of the signed-in account so it can be chosen again after another one signs in.
fn remember_current(xuid: &str, gamertag: &str) -> Vec<Account> {
    let mut accounts = load_accounts();
    if xuid.is_empty() || !xuid.chars().all(|c| c.is_ascii_digit()) {
        return accounts;
    }
    let dir = store_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    if let Ok(data) = std::fs::read(keyring()) {
        if write_private(&dir.join(format!("{xuid}.ron")), &data).is_ok() {
            accounts.retain(|a| a.xuid != xuid);
            accounts.insert(0, Account { xuid: xuid.to_string(), gamertag: gamertag.replace(['\t', '\n'], " ") });
            let tsv: String = accounts.iter().map(|a| format!("{}\t{}\n", a.xuid, a.gamertag)).collect();
            let _ = write_private(&dir.join("accounts.tsv"), tsv.as_bytes());
        }
    }
    accounts
}

/// Makes a saved account the signed-in one.
fn switch_to(xuid: &str) -> std::io::Result<()> {
    let data = std::fs::read(store_dir().join(format!("{xuid}.ron")))?;
    write_private(&keyring(), &data)
}

/// Written when the person answers "who is playing".
fn answer_stamp() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("favor-xbox-account-answer"))
}

fn answered_ago() -> Option<Duration> {
    std::fs::metadata(answer_stamp()?).ok()?.modified().ok()?.elapsed().ok()
}

fn nothing_to_choose(accounts: &[Account], answered: Option<Duration>) -> bool {
    accounts.len() <= 1 || answered.is_some_and(|t| t < Duration::from_secs(30))
}

fn xodus_cli() -> PathBuf {
    std::env::var_os("FAVOR_XODUS_CLI").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/usr/libexec/favoros/xodus-cli"))
}

fn initial(gamertag: &str) -> String {
    gamertag.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

fn parse() -> Opts {
    let mut o = Opts::default();
    let mut it = std::env::args().skip(1);
    o.mode = it.next().unwrap_or_default();
    while let Some(a) = it.next() {
        let mut v = || it.next().unwrap_or_default();
        match a.as_str() {
            "--game" => o.game = v(),
            "--gamertag" => o.gamertag = v(),
            "--xuid" => o.xuid = v(),
            "--local" => o.local = v().parse().unwrap_or(0),
            "--cloud" => o.cloud = v().parse().unwrap_or(0),
            "--detail" => o.detail = v(),
            _ => {}
        }
    }
    o
}

/// FILETIME (100 ns since 1601, UTC) as local "today, 22:07" / "14.12.2026, 22:07".
fn when(filetime: i64) -> String {
    if filetime <= 0 {
        return favor_config::tr!("время неизвестно", "time unknown", "час невідомий");
    }
    let secs = filetime / 10_000_000 - 11_644_473_600;
    let local = |t: i64| {
        let t = t as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&t, &mut tm) };
        tm
    };
    let tm = local(secs);
    let now = local(unsafe { libc::time(std::ptr::null_mut()) } as i64);
    let day = (tm.tm_year, tm.tm_yday);
    let time = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
    if day == (now.tm_year, now.tm_yday) {
        favor_config::tr!("Сохранено сегодня, {}", "Saved today, {}", "Збережено сьогодні, {}", time)
    } else if day == (now.tm_year, now.tm_yday - 1) {
        favor_config::tr!("Сохранено вчера, {}", "Saved yesterday, {}", "Збережено вчора, {}", time)
    } else {
        let date = format!("{:02}.{:02}.{}", tm.tm_mday, tm.tm_mon + 1, tm.tm_year + 1900);
        favor_config::tr!("Сохранено {}, {}", "Saved {}, {}", "Збережено {}, {}", date, time)
    }
}

/// Plays the closing animation, then leaves the event loop.
fn close(ui: &GameSyncWindow) {
    ui.set_leaving(true);
    let weak = ui.as_weak();
    let delay = if ui.global::<Theme>().get_animations() { 260 } else { 0 };
    slint::Timer::single_shot(Duration::from_millis(delay), move || {
        if let Some(ui) = weak.upgrade() {
            let _ = ui.hide();
        }
        let _ = slint::quit_event_loop();
    });
}

/// The game reads the answer from a pipe. Once it is gone nobody needs the answer, and the question
/// must not stay on the screen.
fn leave_with_the_game() {
    if !is_pipe(1) {
        return;
    }
    wait_for_reader_to_go(1);
    std::process::exit(1);
}

fn is_pipe(fd: i32) -> bool {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    unsafe { libc::fstat(fd, &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFIFO }
}

fn wait_for_reader_to_go(fd: i32) {
    loop {
        let mut p = libc::pollfd { fd, events: 0, revents: 0 };
        let n = unsafe { libc::poll(&mut p, 1, -1) };
        if n > 0 || (n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted) {
            return;
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let opts = parse();
    if !matches!(opts.mode.as_str(), "account" | "sync" | "conflict" | "offline") {
        eprintln!("usage: favor-gamesync account|sync|conflict|offline [--game G] ...");
        std::process::exit(2);
    }
    if opts.mode == "account" && nothing_to_choose(&remember_current(&opts.xuid, &opts.gamertag), answered_ago()) {
        println!("continue");
        return Ok(());
    }
    std::thread::spawn(leave_with_the_game);
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = GameSyncWindow::new()?;
    favor_ui::init_app("favor-gamesync", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    favor_ui::follow_settings!(ui, Theme);

    ui.set_mode(opts.mode.as_str().into());
    ui.set_game(if opts.game.is_empty() { "Xbox".into() } else { opts.game.as_str().into() });
    ui.set_local_when(when(opts.local).into());
    ui.set_cloud_when(when(opts.cloud).into());
    ui.set_local_newer(opts.local > opts.cloud);
    ui.set_cloud_newer(opts.cloud > opts.local);
    ui.set_detail(opts.detail.as_str().into());

    let result: Rc<RefCell<Option<String>>> = Rc::default();
    {
        let (weak, result) = (ui.as_weak(), result.clone());
        ui.on_choose(move |choice| {
            let Some(ui) = weak.upgrade() else { return };
            if result.borrow().is_some() {
                return;
            }
            *result.borrow_mut() = Some(choice.to_string());
            close(&ui);
        });
    }

    // Who is playing: the signed-in account first, then the others saved here.
    let accounts: Rc<Vec<Account>> = Rc::new(if opts.mode == "account" {
        let mut list = remember_current(&opts.xuid, &opts.gamertag);
        if !list.iter().any(|a| a.xuid == opts.xuid) {
            list.insert(0, Account { xuid: opts.xuid.clone(), gamertag: opts.gamertag.clone() });
        }
        list
    } else {
        Vec::new()
    });
    let items: Vec<AccountItem> = accounts
        .iter()
        .map(|a| AccountItem { gamertag: a.gamertag.as_str().into(), initial: initial(&a.gamertag).into(), current: a.xuid == opts.xuid })
        .collect();
    ui.set_accounts(slint::ModelRc::new(slint::VecModel::from(items)));
    ui.set_selected(0);
    {
        let (weak, accounts, current) = (ui.as_weak(), accounts.clone(), opts.xuid.clone());
        ui.on_play(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(acc) = accounts.get(ui.get_selected().max(0) as usize) else {
                ui.invoke_choose("continue".into());
                return;
            };
            if acc.xuid == current {
                ui.invoke_choose("continue".into());
            } else if let Err(e) = switch_to(&acc.xuid) {
                ui.set_error(favor_config::tr!("Не удалось переключить учётную запись: {}", "Couldn't switch the account: {}", "Не вдалося перемкнути обліковий запис: {}", e).into());
            } else {
                ui.invoke_choose("switched".into());
            }
        });
    }
    // "Add account": Microsoft sign-in in the browser through xodus-cli login.
    let login: Arc<Mutex<Option<std::process::Child>>> = Arc::default();
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (weak, login, cancelled) = (ui.as_weak(), login.clone(), cancelled.clone());
        ui.on_add_account(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_error("".into());
            let child = std::process::Command::new(xodus_cli())
                .arg("login")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn();
            let child = match child {
                Ok(c) => c,
                Err(e) => {
                    ui.set_error(favor_config::tr!("Не удалось открыть вход Microsoft: {}", "Couldn't open the Microsoft sign-in: {}", "Не вдалося відкрити вхід Microsoft: {}", e).into());
                    return;
                }
            };
            cancelled.store(false, std::sync::atomic::Ordering::SeqCst);
            *login.lock().unwrap() = Some(child);
            ui.set_page("login".into());
            let (weak, login, cancelled) = (weak.clone(), login.clone(), cancelled.clone());
            std::thread::spawn(move || {
                let ok = loop {
                    let status = login.lock().unwrap().as_mut().map(|c| c.try_wait());
                    match status {
                        Some(Ok(Some(st))) => break st.success(),
                        Some(Ok(None)) => std::thread::sleep(Duration::from_millis(200)),
                        _ => break false,
                    }
                };
                *login.lock().unwrap() = None;
                let was_cancelled = cancelled.load(std::sync::atomic::Ordering::SeqCst);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if ok {
                        ui.invoke_choose("switched".into());
                        return;
                    }
                    ui.set_page("list".into());
                    if !was_cancelled {
                        ui.set_error(favor_config::tr!("Вход не завершён. Попробуйте ещё раз.", "Sign-in didn't finish. Try again.", "Вхід не завершено. Спробуйте ще раз.").into());
                    }
                });
            });
        });
    }
    {
        let (login, cancelled) = (login.clone(), cancelled.clone());
        ui.on_cancel_login(move || {
            cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(c) = login.lock().unwrap().as_mut() {
                let _ = c.kill();
            }
        });
    }

    // The sync card stays until the caller closes our stdin, and at least 3 seconds so a fast
    // sync does not just flash an empty window.
    if opts.mode == "sync" {
        let weak = ui.as_weak();
        let shown_at = std::time::Instant::now();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut sink = [0u8; 256];
            let mut stdin = std::io::stdin();
            while matches!(stdin.read(&mut sink), Ok(n) if n > 0) {}
            if let Some(rest) = Duration::from_secs(3).checked_sub(shown_at.elapsed()) {
                std::thread::sleep(rest);
            }
            let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_choose("done".into()));
        });
    }

    ui.show()?;
    slint::run_event_loop_until_quit()?;
    let chosen = result.borrow().clone();
    match chosen {
        Some(c) => {
            if opts.mode == "account" {
                let _ = answer_stamp().map(|p| std::fs::write(p, ""));
            }
            println!("{c}");
            Ok(())
        }
        None => std::process::exit(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_only_when_there_is_a_choice() {
        let a = |x: &str| Account { xuid: x.into(), gamertag: x.into() };
        assert!(nothing_to_choose(&[a("1")], None));
        assert!(nothing_to_choose(&[], None));
        assert!(!nothing_to_choose(&[a("1"), a("2")], None));
        assert!(nothing_to_choose(&[a("1"), a("2")], Some(Duration::from_secs(5))), "launcher, then the game");
        assert!(!nothing_to_choose(&[a("1"), a("2")], Some(Duration::from_secs(60))));
    }
}
