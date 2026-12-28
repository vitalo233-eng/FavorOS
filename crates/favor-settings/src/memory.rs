//! Settings → Storage, and moving programs from Settings → Apps. The work is done by the program
//! `favor-place`, so it goes on when Settings is closed; here it is only started and shown.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use favor_config::i18n::size;
use favor_config::{opened, tr};
use favor_place::act::{self, State as Going, Status};
use favor_place::disk::{self, Disk};
use favor_place::moving::{away_name, Stage, Unclear};
use favor_place::person::Place;
use favor_place::things::{self, Thing};
use favor_place::tips::{Cleaned, Tip};
use favor_place::usage::{self, Usage};
use favor_place::{person, reconcile, steam};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};

use crate::{installed, SettingsWindow, SpaceChoice, SpaceDisk, SpaceItem, SpaceMove, SpaceSlice, SpaceTarget, SpaceTip, SpaceUnclear, StorageUi};

const PAGE: i32 = 35;
const APPS: i32 = 16;
const DISKS: i32 = 23;
/// So many rows until "Show all".
const FEW: usize = 6;
const LONG: usize = 200;
/// Counted anew when the last count is older.
const FRESH: u64 = 15 * 60;

/// Kinds of things with a disk of their own, as the page shows them: what `favor-place default`
/// calls them, and the picture and name (see `Kinds` in memory.slint).
const CHOICES: [(&str, i32); 7] = [(act::PROGRAMS, 1), (act::GAMES, 2), ("downloads", 8), ("documents", 7), ("pictures", 4), ("videos", 5), ("music", 6)];

#[derive(Clone)]
struct Seen {
    thing: Thing,
    /// Where it comes from, when that says something.
    from: String,
    icon: Option<PathBuf>,
    /// On the disk with this number, or on one that is not connected.
    on: Result<usize, String>,
}

#[derive(Default)]
struct Loaded {
    disks: Vec<Disk>,
    usage: Vec<Option<Usage>>,
    tips: Vec<Tip>,
    things: Vec<Seen>,
    stores: Vec<Seen>,
    /// By menu entry: what it moves as, or why not.
    entries: HashMap<PathBuf, Result<Seen, String>>,
    /// Disk of each of [`CHOICES`].
    choices: Vec<Result<usize, String>>,
    unclear: Vec<Unclear>,
}

#[derive(Default)]
struct Page {
    l: Loaded,
    disk: usize,
    all: bool,
    asked: Option<Seen>,
    targets: Vec<usize>,
    chosen: Vec<String>,
    status: Option<Status>,
    dismissed: u64,
    scanning: bool,
    /// Loading is under way, and once more after it.
    loading: bool,
    again: bool,
}

thread_local! {
    static P: RefCell<Page> = RefCell::default();
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> R {
    P.with(|p| f(&mut p.borrow_mut()))
}

fn on(ui: &SettingsWindow) -> StorageUi<'_> {
    ui.global::<StorageUi>()
}

fn list<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn disk_of(disks: &[Disk], home: &Path) -> Result<usize, String> {
    let kept = away_name(home);
    let at = if kept.is_symlink() && !kept.exists() { &kept } else { home };
    if let Some((_, name)) = favor_config::away::link(at) {
        return Err(name);
    }
    Ok(disk::of(disks, at).and_then(|d| disks.iter().position(|o| o.mount == d.mount)).unwrap_or(0))
}

/// Reads everything; on a thread of its own.
fn load(lang: &str) -> Loaded {
    let place = Place::here();
    let disks: Vec<Disk> = disk::list(&place.root);
    let usage: Vec<Option<Usage>> = disks.iter().map(|d| usage::kept(&place, d)).collect();
    let mut entries = HashMap::new();
    let mut looks: HashMap<PathBuf, (String, Option<PathBuf>, String)> = HashMap::new();
    for e in installed::scan(lang) {
        let Ok(text) = std::fs::read_to_string(&e.path) else { continue };
        let icon = installed::find_icon(&e.icon);
        let r = things::of_entry(&place, &e.path, &text).map(|mut thing| {
            thing.title = e.name.clone();
            let from = installed::label(&e);
            if !thing.home.as_os_str().is_empty() {
                looks.entry(thing.home.clone()).or_insert((e.name.clone(), icon.clone(), from.clone()));
            }
            let on = disk_of(&disks, &thing.home);
            Seen { from, icon, on, thing }
        });
        entries.insert(e.path, r);
    }
    let seen = |mut thing: Thing| {
        let (name, icon, from) = looks.get(&thing.home).cloned().unwrap_or_else(|| (thing.title.clone(), None, String::new()));
        thing.title = name;
        Seen { on: disk_of(&disks, &thing.home), from, icon, thing }
    };
    let mut all: Vec<Seen> = things::programs(&place).into_iter().map(seen).collect();
    for g in steam::games(&place.home) {
        let icon = installed::find_icon(&format!("steam_icon_{}", g.id));
        let thing = Thing { id: format!("steam:{}", g.id), title: g.name, home: PathBuf::new(), class: person::GAMES };
        all.push(Seen { on: disk_of(&disks, &g.library.path), from: "Steam".into(), icon, thing });
    }
    // The place of a Steam game is its library.
    for s in entries.values_mut().filter_map(|r| r.as_mut().ok()).filter(|s| s.thing.id.starts_with("steam:")) {
        s.on = all.iter().find(|a| a.thing.id == s.thing.id).map_or(Ok(0), |a| a.on.clone());
    }
    let big = |s: &Seen| usage.iter().flatten().find_map(|u| u.things.get(&s.thing.id)).copied().unwrap_or(0);
    all.sort_by_key(|s| (std::cmp::Reverse(big(s)), s.thing.title.to_lowercase()));
    let stores = things::stores(&place).into_iter().map(|t| Seen { on: disk_of(&disks, &t.home), from: String::new(), icon: None, thing: t }).collect();
    let programs = place.settings().programs;
    let choices = CHOICES
        .iter()
        .map(|(id, _)| match *id {
            act::PROGRAMS => match &programs {
                None => Ok(0),
                Some(t) => t.find(&disks).and_then(|d| disks.iter().position(|o| o.mount == d.mount)).ok_or_else(|| t.name()),
            },
            act::GAMES => disk_of(&disks, &place.home.join("Games")),
            id => things::folder(&place, id).map_or(Ok(0), |t| disk_of(&disks, &t.home)),
        })
        .collect();
    Loaded { tips: usage::kept_tips(&place), unclear: reconcile::unclear(&place), usage, things: all, stores, entries, choices, disks }
}

fn reload(ui: &SettingsWindow) {
    if with(|p| std::mem::replace(&mut p.loading, true)) {
        with(|p| p.again = true);
        return;
    }
    let lang = favor_ui::language_code(ui.get_language()).to_string();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let l = load(&lang);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let again = with(|p| {
                p.disk = p.disk.min(l.disks.len().saturating_sub(1));
                p.l = l;
                p.loading = false;
                std::mem::take(&mut p.again)
            });
            show(&ui);
            installed::push(&ui);
            if again {
                reload(&ui);
            } else if ui.get_section() == PAGE {
                scan_if_old(&ui);
            }
        });
    });
}

/// A disk by its place in the list, with what tells it from others.
fn disk_name(p: &Page, on: &Result<usize, String>) -> String {
    match on {
        Ok(i) => p.l.disks.get(*i).map(Disk::title).unwrap_or_default(),
        Err(name) => tr!("{} (не подключён)", "{} (not connected)", "{} (не під'єднано)", name),
    }
}

fn bytes_of(p: &Page, id: &str) -> Option<u64> {
    p.l.usage.iter().flatten().find_map(|u| u.things.get(id)).copied()
}

fn item(p: &Page, i: usize, s: &Seen) -> SpaceItem {
    let many = p.l.disks.len() > 1 || s.on.is_err();
    let note = [s.from.clone(), if many { disk_name(p, &s.on) } else { String::new() }];
    SpaceItem {
        index: i as i32,
        title: s.thing.title.as_str().into(),
        note: note.into_iter().filter(|n| !n.is_empty()).collect::<Vec<_>>().join(" · ").into(),
        size: bytes_of(p, &s.thing.id).map(size).unwrap_or_default().into(),
        picture: s.icon.as_deref().and_then(installed::load_icon).unwrap_or_default(),
        on: false,
    }
}

/// Parts of the ring, the biggest first; what cannot be seen on it is left out.
fn slices(u: &Usage) -> Vec<SpaceSlice> {
    let total = u.total.max(1) as f64;
    let mut kinds: Vec<(usize, u64)> = u.kinds.iter().copied().enumerate().filter(|(_, b)| *b >= 1 << 20).collect();
    kinds.sort_by_key(|(k, b)| (*k == usage::OTHER, std::cmp::Reverse(*b)));
    let mut from = 0.0;
    kinds
        .into_iter()
        .map(|(k, b)| {
            let part = b as f64 / total;
            let s = SpaceSlice { kind: k as i32, size: size(b).into(), from: from as f32, part: part as f32 };
            from += part;
            s
        })
        .collect()
}

fn used(d: &Disk) -> f32 {
    (d.total.saturating_sub(d.free)) as f32 / d.total.max(1) as f32
}

fn show(ui: &SettingsWindow) {
    let g = on(ui);
    with(|p| {
        g.set_disks(list(p.l.disks.iter().map(|d| SpaceDisk { name: d.title().into(), used: used(d), removable: d.removable }).collect()));
        g.set_disk(p.disk as i32);
        if let Some(d) = p.l.disks.get(p.disk) {
            g.set_free(size(d.free).into());
            g.set_total(tr!("Занято {} из {}", "{} of {} used", "Зайнято {} з {}", size(d.total.saturating_sub(d.free)), size(d.total)).into());
        }
        let u = p.l.usage.get(p.disk).and_then(Option::as_ref);
        g.set_slices(list(u.map(slices).unwrap_or_default()));
        g.set_tips(list(p.l.tips.iter().map(|t| SpaceTip { kind: t.kind.as_str().into(), size: size(t.bytes).into(), count: t.items.len() as i32 }).collect()));
        let rows: Vec<SpaceItem> = p.l.things.iter().take(if p.all { usize::MAX } else { FEW }).enumerate().map(|(i, s)| item(p, i, s)).collect();
        g.set_more_things(rows.len() < p.l.things.len());
        g.set_things(list(rows));
        g.set_stores(list(p.l.stores.iter().enumerate().map(|(i, s)| item(p, i, s)).collect()));
        let choice = |(what, on): (&(&str, i32), &Result<usize, String>)| {
            let fit = choosable(p);
            let mut items: Vec<SharedString> = fit.iter().map(|i| p.l.disks[*i].title().into()).collect();
            let current = on.as_ref().ok().and_then(|n| fit.iter().position(|i| i == n)).unwrap_or(items.len());
            if current == items.len() {
                items.push(disk_name(p, on).into());
            }
            SpaceChoice { kind: what.1, items: list(items), current: current as i32 }
        };
        g.set_choices(list(CHOICES.iter().zip(&p.l.choices).map(choice).collect()));
        let places = |u: &Unclear| u.places.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
        g.set_unclear(list(p.l.unclear.iter().map(|u| SpaceUnclear { title: u.title.as_str().into(), places: places(u).into() }).collect()));
        g.set_scanning(p.scanning);
    });
}

/// Disks new things can go to.
fn choosable(p: &Page) -> Vec<usize> {
    p.l.disks.iter().enumerate().filter(|(_, d)| d.system || d.refuses(0, false).is_none()).map(|(i, _)| i).collect()
}

// ---- Counting ----

fn scan_if_old(ui: &SettingsWindow) {
    let old = with(|p| {
        let now = opened::now();
        p.l.usage.iter().any(|u| u.as_ref().is_none_or(|u| now.saturating_sub(u.at) > FRESH.max(u.took * 60)))
    });
    if old {
        scan(ui);
    }
}

/// After a move or a cleaning, unless that takes long: the sizes of things are known, and the
/// page takes the room of the disks as it is.
fn scan_if_quick(ui: &SettingsWindow) {
    if with(|p| p.l.usage.iter().flatten().map(|u| u.took).sum::<u64>() < 60) {
        scan(ui);
    }
}

fn scan(ui: &SettingsWindow) {
    if with(|p| std::mem::replace(&mut p.scanning, true)) {
        return;
    }
    on(ui).set_scanned(0.0);
    on(ui).set_scanning(true);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let child = Command::new("favor-place").arg("scan").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        if let Ok(mut child) = child {
            let lines = child.stdout.take().map(|o| std::io::BufReader::new(o).lines());
            for l in lines.into_iter().flatten().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&l) else { continue };
                let (Some(disk), Some(part)) = (v["disk"].as_str().map(PathBuf::from), v["part"].as_u64()) else { continue };
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    // All disks together, each as much as is on it.
                    let done = with(|p| {
                        let filled = |d: &Disk| d.total.saturating_sub(d.free) as f64;
                        let at = p.l.disks.iter().position(|d| d.mount == disk).unwrap_or(0);
                        let before: f64 = p.l.disks[..at.min(p.l.disks.len())].iter().map(filled).sum();
                        let here = p.l.disks.get(at).map(filled).unwrap_or(0.0);
                        (before + here * part as f64 / 100.0) / p.l.disks.iter().map(filled).sum::<f64>().max(1.0)
                    });
                    on(&ui).set_scanned(done as f32);
                    // A disk that is counted is shown at once.
                    if part == 100 {
                        reload(&ui);
                    }
                });
            }
            let _ = child.wait();
        }
        let _ = weak.upgrade_in_event_loop(|ui| {
            with(|p| p.scanning = false);
            on(&ui).set_scanning(false);
            reload(&ui);
        });
    });
}

// ---- Moving ----

/// Settings → Apps: 0 a part of FavorOS, 1 it can move, 2 it cannot, and there is a reason.
pub fn movable(entry: &Path, system: bool) -> i32 {
    with(|p| match p.l.entries.get(entry) {
        Some(Ok(_)) => 1,
        Some(Err(_)) if !system => 2,
        _ => 0,
    })
}

/// "Windows · 1.2 GB · Games disk".
pub fn with_place(entry: &Path, source: String) -> String {
    with(|p| {
        let Some(Ok(s)) = p.l.entries.get(entry) else { return source };
        let mut all = vec![source];
        all.extend(bytes_of(p, &s.thing.id).map(size));
        if p.l.disks.len() > 1 && s.on != Ok(0) {
            all.push(disk_name(p, &s.on));
        }
        all.join(" · ")
    })
}

/// The folder of a program that was moved to another disk. May be asked on any thread.
pub fn moved_folder(entry: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(entry).ok()?;
    let t = things::of_entry(&Place::here(), entry, &text).ok()?;
    t.home.is_symlink().then_some(t.home)
}

fn ask(ui: &SettingsWindow, s: Seen) {
    let g = on(ui);
    with(|p| {
        let bytes = bytes_of(p, &s.thing.id);
        let places: Vec<usize> = (0..p.l.disks.len()).filter(|i| s.on != Ok(*i)).collect();
        let rows = places.iter().map(|i| {
            let d = &p.l.disks[*i];
            let why = d.refuses(bytes.unwrap_or(0), s.thing.shared());
            SpaceTarget {
                name: d.title().into(),
                refused: why.is_some(),
                wrong_fs: !d.good_fs(),
                note: why.unwrap_or_else(|| tr!("Свободно {}", "{} free", "Вільно {}", size(d.free))).into(),
                used: used(d),
                after: used(d) + bytes.unwrap_or(0) as f32 / d.total.max(1) as f32,
            }
        });
        let rows: Vec<SpaceTarget> = rows.collect();
        let first = rows.iter().position(|r| !r.refused);
        g.set_target(first.map_or(-1, |i| i as i32));
        let why = match &s.on {
            Err(disk) => tr!("Подключите диск «{}»", "Connect the disk “{}”", "Під'єднайте диск «{}»", disk),
            Ok(_) if rows.is_empty() => tr!("Другого диска нет. Подключите его или вставьте флешку", "There is no other disk. Connect one or insert a USB drive", "Іншого диска немає. Під'єднайте його або вставте флешку"),
            Ok(_) => String::new(),
        };
        g.set_move_why(why.into());
        g.set_targets(list(rows));
        g.set_move_title(tr!("Перенести «{}»", "Move “{}”", "Перенести «{}»", s.thing.title).into());
        g.set_move_size([bytes.map(size).unwrap_or_default(), disk_name(p, &s.on)].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ").into());
        p.targets = places;
        p.asked = Some(s);
    });
    g.set_move_together(false);
    g.set_move_open(true);
}

/// "Move" of a program on the page Apps.
fn ask_entry(ui: &SettingsWindow, i: i32) {
    let Some(e) = installed::entry(i) else { return };
    match with(|p| p.l.entries.get(&e.path).cloned()) {
        Some(Ok(s)) => ask(ui, s),
        Some(Err(why)) => {
            let g = on(ui);
            g.set_move_title(e.name.as_str().into());
            g.set_move_why(why.into());
            g.set_move_together(matches!(e.source, installed::Source::Flatpak | installed::Source::Linux | installed::Source::Android));
            g.set_move_open(true);
        }
        None => {}
    }
}

fn target(d: &Disk) -> String {
    if d.system { "home".into() } else { d.mount.to_string_lossy().into_owned() }
}

/// Starts `favor-place`; what it says when it fails without having begun is shown too.
fn start(ui: &SettingsWindow, args: Vec<String>, title: String) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let out = Command::new("favor-place").args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output();
        let failed = match out {
            Ok(o) if o.status.success() => None,
            Ok(o) => Some(String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or_default().to_string()),
            Err(e) => Some(e.to_string()),
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            poll(&ui);
            if let Some(why) = failed.filter(|w| !w.is_empty()) {
                if on(&ui).get_move().state < 2 {
                    on(&ui).set_move(SpaceMove { state: 3, title: title.into(), note: why.into(), to: SharedString::new(), part: 0.0 });
                }
            }
            reload(&ui);
        });
    });
}

fn go(ui: &SettingsWindow) {
    let Some((s, d)) = with(|p| {
        let i = *p.targets.get(usize::try_from(on(ui).get_target()).ok()?)?;
        Some((p.asked.take()?, p.l.disks.get(i)?.clone()))
    }) else {
        return;
    };
    start(ui, vec!["move".into(), s.thing.id, target(&d)], s.thing.title);
    // On the page Apps nothing shows how it goes.
    ui.set_section(PAGE);
}

fn show_move(ui: &SettingsWindow, s: &Status) {
    let of = || format!("{} / {}", size(s.done), size(s.total));
    let whole = s.total.max(1) as f32;
    let (note, part) = match (&s.state, s.stage) {
        (Going::Done, _) => (tr!("Готово. Всё работает как раньше", "Done. Everything works as before", "Готово. Усе працює як раніше"), 1.0),
        (Going::Cancelled, _) => (favor_place::moving::Fail::Cancelled.to_string(), 0.0),
        (Going::Failed(why), _) => (why.clone(), 0.0),
        (_, Stage::Looking) => (tr!("Подсчёт…", "Calculating…", "Підрахунок…"), 0.0),
        (_, Stage::Copying) => (format!("{}  {}", tr!("Копирование…", "Copying…", "Копіювання…"), of()), 0.7 * s.done as f32 / whole),
        (_, Stage::Checking) => (format!("{}  {}", tr!("Проверяю копию", "Checking the copy", "Перевіряю копію"), of()), 0.7 + 0.28 * s.done as f32 / whole),
        (_, Stage::Cleaning) => (tr!("Освобождаю прежнее место…", "Freeing the old place…", "Звільняю попереднє місце…"), 0.99),
    };
    let state = match s.state {
        Going::Running => 1,
        Going::Done => 2,
        _ => 3,
    };
    let to = if s.to.is_empty() { tr!("Системный диск", "System disk", "Системний диск") } else { s.to.clone() };
    on(ui).set_move(SpaceMove { state, title: s.title.as_str().into(), note: note.into(), to: to.into(), part });
}

/// Looks how the move goes; what is new is shown.
fn poll(ui: &SettingsWindow) {
    // `settle` after an installer runs as the person and keeps its status with them.
    let own = PathBuf::from(format!("/run/user/{}/favor-place", favor_config::SESSION_UID));
    let last = [act::run_dir(), own].iter().filter_map(|d| act::status(d)).max_by_key(|s| (s.state == Going::Running, s.at));
    let Some(s) = last else { return };
    let (new, ended) = with(|p| {
        let old = p.status.replace(s.clone());
        // One that ended long ago is no news.
        let stale = s.state != Going::Running && (s.at <= p.dismissed || opened::now().saturating_sub(s.at) > 600);
        let ended = s.state != Going::Running && old.as_ref().is_some_and(|o| o.state == Going::Running);
        (!stale && old.as_ref() != Some(&s), ended)
    });
    if new {
        show_move(ui, &s);
    }
    if ended {
        reload(ui);
        scan_if_quick(ui);
    }
}

// ---- Cleaning ----

fn show_clean(ui: &SettingsWindow) {
    let g = on(ui);
    let kind = g.get_clean_kind().to_string();
    with(|p| {
        let items = p.l.tips.iter().find(|t| t.kind == kind).map(|t| t.items.clone()).unwrap_or_default();
        let sum: u64 = items.iter().filter(|i| p.chosen.contains(&i.id)).map(|i| i.bytes).sum();
        let lang = favor_ui::language_code(ui.get_language());
        let days = |when: u64| if when == 0 { String::new() } else { favor_ui::clock::short_date(&favor_ui::clock::from_unix(when as i64), lang) };
        let rows = items.iter().enumerate().map(|(n, i)| SpaceItem {
            index: n as i32,
            title: i.title.as_str().into(),
            note: if i.foreign { tr!("С другого компьютера или из прежней системы", "From another computer or an earlier system", "З іншого комп'ютера або з попередньої системи") } else { days(i.when) }.into(),
            size: size(i.bytes).into(),
            picture: Image::default(),
            on: p.chosen.contains(&i.id),
        });
        // The rest of a long list goes with the choice of all; the biggest are seen.
        let mut rows: Vec<SpaceItem> = rows.take(LONG).collect();
        if items.len() > LONG {
            let rest = &items[LONG..];
            rows.push(SpaceItem { index: -1, title: format!("+ {}", rest.len()).into(), size: size(rest.iter().map(|i| i.bytes).sum()).into(), on: rest.iter().all(|i| p.chosen.contains(&i.id)), ..Default::default() });
        }
        g.set_clean_items(list(rows));
        g.set_clean_size(if p.chosen.is_empty() { String::new() } else { size(sum) }.into());
    });
}

fn open_tip(ui: &SettingsWindow, kind: &str) {
    on(ui).set_clean_kind(kind.into());
    on(ui).set_clean_note(SharedString::new());
    on(ui).set_clean_busy(false);
    // Everything is chosen where nothing is lost; the rest is for the person to point at.
    with(|p| {
        let safe = ["trash", "cache", "installers"].contains(&kind);
        p.chosen = p.l.tips.iter().filter(|t| t.kind == kind && safe).flat_map(|t| t.items.iter().map(|i| i.id.clone())).collect();
    });
    show_clean(ui);
    on(ui).set_clean_open(true);
}

fn toggle(ui: &SettingsWindow, n: i32) {
    let kind = on(ui).get_clean_kind().to_string();
    let Some(i) = with(|p| p.l.tips.iter().find(|t| t.kind == kind)?.items.get(usize::try_from(n).ok()?).cloned()) else { return };
    if kind == "unused" {
        // Removing a program is the work of the page Apps.
        on(ui).set_clean_open(false);
        ui.set_apps_query(i.title.as_str().into());
        ui.set_section(APPS);
        installed::push(ui);
        return;
    }
    with(|p| match p.chosen.iter().position(|c| *c == i.id) {
        Some(at) => drop(p.chosen.remove(at)),
        None => p.chosen.push(i.id),
    });
    show_clean(ui);
}

fn toggle_all(ui: &SettingsWindow) {
    let kind = on(ui).get_clean_kind().to_string();
    with(|p| {
        let all: Vec<String> = p.l.tips.iter().filter(|t| t.kind == kind).flat_map(|t| t.items.iter().map(|i| i.id.clone())).collect();
        p.chosen = if p.chosen.len() == all.len() { vec![] } else { all };
    });
    show_clean(ui);
}

fn clean(ui: &SettingsWindow) {
    let kind = on(ui).get_clean_kind().to_string();
    let chosen = with(|p| p.chosen.clone());
    if chosen.is_empty() {
        return;
    }
    on(ui).set_clean_busy(true);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let run = || -> std::io::Result<Cleaned> {
            let mut c = Command::new("favor-place").args(["clean", &kind]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
            if let Some(mut i) = c.stdin.take() {
                i.write_all(serde_json::to_string(&chosen)?.as_bytes())?;
            }
            Ok(serde_json::from_slice(&c.wait_with_output()?.stdout)?)
        };
        let done = run();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            on(&ui).set_clean_busy(false);
            match done {
                Ok(c) => {
                    // Gone from the list at once; the count that follows makes it exact.
                    with(|p| {
                        for t in p.l.tips.iter_mut().filter(|t| t.kind == kind) {
                            t.items.retain(|i| !chosen.contains(&i.id) || c.left.iter().any(|(l, _)| *l == i.title));
                            t.bytes = t.items.iter().map(|i| i.bytes).sum();
                        }
                        p.l.tips.retain(|t| !t.items.is_empty());
                        p.chosen.clear();
                    });
                    match c.left.first() {
                        Some((what, why)) => on(&ui).set_clean_note(format!("{what}: {why}").into()),
                        None => on(&ui).set_clean_open(false),
                    }
                }
                Err(e) => on(&ui).set_clean_note(e.to_string().into()),
            }
            show_clean(&ui);
            show(&ui);
            scan_if_quick(&ui);
        });
    });
}

pub fn wire(ui: &SettingsWindow) {
    let g = on(ui);
    macro_rules! on_ui {
        ($name:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            g.$name(move |$($a),*| {
                if let Some($ui) = weak.upgrade() {
                    $body;
                }
            });
        }};
    }
    on_ui!(on_pick_disk, |ui, i| {
        with(|p| p.disk = i.max(0) as usize);
        show(&ui)
    });
    on_ui!(on_refresh, |ui| {
        ui.set_section(PAGE);
        scan(&ui)
    });
    on_ui!(on_all_things, |ui| {
        with(|p| p.all = true);
        show(&ui)
    });
    on_ui!(on_ask_move, |ui, i| if let Some(s) = with(|p| p.l.things.get(i.max(0) as usize).cloned()) {
        ask(&ui, s)
    });
    on_ui!(on_ask_store, |ui, i| if let Some(s) = with(|p| p.l.stores.get(i.max(0) as usize).cloned()) {
        ask(&ui, s)
    });
    on_ui!(on_choose, |ui, i, j| {
        let chosen = with(|p| {
            let to = p.l.disks.get(*choosable(p).get(j.max(0) as usize)?)?;
            Some((CHOICES.get(i.max(0) as usize)?.0, target(to)))
        });
        if let Some((what, to)) = chosen {
            start(&ui, vec!["default".into(), what.into(), to], String::new())
        }
    });
    on_ui!(on_go, |ui| go(&ui));
    g.on_cancel(|| {
        let _ = std::thread::spawn(|| Command::new("favor-place").arg("cancel").status());
    });
    on_ui!(on_dismiss, |ui| {
        with(|p| p.dismissed = opened::now());
        on(&ui).set_move(SpaceMove::default())
    });
    on_ui!(on_release, |ui, i| if let Some(u) = with(|p| p.l.unclear.get(i.max(0) as usize).cloned()) {
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let _ = Command::new("favor-place").args(["release", &u.id]).status();
            let _ = weak.upgrade_in_event_loop(|ui| reload(&ui));
        });
    });
    on_ui!(on_format, |ui| {
        on(&ui).set_move_open(false);
        ui.set_section(DISKS)
    });
    on_ui!(on_open_tip, |ui, kind| open_tip(&ui, &kind));
    on_ui!(on_toggle, |ui, i| toggle(&ui, i));
    on_ui!(on_toggle_all, |ui| toggle_all(&ui));
    on_ui!(on_clean, |ui| clean(&ui));
    let weak = ui.as_weak();
    ui.on_app_move(move |i| {
        if let Some(ui) = weak.upgrade() {
            ask_entry(&ui, i);
        }
    });
    // Nothing is read while neither page is open.
    let weak = ui.as_weak();
    let was = std::cell::Cell::new(-1);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(400), move || {
        let Some(ui) = weak.upgrade() else { return };
        let page = ui.get_section();
        let mine = page == PAGE || page == APPS;
        if mine && ui.window().is_visible() {
            if was.get() != page {
                reload(&ui);
            }
            poll(&ui);
        }
        was.set(page);
    });
    std::mem::forget(timer);
}

pub const DEMO_STATES: [&str; 8] = ["whole", "moving", "sheet", "why", "clean", "done", "unclear", "leftovers"];

/// Examples for pictures of the page.
pub fn demo_data(ui: &SettingsWindow) {
    let gb = |n: f64| (n * 1073741824.0) as u64;
    let disks = vec![
        Disk { mount: "/var/lib/favoros".into(), system: true, fs: "ext4".into(), total: gb(931.0), free: gb(248.0), ..Default::default() },
        Disk { mount: "/run/media/Games".into(), name: "Games".into(), fs: "ext4".into(), total: gb(1863.0), free: gb(1210.0), ..Default::default() },
        Disk { mount: "/run/media/STICK".into(), name: "STICK".into(), fs: "exfat".into(), removable: true, total: gb(119.0), free: gb(86.0), ..Default::default() },
    ];
    let kinds = [31.0, 126.0, 214.0, 22.0, 48.0, 93.0, 17.0, 6.4, 39.0, 11.0, 24.0, 51.6].map(gb);
    let made = |id: &str, title: &str, from: &str, on: usize, class: &'static str| Seen {
        thing: Thing { id: id.into(), title: title.into(), home: PathBuf::from("/demo").join(title), class },
        from: from.into(),
        icon: None,
        on: Ok(on),
    };
    let things = vec![
        made("a", "Cyberpunk 2077", "Steam", 0, person::GAMES),
        made("b", "Rocket League", "Windows", 1, person::GAMES),
        made("c", "FL Studio 2026", "Windows", 0, person::PROGRAMS),
        made("d", "Blender.AppImage", "", 0, person::PROGRAMS),
    ];
    let stores = vec![made("flathub", "Flathub", "", 0, person::PROGRAMS), made("box:ubuntu", "Ubuntu", "", 0, person::SYSTEM), made("android", "Android", "", 0, person::SYSTEM)];
    let sizes: BTreeMap<String, u64> = [("a", 78.2), ("b", 31.4), ("c", 7.9), ("d", 0.4), ("flathub", 46.0), ("box:ubuntu", 18.3), ("android", 22.1)].map(|(k, n)| (k.to_string(), gb(n))).into();
    let tip = |kind: &str, items: &[(&str, f64)]| Tip {
        kind: kind.into(),
        bytes: items.iter().map(|i| gb(i.1)).sum(),
        items: items.iter().map(|i| favor_place::tips::Item { id: i.0.into(), title: i.0.into(), bytes: gb(i.1), when: 1_790_000_000, foreign: i.0 == "Blender" }).collect(),
    };
    let now = opened::now();
    let first = Usage { at: now, took: 9, total: gb(931.0), free: gb(248.0), kinds, things: sizes };
    let second = Usage { at: now, total: gb(1863.0), free: gb(1210.0), kinds: [0.0, 60.0, 480.0, 0.0, 0.0, 113.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0].map(gb), ..Default::default() };
    with(|p| {
        p.l = Loaded {
            usage: vec![Some(first), Some(second), None],
            tips: vec![
                tip("trash", &[("Old project", 11.0)]),
                tip("cache", &[("spotify", 9.8), ("discord", 6.1), ("chromium", 4.9), ("Ubuntu", 3.2)]),
                tip("downloads", &[("ubuntu-26.04-desktop.iso", 6.2), ("video_final.mov", 3.4)]),
                tip("installers", &[("setup (1).exe", 0.9)]),
                tip("leftovers", &[("Blender", 1.3), ("GIMP", 0.6)]),
                tip("unused", &[("The Witcher 3", 51.0)]),
            ],
            things,
            stores,
            choices: vec![Ok(0), Ok(1), Ok(0), Ok(0), Ok(0), Ok(1), Ok(0)],
            disks,
            entries: HashMap::new(),
            unclear: vec![],
        }
    });
    show(ui);
}

pub fn demo_state(ui: &SettingsWindow, state: usize) {
    let g = on(ui);
    g.set_move(SpaceMove::default());
    g.set_move_open(false);
    g.set_clean_open(false);
    let gb = 1u64 << 30;
    let status = |state: Going| Status { pid: 0, id: "a".into(), title: "Cyberpunk 2077".into(), to: "Games".into(), state, stage: Stage::Copying, done: 46 * gb, total: 78 * gb, at: 0 };
    match state {
        1 => show_move(ui, &status(Going::Running)),
        2 => {
            if let Some(s) = with(|p| p.l.things.first().cloned()) {
                ask(ui, s);
            }
        }
        3 => {
            g.set_move_title("GIMP".into());
            g.set_move_why(things::together("Flathub").into());
            g.set_move_together(true);
            g.set_move_open(true);
        }
        4 => open_tip(ui, "cache"),
        5 => show_move(ui, &status(Going::Done)),
        6 => {
            let places = ["/var/lib/favoros/drive_c/Program Files/FL Studio", "/run/media/Games/FavorOS/alex/Programs/FL Studio"].map(PathBuf::from).to_vec();
            with(|p| p.l.unclear = vec![Unclear { id: String::new(), title: "FL Studio".into(), places }]);
            show(ui);
        }
        7 => {
            with(|p| p.l.unclear.clear());
            show(ui);
            open_tip(ui, "leftovers");
        }
        _ => {}
    }
}
