//! `favor-place`: moves programs, games and folders between disks and counts what takes the space.
//! Settings starts it, so a move goes on when Settings is closed.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::atomic::Ordering;

use favor_config::tr;
use favor_place::busy::Watcher;
use favor_place::disk::{self, Disk};
use favor_place::person::Place;
use favor_place::{act, reconcile, things, tips, usage};

const USAGE: &str = "favor-place move ID DISK|home | default KIND DISK|home | cancel | status | scan | clean KIND < list.json | forget FOLDER | release ID | reconcile | settle | absent DISK [NAME]";

extern "C" fn stop(_: libc::c_int) {
    act::STOP.store(true, Ordering::Relaxed);
}

/// Files of a whole disk are read only when nobody else needs it.
fn step_aside() {
    // SAFETY: plain numbers; class 3 is idle, 1 is "this process".
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
    }
}

fn disk_named(disks: &[Disk], arg: &str) -> Result<Option<Disk>, String> {
    if arg == "home" {
        return Ok(None);
    }
    disks.iter().find(|d| !d.system && d.mount == Path::new(arg)).cloned().map(Some).ok_or_else(|| tr!("{} (не подключён)", "{} (not connected)", "{} (не під'єднано)", arg))
}

fn say(v: &impl serde::Serialize) {
    // Settings may be closed by now; the count goes on, for the next time.
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{}", serde_json::to_string(v).unwrap_or_default());
    let _ = out.flush();
}

/// Counts every disk that can hold programs, then what can go. One JSON line for each.
fn scan(place: &Place, disks: &[Disk]) {
    step_aside();
    let mut sizes = std::collections::BTreeMap::new();
    let stop = || act::STOP.load(Ordering::Relaxed);
    for d in disks {
        let used = d.total.saturating_sub(d.free).max(1);
        let last = std::cell::Cell::new(0);
        let tick = |bytes: u64| {
            let part = (bytes.saturating_mul(100) / used).min(99);
            if part != last.get() {
                last.set(part);
                say(&serde_json::json!({ "disk": d.mount, "part": part }));
            }
        };
        let Some(u) = usage::look(place, d, &stop, &tick) else { return };
        if let Err(e) = usage::keep(place, d, &u) {
            eprintln!("favor-place: {e}");
        }
        sizes.extend(u.things.iter().map(|(k, v)| (k.clone(), *v)));
        say(&serde_json::json!({ "disk": d.mount, "part": 100 }));
    }
    let tips = tips::all(place, disks, &sizes);
    if let Err(e) = usage::keep_tips(place, &tips) {
        eprintln!("favor-place: {e}");
    }
    say(&serde_json::json!({ "tips": tips }));
}

/// Tells that what was opened is on a disk that is not connected.
fn absent(disk: &str, name: &str) -> ExitCode {
    let title = tr!("Подключите диск «{}»", "Connect the disk “{}”", "Під'єднайте диск «{}»", disk);
    let body = tr!("То, что вы открываете, живёт на нём. Ничего не потеряно: подключите диск и откройте снова.", "What you are opening lives on it. Nothing is lost: connect the disk and open it again.", "Те, що ви відкриваєте, живе на ньому. Нічого не втрачено: під'єднайте диск і відкрийте знову.");
    let ok = tr!("Понятно", "OK", "Зрозуміло");
    let shown = Command::new("favor-ask").args(["--title", &title, "--subtitle", name, "--body", &body, "--icon", "drive-removable-media", "--grant", &ok]).status();
    if shown.is_err() {
        eprintln!("{title}. {body}");
    }
    ExitCode::FAILURE
}

/// Also after every move: a disk that came or went meanwhile had to wait.
fn in_order(place: &Place, disks: &[Disk]) {
    for u in reconcile::run(place, disks) {
        eprintln!("favor-place: {}", u.text());
    }
}

fn main() -> ExitCode {
    // SAFETY: the handler only sets a flag.
    unsafe {
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let place = Place::here();
    let run = act::run_dir();
    let disks = || disk::list(&place.root);
    let done = |r: Result<(), String>| match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    };
    match args[..] {
        ["move", id, to] => done(disk_named(&disks(), to).and_then(|to| {
            let t = things::find(&place, id).ok_or_else(|| tr!("Не видно, в какой папке живёт программа", "The folder of the program is not known", "Не видно, у якій теці живе програма"))?;
            let r = act::move_all(&place, &[(t, to)], &run).map_err(|e| e.to_string());
            in_order(&place, &disks());
            r
        })),
        ["default", what, to] => done(disk_named(&disks(), to).and_then(|to| {
            let r = act::choose(&place, what, to.as_ref(), &run).map_err(|e| e.to_string());
            in_order(&place, &disks());
            r
        })),
        ["cancel"] => {
            act::cancel(&run);
            ExitCode::SUCCESS
        }
        ["status"] => {
            say(&act::status(&run));
            ExitCode::SUCCESS
        }
        ["scan"] => {
            scan(&place, &disks());
            ExitCode::SUCCESS
        }
        ["clean", kind] => {
            let mut text = String::new();
            let _ = std::io::stdin().read_to_string(&mut text);
            let Ok(chosen) = serde_json::from_str::<Vec<String>>(&text) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let done = tips::clean(&place, &disks(), kind, &chosen, &Watcher::start());
            // The advice shown until the next count is without what is gone.
            let mut kept = usage::kept_tips(&place);
            for t in kept.iter_mut().filter(|t| t.kind == kind) {
                t.items.retain(|i| !chosen.contains(&i.id) || done.left.iter().any(|(l, _)| *l == i.title));
                t.bytes = t.items.iter().map(|i| i.bytes).sum();
            }
            kept.retain(|t| !t.items.is_empty());
            let _ = usage::keep_tips(&place, &kept);
            say(&done);
            ExitCode::SUCCESS
        }
        ["forget", dir] => {
            let r = favor_fileops::unpriv::as_person().and_then(|_rights| act::forget(Path::new(dir)));
            done(r.map_err(|e| e.to_string()))
        }
        ["reconcile"] => {
            in_order(&place, &disks());
            ExitCode::SUCCESS
        }
        ["release", id] => done(reconcile::release(&place, id).map_err(|e| e.to_string())),
        ["settle"] => done(act::settle(&place, &disks(), &run).map(|_| ()).map_err(|e| e.to_string())),
        ["absent", disk] => absent(disk, ""),
        ["absent", disk, name] => absent(disk, name),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
