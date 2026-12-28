//! Favor Boot: installs the system on a phone or a tablet, saves and restores it, puts it in order.
//!
//! It lives in the boot image next to the kernel and is started by the first stage (favor-init,
//! rescue.rs) when there is no system to start, when volume up is held, or when the system asks
//! for it. It never touches a partition the description of the device (`board.toml`) does not name.
//!
//!   favor-rescue                    the recovery itself, straight on the screen
//!   favor-rescue --menu             the menu at every start, for some seconds (start.rs)
//!   favor-rescue --screenshots DIR  pictures of its pages, without a device
//!
//! It ends with a code the first stage understands: see `End`.

mod cable;
mod copies;
mod disk;
mod draw;
mod feel;
mod light;
mod net;
mod outside;
mod receive;
mod screen;
mod shots;
mod start;
mod work;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use favor_config::{i18n::pick, tr};
use favor_sys::updater::{self, GithubRelease, UpdateCheckResult};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use disk::{Device, Found};
use feel::{Feel, Feeler};
use outside::{Drive, System, Target};
use work::{From, Order, Say, Stage, Tell};

slint::include_modules!();

/// What the first stage does next.
#[derive(Clone, Copy)]
enum End {
    StartSystem = 10,
    Restart = 11,
    PowerOff = 12,
    BootLoader = 13,
    /// From the menu at the start.
    FavorBoot = 14,
}

type Job = Box<dyn FnOnce(&App) + Send>;

/// Brings the results of the threads to the screen.
#[derive(Clone)]
struct Post {
    to: Sender<Job>,
    wake: Option<screen::Wake>,
}

impl Post {
    fn send(&self, job: impl FnOnce(&App) + Send + 'static) {
        let _ = self.to.send(Box::new(job));
        if let Some(w) = &self.wake {
            w.now();
        }
    }
}

struct App {
    ui: Rescue,
    device: Option<Arc<Device>>,
    found: RefCell<Found>,
    wifi: Arc<Mutex<net::Wifi>>,
    offer: RefCell<Option<GithubRelease>>,
    files: RefCell<Vec<(String, PathBuf, u64)>>,
    copies: RefCell<Vec<copies::Copy>>,
    rooms: RefCell<Vec<copies::Room>>,
    /// Systems and whole drives on sticks and cards.
    outside: RefCell<Vec<System>>,
    drives: RefCell<Vec<Drive>>,
    /// Where the next installation goes, and where the last one went.
    target: RefCell<Target>,
    installed_to: RefCell<Target>,
    /// Where the person comes back to after stopping the work.
    origin: Cell<Page>,
    answer: RefCell<Option<Sender<bool>>>,
    stop: RefCell<Arc<AtomicBool>>,
    busy: Rc<Cell<bool>>,
    end: Rc<Cell<Option<End>>>,
    post: Post,
    ring: Cell<i32>,
    turn: Cell<f32>,
    feeler: Feeler,
    levels: Rc<light::Levels>,
    /// How the device is held, in quarter turns.
    held: Cell<u8>,
    /// How many the present work has.
    steps: Cell<i32>,
    /// The person has chosen a language here.
    spoken: Cell<bool>,
}

/// The smallest drive for a system: two versions of it and some files.
const ROOM: u64 = 15_000_000_000;

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

const ROWS: [[&str; 4]; 3] = [["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm"], ["1234567890", "@#$%&-+()/", "*\"':;!?_=", "~`|\\<>"], ["1234567890", "[]{}^.,*+=", "@#$%&-_/:", "\"'!?;"]];

fn keyboard(ui: &Rescue) {
    let keys = ui.global::<Keys>();
    keys.on_rows(|layer, shift| {
        let rows = ROWS[usize::try_from(layer).unwrap_or(0).min(2)];
        model(rows.iter().map(|r| if shift { r.to_uppercase().into() } else { SharedString::from(*r) }).collect())
    });
    keys.on_keys(|row| model(row.chars().map(|c| SharedString::from(c.to_string())).collect()));
    keys.on_dots(|n| "•".repeat(usize::try_from(n).unwrap_or(0).min(24)).into());
    keys.on_shorter(|s| { let mut s = s.to_string(); s.pop(); s.into() });
}

fn mb(bytes: u64) -> String {
    if bytes >= 1 << 30 { tr!("{0} ГБ", "{0} GB", "{0} ГБ", format!("{:.1}", bytes as f64 / (1u64 << 30) as f64)) } else { tr!("{0} МБ", "{0} MB", "{0} МБ", bytes >> 20) }
}

fn stage_name(s: Stage) -> &'static str {
    match s {
        Stage::Prepare => pick("Готовлю память устройства", "Preparing the memory of the device", "Готую пам'ять пристрою"),
        Stage::Fetch => pick("Получаю систему", "Receiving the system", "Отримую систему"),
        Stage::Check => pick("Проверяю систему", "Checking the system", "Перевіряю систему"),
        Stage::Unpack => pick("Распаковываю систему", "Unpacking the system", "Розпаковую систему"),
        Stage::Place => pick("Ставлю систему на место", "Putting the system in place", "Встановлюю систему на місце"),
        Stage::Start => pick("Записываю ядро", "Writing the kernel", "Записую ядро"),
    }
}

impl App {
    fn thread(&self, f: impl FnOnce(&Post) + Send + 'static) {
        let post = self.post.clone();
        std::thread::spawn(move || f(&post));
    }

    /// A thread that opens sticks: one at a time does.
    fn hands(&self, f: impl FnOnce(&Post) + Send + 'static) {
        self.thread(move |post| {
            let _hands = outside::hands();
            f(post);
        });
    }

    fn look(&self) {
        outside::look_again();
        let Some(device) = self.device.clone() else {
            self.ui.set_looked(true);
            return;
        };
        self.thread(move |post| {
            let found = device.look();
            post.send(move |app| app.show_found(found));
        });
    }

    fn show_found(&self, found: Found) {
        if let (Some(l), false) = (&found.language, self.spoken.get()) {
            self.speak(l);
        }
        let ui = &self.ui;
        ui.set_version(found.version.as_deref().unwrap_or("").into());
        ui.set_previous(found.previous.as_deref().unwrap_or("").into());
        ui.set_ours(found.ours);
        ui.set_unfinished(found.unfinished);
        ui.set_undo_possible(found.undo);
        ui.set_looked(true);
        self.found.replace(found);
        self.show_target();
    }

    fn show_outside(&self, systems: Vec<System>, drives: Vec<Drive>) {
        self.ui.set_outside(model(systems.iter().map(|s| OutsideRow { version: s.version.clone().into(), name: s.name.clone().into() }).collect()));
        let inside = DriveRow { inside: true, name: SharedString::default(), line: SharedString::default(), enough: true };
        let rows = drives.iter().map(|d| {
            let enough = d.size >= ROOM;
            let line = if enough { mb(d.size) } else { format!("{}. {}", mb(d.size), pick("Нужно не меньше 16 ГБ", "16 GB or more are needed", "Потрібно не менше 16 ГБ")) };
            DriveRow { inside: false, name: d.name.clone().into(), line: line.into(), enough }
        });
        self.ui.set_drives(model(std::iter::once(inside).chain(rows).collect()));
        self.outside.replace(systems);
        self.drives.replace(drives);
        self.show_target();
    }

    /// The place an installation goes to; a drive that was pulled out is none any more.
    fn show_target(&self) {
        let at = match &*self.target.borrow() {
            Target::Inside => None,
            Target::Drive(d) => self.drives.borrow().iter().position(|x| x.node == *d),
        };
        let found = self.found.borrow();
        self.ui.set_target(at.map_or(0, |i| i as i32 + 1));
        self.ui.set_keep_possible(at.map_or(found.ours && !found.unfinished, |i| self.drives.borrow()[i].ours));
        self.ui.set_can_start(match &*self.installed_to.borrow() {
            Target::Inside => found.version.is_some(),
            to => self.system_on(to).is_some(),
        });
        drop(found);
        if at.is_none() && !self.busy.get() {
            self.target.replace(Target::Inside);
        }
    }

    fn system_on(&self, target: &Target) -> Option<System> {
        let Target::Drive(d) = target else { return None };
        self.outside.borrow().iter().find(|s| outside::disk_of(std::path::Path::new("/sys/class/block"), &s.node) == *d).cloned()
    }

    fn start(&self, system: Option<&System>, by_hand: bool) {
        outside::choose(system, by_hand);
        self.end.set(Some(End::StartSystem));
    }

    fn scan(&self) {
        self.ui.set_scanning(true);
        self.ui.set_trouble("".into());
        let joined = self.wifi.lock().ok().and_then(|w| w.joined.clone());
        self.thread(move |post| {
            let r = net::scan(joined.as_deref());
            post.send(move |app| {
                app.ui.set_scanning(false);
                match r {
                    Ok(all) => app.ui.set_networks(model(all.into_iter().map(|n| Network { bars: favor_sys::wireless::signal_pct_to_bars(n.signal_pct), name: n.ssid.into(), secured: n.secured, joined: n.connected }).collect())),
                    Err(e) => app.ui.set_trouble(e.into()),
                }
            });
        });
    }

    fn join(&self, name: String, password: String) {
        self.ui.set_joining(true);
        self.ui.set_trouble("".into());
        let wifi = self.wifi.clone();
        self.thread(move |post| {
            let r = wifi.lock().map_err(|e| e.to_string()).and_then(|mut w| w.join(&name, &password));
            post.send(move |app| {
                app.ui.set_joining(false);
                match r {
                    Ok(()) => {
                        app.feeler.feel(Feel::Joined);
                        app.ui.set_network(name.into());
                        app.ui.set_password("".into());
                        app.ui.set_page(Page::Source);
                        app.ask_server();
                    }
                    Err(e) => {
                        app.feeler.feel(Feel::Failed);
                        app.ui.set_network("".into());
                        app.ui.set_trouble(e.into());
                    }
                }
            });
        });
    }

    /// What the server offers, and whether that knows this device.
    fn ask_server(&self) {
        let Some(device) = self.device.clone().filter(|_| !self.ui.get_network().is_empty() && !self.ui.get_asking()) else { return };
        self.ui.set_asking(true);
        self.thread(move |post| {
            let r = (|| {
                let server = updater::read_update_server().ok_or_else(|| tr!("Нет связи с сервером", "No connection to the server", "Немає зв'язку із сервером"))?;
                net::set_clock(Some(&server));
                // Any version is newer than none.
                let release = match updater::check_favor_server_updates(&server, "0.0.0")? {
                    UpdateCheckResult::UpdateAvailable { release, .. } => release,
                    _ => return Err(tr!("На сервере сейчас нет версии FavorOS для установки", "The server has no FavorOS version to install right now", "На сервері зараз немає версії FavorOS для встановлення")),
                };
                let boards = updater::published_boards(&server)?;
                if !boards.contains(&device.board.compatible) {
                    return Err(tr!("В FavorOS {0} ещё нет поддержки этого устройства", "FavorOS {0} does not support this device yet", "У FavorOS {0} ще немає підтримки цього пристрою", release.clean_version()));
                }
                Ok(release)
            })();
            post.send(move |app| {
                app.ui.set_asking(false);
                match r {
                    Ok(release) => {
                        let size = release.rootfs_asset().map_or(0, |a| a.size_bytes);
                        app.ui.set_offered(format!("{} · {}", release.display_title(), mb(size)).into());
                        app.ui.set_offered_trouble("".into());
                        app.offer.replace(Some(release));
                    }
                    Err(e) => {
                        app.offer.replace(None);
                        app.ui.set_offered_trouble(e.into());
                    }
                }
            });
        });
    }

    fn working(&self, phase: Phase) {
        self.busy.set(phase == Phase::Running || phase == Phase::Address);
        self.ui.set_phase(phase);
        self.ui.set_page(Page::Work);
    }

    fn progress(&self, part: f32) {
        let step = if part < 0.0 { -1 } else { (part * 200.0) as i32 };
        self.ui.set_unknown(part < 0.0);
        if self.ring.replace(step) != step {
            self.ui.set_ring(draw::ring((220.0 * self.ui.window().scale_factor()) as u32, part, 0.0));
        }
        self.ui.set_percent(if part < 0.0 { "…".into() } else { format!("{} %", (part * 100.0) as u32).into() });
    }

    fn spin(&self) {
        self.turn.set((self.turn.get() + 0.022) % 1.0);
        self.ui.set_ring(draw::ring((220.0 * self.ui.window().scale_factor()) as u32, -1.0, self.turn.get()));
    }

    fn stage(&self, number: i32, name: &str) {
        self.ui.set_steps(6);
        self.ui.set_stoppable(number <= 1);
        self.ui.set_stage_number(number);
        self.ui.set_stage(name.into());
        self.ui.set_speed("".into());
        self.progress(-1.0);
        self.working(Phase::Running);
    }

    fn finish(&self, r: Result<String, String>) {
        let ui = &self.ui;
        ui.set_sheet(Sheet::None);
        match r {
            Err(e) if e.is_empty() => {
                self.busy.set(false);
                ui.set_page(self.origin.get());
            }
            Ok(t) => {
                self.feeler.feel(Feel::Done);
                ui.set_result(t.into());
                self.working(Phase::Done);
            }
            Err(e) => {
                self.feeler.feel(Feel::Failed);
                ui.set_result(e.into());
                self.working(Phase::Failed);
            }
        }
        self.look();
    }

    fn said(&self, s: Say) {
        let ui = &self.ui;
        match s {
            Say::Stage(s) => self.stage(s as i32, stage_name(s)),
            Say::Step { number, name, stoppable } => {
                self.stage(number, name);
                ui.set_stoppable(stoppable);
                ui.set_steps(self.steps.get());
            }
            Say::Over(r) => self.finish(r),
            Say::Progress { done, total, speed } => {
                if ui.get_phase() == Phase::Address {
                    self.working(Phase::Running);
                }
                self.progress(if total == 0 { -1.0 } else { done as f32 / total as f32 });
                ui.set_speed(if speed == 0 { "".into() } else { tr!("{0}/с", "{0}/s", "{0}/с", mb(speed)).into() });
            }
            Say::Address { places, code } => {
                ui.set_places(model(places.into_iter().map(|p| format!("http://{p}").into()).collect()));
                ui.set_code(format!("{} {}", &code[..3], &code[3..]).into());
                self.working(Phase::Address);
            }
            Say::Unsigned { version, answer } => {
                self.answer.replace(Some(answer));
                ui.set_unsigned_version(version.into());
                ui.set_sheet(Sheet::Unsigned);
            }
            Say::Done { version, packed } => {
                let mut text = tr!("FavorOS {0} установлена на устройство", "FavorOS {0} is on the device", "FavorOS {0} встановлено на пристрій", version);
                if packed {
                    text += "\n";
                    text += pick("Она осталась сжатой: программы и Android будут открываться медленнее", "It stays compressed: programs and Android will open more slowly", "Вона залишилася стиснутою: програми й Android відкриватимуться повільніше");
                }
                self.finish(Ok(text));
            }
            Say::Failed(e) => self.finish(Err(e)),
        }
    }

    fn install(&self, from: From) {
        let Some(device) = self.device.clone() else { return };
        let to = self.target.borrow().clone();
        self.installed_to.replace(to.clone());
        let order = Order { from, keep: self.ui.get_keep_possible() && self.ui.get_keep(), to };
        self.origin.set(Page::Source);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop.replace(stop.clone());
        self.stage(0, stage_name(Stage::Prepare));
        self.hands(move |post| {
            let post = post.clone();
            let tell: Tell = Arc::new(move |s| post.send(move |app| app.said(s)));
            work::install(&device, &order, &tell, &stop);
        });
    }

    /// A single step without stages: `f` works, its answer is shown.
    fn one(&self, name: &str, f: impl FnOnce(&Device) -> Result<String, String> + Send + 'static) {
        let Some(device) = self.device.clone() else { return };
        self.stage(5, name);
        self.hands(move |post| {
            let r = f(&device);
            post.send(move |app| app.finish(r));
        });
    }

    fn check(&self, repair: bool) {
        let Some(device) = self.device.clone() else { return };
        self.stage(5, if repair { pick("Исправляю ошибки", "Repairing", "Виправляю помилки") } else { pick("Проверяю диск", "Checking the disk", "Перевіряю диск") });
        self.thread(move |post| {
            let r = device.check(repair);
            post.send(move |app| match r {
                Ok(true) => app.finish(Ok(pick("Диск в порядке", "The disk is in order", "Диск у порядку").into())),
                Ok(false) if !repair => {
                    app.busy.set(false);
                    app.ui.set_page(Page::Home);
                    app.ui.set_sheet(Sheet::Repair);
                }
                Ok(false) => app.finish(Err(pick("Исправить удалось не всё", "Not everything could be repaired", "Виправити вдалося не все").into())),
                Err(e) => app.finish(Err(e)),
            });
        });
    }

    fn find_files(&self) {
        self.ui.set_page(Page::Files);
        self.ui.set_files(ModelRc::default());
        self.ui.set_scanning(true);
        self.hands(|post| {
            let all = work::files();
            post.send(move |app| {
                app.ui.set_scanning(false);
                app.ui.set_files(model(all.iter().map(|(_, p, size)| FileRow { name: p.file_name().unwrap_or_default().to_string_lossy().as_ref().into(), line: mb(*size).into() }).collect()));
                app.files.replace(all);
            });
        });
    }

    /// Work with copies: `f` gets the way to tell how far it is.
    fn copying(&self, steps: usize, first: &str, f: impl FnOnce(&Device, &Tell, &AtomicBool) + Send + 'static) {
        let Some(device) = self.device.clone() else { return };
        let stop = Arc::new(AtomicBool::new(false));
        self.stop.replace(stop.clone());
        self.origin.set(Page::Copies);
        self.steps.set(steps as i32);
        self.stage(0, first);
        self.ui.set_steps(steps as i32);
        self.hands(move |post| {
            let post = post.clone();
            let tell: Tell = Arc::new(move |s| post.send(move |app| app.said(s)));
            f(&device, &tell, &stop);
        });
    }

    fn show_copies(&self, all: Vec<copies::Copy>) {
        let fits = |c: &copies::Copy| self.device.as_ref().is_none_or(|d| c.is_of(&d.board.compatible));
        self.ui.set_copies(model(all.iter().map(|c| CopyRow {
            version: c.about.version.clone().into(),
            line: format!("{} · {}\n{}", copies::when(c.about.made), mb(c.about.size()), c.about.device).into(),
            inside: c.place == copies::Place::Inside,
            fits: fits(c),
        }).collect()));
        self.copies.replace(all);
    }

    fn find_copies(&self) {
        let Some(device) = self.device.clone().filter(|_| !self.ui.get_scanning()) else { return };
        self.ui.set_scanning(true);
        self.hands(move |post| {
            let all = copies::all(&device);
            post.send(move |app| {
                app.ui.set_scanning(false);
                app.show_copies(all);
            });
        });
    }

    fn show_rooms(&self, needed: u64, all: Vec<copies::Room>) {
        self.ui.set_copy_needs(tr!("Копия займёт до {0}, обычно меньше: она сжимается", "The backup takes up to {0}, mostly less: it is compressed", "Копія займе до {0}, зазвичай менше: вона стискається", mb(needed)).into());
        self.ui.set_rooms(model(all.iter().map(|r| {
            let inside = r.place == copies::Place::Inside;
            let mut line = tr!("Свободно {0}", "{0} free", "Вільно {0}", mb(r.free));
            if inside {
                line += "\n";
                line += pick("Поможет при сбое системы, но не при поломке или потере устройства", "Helps when the system fails, not when the device breaks or is lost", "Допоможе при збої системи, але не при поломці чи втраті пристрою");
            }
            RoomRow { name: r.label.clone().into(), line: line.into(), inside, enough: r.free >= needed / 3 }
        }).collect()));
        self.rooms.replace(all);
    }

    fn find_rooms(&self) {
        let Some(device) = self.device.clone().filter(|_| !self.ui.get_scanning()) else { return };
        self.ui.set_scanning(true);
        self.hands(move |post| {
            let (needed, all) = copies::rooms(&device);
            post.send(move |app| {
                app.ui.set_scanning(false);
                app.show_rooms(needed, all);
            });
        });
    }

    fn copy_at(&self, i: i32) -> Option<copies::Copy> {
        self.copies.borrow().get(usize::try_from(i).ok()?).cloned()
    }

    fn wire(self: &Rc<Self>) {
        let ui = &self.ui;
        macro_rules! on {
            ($set:ident, |$app:ident $(, $a:ident)*| $body:expr) => {{
                let me = Rc::downgrade(self);
                ui.$set(move |$($a),*| if let Some($app) = me.upgrade() { $body });
            }};
        }
        on!(on_start_system, |app| app.start(None, true));
        on!(on_start_outside, |app, i| { let s = usize::try_from(i).ok().and_then(|i| app.outside.borrow().get(i).cloned()); if s.is_some() { app.start(s.as_ref(), true) } });
        on!(on_start_installed, |app| { let s = app.system_on(&app.installed_to.borrow()); app.start(s.as_ref(), true) });
        on!(on_choose_target, |app, i| {
            let to = usize::try_from(i - 1).ok().and_then(|i| app.drives.borrow().get(i).map(|d| Target::Drive(d.node.clone()))).unwrap_or_default();
            app.target.replace(to);
            app.ui.set_page(Page::Source);
            app.show_target();
        });
        on!(on_restart, |app| app.end.set(Some(End::Restart)));
        on!(on_switch_off, |app| app.end.set(Some(End::PowerOff)));
        on!(on_boot_loader, |app| app.end.set(Some(End::BootLoader)));
        on!(on_open_source, |app| { app.ui.set_page(Page::Source); app.ask_server() });
        on!(on_open_wifi, |app| { app.ui.set_page(Page::Wifi); app.scan() });
        on!(on_open_files, |app| app.find_files());
        on!(on_join, |app, name, password| app.join(name.into(), password.into()));
        on!(on_from_net, |app| { let offer = app.offer.borrow().clone(); if let Some(r) = offer { app.install(From::Net(Box::new(r))) } });
        on!(on_from_computer, |app| app.install(From::Computer));
        on!(on_from_file, |app, i| { let f = app.files.borrow().get(usize::try_from(i).unwrap_or(usize::MAX)).cloned(); if let Some((volume, path, _)) = f { app.install(From::File { volume, path }) } });
        on!(on_stop, |app| app.stop.borrow().store(true, Ordering::Relaxed));
        on!(on_answer, |app, yes| if let Some(a) = app.answer.take() { let _ = a.send(yes); });
        on!(on_go_back, |app| app.one(pick("Возвращаю прежнюю версию", "Going back to the version before", "Повертаю попередню версію"), |d| work::go_back(d).map(|v| tr!("Теперь запускается FavorOS {0}", "FavorOS {0} starts now", "Тепер запускається FavorOS {0}", v))));
        on!(on_keep_recovery, |app| app.one(pick("Записываю Favor Boot", "Writing Favor Boot", "Записую Favor Boot"), |d| work::keep_recovery(d).map(|()| pick("Favor Boot остался на устройстве", "Favor Boot stays on the device", "Favor Boot залишився на пристрої").into())));
        on!(on_check, |app, repair| app.check(repair));
        on!(on_open_copies, |app| { app.ui.set_page(Page::Copies); app.find_copies() });
        on!(on_open_rooms, |app| { app.ui.set_page(Page::Place); app.find_rooms() });
        on!(on_make_copy, |app, i| {
            let room = usize::try_from(i).ok().and_then(|i| app.rooms.borrow().get(i).cloned());
            if let Some(r) = room {
                app.copying(copies::MAKING.len(), copies::MAKING[0](), move |d, tell, stop| copies::make(d, &r.place, tell, stop));
            }
        });
        on!(on_restore_copy, |app, i, anew| if let Some(c) = app.copy_at(i) {
            app.copying(copies::RESTORING.len(), copies::RESTORING[0](), move |d, tell, stop| copies::restore(d, &c, anew, tell, stop));
        });
        on!(on_delete_copy, |app, i| if let (Some(c), Some(device)) = (app.copy_at(i), app.device.clone()) {
            app.ui.set_scanning(true);
            app.hands(move |post| {
                let r = copies::delete(&device, &c);
                let all = copies::all(&device);
                post.send(move |app| {
                    app.ui.set_scanning(false);
                    app.show_copies(all);
                    if let Err(e) = r {
                        app.finish(Err(e));
                    }
                });
            });
        });
        on!(on_undo, |app| app.one(pick("Возвращаю прежнюю систему", "Bringing the system from before back", "Повертаю попередню систему"), copies::undo));
        on!(on_save_log, |app| app.hands(|post| { let r = work::save_log(); post.send(move |app| app.ui.set_note(match r { Ok(name) => name, Err(e) => e }.into())) }));
        on!(on_choose_language, |app, i| {
            app.spoken.set(true);
            app.speak(favor_ui::language_code(i));
        });
        on!(on_spin, |app| app.spin());
        on!(on_go_home, |app| { app.busy.set(false); app.ui.set_page(Page::Home) });
    }

    fn speak(&self, code: &str) {
        favor_ui::apply_language(code);
        self.ui.set_language(favor_ui::language_index(code));
    }
}

fn app(ui: Rescue, device: Option<Device>, post: Post, busy: Rc<Cell<bool>>, feeler: Feeler, levels: Rc<light::Levels>) -> Rc<App> {
    let t = ui.global::<Theme>();
    t.set_dark(true);
    t.set_touch(true);
    t.set_finger(1.0);
    let f = feeler.clone();
    t.on_feel(move |name| if let Some(what) = Feel::parse(&name) { f.feel(what) });
    keyboard(&ui);
    ui.set_languages(favor_ui::language_names());
    ui.set_supported(device.is_some());
    ui.set_has_recovery_place(device.as_ref().is_some_and(Device::has_recovery_partition));
    ui.set_device(device.as_ref().map_or_else(|| favor_sys::phone_boot::compatible().first().cloned().unwrap_or_default(), |d| d.board.name.clone()).into());
    let l = levels.clone();
    ui.on_set_brightness(move |v| l.by_hand(v));
    let l = levels.clone();
    ui.on_set_auto(move |on| l.follow(on));
    let f = feeler.clone();
    ui.on_set_volume(move |v| f.volume(v as u32));
    let app = Rc::new(App {
        ui,
        device: device.map(Arc::new),
        found: RefCell::default(),
        wifi: Arc::default(),
        offer: RefCell::default(),
        files: RefCell::default(),
        copies: RefCell::default(),
        rooms: RefCell::default(),
        outside: RefCell::default(),
        drives: RefCell::default(),
        target: RefCell::default(),
        installed_to: RefCell::default(),
        origin: Cell::new(Page::Source),
        answer: RefCell::default(),
        stop: RefCell::default(),
        busy,
        end: Rc::default(),
        post,
        ring: Cell::new(i32::MIN),
        turn: Cell::new(0.0),
        feeler,
        levels,
        held: Cell::default(),
        steps: Cell::new(6),
        spoken: Cell::default(),
    });
    app.wire();
    app
}

fn run() -> Result<End, String> {
    let (screen, wake) = screen::Screen::new()?;
    let (to, jobs) = channel::<Job>();
    let ui = Rescue::new().map_err(|e| e.to_string())?;
    let app = app(ui, Device::find(), Post { to, wake: Some(wake) }, screen.busy.clone(), Feeler::start(), screen.light.levels.clone());
    app.ui.set_has_brightness(screen.light.there());
    app.speak("en");
    let (w, h, factor) = (app.ui.window().size().width, app.ui.window().size().height, app.ui.window().scale_factor());
    app.ui.set_backdrop(draw::backdrop(w, h));
    app.ui.set_mark(draw::mark((112.0 * factor) as u32));
    app.ui.show().map_err(|e| e.to_string())?;
    net::set_clock(None);
    net::own_address();
    std::thread::spawn(cable::serve);
    // The sound card and the battery answer when their processor has started.
    app.thread(|post| {
        let mut greeted = false;
        for second in 0u64.. {
            if !greeted && std::path::Path::new("/proc/asound/card0").exists() {
                greeted = true;
                post.send(|app| {
                    app.ui.set_has_sound(true);
                    app.feeler.feel(Feel::Welcome);
                });
            }
            if second % 5 == 0 {
                let (level, charging) = work::battery();
                post.send(move |app| {
                    app.ui.set_battery(level.map_or(-1, i32::from));
                    app.ui.set_charging(charging);
                });
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    app.thread(|post| {
        light::watch(|s| post.send(move |app| match s {
            light::Sensed::Lux(lux) => {
                app.levels.light(lux);
                if !app.ui.get_has_light() {
                    app.ui.set_has_light(true);
                    app.ui.set_auto_brightness(true);
                    app.levels.follow(true);
                }
            }
            light::Sensed::Turn(t) => {
                if !app.ui.get_has_turn() {
                    app.ui.set_has_turn(true);
                    app.ui.set_auto_turn(true);
                }
                app.held.set(t);
            }
        }));
    });
    if let Some(device) = app.device.clone() {
        app.thread(move |post| outside::watch(&device, |systems, drives| post.send(move |app| app.show_outside(systems, drives))));
    }
    app.look();
    // With no system in the device the one on a stick starts by itself, unless somebody is here.
    let (touches, mut alone) = (screen.touches.clone(), None);
    let tick = slint::Timer::default();
    let (end, resting, turn) = (app.end.clone(), screen.resting.clone(), screen.turn.clone());
    let turned = screen.turned.clone();
    let mut size = app.ui.window().size();
    screen.run(|| {
        while let Ok(job) = jobs.try_recv() {
            job(&app);
        }
        if app.ui.get_auto_turn() {
            turn.set(app.held.get());
        }
        if app.ui.window().size() != size {
            size = app.ui.window().size();
            app.ui.set_backdrop(draw::backdrop(size.width, size.height));
        }
        if turned.take() {
            app.ui.invoke_turned();
        }
        let bright = app.levels.slider.get();
        if (app.ui.get_brightness() - bright).abs() > 0.5 {
            app.ui.set_brightness(bright);
        }
        app.ui.global::<Theme>().set_animations(!resting.get());
        let counts = touches.get() == 0 && app.ui.get_page() == Page::Home && app.ui.get_looked() && app.found.borrow().version.is_none() && !app.found.borrow().unfinished && !app.outside.borrow().is_empty();
        if counts != tick.running() {
            if counts { tick.start(slint::TimerMode::Repeated, Duration::from_millis(200), || {}) } else { tick.stop() }
        }
        let since = if counts { *alone.get_or_insert_with(std::time::Instant::now) } else { std::time::Instant::now() };
        let left = 10.0 - since.elapsed().as_secs_f32();
        app.ui.set_countdown(if counts { left.max(0.0).ceil() as i32 } else { alone = None; -1 });
        if counts && left <= 0.0 && end.get().is_none() {
            let first = app.outside.borrow().first().cloned();
            app.start(first.as_ref(), false);
        }
        end.get().is_none()
    });
    if let Ok(mut w) = app.wifi.lock() {
        w.leave();
    }
    outside::end();
    Ok(end.get().unwrap_or(End::Restart))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, dir] = &args[..] {
        if flag == "--screenshots" {
            if let Err(e) = shots::render(dir) {
                eprintln!("favor-rescue: {e}");
                std::process::exit(1);
            }
            return;
        }
    }
    match if args.iter().any(|a| a == "--menu") { start::run() } else { run() } {
        Ok(end) => std::process::exit(end as i32),
        Err(e) => {
            eprintln!("favor-rescue: {e}");
            std::thread::sleep(Duration::from_secs(1));
            std::process::exit(1);
        }
    }
}
