//! First start of a ready-made system (`--oobe`): greeting, network, FavorOS account, the person,
//! password, PIN, finger and face. The account is written before the finger and the face are
//! asked for, for they belong to a login; from there on there is no way back.
//! `--demo` invents what the device lacks and writes to `/tmp/favor-oobe-demo`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use favor_bio::code;
use favor_bio::face::{self, FaceError, FaceEvent, FaceHint, PARTS, VIEW};
use favor_bio::reader::Place;
use favor_bio::{reader, BioError, Event, Hint, Policy};
use favor_config::i18n::pick;
use favor_config::tr;
use favor_install::raid::{assess_storage, InstallPlan, RaidLevel};
use favor_install::{auth, pin};
use favor_support::net::{call, Fail};
use serde_json::json;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::{avatar_files, Setup, SetupBio, SetupLanguage, SetupNetwork, SetupPage, SetupReader, SetupState, Theme};

/// Says that the setup is over and the person is known: the desktop opens without a lock screen.
const SIGNED_IN: &str = "/run/favor-signed-in";
/// The desktop that comes next shows itself out of the light instead of just being there.
const FIRST_LIGHT: &str = "/run/favor-first-light";

/// A second tap on a button that is already going away belongs to nobody.
const DOUBLE_TAP: Duration = Duration::from_millis(450);

const GREETINGS: [(&str, &str); 47] = [
    ("en", "Hello"), ("ru", "Здравствуйте"), ("uk", "Вітаємо"), ("be", "Вітаем"), ("kk", "Сәлеметсіз бе"), ("bg", "Здравейте"),
    ("sr", "Здраво"), ("mk", "Здраво"), ("de", "Hallo"), ("fr", "Bonjour"), ("es", "Hola"), ("pt_BR", "Olá"),
    ("pt", "Olá"), ("it", "Ciao"), ("nl", "Hallo"), ("pl", "Dzień dobry"), ("cs", "Dobrý den"), ("sk", "Dobrý deň"),
    ("sl", "Pozdravljeni"), ("hr", "Dobar dan"), ("ro", "Bună ziua"), ("hu", "Üdvözöljük"), ("tr", "Merhaba"), ("fi", "Hei"),
    ("sv", "Hej"), ("nb", "Hei"), ("da", "Hej"), ("et", "Tere"), ("lv", "Sveiki"), ("lt", "Sveiki"),
    ("ca", "Hola"), ("el", "Γεια σας"), ("ka", "გამარჯობა"), ("hy", "Բարև Ձեզ"), ("az", "Salam"), ("uz", "Assalomu alaykum"),
    ("vi", "Xin chào"), ("id", "Halo"), ("ms", "Helo"), ("zh_CN", "你好"), ("zh_TW", "你好"), ("ja", "こんにちは"),
    ("ko", "안녕하세요"), ("th", "สวัสดี"), ("hi", "नमस्ते"), ("ar", "مرحبًا"), ("he", "שלום"),
];
const GREETING_FA: &str = "سلام";

fn greeting(code: &str) -> &'static str {
    GREETINGS.iter().find(|g| g.0 == code).map_or(if code == "fa" { GREETING_FA } else { "Hello" }, |g| g.1)
}

struct Signed {
    login: String,
    name: String,
    admin: bool,
    /// One for Support and one for the link between devices: signing out of one keeps the other.
    support: String,
    link: String,
}

struct State {
    demo: bool,
    zone: String,
    zone_by_hand: bool,
    signed: Option<Signed>,
    first_pin: String,
    /// The account is on the disk.
    login: Option<String>,
    has_password: bool,
    /// Some readers want it for every finger. Gone with the page of the fingers.
    password: String,
    /// The shell shows the place of a reader under the screen while this runs.
    spot: slint::Timer,
    turned: Instant,
    /// The camera or the reader at work; dropped, it stops.
    busy: Option<Box<dyn std::any::Any>>,
    slot: &'static str,
    face: u32,
    /// The attempt an answer of a thread belongs to.
    turn: u64,
}

type St = Rc<RefCell<State>>;

thread_local! {
    static STATE: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn state() -> St {
    STATE.with(|s| s.borrow().clone()).expect("the wizard runs")
}

fn is_demo() -> bool {
    state().borrow().demo
}

fn root() -> PathBuf {
    if is_demo() {
        "/tmp/favor-oobe-demo".into()
    } else {
        favor_config::favor_root()
    }
}

fn off_thread<T: Send + 'static>(ui: &Setup, work: impl FnOnce() -> T + Send + 'static, then: impl FnOnce(&Setup, T) + Send + 'static) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = work();
        let _ = weak.upgrade_in_event_loop(move |ui| then(&ui, r));
    });
}

// ——— From page to page

fn show(ui: &Setup, page: SetupPage, back: bool) {
    {
        let st = state();
        let mut s = st.borrow_mut();
        s.turned = Instant::now();
        if page != SetupPage::Bio {
            s.password = String::new();
        }
    }
    ui.set_back(back);
    ui.set_page(page);
    match page {
        SetupPage::Wifi => look_around(ui),
        SetupPage::Picture => probe(ui),
        SetupPage::Name if ui.get_user_name().is_empty() => {
            if let Some(s) = &state().borrow().signed {
                ui.set_user_name(s.name.as_str().into());
            }
        }
        SetupPage::Pin => {
            state().borrow_mut().first_pin.clear();
            ui.set_pin_again(false);
            ui.set_pin("".into());
            ui.set_pin_error("".into());
        }
        _ => {}
    }
}

fn next(ui: &Setup) {
    if state().borrow().turned.elapsed() < DOUBLE_TAP {
        return;
    }
    let to = match ui.get_page() {
        SetupPage::Hello => SetupPage::Thanks,
        SetupPage::Thanks if has_wifi() => SetupPage::Wifi,
        SetupPage::Thanks | SetupPage::Wifi if ui.get_online() => SetupPage::Account,
        SetupPage::Thanks | SetupPage::Wifi | SetupPage::Account => SetupPage::Name,
        SetupPage::Name if clean_name(&ui.get_user_name()).is_empty() => return,
        SetupPage::Name => SetupPage::Picture,
        SetupPage::Picture => SetupPage::Password,
        SetupPage::Password => match auth::validate_installer_password(&ui.get_password(), &ui.get_password2()) {
            Ok(Some(_)) => SetupPage::Pin,
            Ok(None) => return,
            Err(e) => return ui.set_password_error(e.into()),
        },
        SetupPage::Bio => SetupPage::Ready,
        SetupPage::Pin | SetupPage::Ready | SetupPage::Family => return,
    };
    show(ui, to, false);
}

fn go_back(ui: &Setup) {
    if state().borrow().turned.elapsed() < DOUBLE_TAP || ui.get_saving() == SetupState::Busy {
        return;
    }
    let to = match ui.get_page() {
        SetupPage::Thanks | SetupPage::Wifi => SetupPage::Hello,
        SetupPage::Account if ui.get_account_mode() > 0 && ui.get_account_state() != SetupState::Done => return ui.set_account_mode(0),
        SetupPage::Account if has_wifi() => SetupPage::Wifi,
        SetupPage::Account => SetupPage::Hello,
        SetupPage::Name if ui.get_online() => SetupPage::Account,
        SetupPage::Name if has_wifi() => SetupPage::Wifi,
        SetupPage::Name => SetupPage::Hello,
        SetupPage::Picture => SetupPage::Name,
        SetupPage::Password => SetupPage::Picture,
        SetupPage::Pin if ui.get_pin_again() => SetupPage::Pin,
        SetupPage::Pin => SetupPage::Password,
        // Nothing behind these can be changed any more.
        SetupPage::Hello | SetupPage::Bio | SetupPage::Ready | SetupPage::Family => return,
    };
    show(ui, to, true);
}

// ——— Greeting

fn languages(query: &str) -> ModelRc<SetupLanguage> {
    let q = query.trim().to_lowercase();
    let v: Vec<SetupLanguage> = favor_ui::languages()
        .iter()
        .enumerate()
        .filter(|(_, l)| q.is_empty() || l.native.to_lowercase().contains(&q) || l.english.to_lowercase().contains(&q) || l.code.to_lowercase().starts_with(&q))
        .map(|(i, l)| SetupLanguage { native: l.native.into(), english: l.english.into(), index: i as i32 })
        .collect();
    ModelRc::new(VecModel::from(v))
}

// ——— Network

fn has_wifi() -> bool {
    is_demo() || favor_sys::wireless::detect_wifi_interface().is_some()
}

/// There is a way out: a default route.
fn is_routed() -> bool {
    std::fs::read_to_string("/proc/net/route").is_ok_and(|t| t.lines().skip(1).any(|l| l.split_whitespace().nth(1) == Some("00000000")))
}

fn networks(ui: &Setup, list: Vec<favor_sys::wireless::WifiNetwork>) {
    let mut v: Vec<SetupNetwork> = list
        .into_iter()
        .filter(|n| !n.ssid.trim().is_empty())
        .map(|n| SetupNetwork { ssid: n.ssid.into(), signal: i32::from(n.signal_pct), secured: n.secured, connected: n.connected })
        .collect();
    v.sort_by_key(|n| (!n.connected, -n.signal));
    ui.set_networks(ModelRc::new(VecModel::from(v)));
}

fn look_around(ui: &Setup) {
    if ui.get_wifi_state() == SetupState::Busy {
        return;
    }
    if is_demo() {
        return demo::networks(ui);
    }
    ui.set_wifi_state(SetupState::Busy);
    off_thread(
        ui,
        || (favor_sys::wireless::scan_wifi_only().1, is_routed()),
        |ui, (list, routed)| {
            let name = list.iter().find(|n| n.connected).map(|n| n.ssid.clone());
            networks(ui, list);
            ui.set_wifi_state(SetupState::Idle);
            ui.set_wifi_name(name.unwrap_or_default().into());
            if routed {
                came_online(ui);
            }
        },
    );
}

/// The right time first (without it no certificate is valid), then the place on the map.
fn came_online(ui: &Setup) {
    if ui.get_online() {
        return;
    }
    ui.set_online(true);
    if is_demo() {
        return;
    }
    off_thread(
        ui,
        || {
            favor_sys::timesync::sync();
            favor_sys::timesync::detect_timezone()
        },
        |ui, zone| {
            if let Some(z) = zone.filter(|_| !state().borrow().zone_by_hand) {
                set_zone(ui, &z);
            }
        },
    );
}

fn set_zone(ui: &Setup, zone: &str) {
    state().borrow_mut().zone = zone.into();
    ui.set_timezone_label(favor_ui::zones::Picker::new(favor_config::i18n::lang()).label_of(zone).into());
}

fn join(ui: &Setup, ssid: SharedString, secured: bool) {
    if ui.get_wifi_state() == SetupState::Busy || ui.get_networks().iter().any(|n| n.connected && n.ssid == ssid) {
        return;
    }
    ui.set_wifi_error("".into());
    if secured {
        ui.set_wifi_password("".into());
        return ui.set_wifi_asks(ssid);
    }
    ui.set_wifi_name(ssid.clone());
    ui.set_wifi_state(SetupState::Busy);
    let (name, password) = (ssid.to_string(), ui.get_wifi_password().to_string());
    let demo = is_demo();
    off_thread(
        ui,
        move || {
            if demo {
                std::thread::sleep(Duration::from_millis(1200));
                return Ok(String::new());
            }
            favor_sys::wireless::connect_wifi_network(&name, &password)
        },
        move |ui, r| {
            ui.set_wifi_state(SetupState::Idle);
            match r {
                Ok(_) => {
                    ui.set_wifi_asks("".into());
                    ui.set_wifi_password("".into());
                    let now: Vec<SetupNetwork> = ui.get_networks().iter().map(|n| SetupNetwork { connected: n.ssid == ssid, ..n }).collect();
                    ui.set_networks(ModelRc::new(VecModel::from(now)));
                    came_online(ui);
                }
                Err(e) => ui.set_wifi_error(e.into()),
            }
        },
    );
}

// ——— Account

fn explain(f: &Fail) -> &'static str {
    match f.0.as_str() {
        "network" => pick("Сервер FavorOS не отвечает. Проверьте интернет.", "The FavorOS server does not answer. Check the internet connection.", "Сервер FavorOS не відповідає. Перевірте інтернет."),
        "bad_login" => pick("Логин: от 3 до 32 латинских букв, цифр, точек, дефисов и подчёркиваний.", "Login: 3 to 32 Latin letters, digits, dots, hyphens and underscores.", "Логін: від 3 до 32 латинських літер, цифр, крапок, дефісів і підкреслень."),
        "weak_password" => pick("Пароль слишком простой: нужно не меньше 8 символов.", "The password is too simple: at least 8 characters are needed.", "Пароль надто простий: потрібно щонайменше 8 символів."),
        "login_taken" => pick("Такой логин уже занят.", "This login is already taken.", "Такий логін уже зайнятий."),
        "wrong_login" => pick("Неверный логин или пароль.", "Wrong login or password.", "Неправильний логін або пароль."),
        "too_many" => pick("Слишком много попыток. Подождите немного.", "Too many attempts. Wait a little.", "Забагато спроб. Зачекайте трохи."),
        _ => pick("Не получилось. Попробуйте ещё раз.", "It did not work. Try again.", "Не вдалося. Спробуйте ще раз."),
    }
}

fn sign_in(login: &str, password: &str, new: bool) -> Result<Signed, Fail> {
    if new {
        let plain = login.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        if !plain || !(3..=32).contains(&login.len()) {
            return Err(Fail("bad_login".into()));
        }
        if password.chars().count() < 8 {
            return Err(Fail("weak_password".into()));
        }
    }
    let body = json!({"login": login, "password": password, "name": ""});
    let v = call("POST", if new { "/register" } else { "/login" }, "", Some(&body))?;
    let text = |k: &str| v["user"][k].as_str().unwrap_or("").to_string();
    let support = v["token"].as_str().filter(|t| !t.is_empty()).ok_or(Fail("network".into()))?.to_string();
    // The link between devices signs in for itself. Without it the rest still works.
    let link = call("POST", "/login", "", Some(&body)).ok().and_then(|v| v["token"].as_str().map(str::to_string)).unwrap_or_default();
    let login = Some(text("login")).filter(|l| !l.is_empty()).unwrap_or_else(|| login.into());
    Ok(Signed { login, name: text("name"), admin: v["user"]["admin"] == true, support, link })
}

fn account(ui: &Setup, new: bool) {
    let (login, password) = (ui.get_account_login().trim().to_string(), ui.get_account_password().to_string());
    if ui.get_account_state() == SetupState::Busy || login.is_empty() || password.is_empty() {
        return;
    }
    ui.set_account_error("".into());
    ui.set_account_state(SetupState::Busy);
    let demo = is_demo();
    off_thread(
        ui,
        move || {
            if demo {
                return Ok(Signed { name: login.clone(), login, admin: false, support: "demo".into(), link: "demo".into() });
            }
            sign_in(&login, &password, new)
        },
        |ui, r| match r {
            Ok(s) => {
                ui.set_account_name(if s.name.trim().is_empty() { &s.login } else { &s.name }.as_str().into());
                ui.set_account_password("".into());
                ui.set_account_mode(0);
                ui.set_account_state(SetupState::Done);
                state().borrow_mut().signed = Some(s);
            }
            Err(f) => {
                ui.set_account_state(SetupState::Failed);
                ui.set_account_error(explain(&f).into());
            }
        },
    );
}

/// The sign-in goes where Support and the link between devices look for it.
fn keep_sign_in(s: &Signed) {
    let path = favor_support::account::path();
    let mut a = favor_support::account::Account::load(&path);
    a.login.clone_from(&s.login);
    a.name.clone_from(&s.name);
    a.admin = s.admin;
    a.token.clone_from(&s.support);
    if a.device.is_empty() {
        a.device = favor_support::random_name();
    }
    if let Err(e) = a.save(&path) {
        eprintln!("setup: the account of Support: {e}");
    }
    if s.link.is_empty() {
        return;
    }
    // `favor_link::account::Account`, in the person's own folder.
    let Some((_, uid, gid, home)) = favor_config::session_account() else { return };
    let dir = PathBuf::from(home).join(".local/share/favor-link");
    let file = dir.join("account.json");
    let body = json!({"login": s.login, "name": s.name, "token": s.link}).to_string();
    let kept = favor_config::create_user_dir(&dir)
        .and_then(|()| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        })
        .and_then(|()| favor_sys::private_file::write(&file, body.as_bytes()))
        .and_then(|()| std::os::unix::fs::lchown(&file, Some(uid), Some(gid)));
    if let Err(e) = kept {
        eprintln!("setup: the account of the link: {e}");
    }
}

// ——— Person

/// The name is a folder too.
fn clean_name(name: &str) -> String {
    let n: String = name.chars().filter(|c| !c.is_control() && !r#"/\:*?"<>|"#.contains(*c)).take(64).collect();
    n.trim().trim_start_matches('.').trim_end_matches('.').trim().to_string()
}

fn is_dark(look: i32, zone: &str) -> bool {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    match look {
        2 => favor_ui::zones::coords(zone).is_none_or(|(lat, lon)| favor_config::sun::is_dark(lat, lon, now)),
        l => l == 0,
    }
}

fn plan(ui: &Setup) -> InstallPlan {
    let password = match auth::validate_installer_password(&ui.get_password(), &ui.get_password2()) {
        Ok(Some(pw)) => pw,
        _ => String::new(),
    };
    let st = state();
    let st = st.borrow();
    let lang = favor_ui::language_code(ui.get_language());
    let user = clean_name(&ui.get_user_name());
    let host: String = ui.get_device_name().trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).take(63).collect();
    let host = host.trim_matches('-').to_string();
    let dark = is_dark(ui.get_look(), &st.zone);
    let mut favor = favor_config::Settings::default();
    favor.locale.language = lang.into();
    favor.locale.timezone.clone_from(&st.zone);
    favor.locale.auto_timezone = !st.zone_by_hand;
    favor.appearance.dark = dark;
    favor.appearance.auto_theme = ui.get_look() == 2;
    favor.session.live_avatar = ui.get_live_index().clamp(-1, 9);
    favor.session.user_name.clone_from(&user);
    InstallPlan {
        disks: vec![],
        raid_level: RaidLevel::Single,
        assessment: assess_storage(&[], RaidLevel::Single),
        user_name: user,
        hostname: if host.is_empty() { device_name().into() } else { host },
        timezone: st.zone.clone(),
        locale_ru: lang == "ru",
        dark_mode: dark,
        accent_name: "Ocean".into(),
        gaming_profile: true,
        auto_login: false,
        password_hash: if password.is_empty() { String::new() } else { auth::hash_password(&password) },
        password_plain: password,
        favor_toml: favor.to_toml(),
        input_conf: crate::keyboards(lang),
        manual: None,
        avatar: usize::try_from(ui.get_avatar_index()).ok().and_then(|i| avatar_files().into_iter().nth(i)),
    }
}

fn device_name() -> &'static str {
    if favor_config::board::is_phone() {
        "FavorOS-Phone"
    } else if crate::is_tablet_board() {
        "FavorOS-Tab"
    } else {
        "FavorOS-PC"
    }
}

/// Writes the person into the running system without touching disks. Returns the login.
fn write_account(plan: &InstallPlan, demo: bool) -> Result<String, String> {
    let root: PathBuf = if demo { "/tmp/favor-oobe-demo".into() } else { favor_config::favor_root() };
    let dir = root.join("system");
    if !demo {
        let _ = std::process::Command::new("mount").args(["-o", "remount,rw", &root.to_string_lossy()]).status();
    }
    let at = |f: &'static str| move |e: std::io::Error| format!("{f}: {e}");
    std::fs::create_dir_all(&dir).map_err(at("system"))?;
    if let Some(a) = plan.avatar.as_ref().filter(|a| a.is_file()) {
        let _ = std::fs::copy(a, dir.join("avatar.png"));
    }
    std::fs::write(dir.join("input.conf"), &plan.input_conf).map_err(at("input.conf"))?;
    favor_sys::private_file::write(&dir.join("favor-settings.toml"), plan.render_initial_settings_toml().as_bytes()).map_err(at("favor-settings.toml"))?;
    // The introduction is behind the person already.
    let _ = std::fs::write(dir.join("welcome-hidden"), "");
    let login = favor_sysroot::accounts::login_name(&plan.user_name).unwrap_or_else(|| "user".into());
    if !demo {
        favor_sysroot::WinSysroot::new(&root, &plan.user_name).initialize().map_err(|e| format!("C: {e}"))?;
        favor_sysroot::accounts::apply(&plan.user_name, &auth::linux_crypt(&plan.password_plain).unwrap_or_default());
        // SAFETY: the pointer and the length belong to one string.
        unsafe { libc::sethostname(plan.hostname.as_ptr().cast(), plan.hostname.len()) };
        favor_sys::timesync::link_timezone(&plan.timezone);
    }
    // Last: with these two the system counts as set up.
    std::fs::write(dir.join("favor.toml"), &plan.favor_toml).map_err(at("favor.toml"))?;
    favor_sys::private_file::write(&dir.join("favor-install.toml"), plan.render_install_config_toml(None).as_bytes()).map_err(at("favor-install.toml"))?;
    Ok(login)
}

fn save(ui: &Setup, typed: Option<String>) {
    if ui.get_saving() == SetupState::Busy {
        return;
    }
    ui.set_save_error("".into());
    ui.set_saving(SetupState::Busy);
    let plan = plan(ui);
    let (demo, root) = (is_demo(), root());
    let signed = state().borrow_mut().signed.take();
    state().borrow_mut().has_password = !plan.password_plain.is_empty();
    off_thread(
        ui,
        move || {
            let r = write_account(&plan, demo);
            if let Ok(login) = &r {
                let _ = code::forget(&root, login);
                // Typed just now: the finger and the face may be used from the first lock on.
                favor_bio::tries::password_typed(&root, login);
                if let Some(Err(e)) = typed.map(|c| code::set(&root, login, code::Kind::Pin, &c, auth::hash_password)) {
                    eprintln!("setup: PIN: {e}");
                }
                if let Some(s) = signed.as_ref().filter(|_| !demo) {
                    keep_sign_in(s);
                }
            }
            (r, signed, plan.password_plain)
        },
        |ui, (r, signed, password)| match r {
            Ok(login) => {
                ui.set_saving(SetupState::Done);
                ui.set_password("".into());
                ui.set_password2("".into());
                ui.set_pin("".into());
                state().borrow_mut().login = Some(login);
                let bio = state().borrow().has_password && (ui.get_has_finger() || ui.get_has_face());
                if bio && ui.get_has_finger() {
                    state().borrow_mut().password = password;
                }
                show(ui, if bio { SetupPage::Bio } else { SetupPage::Ready }, false);
            }
            Err(e) => {
                state().borrow_mut().signed = signed;
                ui.set_saving(SetupState::Failed);
                ui.set_save_error(tr!("Не удалось сохранить: {}", "Could not save: {}", "Не вдалося зберегти: {}", e).into());
            }
        },
    );
}

// ——— PIN

fn pin_wrong(ui: &Setup, why: &str) {
    ui.set_pin("".into());
    ui.set_pin_error(why.into());
    ui.set_pin_shakes(ui.get_pin_shakes() + 1);
}

fn pin_ready(ui: &Setup) {
    let typed = ui.get_pin().to_string();
    if ui.get_saving() == SetupState::Busy || !pin::is_good(&typed) {
        return;
    }
    if !ui.get_pin_again() {
        if pin::is_easy(&typed) {
            return pin_wrong(ui, pick("Такой PIN угадают первым. Придумайте другой.", "This PIN is the first to be guessed. Choose another one.", "Такий PIN вгадають першим. Придумайте інший."));
        }
        state().borrow_mut().first_pin = typed;
        ui.set_pin("".into());
        return ui.set_pin_again(true);
    }
    if state().borrow().first_pin != typed {
        ui.set_pin_again(false);
        state().borrow_mut().first_pin.clear();
        return pin_wrong(ui, pick("Не совпало. Начнём сначала.", "They do not match. Start again.", "Не збіглося. Почнімо спочатку."));
    }
    state().borrow_mut().first_pin.clear();
    save(ui, Some(typed));
}

// ——— Finger and face

/// What the device has to recognise a person with. Asked for early: the answer takes a moment.
fn probe(ui: &Setup) {
    if is_demo() {
        ui.set_has_finger(true);
        return ui.set_has_face(true);
    }
    off_thread(ui, || (reader::reader(), face::has_camera()), |ui, (finger, face)| {
        ui.set_has_finger(finger.is_ok());
        if let Ok(r) = finger {
            place(ui, r.place);
        }
        ui.set_has_face(face);
    });
}

/// Where the reader is. The buttons leave a reader under the screen free.
fn place(ui: &Setup, at: Place) {
    ui.set_reader(match at {
        Place::Pad => SetupReader::Pad,
        Place::Button => SetupReader::Button,
        Place::Screen => SetupReader::Screen,
    });
    if let Some((_, y)) = favor_config::board::reader_spot().filter(|_| at == Place::Screen) {
        ui.set_reader_y(y);
    }
}

fn ring(ui: &Setup, parts: [bool; PARTS]) {
    let old = ui.get_parts();
    if old.row_count() == PARTS {
        // The parts keep their elements, and with them their animations.
        parts.iter().enumerate().for_each(|(i, p)| old.set_row_data(i, *p));
    } else {
        ui.set_parts(ModelRc::new(VecModel::from(parts.to_vec())));
    }
}

/// The square picture as a round one: not every renderer can cut a circle.
fn round(rgb: &[u8]) -> Image {
    let mut b = SharedPixelBuffer::<Rgba8Pixel>::new(VIEW as u32, VIEW as u32);
    let r = VIEW as f32 / 2.0;
    for (i, (p, c)) in b.make_mut_slice().iter_mut().zip(rgb.chunks_exact(3)).enumerate() {
        let (x, y) = ((i % VIEW) as f32 + 0.5 - r, (i / VIEW) as f32 + 0.5 - r);
        let a = (r - x.hypot(y)).clamp(0.0, 1.0);
        let m = |c: u8| (f32::from(c) * a) as u8;
        *p = Rgba8Pixel { r: m(c[0]), g: m(c[1]), b: m(c[2]), a: (a * 255.0) as u8 };
    }
    Image::from_rgba8_premultiplied(b)
}

fn begin_bio(ui: &Setup, is_face: bool) -> Option<(u64, String)> {
    let st = state();
    let mut s = st.borrow_mut();
    s.busy = None;
    s.turn += 1;
    let login = s.login.clone()?;
    ring(ui, [false; PARTS]);
    ui.set_bio_is_face(is_face);
    ui.set_round(false);
    ui.set_finger_read(false);
    ui.set_view(Image::default());
    ui.set_bio_hint("".into());
    ui.set_bio_error("".into());
    ui.set_bio(SetupBio::Look);
    Some((s.turn, login))
}

fn add_face(ui: &Setup) {
    let Some((turn, login)) = begin_bio(ui, true) else { return };
    let root = root();
    let Some(id) = Policy::load(&root).person(&login).face.free_id() else { return stop_bio(ui) };
    state().borrow_mut().face = id;
    if is_demo() {
        return;
    }
    let weak = ui.as_weak();
    let session = face::learn(&root, &login, id, move |e| {
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if state().borrow().turn == turn {
                face_says(&ui, e);
            }
        });
    });
    state().borrow_mut().busy = Some(Box::new(session));
}

fn add_finger(ui: &Setup) {
    let Some((turn, login)) = begin_bio(ui, false) else { return };
    let Some(slot) = Policy::load(&root()).person(&login).fingerprint.free_slot() else { return stop_bio(ui) };
    state().borrow_mut().slot = slot;
    if is_demo() {
        return;
    }
    let password = state().borrow().password.clone();
    let who = login.clone();
    off_thread(
        ui,
        move || if reader::wants_password() { reader::prove(&who, &password) } else { Ok(()) },
        move |ui, proved| {
            // Given up meanwhile.
            if state().borrow().turn != turn {
                return;
            }
            match proved {
                Ok(()) => read_finger(ui, turn, &login, slot),
                Err(e) => {
                    eprintln!("setup: the password for the fingerprint reader: {e}");
                    finger_says(ui, Event::Ended(e));
                }
            }
        },
    );
}

fn read_finger(ui: &Setup, turn: u64, login: &str, slot: &'static str) {
    let weak = ui.as_weak();
    let session = favor_bio::enroll(login, slot, move |e| {
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if state().borrow().turn == turn {
                finger_says(&ui, e);
            }
        });
    });
    let st = state();
    let mut s = st.borrow_mut();
    s.busy = Some(Box::new(session));
    if ui.get_reader() == SetupReader::Screen {
        favor_config::finger_spot(true);
        s.spot.start(slint::TimerMode::Repeated, Duration::from_millis(700), || favor_config::finger_spot(true));
    }
}

fn hide_spot() {
    let st = state();
    let s = st.borrow();
    if s.spot.running() {
        s.spot.stop();
        favor_config::finger_spot(false);
    }
}

/// Kept: the switch «unlock the screen» turns on with the first one.
fn added(ui: &Setup, with: impl FnOnce(&mut favor_bio::policy::Person)) {
    let login = state().borrow().login.clone().unwrap_or_default();
    let root = root();
    let mut p = Policy::load(&root);
    with(p.users.entry(login).or_default());
    if let Err(e) = p.save(&root) {
        eprintln!("setup: finger and face: {e}");
    }
    hide_spot();
    state().borrow_mut().busy = None;
    ui.set_view(Image::default());
    ui.set_bio_hint("".into());
    if ui.get_bio_is_face() {
        ui.set_face_added(true);
    } else {
        ui.set_finger_added(true);
    }
    ui.set_bio(SetupBio::Done);
    favor_config::feel("go");
}

fn bio_failed(ui: &Setup, why: &str) {
    hide_spot();
    let mut s = state().borrow_mut().busy.take();
    drop(s.take());
    state().borrow_mut().turn += 1;
    ui.set_view(Image::default());
    ui.set_bio_error(why.into());
    ui.set_bio(SetupBio::Failed);
}

fn finger_says(ui: &Setup, e: Event) {
    match e {
        Event::Reading => ui.set_bio_hint("".into()),
        Event::Stage { done, of } => {
            let lit = (done as usize * PARTS).div_ceil((of as usize).max(1));
            ring(ui, std::array::from_fn(|i| i < lit));
            ui.set_finger_read(true);
            ui.set_bio_hint("".into());
        }
        Event::Again(h) => ui.set_bio_hint(
            match h {
                Hint::Again => pick("Приложите палец ещё раз", "Place the finger again", "Прикладіть палець ще раз"),
                Hint::Lift => pick("Поднимите палец и приложите снова", "Lift the finger and place it again", "Підніміть палець і прикладіть знову"),
                Hint::Centre => pick("Приложите палец к середине датчика", "Place the finger in the middle of the reader", "Прикладіть палець до середини датчика"),
                Hint::TooShort => pick("Слишком коротко. Проведите всем пальцем.", "Too short. Swipe the whole finger.", "Закоротко. Проведіть усім пальцем."),
                Hint::TooFast => pick("Слишком быстро. Ведите палец медленнее.", "Too fast. Move the finger more slowly.", "Зашвидко. Ведіть палець повільніше."),
            }
            .into(),
        ),
        Event::Added => {
            let slot = state().borrow().slot;
            added(ui, |p| {
                let name = p.fingerprint.free_number(|n| tr!("Палец {}", "Finger {}", "Палець {}", n));
                p.fingerprint.add(slot, &name);
            });
        }
        Event::Ended(e) => bio_failed(
            ui,
            match e {
                BioError::Known => pick("Этот палец уже добавлен", "This finger is added already", "Цей палець уже додано"),
                BioError::Idle => pick("Палец не приложили", "No finger was placed on the reader", "Палець не приклали"),
                _ => pick("Датчик отпечатков не отвечает", "The fingerprint reader does not respond", "Датчик відбитків не відповідає"),
            },
        ),
        Event::Waiting | Event::Away | Event::Wrong | Event::Right => {}
    }
}

fn face_says(ui: &Setup, e: FaceEvent) {
    match e {
        FaceEvent::View(v) => ui.set_view(round(&v)),
        FaceEvent::Nobody => ui.set_bio_hint(pick("Лица не видно", "No face in sight", "Обличчя не видно").into()),
        FaceEvent::Seen(h) => ui.set_bio_hint(
            h.map_or("", |h| match h {
                FaceHint::Closer => pick("Подойдите ближе", "Come closer", "Підійдіть ближче"),
                FaceHint::Back => pick("Немного отодвиньтесь", "Move back a little", "Трохи відсуньтеся"),
                FaceHint::Straight => pick("Смотрите прямо на экран", "Look straight at the screen", "Дивіться прямо на екран"),
                FaceHint::Dark => pick("Слишком темно, лица не видно", "Too dark to see the face", "Надто темно, обличчя не видно"),
                FaceHint::Unclear => pick("Лицо видно нечётко", "The face is not clear", "Обличчя видно нечітко"),
                FaceHint::Eyes => pick("Откройте глаза", "Open your eyes", "Розплющіть очі"),
            })
            .into(),
        ),
        FaceEvent::Round(p) => {
            ui.set_round(true);
            ui.set_bio_hint("".into());
            ring(ui, p);
        }
        FaceEvent::Another => {
            ui.set_round(false);
            ring(ui, [false; PARTS]);
            ui.set_bio_hint(pick("Это другое лицо. Начинаем сначала.", "This is another face. Starting again.", "Це інше обличчя. Починаємо спочатку.").into());
        }
        FaceEvent::Added => {
            let id = state().borrow().face;
            added(ui, |p| {
                let name = p.face.free_number(|n| tr!("Лицо {}", "Face {}", "Обличчя {}", n));
                p.face.add(id, &name);
            });
        }
        FaceEvent::Ended(e) => bio_failed(
            ui,
            match e {
                FaceError::Busy => pick("Камера занята другой программой", "Another program is using the camera", "Камера зайнята іншою програмою"),
                FaceError::Idle => pick("Лицо не удалось рассмотреть", "The face could not be seen well enough", "Обличчя не вдалося розгледіти"),
                FaceError::NotLive => pick(
                    "Похоже на снимок лица или плохое освещение. Попробуйте при ровном свете спереди.",
                    "This looks like a picture of a face, or the light is poor. Try with even light from the front.",
                    "Схоже на знімок обличчя або погане освітлення. Спробуйте за рівного світла спереду.",
                ),
                _ => pick("Камера не отвечает", "The camera does not respond", "Камера не відповідає"),
            },
        ),
        FaceEvent::Open | FaceEvent::Right | FaceEvent::Wrong | FaceEvent::Nothing | FaceEvent::Picture => {}
    }
}

/// Given up, or read that it worked.
fn stop_bio(ui: &Setup) {
    hide_spot();
    let done = ui.get_bio() == SetupBio::Done;
    let given_up = {
        let st = state();
        let mut s = st.borrow_mut();
        s.turn += 1;
        s.busy.take()
    };
    if given_up.is_some() && ui.get_bio_is_face() {
        drop(given_up);
        // It may have been kept in the very moment it was given up.
        let (login, id) = (state().borrow().login.clone().unwrap_or_default(), state().borrow().face);
        if !Policy::load(&root()).person(&login).face.looks.iter().any(|l| l.id == id) {
            face::remove(&root(), &login, id);
        }
    }
    ui.set_view(Image::default());
    ui.set_bio(SetupBio::Offer);
    let more = ui.get_has_finger() && !ui.get_finger_added() || ui.get_has_face() && !ui.get_face_added();
    if done && !more {
        next(ui);
    }
}

// ——— Putting it together

pub fn run(demo: bool, shots: Option<&std::path::Path>) -> Result<(), Box<dyn std::error::Error>> {
    let ui = Setup::new()?;
    favor_ui::init_app("favor-install", "en");
    let zones = favor_ui::zones::Picker::new("en");
    let zone = favor_config::Settings::default().locale.timezone;
    STATE.with(|s| {
        *s.borrow_mut() = Some(Rc::new(RefCell::new(State {
            demo,
            zone: zone.clone(),
            zone_by_hand: false,
            signed: None,
            first_pin: String::new(),
            login: None,
            has_password: false,
            password: String::new(),
            spot: slint::Timer::default(),
            turned: Instant::now() - DOUBLE_TAP,
            busy: None,
            slot: "",
            face: 0,
            turn: 0,
        })));
    });
    let theme = ui.global::<Theme>();
    let touch = crate::is_tablet_board() || shots.is_some();
    theme.set_touch(touch);
    theme.set_finger(if touch { 1.0 } else { 0.0 });
    theme.on_feel(|what| favor_config::feel(&what));

    ui.set_greetings(ModelRc::new(VecModel::from(favor_ui::languages().iter().map(|l| greeting(l.code).into()).collect::<Vec<SharedString>>())));
    ui.set_languages(languages(""));
    ui.set_language(favor_ui::language_index("en"));
    ui.set_device_name(device_name().into());
    ui.set_timezone_label(zones.label_of(&zone).into());
    ui.set_timezone_items(zones.query(""));
    ui.set_avatars(ModelRc::new(VecModel::from(avatar_files().iter().filter_map(|p| Image::load_from_path(p).ok()).collect::<Vec<_>>())));

    macro_rules! on {
        ($name:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            ui.$name(move |$($a),*| {
                if let Some($ui) = weak.upgrade() {
                    let $ui = &$ui;
                    $body;
                }
            });
        }};
    }
    on!(on_next, |ui| next(ui));
    on!(on_go_back, |ui| go_back(ui));
    on!(on_language_query, |ui, q| ui.set_languages(languages(&q)));
    {
        let z = zones.clone();
        on!(on_pick_language, |ui, i| {
            let lang = favor_ui::language_code(i);
            favor_ui::apply_language(lang);
            z.set_lang(lang);
            ui.set_language(i);
            ui.set_language_picked(true);
            ui.set_timezone_label(z.label_of(&state().borrow().zone).into());
            ui.set_timezone_items(z.query(""));
        });
    }
    on!(on_join, |ui, ssid, secured| join(ui, ssid, secured));
    on!(on_look_again, |ui| {
        ui.set_wifi_error("".into());
        look_around(ui)
    });
    on!(on_sign_in, |ui, new| account(ui, new));
    on!(on_account_edited, |ui| ui.set_account_error("".into()));
    {
        let z = zones.clone();
        on!(on_timezone_query, |ui, q| ui.set_timezone_items(z.query(&q)));
        let z = zones.clone();
        on!(on_timezone_picked, |ui, row| if let Some(zone) = z.picked(row) {
            state().borrow_mut().zone_by_hand = true;
            set_zone(ui, zone.id);
        });
    }
    on!(on_look_picked, |ui, look| {
        ui.set_look(look);
        ui.global::<Theme>().set_dark(is_dark(look, &state().borrow().zone));
    });
    on!(on_password_edited, |ui| {
        ui.set_password_error("".into());
        ui.set_save_error("".into());
    });
    on!(on_skip_password, |ui| if state().borrow().turned.elapsed() >= DOUBLE_TAP {
        save(ui, None)
    });
    on!(on_pin_key, |ui, key| {
        if ui.get_saving() == SetupState::Busy {
            return;
        }
        let mut p = ui.get_pin().to_string();
        if key.is_empty() {
            p.pop();
        } else if p.len() < *pin::LENGTH.end() {
            p.push_str(&key);
        }
        ui.set_pin_error("".into());
        ui.set_pin(p.as_str().into());
        // The second time its length is known.
        let known = state().borrow().first_pin.len();
        if ui.get_pin_again() && p.len() == known {
            pin_ready(ui);
        }
    });
    on!(on_pin_ready, |ui| pin_ready(ui));
    on!(on_skip_pin, |ui| if state().borrow().turned.elapsed() >= DOUBLE_TAP {
        save(ui, None)
    });
    on!(on_add_finger, |ui| add_finger(ui));
    on!(on_add_face, |ui| add_face(ui));
    on!(on_stop_bio, |ui| stop_bio(ui));
    on!(on_begin, |ui| show(ui, SetupPage::Family, false));
    ui.on_finished(move || {
        if demo {
            let _ = slint::quit_event_loop();
            return;
        }
        let _ = std::fs::write(SIGNED_IN, "1\n");
        let _ = std::fs::write(FIRST_LIGHT, "1\n");
        std::process::exit(4);
    });
    if let Some(dir) = shots {
        return demo::render(&ui, dir);
    }
    if !demo && is_routed() {
        came_online(&ui);
    }
    let weak = ui.as_weak();
    favor_ui::on_back(move || {
        if let Some(ui) = weak.upgrade() {
            go_back(&ui);
        }
        true
    });
    ui.run()?;
    Ok(())
}

/// Things to look at without a device.
mod demo {
    use super::*;
    use favor_sys::wireless::WifiNetwork;

    pub fn networks(ui: &Setup) {
        let n = |ssid: &str, signal_pct, secured| WifiNetwork { ssid: ssid.into(), signal_pct, secured, connected: false };
        super::networks(ui, vec![n("Home", 92, true), n("Aurora 5G", 74, true), n("Café", 55, false), n("Library", 48, true), n("Meadow", 27, true)]);
    }

    pub fn render(ui: &Setup, dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        ui.global::<Theme>().set_animations(false);
        ui.show()?;
        let lang = std::env::var("FAVOR_SHOTS_LANG").unwrap_or_default();
        if !lang.is_empty() {
            ui.invoke_pick_language(favor_ui::language_index(&lang));
        }
        let snap = |ui: &Setup, name: &str, page: SetupPage| -> Result<(), Box<dyn std::error::Error>> {
            ui.set_page(page);
            for (w, h, k) in [(432, 960, "phone"), (1280, 800, "wide")] {
                // The second drawing knows the sizes of the first one.
                for _ in 0..3 {
                    std::thread::sleep(Duration::from_millis(12));
                    crate::shots::snap_sized(&dir.join(format!("{k}-{name}.png")), w, h)?;
                }
            }
            Ok(())
        };
        snap(ui, "00-hello", SetupPage::Hello)?;
        snap(ui, "01-thanks", SetupPage::Thanks)?;
        networks(ui);
        snap(ui, "02-wifi", SetupPage::Wifi)?;
        ui.set_wifi_asks("Home".into());
        ui.set_wifi_error(pick("Пароль Wi-Fi — от 8 до 63 латинских букв, цифр и знаков", "A Wi-Fi password is 8 to 63 Latin letters, digits and symbols", "Пароль Wi-Fi — від 8 до 63 латинських літер, цифр і знаків").into());
        snap(ui, "02-wifi-password", SetupPage::Wifi)?;
        ui.set_wifi_asks("".into());
        ui.set_wifi_error("".into());
        snap(ui, "03-account", SetupPage::Account)?;
        ui.set_account_mode(2);
        snap(ui, "03-account-new", SetupPage::Account)?;
        ui.set_account_mode(0);
        ui.set_account_name("Alex".into());
        ui.set_account_state(SetupState::Done);
        snap(ui, "03-account-done", SetupPage::Account)?;
        ui.set_user_name("Alex".into());
        snap(ui, "04-name", SetupPage::Name)?;
        snap(ui, "05-picture", SetupPage::Picture)?;
        ui.set_password("secret".into());
        ui.set_password_error(pick("Пароли не совпадают.", "The passwords do not match.", "Паролі не збігаються.").into());
        snap(ui, "06-password", SetupPage::Password)?;
        ui.set_pin("739".into());
        snap(ui, "07-pin", SetupPage::Pin)?;
        ui.set_has_finger(true);
        ui.set_has_face(true);
        ui.set_finger_added(true);
        snap(ui, "08-bio", SetupPage::Bio)?;
        ui.set_bio_is_face(true);
        for (at, file) in [(Place::Button, "08-bio-finger-button"), (Place::Screen, "08-bio-finger-screen"), (Place::Pad, "08-bio-finger-pad")] {
            place(ui, at);
            ui.set_reader_y(0.9);
            ui.set_bio_is_face(false);
            ring(ui, std::array::from_fn(|i| i < 3 && at != Place::Button));
            ui.set_finger_read(at != Place::Button);
            ui.set_bio(SetupBio::Look);
            snap(ui, file, SetupPage::Bio)?;
        }
        ui.set_bio_is_face(true);
        ui.set_round(true);
        ring(ui, std::array::from_fn(|i| [0, 1, 2, 7].contains(&i)));
        ui.set_view(round(&vec![120; VIEW * VIEW * 3]));
        ui.set_bio(SetupBio::Look);
        snap(ui, "08-bio-face", SetupPage::Bio)?;
        ui.set_view(Image::default());
        ui.set_bio(SetupBio::Done);
        snap(ui, "08-bio-done", SetupPage::Bio)?;
        snap(ui, "09-ready", SetupPage::Ready)?;
        ui.global::<Theme>().set_dark(false);
        snap(ui, "10-light-hello", SetupPage::Hello)?;
        snap(ui, "10-light-picture", SetupPage::Picture)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_greets() {
        for l in favor_ui::languages() {
            assert!(l.code == "en" || greeting(l.code) != "Hello", "{}", l.code);
        }
    }

    #[test]
    fn a_name_is_a_folder() {
        assert_eq!(clean_name("  ../Alex/..\\ "), "Alex");
        assert_eq!(clean_name("Анна Мария"), "Анна Мария");
        assert_eq!(clean_name(" . "), "");
    }
}
