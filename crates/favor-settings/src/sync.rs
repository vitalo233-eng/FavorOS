//! Settings → Settings on other devices: the look, lists and passwords in an encrypted file.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use favor_config::{tr, Settings};
use favor_sync::link::{self, Device, Sending};
use favor_sync::person::become_person_for_files;
use favor_sync::{file_name, write_new, Before, Group, Payload, EXTENSION};
use favor_ui::picker;
use favor_vault::{gen, store};
use slint::{ComponentHandle, ModelRc, VecModel};
use zeroize::Zeroizing;

use crate::{Icons, PickerEntry, PickerPlace, SettingsWindow, SyncDevice, SyncUi};

pub const PAGE: i32 = 30;

fn on(ui: &SettingsWindow) -> SyncUi<'_> {
    ui.global::<SyncUi>()
}

const WORKS: i32 = 0;
const DONE: i32 = 1;
const FAILED: i32 = 2;

struct App {
    ui: slint::Weak<SettingsWindow>,
    root: PathBuf,
    data_dir: PathBuf,
    /// Only the system may change the settings of the system.
    system: bool,
    blob: Vec<u8>,
    payload: Option<Payload>,
    devices: Vec<Device>,
    pick_folder: bool,
    pick_dir: PathBuf,
    pick_list: Vec<picker::Entry>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut App, &SettingsWindow)) {
    APP.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else { return };
        let Some(app) = a.as_mut() else { return };
        if let Some(ui) = app.ui.upgrade() {
            f(app, &ui);
        }
    });
}

fn local(unix: u64) -> libc::tm {
    // SAFETY: plain C structures filled by the call.
    unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(unix as libc::time_t), &mut t);
        t
    }
}

fn when(unix: u64) -> String {
    let t = local(unix);
    format!("{:02}.{:02}.{} {:02}:{:02}", t.tm_mday, t.tm_mon + 1, t.tm_year + 1900, t.tm_hour, t.tm_min)
}

fn device_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default()
}

fn no_rights() -> String {
    tr!("Не найдена учётная запись, чьи это файлы.", "The account the files belong to was not found.", "Не знайдено обліковий запис, чиї це файли.")
}

impl App {
    fn vault(&self) -> PathBuf {
        self.data_dir.join("favor-vault").join("default.fvault")
    }

    /// `job` on a thread with the rights of the person, then `then` in the window.
    fn run<R: Send + 'static>(&self, ui: &SettingsWindow, job: impl FnOnce() -> Result<R, String> + Send + 'static, then: impl FnOnce(&mut App, &SettingsWindow, Result<R, String>) + Send + 'static) {
        on(ui).set_busy(true);
        std::thread::spawn(move || {
            let r = if become_person_for_files() { job() } else { Err(no_rights()) };
            let _ = slint::invoke_from_event_loop(move || {
                with(|app, ui| {
                    on(ui).set_busy(false);
                    then(app, ui, r);
                });
            });
        });
    }

    fn tell(ui: &SettingsWindow, kind: i32, text: String) {
        on(ui).set_message_kind(kind);
        on(ui).set_message(text.into());
    }

    fn home(&mut self, ui: &SettingsWindow) {
        self.blob.clear();
        self.payload = None;
        on(ui).set_password("".into());
        on(ui).set_password_again("".into());
        on(ui).set_ask_error("".into());
        on(ui).set_step("home".into());
        let before = Before::new(&self.data_dir);
        self.run(ui, move || Ok(before.last()), |_, ui, r| {
            let text = r.ok().flatten().map(|t| tr!("Как было до изменения {}", "As it was before the change of {}", "Як було до зміни {}", when(t)));
            on(ui).set_undo_text(text.unwrap_or_default().into());
        });
    }

    fn groups(ui: &SettingsWindow) -> Vec<Group> {
        let taken = [on(ui).get_g_look(), on(ui).get_g_desktop(), on(ui).get_g_input(), on(ui).get_g_notices(), on(ui).get_g_modes(), on(ui).get_g_passwords()];
        let offered: Vec<bool> = slint::Model::iter(&on(ui).get_offered()).collect();
        Group::ALL.into_iter().zip(taken).zip(offered).filter(|((_, on), offered)| *on && *offered).map(|((g, _), _)| g).collect()
    }

    fn offer(ui: &SettingsWindow, groups: &[Group]) {
        on(ui).set_offered(ModelRc::new(VecModel::from(Group::ALL.iter().map(|g| groups.contains(g)).collect::<Vec<_>>())));
        for set in [SyncUi::set_g_look, SyncUi::set_g_desktop, SyncUi::set_g_input, SyncUi::set_g_notices, SyncUi::set_g_modes, SyncUi::set_g_passwords] {
            set(&on(ui), true);
        }
    }

    // ---- Taking along ----

    fn begin_save(&mut self, ui: &SettingsWindow) {
        on(ui).set_message("".into());
        on(ui).set_step("save".into());
        let (vault, out) = (self.vault(), self.data_dir.join("favor-sync").join("out"));
        self.run(ui, move || {
            // Left when the window was closed while sending; nothing is being sent now.
            let _ = std::fs::remove_dir_all(&out);
            Ok((store::status(&vault) == store::Status::Locked, link::devices(&link::socket())))
        }, |app, ui, r| {
            let (vault, devices) = r.unwrap_or_default();
            let all: Vec<Group> = Group::ALL.into_iter().filter(|g| *g != Group::Passwords || vault).collect();
            Self::offer(ui, &all);
            on(ui).set_devices(ModelRc::new(VecModel::from(devices.iter().map(|d| SyncDevice { name: d.name.as_str().into(), fingerprint: d.fingerprint.as_str().into() }).collect::<Vec<_>>())));
            app.devices = devices;
        });
    }

    /// The password when it is good enough and typed twice the same.
    fn new_password(ui: &SettingsWindow) -> Option<Zeroizing<String>> {
        let pw = Zeroizing::new(on(ui).get_password().to_string());
        let why = if pw.chars().count() < 8 || gen::strength(&pw) < 2 {
            tr!("Пароль слишком простой. Возьмите несколько случайных слов.", "The password is too simple. Take several random words.", "Пароль занадто простий. Візьміть кілька випадкових слів.")
        } else if *pw != on(ui).get_password_again().as_str() {
            tr!("Пароли не совпадают.", "The passwords are not the same.", "Паролі не збігаються.")
        } else {
            return Some(pw);
        };
        Self::tell(ui, FAILED, why);
        None
    }

    /// Everything for the file, made and written on the thread.
    fn maker(&self, ui: &SettingsWindow, pw: Zeroizing<String>) -> impl FnOnce(&Path) -> Result<PathBuf, String> + Send + 'static {
        let groups = Self::groups(ui);
        let settings = Settings::load(&self.root);
        let vault = self.vault();
        move |dir: &Path| {
            let blob = if groups.contains(&Group::Passwords) { Some(store::read_limited(&vault, store::MAX_FILE).map_err(|e| e.message())?) } else { None };
            let now = favor_vault::now();
            let device = device_name();
            let t = local(now);
            let p = Payload::collect(&settings, &groups, blob.as_ref().map(|b| &b[..]), &device, now)?;
            write_new(dir, &file_name(&device, &format!("{}-{:02}-{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday)), &p.seal(&pw)?)
        }
    }

    fn save_into(&mut self, ui: &SettingsWindow, dir: PathBuf) {
        let Some(pw) = Self::new_password(ui) else { return };
        let make = self.maker(ui, pw);
        Self::tell(ui, WORKS, tr!("Шифруем и записываем…", "Encrypting and writing…", "Шифруємо та записуємо…"));
        self.run(ui, move || make(&dir), |app, ui, r| match r {
            Ok(p) => {
                app.home(ui);
                Self::tell(ui, DONE, tr!("Готово: {}. На другом устройстве откройте этот файл через «Принести сюда».", "Done: {}. On the other device open this file with “Bring here”.", "Готово: {}. На іншому пристрої відкрийте цей файл через «Принести сюди».", p.display()));
            }
            Err(e) => Self::tell(ui, FAILED, e),
        });
    }

    fn send(&mut self, ui: &SettingsWindow, i: i32) {
        let Some(to) = self.devices.get(i as usize).cloned() else { return };
        let Some(pw) = Self::new_password(ui) else { return };
        let make = self.maker(ui, pw);
        let out = self.data_dir.join("favor-sync").join("out");
        Self::tell(ui, WORKS, tr!("Отправляем на {}…", "Sending to {}…", "Надсилаємо на {}…", to.name));
        let name = to.name.clone();
        self.run(
            ui,
            move || {
                store::private_dir(&out).map_err(|e| e.to_string())?;
                let file = make(&out)?;
                let r = deliver(&to, &file);
                let _ = std::fs::remove_file(&file);
                r
            },
            move |app, ui, r| match r {
                Ok(()) => {
                    app.home(ui);
                    Self::tell(ui, DONE, tr!("Файл уже на {}, в папке загрузок. Откройте его там через «Принести сюда».", "The file is on {} now, in its Downloads folder. Open it there with “Bring here”.", "Файл уже на {}, у теці завантажень. Відкрийте його там через «Принести сюди».", name));
                }
                Err(e) => Self::tell(ui, FAILED, e),
            },
        );
    }

    // ---- Bringing here ----

    fn read(&mut self, ui: &SettingsWindow, path: PathBuf) {
        on(ui).set_message("".into());
        on(ui).set_ask_file(path.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
        self.run(ui, move || favor_sync::read(&path), |app, ui, r| match r {
            Ok(b) => {
                app.blob = b;
                on(ui).set_password("".into());
                on(ui).set_ask_error("".into());
                on(ui).set_asking(true);
            }
            Err(e) => Self::tell(ui, FAILED, e),
        });
    }

    fn open(&mut self, ui: &SettingsWindow) {
        let pw = Zeroizing::new(on(ui).get_password().to_string());
        if pw.is_empty() || on(ui).get_busy() {
            return;
        }
        let blob = self.blob.clone();
        self.run(ui, move || Payload::open(&blob, &pw), |app, ui, r| {
            // Closed while it was being opened.
            if !on(ui).get_asking() {
                return;
            }
            match r {
                Ok(p) => {
                    on(ui).set_asking(false);
                    on(ui).set_password("".into());
                    let has: Vec<Group> = p.groups().into_iter().filter(|g| app.system || *g == Group::Passwords).collect();
                    Self::offer(ui, &has);
                    let device: String = p.device.chars().filter(|c| !c.is_control()).take(60).collect();
                    on(ui).set_from(tr!("С устройства {}, сделано {}. Выберите, что взять.", "From {}, made on {}. Choose what to take.", "З пристрою {}, зроблено {}. Виберіть, що взяти.", device, when(p.created)).into());
                    on(ui).set_step("bring".into());
                    app.payload = Some(p);
                }
                Err(e) => on(ui).set_ask_error(e.into()),
            }
        });
    }

    fn apply(&mut self, ui: &SettingsWindow) {
        let Some(p) = self.payload.clone() else { return };
        let mut groups = Self::groups(ui);
        let passwords = groups.contains(&Group::Passwords);
        groups.retain(|g| *g != Group::Passwords);
        let (before, vault, root) = (Before::new(&self.data_dir), self.vault(), self.root.clone());
        let here = Settings::load(&root);
        let settings = !groups.is_empty();
        Self::tell(ui, WORKS, tr!("Переносим…", "Taking over…", "Переносимо…"));
        self.run(
            ui,
            move || {
                let new = if settings { Some(p.apply(&here, &groups)?) } else { None };
                if settings {
                    before.keep(&here, favor_vault::now())?;
                }
                let waits = match p.vault_bytes().filter(|_| passwords) {
                    Some(v) => store::receive(&vault, &v).map_err(|e| e.message())?,
                    None => false,
                };
                Ok((new, waits))
            },
            move |app, ui, r| {
                let (new, waits) = match r {
                    Ok(r) => r,
                    Err(e) => return Self::tell(ui, FAILED, e),
                };
                if let Some(Err(e)) = new.map(|s| s.save(&root)) {
                    Before::new(&app.data_dir).done();
                    return Self::tell(ui, FAILED, tr!("Настройки не сохранились: {}", "The settings were not saved: {}", "Налаштування не збереглися: {}", e));
                }
                app.home(ui);
                Self::tell(
                    ui,
                    DONE,
                    if waits {
                        tr!("Готово. Пароли добавятся, когда вы откроете программу «Пароли».", "Done. The passwords are added when you open the program Passwords.", "Готово. Паролі додадуться, коли ви відкриєте програму «Паролі».")
                    } else {
                        tr!("Готово.", "Done.", "Готово.")
                    },
                );
            },
        );
    }

    fn undo(&mut self, ui: &SettingsWindow) {
        let (here, before, root) = (Settings::load(&self.root), Before::new(&self.data_dir), self.root.clone());
        self.run(ui, move || before.undo(&here), move |app, ui, r| {
            match r.and_then(|s| s.save(&root).map_err(|e| e.to_string())) {
                Ok(()) => {
                    let before = Before::new(&app.data_dir);
                    app.run(ui, move || Ok(before.done()), |app, ui, _| app.home(ui));
                    Self::tell(ui, DONE, tr!("Настройки возвращены.", "The settings are put back.", "Налаштування повернуто."));
                }
                Err(e) => Self::tell(ui, FAILED, e),
            }
        });
    }

    // ---- Choosing files ----

    fn start_pick(&mut self, ui: &SettingsWindow, folder: bool) {
        let home = favor_config::user_home();
        self.pick_folder = folder;
        on(ui).set_pick_folder(folder);
        on(ui).set_pick_title(if folder { tr!("Куда сохранить файл", "Where to save the file", "Куди зберегти файл") } else { tr!("Файл с настройками", "A file with settings", "Файл із налаштуваннями") }.into());
        on(ui).set_pick_places(ModelRc::new(VecModel::from(pick_places(ui, &home))));
        let first = home.join("Downloads");
        self.pick_go(ui, if first.is_dir() { first } else { home });
        on(ui).set_picking(true);
    }

    fn pick_go(&mut self, ui: &SettingsWindow, dir: PathBuf) {
        self.pick_list = picker::list(&dir, &[EXTENSION]);
        if self.pick_folder {
            self.pick_list.retain(|e| e.is_dir);
        }
        let rows: Vec<PickerEntry> = self.pick_list.iter().map(|e| PickerEntry { name: e.name.as_str().into(), is_dir: e.is_dir, detail: if e.is_dir { "".into() } else { picker::human(e.size).into() } }).collect();
        on(ui).set_pick_entries(ModelRc::new(VecModel::from(rows)));
        on(ui).set_pick_selected(-1);
        on(ui).set_pick_can_up(dir.parent().is_some());
        on(ui).set_pick_current(dir.to_string_lossy().as_ref().into());
        self.pick_dir = dir;
    }

    fn pick_open(&mut self, ui: &SettingsWindow, i: i32) {
        let Some(e) = self.pick_list.get(i as usize).cloned() else { return };
        if e.is_dir {
            return self.pick_go(ui, e.path);
        }
        on(ui).set_picking(false);
        self.read(ui, e.path);
    }

    fn pick_accept(&mut self, ui: &SettingsWindow) {
        if !self.pick_folder {
            return self.pick_open(ui, on(ui).get_pick_selected());
        }
        let dir = self.pick_list.get(on(ui).get_pick_selected() as usize).map_or_else(|| self.pick_dir.clone(), |e| e.path.clone());
        on(ui).set_picking(false);
        self.save_into(ui, dir);
    }
}

/// Folders and drives beside the list of files.
pub(crate) fn pick_places(ui: &SettingsWindow, home: &Path) -> Vec<PickerPlace> {
    let icons = ui.global::<Icons>();
    let mut places: Vec<PickerPlace> = picker::places(home)
        .into_iter()
        .map(|(k, p)| {
            let (title, icon) = match k {
                "home" => (tr!("Домашняя папка", "Home", "Домашня тека"), icons.get_home()),
                "desktop" => (tr!("Рабочий стол", "Desktop", "Робочий стіл"), icons.get_desktop_folder()),
                "documents" => (tr!("Документы", "Documents", "Документи"), icons.get_documents()),
                "downloads" => (tr!("Загрузки", "Downloads", "Завантаження"), icons.get_downloads()),
                "pictures" => (tr!("Изображения", "Pictures", "Зображення"), icons.get_pictures()),
                "music" => (tr!("Музыка", "Music", "Музика"), icons.get_music()),
                _ => (tr!("Видео", "Videos", "Відео"), icons.get_videos()),
            };
            PickerPlace { title: title.into(), path: p.to_string_lossy().as_ref().into(), icon }
        })
        .collect();
    places.extend(picker::drives().into_iter().map(|(n, p)| PickerPlace { title: n.into(), path: p.to_string_lossy().as_ref().into(), icon: icons.get_usb() }));
    places
}

/// Sends and waits until the file is there.
fn deliver(to: &Device, file: &Path) -> Result<(), String> {
    let s = link::socket();
    let failed = |e: String| tr!("Отправить на {} не удалось: {}", "Could not send to {}: {}", "Надіслати на {} не вдалося: {}", to.name, e);
    let id = link::send(&s, to, file).map_err(failed)?;
    let begun = std::time::Instant::now();
    let mut asked = false;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        match link::state(&s, &id).map_err(failed)? {
            Sending::Arrived => return Ok(()),
            Sending::Failed => return Err(tr!("Файл не дошёл до {}: передача отклонена или оборвалась.", "The file did not reach {}: it was refused or broke off.", "Файл не дійшов до {}: передачу відхилено або обірвано.", to.name)),
            Sending::Asks if !asked => {
                asked = true;
                let text = tr!("Подтвердите приём на {}.", "Confirm on {} that you want the file.", "Підтвердьте приймання на {}.", to.name);
                let _ = slint::invoke_from_event_loop(move || with(|_, ui| App::tell(ui, WORKS, text)));
            }
            _ => {}
        }
        if begun.elapsed() > Duration::from_secs(300) {
            return Err(tr!("{} не отвечает.", "{} does not answer.", "{} не відповідає.", to.name));
        }
    }
}

fn connect(ui: &SettingsWindow) {
    on(ui).on_rate(|p| i32::from(gen::strength(&p)));
    on(ui).on_begin_save(|| with(App::begin_save));
    on(ui).on_begin_bring(|| with(|app, ui| app.start_pick(ui, false)));
    on(ui).on_save_to_file(|| {
        with(|app, ui| {
            if App::new_password(ui).is_some() {
                app.start_pick(ui, true);
            }
        });
    });
    on(ui).on_send(|i| with(|app, ui| app.send(ui, i)));
    on(ui).on_open_file(|| with(App::open));
    on(ui).on_apply(|| with(App::apply));
    on(ui).on_undo(|| with(App::undo));
    on(ui).on_home(|| {
        with(|app, ui| {
            on(ui).set_message("".into());
            app.home(ui);
        });
    });
    on(ui).on_pick_go(|p| with(|app, ui| app.pick_go(ui, PathBuf::from(p.as_str()))));
    on(ui).on_pick_up(|| {
        with(|app, ui| {
            if let Some(p) = app.pick_dir.parent().map(Path::to_path_buf) {
                app.pick_go(ui, p);
            }
        });
    });
    on(ui).on_pick_open(|i| with(|app, ui| app.pick_open(ui, i)));
    on(ui).on_pick_accept(|| with(App::pick_accept));
}

fn start(ui: &SettingsWindow, root: PathBuf, data_dir: PathBuf, system: bool) {
    on(ui).set_can_settings(system);
    let app = App { ui: ui.as_weak(), root, data_dir, system, blob: Vec::new(), payload: None, devices: Vec::new(), pick_folder: false, pick_dir: PathBuf::new(), pick_list: Vec::new() };
    APP.with(|a| *a.borrow_mut() = Some(app));
    connect(ui);
}


pub fn shown(ui: &SettingsWindow, page: i32) {
    let begun = APP.with(|a| a.borrow().is_some());
    if page != PAGE {
        // A password typed halfway does not wait on a page nobody looks at.
        if begun && !on(ui).get_busy() {
            with(App::home);
            on(ui).set_message("".into());
        }
        return;
    }
    if !begun {
        // Passwords pass through this window from now on.
        favor_vault::guard::harden();
        // SAFETY: always safe.
        let system = unsafe { libc::geteuid() } == 0;
        start(ui, favor_config::favor_root(), favor_config::user_data_dir(), system);
        with(App::home);
    }
}

/// `favor-settings FILE.favorsync`, from Files.
pub fn open_file(ui: &SettingsWindow, file: PathBuf) {
    shown(ui, PAGE);
    ui.set_section(PAGE);
    with(|app, ui| app.read(ui, file));
}

/// "Back" inside the page.
pub fn back(ui: &SettingsWindow) -> bool {
    let inside = ui.get_section() == PAGE && on(ui).get_step() != "home";
    if inside && !on(ui).get_busy() {
        on(ui).invoke_home();
    }
    inside
}

pub fn demo_data(ui: &SettingsWindow) {
    on(ui).set_undo_text(tr!("Как было до изменения {}", "As it was before the change of {}", "Як було до зміни {}", "23.12.2026 18:20").into());
}

pub fn demo_save(ui: &SettingsWindow) {
    on(ui).set_step("save".into());
    on(ui).set_password("tram lemon quiet orbit".into());
    on(ui).set_devices(ModelRc::new(VecModel::from(vec![SyncDevice { name: "Tablet".into(), fingerprint: "".into() }])));
}
