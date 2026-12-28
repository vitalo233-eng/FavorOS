//! `--screenshots DIR`: every page drawn without a device, with made-up contents.

use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};

struct Offscreen(Rc<MinimalSoftwareWindow>);

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

pub fn render(dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e:?}"))?;
    let scale = 1.5;
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
    if std::env::var_os("FAVOR_SHOTS_MENU").is_some() {
        return menu(dir, &window, scale);
    }
    let (to, _jobs) = channel::<Job>();
    let app = app(Rescue::new()?, None, Post { to, wake: None }, Rc::default(), Feeler::none(), Rc::default());
    app.ui.set_has_brightness(true);
    app.ui.set_has_light(true);
    app.ui.set_auto_brightness(true);
    app.ui.set_has_sound(true);
    app.ui.set_has_turn(true);
    app.ui.set_auto_turn(true);
    app.ui.set_battery(76);
    let ui = &app.ui;
    app.speak(&std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "ru".into()));
    ui.set_device("Xiaomi 12".into());
    ui.set_supported(true);
    ui.set_has_recovery_place(true);
    ui.set_mark(draw::mark((112.0 * scale) as u32));
    ui.show()?;
    for (shape, lw, lh) in [("phone", 432u32, 960u32), ("wide", 1280, 800), ("tall", 800, 1280)] {
        let (w, h) = ((lw as f32 * scale) as u32, (lh as f32 * scale) as u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.set_backdrop(draw::backdrop(w, h));
        let save = |name: &str| -> Result<(), Box<dyn std::error::Error>> {
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            for _ in 0..4 {
                // A page comes in by steps of a timer.
                for _ in 0..60 {
                    CLOCK.set(CLOCK.get() + Duration::from_millis(40));
                    slint::platform::update_timers_and_animations();
                }
                window.request_redraw();
                window.draw_if_needed(|r| drop(r.render(&mut buf, w as usize)));
            }
            let raw: Vec<u8> = buf.iter().flat_map(|c| [c.red, c.green, c.blue]).collect();
            image::RgbImage::from_raw(w, h, raw).ok_or("size")?.save(PathBuf::from(dir).join(format!("{shape}-{name}.png")))?;
            Ok(())
        };
        ui.set_sheet(Sheet::None);
        ui.set_network("".into());
        ui.set_page(Page::Home);
        app.show_found(Found { size: 111 << 30, ..Found::default() });
        save("home-empty")?;
        app.show_found(Found { ours: true, version: Some("0.6.99".into()), previous: Some("0.6.97".into()), free: 90 << 30, size: 111 << 30, ..Found::default() });
        ui.set_network("Home 5G".into());
        save("home")?;
        ui.set_drawer(true);
        save("settings")?;
        ui.set_drawer(false);
        app.show_found(Found { ours: true, unfinished: true, undo: true, free: 90 << 30, size: 111 << 30, ..Found::default() });
        ui.set_page(Page::Home);
        save("home-unfinished")?;
        app.show_found(Found { ours: true, version: Some("0.6.99".into()), previous: Some("0.6.97".into()), free: 90 << 30, size: 111 << 30, ..Found::default() });
        ui.set_page(Page::Copies);
        app.show_copies(Vec::new());
        save("copies-none")?;
        app.show_copies(copies::made_up());
        save("copies")?;
        ui.set_copy(0);
        ui.set_sheet(Sheet::Copy);
        save("copy")?;
        ui.set_sheet(Sheet::CopyAnew);
        save("copy-anew")?;
        ui.set_sheet(Sheet::CopyDelete);
        save("copy-delete")?;
        ui.set_sheet(Sheet::None);
        ui.set_page(Page::Place);
        app.show_rooms(34 << 30, vec![
            copies::Room { place: copies::Place::Volume("sda1".into()), free: 112 << 30, label: "SanDisk Ultra".into() },
            copies::Room { place: copies::Place::Volume("sdb1".into()), free: 3 << 30, label: String::new() },
            copies::Room { place: copies::Place::Inside, free: 61 << 30, label: String::new() },
        ]);
        save("place")?;
        app.steps.set(copies::MAKING.len() as i32);
        app.said(Say::Step { number: 2, name: copies::MAKING[2](), stoppable: true });
        app.said(Say::Progress { done: 9 << 30, total: 34 << 30, speed: 180 << 20 });
        save("copying")?;
        app.said(Say::Over(Ok(tr!("Копия FavorOS {0} готова и проверена: {1}", "The copy of FavorOS {0} is made and checked: {1}", "Копія FavorOS {0} готова й перевірена: {1}", "0.6.99", mb(19 << 30)))));
        save("copied")?;
        ui.set_page(Page::Source);
        ui.set_offered("FavorOS 0.7.0 Uno · 1.5 GB".into());
        save("source")?;
        let (systems, all) = drives();
        app.show_outside(systems, all);
        save("source-drives")?;
        ui.set_page(Page::Target);
        save("target")?;
        app.target.replace(Target::Drive("sda".into()));
        app.show_target();
        ui.set_page(Page::Source);
        save("source-stick")?;
        ui.set_sheet(Sheet::Erase);
        save("erase-stick")?;
        ui.set_sheet(Sheet::None);
        ui.set_page(Page::Home);
        app.show_found(Found { size: 111 << 30, ..Found::default() });
        ui.set_countdown(7);
        save("home-outside")?;
        ui.set_countdown(-1);
        app.show_outside(Vec::new(), Vec::new());
        app.show_found(Found { ours: true, version: Some("0.6.99".into()), previous: Some("0.6.97".into()), free: 90 << 30, size: 111 << 30, ..Found::default() });
        ui.set_page(Page::Source);
        ui.set_sheet(Sheet::Erase);
        save("erase")?;
        ui.set_sheet(Sheet::None);
        ui.set_page(Page::Wifi);
        ui.set_networks(model([("Home 5G", 4, true, true), ("Кафе «Весна»", 3, false, false), ("TP-Link_2.4", 2, true, false), ("東京カフェ", 1, true, false)].map(|(n, bars, secured, joined)| Network { name: n.into(), bars, secured, joined }).to_vec()));
        save("wifi")?;
        ui.set_page(Page::Password);
        ui.set_chosen("TP-Link_2.4".into());
        ui.set_password("secret123".into());
        save("password")?;
        app.said(Say::Address { places: vec!["192.168.1.50".into(), cable::ADDRESS.into()], code: "482913".into() });
        save("address")?;
        app.said(Say::Stage(Stage::Fetch));
        app.said(Say::Progress { done: 640 << 20, total: 1500 << 20, speed: 24 << 20 });
        save("work")?;
        ui.set_unsigned_version("0.7.0".into());
        ui.set_sheet(Sheet::Unsigned);
        save("unsigned")?;
        app.said(Say::Done { version: "0.7.0".into(), packed: true });
        save("done")?;
        app.said(Say::Failed(pick("Сеть не выдала адрес", "The network gave no address", "Мережа не надала адреси").into()));
        save("failed")?;
        ui.set_page(Page::Language);
        save("language")?;
        ui.set_page(Page::Home);
        ui.set_sheet(Sheet::Power);
        save("power")?;
    }
    Ok(())
}

fn drives() -> (Vec<System>, Vec<Drive>) {
    let system = |node: &str, version: &str, name: &str| System { node: node.into(), id: node.into(), version: version.into(), name: name.into() };
    let drive = |node: &str, name: &str, size: u64, ours: bool| Drive { node: node.into(), name: name.into(), size, ours };
    (
        vec![system("mmcblk0p1", "0.7.4", "SD128"), system("sda1", "0.7.2", "SanDisk Ultra")],
        vec![drive("mmcblk0", "SD128", 119 << 30, true), drive("sda", "SanDisk Ultra", 57 << 30, true), drive("sdb", "", 7 << 30, false)],
    )
}

/// The menu at the start: `FAVOR_SHOTS_MENU=1`.
fn menu(dir: &str, window: &Rc<MinimalSoftwareWindow>, scale: f32) -> Result<(), Box<dyn std::error::Error>> {
    let ui = Start::new()?;
    favor_ui::apply_language(&std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "ru".into()));
    start::dress(&ui);
    ui.set_mark(draw::mark((104.0 * scale) as u32));
    ui.show()?;
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    let own = Found { ours: true, version: Some("0.7.3".into()), ..Found::default() };
    let last = Found { start_from: Some(("sda1".into(), "SanDisk Ultra".into())), ..own.clone() };
    let (all, _) = drives();
    let contents = [("one", start::rows(&own, &[])), ("two", start::rows(&own, &all[1..])), ("three", start::rows(&last, &all)), ("missing", start::rows(&last, &[]))];
    for (shape, lw, lh) in [("phone", 432u32, 960u32), ("side", 960, 432), ("wide", 1280, 800)] {
        let (w, h) = ((lw as f32 * scale) as u32, (lh as f32 * scale) as u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        start::fit(&ui);
        for (what, rows) in &contents {
            start::list(&ui, rows);
            ui.set_searching(*what == "missing");
            start::show(&ui, 3.4, 5.0);
            // The movement at the end is the same whatever the list holds.
            let steps: &[(&str, i32)] = if *what == "one" { &[("menu", 60), ("leaving", 4), ("left", 20)] } else { &[("menu", 60)] };
            for (name, steps) in steps {
                ui.set_leaving(*name != "menu");
                let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
                for _ in 0..*steps {
                    CLOCK.set(CLOCK.get() + Duration::from_millis(40));
                    slint::platform::update_timers_and_animations();
                    window.request_redraw();
                    window.draw_if_needed(|r| drop(r.render(&mut buf, w as usize)));
                }
                let raw: Vec<u8> = buf.iter().flat_map(|c| [c.red, c.green, c.blue]).collect();
                image::RgbImage::from_raw(w, h, raw).ok_or("size")?.save(PathBuf::from(dir).join(format!("start-{shape}-{what}-{name}.png")))?;
            }
        }
    }
    Ok(())
}
