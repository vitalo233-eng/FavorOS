//! `--screenshots DIR`: the windows drawn without a desktop. The numbers belong to nobody.

use super::*;
use favor_cell::contacts::{self, Book};
use favor_cell::{End, Fate, Generation, Message, Network, PastCall, Sim, State};
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use std::cell::RefCell;
use std::rc::Rc;

struct Offscreen;

thread_local! {
    static CLOCK: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    static LAST: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        LAST.with(|l| *l.borrow_mut() = Some(w.clone()));
        Ok(w)
    }
    fn duration_since_start(&self) -> Duration {
        CLOCK.with(|c| c.get())
    }
}

fn save(window: &MinimalSoftwareWindow, (w, h): (u32, u32), path: PathBuf) -> Result<(), Failed> {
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

const PEOPLE: &str = "BEGIN:VCARD\nFN:Леся Українка\nTEL;TYPE=CELL:+380440000001\nTEL;TYPE=WORK:+380440000002\nEMAIL:lesia@example.org\nNOTE:Лісова пісня\nX-FAVOROS-STARRED:1\nEND:VCARD\nBEGIN:VCARD\nFN:Тарас Шевченко\nTEL;TYPE=CELL:+380440000003\nEND:VCARD\nBEGIN:VCARD\nFN:Майстерня\nTEL;TYPE=WORK:0440000004\nEND:VCARD\nBEGIN:VCARD\nFN:Anna Smith\nTEL;TYPE=CELL:+15550100001\nEND:VCARD\n";

pub fn render(dir: &str) -> Result<(), Failed> {
    std::fs::create_dir_all(dir)?;
    slint::platform::set_platform(Box::new(Offscreen)).map_err(|e| format!("{e:?}"))?;
    let phone = PhoneWindow::new()?;
    phone.show()?;
    let pw = LAST.with(|l| l.borrow_mut().take()).ok_or("no window")?;
    let sms = MessagesWindow::new()?;
    sms.show()?;
    let mw = LAST.with(|l| l.borrow_mut().take()).ok_or("no window")?;
    let lang = std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "ru".into());
    favor_ui::apply_language(&lang);
    favor_config::i18n::set_lang(&lang);

    let book = Book { all: contacts::parse(PEOPLE).into_iter().enumerate().map(|(i, c)| contacts::Contact { id: i.to_string(), ..c }).collect() };
    let state = State { present: true, sim: Sim::Ready, network: Network::Home, operator: "Net".into(), generation: Generation::G4, bars: 3, calls: true, ..State::default() };
    let now = now();
    let call = |id: u64, number: &str, end, ago: i64, length| PastCall { id, number: number.into(), end, at: now - ago, length, seen: id != 1 };
    let past = vec![
        call(1, "+380440000001", End::Missed, 300, 0),
        call(2, "+380440000003", End::Outgoing, 4000, 183),
        call(3, "+380440000009", End::Incoming, 5000, 45),
        call(4, "+380440000009", End::Incoming, 5600, 12),
        call(5, "", End::Refused, 90_000, 0),
        call(6, "0440000004", End::Unanswered, 95_000, 0),
    ];
    let msg = |id: u64, number: &str, text: &str, fate, ago: i64| Message { id, number: number.into(), text: text.into(), at: now - ago, fate, read: id != 9 };
    let all = vec![
        msg(1, "+380440000001", "Привіт! Ти вже поставив нову систему на телефон?", Fate::Received, 90_000),
        msg(2, "+380440000001", "Так, FavorOS", Fate::Sent, 89_000),
        msg(3, "+380440000001", "І дзвінки працюють, і повідомлення. Сьогодні перевіряю, чи все приходить, коли телефон спить: екран вимкнено, а повідомлення одразу тут.", Fate::Sent, 3000),
        msg(4, "+380440000001", "Круто 🙂", Fate::Received, 2800),
        msg(5, "+380440000001", "Зателефоную ввечері", Fate::Sending, 60),
        msg(6, "+380440000001", "О сьомій", Fate::Failed, 50),
        msg(9, "Bank", "Код 0000. Нікому його не кажіть.", Fate::Received, 700),
        msg(10, "+380440000003", "Добре, до завтра", Fate::Received, 200_000),
    ];
    phone::pretend(state.clone(), book.clone(), past);
    messages::pretend(state, book, all);

    for (dark, narrow) in [(true, true), (false, true), (true, false), (false, false)] {
        for t in [phone.global::<Theme>(), sms.global::<Theme>()] {
            t.set_dark(dark);
            t.set_touch(narrow);
            t.set_narrow(narrow);
            t.set_finger(f32::from(u8::from(narrow)));
        }
        let size = if narrow { (432, 880) } else { (900, 720) };
        let name = |n: &str| PathBuf::from(dir).join(format!("{n}-{}-{}.png", if narrow { "phone" } else { "wide" }, if dark { "dark" } else { "light" }));
        phone::state(&phone);
        phone::show_recents(&phone);
        phone::show_people(&phone);
        phone.set_sheet(PhoneSheet::None);
        for (i, n) in ["calls", "people"].iter().enumerate() {
            phone.set_page(i as i32);
            save(&pw, size, name(n))?;
        }
        phone.set_page(2);
        phone::pretend_typed(&phone, "+38044000000");
        save(&pw, size, name("keypad"))?;
        for (s, n) in [(PhoneSheet::Person, "person"), (PhoneSheet::Edit, "edit"), (PhoneSheet::Pin, "pin")] {
            phone::pretend_open(&phone, s);
            save(&pw, size, name(n))?;
        }
        messages::state(&sms);
        messages::show(&sms);
        sms.set_opened(false);
        save(&mw, size, name("messages"))?;
        messages::open(&sms, "+380440000001");
        sms.set_text("Добре, чекаю".into());
        save(&mw, size, name("talk"))?;
    }
    Ok(())
}
