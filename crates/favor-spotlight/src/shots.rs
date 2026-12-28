//! `--screenshots DIR`: the bar drawn without a window, with made-up contents.

use super::*;
use favor_spotlight::desktop::{Clip, OpenWindow};
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        CLOCK.with(|c| c.get())
    }
}

thread_local! {
    static CLOCK: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

const W: u32 = 700;
const H: u32 = 520;

fn save(window: &MinimalSoftwareWindow, path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let mut buf = vec![PremultipliedRgbaColor::default(); (W * H) as usize];
    for _ in 0..3 {
        CLOCK.with(|c| c.set(c.get() + Duration::from_millis(600)));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| drop(r.render(&mut buf, W as usize)));
    }
    let mut img = image::RgbaImage::new(W, H);
    for (p, c) in img.pixels_mut().zip(&buf) {
        // Over a grey desktop, to see the corners.
        let a = u32::from(c.alpha);
        let mix = |v: u8| (u32::from(v) + 110 * (255 - a) / 255).min(255) as u8;
        *p = image::Rgba([mix(c.red), mix(c.green), mix(c.blue), 255]);
    }
    img.save(path)?;
    Ok(())
}

pub fn render(dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e:?}"))?;
    let ui = SpotlightWindow::new()?;
    favor_ui::apply_language("ru");
    window.set_size(slint::PhysicalSize::new(W, H));
    ui.show()?;
    let state = STATE.with(Rc::clone);
    let demo = tempdir(dir);
    for f in ["Документы/Отчёт за год.pdf", "Документы/Фото/отпуск.png", "Музыка/Отражение.flac", "Документы/Отчёты/Черновик.txt"] {
        let p = demo.join(f);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(p, "x")?;
    }
    let files = FileSearch::new(vec![demo.clone()]);
    files.refresh_if_stale();
    while !files.is_ready() {
        std::thread::sleep(Duration::from_millis(5));
    }
    {
        let mut s = state.borrow_mut();
        let app = |id: &str, name: &str, sub: &str| apps::parse_desktop(id, &format!("[Desktop Entry]\nType=Application\nName={name}\nGenericName={sub}\nExec={id}\nIcon={id}\n"), "ru").unwrap();
        s.index.apps = vec![
            app("firefox", "Firefox", "Браузер"),
            app("favor-files", "Файлы", "Папки и диски"),
            app("favor-text", "Текст", "Редактор текста"),
            app("telegram", "Telegram", "Переписка"),
            app("otter", "Отто", "Планировщик"),
        ];
        s.index.windows = vec![
            OpenWindow { id: 1, app_id: "firefox".into(), title: "Погода в Киеве — Firefox".into(), minimized: false, ..Default::default() },
            OpenWindow { id: 2, app_id: "telegram".into(), title: "Рабочая группа".into(), minimized: true, ..Default::default() },
        ];
        s.index.clips = vec![Clip { id: 1, text: "Отправить счёт до пятницы".into(), pinned: true }, Clip { id: 2, text: "https://example.com/very/long/address/with/many/parts?and=more&even=more&things=here".into(), pinned: false }];
        s.index.profiles = favor_config::profiles::builtin_profiles().iter().map(|p| (p.id.clone(), p.shown_name())).collect();
        s.index.files = Some(files);
        s.index.favor_root = PathBuf::from("/nowhere");
        for (i, id) in ["favor-files", "telegram", "favor-text"].iter().enumerate() {
            s.index.history.used(id, 100 + i as u64);
        }
        // Real icons of this repository stand in for the installed ones.
        let icons = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/icons");
        for id in ["favor-files", "favor-text"] {
            if let Some(f) = ["svg", "png"].iter().map(|e| icons.join(format!("{id}.{e}"))).find(|f| f.is_file()) {
                s.icon_files.insert(id.to_string(), f);
            }
        }
    }
    for dark in [true, false] {
        let t = ui.global::<Theme>();
        t.set_dark(dark);
        let tone = if dark { "dark" } else { "light" };
        for (name, query, scope, current) in [("rest", "", 0, 0), ("search", "отч", 0, 1), ("calc", "1250 + 20%", 0, 0), ("clip", "", 5, 1), ("settings", "", 4, 3), ("nothing", "ъъъ", 0, 0)] {
            ui.set_query(query.into());
            ui.set_scope(scope);
            ui.set_current(0);
            ui.set_problem(if name == "clip" { "Рабочий стол не отвечает.".into() } else { "".into() });
            refresh(&ui, &state);
            ui.set_current(current);
            save(&window, PathBuf::from(dir).join(format!("spotlight-{name}-{tone}.png")))?;
        }
        t.set_touch(true);
        t.set_finger(1.0);
        ui.set_query("отч".into());
        refresh(&ui, &state);
        save(&window, PathBuf::from(dir).join(format!("spotlight-touch-{tone}.png")))?;
        t.set_touch(false);
        t.set_finger(0.0);
    }
    let _ = std::fs::remove_dir_all(&demo);
    Ok(())
}

fn tempdir(dir: &str) -> PathBuf {
    PathBuf::from(dir).join(format!(".demo-{}", std::process::id()))
}
