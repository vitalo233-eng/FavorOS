//! The window of FavorOS passwords.
//! `favor-vault [passwords.csv | private-key]`, `favor-vault genpass [length]`,
//! `favor-vault --screenshots DIR` (drawn off-screen with made-up entries).

mod shots;

use favor_config::{tr, Settings};
use favor_ui::picker;
use favor_vault::clip::{self, Copied, End};
use favor_vault::totp::Totp;
use favor_vault::{gen, guard, import, ssh, store, EntryKind, Options, Status, Vault, VaultData, VaultEntry, VaultError};
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use zeroize::{Zeroize, Zeroizing};

slint::include_modules!();

const LOCK_MINUTES: [u32; 4] = [1, 5, 15, 60];
const CLEAR_SECONDS: [u32; 4] = [10, 30, 60, 180];

/// What came of the vaults of other devices.
#[derive(Default)]
struct Taken {
    added: usize,
    changed: usize,
    /// One has another master password.
    waiting: bool,
    /// One could not be read and was put aside.
    broken: bool,
    /// Saving failed; what was taken before that is in the vault.
    error: Option<VaultError>,
}

/// Takes over the vaults of other devices that `password` opens. A file goes only after its
/// entries are on the disk.
fn take_over(v: &Vault, path: &Path, data: &mut VaultData, password: &str) -> Taken {
    let mut t = Taken::default();
    for f in store::incoming(path) {
        match store::read_other(&f, password) {
            Ok(other) => {
                let mut all = data.clone();
                let (added, changed) = all.merge(&other);
                if added + changed > 0 {
                    if let Err(e) = v.save(&all) {
                        t.error = Some(e);
                        return t;
                    }
                    *data = all;
                }
                t.added += added;
                t.changed += changed;
                let _ = std::fs::remove_file(&f);
            }
            Err(VaultError::WrongPassword) => t.waiting = true,
            Err(_) => {
                let _ = std::fs::rename(&f, f.with_extension("unreadable"));
                t.broken = true;
            }
        }
    }
    t
}

/// The vault lives on a thread of its own: making the key and writing the disk take time.
type Job = Box<dyn FnOnce(&mut Option<Vault>) + Send>;

enum Pick {
    Csv,
    Key,
}

struct App {
    ui: slint::Weak<VaultWindow>,
    jobs: mpsc::Sender<Job>,
    path: PathBuf,
    data: VaultData,
    form_before: Form,
    /// What was typed when the vault locked, encrypted with its key.
    draft: Option<Vec<u8>>,
    clip: Option<Copied>,
    watch: guard::Watch,
    pick: Pick,
    pick_dir: PathBuf,
    pick_list: Vec<picker::Entry>,
    imported: Option<PathBuf>,
    /// A file given on the command line, taken once the vault is open.
    pending: Option<PathBuf>,
    tick: slint::Timer,
    toast: slint::Timer,
    closing: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` with the program's state, on the window's thread.
fn with<R>(f: impl FnOnce(&mut App, &VaultWindow) -> R) -> Option<R> {
    APP.with(|a| {
        let mut a = a.try_borrow_mut().ok()?;
        let app = a.as_mut()?;
        let ui = app.ui.upgrade()?;
        Some(f(app, &ui))
    })
}

fn vault_path() -> PathBuf {
    favor_config::user_data_dir().join("favor-vault").join("default.fvault")
}

fn kind_no(k: EntryKind) -> i32 {
    match k {
        EntryKind::Login => 0,
        EntryKind::SshKey => 1,
        EntryKind::SecureNote => 2,
    }
}

fn kind_of(n: i32) -> EntryKind {
    [EntryKind::Login, EntryKind::SshKey, EntryKind::SecureNote].get(n as usize).copied().unwrap_or_default()
}

/// The same colour for the same site every time.
fn tint(e: &VaultEntry) -> Color {
    const COLORS: [u32; 10] = [0x3B82F6, 0x8B5CF6, 0xEC4899, 0xF43F5E, 0xF97316, 0xCA8A04, 0x16A34A, 0x0D9488, 0x0284C7, 0x64748B];
    let key = if e.url.is_empty() { e.title.clone() } else { import::host(&e.url) };
    let h = key.bytes().fold(2166136261u32, |h, b| (h ^ u32::from(b)).wrapping_mul(16777619));
    Color::from_argb_encoded(0xFF00_0000 | COLORS[(h >> 8) as usize % COLORS.len()])
}

fn letter(e: &VaultEntry) -> SharedString {
    e.title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect::<String>()).unwrap_or_else(|| "•".into()).into()
}

fn subtitle(e: &VaultEntry) -> String {
    match e.kind {
        EntryKind::Login if e.username.is_empty() => import::host(&e.url),
        EntryKind::Login => e.username.clone(),
        EntryKind::SshKey => e.public_key.split_whitespace().next().unwrap_or("SSH").to_string(),
        EntryKind::SecureNote => e.notes.lines().next().unwrap_or("").chars().take(80).collect(),
    }
}

/// Only addresses of the web are opened: an imported file could hold anything.
fn web_address(url: &str) -> Option<String> {
    let u = url.trim();
    if u.is_empty() || u.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let low = u.to_ascii_lowercase();
    if low.starts_with("https://") || low.starts_with("http://") {
        return Some(u.into());
    }
    let name = u.split('/').next().unwrap_or("");
    (name.contains('.') && !u.contains("://") && !name.contains(':')).then(|| format!("https://{u}"))
}

fn day(unix: u64) -> String {
    if unix == 0 {
        return String::new();
    }
    // SAFETY: plain C structures filled by the call.
    let t = unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(unix as libc::time_t), &mut t);
        t
    };
    format!("{:02}.{:02}.{}", t.tm_mday, t.tm_mon + 1, t.tm_year + 1900)
}

impl App {
    fn new(ui: &VaultWindow, path: PathBuf) -> (Self, std::thread::JoinHandle<()>) {
        let (jobs, todo) = mpsc::channel::<Job>();
        let worker = std::thread::spawn(move || {
            let mut vault = None;
            for job in todo {
                job(&mut vault);
            }
        });
        let app = Self {
            ui: ui.as_weak(),
            jobs,
            path,
            data: VaultData::default(),
            form_before: Form::default(),
            draft: None,
            clip: None,
            watch: guard::Watch::default(),
            pick: Pick::Csv,
            pick_dir: PathBuf::new(),
            pick_list: Vec::new(),
            imported: None,
            pending: None,
            tick: slint::Timer::default(),
            toast: slint::Timer::default(),
            closing: false,
        };
        (app, worker)
    }

    /// `job` with the vault on its thread, then `then` here.
    fn run<R: Send + 'static>(&self, ui: &VaultWindow, job: impl FnOnce(&mut Option<Vault>) -> R + Send + 'static, then: impl FnOnce(&mut App, &VaultWindow, R) + Send + 'static) {
        ui.set_busy(true);
        let _ = self.jobs.send(Box::new(move |v| {
            let r = job(v);
            let _ = slint::invoke_from_event_loop(move || {
                with(|app, ui| {
                    ui.set_busy(false);
                    then(app, ui, r);
                });
            });
        }));
    }

    fn say(&mut self, ui: &VaultWindow, text: String) {
        ui.set_toast(text.into());
        let weak = ui.as_weak();
        self.toast.start(slint::TimerMode::SingleShot, Duration::from_secs(4), move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_toast("".into());
            }
        });
    }

    // ---- Opening and locking ----

    fn show_gate(&mut self, ui: &VaultWindow) {
        let st = store::status(&self.path);
        ui.set_has_previous(st == Status::Damaged { previous: true });
        ui.set_screen(
            match st {
                Status::None => "create",
                Status::Locked => "locked",
                Status::Damaged { .. } => "damaged",
                Status::Newer => "newer",
                Status::Unreadable => "unreadable",
            }
            .into(),
        );
    }

    fn create(&mut self, ui: &VaultWindow) {
        if ui.get_busy() {
            return;
        }
        let pw = Zeroizing::new(ui.get_master().to_string());
        if let Some(why) = bad_master(&pw, &ui.get_master_again()) {
            ui.set_error(why.into());
            return;
        }
        let path = self.path.clone();
        self.enter(ui, pw.clone(), move || Vault::create(&path, &pw));
    }

    fn unlock(&mut self, ui: &VaultWindow, previous: bool) {
        let pw = Zeroizing::new(ui.get_master().to_string());
        if pw.is_empty() || ui.get_busy() {
            return;
        }
        let path = self.path.clone();
        self.enter(ui, pw.clone(), move || if previous { Vault::open_previous(&path, &pw) } else { Vault::open(&path, &pw) });
    }

    fn enter(&mut self, ui: &VaultWindow, pw: Zeroizing<String>, open: impl FnOnce() -> Result<(Vault, VaultData), VaultError> + Send + 'static) {
        ui.set_error("".into());
        let draft = self.draft.clone();
        let path = self.path.clone();
        self.run(
            ui,
            move |v| {
                *v = None;
                let (vault, mut data) = open()?;
                let taken = take_over(&vault, &path, &mut data, &pw);
                let draft = draft.and_then(|d| vault.open_draft(&d));
                *v = Some(vault);
                Ok((data, draft, taken))
            },
            |app, ui, r: Result<_, VaultError>| match r {
                Ok((data, draft, taken)) => {
                    wipe_master(ui);
                    app.draft = None;
                    app.opened(ui, data);
                    if let Some(e) = draft.and_then(|d| d.entries.first().cloned()) {
                        app.begin_edit(ui, &e, true);
                    } else if let Some(p) = app.pending.take() {
                        app.take_file(ui, p);
                    } else if taken.waiting {
                        ui.set_dialog("merge".into());
                    }
                    app.tell_taken(ui, &taken);
                }
                Err(e) => {
                    if matches!(e, VaultError::OnlyPreviousGood) {
                        ui.set_has_previous(true);
                        ui.set_screen("damaged".into());
                    }
                    ui.set_error(e.message().into());
                }
            },
        );
    }

    fn tell_taken(&mut self, ui: &VaultWindow, t: &Taken) {
        if t.added + t.changed > 0 {
            self.say(ui, tr!("С другого устройства: новых {}, изменённых {}.", "From the other device: {} new, {} changed.", "З іншого пристрою: нових {}, змінених {}.", t.added, t.changed));
        } else if let Some(e) = &t.error {
            self.say(ui, e.message());
        } else if t.broken {
            self.say(ui, tr!("Пароли с другого устройства прочитать не удалось, файл отложен.", "The passwords from the other device could not be read, the file is put aside.", "Паролі з іншого пристрою прочитати не вдалося, файл відкладено."));
        }
    }

    /// The other device has a master password of its own.
    fn merge(&mut self, ui: &VaultWindow) {
        let pw = Zeroizing::new(ui.get_master().to_string());
        if pw.is_empty() {
            return;
        }
        let (mut data, path) = (self.data.clone(), self.path.clone());
        self.run(
            ui,
            move |v| {
                let v = v.as_ref().ok_or(VaultError::Crypto)?;
                let t = take_over(v, &path, &mut data, &pw);
                Ok((data, t))
            },
            |app, ui, r: Result<_, VaultError>| {
                if ui.get_screen() != "open" {
                    return;
                }
                match r {
                    Ok((data, t)) => {
                        app.data = data;
                        app.list(ui);
                        if let Some(e) = &t.error {
                            ui.set_error(e.message().into());
                        } else if t.waiting {
                            ui.set_error(VaultError::WrongPassword.message().into());
                        } else {
                            wipe_master(ui);
                            ui.set_dialog("".into());
                        }
                        app.tell_taken(ui, &t);
                    }
                    Err(e) => ui.set_error(e.message().into()),
                }
            },
        );
    }

    fn opened(&mut self, ui: &VaultWindow, data: VaultData) {
        self.data = data;
        self.watch = guard::Watch::default();
        ui.set_query("".into());
        ui.set_filter(0);
        ui.set_selected("".into());
        ui.set_screen("open".into());
        self.list(ui);
        self.tick.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
            with(|app, ui| {
                if app.watch.must_lock(app.data.options.lock_minutes) {
                    app.lock(ui);
                } else {
                    app.show_code(ui);
                }
            });
        });
    }

    /// Takes everything out of the window and of memory.
    fn lock(&mut self, ui: &VaultWindow) {
        if ui.get_screen() != "open" {
            return;
        }
        self.tick.stop();
        self.clip = None;
        let mut draft = VaultData::default();
        if self.dirty(ui) {
            draft.entries.push(self.entry_of_form(ui));
        }
        self.data = VaultData::default();
        self.form_before = Form::default();
        self.imported = None;
        self.closing = false;
        ui.set_editing(false);
        ui.set_form(Form::default());
        ui.set_form_reveal(false);
        ui.set_form_generator(false);
        ui.set_dialog("".into());
        ui.set_dialog_text("".into());
        ui.set_picking(false);
        ui.set_shown_secret("".into());
        ui.set_code("".into());
        ui.set_detail(Detail::default());
        ui.set_items(ModelRc::default());
        ui.set_selected("".into());
        ui.set_query("".into());
        ui.set_toast("".into());
        ui.set_error("".into());
        wipe_master(ui);
        self.show_gate(ui);
        self.run(
            ui,
            move |v| {
                let sealed = v.as_ref().filter(|_| !draft.entries.is_empty()).and_then(|v| v.seal_draft(&draft));
                *v = None;
                sealed
            },
            |app, _, sealed| app.draft = sealed,
        );
    }

    // ---- The list and one entry ----

    fn shown(&self, ui: &VaultWindow) -> Vec<&VaultEntry> {
        let (q, f) = (ui.get_query(), ui.get_filter());
        self.data.entries.iter().filter(|e| (f == 0 || kind_no(e.kind) == f - 1) && e.matches(&q)).collect()
    }

    fn list(&mut self, ui: &VaultWindow) {
        let rows: Vec<ItemRow> = self
            .shown(ui)
            .iter()
            .map(|e| ItemRow { id: e.id.as_str().into(), kind: kind_no(e.kind), title: e.title.as_str().into(), subtitle: subtitle(e).into(), letter: letter(e), tint: tint(e) })
            .collect();
        ui.set_items(ModelRc::new(VecModel::from(rows)));
        ui.set_total(self.data.entries.len() as i32);
        self.show(ui);
    }

    fn select(&mut self, ui: &VaultWindow, id: &str) {
        ui.set_shown_secret("".into());
        ui.set_selected(id.into());
        self.show(ui);
    }

    fn step(&mut self, ui: &VaultWindow, by: i32) {
        let shown = self.shown(ui);
        let at = shown.iter().position(|e| e.id == ui.get_selected().as_str());
        let to = match at {
            None => 0,
            Some(i) => (i as i32 + by).clamp(0, shown.len() as i32 - 1) as usize,
        };
        if let Some(id) = shown.get(to).map(|e| e.id.clone()) {
            self.select(ui, &id);
        }
    }

    fn show(&mut self, ui: &VaultWindow) {
        let Some(e) = self.data.get(&ui.get_selected()) else {
            ui.set_selected("".into());
            ui.set_detail(Detail::default());
            ui.set_shown_secret("".into());
            ui.set_code("".into());
            return;
        };
        let changed = day(e.changed);
        ui.set_detail(Detail {
            id: e.id.as_str().into(),
            kind: kind_no(e.kind),
            title: e.title.as_str().into(),
            username: e.username.as_str().into(),
            url: e.url.as_str().into(),
            can_open: web_address(&e.url).is_some(),
            has_secret: !e.secret.is_empty(),
            has_code: Totp::parse(&e.totp_secret).is_ok(),
            public_key: e.public_key.as_str().into(),
            fingerprint: ssh::fingerprint(&e.public_key).unwrap_or_default().into(),
            notes: e.notes.as_str().into(),
            changed: if changed.is_empty() { SharedString::new() } else { tr!("Изменено {}", "Changed {}", "Змінено {}", changed).into() },
            letter: letter(e),
            tint: tint(e),
        });
        self.show_code(ui);
    }

    fn show_code(&self, ui: &VaultWindow) {
        let Some(t) = self.data.get(&ui.get_selected()).and_then(|e| Totp::parse(&e.totp_secret).ok()) else { return };
        let (code, left) = t.code(favor_vault::now());
        let half = code.len() / 2;
        ui.set_code(format!("{} {}", &code[..half], &code[half..]).into());
        ui.set_code_left(left as i32);
        ui.set_code_period(t.period as i32);
    }

    fn reveal(&mut self, ui: &VaultWindow) {
        let secret = self.data.get(&ui.get_selected()).filter(|_| ui.get_shown_secret().is_empty()).map(|e| e.secret.as_str().into());
        ui.set_shown_secret(secret.unwrap_or_default());
    }

    fn copy(&mut self, ui: &VaultWindow, what: &str) {
        let Some(e) = self.data.get(&ui.get_selected()) else { return };
        let (text, secret) = match what {
            "secret" => (e.secret.clone(), true),
            "code" => (Totp::parse(&e.totp_secret).map(|t| t.code(favor_vault::now()).0).unwrap_or_default(), true),
            "username" => (e.username.clone(), false),
            "url" => (e.url.clone(), false),
            "public" => (e.public_key.clone(), false),
            _ => return,
        };
        let text = Zeroizing::new(text);
        if text.is_empty() {
            return;
        }
        let secs = self.data.options.clear_seconds;
        // The one before is taken back first: afterwards it could take the new one along.
        self.clip = None;
        let done = move |r: Result<(), String>| {
            let _ = slint::invoke_from_event_loop(move || {
                with(|app, ui| {
                    let text = match r {
                        Ok(()) if secret => tr!("Скопировано. Исчезнет из буфера через {} с.", "Copied. It leaves the clipboard in {} s.", "Скопійовано. Зникне з буфера через {} с.", secs),
                        Ok(()) => tr!("Скопировано.", "Copied.", "Скопійовано."),
                        Err(e) => tr!("Не удалось скопировать: {}", "Could not copy: {}", "Не вдалося скопіювати: {}", e),
                    };
                    app.say(ui, text);
                });
            });
        };
        let end = move |e: End| {
            if secret && e == End::Cleared {
                let _ = slint::invoke_from_event_loop(|| {
                    with(|app, ui| {
                        if ui.get_screen() == "open" && ui.get_toast().is_empty() {
                            app.say(ui, tr!("Буфер обмена очищен.", "The clipboard is cleared.", "Буфер обміну очищено."));
                        }
                    });
                });
            }
        };
        match clip::copy(text, secret.then(|| Duration::from_secs(secs.into())), done, end) {
            Ok(c) => self.clip = Some(c),
            Err(e) => self.say(ui, tr!("Не удалось скопировать: {}", "Could not copy: {}", "Не вдалося скопіювати: {}", e)),
        }
    }

    fn open_url(&mut self, ui: &VaultWindow) {
        let Some(url) = self.data.get(&ui.get_selected()).and_then(|e| web_address(&e.url)) else { return };
        std::thread::spawn(move || {
            let ok = std::process::Command::new("xdg-open").arg(url).stdin(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
            if !ok {
                let _ = slint::invoke_from_event_loop(|| {
                    with(|app, ui| app.say(ui, tr!("Браузер не открылся.", "The browser did not open.", "Браузер не відкрився.")));
                });
            }
        });
    }

    // ---- Changing ----

    /// Saves `data`; only when it is on the disk does the window show it.
    fn commit(&mut self, ui: &VaultWindow, data: VaultData, then: impl FnOnce(&mut App, &VaultWindow, Result<(), VaultError>) + Send + 'static) {
        self.run(
            ui,
            move |v| {
                let r = match v {
                    Some(v) => v.save(&data),
                    None => Err(VaultError::Crypto),
                };
                (r, data)
            },
            |app, ui, (r, data)| {
                // Locked meanwhile: nothing goes back into the window.
                if ui.get_screen() != "open" {
                    return;
                }
                if r.is_ok() {
                    app.data = data;
                    app.list(ui);
                }
                then(app, ui, r);
            },
        );
    }

    /// Something else was chosen while an entry is being edited: `false` when it has to wait for
    /// the answer about what was typed.
    fn may_leave(&mut self, ui: &VaultWindow) -> bool {
        if ui.get_editing() {
            self.cancel_edit(ui);
        }
        !ui.get_editing()
    }

    fn begin_edit(&mut self, ui: &VaultWindow, e: &VaultEntry, typed: bool) {
        // An entry not saved yet has no place in the vault.
        let known = self.data.get(&e.id).is_some();
        let form = Form {
            id: if known { e.id.as_str().into() } else { "".into() },
            kind: kind_no(e.kind),
            title: e.title.as_str().into(),
            username: e.username.as_str().into(),
            secret: e.secret.as_str().into(),
            url: e.url.as_str().into(),
            totp: e.totp_secret.as_str().into(),
            notes: e.notes.as_str().into(),
        };
        // Typed before locking: still not saved. The impossible kind keeps it apart from an empty form.
        self.form_before = if typed { Form { kind: -1, ..Default::default() } } else { form.clone() };
        ui.set_error("".into());
        ui.set_form_reveal(false);
        ui.set_form_generator(false);
        ui.set_shown_secret("".into());
        ui.set_form(form);
        ui.set_editing(true);
    }

    fn end_edit(&mut self, ui: &VaultWindow) {
        self.form_before = Form::default();
        ui.set_editing(false);
        ui.set_error("".into());
        ui.set_form(Form::default());
        ui.set_form_reveal(false);
        ui.set_form_generator(false);
        ui.invoke_to_search();
    }

    fn dirty(&self, ui: &VaultWindow) -> bool {
        ui.get_editing() && ui.get_form() != self.form_before
    }

    fn cancel_edit(&mut self, ui: &VaultWindow) {
        self.closing = false;
        if self.dirty(ui) {
            ui.set_dialog("discard".into());
        } else {
            self.end_edit(ui);
        }
    }

    /// The form as an entry, without looking whether it makes sense.
    fn entry_of_form(&self, ui: &VaultWindow) -> VaultEntry {
        let f = ui.get_form();
        let mut e = self.data.get(&f.id).cloned().unwrap_or_else(|| VaultEntry::new(kind_of(f.kind)));
        e.title = f.title.trim().into();
        e.username = f.username.trim().into();
        e.secret.zeroize();
        e.secret = f.secret.as_str().into();
        e.url = f.url.trim().into();
        e.totp_secret = f.totp.trim().into();
        e.notes = f.notes.trim_end().into();
        e
    }

    fn checked_entry(&self, ui: &VaultWindow) -> Result<VaultEntry, String> {
        let mut e = self.entry_of_form(ui);
        if e.title.is_empty() {
            e.title = import::host(&e.url);
        }
        if e.title.is_empty() {
            return Err(tr!("Нужно название.", "A name is needed.", "Потрібна назва."));
        }
        if !e.totp_secret.is_empty() {
            Totp::parse(&e.totp_secret)?;
        }
        if e.kind == EntryKind::SshKey {
            if e.secret.trim().is_empty() {
                if self.data.get(&e.id).is_some() {
                    return Err(tr!("Закрытый ключ пуст.", "The private key is empty.", "Закритий ключ порожній."));
                }
                (e.secret, e.public_key) = ssh::generate(&e.title).map_err(|e| e.message())?;
            } else if self.data.get(&e.id).map(|o| &o.secret) != Some(&e.secret) {
                if !ssh::is_private_key(&e.secret) {
                    return Err(tr!("Это не закрытый ключ: он начинается со строки «-----BEGIN … PRIVATE KEY-----».", "This is not a private key: one begins with the line “-----BEGIN … PRIVATE KEY-----”.", "Це не закритий ключ: він починається з рядка «-----BEGIN … PRIVATE KEY-----»."));
                }
                // ssh refuses a key without a line break at the end.
                let text = Zeroizing::new(e.secret.replace("\r\n", "\n"));
                e.secret.zeroize();
                e.secret = format!("{}\n", text.trim());
                e.public_key = ssh::public_of(&e.secret, &e.title).unwrap_or_default();
            }
        }
        Ok(e)
    }

    fn save(&mut self, ui: &VaultWindow) {
        if ui.get_busy() {
            return;
        }
        let e = match self.checked_entry(ui) {
            Ok(e) => e,
            Err(why) => return ui.set_error(why.into()),
        };
        let id = e.id.clone();
        let mut data = self.data.clone();
        data.put(e);
        self.commit(ui, data, move |app, ui, r| match r {
            Ok(()) => {
                app.end_edit(ui);
                ui.set_query("".into());
                ui.set_filter(0);
                ui.set_selected(id.as_str().into());
                app.list(ui);
                app.say(ui, tr!("Сохранено.", "Saved.", "Збережено."));
            }
            Err(e) => ui.set_error(e.message().into()),
        });
    }

    fn generate(&mut self, ui: &VaultWindow) {
        let kinds = gen::Kinds { upper: true, digits: ui.get_gen_digits(), symbols: ui.get_gen_symbols() };
        match gen::password(ui.get_gen_length().round() as usize, kinds) {
            Ok(p) => {
                let p = Zeroizing::new(p);
                let mut f = ui.get_form();
                f.secret = p.as_str().into();
                ui.set_form(f);
            }
            Err(e) => ui.set_error(e.message().into()),
        }
    }

    // ---- Questions ----

    fn accept(&mut self, ui: &VaultWindow) {
        if ui.get_busy() {
            return;
        }
        match ui.get_dialog().as_str() {
            "delete" => {
                let mut data = self.data.clone();
                data.remove(&ui.get_selected());
                ui.set_dialog("".into());
                self.commit(ui, data, |app, ui, r| {
                    let text = match r {
                        Ok(()) => tr!("Удалено.", "Deleted.", "Видалено."),
                        Err(e) => e.message(),
                    };
                    app.say(ui, text);
                });
            }
            "discard" => {
                ui.set_dialog("".into());
                self.end_edit(ui);
                if self.closing {
                    let _ = slint::quit_event_loop();
                }
            }
            "options" => {
                let pick = |list: &[u32; 4], i: i32| list.get(i as usize).copied().unwrap_or(list[1]);
                let mut data = self.data.clone();
                data.options = Options { lock_minutes: pick(&LOCK_MINUTES, ui.get_lock_choice()), clear_seconds: pick(&CLEAR_SECONDS, ui.get_clear_choice()) };
                self.commit(ui, data, |app, ui, r| {
                    ui.set_dialog("".into());
                    app.say(ui, r.map_or_else(|e| e.message(), |()| tr!("Сохранено.", "Saved.", "Збережено.")));
                });
            }
            "password" => self.change_password(ui),
            "merge" => self.merge(ui),
            "export-key" => self.export_key(ui),
            "imported" => {
                ui.set_dialog("".into());
                if let Some(p) = self.imported.take() {
                    let text = match std::fs::remove_file(&p) {
                        Ok(()) => tr!("Файл удалён.", "The file is deleted.", "Файл видалено."),
                        Err(e) => tr!("Файл не удалён: {}", "The file was not deleted: {}", "Файл не видалено: {}", e),
                    };
                    self.say(ui, text);
                }
            }
            _ => {}
        }
    }

    fn change_password(&mut self, ui: &VaultWindow) {
        let old = Zeroizing::new(ui.get_master_old().to_string());
        let new = Zeroizing::new(ui.get_master().to_string());
        if let Some(why) = bad_master(&new, &ui.get_master_again()) {
            return ui.set_error(why.into());
        }
        let data = self.data.clone();
        self.run(
            ui,
            move |v| match v {
                Some(v) => v.change_password(&old, &new, &data),
                None => Err(VaultError::Crypto),
            },
            |app, ui, r| match r {
                Ok(()) => {
                    wipe_master(ui);
                    ui.set_dialog("".into());
                    app.say(ui, tr!("Мастер-пароль изменён.", "The master password is changed.", "Майстер-пароль змінено."));
                }
                Err(e) => ui.set_error(e.message().into()),
            },
        );
    }

    fn export_key(&mut self, ui: &VaultWindow) {
        let Some(e) = self.data.get(&ui.get_selected()).cloned() else { return };
        match save_key(&favor_config::user_home().join(".ssh"), ui.get_key_file().trim(), &e.secret, &e.public_key) {
            Ok(p) => {
                ui.set_dialog("".into());
                self.say(ui, tr!("Ключ записан: {}", "The key is written: {}", "Ключ записано: {}", p.display()));
            }
            Err(why) => ui.set_error(why.into()),
        }
    }

    // ---- Files ----

    fn start_pick(&mut self, ui: &VaultWindow, what: Pick) {
        let home = favor_config::user_home();
        let first = match what {
            Pick::Csv => home.join("Downloads"),
            Pick::Key => home.join(".ssh"),
        };
        ui.set_pick_title(
            match what {
                Pick::Csv => tr!("Файл CSV из Chrome, Firefox или Bitwarden", "A CSV file from Chrome, Firefox or Bitwarden", "Файл CSV із Chrome, Firefox або Bitwarden"),
                Pick::Key => tr!("Файл закрытого ключа", "The file of the private key", "Файл закритого ключа"),
            }
            .into(),
        );
        self.pick = what;
        let icons = ui.global::<Icons>();
        let mut places: Vec<PickerPlace> = picker::places(&home)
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
        ui.set_pick_places(ModelRc::new(VecModel::from(places)));
        self.pick_go(ui, if first.is_dir() { first } else { home });
        ui.set_picking(true);
    }

    fn pick_go(&mut self, ui: &VaultWindow, dir: PathBuf) {
        self.pick_list = picker::list(&dir, match self.pick {
            Pick::Csv => &["csv"],
            Pick::Key => &[],
        });
        let rows: Vec<PickerEntry> = self.pick_list.iter().map(|e| PickerEntry { name: e.name.as_str().into(), is_dir: e.is_dir, detail: if e.is_dir { "".into() } else { picker::human(e.size).into() } }).collect();
        ui.set_pick_entries(ModelRc::new(VecModel::from(rows)));
        ui.set_pick_selected(-1);
        ui.set_pick_can_up(dir.parent().is_some());
        ui.set_pick_current(dir.to_string_lossy().as_ref().into());
        ui.set_pick_location(dir.to_string_lossy().as_ref().into());
        self.pick_dir = dir;
    }

    fn pick_take(&mut self, ui: &VaultWindow, i: i32) {
        let Some(e) = self.pick_list.get(i as usize).cloned() else { return };
        if e.is_dir {
            return self.pick_go(ui, e.path);
        }
        ui.set_picking(false);
        self.take_file(ui, e.path);
    }

    /// A file with passwords or a key: chosen in the window or given at the start.
    fn take_file(&mut self, ui: &VaultWindow, path: PathBuf) {
        let bytes = match store::read_limited(&path, import::MAX_CSV) {
            Ok(b) => b,
            Err(e) => return self.say(ui, e.message()),
        };
        let text = Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned());
        if ssh::is_private_key(&text) {
            if !(ui.get_editing() && ui.get_form().kind == 1) {
                self.begin_edit(ui, &VaultEntry::new(EntryKind::SshKey), false);
            }
            let mut f = ui.get_form();
            f.secret = text.as_str().into();
            if f.title.is_empty() {
                f.title = path.file_name().unwrap_or_default().to_string_lossy().as_ref().into();
            }
            return ui.set_form(f);
        }
        let Some(found) = import::parse(&text).filter(|_| !ui.get_editing()) else {
            let why = tr!("В этом файле нет ни паролей, ни ключа, которые можно взять.", "There are no passwords or keys in this file that can be taken.", "У цьому файлі немає ні паролів, ні ключа, які можна взяти.");
            if ui.get_editing() {
                ui.set_error(why.into());
            } else {
                self.say(ui, why);
            }
            return;
        };
        let all = found.len();
        let new = import::only_new(&self.data, found);
        let added = new.len();
        let mut data = self.data.clone();
        data.entries.extend(new);
        data.sort();
        self.commit(ui, data, move |app, ui, r| match r {
            Ok(()) => {
                ui.set_dialog_text(
                    tr!(
                        "Добавлено: {}. Уже были: {}.\n\nВ файле {} пароли лежат в открытом виде, их может прочитать любая программа. Если он больше не нужен, удалите его.",
                        "Added: {}. Already here: {}.\n\nIn the file {} the passwords are not encrypted, any program can read them. Delete it if you no longer need it.",
                        "Додано: {}. Уже були: {}.\n\nУ файлі {} паролі лежать у відкритому вигляді, їх може прочитати будь-яка програма. Якщо він більше не потрібен, видаліть його.",
                        added,
                        all - added,
                        path.display()
                    )
                    .into(),
                );
                app.imported = Some(path);
                ui.set_dialog("imported".into());
            }
            Err(e) => app.say(ui, e.message()),
        });
    }
}

fn wipe_master(ui: &VaultWindow) {
    ui.set_master("".into());
    ui.set_master_again("".into());
    ui.set_master_old("".into());
}

/// Why this cannot be the master password.
fn bad_master(pw: &str, again: &str) -> Option<String> {
    if pw.chars().count() < 8 {
        return Some(tr!("Нужно не меньше 8 знаков.", "At least 8 characters are needed.", "Потрібно не менше 8 знаків."));
    }
    if gen::strength(pw) < 2 {
        return Some(tr!("Такой пароль быстро подберут. Возьмите несколько случайных слов.", "Such a password is guessed quickly. Take several random words.", "Такий пароль швидко підберуть. Візьміть кілька випадкових слів."));
    }
    (pw != again).then(|| tr!("Пароли не совпадают.", "The passwords are not the same.", "Паролі не збігаються."))
}

/// Writes a key where `ssh` finds it; never over a file that is there.
fn save_key(dir: &Path, name: &str, private: &str, public: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.starts_with(['.', '-']) || name.contains('/') || name.chars().any(char::is_control) {
        return Err(tr!("Такое имя файла не подходит.", "This file name does not fit.", "Така назва файлу не підходить."));
    }
    let (key, half) = (dir.join(name), dir.join(format!("{name}.pub")));
    if [&key, &half].iter().any(|p| p.symlink_metadata().is_ok()) {
        return Err(tr!("Файл с таким именем уже есть. Возьмите другое имя.", "There is a file with this name already. Take another name.", "Файл із такою назвою вже є. Візьміть іншу назву."));
    }
    let write = || -> std::io::Result<()> {
        store::private_dir(dir)?;
        store::write_new_private(&key, private.as_bytes())?;
        if !public.is_empty() {
            store::write_new_private(&half, format!("{public}\n").as_bytes())?;
        }
        Ok(())
    };
    write().map(|()| key.clone()).map_err(|e| VaultError::Io(e).message())
}

fn wire(ui: &VaultWindow) {
    macro_rules! on {
        ($on:ident, $app:ident, $ui:ident $(, $arg:ident)* => $body:expr) => {
            ui.$on(move |$($arg),*| { with(|$app, $ui| $body); })
        };
    }
    ui.on_rate(|p| i32::from(gen::strength(&p)));
    on!(on_create, app, ui => app.create(ui));
    on!(on_unlock, app, ui => app.unlock(ui, false));
    on!(on_use_previous, app, ui => app.unlock(ui, true));
    on!(on_lock, app, ui => app.lock(ui));
    on!(on_search, app, ui => app.list(ui));
    on!(on_select, app, ui, id => if app.may_leave(ui) { app.select(ui, &id) });
    on!(on_step, app, ui, by => app.step(ui, by));
    on!(on_reveal, app, ui => app.reveal(ui));
    on!(on_copy, app, ui, what => app.copy(ui, &what));
    on!(on_open_url, app, ui => app.open_url(ui));
    on!(on_new_entry, app, ui, kind => if app.may_leave(ui) { app.begin_edit(ui, &VaultEntry::new(kind_of(kind)), false) });
    on!(on_edit, app, ui => if let Some(e) = app.data.get(&ui.get_selected()).cloned() { app.begin_edit(ui, &e, false) });
    on!(on_save, app, ui => app.save(ui));
    on!(on_cancel_edit, app, ui => app.cancel_edit(ui));
    on!(on_generate, app, ui => app.generate(ui));
    on!(on_dialog_accept, app, ui => app.accept(ui));
    on!(on_import_csv, app, ui => if app.may_leave(ui) { app.start_pick(ui, Pick::Csv) });
    on!(on_pick_key, app, ui => app.start_pick(ui, Pick::Key));
    on!(on_pick_go, app, ui, p => app.pick_go(ui, PathBuf::from(p.as_str())));
    on!(on_pick_up, app, ui => if let Some(p) = app.pick_dir.parent().map(Path::to_path_buf) { app.pick_go(ui, p) });
    on!(on_pick_open, app, ui, i => app.pick_take(ui, i));
    on!(on_pick_accept, app, ui => app.pick_take(ui, ui.get_pick_selected()));
    on!(on_ask_options, app, ui => {
        let near = |list: &[u32; 4], v: u32| list.iter().position(|&x| x >= v).unwrap_or(3) as i32;
        ui.set_lock_choice(near(&LOCK_MINUTES, app.data.options.lock_minutes));
        ui.set_clear_choice(near(&CLEAR_SECONDS, app.data.options.clear_seconds));
        ui.set_locks_with_screen(guard::knows_screen_lock());
        ui.set_dialog("options".into());
    });
}

/// The passwords belong to the person: started by a system window as root, the program goes on as
/// them, so its files are theirs and it has no more rights than they do.
fn become_the_person() {
    use std::os::unix::process::CommandExt;
    const BOX: &str = "/usr/bin/favor-box";
    // SAFETY: geteuid is always safe.
    if unsafe { libc::geteuid() } == 0 && favor_config::session_account().is_some() && Path::new(BOX).exists() {
        if let Ok(me) = std::env::current_exe() {
            let e = std::process::Command::new(BOX).args(["as-user", "--"]).arg(me).args(std::env::args_os().skip(1)).exec();
            eprintln!("favor-vault: {e}");
            std::process::exit(1);
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    guard::harden();
    let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    match args.get(1).map(String::as_str) {
        Some("genpass") => {
            let n = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(24);
            println!("{}", gen::password(n, gen::Kinds::ALL).map_err(|e| e.message())?);
            return Ok(());
        }
        Some("--screenshots") => return shots::render(Path::new(args.get(2).map_or(".", String::as_str))),
        _ => {}
    }
    become_the_person();
    // SAFETY: the mask of this process; every file it makes is private.
    unsafe { libc::umask(0o077) };

    favor_ui::prefer_software_renderer();
    let settings = Settings::load(&favor_config::favor_root());
    let ui = VaultWindow::new()?;
    favor_ui::init_app("favor-vault", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(theme, &settings);
    favor_ui::follow_settings!(ui, Theme);

    let (mut app, worker) = App::new(&ui, vault_path());
    app.pending = std::env::args_os().nth(1).map(PathBuf::from).filter(|p| p.is_file());
    app.show_gate(&ui);
    APP.with(|a| *a.borrow_mut() = Some(app));
    wire(&ui);

    {
        use slint::winit_030::winit::event::WindowEvent;
        use slint::winit_030::{EventResult, WinitWindowAccessor};
        ui.window().on_winit_window_event(|_, event| {
            if matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::CursorMoved { .. } | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } | WindowEvent::Touch(_) | WindowEvent::Ime(_)) {
                with(|app, _| app.watch.touch());
            }
            EventResult::Propagate
        });
    }
    ui.window().on_close_requested(|| {
        let stay = with(|app, ui| {
            app.closing = app.dirty(ui);
            if app.closing {
                ui.set_dialog("discard".into());
            }
            app.closing
        });
        if stay == Some(true) {
            slint::CloseRequestResponse::KeepWindowShown
        } else {
            slint::CloseRequestResponse::HideWindow
        }
    });
    ui.run()?;

    // The clipboard is cleared and a save that is still running ends before the program does.
    drop(APP.with(|a| a.borrow_mut().take()));
    let _ = worker.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses_are_opened() {
        assert_eq!(web_address("https://a.org/x").as_deref(), Some("https://a.org/x"));
        assert_eq!(web_address("mail.example.org").as_deref(), Some("https://mail.example.org"));
        for bad in ["", "file:///etc/passwd", "javascript:alert(1)", "steam://run/1", "--help", "localhost", "a.org --x", "x.y:z"] {
            assert_eq!(web_address(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_key_is_never_written_over_another() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(".ssh");
        let p = save_key(&dir, "home server", "PRIVATE", "public").unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(save_key(&dir, "home server", "OTHER", "").is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "PRIVATE");
        for bad in ["", "../x", ".hidden", "a/b", "-o", "a\nb"] {
            assert!(save_key(&dir, bad, "P", "").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_weak_or_mistyped_master_password_is_not_taken() {
        assert!(bad_master("short", "short").is_some());
        assert!(bad_master("password123", "password123").is_some());
        assert!(bad_master("tram lemon quiet orbit", "tram lemon quiet orbti").is_some());
        assert!(bad_master("tram lemon quiet orbit", "tram lemon quiet orbit").is_none());
    }
}
