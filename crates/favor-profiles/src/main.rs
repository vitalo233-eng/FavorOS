//! `favor-profiles list | apply ID | revert` for the desktop, `favor-profiles watch` for the
//! service that turns profiles on by themselves. They are chosen and changed in Settings.

use favor_config::{tr, Settings};
use favor_profiles::machine::Real;
use favor_profiles::{apply, auto, comp, load_state, revert};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let root = favor_config::favor_root();
    let settings = Settings::load(&root);
    favor_config::i18n::set_lang(&settings.locale.language);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args[..] {
        [] => Err(favor_config::open_request::settings_page("profiles").to_string()),
        ["list"] => {
            for p in &settings.profiles.items {
                println!("{}\t{}\t{}", if settings.profiles.active_id == p.id { "*" } else { "-" }, p.id, p.shown_name());
            }
            Ok(())
        }
        ["apply", id] => told(apply(&root, &Real, id, false)),
        ["revert"] => told(revert(&root, &Real)),
        ["watch"] => watch(&root),
        _ => Err("favor-profiles [list | apply ID | revert | watch]".into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn told(r: Result<Vec<String>, String>) -> Result<(), String> {
    match r? {
        p if p.is_empty() => Ok(()),
        p => Err(partly(&p)),
    }
}

fn partly(problems: &[String]) -> String {
    tr!("Не всё удалось: {}.", "Not everything worked: {}.", "Не все вдалося: {}.", problems.join("; "))
}

/// Looks around every few seconds. Nothing is drawn or written until something changes.
fn watch(root: &Path) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let lock = std::fs::File::create(comp::runtime_dir().join("favor-profiles-watch.lock")).map_err(|e| e.to_string())?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(());
    }
    let mut settings = Settings::load(root);
    let mut changed = favor_config::Watcher::new(root);
    let mut watcher = auto::Watcher::default();
    let sock = comp::runtime_dir().join("favor-comp.sock");
    let mut games = 0;
    loop {
        if changed.changed() {
            settings = Settings::load(root);
            favor_config::i18n::set_lang(&settings.locale.language);
        }
        let items = &settings.profiles.items;
        let picked = if settings.profiles.auto_switch {
            let game = items.iter().any(|p| p.auto_on_game)
                && comp::line(&sock, "windows").zip(comp::line(&sock, "outputs")).is_some_and(|(w, o)| auto::game_on_screen(&comp::parse_windows(&w), &o));
            // A game shows menus and loading windows for a moment: twice in a row counts.
            games = if game { games + 1 } else { 0 };
            let clock = favor_ui::clock::now(&settings.locale.timezone);
            let now = auto::Now {
                on_battery: favor_sys::power::read_battery_details().is_some_and(|b| !b.ac_online),
                in_game: games > 1,
                minute: (clock.hour * 60 + clock.minute) as u16,
            };
            auto::pick(items, now).map(|p| p.id.clone())
        } else {
            None
        };
        let step = watcher.step(picked.as_deref(), &settings.profiles.active_id, load_state(root).auto);
        let done = match step {
            Some(auto::Step::TurnOn(id)) => told(apply(root, &Real, &id, true)),
            Some(auto::Step::TurnOff) => told(revert(root, &Real)),
            None => Ok(()),
        };
        if let Err(e) = done {
            eprintln!("favor-profiles: {e}");
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}
