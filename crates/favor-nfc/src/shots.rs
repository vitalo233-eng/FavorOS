//! `--screenshots DIR`: the window drawn without a desktop, with made-up tags.

use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use std::rc::Rc;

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

fn save(window: &MinimalSoftwareWindow, (w, h): (u32, u32), path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    window.set_size(slint::PhysicalSize::new(w, h));
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    for _ in 0..4 {
        CLOCK.with(|c| c.set(c.get() + Duration::from_millis(400)));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| drop(r.render(&mut buf, w as usize)));
    }
    let raw: Vec<u8> = buf.iter().flat_map(|c| [c.red, c.green, c.blue]).collect();
    image::RgbImage::from_raw(w, h, raw).ok_or("size")?.save(path)?;
    Ok(())
}

pub fn render(dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e:?}"))?;
    let ui = NfcWindow::new()?;
    let lang = std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "ru".into());
    favor_ui::apply_language(&lang);
    favor_config::i18n::set_lang(&lang);
    ui.show()?;
    let link = Content::Link { url: "https://bank.example@evil.example/login".into(), title: "Скидка 50 %".into() };
    let net = Content::Wifi { name: "Дача 5G".into(), password: "a good password".into(), kind: WifiKind::Personal };
    let person = Content::Contact(Contact { name: "Леся Українка".into(), phones: vec!["+380441234567".into()], mails: vec!["lesia@example.com".into()], company: "Поезія".into(), ..Contact::default() });
    let tag = |all: &[Content]| Tag { kind: favor_nfcore::Kind::Type2, room: 492, writable: true, lockable: true, broken: false, message: ndef::build(&all.iter().filter_map(|c| content::write(c).ok()).collect::<Vec<_>>()), token: String::new() };
    let card = Tag { kind: favor_nfcore::Kind::Card, room: 0, writable: false, lockable: false, broken: false, message: vec![], token: String::new() };
    let past = [link.clone(), net.clone(), Content::Text { text: "Ключ от подвала у соседей".into() }, Content::Place { lat: "50.4501".into(), lon: "30.5234".into(), name: "Майдан".into() }];
    page(|p| p.past = past.iter().enumerate().map(|(i, c)| history::Entry { at: 1_798_000_000 - i as i64 * 90_000, contents: vec![c.clone()] }).collect());
    for (dark, narrow) in [(true, true), (false, true), (true, false), (false, false)] {
        let t = ui.global::<Theme>();
        t.set_dark(dark);
        t.set_touch(narrow);
        t.set_finger(f32::from(u8::from(narrow)));
        let size = if narrow { (432, 880) } else { (900, 720) };
        let name = |n: &str| PathBuf::from(dir).join(format!("nfc-{n}-{}-{}.png", if narrow { "phone" } else { "wide" }, if dark { "dark" } else { "light" }));
        ui.set_page(0);
        ui.set_sheet(Sheet::None);
        again(&ui);
        for (n, r) in [("ready", Radio::Ready), ("off", Radio::Off), ("absent", Radio::Absent)] {
            ui.set_radio(r);
            save(&window, size, name(n))?;
        }
        ui.set_radio(Radio::Ready);
        found(&ui, tag(&[link.clone(), net.clone()]), false);
        save(&window, size, name("found"))?;
        found(&ui, tag(&[person.clone()]), false);
        ui.set_raw(true);
        save(&window, size, name("raw"))?;
        found(&ui, card.clone(), false);
        save(&window, size, name("card"))?;
        ui.set_page(1);
        ui.set_kind("wifi".into());
        ui.set_a("Дача 5G".into());
        ui.set_b("a good password".into());
        weigh(&ui);
        save(&window, size, name("write"))?;
        hold(&ui, "");
        save(&window, size, name("hold"))?;
        for (n, s) in [("occupied", Sheet::Occupied), ("done", Sheet::Done), ("lock", Sheet::Lock)] {
            ui.set_sheet_title("Дача 5G".into());
            ui.set_sheet(s);
            save(&window, size, name(n))?;
        }
        ui.set_sheet(Sheet::None);
        ui.set_page(2);
        show_past(&ui);
        save(&window, size, name("history"))?;
    }
    Ok(())
}
