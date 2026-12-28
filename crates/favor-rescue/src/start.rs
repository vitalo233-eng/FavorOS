//! The menu at every start of a device with the system on it: which system starts (the one in the
//! memory of the device, those on sticks and cards), Favor Boot, restart or off. It waits for some
//! seconds and then starts the system of the last time by itself.

use std::sync::mpsc::channel;
use std::time::Instant;

use super::*;

/// So long it waits when nobody touches anything.
const WAITS: f32 = 5.0;
/// And so long after a touch: a button pressed in a pocket must not keep the system from starting.
const WAITS_ON: f32 = 30.0;
/// So long a drive whose system is the one to start may take to show up. A phone sees a stick only
/// some seconds after the processor for its USB socket has started.
const WAITS_FOR_DRIVE: f32 = 10.0;
/// And so long the menu says that it is still looking.
const LOOKS: Duration = Duration::from_secs(8);
/// The movement at the end (rescue.slint, `gone`).
const LEAVES: Duration = Duration::from_millis(400);

/// How long is left, from the last touch or from the beginning.
struct Count {
    since: Instant,
    whole: f32,
}

impl Count {
    fn new(whole: f32) -> Self {
        Self { since: Instant::now(), whole }
    }

    fn left(&self) -> f32 {
        (self.whole - self.since.elapsed().as_secs_f32()).max(0.0)
    }
}

/// A line of the menu.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// None: the memory of the device, or a drive that is not there yet.
    system: Option<System>,
    ready: bool,
    shown: StartRow,
}

impl Row {
    fn inside(version: Option<&str>) -> Self {
        Self { system: None, ready: true, shown: StartRow { version: version.unwrap_or("").into(), inside: true, name: SharedString::default(), ready: true } }
    }

    fn outside(s: &System) -> Self {
        Self { system: Some(s.clone()), ready: true, shown: StartRow { version: s.version.as_str().into(), inside: false, name: s.name.as_str().into(), ready: true } }
    }

    fn missing(name: &str) -> Self {
        Self { system: None, ready: false, shown: StartRow { version: SharedString::default(), inside: false, name: name.into(), ready: false } }
    }
}

/// The first one starts by itself: the system of the last time, even while its drive is not there.
pub fn rows(found: &Found, outside: &[System]) -> Vec<Row> {
    let last = found.start_from.as_ref();
    let is_last = |s: &&System| last.is_some_and(|(id, _)| *id == s.id);
    let first = last.map(|(_, name)| outside.iter().find(is_last).map_or_else(|| Row::missing(name), Row::outside));
    let others = outside.iter().filter(|s| !is_last(s)).map(Row::outside);
    first.into_iter().chain([Row::inside(found.version.as_deref())]).chain(others).collect()
}

/// What starts when the time is up: the first one that is there.
fn by_itself(rows: &[Row]) -> Option<&Row> {
    rows.iter().find(|r| r.ready)
}

/// How long to wait from now on.
fn waits(rows: &[Row], touched: bool) -> f32 {
    match rows.first() {
        _ if touched => WAITS_ON,
        Some(r) if !r.ready => WAITS_FOR_DRIVE,
        _ => WAITS,
    }
}

pub fn dress(ui: &Start) {
    let t = ui.global::<Theme>();
    t.set_dark(true);
    t.set_touch(true);
    t.set_finger(1.0);
}

pub fn list(ui: &Start, rows: &[Row]) {
    let mut shown = rows.iter().map(|r| r.shown.clone());
    ui.set_first(shown.next().unwrap_or_default());
    ui.set_others(model(shown.collect()));
}

/// `left` seconds of `whole`.
pub fn show(ui: &Start, left: f32, whole: f32) {
    ui.set_seconds(left.ceil() as i32);
    ui.set_ring(draw::ring((177.0 * ui.window().scale_factor()) as u32, left / whole, 0.0));
}

pub fn fit(ui: &Start) {
    let (size, factor) = (ui.window().size(), ui.window().scale_factor());
    ui.set_backdrop(draw::backdrop(size.width, size.height));
    // As large as in favor-splash, which follows.
    ui.set_rest_size((size.width.min(size.height) as f32 * 0.16).clamp(72.0, 220.0) / factor);
}

/// There is a file system of ours without any system: nothing the menu could start.
fn nothing_to_start(found: &Found) -> bool {
    found.ours && found.version.is_none() && found.previous.is_none() && !found.waiting
}

pub fn run() -> Result<End, String> {
    let (screen, wake) = screen::Screen::new()?;
    // Before the first picture: its language is the one of the system.
    let device = Device::find();
    let found = device.as_ref().map(Device::look).unwrap_or_default();
    if nothing_to_start(&found) {
        return Ok(End::FavorBoot);
    }
    let ui = Start::new().map_err(|e| e.to_string())?;
    // Only a window that is there takes a language.
    favor_ui::apply_language(found.language.as_deref().unwrap_or("en"));
    dress(&ui);
    ui.set_mark(draw::mark((104.0 * ui.window().scale_factor()) as u32));
    fit(&ui);
    let menu = Rc::new(RefCell::new(rows(&found, &[])));
    list(&ui, &menu.borrow());
    let mut count = Count::new(waits(&menu.borrow(), false));
    show(&ui, count.left(), count.whole);
    let chosen: Rc<Cell<Option<(End, Instant)>>> = Rc::default();
    let choose = |end: End| {
        let chosen = chosen.clone();
        move || if chosen.get().is_none() { chosen.set(Some((end, Instant::now()))) }
    };
    let (m, start) = (menu.clone(), choose(End::StartSystem));
    let c = chosen.clone();
    ui.on_start(move |i| {
        let row = usize::try_from(i).ok().and_then(|i| m.borrow().get(i).cloned());
        if let (Some(row), None) = (row.filter(|r| r.ready), c.get()) {
            outside::choose(row.system.as_ref(), true);
            start();
        }
    });
    ui.on_open_favor_boot(choose(End::FavorBoot));
    ui.on_restart(choose(End::Restart));
    ui.on_switch_off(choose(End::PowerOff));
    ui.show().map_err(|e| e.to_string())?;
    let (to, plugged) = channel();
    if let Some(device) = device {
        std::thread::spawn(move || outside::watch(&device, |systems, _| {
            let _ = to.send(systems);
            wake.now();
        }));
    }
    // It costs time and power, so only for a drive that is to start, or when somebody is here.
    let mut looks: Option<Instant> = None;
    let wake_usb = |looks: &mut Option<Instant>| if looks.is_none() {
        *looks = Some(Instant::now());
        ui.set_searching(outside::wake_usb());
    };
    if found.start_from.is_some() {
        wake_usb(&mut looks);
    }
    let (touches, mut seen) = (screen.touches.clone(), 0);
    // It keeps the loop of the screen awake.
    let tick = slint::Timer::default();
    tick.start(slint::TimerMode::Repeated, Duration::from_millis(33), || {});
    screen.run(|| {
        if let Some((_, at)) = chosen.get() {
            ui.set_leaving(true);
            return at.elapsed() < LEAVES;
        }
        while let Ok(systems) = plugged.try_recv() {
            let new = rows(&found, &systems);
            if new == *menu.borrow() {
                continue;
            }
            let came = new[0].ready != menu.borrow()[0].ready;
            list(&ui, &new);
            menu.replace(new);
            if came {
                count = Count::new(waits(&menu.borrow(), seen > 0));
            }
        }
        if touches.get() != seen {
            seen = touches.get();
            count = Count::new(WAITS_ON);
            wake_usb(&mut looks);
        }
        if looks.is_some_and(|l| l.elapsed() > LOOKS) {
            ui.set_searching(false);
        }
        show(&ui, count.left(), count.whole);
        if count.left() <= 0.0 {
            outside::choose(by_itself(&menu.borrow()).and_then(|r| r.system.as_ref()), false);
            chosen.set(Some((End::StartSystem, Instant::now())));
        }
        true
    });
    outside::end();
    Ok(chosen.get().map_or(End::StartSystem, |c| c.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(id: &str) -> System {
        System { node: "sda1".into(), id: id.into(), version: "0.7.4".into(), name: format!("Stick {id}") }
    }

    #[test]
    fn the_time_runs_out() {
        let before = |s: u64| Instant::now().checked_sub(Duration::from_secs(s)).unwrap();
        assert!(Count { since: before(2), whole: WAITS }.left() > 2.5);
        assert_eq!(Count { since: before(6), whole: WAITS }.left(), 0.0);
        assert!(Count { since: before(6), whole: WAITS_ON }.left() > 23.0);
    }

    #[test]
    fn the_system_of_the_last_time_is_the_first() {
        let own = Found { ours: true, version: Some("0.7.3".into()), ..Found::default() };
        let ids = |r: &[Row]| r.iter().map(|r| r.system.as_ref().map_or(String::new(), |s| s.id.clone())).collect::<Vec<_>>();
        let all = [system("a"), system("b")];
        assert_eq!(ids(&rows(&own, &[])), [""]);
        assert_eq!(ids(&rows(&own, &all)), ["", "a", "b"]);
        let last = Found { start_from: Some(("b".into(), "Stick b".into())), ..own };
        assert_eq!(ids(&rows(&last, &all)), ["b", "", "a"]);
        // Its drive is not there: it is waited for, then the device starts its own.
        let waiting = rows(&last, &all[..1]);
        assert_eq!((waiting[0].ready, waiting[0].shown.name.as_str(), waiting.len()), (false, "Stick b", 3));
        assert!(by_itself(&waiting).is_some_and(|r| r.shown.inside));
        assert!(by_itself(&rows(&last, &all)).is_some_and(|r| r.system == Some(system("b"))));
        assert_eq!((waits(&waiting, false), waits(&rows(&last, &all), false), waits(&waiting, true)), (WAITS_FOR_DRIVE, WAITS, WAITS_ON));
    }

    #[test]
    fn without_any_system_there_is_no_menu() {
        let ours = Found { ours: true, ..Found::default() };
        assert!(nothing_to_start(&ours));
        for f in [Found::default(), Found { version: Some("1".into()), ..ours.clone() }, Found { previous: Some("1".into()), ..ours.clone() }, Found { waiting: true, ..ours }] {
            assert!(!nothing_to_start(&f), "{f:?}");
        }
    }
}
