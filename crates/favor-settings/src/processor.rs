//! Settings → Processor: every core as it works now and the frequencies it may use. Reads the
//! kernel itself; what needs rights is done by the service `favor-power --service`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Duration;

use favor_config::cpu_tuning::{CpuTuningConfig, MakerMode, Priority};
use favor_config::tr;
use favor_power::cpu::{CpuRequest, CpuState};
use favor_power::{ask_cpu, Failure};
use favor_sys::cpu::{Core, Cpu, Kind, Now, Policy, Root, Watch};
use favor_sys::cpu_control as control;
use favor_sys::maker_modes::{self, Bounds};
use favor_sys::power::PowerMode;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::watched::Watched;
use crate::{CpuFact, CpuGroup, CpuMaker, CpuTile, CpuUi, SettingsWindow};

pub const PAGE: i32 = 36;
const EVERY: Duration = Duration::from_secs(1);
const HISTORY: usize = 60;
/// Any frequency will do: the handles go by these steps, in kHz.
const STEP: u32 = 100_000;

/// Which cores the limits are shown for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Chosen {
    #[default]
    All,
    Group(usize),
    Core(usize, usize),
}

/// Everything the page shows, read at one moment.
#[derive(Clone, Default)]
struct Frame {
    cpu: Arc<Cpu>,
    now: Now,
    policies: Vec<Policy>,
    heat_limit: Option<f32>,
    turbo: Option<bool>,
    governors: Vec<String>,
    preferences: Vec<String>,
    mode: Option<PowerMode>,
    makers: &'static [Bounds],
    /// The processor and the graphics share a chip.
    shares: bool,
    service: Option<CpuState>,
}

#[derive(Default)]
struct Page {
    frame: Frame,
    chosen: Chosen,
    history: Vec<f32>,
    /// A very low limit that waits for a yes.
    low: Option<CpuRequest>,
}

thread_local! {
    static SHOWN: RefCell<Page> = RefCell::default();
}

fn on(ui: &SettingsWindow) -> CpuUi<'_> {
    ui.global::<CpuUi>()
}

fn ghz(khz: f32) -> String {
    tr!("{} ГГц", "{} GHz", "{} ГГц", format!("{:.1}", khz / 1_000_000.0))
}

pub fn mhz(mhz: u32) -> String {
    tr!("{} МГц", "{} MHz", "{} МГц", mhz)
}

fn celsius(t: f32) -> String {
    format!("{t:.0}°")
}

/// Bytes as memory is counted: 1024.
fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb < 1.0 {
        tr!("{} КБ", "{} KB", "{} КБ", bytes / 1024)
    } else {
        tr!("{} МБ", "{} MB", "{} МБ", if mb.fract() < 0.05 || mb >= 10.0 { format!("{mb:.0}") } else { format!("{mb:.1}") })
    }
}

fn group_name(kind: Kind) -> String {
    match kind {
        Kind::Same => tr!("Ядра", "Cores", "Ядра"),
        Kind::Prime => tr!("Самые быстрые ядра", "Fastest cores", "Найшвидші ядра"),
        Kind::Performance => tr!("Производительные ядра", "Performance cores", "Продуктивні ядра"),
        Kind::Efficient => tr!("Экономичные ядра", "Efficient cores", "Економні ядра"),
        Kind::LowPower => tr!("Ядра для покоя", "Low-power cores", "Ядра для спокою"),
    }
}

fn core_name(n: u32) -> String {
    tr!("Ядро {}", "Core {}", "Ядро {}", n)
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Puts `new` into a model in place: what is drawn stays and only moves.
pub fn update<T: Clone + PartialEq + 'static>(old: &ModelRc<T>, new: Vec<T>) -> Option<ModelRc<T>> {
    if old.row_count() != new.len() {
        return Some(model(new));
    }
    for (i, v) in new.into_iter().enumerate() {
        if old.row_data(i).as_ref() != Some(&v) {
            old.set_row_data(i, v);
        }
    }
    None
}

impl Page {
    fn core(&self, g: usize, i: usize) -> Option<&Core> {
        self.frame.cpu.groups.get(g)?.cores.get(i)
    }

    fn chosen_cpus(&self) -> Vec<u32> {
        match self.chosen {
            Chosen::All => self.frame.cpu.cores().flat_map(|c| c.cpus.iter().copied()).collect(),
            Chosen::Group(g) => self.frame.cpu.groups.get(g).map(|g| g.cpus().collect()).unwrap_or_default(),
            Chosen::Core(g, i) => self.core(g, i).map(|c| c.cpus.clone()).unwrap_or_default(),
        }
    }

    /// The clocks behind the chosen cores: a limit always holds for a whole clock.
    fn chosen_policies(&self) -> Vec<&Policy> {
        let cpus = self.chosen_cpus();
        self.frame.policies.iter().filter(|p| self.chosen == Chosen::All || p.cpus.iter().any(|c| cpus.contains(c))).collect()
    }

    fn config(&self) -> CpuTuningConfig {
        self.frame.service.as_ref().map(|s| s.config.clone()).unwrap_or_default()
    }

    /// The limits set for a policy; without the service those in force.
    fn limits_of(&self, p: &Policy) -> (u32, u32) {
        match &self.frame.service {
            Some(s) => {
                let l = s.config.limit(p.id);
                (l.and_then(|l| l.min).unwrap_or(p.usual_min), l.and_then(|l| l.max).unwrap_or(p.highest))
            }
            None => (p.min, p.max),
        }
    }

    /// Lowest and highest possible, lowest and highest set, all in kHz.
    fn range(&self) -> Option<(u32, u32, u32, u32)> {
        let p = self.chosen_policies();
        let set: Vec<_> = p.iter().map(|p| self.limits_of(p)).collect();
        Some((
            p.iter().map(|p| p.lowest).min()?,
            p.iter().map(|p| p.highest).max()?,
            set.iter().map(|s| s.0).min()?,
            set.iter().map(|s| s.1).max()?,
        ))
    }

    /// The frequency the handle stops at, in kHz.
    fn snapped(&self, khz: u32) -> u32 {
        let p = self.chosen_policies();
        let Some((lowest, highest, ..)) = self.range() else { return khz };
        let khz = khz.clamp(lowest, highest);
        match p.first() {
            // One table for all the chosen: only its steps.
            Some(f) if !f.steps.is_empty() && p.iter().all(|o| o.steps == f.steps) => f.steps.iter().copied().min_by_key(|s| s.abs_diff(khz)).unwrap_or(khz),
            _ if khz - lowest < STEP / 2 => lowest,
            _ if highest - khz < STEP / 2 => highest,
            _ => ((khz + STEP / 2) / STEP * STEP).clamp(lowest, highest),
        }
    }

    fn request(&self, from: f32, to: f32) -> CpuRequest {
        let k = |mhz: f32| self.snapped((f64::from(mhz) * 1000.0).round().max(0.0) as u32);
        let (min, max) = (k(from), k(to));
        CpuRequest::Limits { cpus: self.asked(), min: Some(min.min(max)), max: Some(max), sure: false }
    }

    /// The chosen policies as the service names them.
    fn asked(&self) -> Vec<u32> {
        if self.chosen == Chosen::All { Vec::new() } else { self.chosen_policies().iter().map(|p| p.id).collect() }
    }

    fn heat(&self, t: Option<f32>) -> f32 {
        // Where the maker does not tell the limit: phones slow down from 95 degrees.
        t.map_or(-1.0, |t| ((t - 30.0) / (self.frame.heat_limit.unwrap_or(95.0) - 30.0)).clamp(0.0, 1.0))
    }

    fn tile(&self, core: &Core, policies: &[u32], top: f32) -> CpuTile {
        let f = &self.frame;
        let policy = f.policies.iter().find(|p| p.cpus.iter().any(|c| core.cpus.contains(c)));
        let mhz = core.cpus.iter().filter_map(|c| f.now.cpu_mhz.get(c)).copied().reduce(f32::max);
        let temp = core.cpus.iter().filter_map(|c| f.now.cpu_temp.get(c)).copied().reduce(f32::max);
        let config = self.config();
        CpuTile {
            name: core.number.to_string().into(),
            threads: model(core.cpus.iter().map(|c| f.now.cpu_load.get(c).copied().unwrap_or(0.0)).collect()),
            speed: mhz.map(|m| ghz(m * 1000.0)).unwrap_or_default().into(),
            reach: mhz.map_or(0.0, |m| (m * 1000.0 / top).clamp(0.0, 1.0)),
            allowed: policy.map_or(1.0, |p| (p.max as f32 / top).clamp(0.0, 1.0)),
            temp: temp.map(celsius).unwrap_or_default().into(),
            heat: self.heat(temp),
            limited: policy.is_some_and(|p| config.limit(p.id).is_some()),
            selected: self.chosen != Chosen::All && policy.is_some_and(|p| policies.contains(&p.id)),
        }
    }

    fn show_groups(&self, ui: &SettingsWindow) {
        let f = &self.frame;
        let policies: Vec<u32> = self.chosen_policies().iter().map(|p| p.id).collect();
        let top = f.policies.iter().map(|p| p.highest).max().unwrap_or(1).max(1) as f32;
        let old = on(ui).get_groups();
        let whole = f.cpu.groups.len() == old.row_count();
        let rows: Vec<CpuGroup> = f
            .cpu
            .groups
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let mut tiles: Vec<CpuTile> = g.cores.iter().map(|c| self.tile(c, &policies, top)).collect();
                let selected = match self.chosen {
                    Chosen::All => false,
                    Chosen::Group(k) => k == i,
                    // One clock for the whole group.
                    Chosen::Core(..) => tiles.iter().all(|t| t.selected),
                };
                let before = old.row_data(i).filter(|_| whole).map(|o| o.tiles);
                let tiles = match before {
                    Some(b) if b.row_count() == tiles.len() => {
                        for (k, t) in tiles.iter_mut().enumerate() {
                            // The bars inside a tile stay the same ones too.
                            if let Some(o) = b.row_data(k) {
                                let new: Vec<f32> = t.threads.iter().collect();
                                t.threads = update(&o.threads, new).unwrap_or(o.threads);
                            }
                        }
                        update(&b, tiles).unwrap_or(b)
                    }
                    _ => model(tiles),
                };
                let highest = f.policies.iter().filter(|p| p.cpus.iter().any(|c| g.cpus().any(|o| o == *c))).map(|p| p.highest).max();
                let detail: Vec<String> = [Some(g.cores.len().to_string()), g.design.map(Into::into), highest.map(|h| tr!("до {}", "up to {}", "до {}", ghz(h as f32)))].into_iter().flatten().collect();
                CpuGroup { title: group_name(g.kind).into(), detail: detail.join(" · ").into(), load: 0.0, selected, tiles }
            })
            .collect();
        if let Some(m) = update(&old, rows) {
            on(ui).set_groups(m);
        }
    }

    fn show_facts(&self, ui: &SettingsWindow) {
        let f = &self.frame;
        let fact = |value: String, label: String, heat: f32| CpuFact { value: value.into(), label: label.into(), heat };
        let mut facts = Vec::new();
        if let Some(m) = f.now.cpu_mhz.values().copied().reduce(f32::max) {
            facts.push(fact(ghz(m * 1000.0), tr!("Самое быстрое ядро сейчас", "Fastest core now", "Найшвидше ядро зараз"), -1.0));
        }
        if let Some(t) = f.now.temp {
            facts.push(fact(format!("{t:.0} °C"), tr!("Температура", "Temperature", "Температура"), self.heat(Some(t))));
        }
        if let Some(s) = &f.service {
            if let Some(w) = s.watts.get("pkg") {
                facts.push(fact(tr!("{} Вт", "{} W", "{} Вт", format!("{w:.1}")), tr!("Потребляет", "Power draw", "Споживає"), -1.0));
            }
            if let Some(v) = s.volts.values().copied().reduce(f32::max) {
                facts.push(fact(tr!("{} В", "{} V", "{} В", format!("{v:.2}")), tr!("Напряжение", "Voltage", "Напруга"), -1.0));
            }
        }
        if let Some(m) = update(&on(ui).get_facts(), facts) {
            on(ui).set_facts(m);
        }
    }

    fn show_details(&self, ui: &SettingsWindow) {
        let (f, c) = (&self.frame, &self.frame.cpu);
        let mut rows: Vec<CpuFact> = Vec::new();
        let mut add = |label: String, value: Option<String>| {
            if let Some(v) = value.filter(|v| !v.is_empty()) {
                rows.push(CpuFact { value: v.into(), label: label.into(), heat: -1.0 });
            }
        };
        add(tr!("Кодовое имя", "Code name", "Кодова назва"), c.codename.map(Into::into));
        add(tr!("Техпроцесс", "Manufacturing process", "Техпроцес"), c.process.map(Into::into));
        add(tr!("Базовая скорость", "Base speed", "Базова швидкість"), f.policies.iter().filter_map(|p| p.base).max().map(|b| ghz(b as f32)));
        add(tr!("Максимум скорости", "Maximum speed", "Максимум швидкості"), f.policies.iter().map(|p| p.highest).max().map(|b| ghz(b as f32)));
        add(tr!("Предел температуры", "Temperature limit", "Межа температури"), f.heat_limit.map(|t| format!("{t:.0} °C")));
        add(tr!("Замедлялся из-за нагрева, раз", "Times slowed down by heat", "Сповільнювався через нагрів, разів"), f.now.throttled.map(|n| n.to_string()));
        add(tr!("Выключенные ядра", "Cores turned off", "Вимкнені ядра"), (!c.offline.is_empty()).then(|| c.offline.len().to_string()));
        add(tr!("Драйвер частоты", "Frequency driver", "Драйвер частоти"), c.driver.clone());
        add(tr!("Микрокод", "Microcode", "Мікрокод"), c.microcode.clone());
        if let Some(m) = update(&on(ui).get_details(), rows) {
            on(ui).set_details(m);
        }
        let caches = c.caches.iter().map(|k| CpuFact { value: size(k.bytes).into(), label: format!("L{}", k.level).into(), heat: -1.0 }).collect();
        if let Some(m) = update(&on(ui).get_caches(), caches) {
            on(ui).set_caches(m);
        }
        on(ui).set_features(c.features.join(" · ").into());
    }

    fn show_choice(&self, ui: &SettingsWindow) {
        let u = on(ui);
        let f = &self.frame;
        let policies = self.chosen_policies();
        let cpus = self.chosen_cpus();
        let config = self.config();
        u.set_all_selected(self.chosen == Chosen::All);
        u.set_chosen(
            match self.chosen {
                Chosen::All => tr!("Весь процессор", "Whole processor", "Увесь процесор"),
                Chosen::Group(g) => f.cpu.groups.get(g).map(|g| group_name(g.kind)).unwrap_or_default(),
                Chosen::Core(g, i) => self.core(g, i).map(|c| core_name(c.number)).unwrap_or_default(),
            }
            .into(),
        );
        let Some((lowest, highest, from, to)) = self.range() else { return };
        u.set_lowest(lowest as f32 / 1000.0);
        u.set_highest(highest as f32 / 1000.0);
        u.set_base(policies.iter().filter_map(|p| p.base).max().map_or(0.0, |b| b as f32 / 1000.0));
        if !u.get_held() {
            u.set_from(from as f32 / 1000.0);
            u.set_to(to as f32 / 1000.0);
        }
        let limited = policies.iter().any(|p| config.limit(p.id).is_some());
        u.set_limited(limited);
        // Is one pair of numbers true for all the chosen?
        let one = policies.iter().all(|p| {
            let l = control::fitted(p, &favor_config::cpu_tuning::CpuLimit { cpu: p.id, min: Some(from), max: Some(to) });
            let own = self.limits_of(p);
            let min = if from == p.usual_min { p.usual_min } else { l.min.unwrap_or(own.0) };
            (min, l.max.unwrap_or(own.1)) == own
        });
        let threads = policies.iter().flat_map(|p| p.cpus.iter()).count();
        u.set_chosen_detail(
            if !one {
                tr!("У разных ядер сейчас разные пределы", "Different cores have different limits now", "У різних ядер зараз різні межі")
            } else if !limited {
                tr!("Без ограничений: процессор сам выбирает скорость", "No limits: the processor chooses the speed itself", "Без обмежень: процесор сам обирає швидкість")
            } else {
                String::new()
            }
            .into(),
        );
        // Cores nobody chose that go along.
        let shared = matches!(self.chosen, Chosen::Core(..)) && threads > cpus.len() && policies.iter().any(|p| p.cpus.iter().any(|c| !cpus.contains(c)));
        u.set_shared_text(
            if shared {
                let mut all: Vec<u32> = policies.iter().flat_map(|p| p.cpus.iter()).filter_map(|c| f.cpu.cores().find(|o| o.cpus.contains(c)).map(|o| o.number)).collect();
                all.sort_unstable();
                all.dedup();
                let list = all.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ");
                tr!(
                    "У этих ядер одна частота на всех, поэтому предел общий: {}",
                    "These cores run at one common frequency, so the limit is common too: {}",
                    "Ці ядра мають одну частоту на всіх, тому межа спільна: {}",
                    list
                )
            } else {
                String::new()
            }
            .into(),
        );
        // What is in force is lower than what is set: heat, the firmware or another program.
        let allowed = policies.iter().map(|p| p.max).max().unwrap_or(to);
        let slack = highest / 50;
        u.set_note(
            if allowed + slack < to {
                tr!(
                    "Сейчас система держит скорость ниже, до {}: так бывает из-за нагрева или решения прошивки.",
                    "The system holds the speed lower now, up to {}: heat or the firmware can cause that.",
                    "Зараз система тримає швидкість нижче, до {}: так буває через нагрів або рішення прошивки.",
                    ghz(allowed as f32)
                )
            } else if limited && u64::from(from) * 10 > u64::from(highest) * 6 {
                tr!(
                    "С таким минимумом процессор греется и тратит больше даже без работы.",
                    "With such a minimum the processor is hotter and uses more power even at rest.",
                    "З таким мінімумом процесор гріється і витрачає більше навіть без роботи."
                )
            } else {
                String::new()
            }
            .into(),
        );
    }

    fn show_now(&self, ui: &SettingsWindow) {
        let mut now: Vec<f32> = self.chosen_cpus().iter().filter_map(|c| self.frame.now.cpu_mhz.get(c)).copied().collect();
        now.sort_by(f32::total_cmp);
        if let Some(m) = update(&on(ui).get_now(), now) {
            on(ui).set_now(m);
        }
    }

    /// The power mode first, then the modes of the maker and the one without rest.
    fn makers(&self) -> Vec<CpuMaker> {
        let (f, chosen) = (&self.frame, self.config().maker);
        if f.makers.is_empty() {
            return Vec::new();
        }
        let top = |cpu: u32| f.policies.iter().find(|p| p.id == cpu).map_or(1, |p| p.highest.max(1));
        let share = |b: &Bounds| {
            let gpu = f.makers.iter().map(|b| b.gpu).max().unwrap_or(1).max(1);
            let of = |c: Option<&(u32, u32, u32)>| c.map_or(1.0, |c| (c.2 as f32 / top(c.0) as f32).min(1.0));
            // The graphics alone without a limit are faster still.
            [of(b.cpu.first()), of(b.cpu.last()), b.gpu as f32 / gpu as f32 * 0.8]
        };
        let card = |title: String, detail: String, reach: [f32; 3], mode: Option<MakerMode>| CpuMaker { title: title.into(), detail: detail.into(), cores: reach[0], fast: reach[1], graphics: reach[2], selected: chosen == mode };
        let by = |b: &Bounds| {
            let title = match b.mode {
                MakerMode::Saver => tr!("Энергосбережение", "Power saver", "Енергозбереження"),
                MakerMode::Balance => tr!("Сбалансированный", "Balanced", "Збалансований"),
                MakerMode::Strong | MakerMode::Full => tr!("Игровой", "Gaming", "Ігровий"),
            };
            let cores: Vec<String> = b.cpu.iter().map(|c| ghz(c.2 as f32)).collect();
            let detail = tr!(
                "Ядра до {}, быстрые ядра до {}, графика до {}",
                "Cores up to {}, fast cores up to {}, graphics up to {}",
                "Ядра до {}, швидкі ядра до {}, графіка до {}",
                cores.first().cloned().unwrap_or_default(),
                cores.last().cloned().unwrap_or_default(),
                mhz((b.gpu / 1_000_000) as u32)
            );
            card(title, detail, share(b), Some(b.mode))
        };
        let saves = f.mode == Some(PowerMode::PowerSaver);
        let follow = f.makers.iter().find(|b| saves && b.mode == MakerMode::Saver).map_or([1.0; 3], share);
        let mut all = vec![card(tr!("Как решает режим питания", "As the power mode decides", "Як вирішує режим живлення"), tr!("Сейчас: {}", "Now: {}", "Зараз: {}", mode_name(f.mode)), follow, None)];
        all.extend(f.makers.iter().map(by));
        all.push(card(
            tr!("Постоянный максимум", "Full speed all the time", "Постійний максимум"),
            tr!("Частоты не снижаются и без работы: греется и тратит больше", "The frequencies stay up even at rest: hotter, and more power used", "Частоти не знижуються і без роботи: гріється і витрачає більше"),
            [1.0; 3],
            Some(MakerMode::Full),
        ));
        all
    }

    fn priorities(&self) -> Vec<CpuMaker> {
        if !self.frame.shares {
            return Vec::new();
        }
        let chosen = self.config().priority;
        let card = |title: String, detail: String, processor: f32, graphics: f32, of: Option<Priority>| CpuMaker { title: title.into(), detail: detail.into(), cores: processor, fast: processor, graphics, selected: chosen == of };
        vec![
            card(tr!("Автоматически", "Automatic", "Автоматично"), tr!("Решает система: в играх процессор немного уступает", "The system decides: in games the processor gives way a little", "Вирішує система: в іграх процесор трохи поступається"), 0.7, 0.9, None),
            card(tr!("Графика", "Graphics", "Графіка"), tr!("Для игр: процессор берёт только то, что оставляет видеокарта", "For games: the processor takes only what the graphics leave", "Для ігор: процесор бере лише те, що залишає відеокарта"), 0.4, 1.0, Some(Priority::Graphics)),
            card(tr!("Процессор", "Processor", "Процесор"), tr!("Для эмуляторов, стратегий и расчётов: видеокарта берёт только то, что оставляет процессор", "For emulators, strategy games and calculations: the graphics take only what the processor leaves", "Для емуляторів, стратегій і розрахунків: відеокарта бере лише те, що залишає процесор"), 1.0, 0.4, Some(Priority::Processor)),
        ]
    }

    fn show_behavior(&self, ui: &SettingsWindow) {
        let (u, f) = (on(ui), &self.frame);
        let c = self.config();
        u.set_mode(mode_name(f.mode).into());
        if let Some(m) = update(&u.get_makers(), self.makers()) {
            u.set_makers(m);
        }
        if let Some(m) = update(&u.get_priorities(), self.priorities()) {
            u.set_priorities(m);
        }
        u.set_mode_held(c.maker.is_some() || c.governor.is_some() || c.preference.is_some());
        u.set_has_turbo(f.turbo.is_some());
        u.set_turbo(c.turbo.or(f.turbo).unwrap_or(true));
        let follow = tr!("Как решает режим питания", "As the power mode decides", "Як вирішує режим живлення");
        let list = |names: &[String], say: fn(&str) -> String| -> Vec<SharedString> {
            std::iter::once(follow.clone()).chain(names.iter().map(|n| say(n))).map(Into::into).collect()
        };
        let at = |names: &[String], one: &Option<String>| one.as_ref().and_then(|o| names.iter().position(|n| n == o)).map_or(0, |i| i as i32 + 1);
        if let Some(m) = update(&u.get_preferences(), if f.preferences.len() > 1 { list(&f.preferences, preference_name) } else { Vec::new() }) {
            u.set_preferences(m);
        }
        u.set_preference(at(&f.preferences, &c.preference));
        if let Some(m) = update(&u.get_governors(), if f.governors.len() > 1 { list(&f.governors, str::to_string) } else { Vec::new() }) {
            u.set_governors(m);
        }
        u.set_governor(at(&f.governors, &c.governor));
        // The speed of the memory has a page of its own.
        u.set_anything_set(!CpuTuningConfig { memory: None, ..c.clone() }.is_free());
    }

    fn show(&self, ui: &SettingsWindow) {
        let (u, f) = (on(ui), &self.frame);
        let c = &f.cpu;
        u.set_known(!c.groups.is_empty());
        u.set_name(c.name.as_str().into());
        let (cores, threads) = (c.cores().count(), c.threads());
        let mut words = vec![format!("{}: {cores}", tr!("Ядра", "Cores", "Ядра"))];
        if threads != cores {
            words.push(format!("{}: {threads}", tr!("Потоки", "Threads", "Потоки")));
        }
        words.extend([c.codename, c.process].into_iter().flatten().map(String::from));
        u.set_summary(words.join(" · ").into());
        u.set_load_text(f.now.load.map(|l| format!("{:.0}%", l * 100.0)).unwrap_or_default().into());
        let mut history = vec![0.0; HISTORY - self.history.len().min(HISTORY)];
        history.extend(self.history.iter().rev().take(HISTORY).rev());
        if let Some(m) = update(&u.get_history(), history) {
            u.set_history(m);
        }
        u.set_has_limits(!f.policies.is_empty());
        u.set_can_change(f.service.is_some());
        self.show_facts(ui);
        self.show_groups(ui);
        self.show_details(ui);
        self.show_behavior(ui);
        self.show_now(ui);
        u.set_asks_low(self.low.is_some());
    }
}

fn mode_name(m: Option<PowerMode>) -> String {
    match m {
        Some(PowerMode::PowerSaver) => tr!("Энергосбережение", "Power saver", "Енергозбереження"),
        Some(PowerMode::Balanced) => tr!("Сбалансированный", "Balanced", "Збалансований"),
        Some(PowerMode::Performance) => tr!("Производительность", "Performance", "Продуктивність"),
        None => String::new(),
    }
}

/// The kernel's words for the energy preference, with ours before them.
fn preference_name(raw: &str) -> String {
    let own = match raw {
        "performance" => tr!("Производительность", "Performance", "Продуктивність"),
        "balance_performance" => tr!("Ближе к скорости", "Closer to speed", "Ближче до швидкості"),
        "balance_power" => tr!("Ближе к экономии", "Closer to saving", "Ближче до заощадження"),
        "power" => tr!("Энергосбережение", "Power saver", "Енергозбереження"),
        other => other.to_string(),
    };
    own
}

pub fn failure_text(f: Failure) -> String {
    match f {
        Failure::NoService => tr!(
            "Служба процессора не отвечает: сейчас можно только смотреть.",
            "The processor service does not answer: for now you can only look.",
            "Служба процесора не відповідає: зараз можна лише дивитися."
        ),
        Failure::Refused => tr!(
            "Процессор не принял это значение. Осталось прежнее.",
            "The processor did not accept that value. The one before stays.",
            "Процесор не прийняв це значення. Залишилося попереднє."
        ),
        other => crate::battery::failure_text(other),
    }
}

/// While a question waits, the numbers of the limits are left alone.
fn take(ui: &SettingsWindow, mut frame: Frame, answer: Result<CpuState, Failure>) {
    SHOWN.with(|s| {
        let mut p = s.borrow_mut();
        let was = p.frame.service.as_ref().map(|s| s.config.clone());
        let first = p.frame.policies.len() != frame.policies.len();
        match answer {
            Ok(s) => {
                frame.service = Some(s);
                if was.is_none() {
                    on(ui).set_message(SharedString::new());
                }
            }
            Err(f) => {
                on(ui).set_message(failure_text(f).into());
                frame.service = None;
            }
        }
        p.history.extend(frame.now.load);
        let extra = p.history.len().saturating_sub(HISTORY);
        p.history.drain(..extra);
        // The shape is another one: a core went or came.
        if p.frame.cpu != frame.cpu {
            p.chosen = Chosen::All;
        }
        let limits_before: Vec<_> = p.frame.policies.iter().map(|x| (x.min, x.max, x.highest)).collect();
        p.frame = frame;
        let changed = first || was != p.frame.service.as_ref().map(|s| s.config.clone()) || limits_before != p.frame.policies.iter().map(|x| (x.min, x.max, x.highest)).collect::<Vec<_>>();
        p.show(ui);
        if changed && p.low.is_none() {
            p.show_choice(ui);
        }
    });
}

fn choose(ui: &SettingsWindow, c: Chosen) {
    SHOWN.with(|s| {
        let mut p = s.borrow_mut();
        // The same once more: back to the whole.
        p.chosen = if p.chosen == c { Chosen::All } else { c };
        p.low = None;
        p.show_groups(ui);
        p.show_choice(ui);
        p.show_now(ui);
        on(ui).set_asks_low(false);
    });
}

/// Requests go out one after another, away from the window's thread.
fn requests(ui: &SettingsWindow) -> Sender<CpuRequest> {
    let (tx, rx) = channel::<CpuRequest>();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let root = Root::default();
        for req in rx {
            let answer = ask_cpu(req.clone());
            let (policies, turbo) = (root.policies(), control::turbo(&root));
            let sent = weak.upgrade_in_event_loop(move |ui| {
                SHOWN.with(|s| {
                    let mut p = s.borrow_mut();
                    p.frame.policies = policies;
                    p.frame.turbo = turbo;
                    p.low = None;
                    match answer {
                        Ok(st) => {
                            // Readings come with the next look.
                            let old = p.frame.service.take().unwrap_or_default();
                            p.frame.service = Some(CpuState { config: st.config, ..old });
                            on(&ui).set_message(SharedString::new());
                        }
                        Err(Failure::TooLow) => {
                            if let CpuRequest::Limits { cpus, min, max, .. } = req {
                                p.low = Some(CpuRequest::Limits { cpus, min, max, sure: true });
                            }
                        }
                        Err(f) => {
                            if f == Failure::NoService {
                                p.frame.service = None;
                            }
                            on(&ui).set_message(failure_text(f).into());
                        }
                    }
                    p.show(&ui);
                    if p.low.is_none() {
                        p.show_choice(&ui);
                    }
                });
            });
            if sent.is_err() {
                return;
            }
        }
    });
    tx
}

fn look(root: &Root, cpu: &Arc<Cpu>, watch: &mut Watch, mode: Option<PowerMode>) -> Frame {
    Frame {
        cpu: cpu.clone(),
        now: watch.now(),
        policies: root.policies(),
        heat_limit: watch.heat_limit(),
        turbo: control::turbo(root),
        governors: control::governors(root),
        preferences: control::preferences(root),
        mode,
        makers: maker_modes::of(&favor_sys::phone_boot::compatible()),
        shares: maker_modes::graphics(&favor_sys::cpu::Root::default()).is_some(),
        service: None,
    }
}

/// Reads only while the page is looked at.
pub fn shown(ui: &SettingsWindow, page: i32) {
    static OPEN: Watched = Watched::new();
    let weak = ui.as_weak();
    let root = Root::default();
    let mut eyes: Option<(Arc<Cpu>, Watch)> = None;
    let mut online = String::new();
    let mut mode = None;
    let mut turn = 0u32;
    let mut last: Option<std::time::Instant> = None;
    OPEN.shown(page == PAGE, move || {
        // A core went or came, or the page was away: look at the whole anew.
        let cores = std::fs::read_to_string(root.cpu_dir().join("online")).unwrap_or_default();
        let away = last.is_none_or(|l| l.elapsed() > EVERY * 3);
        let fresh = eyes.is_none() || cores != online || away;
        if fresh {
            online = cores;
            let cpu = Arc::new(root.cpu());
            let mut w = Watch::new(root.clone(), &cpu);
            w.now();
            std::thread::sleep(Duration::from_millis(200));
            eyes = Some((cpu, w));
        }
        let Some((cpu, watch)) = eyes.as_mut() else { return false };
        // The mode may take a program to ask: not every second.
        if fresh || turn.is_multiple_of(5) {
            let (m, how, _) = favor_sys::power::probe_power_profile();
            mode = (how != favor_sys::power::PowerBackend::None).then_some(m);
        }
        turn = turn.wrapping_add(1);
        let frame = look(&root, cpu, watch, mode);
        let answer = ask_cpu(CpuRequest::Live);
        last = Some(std::time::Instant::now());
        if weak.upgrade_in_event_loop(move |ui| take(&ui, frame, answer)).is_err() {
            return false;
        }
        std::thread::sleep(EVERY);
        true
    });
}

fn wire_numbers(ui: &SettingsWindow) {
    on(ui).on_ghz(|mhz| ghz(mhz * 1000.0).into());
    on(ui).on_snap(|mhz| SHOWN.with(|s| s.borrow().snapped((mhz * 1000.0).max(0.0) as u32)) as f32 / 1000.0);
}

pub fn wire(ui: &SettingsWindow) {
    wire_numbers(ui);
    let tx = Rc::new(requests(ui));
    macro_rules! on_ui {
        ($setter:ident, |$ui:ident $(, $a:ident : $t:ty)*| $body:expr) => {{
            let weak = ui.as_weak();
            on(ui).$setter(move |$($a: $t),*| {
                if let Some($ui) = weak.upgrade() {
                    $body
                }
            });
        }};
    }
    macro_rules! on_send {
        ($setter:ident, |$($a:ident : $t:ty),*| $req:expr) => {{
            let tx = tx.clone();
            on(ui).$setter(move |$($a: $t),*| {
                if let Some(r) = $req {
                    let _ = tx.send(r);
                }
            });
        }};
    }
    on_ui!(on_select_all, |ui| choose(&ui, Chosen::All));
    on_ui!(on_select_group, |ui, g: i32| choose(&ui, Chosen::Group(g.max(0) as usize)));
    on_ui!(on_select_core, |ui, g: i32, i: i32| choose(&ui, Chosen::Core(g.max(0) as usize, i.max(0) as usize)));
    on_ui!(on_range_left, |ui| SHOWN.with(|s| s.borrow().show_choice(&ui)));
    on_send!(on_range_chosen, |from: f32, to: f32| Some(SHOWN.with(|s| s.borrow().request(from, to))));
    on_send!(on_free, | | Some(CpuRequest::Limits { cpus: SHOWN.with(|s| s.borrow().asked()), min: None, max: None, sure: false }));
    on_send!(on_reset_all, | | Some(CpuRequest::Reset));
    on_send!(on_turbo_chosen, |on: bool| Some(CpuRequest::Turbo(on)));
    let nth = |list: fn(&Frame) -> &Vec<String>, i: i32| SHOWN.with(|s| usize::try_from(i - 1).ok().and_then(|i| list(&s.borrow().frame).get(i).cloned()));
    on_send!(on_priority_chosen, |i: i32| Some(CpuRequest::Priority(match i {
        1 => Some(Priority::Graphics),
        2 => Some(Priority::Processor),
        _ => None,
    })));
    on_send!(on_maker_chosen, |i: i32| SHOWN.with(|s| {
        let all = s.borrow().frame.makers;
        match usize::try_from(i).ok()? {
            0 => Some(CpuRequest::Maker(None)),
            n => Some(CpuRequest::Maker(Some(all.get(n - 1).map_or(MakerMode::Full, |b| b.mode)))),
        }
    }));
    on_send!(on_governor_chosen, |i: i32| Some(CpuRequest::Governor(nth(|f| &f.governors, i))));
    on_send!(on_preference_chosen, |i: i32| Some(CpuRequest::Preference(nth(|f| &f.preferences, i))));
    let weak = ui.as_weak();
    on(ui).on_low_sure(move |yes| {
        let Some(ui) = weak.upgrade() else { return };
        let low = SHOWN.with(|s| {
            let mut p = s.borrow_mut();
            let low = p.low.take();
            on(&ui).set_asks_low(false);
            p.show_choice(&ui);
            low
        });
        if let Some(r) = low.filter(|_| yes) {
            let _ = tx.send(r);
        }
    });
    on(ui).on_open_monitor(|| {
        if let Ok(mut c) = std::process::Command::new("favor-monitor").spawn() {
            std::thread::spawn(move || c.wait());
        }
    });
}

// ───────────────────────────── Pictures for reviews ─────────────────────────────

pub const DEMOS: [&str; 5] = ["intel", "core", "phone", "low", "maker"];

fn demo_policy(id: u32, cpus: Vec<u32>, lowest: u32, highest: u32, base: Option<u32>) -> Policy {
    Policy { id, dir: Default::default(), cpus, lowest, highest, usual_min: lowest, base, steps: Vec::new(), min: lowest, max: highest }
}

fn demo_page(what: usize) -> Page {
    use favor_config::cpu_tuning::CpuLimit;
    use favor_sys::cpu::{Cache, Group, Vendor};
    let phone = what == 2;
    let mut number = 0;
    let mut cores = |n: u32, first: u32, threads: u32| -> Vec<Core> {
        (0..n)
            .map(|i| {
                number += 1;
                Core { number, cpus: (0..threads).map(|t| first + i * threads + t).collect(), package: 0 }
            })
            .collect()
    };
    let (cpu, policies) = if what == 4 {
        let groups = vec![Group { kind: Kind::Prime, design: Some("Oryon"), cores: cores(2, 6, 1) }, Group { kind: Kind::Performance, design: Some("Oryon"), cores: cores(6, 0, 1) }];
        let cpu = Cpu { name: "Qualcomm Snapdragon 8 Elite Gen 5".into(), codename: Some("SM8850"), process: Some("TSMC 3 nm"), sockets: 1, groups, driver: Some("scmi".into()), ..Default::default() };
        (cpu, vec![demo_policy(0, (0..6).collect(), 384_000, 3_628_800, None), demo_policy(6, vec![6, 7], 768_000, 4_608_000, None)])
    } else if phone {
        let mut groups = vec![
            Group { kind: Kind::Efficient, design: Some("Cortex-A510"), cores: cores(4, 0, 1) },
            Group { kind: Kind::Performance, design: Some("Cortex-A710"), cores: cores(3, 4, 1) },
            Group { kind: Kind::Prime, design: Some("Cortex-X2"), cores: cores(1, 7, 1) },
        ];
        groups.reverse();
        let cpu = Cpu {
            name: "Qualcomm Snapdragon 8 Gen 1".into(),
            codename: Some("SM8450"),
            process: Some("Samsung 4 nm"),
            sockets: 1,
            groups,
            features: vec!["NEON", "FP16", "DotProd", "I8MM", "SVE2", "AES", "SHA-2"],
            driver: Some("qcom-cpufreq-hw".into()),
            ..Default::default()
        };
        let p = vec![demo_policy(0, vec![0, 1, 2, 3], 307_200, 1_785_600, None), demo_policy(4, vec![4, 5, 6], 633_600, 2_496_000, None), demo_policy(7, vec![7], 806_400, 2_995_200, None)];
        (cpu, p)
    } else {
        let groups = vec![Group { kind: Kind::Performance, design: None, cores: cores(8, 0, 2) }, Group { kind: Kind::Efficient, design: None, cores: cores(16, 16, 1) }];
        let cpu = Cpu {
            name: "Intel Core i9-14900K".into(),
            vendor: Vendor::Intel,
            codename: Some("Raptor Lake"),
            process: Some("Intel 7"),
            sockets: 1,
            groups,
            caches: vec![Cache { level: 1, bytes: 2_202_009 }, Cache { level: 2, bytes: 32 << 20 }, Cache { level: 3, bytes: 36 << 20 }],
            features: vec!["SSE4.2", "AVX", "AVX2", "FMA3", "AVX-VNNI", "AES", "SHA", "VT-x"],
            microcode: Some("0x133".into()),
            driver: Some("intel_pstate".into()),
            offline: Vec::new(),
        };
        let p = (0..32).map(|c| if c < 16 { demo_policy(c, vec![c], 800_000, 5_900_000, Some(3_200_000)) } else { demo_policy(c, vec![c], 800_000, 4_700_000, Some(2_400_000)) }).collect();
        (cpu, p)
    };
    let mut page = Page { frame: Frame { cpu: Arc::new(cpu), policies, mode: Some(PowerMode::Balanced), ..Default::default() }, ..Default::default() };
    let f = &mut page.frame;
    let wave = |i: u32, k: u32| (i * k % 17) as f32 / 17.0;
    for p in &f.policies {
        for &c in &p.cpus {
            let load = 0.08 + 0.85 * wave(c + 3, 7) * wave(c + 1, 11).max(0.3);
            f.now.cpu_load.insert(c, load);
            f.now.cpu_mhz.insert(c, (p.lowest as f32 + (p.highest - p.lowest) as f32 * (0.25 + 0.7 * load)) / 1000.0);
            f.now.cpu_temp.insert(c, 41.0 + 42.0 * load);
        }
    }
    f.now.load = Some(0.37);
    f.now.temp = Some(if phone { 49.0 } else { 74.0 });
    let mut config = CpuTuningConfig::default();
    let mut state = CpuState::default();
    if phone {
        f.governors = ["conservative", "ondemand", "performance", "schedutil"].map(String::from).into();
        page.chosen = Chosen::Core(1, 1);
        config.limits.push(CpuLimit { cpu: 4, min: None, max: Some(1_996_800) });
        f.policies[1].max = 1_996_800;
    } else {
        f.heat_limit = Some(100.0);
        f.now.throttled = Some(0);
        f.turbo = Some(true);
        f.governors = ["performance", "powersave"].map(String::from).into();
        f.preferences = ["performance", "balance_performance", "balance_power", "power"].map(String::from).into();
        state.watts.insert("pkg".into(), 86.4);
        state.volts.insert(0, 1.284);
    }
    if what == 1 {
        page.chosen = Chosen::Core(0, 2);
        for c in [4, 5] {
            config.limits.push(CpuLimit { cpu: c, min: Some(1_200_000), max: Some(4_400_000) });
            f.policies[c as usize].max = 4_400_000;
        }
        config.preference = Some("balance_power".into());
    }
    if what == 4 {
        f.makers = maker_modes::of(&["lenovo,baldur".into()]);
        f.mode = Some(PowerMode::Performance);
        config.maker = Some(MakerMode::Strong);
        config.priority = Some(Priority::Graphics);
        f.shares = true;
    }
    if what == 3 {
        page.low = Some(CpuRequest::Reset);
    }
    state.config = config;
    f.service = Some(state);
    page.history = (0..HISTORY as u32).map(|i| (0.16 + 0.5 * wave(i, 5) * wave(i + 4, 3) + 0.2 * (i as f32 / 9.0).sin().abs()).min(1.0)).collect();
    page
}

pub fn demo_data(ui: &SettingsWindow, what: usize) {
    wire_numbers(ui);
    let page = demo_page(what);
    page.show(ui);
    page.show_choice(ui);
    if what == 3 {
        on(ui).set_to(1100.0);
    }
    SHOWN.with(|s| *s.borrow_mut() = page);
}

/// This computer as it is, without the service: only read.
pub fn live_data(ui: &SettingsWindow) {
    wire_numbers(ui);
    let root = Root::default();
    let cpu = Arc::new(root.cpu());
    let mut watch = Watch::new(root.clone(), &cpu);
    watch.now();
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(300));
        take(ui, look(&root, &cpu, &mut watch, None), Err(Failure::NoService));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_core_of_a_phone_takes_its_cluster_along() {
        let mut p = demo_page(2);
        assert_eq!(p.asked(), [4]);
        assert_eq!(p.range(), Some((633_600, 2_496_000, 633_600, 1_996_800)));
        p.frame.policies[1].steps = vec![633_600, 1_209_600, 1_996_800, 2_496_000];
        assert_eq!(p.snapped(1_700_000), 1_996_800);
        assert_eq!(p.request(633.6, 1300.0), CpuRequest::Limits { cpus: vec![4], min: Some(633_600), max: Some(1_209_600), sure: false });
        // Never the lowest above the highest.
        assert_eq!(p.request(2496.0, 1209.6), CpuRequest::Limits { cpus: vec![4], min: Some(1_209_600), max: Some(1_209_600), sure: false });
    }

    #[test]
    fn the_whole_and_a_group_and_a_core_with_two_threads() {
        let mut p = demo_page(0);
        assert_eq!((p.asked(), p.range()), (vec![], Some((800_000, 5_900_000, 800_000, 5_900_000))));
        assert_eq!((p.snapped(3_140_000), p.snapped(5_870_000), p.snapped(1)), (3_100_000, 5_900_000, 800_000));
        p.chosen = Chosen::Group(1);
        assert_eq!((p.asked().len(), p.range().unwrap().1), (16, 4_700_000));
        p.chosen = Chosen::Core(0, 7);
        assert_eq!(p.asked(), [14, 15]);
    }

    #[test]
    fn heat_and_sizes() {
        favor_config::i18n::set_lang("en");
        let p = demo_page(0);
        assert_eq!((p.heat(None), p.heat(Some(100.0)), p.heat(Some(20.0))), (-1.0, 1.0, 0.0));
        assert_eq!((size(512 << 10), size(36 << 20), size(2_202_009)), ("512 KB".into(), "36 MB".into(), "2.1 MB".into()));
        assert_eq!(ghz(5_900_000.0), "5.9 GHz");
    }

    #[test]
    fn the_modes_of_the_maker_are_one_choice() {
        favor_config::i18n::set_lang("en");
        let all = demo_page(4).makers();
        assert_eq!(all.iter().map(|m| m.selected).collect::<Vec<_>>(), [false, false, false, true, false]);
        assert_eq!(all[3].detail, "Cores up to 2.5 GHz, fast cores up to 4.6 GHz, graphics up to 902 MHz");
        assert!(demo_page(2).makers().is_empty());
    }
}
