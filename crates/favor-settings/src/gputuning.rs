//! Settings → Graphics → one card: its readings and its tuning. The card is read and set by
//! `favor-power --gpu`, and only while the page is open; what is chosen here is a draft until
//! "Apply". Without the service the card is read directly and cannot be set.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use favor_config::i18n::{pick, size};
use favor_config::tr;
use favor_power::gpu::{ask, Answer, Failure, Request, View, TRIAL};
use favor_sys::gpuctl::store::{LONGEST_NAME, MOST_PROFILES};
use favor_sys::gpuctl::{self, Brake, Caps, Card, Fan, FanCaps, Info, Knob, Live, Tuning, CURVE_POINTS};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::watched::Watched;
use crate::{GpuFanPoint, GpuChart, GpuFact, GpuGauge, GpuKnob, GpuProfile, GpuUi, SettingsWindow};

const PAGE: i32 = 24;
/// The driver of NVIDIA is asked more rarely: it has crashed from frequent questions.
const EVERY: Duration = Duration::from_secs(2);
const EVERY_NVIDIA: Duration = Duration::from_secs(3);
/// As long as the charts are.
const SPAN: Duration = Duration::from_secs(120);

/// °C from which a card is hot and too hot.
const WARM: f32 = 82.0;
const HOT: f32 = 94.0;

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    load: Option<f32>,
    temp: Option<f32>,
    power: Option<f32>,
    clock: Option<f32>,
}

#[derive(Default)]
struct Page {
    view: Option<View>,
    /// How the card is set, and how the person wants it.
    base: Tuning,
    draft: Tuning,
    /// The curve that was here before another kind of fan was tried.
    curve: Option<Vec<(i32, i32)>>,
    history: VecDeque<Sample>,
    cards: Vec<Info>,
    /// Read directly: there is no service.
    direct: bool,
    unlocked: bool,
    /// The card is set anew: the draft follows it.
    follow: bool,
}

thread_local! {
    static STATE: RefCell<Page> = RefCell::default();
}

/// What the worker asks about.
#[derive(Clone, Default, PartialEq)]
struct Target {
    /// `vvvv:dddd` of the card that was pressed.
    id: String,
    /// The card itself, once known.
    key: String,
}

static TARGET: Mutex<Target> = Mutex::new(Target { id: String::new(), key: String::new() });
/// Counts what the person did: an answer from before that is old.
static AGE: AtomicU32 = AtomicU32::new(0);
static SEEN: AtomicBool = AtomicBool::new(true);
static HURRY: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
static WATCH: Watched = Watched::new();

fn target() -> Target {
    TARGET.lock().map(|t| t.clone()).unwrap_or_default()
}

fn hurry() {
    if let Ok(mut h) = HURRY.0.lock() {
        *h = true;
    }
    HURRY.1.notify_all();
}

fn rest(time: Duration) {
    let Ok(h) = HURRY.0.lock() else { return std::thread::sleep(time) };
    if let Ok((mut h, _)) = HURRY.1.wait_timeout_while(h, time, |h| !*h) {
        *h = false;
    }
}

// ---- Words ----------------------------------------------------------------------------------

fn mhz(v: impl std::fmt::Display) -> String {
    format!("{v} {}", pick("МГц", "MHz", "МГц"))
}

fn watts(v: impl std::fmt::Display) -> String {
    tr!("{} Вт", "{} W", "{} Вт", v)
}

fn millivolts(v: impl std::fmt::Display) -> String {
    format!("{v} {}", pick("мВ", "mV", "мВ"))
}

/// The number at the end of `core12`.
fn step_of(name: &str) -> Option<(&str, usize)> {
    let word = name.trim_end_matches(|c: char| c.is_ascii_digit());
    Some((word, name[word.len()..].parse().ok()?))
}

fn title(name: &str) -> String {
    match name {
        "power" => return pick("Предел мощности", "Power limit", "Межа потужності").into(),
        "core_min" => return pick("Наименьшая частота ядра", "Lowest GPU clock", "Найменша частота ядра").into(),
        "core_max" => return pick("Наибольшая частота ядра", "Highest GPU clock", "Найбільша частота ядра").into(),
        "mem_min" => return pick("Наименьшая частота памяти", "Lowest memory clock", "Найменша частота пам'яті").into(),
        "mem_max" => return pick("Наибольшая частота памяти", "Highest memory clock", "Найбільша частота пам'яті").into(),
        "core_offset" => return pick("Прибавка к частоте ядра", "Added to the GPU clock", "Додаток до частоти ядра").into(),
        "mem_offset" => return pick("Прибавка к частоте памяти", "Added to the memory clock", "Додаток до частоти пам'яті").into(),
        "voltage" => return pick("Прибавка к напряжению", "Added to the voltage", "Додаток до напруги").into(),
        _ => {}
    }
    let word = name.split('_').next().unwrap_or(name);
    match step_of(word) {
        Some(("curve", i)) => tr!("Кривая напряжения, точка {}", "Voltage curve, point {}", "Крива напруги, точка {}", i + 1),
        Some(("mem", i)) => tr!("Память, ступень {}", "Memory, step {}", "Пам'ять, щабель {}", i + 1),
        Some((_, i)) => tr!("Ядро, ступень {}", "GPU, step {}", "Ядро, щабель {}", i + 1),
        None => name.into(),
    }
}

/// The steps of an Adreno are known by their clocks.
fn title_in(k: &Knob, caps: &Caps) -> String {
    let named = || {
        let (state, unit) = k.name.split_once('_')?;
        caps.knob(&format!("{state}_level"))?;
        let clock = mhz(caps.knob(&format!("{state}_mhz"))?.factory);
        let what = if unit == "level" { pick("Напряжение", "Voltage", "Напруга") } else { pick("Частота ядра", "GPU clock", "Частота ядра") };
        Some(format!("{clock} · {what}"))
    };
    named().unwrap_or_else(|| title(&k.name))
}

/// The steps of an Adreno: two sliders for each.
fn is_step(k: &Knob, caps: &Caps) -> bool {
    k.name.split_once('_').is_some_and(|(state, _)| caps.knob(&format!("{state}_level")).is_some())
}

fn starved(l: &Live) -> Option<String> {
    let real = l.real_mhz.filter(|_| l.held_by.contains(&Brake::Voltage))?;
    let set = l.core_mhz.filter(|set| *set > real)?;
    Some(tr!("Она сама замедляется: задано {}, на деле {}. Поднимите напряжение или снизьте частоту.", "It slows itself down: {} are set, really it runs at {}. Raise the voltage or lower the clock.", "Вона сама сповільнюється: задано {}, насправді {}. Підніміть напругу або знизьте частоту.", mhz(set), mhz(real)))
}

fn is_added(name: &str) -> bool {
    name.ends_with("_offset") || name == "voltage"
}

fn amount(name: &str, v: i32) -> String {
    let n = if is_added(name) && v > 0 { format!("+{v}") } else { v.to_string().replace('-', "−") };
    if name == "power" {
        watts(n)
    } else if name == "voltage" || name.ends_with("_mv") {
        millivolts(n)
    } else if name.ends_with("_level") {
        n
    } else {
        mhz(n)
    }
}

fn mode_name(word: &str) -> String {
    match word {
        "auto" | "base" | "simple_ondemand" => pick("Автоматически", "Automatic", "Автоматично"),
        "adaptive" => pick("По нагрузке", "By the load", "За навантаженням"),
        "performance" | "high" => pick("Всегда наибольшие", "Always the highest", "Завжди найбільші"),
        "low" | "powersave" => pick("Всегда наименьшие", "Always the lowest", "Завжди найменші"),
        "power_saving" => pick("Экономия энергии", "Power saving", "Заощадження енергії"),
        "consistent" => pick("Постоянные", "Constant", "Сталі"),
        other => other,
    }
    .into()
}

fn workload_name(word: &str) -> String {
    match word {
        "BOOTUP_DEFAULT" => pick("Автоматически", "Automatic", "Автоматично").into(),
        "3D_FULL_SCREEN" => pick("Игры", "Games", "Ігри").into(),
        "POWER_SAVING" => pick("Экономия энергии", "Power saving", "Заощадження енергії").into(),
        "VIDEO" => pick("Видео", "Video", "Відео").into(),
        "COMPUTE" => pick("Вычисления", "Computing", "Обчислення").into(),
        // Words of the driver, as every program of this kind shows them.
        other => {
            let t = other.replace('_', " ").to_lowercase();
            if t.len() <= 3 { t.to_uppercase() } else { t[..1].to_uppercase() + &t[1..] }
        }
    }
}

fn place_name(word: &str) -> String {
    match word {
        "junction" | "hotspot" => pick("Горячая точка", "Hot spot", "Гаряча точка").into(),
        "mem" | "vram" => pick("Память", "Memory", "Пам'ять").into(),
        "edge" | "pkg" => "GPU".into(),
        "" => pick("Температура", "Temperature", "Температура").into(),
        other => other.into(),
    }
}

pub fn failure(f: &Failure) -> String {
    match f {
        Failure::NoService => pick("Служба не отвечает", "The service does not answer", "Служба не відповідає").into(),
        Failure::Denied => pick("Изменить это может только администратор.", "Only an administrator can change this.", "Змінити це може лише адміністратор.").into(),
        Failure::BadRequest => pick("Карта не принимает такие настройки.", "The card does not take such settings.", "Карта не приймає таких налаштувань.").into(),
        Failure::Gone => pick("Карта не найдена", "Card not found", "Карту не знайдено").into(),
        Failure::Refused(why) => tr!("Драйвер отказал: {}", "The driver refused: {}", "Драйвер відмовив: {}", why),
        Failure::NotSaved => pick("Не удалось сохранить. Попробуйте ещё раз.", "Could not save it. Try again.", "Не вдалося зберегти. Спробуйте ще раз.").into(),
    }
}

// ---- The draft ------------------------------------------------------------------------------

/// How the card is set now. What another program has set counts too: "Apply" would otherwise
/// silently take it back.
fn base(v: &View) -> Tuning {
    let mut t = v.tuning.clone();
    if t.is_factory() && v.config.active.is_empty() {
        t.knobs = v.caps.knobs.iter().filter(|k| k.now != k.factory && k.takes(k.now)).map(|k| (k.name.clone(), k.now)).collect();
        t.mode = Some(v.caps.mode.clone()).filter(|m| v.caps.modes.contains(m));
        if t.mode == v.caps.modes.first().cloned() {
            t.mode = None;
            t.workload = v.caps.workload;
        }
    }
    let t = t.tidy(&v.caps);
    if t.fits(&v.caps) { t } else { v.tuning.clone() }
}

fn value(t: &Tuning, caps: &Caps, name: &str) -> Option<i32> {
    t.knobs.get(name).copied().or_else(|| caps.knob(name).map(|k| k.factory))
}

/// The neighbours of a value may not stand on its wrong side.
fn set_knob(t: &mut Tuning, caps: &Caps, name: &str, v: i32) {
    let Some(k) = caps.knob(name) else { return };
    let mut v = k.nearest(v);
    if let Some((state, unit)) = name.split_once('_') {
        if let Some((word, i)) = step_of(state).filter(|(w, _)| matches!(*w, "core" | "mem")) {
            let of = |i: usize| value(t, caps, &format!("{word}{i}_{unit}"));
            let low = i.checked_sub(1).and_then(of).unwrap_or(i32::MIN);
            v = v.max(low).min(of(i + 1).unwrap_or(i32::MAX));
        }
    }
    t.knobs.insert(name.into(), v);
    for word in ["core", "mem"] {
        let (low, high) = (format!("{word}_min"), format!("{word}_max"));
        let other = if name == low { &high } else if name == high { &low } else { continue };
        if let (Some(a), Some(b)) = (value(t, caps, &low), value(t, caps, &high)) {
            if a > b {
                t.knobs.insert(other.clone(), v);
            }
        }
    }
}

/// One press of plus or minus.
fn stepped(k: &Knob, v: i32, by: i32) -> i32 {
    if !k.stops.is_empty() {
        let next = if by > 0 { k.stops.iter().find(|s| **s > v) } else { k.stops.iter().rev().find(|s| **s < v) };
        return next.copied().unwrap_or(v);
    }
    let step = match k.name.as_str() {
        "power" | "voltage" => 5,
        "mem_offset" => 50,
        n if n.ends_with("_mv") => 5,
        "core_offset" => 10,
        // A step of the driver: where the limit of a chip is takes small steps to find.
        n if n.ends_with("_mhz") => 5,
        _ => 25,
    };
    (v + by * step).clamp(k.min, k.max)
}

/// A place on the line as a value: round numbers, and the factory one is easy to hit.
fn from_share(k: &Knob, share: f32) -> i32 {
    let room = (k.max - k.min) as f32;
    let raw = k.min as f32 + room * share;
    if (raw - k.factory as f32).abs() < room * 0.012 {
        return k.factory;
    }
    let grain = if k.name == "power" || k.name.ends_with("_mv") || k.name == "voltage" || room < 200.0 { 1.0 } else { 5.0 };
    k.nearest(((raw / grain).round() * grain) as i32)
}

fn share(v: i32, (min, max): (i32, i32)) -> f32 {
    (v - min) as f32 / (max - min).max(1) as f32
}

/// Quiet while cool, full speed when hot, within what the card takes.
fn first_curve(c: &FanCaps) -> Vec<(i32, i32)> {
    let at = |(min, max): (i32, i32), s: f32| min + ((max - min) as f32 * s).round() as i32;
    [(0.2, 0.0), (0.4, 0.14), (0.58, 0.36), (0.76, 0.68), (0.94, 1.0)].iter().map(|(t, s)| (at(c.temp, *t), at(c.speed, *s))).collect()
}

fn move_point(p: &mut [(i32, i32)], i: usize, t: i32, s: i32, c: &FanCaps) {
    if i >= p.len() {
        return;
    }
    let left = if i > 0 { (p[i - 1].0 + 1, p[i - 1].1) } else { (c.temp.0, c.speed.0) };
    let right = p.get(i + 1).map_or((c.temp.1, c.speed.1), |n| (n.0 - 1, n.1));
    p[i] = (t.min(right.0).max(left.0), s.min(right.1).max(left.1));
}

impl Page {
    fn caps(&self) -> Caps {
        self.view.as_ref().map(|v| v.caps.clone()).unwrap_or_default()
    }

    fn may_change(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.may_change)
    }

    fn changed(&self) -> bool {
        let caps = self.caps();
        self.draft.clone().tidy(&caps) != self.base.clone().tidy(&caps)
    }

    fn take(&mut self, v: View) {
        let changed = self.changed();
        let same = self.view.as_ref().is_some_and(|o| o.info.key == v.info.key);
        if !same {
            self.history.clear();
            self.curve = None;
        }
        self.base = base(&v);
        self.view = Some(v);
        // A new draft survives new readings, but not another card or a card set anew.
        if !same || self.follow || !changed || !self.draft.fits(&self.caps()) {
            self.draft = self.base.clone();
        }
        self.follow = false;
    }

    fn remember(&mut self, at: Instant) {
        let Some(l) = self.view.as_ref().map(|v| &v.live).filter(|l| !l.asleep) else { return };
        let s = Sample { at, load: l.load, temp: hottest(l), power: l.power_w, clock: l.core_mhz.map(|v| v as f32) };
        self.history.push_back(s);
        while self.history.front().is_some_and(|s| at.duration_since(s.at) > SPAN) {
            self.history.pop_front();
        }
    }

    fn names(&self) -> Vec<String> {
        self.view.as_ref().map(|v| v.config.profiles.keys().cloned().collect()).unwrap_or_default()
    }

    fn free_name(&self) -> String {
        let taken = self.names();
        let first = pick("Мои настройки", "My settings", "Мої налаштування").to_string();
        std::iter::once(first.clone()).chain((2..).map(|i| format!("{first} {i}"))).find(|n| !taken.contains(n)).unwrap_or(first)
    }
}

/// The temperature of the card itself; the memory has its own limits.
fn hottest(l: &Live) -> Option<f32> {
    l.temps.iter().filter(|(n, _)| !matches!(n.as_str(), "mem" | "vram")).map(|t| t.1).reduce(f32::max)
}

fn alarm(temp: f32) -> i32 {
    i32::from(temp >= WARM) + i32::from(temp >= HOT)
}

// ---- The page -------------------------------------------------------------------------------

/// Writes only the rows that differ: the others are not drawn again, and what is held stays held.
fn put<T: Clone + PartialEq + 'static>(now: ModelRc<T>, set: impl FnOnce(ModelRc<T>), new: Vec<T>) {
    if now.row_count() != new.len() || now.as_any().downcast_ref::<VecModel<T>>().is_none() {
        return set(ModelRc::new(VecModel::from(new)));
    }
    for (i, n) in new.into_iter().enumerate() {
        if now.row_data(i).as_ref() != Some(&n) {
            now.set_row_data(i, n);
        }
    }
}

fn texts(v: impl IntoIterator<Item = String>) -> Vec<SharedString> {
    v.into_iter().map(SharedString::from).collect()
}

fn gauges(v: &View) -> Vec<GpuGauge> {
    let l = &v.live;
    let g = |label: &str, value: String, unit: String, share: f32, alarm: i32| GpuGauge { label: label.into(), value: value.into(), unit: unit.into(), share: share.clamp(0.0, 1.0), alarm };
    let mut out = vec![];
    if let Some(p) = l.load {
        out.push(g(pick("Загрузка", "Load", "Навантаження"), format!("{p:.0}"), "%".into(), p / 100.0, 0));
    }
    if let Some(t) = hottest(l) {
        out.push(g(pick("Температура", "Temperature", "Температура"), format!("{t:.0}"), "°C".into(), (t - 20.0) / 85.0, alarm(t)));
    }
    if let Some(p) = l.power_w {
        let most = v.caps.knob("power").map_or(0.0, |k| k.now.max(k.factory) as f32).max(p);
        out.push(g(pick("Мощность", "Power", "Потужність"), format!("{p:.0}"), pick("Вт", "W", "Вт").into(), p / most.max(1.0), 0));
    }
    if let (Some(used), Some(all)) = (l.vram_used, l.vram_total.filter(|a| *a > 0)) {
        let part = used as f32 / all as f32;
        let (n, unit) = split_size(used);
        out.push(g(pick("Видеопамять", "Video memory", "Відеопам'ять"), n, format!("{unit} / {}", size(all).replace([',', '.'], " ").split(' ').next().unwrap_or_default()), part, i32::from(part > 0.95)));
    }
    if let Some((c, k)) = l.core_mhz.filter(|_| out.len() < 4).zip(v.caps.knob("core_max")) {
        out.push(g(pick("Частота ядра", "GPU clock", "Частота ядра"), c.to_string(), pick("МГц", "MHz", "МГц").into(), c as f32 / k.max.max(1) as f32, 0));
    }
    out
}

/// «8,3» and «ГБ».
fn split_size(bytes: u64) -> (String, String) {
    let s = size(bytes);
    s.split_once(' ').map_or_else(|| (s.clone(), String::new()), |(a, b)| (a.into(), b.into()))
}

/// What the gauges do not show.
fn now(v: &View) -> Vec<GpuFact> {
    let l = &v.live;
    let shown = gauges(v).len();
    let f = |label: &str, value: String| GpuFact { label: label.into(), value: value.into() };
    let mut out = vec![];
    // The last gauge is the clock when there are few others.
    let clock_is_a_gauge = v.caps.knob("core_max").is_some() && shown > [l.load.is_some(), hottest(l).is_some(), l.power_w.is_some(), l.vram_total.is_some_and(|a| a > 0) && l.vram_used.is_some()].iter().filter(|x| **x).count();
    if let Some(c) = l.core_mhz.filter(|_| !clock_is_a_gauge) {
        out.push(f(pick("Частота ядра", "GPU clock", "Частота ядра"), mhz(c)));
    }
    if let Some(c) = l.mem_mhz {
        out.push(f(pick("Частота памяти", "Memory clock", "Частота пам'яті"), mhz(c)));
    }
    if let Some(c) = l.voltage_mv {
        out.push(f(pick("Напряжение", "Voltage", "Напруга"), millivolts(c)));
    }
    let rpm = |r: u32| tr!("{} об/мин", "{} rpm", "{} об/хв", r);
    match (l.fan_pct, l.fan_rpm) {
        (Some(p), Some(r)) => out.push(f(pick("Вентилятор", "Fan", "Вентилятор"), format!("{p:.0}% · {}", rpm(r)))),
        (Some(p), None) => out.push(f(pick("Вентилятор", "Fan", "Вентилятор"), format!("{p:.0}%"))),
        (None, Some(r)) => out.push(f(pick("Вентилятор", "Fan", "Вентилятор"), rpm(r))),
        _ => {}
    }
    if l.temps.len() > 1 {
        out.extend(l.temps.iter().map(|(n, t)| f(&place_name(n), format!("{t:.0} °C"))));
    }
    out
}

fn facts(v: &View) -> Vec<GpuFact> {
    let mut out = vec![];
    let mut f = |label: &str, value: String| {
        if !value.trim().is_empty() {
            out.push(GpuFact { label: label.into(), value: value.into() });
        }
    };
    f(pick("Драйвер", "Driver", "Драйвер"), format!("{} {}", v.info.driver, v.info.driver_version));
    f("Video BIOS", v.info.vbios.clone());
    let link = match (v.live.pcie.as_str(), v.info.pcie.as_str()) {
        ("", best) => best.to_string(),
        (now, best) if now == best || best.is_empty() => now.to_string(),
        (now, best) => format!("{now} / {best}"),
    };
    f(pick("Подключение", "Connection", "Під'єднання"), link);
    f(pick("Место", "Place", "Місце"), v.info.slot.clone());
    out
}

/// A line of the last two minutes and what lies under it, in a box 1000 wide and `h` high.
/// The numbers are 0..1; `x` is where each stands.
fn paths(points: &[(f32, f32)], h: f32) -> (String, String) {
    let (Some(first), Some(last)) = (points.first(), points.last()) else { return Default::default() };
    let mut line = String::new();
    for (i, (x, y)) in points.iter().enumerate() {
        let _ = write!(line, "{} {:.1} {:.1} ", if i == 0 { 'M' } else { 'L' }, x * 1000.0, y * h);
    }
    let fill = format!("{line}L {:.1} {h:.1} L {:.1} {h:.1} Z", last.0 * 1000.0, first.0 * 1000.0);
    (line, fill)
}

fn charts(p: &Page, aspect: &dyn Fn(usize) -> f32) -> Vec<GpuChart> {
    let Some(end) = p.history.back().map(|s| s.at) else { return vec![] };
    let caps = p.caps();
    let drawn = std::cell::Cell::new(0);
    let one = |label: &str, of: &dyn Fn(&Sample) -> Option<f32>, (low, high): (f32, f32), text: &dyn Fn(f32) -> String, alarm: &dyn Fn(f32) -> i32| -> Option<GpuChart> {
        let v: Vec<(Instant, f32)> = p.history.iter().filter_map(|s| Some((s.at, of(s)?))).collect();
        let last = v.last()?.1;
        let high = v.iter().map(|x| x.1).fold(high, f32::max).max(low + 1.0);
        let at = |(t, v): &(Instant, f32)| {
            let x = 1.0 - end.duration_since(*t).as_secs_f32() / SPAN.as_secs_f32();
            (x * 0.98, 1.0 - ((v - low) / (high - low)).clamp(0.0, 1.0) * 0.92)
        };
        let points: Vec<(f32, f32)> = v.iter().map(at).collect();
        let (line, fill) = paths(&points, aspect(drawn.replace(drawn.get() + 1)) * 1000.0);
        let (last_x, last_y) = *points.last()?;
        Some(GpuChart { label: label.into(), value: text(last).into(), line: line.into(), fill: fill.into(), last_x, last_y, alarm: alarm(last) })
    };
    let limit = |n: &str| caps.knob(n).map_or(1.0, |k| k.now.max(k.factory) as f32);
    [
        one(pick("Загрузка", "Load", "Навантаження"), &|s| s.load, (0.0, 100.0), &|v| format!("{v:.0}%"), &|_| 0),
        one(pick("Температура", "Temperature", "Температура"), &|s| s.temp, (20.0, 100.0), &|v| format!("{v:.0} °C"), &alarm),
        one(pick("Мощность", "Power", "Потужність"), &|s| s.power, (0.0, limit("power")), &|v| watts(format!("{v:.0}")), &|_| 0),
        one(pick("Частота ядра", "GPU clock", "Частота ядра"), &|s| s.clock, (0.0, caps.knob("core_max").map_or(1.0, |k| k.max as f32)), &|v| mhz(format!("{v:.0}")), &|_| 0),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The levels of an Adreno are numbers of its maker: people see how far it is from the factory one.
fn level_of(k: &Knob, v: i32) -> Option<String> {
    let at = |level: i32| k.stops.iter().position(|s| *s == level).map(|i| i as i32);
    if !k.name.ends_with("_level") {
        return None;
    }
    Some(match at(v)? - at(k.factory)? {
        0 => pick("Заводское", "Factory", "Заводська").into(),
        n if n < 0 => format!("−{}", -n),
        n => format!("+{n}"),
    })
}

/// A limit names a step of the driver; people see the clock to which that step is set.
fn clock_of(k: &Knob, v: i32, t: &Tuning, caps: &Caps) -> i32 {
    if !["core_min", "core_max"].contains(&k.name.as_str()) || !k.stops.contains(&v) {
        return v;
    }
    let step = caps.knobs.iter().find(|s| s.factory == v && is_step(s, caps) && s.name.ends_with("_mhz"));
    step.and_then(|s| t.knobs.get(&s.name)).copied().unwrap_or(v)
}

fn knob_row(k: &Knob, t: &Tuning, caps: &Caps) -> GpuKnob {
    let v = t.knobs.get(&k.name).copied().unwrap_or(k.factory);
    let say = |v: i32| level_of(k, v).unwrap_or_else(|| amount(&k.name, clock_of(k, v, t, caps)));
    let range = format!("{} … {}", say(k.min), say(k.max));
    GpuKnob {
        title: title_in(k, caps).into(),
        note: range.into(),
        value: say(v).into(),
        share: share(v, (k.min, k.max)),
        factory_share: share(k.factory, (k.min, k.max)),
        added: is_added(&k.name),
        is_set: v != k.factory,
        risky: k.risky || k.name == "power" && v > k.factory,
        step: is_step(k, caps),
    }
}

/// What the person can change: the draft over the limits of the card.
fn show_draft(ui: &SettingsWindow, p: &Page) {
    let g = ui.global::<GpuUi>();
    let (caps, t) = (p.caps(), &p.draft);
    put(g.get_knobs(), |m| g.set_knobs(m), caps.knobs.iter().map(|k| knob_row(k, t, &caps)).collect());
    let steps: Vec<&Knob> = caps.knobs.iter().filter(|k| is_step(k, &caps)).collect();
    g.set_steps(steps.len() as i32);
    g.set_steps_set(steps.iter().filter(|k| t.knobs.get(&k.name).is_some_and(|v| *v != k.factory)).count() as i32);
    put(g.get_modes(), |m| g.set_modes(m), texts(caps.modes.iter().map(|m| mode_name(m))));
    g.set_mode(t.mode.as_ref().and_then(|m| caps.modes.iter().position(|w| w == m)).unwrap_or(0) as i32);
    put(g.get_workloads(), |m| g.set_workloads(m), texts(caps.workloads.iter().map(|w| workload_name(&w.1))));
    g.set_workload(t.workload.and_then(|n| caps.workloads.iter().position(|w| w.0 == n)).unwrap_or(0) as i32);
    g.set_changed(p.changed() && p.may_change());

    g.set_has_fan(caps.fan.is_some());
    let Some(fan) = &caps.fan else { return };
    g.set_fan_kind(match t.fan {
        None => 0,
        Some(Fan::Fixed(_)) => 1,
        Some(Fan::Curve(_)) => 2,
    });
    if let Some(Fan::Fixed(v)) = t.fan {
        g.set_fan_share(share(v, fan.speed));
        g.set_fan_value(format!("{v}%").into());
    }
    if let Some(Fan::Curve(c)) = &t.fan {
        put(g.get_points(), |m| g.set_points(m), c.iter().map(|(t, s)| GpuFanPoint { x: share(*t, fan.temp), y: *s as f32 / 100.0, label: format!("{t} °C · {s}%").into() }).collect());
    }
    let live = p.view.as_ref().and_then(|v| hottest(&v.live));
    g.set_here_x(live.map_or(-1.0, |t| ((t - fan.temp.0 as f32) / (fan.temp.1 - fan.temp.0).max(1) as f32).clamp(0.0, 1.0)));
    if let Some((t, f)) = live.zip(t.fan.as_ref()) {
        g.set_here_y(f.at(t) / 100.0);
        g.set_here(format!("{t:.0} °C").into());
    }
    g.set_temp_low(format!("{} °C", fan.temp.0).into());
    g.set_temp_high(format!("{} °C", fan.temp.1).into());
    g.set_has_fan_stop(fan.stops.is_some());
    g.set_fan_stop(t.fan_stops.or(fan.stops).unwrap_or(false));
}

fn show_charts(ui: &SettingsWindow, p: &Page) {
    let g = ui.global::<GpuUi>();
    put(g.get_charts(), |m| g.set_charts(m), charts(p, &|i| g.get_chart_aspects().row_data(i).unwrap_or(0.3)));
}

/// The graphs again, for the shape they have now.
pub fn laid_out(ui: &SettingsWindow) {
    STATE.with(|p| show_charts(ui, &p.borrow()));
}

fn show(ui: &SettingsWindow, p: &Page) {
    let g = ui.global::<GpuUi>();
    let twins = if p.cards.len() > 1 { p.cards.iter().map(|c| c.slot.clone()).collect() } else { vec![] };
    put(g.get_twins(), |m| g.set_twins(m), texts(twins));
    let Some(v) = &p.view else { return };
    g.set_loading(false);
    g.set_twin(p.cards.iter().position(|c| c.key == v.info.key).unwrap_or(0) as i32);
    g.set_asleep(v.live.asleep);
    put(g.get_gauges(), |m| g.set_gauges(m), gauges(v));
    put(g.get_now(), |m| g.set_now(m), now(v));
    put(g.get_facts(), |m| g.set_facts(m), facts(v));
    let brakes = v.live.held_by.iter().map(|b| match b {
        Brake::Power => pick("Сдерживает предел мощности", "Held back by the power limit", "Стримує межа потужності").to_string(),
        Brake::Heat => pick("Сдерживает нагрев", "Held back by heat", "Стримує нагрів").to_string(),
        Brake::Voltage => pick("Видеокарте не хватает напряжения", "The GPU lacks voltage", "Відеокарті не вистачає напруги").to_string(),
    });
    put(g.get_brakes(), |m| g.set_brakes(m), texts(brakes));
    g.set_starved(starved(&v.live).unwrap_or_default().into());

    let nothing = v.caps.nothing();
    g.set_can_tune(!nothing && !p.direct);
    g.set_may_change(v.may_change);
    g.set_why_not(
        if v.live.asleep {
            String::new()
        } else if nothing {
            pick("Драйвер этой карты ничего не даёт менять.", "The driver of this card lets nothing be changed.", "Драйвер цієї карти нічого не дає змінювати.").into()
        } else if p.direct {
            failure(&Failure::NoService)
        } else if !v.may_change {
            failure(&Failure::Denied)
        } else {
            String::new()
        }
        .into(),
    );
    let active = &v.config.active;
    put(g.get_profiles(), |m| g.set_profiles(m), v.config.profiles.keys().map(|n| GpuProfile { name: n.into(), active: n == active }).collect());
    g.set_has_profiles(!v.config.profiles.is_empty());
    // Another program may have set the card while no profile of ours is on.
    g.set_factory(active.is_empty() && p.base.is_factory());
    g.set_room_for_more(v.config.profiles.len() < MOST_PROFILES);
    g.set_at_start(v.config.at_start);
    g.set_locked(v.caps.locked);
    g.set_unlocked(p.unlocked);
    g.set_held(v.held && v.trial.is_none());
    g.set_trial(v.trial.map_or(0, |t| t.max(1) as i32));
    show_draft(ui, p);
    show_charts(ui, p);
}

fn with(ui: &SettingsWindow, f: impl FnOnce(&mut Page)) {
    STATE.with(|p| {
        let mut p = p.borrow_mut();
        if p.may_change() {
            f(&mut p);
        }
        show_draft(ui, &p);
    });
}

// ---- Asking ---------------------------------------------------------------------------------

/// The cards of this model and the one asked about.
fn look(t: &Target, direct: &mut Vec<Box<dyn Card>>) -> (Vec<Info>, Result<View, Failure>, bool) {
    let ours = |all: Vec<Info>| -> Vec<Info> { all.into_iter().filter(|c| c.id == t.id).collect() };
    let pick_key = |cards: &[Info]| cards.iter().find(|c| c.key == t.key).or(cards.first()).map(|c| c.key.clone());
    match ask(&Request::Cards) {
        Ok(Answer::Cards(all)) => {
            let cards = ours(all);
            let Some(key) = pick_key(&cards) else { return (cards, Err(Failure::Gone), false) };
            let v = match ask(&Request::Look(key)) {
                Ok(Answer::View(v)) => Ok(*v),
                Ok(_) => Err(Failure::NoService),
                Err(e) => Err(e),
            };
            (cards, v, false)
        }
        // An older or a broken system: only readings.
        _ => {
            *direct = gpuctl::find(&Arc::default(), std::mem::take(direct));
            let cards = ours(direct.iter().map(|c| c.info().clone()).collect());
            let Some(key) = pick_key(&cards) else { return (cards, Err(Failure::Gone), true) };
            let Some(c) = direct.iter_mut().find(|c| c.info().key == key) else { return (cards, Err(Failure::Gone), true) };
            let live = c.live();
            let caps = if live.asleep { Caps::default() } else { c.caps() };
            (cards, Ok(View { info: c.info().clone(), live, caps, ..View::default() }), true)
        }
    }
}

fn answered(ui: &SettingsWindow, t: &Target, cards: Vec<Info>, v: Result<View, Failure>, direct: bool) {
    let g = ui.global::<GpuUi>();
    if !g.get_open() || target() != *t {
        return;
    }
    STATE.with(|p| {
        let mut p = p.borrow_mut();
        p.cards = cards;
        p.direct = direct;
        match v {
            Ok(v) => {
                p.take(v);
                p.remember(Instant::now());
                show(ui, &p);
            }
            Err(Failure::Gone) => {
                g.set_loading(false);
                g.set_why_not(pick("Драйвер этой карты ничего не даёт менять.", "The driver of this card lets nothing be changed.", "Драйвер цієї карти нічого не дає змінювати.").into());
            }
            Err(e) => {
                g.set_loading(false);
                g.set_message(failure(&e).into());
            }
        }
    });
}

fn watch(ui: &SettingsWindow, here: bool) {
    let weak = ui.as_weak();
    let mut direct: Vec<Box<dyn Card>> = vec![];
    WATCH.shown(here, move || {
        let t = target();
        if !SEEN.load(Ordering::Relaxed) {
            // A window nobody sees asks nothing.
            rest(EVERY);
            return weak.upgrade_in_event_loop(|ui| SEEN.store(ui.window().is_visible(), Ordering::Relaxed)).is_ok();
        }
        let age = AGE.load(Ordering::SeqCst);
        let (cards, v, by_hand) = look(&t, &mut direct);
        let nvidia = cards.iter().any(|c| c.driver == "nvidia");
        let alive = weak.upgrade_in_event_loop(move |ui| {
            SEEN.store(ui.window().is_visible(), Ordering::Relaxed);
            if AGE.load(Ordering::SeqCst) == age {
                answered(&ui, &t, cards, v, by_hand);
            }
        });
        rest(if nvidia { EVERY_NVIDIA } else { EVERY });
        alive.is_ok()
    });
}

pub fn shown(ui: &SettingsWindow, page: i32) {
    let g = ui.global::<GpuUi>();
    if page != PAGE && g.get_open() && g.get_trial() == 0 {
        g.set_open(false);
    }
    watch(ui, g.get_open());
}

/// Something the person did; the page shows what came of it.
fn send(ui: &SettingsWindow, req: Request) {
    let g = ui.global::<GpuUi>();
    if g.get_busy() {
        return;
    }
    g.set_busy(true);
    g.set_message("".into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = ask(&req);
        AGE.fetch_add(1, Ordering::SeqCst);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let g = ui.global::<GpuUi>();
            g.set_busy(false);
            STATE.with(|p| {
                let mut p = p.borrow_mut();
                match &r {
                    Ok(_) if matches!(req, Request::Unlock(_)) => {
                        p.unlocked = true;
                        g.set_unlocked(true);
                    }
                    // Only a name or a switch: the draft stays.
                    Ok(_) => p.follow = !matches!(req, Request::Rename { .. } | Request::AtStart { .. }),
                    Err(e) => {
                        g.set_message(failure(e).into());
                        // The switch goes back to what is saved.
                        show(&ui, &p);
                    }
                }
            });
            if matches!(req, Request::Keep | Request::Undo) && r.is_ok() {
                g.set_trial(0);
            }
            hurry();
        });
    });
}

fn open(ui: &SettingsWindow, t: Target, name: &str, detail: &str) {
    let g = ui.global::<GpuUi>();
    STATE.with(|p| {
        let unlocked = p.borrow().unlocked;
        *p.borrow_mut() = Page { unlocked, ..Page::default() };
    });
    if let Ok(mut now) = TARGET.lock() {
        *now = t;
    }
    g.set_name(name.into());
    g.set_detail(detail.into());
    g.set_message("".into());
    g.set_why_not("".into());
    g.set_loading(true);
    g.set_asleep(false);
    g.set_can_tune(false);
    g.set_has_fan(false);
    g.set_locked(false);
    g.set_held(false);
    g.set_changed(false);
    g.set_trial(0);
    g.set_asking(0);
    g.set_gauges(ModelRc::default());
    g.set_now(ModelRc::default());
    g.set_brakes(ModelRc::default());
    g.set_facts(ModelRc::default());
    g.set_charts(ModelRc::default());
    g.set_knobs(ModelRc::default());
    g.set_modes(ModelRc::default());
    g.set_workloads(ModelRc::default());
    g.set_twins(ModelRc::default());
    g.set_open(true);
}

fn card_key() -> String {
    STATE.with(|p| p.borrow().view.as_ref().map(|v| v.info.key.clone()).unwrap_or_default())
}

fn good_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n.chars().count() <= LONGEST_NAME && !n.chars().any(char::is_control) && STATE.with(|p| !p.borrow().names().iter().any(|t| t == n))
}

pub fn wire(ui: &SettingsWindow) {
    let g = ui.global::<GpuUi>();
    g.set_trial_of(TRIAL.as_secs() as i32);
    macro_rules! on {
        ($set:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            g.$set(move |$($a),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }
    {
        let weak = ui.as_weak();
        ui.on_gfx_card_opened(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let (Some(id), Some(row)) = (crate::graphics::id_of(i), ui.get_gfx_gpus().row_data(i.max(0) as usize)) else { return };
            open(&ui, Target { id, key: String::new() }, &row.name, &row.detail);
            watch(&ui, true);
            hurry();
        });
    }
    on!(on_back, |ui| {
        ui.global::<GpuUi>().set_open(false);
        watch(&ui, false);
    });
    on!(on_choose_twin, |ui, i| {
        let Some(key) = STATE.with(|p| p.borrow().cards.get(i.max(0) as usize).map(|c| c.key.clone())) else { return };
        let g = ui.global::<GpuUi>();
        let (name, detail) = (g.get_name(), g.get_detail());
        open(&ui, Target { key, ..target() }, &name, &detail);
        hurry();
    });
    on!(on_chart_resized, |ui| {
        // Asked while the page is laid out.
        let weak = ui.as_weak();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                laid_out(&ui);
            }
        });
    });
    on!(on_move_knob, |ui, i, s| with(&ui, |p| {
        let caps = p.caps();
        if let Some(k) = caps.knobs.get(i as usize) {
            set_knob(&mut p.draft, &caps, &k.name, from_share(k, s));
        }
    }));
    on!(on_step_knob, |ui, i, by| with(&ui, |p| {
        let caps = p.caps();
        if let Some(k) = caps.knobs.get(i as usize) {
            let v = stepped(k, value(&p.draft, &caps, &k.name).unwrap_or(k.factory), by);
            set_knob(&mut p.draft, &caps, &k.name, v);
        }
    }));
    on!(on_reset_knob, |ui, i| with(&ui, |p| {
        let caps = p.caps();
        if let Some(k) = caps.knobs.get(i as usize) {
            set_knob(&mut p.draft, &caps, &k.name, k.factory);
        }
    }));
    on!(on_choose_mode, |ui, i| with(&ui, |p| {
        p.draft.mode = p.caps().modes.get(i as usize).cloned().filter(|_| i > 0);
        if i > 0 {
            p.draft.workload = None;
        }
    }));
    on!(on_choose_workload, |ui, i| with(&ui, |p| {
        p.draft.workload = p.caps().workloads.get(i as usize).map(|w| w.0).filter(|_| i > 0);
        if i > 0 {
            p.draft.mode = None;
        }
    }));
    on!(on_choose_fan, |ui, kind| with(&ui, |p| {
        let Some(c) = p.caps().fan else { return };
        if let Some(Fan::Curve(old)) = &p.draft.fan {
            p.curve = Some(old.clone());
        }
        p.draft.fan = match kind {
            1 => {
                let now = p.view.as_ref().and_then(|v| v.live.fan_pct).unwrap_or(50.0) as i32;
                Some(Fan::Fixed(now.max(40).clamp(c.speed.0, c.speed.1)))
            }
            2 => Some(Fan::Curve(p.curve.clone().filter(|c| c.len() == CURVE_POINTS).unwrap_or_else(|| first_curve(&c)))),
            _ => None,
        };
    }));
    on!(on_move_fan, |ui, s| with(&ui, |p| {
        if let Some(c) = p.caps().fan {
            p.draft.fan = Some(Fan::Fixed(c.speed.0 + ((c.speed.1 - c.speed.0) as f32 * s).round() as i32));
        }
    }));
    on!(on_move_point, |ui, i, x, y| with(&ui, |p| {
        let Some(c) = p.caps().fan else { return };
        if let Some(Fan::Curve(points)) = &mut p.draft.fan {
            let t = c.temp.0 + ((c.temp.1 - c.temp.0) as f32 * x).round() as i32;
            move_point(points, i.max(0) as usize, t, (y * 100.0).round() as i32, &c);
        }
    }));
    on!(on_choose_fan_stop, |ui, v| with(&ui, |p| {
        let now = p.caps().fan.and_then(|f| f.stops);
        p.draft.fan_stops = if p.base.fan_stops.is_none() && now == Some(v) { None } else { Some(v) };
    }));
    on!(on_discard, |ui| with(&ui, |p| p.draft = p.base.clone()));
    on!(on_apply, |ui| {
        let (card, profile, tuning) = STATE.with(|p| {
            let p = p.borrow();
            let active = p.view.as_ref().map(|v| v.config.active.clone()).unwrap_or_default();
            (card_key(), if active.is_empty() { p.free_name() } else { active }, p.draft.clone().tidy(&p.caps()))
        });
        send(&ui, Request::Apply { card, profile, tuning })
    });
    on!(on_choose_profile, |ui, i| {
        let profile = STATE.with(|p| p.borrow().names().get(i as usize).cloned()).filter(|_| i >= 0).unwrap_or_default();
        send(&ui, Request::Choose { card: card_key(), profile })
    });
    on!(on_ask, |ui, what| {
        let g = ui.global::<GpuUi>();
        let name = STATE.with(|p| {
            let p = p.borrow();
            if what == 1 { p.free_name() } else { p.view.as_ref().map(|v| v.config.active.clone()).unwrap_or_default() }
        });
        g.set_name_good(good_name(&name));
        g.set_asked_name(name.into());
        g.set_asking(what);
    });
    on!(on_check_name, |ui, n| ui.global::<GpuUi>().set_name_good(good_name(&n)));
    on!(on_answer, |ui, n| {
        let g = ui.global::<GpuUi>();
        let (what, to) = (g.get_asking(), n.trim().to_string());
        g.set_asking(0);
        let (active, tuning) = STATE.with(|p| {
            let p = p.borrow();
            (p.view.as_ref().map(|v| v.config.active.clone()).unwrap_or_default(), p.draft.clone().tidy(&p.caps()))
        });
        let card = card_key();
        send(&ui, match what {
            1 => Request::Apply { card, profile: to, tuning },
            2 => Request::Rename { card, from: active, to },
            _ => Request::Delete { card, profile: active },
        })
    });
    on!(on_choose_at_start, |ui, on| send(&ui, Request::AtStart { card: card_key(), on }));
    on!(on_keep, |ui| send(&ui, Request::Keep));
    on!(on_undo, |ui| send(&ui, Request::Undo));
    on!(on_resume, |ui| send(&ui, Request::Resume { card: card_key() }));
    on!(on_unlock, |ui| send(&ui, Request::Unlock(true)));
}

// ---- Screenshots and tests ------------------------------------------------------------------

fn example(kind: &str) -> View {
    use favor_sys::gpuctl::store::CardConfig;
    let knob = |name: &str, now: i32, factory: i32, (min, max): (i32, i32), risky: bool| Knob { name: name.into(), now, factory, min, max, stops: vec![], risky };
    let config = |names: &[&str], active: &str, t: &Tuning| CardConfig {
        active: active.into(),
        profiles: names.iter().map(|n| (n.to_string(), if *n == active { t.clone() } else { Tuning::default() })).collect(),
        at_start: true,
    };
    match kind {
        "adreno" => {
            let stops = vec![160, 342, 443, 525, 607, 660, 734, 832, 900, 967, 1050, 1100, 1200];
            let step = |name: &str, now: i32| Knob { stops: stops.clone(), ..knob(name, now, now, (160, 1200), false) };
            let levels = vec![256, 320, 336, 384, 416, 432, 448, 464];
            let tuned = [(902, 384), (1050, 432), (1200, 448)]
                .iter()
                .enumerate()
                .flat_map(|(i, (mhz, level))| {
                    let volts = Knob { stops: levels.clone(), ..knob(&format!("core{i}_level"), *level, *level, (256, 464), true) };
                    [knob(&format!("core{i}_mhz"), *mhz, *mhz, (700, 1380), true), volts]
                })
                .collect();
            View {
                info: Info { key: "adreno".into(), id: "5143:0840".into(), driver: "msm".into(), driver_version: "7.3.8".into(), ..Info::default() },
                live: Live { load: Some(37.0), core_mhz: Some(607), temps: vec![(String::new(), 46.0)], ..Live::default() },
                caps: Caps { knobs: [vec![step("core_min", 160), step("core_max", 1200)], tuned].concat(), modes: ["simple_ondemand", "powersave", "performance"].map(String::from).into(), mode: "simple_ondemand".into(), ..Caps::default() },
                may_change: true,
                ..View::default()
            }
        }
        "radeon" => {
            let t = Tuning {
                knobs: [("power".into(), 290), ("voltage".into(), -60)].into(),
                fan: Some(Fan::Curve(vec![(38, 35), (52, 42), (66, 55), (80, 76), (94, 100)])),
                ..Tuning::default()
            };
            View {
                info: Info { key: "1002:744c".into(), id: "1002:744c".into(), slot: "0000:03:00.0".into(), driver: "amdgpu".into(), driver_version: "7.3.8".into(), vbios: "113-D70201-00".into(), pcie: "PCIe 4.0 ×16".into() },
                live: Live {
                    load: Some(96.0),
                    core_mhz: Some(2485),
                    mem_mhz: Some(2487),
                    temps: vec![("edge".into(), 63.0), ("junction".into(), 84.0), ("mem".into(), 78.0)],
                    power_w: Some(288.0),
                    vram_used: Some(13_314_398_618),
                    vram_total: Some(25_753_026_560),
                    fan_pct: Some(52.0),
                    fan_rpm: Some(1710),
                    voltage_mv: Some(912),
                    pcie: "PCIe 4.0 ×16".into(),
                    held_by: vec![Brake::Power],
                    ..Live::default()
                },
                caps: Caps {
                    knobs: vec![knob("power", 290, 315, (284, 362), false), knob("core_min", 500, 500, (500, 5000), true), knob("core_max", 2965, 2965, (500, 5000), true), knob("mem_max", 1249, 1249, (97, 1500), true), knob("voltage", -60, 0, (-450, 0), true)],
                    modes: ["auto", "low", "high"].map(String::from).into(),
                    mode: "auto".into(),
                    workloads: vec![(0, "BOOTUP_DEFAULT".into()), (1, "3D_FULL_SCREEN".into()), (2, "POWER_SAVING".into()), (5, "COMPUTE".into())],
                    workload: Some(0),
                    fan: Some(FanCaps { temp: (25, 110), speed: (15, 100), stops: Some(true) }),
                    locked: false,
                },
                config: config(&["Тихо", "Рендер"], "Тихо", &t),
                tuning: t,
                may_change: true,
                ..View::default()
            }
        }
        // As the RTX 3090 Ti this was written on tells it.
        _ => View {
            info: Info { key: "10de:2203".into(), id: "10de:2203".into(), slot: "0000:01:00.0".into(), driver: "nvidia".into(), driver_version: "620.85.02".into(), vbios: "94.02.A0.00.11".into(), pcie: "PCIe 4.0 ×16".into() },
            live: Live {
                load: Some(62.0),
                mem_load: Some(18.0),
                core_mhz: Some(1890),
                mem_mhz: Some(10_502),
                temps: vec![(String::new(), 58.0)],
                power_w: Some(231.0),
                vram_used: Some(6_120_328_396),
                vram_total: Some(25_757_220_864),
                fan_pct: Some(41.0),
                fan_rpm: Some(1290),
                pcie: "PCIe 4.0 ×16".into(),
                ..Live::default()
            },
            caps: Caps {
                knobs: vec![knob("power", 450, 450, (100, 450), false), knob("core_min", 210, 210, (210, 2115), false), knob("core_max", 2115, 2115, (210, 2115), false), knob("core_offset", 0, 0, (-1000, 1000), true), knob("mem_offset", 0, 0, (-2000, 6000), true)],
                modes: ["auto", "adaptive", "performance"].map(String::from).into(),
                mode: "auto".into(),
                fan: Some(FanCaps { temp: (30, 95), speed: (30, 100), stops: None }),
                ..Caps::default()
            },
            may_change: true,
            ..View::default()
        },
    }
}

/// Pictures of the page for the screenshots: `radeon`, `nvidia`, `adreno`, `starved`, `trial`, `held`, `closed`.
pub fn demo(ui: &SettingsWindow, state: &str) {
    let g = ui.global::<GpuUi>();
    if state == "closed" {
        g.set_trial(0);
        return g.set_open(false);
    }
    let kind = match state {
        "trial" | "held" => "nvidia",
        "starved" => "adreno",
        _ => state,
    };
    let mut v = example(kind);
    match state {
        "trial" => v.trial = Some(13),
        "held" => (v.held, v.config.active) = (true, "Игры".into()),
        "starved" => {
            (v.live.core_mhz, v.live.real_mhz, v.live.held_by) = (Some(1200), Some(620), vec![Brake::Voltage]);
            v.tuning.knobs = [("core2_level".to_string(), 432)].into();
            v.config.active = "Игры".into();
            v.config.profiles = [("Игры".to_string(), v.tuning.clone())].into();
        }
        _ => {}
    }
    let name = match kind {
        "adreno" => "Qualcomm Adreno 840",
        "radeon" => "AMD Radeon RX 7900 XTX",
        _ => "NVIDIA GeForce RTX 3090 Ti",
    };
    g.set_steps_open(state == "starved");
    open(ui, Target::default(), name, &v.live.vram_total.map(size).unwrap_or_default());
    STATE.with(|p| {
        let mut p = p.borrow_mut();
        p.take(v.clone());
        let end = Instant::now();
        for i in (0..60u32).rev() {
            let wave = |a: f32, b: f32| (i as f32 / a).sin() * 0.5 + (i as f32 / b).cos() * 0.5;
            let near = |v: Option<f32>, by: f32, w: f32| v.map(|v| if i == 0 { v } else { v * (1.0 + by * w) });
            let l = &v.live;
            let Some(at) = end.checked_sub(Duration::from_secs(2) * i) else { continue };
            p.history.push_back(Sample {
                at,
                load: near(l.load, 0.3, wave(5.0, 2.3)).map(|v| v.min(100.0)),
                temp: near(hottest(l), 0.05, wave(11.0, 7.0)),
                power: near(l.power_w, 0.2, wave(4.0, 3.1)),
                clock: near(l.core_mhz.map(|v| v as f32), 0.12, wave(6.0, 1.9)),
            });
        }
        if kind == "nvidia" && v.trial.is_none() && !v.held {
            let caps = p.caps();
            set_knob(&mut p.draft, &caps, "power", 380);
            set_knob(&mut p.draft, &caps, "core_offset", 90);
        }
        show(ui, &p);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_always_fits_the_card() {
        for kind in ["radeon", "nvidia", "adreno"] {
            let v = example(kind);
            let caps = v.caps.clone();
            let mut t = v.tuning.clone();
            assert!(t.fits(&caps), "{kind}");
            for k in &caps.knobs {
                for s in [0.0, 0.13, 0.5, 0.77, 1.0] {
                    set_knob(&mut t, &caps, &k.name, from_share(k, s));
                    assert!(t.fits(&caps), "{kind} {} {s}", k.name);
                    let now = value(&t, &caps, &k.name).unwrap();
                    set_knob(&mut t, &caps, &k.name, stepped(k, now, 1));
                    set_knob(&mut t, &caps, &k.name, stepped(k, now, -1));
                    assert!(t.fits(&caps), "{kind} {} step", k.name);
                }
            }
            if let Some(f) = &caps.fan {
                let mut p = first_curve(f);
                for (i, x, y) in [(0, 200, 200), (4, -5, -5), (2, 60, 0), (1, 0, 100), (9, 1, 1)] {
                    move_point(&mut p, i, x, y, f);
                    assert!(Tuning { fan: Some(Fan::Curve(p.clone())), ..Tuning::default() }.fits(&caps), "{kind} {p:?}");
                }
            }
        }
    }

    #[test]
    fn old_steps_stay_in_order() {
        let k = |n: &str, v: i32| Knob { name: n.into(), now: v, factory: v, min: 300, max: 2000, stops: vec![], risky: true };
        let caps = Caps { knobs: vec![k("core0_mhz", 300), k("core1_mhz", 900), k("core2_mhz", 1400)], ..Caps::default() };
        let mut t = Tuning::default();
        set_knob(&mut t, &caps, "core1_mhz", 1900);
        assert_eq!(t.knobs["core1_mhz"], 1400);
        set_knob(&mut t, &caps, "core1_mhz", 0);
        assert_eq!(t.knobs["core1_mhz"], 300);
        assert!(t.fits(&caps));
    }

    #[test]
    fn a_draft_survives_new_readings_only() {
        let mut p = Page::default();
        p.take(example("nvidia"));
        let caps = p.caps();
        assert!(!p.changed());
        set_knob(&mut p.draft, &caps, "power", 300);
        p.take(example("nvidia"));
        assert_eq!((p.changed(), p.draft.knobs.get("power")), (true, Some(&300)));
        p.follow = true;
        p.take(example("nvidia"));
        assert!(!p.changed());
        set_knob(&mut p.draft, &caps, "power", 300);
        p.take(example("adreno"));
        assert!(!p.changed() && p.draft.is_factory());
    }

    #[test]
    fn what_another_program_set_is_shown() {
        let mut v = example("nvidia");
        v.caps.knobs[4].now = 1000;
        v.caps.mode = "adaptive".into();
        let t = base(&v);
        assert_eq!((t.knobs.get("mem_offset"), t.mode.as_deref()), (Some(&1000), Some("adaptive")));
        assert!(base(&example("nvidia")).is_factory());
    }

    #[test]
    fn numbers_for_people() {
        assert_eq!(step_of("core12"), Some(("core", 12)));
        assert_eq!(step_of("voltage"), None);
        let caps = example("adreno").caps;
        let t = title_in(caps.knob("core2_level").unwrap(), &caps);
        assert!(t.starts_with("1200 ") && t != title_in(caps.knob("core2_mhz").unwrap(), &caps), "{t}");
        let k = caps.knob("core2_level").unwrap();
        assert_eq!((level_of(k, 432).as_deref(), level_of(k, 464).as_deref()), (Some("−1"), Some("+1")));
        assert_eq!(level_of(k, 448).as_deref(), Some(pick("Заводское", "Factory", "Заводська")));
        let max = caps.knob("core_max").unwrap();
        let t = Tuning { knobs: [("core2_mhz".to_string(), 1210)].into(), ..Tuning::default() };
        assert_eq!((clock_of(max, 1200, &t, &caps), clock_of(max, 1050, &t, &caps)), (1210, 1050));
        let clock = caps.knob("core2_mhz").unwrap();
        assert_eq!((stepped(clock, 1200, 1), stepped(clock, 1205, -1)), (1205, 1200));
        assert_eq!(workload_name("WINDOW_3D"), "Window 3d");
        assert_eq!(workload_name("VR"), "VR");
        let (line, fill) = paths(&[(0.5, 0.0), (1.0, 1.0)], 300.0);
        assert_eq!(line, "M 500.0 0.0 L 1000.0 300.0 ");
        assert!(fill.ends_with("L 1000.0 300.0 L 500.0 300.0 Z"));
    }
}
