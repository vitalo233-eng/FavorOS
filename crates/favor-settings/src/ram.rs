//! Settings → System memory: what is in use, and the speed the memory works at. The speed is changed
//! by the service `favor-power --service`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::time::Duration;

use favor_config::tr;
use favor_power::cpu::{CpuRequest, CpuState};
use favor_power::{ask_cpu, Failure};
use favor_sys::cpu::Root;
use favor_sys::ram_speed::{self, RamSpeed};
use slint::{ComponentHandle, SharedString};

use crate::processor::{failure_text, mhz, update};
use crate::watched::Watched;
use crate::{CpuFact, RamStep, RamUi, SettingsWindow};

pub const PAGE: i32 = 38;
const EVERY: Duration = Duration::from_secs(1);

/// In kB, as the kernel counts.
#[derive(Debug, Clone, Default, PartialEq)]
struct Usage {
    total: u64,
    available: u64,
    free: u64,
    swap: u64,
    swap_free: u64,
}

impl Usage {
    fn of(meminfo: &str) -> Self {
        let kb = |name: &str| {
            meminfo.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')?.split_whitespace().next()?.parse().ok()).unwrap_or(0)
        };
        Self { total: kb("MemTotal"), available: kb("MemAvailable"), free: kb("MemFree"), swap: kb("SwapTotal"), swap_free: kb("SwapFree") }
    }

    fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }

    /// Kept only until somebody needs the room.
    fn cached(&self) -> u64 {
        self.available.saturating_sub(self.free)
    }
}

#[derive(Default)]
struct Page {
    usage: Usage,
    speed: Option<RamSpeed>,
    /// What the service keeps; `None`: it does not answer.
    kept: Option<Option<u32>>,
}

thread_local! {
    static SHOWN: RefCell<Page> = RefCell::default();
}

fn on(ui: &SettingsWindow) -> RamUi<'_> {
    ui.global::<RamUi>()
}

fn size(kb: u64) -> String {
    let gb = kb as f64 / 1_048_576.0;
    if gb < 1.0 {
        tr!("{} МБ", "{} MB", "{} МБ", kb / 1024)
    } else {
        tr!("{} ГБ", "{} GB", "{} ГБ", format!("{gb:.1}"))
    }
}

impl Page {
    fn show(&self, ui: &SettingsWindow) {
        let (u, m) = (on(ui), &self.usage);
        let share = |kb: u64| kb as f32 / m.total.max(1) as f32;
        u.set_total(if m.total > 0 { size(m.total).into() } else { SharedString::new() });
        u.set_used(share(m.used()));
        u.set_cached(share(m.cached()));
        u.set_used_text(format!("{:.0}%", share(m.used()) * 100.0).into());
        let mut facts = Vec::new();
        let mut fact = |value: String, label: String| facts.push(CpuFact { value: value.into(), label: label.into(), heat: 0.0 });
        if m.total > 0 {
            fact(size(m.used()), tr!("Используется", "In use", "Використовується"));
            fact(size(m.available), tr!("Доступно", "Available", "Доступно"));
            fact(size(m.cached()), tr!("Кэш", "Cached", "Кеш"));
        }
        if m.swap > 0 {
            fact(size(m.swap.saturating_sub(m.swap_free)), tr!("Подкачка", "Swap", "Підкачка"));
        }
        if let Some(m) = update(&u.get_facts(), facts) {
            u.set_facts(m);
        }
        self.show_speed(ui);
    }

    fn show_speed(&self, ui: &SettingsWindow) {
        let u = on(ui);
        let ram = self.speed.clone().unwrap_or_default();
        let top = ram.steps.last().copied().unwrap_or(1).max(1) as f32;
        let steps = ram.steps.iter().map(|s| RamStep { text: mhz(ram_speed::mhz(*s)).into(), share: *s as f32 / top }).collect();
        if let Some(m) = update(&u.get_steps(), steps) {
            u.set_steps(m);
        }
        u.set_can_change(self.kept.is_some());
        if u.get_held() {
            return;
        }
        // Without the service: what the kernel holds.
        let held = self.kept.unwrap_or(ram.held).and_then(|m| ram.steps.iter().position(|s| *s == m));
        u.set_mode(i32::from(held.is_some()));
        if let Some(i) = held {
            u.set_step(i as i32);
        }
    }

    /// The highest first when it is taken over: nothing slows down before a step is chosen.
    fn request(&self, step: Option<usize>) -> Option<CpuRequest> {
        let steps = &self.speed.as_ref()?.steps;
        Some(CpuRequest::Memory(Some(*steps.get(step.unwrap_or(steps.len().saturating_sub(1)))?)))
    }

    /// `true`: the service answers again.
    fn heard(&mut self, answer: &Result<CpuState, Failure>) -> bool {
        let was = self.kept.is_some();
        match answer {
            Ok(s) => self.kept = Some(s.config.memory),
            Err(Failure::NoService) => self.kept = None,
            Err(_) => {}
        }
        !was && self.kept.is_some()
    }
}

/// Reads only while the page is looked at.
pub fn shown(ui: &SettingsWindow, page: i32) {
    static OPEN: Watched = Watched::new();
    let weak = ui.as_weak();
    let root = Root::default();
    OPEN.shown(page == PAGE, move || {
        let usage = Usage::of(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default());
        let speed = ram_speed::read(&root);
        // Nothing to ask the service about without a choice of speeds.
        let answer = speed.is_some().then(|| ask_cpu(CpuRequest::Live));
        let done = weak.upgrade_in_event_loop(move |ui| {
            SHOWN.with(|s| {
                let mut p = s.borrow_mut();
                (p.usage, p.speed) = (usage, speed);
                if let Some(a) = answer {
                    if p.heard(&a) {
                        on(&ui).set_message(SharedString::new());
                    }
                    if let Err(f) = a {
                        on(&ui).set_message(failure_text(f).into());
                    }
                }
                p.show(&ui);
            });
        });
        if done.is_err() {
            return false;
        }
        std::thread::sleep(EVERY);
        true
    });
}

pub fn wire(ui: &SettingsWindow) {
    let (tx, rx) = channel::<CpuRequest>();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        for req in rx {
            let answer = ask_cpu(req);
            let sent = weak.upgrade_in_event_loop(move |ui| {
                SHOWN.with(|s| {
                    let mut p = s.borrow_mut();
                    p.heard(&answer);
                    on(&ui).set_message(answer.err().map(failure_text).unwrap_or_default().into());
                    p.show_speed(&ui);
                });
            });
            if sent.is_err() {
                return;
            }
        }
    });
    let send = Rc::new(move |r: Option<CpuRequest>| {
        if let Some(r) = r {
            let _ = tx.send(r);
        }
    });
    let s = send.clone();
    on(ui).on_mode_chosen(move |mode| s(if mode == 0 { Some(CpuRequest::Memory(None)) } else { SHOWN.with(|p| p.borrow().request(None)) }));
    on(ui).on_step_chosen(move |step| send(SHOWN.with(|p| p.borrow().request(usize::try_from(step).ok()))));
    let weak = ui.as_weak();
    on(ui).on_left(move || {
        if let Some(ui) = weak.upgrade() {
            SHOWN.with(|s| s.borrow().show_speed(&ui));
        }
    });
}

// ───────────────────────────── Pictures for reviews ─────────────────────────────

pub const DEMOS: [&str; 3] = ["pc", "auto", "manual"];

fn demo_page(what: usize) -> Page {
    if what == 0 {
        let usage = Usage { total: 65_700_000, available: 41_200_000, free: 9_800_000, swap: 0, swap_free: 0 };
        return Page { usage, ..Default::default() };
    }
    let steps = vec![2_188_000, 3_072_000, 6_220_000, 6_832_000, 8_368_000, 10_944_000, 12_784_000];
    let held = (what == 2).then_some(8_368_000);
    let usage = Usage { total: 7_057_000, available: 4_935_000, free: 1_747_000, swap: 3_528_000, swap_free: 3_100_000 };
    Page { usage, speed: Some(RamSpeed { steps, held }), kept: Some(held) }
}

pub fn demo_data(ui: &SettingsWindow, what: usize) {
    let page = demo_page(what);
    page.show(ui);
    SHOWN.with(|s| *s.borrow_mut() = page);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_asked_for_by_its_place() {
        let p = demo_page(1);
        assert_eq!(p.request(None), Some(CpuRequest::Memory(Some(12_784_000))));
        assert_eq!(p.request(Some(0)), Some(CpuRequest::Memory(Some(2_188_000))));
        assert_eq!((p.request(Some(7)), demo_page(0).request(None)), (None, None));
    }

    #[test]
    fn what_is_kept_for_files_is_not_in_use() {
        let u = Usage::of("MemTotal:  8000 kB\nMemFree:  1000 kB\nMemAvailable:  5000 kB\nSwapCached: 7 kB\nSwapTotal: 400 kB\nSwapFree: 100 kB\n");
        assert_eq!(u, Usage { total: 8000, available: 5000, free: 1000, swap: 400, swap_free: 100 });
        assert_eq!((u.used(), u.cached()), (3000, 4000));
        assert_eq!(Usage::of("").used(), 0);
    }

    #[test]
    fn a_refusal_leaves_the_choice_and_silence_takes_it_away() {
        let mut p = demo_page(2);
        assert!(!p.heard(&Err(Failure::Refused)));
        assert_eq!(p.kept, Some(Some(8_368_000)));
        assert!(!p.heard(&Err(Failure::NoService)));
        assert_eq!(p.kept, None);
        assert!(p.heard(&Ok(CpuState::default())));
        assert_eq!(p.kept, Some(None));
    }
}
