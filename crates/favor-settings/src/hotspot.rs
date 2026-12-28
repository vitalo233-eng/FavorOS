//! Settings → Network → Hotspot. Everything is done by `favor-hotspot --service`; this page only
//! asks it and shows what it said.

use std::cell::RefCell;
use std::io::Write;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use favor_config::i18n::{decimal, pick, size};
use favor_config::tr;
use favor_hotspot::{ask, qr, text, Answer, Band, Config, Guest, Phase, Request, State};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::{HotspotGuest, HotspotUi, SettingsWindow};

const NET_PAGE: i32 = 4;
const EVERY: Duration = Duration::from_secs(2);
/// A notice is told about for so long after it.
const NEWS: u64 = 60 * 60;
/// Minutes; the last one: never.
const IDLES: [u16; 5] = [5, 10, 30, 60, 0];

/// An answer is on its way: no second question until then.
static ASKED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// What the page shows, in which language: lists are not made anew under an open menu.
    static SHOWN: RefCell<Option<(State, &'static str)>> = const { RefCell::new(None) };
}

fn band_name(b: Band) -> String {
    let n = match b {
        Band::Auto => return pick("Автоматически", "Automatic", "Автоматично").into(),
        Band::Ghz2 => decimal(2.4),
        Band::Ghz5 => "5".into(),
        Band::Ghz6 => "6".into(),
    };
    format!("{n} {}", pick("ГГц", "GHz", "ГГц"))
}

/// The choices in the order of the list. What was chosen stays there though the card cannot now.
fn bands(s: &State) -> Vec<Band> {
    let mut v = vec![Band::Auto];
    v.extend(&s.bands);
    if !v.contains(&s.config.band) {
        v.push(s.config.band);
    }
    v
}

/// Ids and names; the first is «whatever this computer uses».
fn uplinks(s: &State) -> Vec<(String, String)> {
    let mut v = vec![(String::new(), pick("Автоматически", "Automatic", "Автоматично").to_string())];
    v.extend(s.uplinks.iter().map(|u| {
        let name = text::uplink(u);
        (u.id.clone(), if u.up { name } else { format!("{name} · {}", pick("Не подключено", "Not connected", "Не під'єднано")) })
    }));
    if !v.iter().any(|(id, _)| *id == s.config.uplink) {
        v.push((s.config.uplink.clone(), s.config.uplink.clone()));
    }
    v
}

fn idles(chosen: u16) -> Vec<u16> {
    let mut v = IDLES.to_vec();
    if !v.contains(&chosen) {
        v.insert(0, chosen);
    }
    v
}

fn status(s: &State) -> String {
    match s.phase {
        Phase::Starting => pick("Запускается…", "Starting…", "Запускається…").into(),
        Phase::Waiting => pick("Ждёт, пока компьютер подключится к Wi-Fi", "Waiting for this computer to join Wi-Fi", "Чекає, доки комп'ютер підключиться до Wi-Fi").into(),
        Phase::Off => s.cannot.map_or_else(|| pick("Выключено", "Off", "Вимкнено"), text::why).into(),
        Phase::On => {
            let from = s.live.uplink.as_ref().map_or_else(
                || pick("интернета сейчас нет", "no internet now", "інтернету зараз немає").to_string(),
                |u| tr!("интернет: {}", "internet: {}", "інтернет: {}", text::uplink(u)),
            );
            format!("{} · {from}", band_name(s.live.band))
        }
    }
}

/// What the person should know before switching it on, or while it is on.
fn note(s: &State, ssid: &str) -> String {
    if s.phase == Phase::On && s.live.other_band {
        return tr!(
            "Карта раздаёт в диапазоне вашей сети Wi-Fi: в двух сразу она работать не может.",
            "The card shares on the band of your Wi-Fi network: it cannot use two at once.",
            "Карта роздає в діапазоні вашої мережі Wi-Fi: у двох одразу вона працювати не може."
        );
    }
    if s.live.left_wifi && s.is_on() {
        return tr!(
            "На время раздачи компьютер отключился от Wi-Fi. После выключения он вернётся в свою сеть.",
            "This computer left Wi-Fi while it shares. It goes back to its network afterwards.",
            "На час роздачі комп'ютер від'єднався від Wi-Fi. Після вимкнення він повернеться до своєї мережі."
        );
    }
    if !s.is_on() && s.leaves_wifi && s.cannot.is_none() {
        let name = if ssid.is_empty() { "Wi-Fi".to_string() } else { format!("«{ssid}»") };
        return tr!(
            "Карта Wi-Fi делает что-то одно: на время раздачи компьютер отключится от сети {}, а потом вернётся в неё.",
            "The Wi-Fi card does one thing at a time: while sharing, this computer leaves the network {} and goes back to it afterwards.",
            "Карта Wi-Fi робить щось одне: на час роздачі комп'ютер від'єднається від мережі {}, а потім повернеться до неї.",
            name
        );
    }
    String::new()
}

fn guest(g: &Guest) -> HotspotGuest {
    let name = if g.name.is_empty() { pick("Устройство без имени", "Device without a name", "Пристрій без назви").to_string() } else { g.name.clone() };
    let address = if g.address.is_empty() { &g.mac } else { &g.address };
    let detail = format!("{address} · ↓ {} · ↑ {}", size(g.down), size(g.up));
    HotspotGuest { name: name.into(), detail: detail.into() }
}

fn names<T: Into<SharedString>>(v: impl Iterator<Item = T>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.map(Into::into).collect::<Vec<SharedString>>()))
}

fn code(c: &Config) -> Image {
    let Some((rgba, side)) = qr::draw(&c.name, &c.password) else { return Image::default() };
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, side, side))
}

fn show(ui: &SettingsWindow, s: State) {
    let g = ui.global::<HotspotUi>();
    let lang = favor_config::i18n::lang();
    let old = SHOWN.with(|o| o.borrow_mut().replace((s.clone(), lang)));
    let old = old.filter(|(_, l)| *l == lang).map(|(s, _)| s);
    let new = |f: &dyn Fn(&State) -> bool| old.as_ref().is_none_or(f);
    g.set_shown(true);
    g.set_possible(s.is_on() || s.cannot.is_none());
    g.set_on(s.is_on());
    g.set_up(s.phase == Phase::On);
    g.set_busy(matches!(s.phase, Phase::Starting | Phase::Waiting));
    g.set_status(status(&s).into());
    g.set_note(note(&s, &ui.get_wifi_ssid()).into());
    if new(&|o| (&o.config.name, &o.config.password) != (&s.config.name, &s.config.password)) {
        g.set_name(s.config.name.as_str().into());
        g.set_password(s.config.password.as_str().into());
        g.set_code(code(&s.config));
    }
    let all = bands(&s);
    if new(&|o| bands(o) != all) {
        g.set_bands(names(all.iter().map(|b| band_name(*b))));
    }
    g.set_band(all.iter().position(|b| *b == s.config.band).unwrap_or(0) as i32);
    let ups = uplinks(&s);
    if new(&|o| uplinks(o) != ups) {
        g.set_uplinks(names(ups.iter().map(|u| u.1.as_str())));
    }
    g.set_uplink(ups.iter().position(|u| u.0 == s.config.uplink).unwrap_or(0) as i32);
    let minutes = idles(s.config.idle_minutes);
    if new(&|o| idles(o.config.idle_minutes) != minutes) {
        g.set_idles(names(minutes.iter().map(|m| match m {
            0 => pick("Никогда", "Never", "Ніколи").to_string(),
            m => tr!("Через {} мин", "After {} min", "Через {} хв", m),
        })));
    }
    g.set_idle(minutes.iter().position(|m| *m == s.config.idle_minutes).unwrap_or(0) as i32);
    g.set_at_start(s.config.at_start);
    g.set_open_to_guests(s.config.open_to_guests);
    if new(&|o| o.live.guests != s.live.guests) {
        g.set_guests(ModelRc::new(VecModel::from(s.live.guests.iter().map(guest).collect::<Vec<_>>())));
    }
}

/// Why it went off by itself, for some time after that.
fn news(s: &State) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let fresh = s.notice.filter(|n| !s.is_on() && now.saturating_sub(n.number) < NEWS);
    // «It cannot» stands in the first row already.
    fresh.filter(|n| s.cannot != Some(n.why)).map_or_else(String::new, |n| format!("{}. {}", text::notice_title(), text::notice(&n)))
}

fn answered(ui: &SettingsWindow, a: Answer, asked_for: bool) {
    let g = ui.global::<HotspotUi>();
    match a {
        Ok(s) => {
            if asked_for {
                g.set_editing(0);
            }
            if asked_for || g.get_message().is_empty() || s.is_on() {
                g.set_message(news(&s).into());
            }
            show(ui, s);
        }
        // An older system without the service: no group at all.
        Err(_) if !asked_for => {}
        Err(f) => {
            g.set_message(text::failure(f).into());
            // The switches go back to what is saved.
            if let Some((s, _)) = SHOWN.with(|o| o.borrow().clone()) {
                show(ui, s);
            }
        }
    }
}

/// Asks on a thread of its own; `asked_for`: a person did something, so a failure is told.
fn send(ui: &SettingsWindow, req: Request, asked_for: bool) {
    if ASKED.swap(true, Ordering::SeqCst) && !asked_for {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let a = ask(&req);
        ASKED.store(false, Ordering::SeqCst);
        let _ = weak.upgrade_in_event_loop(move |ui| answered(&ui, a, asked_for));
    });
}

fn change(ui: &SettingsWindow, f: impl FnOnce(&mut Config, &State)) {
    let Some((s, _)) = SHOWN.with(|o| o.borrow().clone()) else { return };
    let mut c = s.config.clone();
    f(&mut c, &s);
    match c.check() {
        Ok(()) => send(ui, Request::Save(c), true),
        Err(f) => answered(ui, Err(f), true),
    }
}

fn copy(password: &str) -> bool {
    let none = Stdio::null;
    // Marked as a secret: the clipboard history leaves such things out.
    let child = Command::new("wl-copy").arg("--sensitive").stdin(Stdio::piped()).stdout(none()).stderr(none()).spawn();
    let Ok(mut child) = child else { return false };
    let written = child.stdin.take().is_some_and(|mut i| i.write_all(password.as_bytes()).is_ok());
    child.wait().is_ok_and(|s| s.success()) && written
}

pub fn wire(ui: &SettingsWindow) {
    let g = ui.global::<HotspotUi>();
    macro_rules! on {
        ($set:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            g.$set(move |$($a),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }
    on!(on_toggle, |ui, on| {
        let g = ui.global::<HotspotUi>();
        g.set_on(on);
        g.set_busy(on);
        g.set_message("".into());
        send(&ui, if on { Request::On } else { Request::Off }, true)
    });
    on!(on_save_name, |ui, name| change(&ui, |c, _| c.name = name.trim().into()));
    on!(on_save_password, |ui, p| change(&ui, |c, _| c.password = p.into()));
    on!(on_new_password, |ui| {
        ui.global::<HotspotUi>().set_revealed(true);
        send(&ui, Request::NewPassword, true)
    });
    on!(on_choose_band, |ui, i| change(&ui, |c, s| c.band = bands(s).get(i as usize).copied().unwrap_or_default()));
    on!(on_choose_uplink, |ui, i| change(&ui, |c, s| c.uplink = uplinks(s).get(i as usize).map(|u| u.0.clone()).unwrap_or_default()));
    on!(on_choose_idle, |ui, i| change(&ui, |c, s| c.idle_minutes = idles(s.config.idle_minutes).get(i as usize).copied().unwrap_or(10)));
    on!(on_choose_at_start, |ui, v| change(&ui, |c, _| c.at_start = v));
    on!(on_choose_open, |ui, v| change(&ui, |c, _| c.open_to_guests = v));
    let back = Rc::new(slint::Timer::default());
    on!(on_copy_password, |ui| {
        let password = ui.global::<HotspotUi>().get_password().to_string();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let done = copy(&password);
            let _ = weak.upgrade_in_event_loop(move |ui| ui.global::<HotspotUi>().set_copied(done));
        });
        let weak = ui.as_weak();
        back.start(slint::TimerMode::SingleShot, Duration::from_secs(2), move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<HotspotUi>().set_copied(false);
            }
        })
    });

    send(ui, Request::State, false);
    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    let weak = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, EVERY, move || {
        let _ = &keep;
        if let Some(ui) = weak.upgrade().filter(|ui| ui.get_section() == NET_PAGE && ui.window().is_visible()) {
            send(&ui, Request::State, false);
        }
    });
}

fn example() -> State {
    use favor_hotspot::{Live, Uplink, UplinkKind};
    let uplink = |id: &str, kind, name: &str| Uplink { id: id.into(), kind, name: name.into(), up: true };
    let cable = uplink("eth0", UplinkKind::Cable, "");
    let guest = |mac: &str, name: &str, address: &str, down, up| Guest { mac: mac.into(), name: name.into(), address: address.into(), down, up };
    State {
        phase: Phase::On,
        config: Config { name: "FavorOS-PC".into(), password: "k7mq-2pwx-9hdt".into(), ..Config::default() },
        cannot: None,
        bands: vec![Band::Ghz2, Band::Ghz5],
        leaves_wifi: false,
        uplinks: vec![cable.clone(), uplink("wlan0", UplinkKind::Wifi, "Home"), uplink("tun0", UplinkKind::Vpn, "Office")],
        live: Live {
            band: Band::Ghz5,
            channel: 36,
            uplink: Some(cable),
            wpa3: true,
            guests: vec![guest("", "Pixel 9", "10.42.77.23", 734_003_200, 41_943_040), guest("", "", "10.42.77.51", 2_097_152, 310_000)],
            ..Live::default()
        },
        notice: None,
    }
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.global::<HotspotUi>().set_revealed(false);
    show(ui, example());
}

/// Off, on a card that does one thing at a time, with the password being changed.
pub fn demo_off(ui: &SettingsWindow) {
    let mut s = example();
    (s.phase, s.leaves_wifi, s.live) = (Phase::Off, true, Default::default());
    show(ui, s);
    let g = ui.global::<HotspotUi>();
    g.set_revealed(true);
    g.set_editing(2);
    g.set_message(format!("{}. {}", text::notice_title(), text::why(favor_hotspot::Why::WifiLost)).into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_hotspot::Why;

    #[test]
    fn a_choice_that_is_gone_stays_in_the_list() {
        let mut s = example();
        s.config.band = Band::Ghz6;
        s.config.uplink = "usb0".into();
        s.config.idle_minutes = 45;
        assert_eq!(bands(&s), [Band::Auto, Band::Ghz2, Band::Ghz5, Band::Ghz6]);
        assert_eq!(uplinks(&s).last().unwrap().0, "usb0");
        assert_eq!(idles(45)[0], 45);
        assert_eq!(uplinks(&example()).len(), 4);
    }

    #[test]
    fn people_are_told_before_wifi_goes() {
        let mut s = example();
        assert_eq!(note(&s, "Home"), "");
        (s.phase, s.leaves_wifi) = (Phase::Off, true);
        assert!(note(&s, "Home").contains("«Home»"));
        s.cannot = Some(Why::OneThing);
        assert_eq!(note(&s, "Home"), "", "the reason why not stands in the row itself");
        assert_eq!(status(&s), text::why(Why::OneThing));
    }

    #[test]
    fn old_news_is_no_news() {
        let mut s = example();
        s.phase = Phase::Off;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        s.notice = Some(favor_hotspot::Notice { number: now, why: Why::Idle, minutes: 10 });
        assert!(news(&s).contains("10"));
        s.notice.as_mut().unwrap().number = now - NEWS;
        assert_eq!(news(&s), "");
    }
}
