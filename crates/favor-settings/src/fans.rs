//! Settings → Fans: wheels, profiles and curves. What needs rights is done by the service
//! `favor-fans --service`.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

use favor_config::tr;
use favor_fans::config::{careful, ready, CPU, GPU, HOTTEST, MIX};
use favor_fans::{ask, Ability, Curve, Failure, FanNow, Kind, Mix, Mode, Request, Role, SensorNow, State, Trouble, AUTO, READY};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::watched::Watched;
use crate::{FanCard, FanMix, FanPoint, FanProfile, FanSensor, FansUi, SettingsWindow};

pub const FANS_PAGE: i32 = 34;
const ROLES: [Role; 5] = [Role::Unknown, Role::Cpu, Role::Pump, Role::Case, Role::Other];

/// A request and its number: an answer older than the last change is not shown.
type Job = (Request, u32);

thread_local! {
    static SERVICE: OnceCell<Sender<Job>> = const { OnceCell::new() };
    static LAST: RefCell<Option<State>> = const { RefCell::new(None) };
    static CHOSEN: RefCell<String> = const { RefCell::new(String::new()) };
    /// The sensors of the list, as the service calls them.
    static SENSORS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static CHANGE: Cell<u32> = const { Cell::new(0) };
    /// A slider is moving: its value is sent when it rests.
    static LATER: slint::Timer = slint::Timer::default();
}

fn on(ui: &SettingsWindow) -> FansUi<'_> {
    ui.global::<FansUi>()
}

fn degrees(t: f32) -> SharedString {
    format!("{}°", t.round()).into()
}

fn heat(t: Option<f32>) -> f32 {
    t.map_or(-1.0, |t| ((t - 30.0) / 65.0).clamp(0.0, 1.0))
}

/// The same rows stay the same elements on the page, so what they show moves instead of jumping.
fn show_rows<T: Clone + PartialEq + 'static>(now: ModelRc<T>, rows: Vec<T>, set: impl FnOnce(ModelRc<T>)) {
    match now.as_any().downcast_ref::<VecModel<T>>() {
        Some(m) if m.row_count() == rows.len() => {
            for (i, r) in rows.into_iter().enumerate() {
                if m.row_data(i).as_ref() != Some(&r) {
                    m.set_row_data(i, r);
                }
            }
        }
        _ => set(ModelRc::new(VecModel::from(rows))),
    }
}

fn sensor_name(s: &SensorNow) -> String {
    let label = s.label.as_deref().unwrap_or(&s.chip);
    match (s.kind, label) {
        (Kind::Cpu, _) => tr!("Процессор", "Processor", "Процесор"),
        (Kind::Gpu, "edge" | "GPU" | "NVIDIA" | "pkg") => tr!("Видеокарта", "Graphics card", "Відеокарта"),
        (Kind::Gpu, l) => format!("{}: {l}", tr!("Видеокарта", "Graphics card", "Відеокарта")),
        (Kind::Disk, l) => tr!("Накопитель {}", "Drive {}", "Накопичувач {}", l),
        (Kind::Liquid, _) => tr!("Охлаждающая жидкость", "Coolant", "Охолоджувальна рідина"),
        (Kind::Board, l) => tr!("Плата: {}", "Board: {}", "Плата: {}", l),
    }
}

fn choice_name(s: &State, id: &str) -> String {
    match id {
        CPU => tr!("Процессор", "Processor", "Процесор"),
        GPU => tr!("Видеокарта", "Graphics card", "Відеокарта"),
        HOTTEST => tr!("Процессор и видеокарта", "Processor and graphics card", "Процесор і відеокарта"),
        _ => match id.strip_prefix(MIX) {
            Some(m) => s.config.mixes.iter().find(|x| x.id == m).map(|x| x.name.clone()).unwrap_or_default(),
            None => s.sensors.iter().find(|x| x.id == id).map_or_else(|| id.to_string(), sensor_name),
        },
    }
}

fn profile_name(s: &State, id: &str) -> String {
    match id {
        AUTO => tr!("Автоматически", "Automatic", "Автоматично"),
        "quiet" => tr!("Тихий", "Quiet", "Тихий"),
        "normal" => tr!("Обычный", "Normal", "Звичайний"),
        "power" => tr!("Мощный", "Powerful", "Потужний"),
        _ => s.config.profile(id).map(|p| p.name.clone()).unwrap_or_default(),
    }
}

fn profile_ids(s: &State) -> Vec<String> {
    std::iter::once(AUTO.to_string()).chain(s.config.profiles.iter().map(|p| p.id.clone())).collect()
}

/// The person's name for it, else what the computer tells, in words.
fn fan_name(s: &State, f: &FanNow) -> String {
    if let Some(n) = s.config.names.get(&f.id) {
        return n.clone();
    }
    let label = f.label.as_deref().unwrap_or_default().to_lowercase().replace('_', " ");
    match label.as_str() {
        l if l.contains("pump") => tr!("Помпа", "Pump", "Помпа"),
        "cpu fan" | "cpu" | "processor fan" => tr!("Вентилятор процессора", "Processor fan", "Вентилятор процесора"),
        "gpu fan" | "gpu" | "video fan" => tr!("Вентилятор видеокарты", "Graphics card fan", "Вентилятор відеокарти"),
        "" => tr!("Вентилятор {}", "Fan {}", "Вентилятор {}", f.number),
        l if l.strip_prefix("fan").is_some_and(|n| n.trim().parse::<u32>().is_ok()) => tr!("Вентилятор {}", "Fan {}", "Вентилятор {}", f.number),
        _ => f.label.clone().unwrap_or_default(),
    }
}

fn trouble_text(t: Trouble, f: &FanNow) -> String {
    match t {
        Trouble::Sensor => tr!(
            "Датчик молчит, вентилятор вернулся под управление компьютера",
            "The sensor is silent, the computer runs this fan again",
            "Датчик мовчить, вентилятор повернувся під керування комп'ютера"
        ),
        Trouble::Refused => tr!(
            "Компьютер не отдаёт управление этим вентилятором",
            "The computer does not give up control of this fan",
            "Комп'ютер не віддає керування цим вентилятором"
        ),
        Trouble::Stopped if f.rpm == Some(0) => tr!("Не крутится, хотя должен", "It should turn and does not", "Не крутиться, хоча має"),
        Trouble::Stopped => String::new(),
    }
}

fn failure_text(f: Failure) -> String {
    match f {
        Failure::NoService => tr!(
            "Служба вентиляторов не отвечает. Скоростью сейчас управляет сам компьютер.",
            "The fan service does not answer. The computer itself sets the speeds now.",
            "Служба вентиляторів не відповідає. Швидкістю зараз керує сам комп'ютер."
        ),
        Failure::Denied => tr!(
            "Менять это может только тот, кто сейчас вошёл в систему.",
            "Only the person signed in now can change this.",
            "Змінювати це може лише той, хто зараз увійшов у систему."
        ),
        Failure::BadRequest => tr!("Этот вентилятор так не умеет.", "This fan cannot do that.", "Цей вентилятор так не вміє."),
        Failure::NotSaved => tr!(
            "Не удалось сохранить настройку: диск недоступен для записи или заполнен.",
            "The setting could not be saved: the disk is full or cannot be written.",
            "Не вдалося зберегти налаштування: диск заповнений або недоступний для запису."
        ),
    }
}

/// The person has to say what this one is: a profile is in use, and the fan may be a pump. With
/// the computer running the fans nothing can go wrong, so nothing is asked.
fn asks(s: &State, f: &FanNow) -> bool {
    s.config.active != AUTO && f.role == Role::Unknown && matches!(f.ability, Ability::Speed | Ability::OwnSensor)
}

/// The fan the question on the page is about: the chosen one, else the first that has to be named.
fn asked<'a>(s: &'a State, chosen: Option<&str>) -> Option<&'a FanNow> {
    let mut all = s.fans.iter().filter(|f| asks(s, f));
    all.clone().find(|f| Some(f.id.as_str()) == chosen).or_else(|| all.next())
}

fn card(s: &State, f: &FanNow) -> FanCard {
    let follows = match &f.mode {
        _ if f.ability == Ability::None => String::new(),
        Mode::Auto => tr!("Управляет компьютер", "The computer runs it", "Керує комп'ютер"),
        Mode::Fixed { duty } if f.duty.is_none() => format!("{duty}%"),
        Mode::Fixed { .. } => tr!("Постоянная скорость", "Constant speed", "Стала швидкість"),
        Mode::Curve(_) if f.ability == Ability::OwnSensor => tr!("По температуре", "By temperature", "За температурою"),
        Mode::Curve(c) => {
            let name = choice_name(s, &c.sensor);
            f.temp.map_or(name.clone(), |t| format!("{name} · {}", degrees(t)))
        }
    };
    let share = match (f.rpm, f.most) {
        (Some(r), Some(m)) if m > 0 => r as f32 / m as f32,
        _ => f32::from(f.duty.unwrap_or(0)) / 100.0,
    };
    FanCard {
        id: f.id.as_str().into(),
        name: fan_name(s, f).into(),
        rpm: f.rpm.map_or(-1, |r| r as i32),
        share: share.clamp(0.0, 1.0),
        duty: f.duty.map_or(-1, i32::from),
        follows: follows.into(),
        heat: heat(f.temp.or(s.cpu)),
        asks: asks(s, f),
        trouble: f.trouble.map(|t| trouble_text(t, f)).unwrap_or_default().into(),
    }
}

fn show_editor(ui: &SettingsWindow, s: &State, f: &FanNow) {
    let u = on(ui);
    u.set_ability(match f.ability {
        Ability::None => 0,
        Ability::Speed => 1,
        Ability::OwnSensor => 2,
        Ability::FullOnly => 3,
    });
    u.set_name(fan_name(s, f).into());
    u.set_role(ROLES.iter().position(|r| *r == f.role).unwrap_or(0) as i32);
    u.set_floor(f.role.floor().into());
    u.set_changed(f.changed);
    u.set_limit(f.limit);
    u.set_now_t(f.temp.unwrap_or(-1.0));
    u.set_now_duty(f.duty.map_or(-1.0, f32::from));
    let gpu = s.sensors.iter().any(|x| x.kind == Kind::Gpu);
    let mut ids = vec![HOTTEST.to_string(), CPU.to_string()];
    ids.extend(gpu.then(|| GPU.to_string()));
    ids.extend(s.config.mixes.iter().map(|m| format!("{MIX}{}", m.id)));
    let used = match &f.mode {
        Mode::Curve(c) => c.sensor.as_str(),
        _ => HOTTEST,
    };
    // The processor and a single card have their own lines above.
    ids.extend(s.sensors.iter().filter(|x| x.id == used || ((x.temp.is_some() || x.asleep) && x.kind != Kind::Cpu)).map(|x| x.id.clone()));
    if !ids.iter().any(|i| i == used) {
        ids.push(used.into());
    }
    let names: Vec<SharedString> = ids.iter().map(|i| choice_name(s, i).into()).collect();
    show_rows(u.get_sensors(), names, |m| u.set_sensors(m));
    u.set_sensor(ids.iter().position(|i| i == used).unwrap_or(0) as i32);
    SENSORS.with(|l| *l.borrow_mut() = ids);
    u.set_mode(match &f.mode {
        Mode::Auto => 0,
        Mode::Fixed { .. } => 1,
        Mode::Curve(_) => 2,
    });
    match &f.mode {
        Mode::Auto => {}
        Mode::Fixed { duty } => u.set_fixed(f32::from((*duty).max(f.role.floor()))),
        Mode::Curve(c) => show_curve(ui, c),
    }
}

fn show_curve(ui: &SettingsWindow, c: &Curve) {
    let u = on(ui);
    show_rows(u.get_points(), c.points.iter().map(|p| FanPoint { t: p.0.into(), duty: p.1.into() }).collect(), |m| u.set_points(m));
    if u.get_point() >= c.points.len() as i32 {
        u.set_point(-1);
    }
    u.set_hysteresis(c.hysteresis.into());
    u.set_smooth(c.smooth.into());
}

fn chosen<'a>(ui: &SettingsWindow, s: &'a State) -> Option<&'a FanNow> {
    let id = CHOSEN.with(|c| c.borrow().clone());
    let i = s.fans.iter().position(|f| f.id == id).unwrap_or(0);
    on(ui).set_selected(i as i32);
    s.fans.get(i)
}

fn show_state(ui: &SettingsWindow, s: State) {
    let u = on(ui);
    u.set_service(true);
    if !s.fans.is_empty() {
        u.set_present(true);
    }
    show_rows(u.get_fans(), s.fans.iter().map(|f| card(&s, f)).collect(), |m| u.set_fans(m));
    let ids = profile_ids(&s);
    let rows = ids.iter().map(|id| FanProfile {
        id: id.as_str().into(),
        name: profile_name(&s, id).into(),
        kind: if id == AUTO { 0 } else { READY.iter().position(|r| r == id).map_or(4, |i| i as i32 + 1) },
        own: id != AUTO && !READY.contains(&id.as_str()),
    });
    show_rows(u.get_profiles(), rows.collect(), |m| u.set_profiles(m));
    u.set_active(s.config.active.as_str().into());
    let names: Vec<SharedString> = ids.iter().map(|i| profile_name(&s, i).into()).collect();
    show_rows(u.get_profile_names(), names, |m| u.set_profile_names(m));
    let at = |i: usize| ids.iter().position(|id| *id == s.config.by_power[i]).unwrap_or(0) as i32;
    u.set_saver(at(0));
    u.set_balanced(at(1));
    u.set_performance(at(2));
    u.set_modes(s.modes);
    u.set_follow(s.config.follow_power);
    u.set_hot(s.hot);
    u.set_cpu(s.cpu.map(degrees).unwrap_or_default());
    u.set_gpu(s.gpu.map(degrees).unwrap_or_default());
    u.set_cpu_heat(heat(s.cpu));
    u.set_gpu_heat(heat(s.gpu));
    u.set_gpu_fan(s.gpu_fan);
    show_rows(u.get_temperatures(), rows_of_sensors(&s, &[]), |m| u.set_temperatures(m));
    let mixes = s.config.mixes.iter().map(|m| {
        let heats: Vec<f32> = m.sensors.iter().filter_map(|id| s.sensors.iter().find(|x| x.id == *id)?.temp).collect();
        let t = if m.average && !heats.is_empty() { Some(heats.iter().sum::<f32>() / heats.len() as f32) } else { heats.iter().copied().reduce(f32::max) };
        FanMix {
            id: m.id.as_str().into(),
            name: m.name.as_str().into(),
            text: m.sensors.iter().map(|x| choice_name(&s, x)).collect::<Vec<_>>().join(", ").into(),
            temp: t.map(degrees).unwrap_or_default(),
        }
    });
    show_rows(u.get_mixes(), mixes.collect(), |m| u.set_mixes(m));
    let f = chosen(ui, &s);
    if let Some(f) = f {
        show_editor(ui, &s, f);
    }
    let q = asked(&s, f.map(|f| f.id.as_str()));
    u.set_asked(q.map(|f| f.id.as_str()).unwrap_or_default().into());
    if let Some(q) = q {
        u.set_asked_name(fan_name(&s, q).into());
        u.set_asked_floor(q.role.floor().into());
        u.set_asked_waits(q.mode == Mode::Auto);
    }
    LAST.with(|l| *l.borrow_mut() = Some(s));
}

/// Sensors that tell something, or are `picked`.
fn rows_of_sensors(s: &State, picked: &[String]) -> Vec<FanSensor> {
    let shown = s.sensors.iter().filter(|x| x.temp.is_some() || picked.contains(&x.id));
    shown
        .map(|x| FanSensor {
            id: x.id.as_str().into(),
            name: sensor_name(x).into(),
            temp: x.temp.map(degrees).unwrap_or_default(),
            share: x.temp.unwrap_or(0.0) / 100.0,
            heat: heat(x.temp),
            picked: picked.contains(&x.id),
        })
        .collect()
}

/// Requests go out one after another, away from the window's thread.
fn requests(ui: &SettingsWindow) -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        for (req, change) in rx {
            let answer = ask(&req);
            let quiet = req == Request::State;
            let sent = weak.upgrade_in_event_loop(move |ui| {
                let late = change != CHANGE.get() || on(&ui).get_holding();
                match answer {
                    Ok(_) if late => {}
                    Ok(s) => {
                        show_state(&ui, s);
                        if !quiet || !on(&ui).get_message().is_empty() {
                            on(&ui).set_message(Default::default());
                        }
                    }
                    Err(f) => {
                        on(&ui).set_service(f != Failure::NoService);
                        on(&ui).set_message(failure_text(f).into());
                        // What was refused goes back to how it is.
                        if let Some(s) = LAST.take() {
                            show_state(&ui, s);
                        }
                    }
                }
            });
            if sent.is_err() {
                return;
            }
        }
    });
    tx
}

fn send(req: Request) {
    LATER.with(slint::Timer::stop);
    if req != Request::State {
        CHANGE.set(CHANGE.get().wrapping_add(1));
    }
    SERVICE.with(|s| s.get().map(|s| s.send((req, CHANGE.get()))));
}

fn id_of_chosen(ui: &SettingsWindow) -> Option<String> {
    on(ui).get_fans().row_data(on(ui).get_selected().max(0) as usize).map(|f| f.id.into())
}

/// What the page says about the chosen fan.
fn mode_shown(ui: &SettingsWindow) -> Mode {
    let u = on(ui);
    match u.get_mode() {
        1 if u.get_ability() == 3 => Mode::Fixed { duty: 100 },
        1 => Mode::Fixed { duty: u.get_fixed().round() as u8 },
        2 => Mode::Curve(Curve {
            sensor: SENSORS.with(|s| s.borrow().get(u.get_sensor().max(0) as usize).cloned()).unwrap_or(HOTTEST.into()),
            points: u.get_points().iter().map(|p| (p.t.round() as u8, p.duty.round() as u8)).collect(),
            hysteresis: u.get_hysteresis().round() as u8,
            smooth: u.get_smooth().round() as u8,
        }),
        _ => Mode::Auto,
    }
}

fn send_mode(ui: &SettingsWindow) {
    if let Some(fan) = id_of_chosen(ui) {
        send(Request::Set { fan, mode: Some(mode_shown(ui)) });
    }
}

fn send_mode_later(ui: &SettingsWindow) {
    // Answers on their way would put the slider back.
    CHANGE.set(CHANGE.get().wrapping_add(1));
    let weak = ui.as_weak();
    LATER.with(|t| {
        t.start(slint::TimerMode::SingleShot, Duration::from_millis(250), move || {
            if let Some(ui) = weak.upgrade() {
                send_mode(&ui);
            }
        })
    });
}

/// Moves one point; it stays between its neighbours and takes them along up or down, for a curve
/// never falls with heat.
fn moved(points: &[(f32, f32)], i: usize, t: f32, duty: f32) -> Vec<(f32, f32)> {
    let mut v = points.to_vec();
    let low = if i == 0 { 20.0 } else { v[i - 1].0 + 1.0 };
    let high = v.get(i + 1).map_or(100.0, |p| p.0 - 1.0);
    v[i] = (t.clamp(low, high.max(low)), duty);
    v[..i].iter_mut().for_each(|p| p.1 = p.1.min(duty));
    v[i + 1..].iter_mut().for_each(|p| p.1 = p.1.max(duty));
    v
}

/// Adds a point; without a place, in the middle of the widest gap. Returns where it went.
fn added(points: &[(f32, f32)], place: Option<(f32, f32)>) -> Option<(Vec<(f32, f32)>, usize)> {
    if points.len() >= favor_fans::config::MAX_POINTS {
        return None;
    }
    let (t, duty) = place.or_else(|| {
        let w = points.windows(2).max_by(|a, b| (a[1].0 - a[0].0).total_cmp(&(b[1].0 - b[0].0)))?;
        Some((((w[0].0 + w[1].0) / 2.0).round(), ((w[0].1 + w[1].1) / 2.0).round()))
    })?;
    if points.iter().any(|p| (p.0 - t).abs() < 1.0) {
        return None;
    }
    let i = points.iter().take_while(|p| p.0 < t).count();
    let mut v = points.to_vec();
    v.insert(i, (t, duty));
    Some((moved(&v, i, t, duty), i))
}

fn points(ui: &SettingsWindow) -> Vec<(f32, f32)> {
    on(ui).get_points().iter().map(|p| (p.t, p.duty)).collect()
}

fn set_points(ui: &SettingsWindow, v: Vec<(f32, f32)>) {
    let u = on(ui);
    show_rows(u.get_points(), v.into_iter().map(|(t, duty)| FanPoint { t, duty }).collect(), |m| u.set_points(m));
}

/// Looks after the fans once a second while the page is open.
pub fn shown(ui: &SettingsWindow, page: i32) {
    static PAGE: Watched = Watched::new();
    let here = page == FANS_PAGE;
    if here {
        SERVICE.with(|s| s.get_or_init(|| requests(ui)).clone());
    }
    let weak = ui.as_weak();
    PAGE.shown(here, move || {
        let asked = weak.upgrade_in_event_loop(|ui| {
            if !on(&ui).get_holding() && !LATER.with(slint::Timer::running) {
                send(Request::State);
            }
        });
        std::thread::sleep(Duration::from_secs(1));
        asked.is_ok()
    });
}

pub fn wire(ui: &SettingsWindow) {
    SERVICE.with(|s| s.get_or_init(|| requests(ui)).clone());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let present = favor_fans::present();
        let _ = weak.upgrade_in_event_loop(move |ui| on(&ui).set_present(present));
    });
    connect(ui);
}

pub fn connect(ui: &SettingsWindow) {
    let u = on(ui);
    macro_rules! with_ui {
        (|$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            move |$($a),*| {
                if let Some($ui) = weak.upgrade() {
                    $body
                }
            }
        }};
    }
    u.on_pick(with_ui!(|ui, i| {
        // What a slider was about to say belongs to the fan before.
        if LATER.with(slint::Timer::running) {
            send_mode(&ui);
        }
        if let Some(f) = on(&ui).get_fans().row_data(i.max(0) as usize) {
            CHOSEN.with(|c| *c.borrow_mut() = f.id.into());
        }
        on(&ui).set_point(-1);
        if let Some(s) = LAST.take() {
            show_state(&ui, s);
        }
    }));
    u.on_use(|id| send(Request::Use(id.into())));
    u.on_find(with_ui!(|ui| if let Some(id) = id_of_chosen(&ui) { send(Request::Find(id)) }));
    u.on_rename(with_ui!(|ui, name| if let Some(fan) = id_of_chosen(&ui) { send(Request::Name { fan, name: name.into() }) }));
    u.on_set_role(with_ui!(|ui, i| if let Some(fan) = id_of_chosen(&ui) { send(Request::Role { fan, role: ROLES.get(i.max(0) as usize).copied() }) }));
    u.on_name_asked(with_ui!(|ui, i| send(Request::Role { fan: on(&ui).get_asked().into(), role: ROLES.get(i.max(0) as usize).copied() })));
    u.on_find_asked(with_ui!(|ui| send(Request::Find(on(&ui).get_asked().into()))));
    u.on_set_mode(with_ui!(|ui, i| {
        let u = on(&ui);
        // The page already says the new one; how it was until now is in the last answer.
        let was = LAST.with(|l| {
            let l = l.borrow();
            let s = l.as_ref()?;
            let f = s.fans.get(u.get_selected().max(0) as usize)?;
            Some((f.mode.clone(), s.config.profile(&s.config.active).map(|p| if p.base.is_empty() { p.id.clone() } else { p.base.clone() }).unwrap_or_default(), f.role))
        });
        match (i, was) {
            (2, Some((Mode::Auto | Mode::Fixed { .. }, _, Role::Unknown))) => show_curve(&ui, &careful()),
            (2, Some((Mode::Auto | Mode::Fixed { .. }, base, role))) => {
                let base = if READY.contains(&base.as_str()) { base.as_str() } else { "normal" };
                // A pump has no curve of its own.
                let role = if role == Role::Pump { Role::Cpu } else { role };
                if let Mode::Curve(c) = ready(base, role) {
                    show_curve(&ui, &c);
                    u.set_sensor(SENSORS.with(|l| l.borrow().iter().position(|x| *x == c.sensor)).unwrap_or(0) as i32);
                }
            }
            (1, Some((Mode::Auto | Mode::Curve(_), _, Role::Unknown))) => u.set_fixed(u.get_now_duty().max(Role::Pump.floor().into())),
            (1, Some((Mode::Auto | Mode::Curve(_), ..))) => u.set_fixed(u.get_now_duty().max(u.get_floor()).max(20.0)),
            _ => {}
        }
        u.set_mode(i);
        send_mode(&ui);
    }));
    u.on_set_fixed(with_ui!(|ui, _v| send_mode_later(&ui)));
    u.on_set_hysteresis(with_ui!(|ui, _v| send_mode_later(&ui)));
    u.on_set_smooth(with_ui!(|ui, _v| send_mode_later(&ui)));
    u.on_set_sensor(with_ui!(|ui, _i| send_mode(&ui)));
    u.on_move_point(with_ui!(|ui, i, t, duty| {
        let v = points(&ui);
        if (i as usize) < v.len() {
            set_points(&ui, moved(&v, i as usize, t, duty));
        }
    }));
    u.on_let_go(with_ui!(|ui| send_mode(&ui)));
    u.on_add_point(with_ui!(|ui, t, duty| {
        if let Some((v, i)) = added(&points(&ui), (t >= 0.0).then_some((t, duty))) {
            set_points(&ui, v);
            on(&ui).set_point(i as i32);
            send_mode(&ui);
        }
    }));
    u.on_remove_point(with_ui!(|ui, i| {
        let mut v = points(&ui);
        if v.len() > 2 && (i as usize) < v.len() {
            v.remove(i as usize);
            on(&ui).set_point(-1);
            set_points(&ui, v);
            send_mode(&ui);
        }
    }));
    u.on_as_ready(with_ui!(|ui| if let Some(fan) = id_of_chosen(&ui) { send(Request::Set { fan, mode: None }) }));
    u.on_set_follow(|on| send(Request::Follow(on)));
    u.on_set_by_power(|mode, i| {
        let id = LAST.with(|l| l.borrow().as_ref().and_then(|s| profile_ids(s).get(i.max(0) as usize).cloned()));
        if let Some(profile) = id {
            send(Request::ByPower { mode: mode as u8, profile });
        }
    });
    u.on_ask_new_mix(with_ui!(|ui| open_mix(&ui, None)));
    u.on_ask_mix(with_ui!(|ui, id| open_mix(&ui, Some(&id))));
    u.on_toggle_sensor(with_ui!(|ui, i| {
        let rows = on(&ui).get_mix_sensors();
        if let Some(mut r) = rows.row_data(i as usize) {
            r.picked = !r.picked;
            rows.set_row_data(i as usize, r);
        }
        on(&ui).set_mix_ready((2..=8).contains(&rows.iter().filter(|r| r.picked).count()));
    }));
    u.on_remove_mix(with_ui!(|ui| send(Request::RemoveMix(on(&ui).get_mix_id().into()))));
    u.on_answer(with_ui!(|ui| {
        let u = on(&ui);
        let name: String = u.get_text().into();
        match u.get_asking() {
            1 => send(Request::Create(name)),
            2 => send(Request::Rename { profile: u.get_active().into(), name }),
            3 => send(Request::Mix(Mix {
                id: u.get_mix_id().into(),
                name,
                sensors: u.get_mix_sensors().iter().filter(|r| r.picked).map(|r| r.id.into()).collect(),
                average: u.get_mix_average() == 1,
            })),
            _ => {}
        }
    }));
    u.on_remove_profile(with_ui!(|ui| send(Request::Remove(on(&ui).get_active().into()))));
}

fn open_mix(ui: &SettingsWindow, id: Option<&str>) {
    let u = on(ui);
    let rows = LAST.with(|l| {
        let l = l.borrow();
        let s = l.as_ref()?;
        let old = id.and_then(|id| s.config.mixes.iter().find(|m| m.id == id));
        u.set_mix_id(old.map(|m| m.id.as_str()).unwrap_or_default().into());
        u.set_text(old.map(|m| m.name.as_str()).unwrap_or_default().into());
        u.set_mix_average(old.is_some_and(|m| m.average).into());
        u.set_mix_ready(old.is_some());
        Some(rows_of_sensors(s, old.map_or(&[], |m| &m.sensors)))
    });
    if let Some(rows) = rows {
        u.set_mix_sensors(ModelRc::new(VecModel::from(rows)));
        u.set_asking(3);
    }
}

/// A computer for the pictures of the pages and for tests.
fn made_up(active: &str) -> State {
    let fan = |n: u32, label: Option<&str>, role, rpm: u32, duty, mode, temp: Option<f32>, trouble| FanNow {
        id: format!("board/fan{n}"),
        chip: "nct6798".into(),
        number: n,
        label: label.map(String::from),
        role,
        rpm: Some(rpm),
        most: Some(2100),
        duty: Some(duty),
        ability: Ability::Speed,
        mode,
        changed: n == 1,
        held: active != AUTO,
        trouble,
        temp,
        limit: 95.0,
    };
    let own = active != AUTO;
    let or_auto = |m: Mode| if own { m } else { Mode::Auto };
    let sensor = |id: &str, kind, label: &str, t| SensorNow { id: id.into(), kind, chip: "chip".into(), label: Some(label.into()), temp: Some(t), asleep: false };
    let mut config = favor_fans::Config::default();
    config.create("Night");
    config.mixes.push(Mix { id: "m1".into(), name: "Case".into(), sensors: vec!["b".into(), "d".into()], average: false });
    config.active = active.into();
    config.follow_power = own;
    State {
        fans: vec![
            fan(1, Some("cpu fan"), Role::Cpu, 1240, 52, or_auto(ready("normal", Role::Cpu)), own.then_some(58.0), None),
            fan(2, Some("pump"), Role::Pump, 2050, 85, or_auto(ready("normal", Role::Pump)), None, None),
            fan(3, None, Role::Unknown, 760, 40, Mode::Auto, None, None),
            fan(4, None, Role::Case, 0, 30, or_auto(Mode::Fixed { duty: 30 }), None, own.then_some(Trouble::Stopped)),
        ],
        sensors: vec![
            sensor("c", Kind::Cpu, "Package id 0", 58.0),
            sensor("g", Kind::Gpu, "edge", 71.0),
            sensor("d", Kind::Disk, "Samsung SSD 990 PRO 2TB", 43.0),
            sensor("b", Kind::Board, "SYSTIN", 34.0),
        ],
        cpu: Some(58.0),
        gpu: Some(71.0),
        hot: false,
        modes: true,
        gpu_fan: true,
        config,
    }
}

pub fn demo_data(ui: &SettingsWindow) {
    on(ui).set_present(true);
    show_state(ui, made_up("normal"));
}

/// The person said that the third fan is no pump.
#[cfg(test)]
pub fn demo_named(ui: &SettingsWindow) {
    let mut s = made_up("normal");
    s.fans[2].role = Role::Other;
    show_state(ui, s);
}

/// The fan nobody named has a curve made by hand.
pub fn demo_unnamed(ui: &SettingsWindow) {
    let mut s = made_up("normal");
    s.fans[2].mode = Mode::Curve(careful());
    s.fans[2].temp = Some(71.0);
    CHOSEN.with(|c| *c.borrow_mut() = s.fans[2].id.clone());
    show_state(ui, s);
    CHOSEN.with(|c| c.borrow_mut().clear());
}

/// The computer runs its fans itself, and the question about a new sensor is open.
pub fn demo_auto(ui: &SettingsWindow) {
    show_state(ui, made_up(AUTO));
    open_mix(ui, Some("m1"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_point_takes_its_neighbours_along() {
        let v = [(40.0, 20.0), (60.0, 50.0), (80.0, 100.0)];
        assert_eq!(moved(&v, 1, 90.0, 10.0), [(40.0, 10.0), (79.0, 10.0), (80.0, 100.0)]);
        assert_eq!(moved(&v, 0, 5.0, 60.0), [(20.0, 60.0), (60.0, 60.0), (80.0, 100.0)]);
        assert_eq!(moved(&v, 2, 120.0, 70.0), [(40.0, 20.0), (60.0, 50.0), (100.0, 70.0)]);
    }

    #[test]
    fn a_new_point_finds_its_place() {
        let v = [(40.0, 20.0), (50.0, 30.0), (80.0, 100.0)];
        assert_eq!(added(&v, None), Some((vec![(40.0, 20.0), (50.0, 30.0), (65.0, 65.0), (80.0, 100.0)], 2)));
        assert_eq!(added(&v, Some((30.0, 25.0))).unwrap(), (vec![(30.0, 25.0), (40.0, 25.0), (50.0, 30.0), (80.0, 100.0)], 0));
        assert_eq!(added(&v, Some((50.0, 25.0))), None);
        let full: Vec<(f32, f32)> = (0..10).map(|i| (20.0 + 5.0 * i as f32, 50.0)).collect();
        assert_eq!(added(&full, None), None);
    }

    #[test]
    fn a_fan_that_may_be_a_pump_is_asked_about_until_it_is_named() {
        let mut s = made_up("quiet");
        s.fans[3].role = Role::Unknown;
        let names = |s: &State, chosen| asked(s, chosen).map(|f| f.number);
        assert_eq!((names(&s, None), names(&s, Some("board/fan4")), names(&s, Some("board/fan1"))), (Some(3), Some(4), Some(3)));
        assert_eq!(s.fans.iter().map(|f| card(&s, f).asks).collect::<Vec<_>>(), [false, false, true, true]);
        s.fans[2].role = Role::Other;
        assert_eq!(names(&s, Some("board/fan3")), Some(4));
        for r in &ROLES[1..] {
            s.fans[3].role = *r;
            assert_eq!(names(&s, None), None, "{r:?}");
        }
        s.fans[3].role = Role::Unknown;
        s.fans[3].ability = Ability::None;
        assert_eq!(names(&s, None), None, "nothing can slow it down");
        assert_eq!(names(&made_up(AUTO), None), None, "the computer runs it");
    }

    #[test]
    fn fans_are_named_in_words() {
        favor_config::i18n::set_lang("en");
        let mut s = made_up("normal");
        assert_eq!(s.fans.iter().map(|f| fan_name(&s, f)).collect::<Vec<_>>(), ["Processor fan", "Pump", "Fan 3", "Fan 4"]);
        s.config.names.insert("board/fan3".into(), "Rear".into());
        s.fans[3].label = Some("CHA_FAN1".into());
        assert_eq!((fan_name(&s, &s.fans[2]), fan_name(&s, &s.fans[3])), ("Rear".into(), "CHA_FAN1".into()));
        assert_eq!(card(&s, &s.fans[0]).follows, "Processor · 58°");
        assert_eq!(choice_name(&s, "mix:m1"), "Case");
    }
}
