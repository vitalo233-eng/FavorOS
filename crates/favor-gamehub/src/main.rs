//! FavorOS Games window. `favor-gamehub --screenshots DIR` draws pictures without a display.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use favor_config::tr;
use favor_gamehub::*;
use slint::{ComponentHandle, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

slint::include_modules!();

static SAVE_LOCK: Mutex<()> = Mutex::new(());

struct App {
    ui: slint::Weak<GameHubWindow>,
    games: RefCell<Vec<Game>>,
    record: RefCell<PlayRecord>,
    /// The record could not be read: nothing is written over it.
    record_error: Option<String>,
    record_path: PathBuf,
    /// `None`: as in Settings; then "auto" and the cards.
    gpu_choices: Vec<(Option<String>, String)>,
    gpu_index: Cell<usize>,
    loaded: Cell<bool>,
    /// Pictures that were found, by game; the tile shows the letter until its picture arrives.
    art: RefCell<HashMap<String, (slint::Image, bool)>>,
}

fn source_filter(tab: i32) -> Option<Source> {
    match tab {
        1 => Some(Source::Steam),
        2 => Some(Source::Windows),
        3 => Some(Source::Linux),
        4 => Some(Source::Android),
        _ => None,
    }
}

fn ago_text(now: i64, then: i64) -> String {
    match ago_words(now, then) {
        None => tr!("ещё не запускалась", "not played yet", "ще не запускалась"),
        Some((0, _)) => tr!("только что", "just now", "щойно"),
        Some((1, n)) => tr!("{} мин назад", "{} min ago", "{} хв тому", n),
        Some((2, n)) => tr!("{} ч назад", "{} h ago", "{} год тому", n),
        Some((3, n)) => tr!("{} дн. назад", "{} days ago", "{} дн. тому", n),
        Some((_, n)) => tr!("{} мес. назад", "{} months ago", "{} міс. тому", n),
    }
}

impl App {
    fn status(&self, text: String, error: bool) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_status(text.into());
            ui.set_status_error(error);
        }
    }

    fn refresh(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let now = favor_calendar::now_unix_secs();
        let games = self.games.borrow();
        let record = self.record.borrow();
        let rows: Vec<GameRow> = filter(&games, source_filter(ui.get_tab()), ui.get_query().as_str())
            .into_iter()
            .map(|g| {
                let art = self.art.borrow().get(&g.id).cloned();
                GameRow {
                    id: g.id.as_str().into(),
                    title: g.title.as_str().into(),
                    source: g.source.label().into(),
                    detail: ago_text(now, g.last_played).into(),
                    favorite: record.is_favorite(&g.id),
                    letter: g.title.chars().next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default().into(),
                    has_art: art.is_some(),
                    cover: art.as_ref().is_some_and(|a| a.1),
                    art: art.map(|a| a.0).unwrap_or_default(),
                }
            })
            .collect();
        let empty = if games.is_empty() {
            tr!(
                "Игр не найдено. Здесь появятся игры Steam и игры из Магазина (Windows, Android, Linux), как только они будут установлены.",
                "No games found. Steam games and games from the Store (Windows, Android, Linux) appear here once they are installed.",
                "Ігор не знайдено. Тут з'являться ігри Steam та ігри з Магазину (Windows, Android, Linux), щойно їх буде встановлено."
            )
        } else {
            tr!("Ничего не найдено.", "Nothing found.", "Нічого не знайдено.")
        };
        ui.set_empty_text(empty.into());
        ui.set_games(ModelRc::new(VecModel::from(rows)));
        ui.set_loading(!self.loaded.get());
        ui.set_has_gpu_choice(self.gpu_choices.len() > 1);
        let label = &self.gpu_choices[self.gpu_index.get()].1;
        ui.set_gpu_text(tr!("Видеокарта: {}", "Graphics card: {}", "Відеокарта: {}", label).into());
    }

    fn persist(&self) {
        if let Some(why) = &self.record_error {
            self.status(tr!("Файл с вашими играми не прочитан ({}); отметки не сохраняются.", "Your games file could not be read ({}); marks are not saved.", "Файл з вашими іграми не прочитано ({}); позначки не зберігаються.", why), true);
            return;
        }
        let (rec, path) = (self.record.borrow().clone(), self.record_path.clone());
        let weak = self.ui.clone();
        std::thread::spawn(move || {
            let _g = SAVE_LOCK.lock();
            if let Err(e) = rec.save(&path) {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_status(tr!("Не удалось сохранить: {}", "Could not save: {}", "Не вдалося зберегти: {}", e).into());
                        ui.set_status_error(true);
                    }
                });
            }
        });
    }

    fn play(self: &Rc<Self>, id: &str) {
        let Some(game) = self.games.borrow().iter().find(|g| g.id == id).cloned() else { return };
        let choice = self.gpu_choices[self.gpu_index.get()].0.clone();
        match start(&game, choice.as_deref()) {
            Err(e) => self.status(tr!("«{}» не запустилась: {}", "\"{}\" did not start: {}", "«{}» не запустилась: {}", game.title, e), true),
            Ok(mut child) => {
                self.status(tr!("Запускаю «{}»…", "Starting \"{}\"…", "Запускаю «{}»…", game.title), false);
                self.record.borrow_mut().started(&game.id, favor_calendar::now_unix_secs());
                if let Some(g) = self.games.borrow_mut().iter_mut().find(|g| g.id == game.id) {
                    g.last_played = favor_calendar::now_unix_secs();
                }
                self.persist();
                self.refresh();
                // A game that ends within seconds with an error did not really start: say so.
                let (weak, title) = (self.ui.clone(), game.title.clone());
                std::thread::spawn(move || {
                    let begun = Instant::now();
                    loop {
                        match child.try_wait() {
                            Ok(Some(st)) => {
                                if !st.success() {
                                    let code = st.code().map(|c| c.to_string()).unwrap_or_else(|| tr!("сигнал", "signal", "сигнал"));
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(ui) = weak.upgrade() {
                                            ui.set_status(tr!("«{}» закрылась сразу после запуска (код: {}).", "\"{}\" closed right after the start (code: {}).", "«{}» закрилась одразу після запуску (код: {}).", title, code).into());
                                            ui.set_status_error(true);
                                        }
                                    });
                                }
                                return;
                            }
                            Ok(None) if begun.elapsed() > Duration::from_secs(6) => {
                                // Still running: it started. Wait without reporting so it does not stay a zombie.
                                let _ = child.wait();
                                return;
                            }
                            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                            Err(_) => return,
                        }
                    }
                });
            }
        }
    }
}

fn gpu_choices() -> Vec<(Option<String>, String)> {
    let mut v = vec![(None, tr!("как в настройках", "as in Settings", "як у налаштуваннях"))];
    for (id, name) in favor_config::gpu::choices(&favor_config::gpu::list()) {
        let label = if id == "auto" { tr!("автоматически", "automatic", "автоматично") } else { name };
        v.push((Some(id), label));
    }
    if v.len() == 1 {
        v.clear();
        v.push((None, String::new()));
    }
    v
}

fn make_app(ui: &GameHubWindow, record: Result<PlayRecord, std::io::Error>, path: PathBuf) -> Rc<App> {
    let (record, err) = match record {
        Ok(r) => (r, None),
        Err(e) => (PlayRecord::default(), Some(e.to_string())),
    };
    Rc::new(App {
        ui: ui.as_weak(),
        games: RefCell::new(Vec::new()),
        record: RefCell::new(record),
        record_error: err,
        record_path: path,
        gpu_choices: gpu_choices(),
        gpu_index: Cell::new(0),
        loaded: Cell::new(false),
        art: RefCell::new(HashMap::new()),
    })
}

fn scan_in_thread(app: &Rc<App>) {
    let (record, weak_app) = (app.record.borrow().clone(), Rc::downgrade(app));
    let lang = favor_config::i18n::lang().to_string();
    let (tx, rx) = std::sync::mpsc::channel::<Vec<Game>>();
    std::thread::spawn(move || {
        let games = scan_all(&favor_config::user_home(), &favor_fileops::apps::default_desktop_dirs(), &lang, &record);
        let _ = tx.send(games);
    });
    // Checked from the window's thread; the scan itself never blocks it.
    let timer = Rc::new(slint::Timer::default());
    let t2 = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
        if let Ok(games) = rx.try_recv() {
            if let Some(app) = weak_app.upgrade() {
                *app.games.borrow_mut() = games.clone();
                app.loaded.set(true);
                app.refresh();
                load_art_in_thread(&app, games);
            }
            t2.stop();
        }
    });
    std::mem::forget(timer);
}

/// Covers and icons are read and scaled off the window's thread and appear as they come.
fn load_art_in_thread(app: &Rc<App>, games: Vec<Game>) {
    let (tx, rx) = std::sync::mpsc::channel::<(String, Art)>();
    std::thread::spawn(move || {
        let home = favor_config::user_home();
        for g in games {
            let Some((path, kind)) = art_for(&g, &home) else { continue };
            let max = if kind == ArtKind::Cover { (300, 420) } else { (256, 256) };
            if let Some(a) = load_art(&path, kind, max) {
                if tx.send((g.id, a)).is_err() {
                    return;
                }
            }
        }
    });
    let weak = Rc::downgrade(app);
    let timer = Rc::new(slint::Timer::default());
    let t2 = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), move || {
        let Some(app) = weak.upgrade() else { return t2.stop() };
        let mut got = false;
        loop {
            match rx.try_recv() {
                Ok((id, a)) => {
                    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&a.rgba, a.width, a.height);
                    let img = if a.premultiplied { slint::Image::from_rgba8_premultiplied(buf) } else { slint::Image::from_rgba8(buf) };
                    app.art.borrow_mut().insert(id, (img, a.kind == ArtKind::Cover));
                    got = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    t2.stop();
                    break;
                }
            }
        }
        if got {
            app.refresh();
        }
    });
    std::mem::forget(timer);
}

fn wire(ui: &GameHubWindow, app: &Rc<App>) {
    let a = app.clone();
    ui.on_filter_changed(move |_, _| {
        if let Some(ui) = a.ui.upgrade() {
            ui.set_focus_index(-1);
        }
        a.refresh();
    });
    let a = app.clone();
    ui.on_play(move |id| a.play(id.as_str()));
    let a = app.clone();
    ui.on_star(move |id| {
        a.record.borrow_mut().toggle_favorite(id.as_str());
        let rec = a.record.borrow().clone();
        a.games.borrow_mut().sort_by(|x, y| rec.is_favorite(&y.id).cmp(&rec.is_favorite(&x.id)).then_with(|| x.title.to_lowercase().cmp(&y.title.to_lowercase())));
        a.persist();
        a.refresh();
    });
    let a = app.clone();
    ui.on_cycle_gpu(move || {
        a.gpu_index.set((a.gpu_index.get() + 1) % a.gpu_choices.len());
        a.refresh();
    });
    let a = app.clone();
    ui.on_rescan(move || {
        a.loaded.set(false);
        a.refresh();
        scan_in_thread(&a);
    });
}

fn run_window() {
    let path = PlayRecord::default_path();
    let ui = GameHubWindow::new().expect("GameHubWindow");
    favor_ui::init_app("favor-gamehub", favor_config::i18n::lang());
    favor_ui::follow_settings!(&ui, Theme);
    let app = make_app(&ui, PlayRecord::load(&path), path);
    wire(&ui, &app);
    app.refresh();
    if let Some(why) = &app.record_error {
        app.status(tr!("Файл с вашими играми не прочитан ({}); он не будет изменён.", "Your games file could not be read ({}); it will not be changed.", "Файл з вашими іграми не прочитано ({}); його не буде змінено.", why), true);
    }
    scan_in_thread(&app);
    let _ = ui.run();
}

mod shots {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn frame(window: &MinimalSoftwareWindow, w: u32, h: u32, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let mut img = image::RgbaImage::new(w, h);
        for (px, c) in img.pixels_mut().zip(buf.iter()) {
            *px = image::Rgba([c.red, c.green, c.blue, 255]);
        }
        img.save(path)?;
        Ok(())
    }

    pub fn render_all(out: &Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(out)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        favor_ui::apply_language("ru");
        let now = favor_calendar::now_unix_secs();
        let g = |id: &str, t: &str, s, ago: i64| Game { id: id.into(), title: t.into(), source: s, last_played: if ago < 0 { 0 } else { now - ago }, icon: String::new(), exec: "x".into(), terminal: false };
        let games = vec![
            g("steam:1", "Half-Life 2", Source::Steam, 3 * 86_400),
            g("a", "Ведьмак 3", Source::Windows, 7200),
            g("b", "SuperTux", Source::Linux, -1),
            g("c", "Cats Cradle", Source::Android, 600),
        ];
        let mut record = PlayRecord::default();
        record.toggle_favorite("a");
        for (dark, name, w, h) in [(true, "dark", 860u32, 600u32), (false, "light", 860, 600), (true, "narrow-dark", 420, 760), (false, "narrow-light", 420, 760)] {
            let ui = GameHubWindow::new()?;
            ui.global::<Theme>().set_animations(false);
            ui.global::<Theme>().set_dark(dark);
            let app = make_app(&ui, Ok(record.clone()), PathBuf::new());
            *app.games.borrow_mut() = games.clone();
            app.loaded.set(true);
            // Pictures made for the shot: two covers, one icon, one tile with only its letter.
            let paint = |w: u32, h: u32, a: [u8; 3], b: [u8; 3]| {
                let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
                for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
                    let t = (i as u32 / w) as f32 / h as f32;
                    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
                    *px = Rgba8Pixel { r: mix(a[0], b[0]), g: mix(a[1], b[1]), b: mix(a[2], b[2]), a: 255 };
                }
                slint::Image::from_rgba8(buf)
            };
            app.art.borrow_mut().insert("steam:1".into(), (paint(300, 420, [250, 120, 40], [60, 20, 90]), true));
            app.art.borrow_mut().insert("a".into(), (paint(300, 420, [40, 120, 90], [10, 30, 50]), true));
            app.art.borrow_mut().insert("c".into(), (paint(128, 128, [240, 200, 60], [230, 90, 60]), false));
            app.refresh();
            window.set_size(slint::PhysicalSize::new(w, h));
            ui.show()?;
            frame(&window, w, h, &out.join(format!("games-{name}.png")))?;
            ui.hide()?;
        }
        Ok(())
    }
}

fn main() {
    favor_ui::prefer_software_renderer();
    favor_config::i18n::init_from_settings();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let out = PathBuf::from(args.get(i + 1).map(String::as_str).unwrap_or("."));
        if let Err(e) = shots::render_all(&out) {
            eprintln!("favor-gamehub: {e}");
            std::process::exit(1);
        }
        return;
    }
    run_window();
}
