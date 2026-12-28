//! `--screenshots DIR`: every page drawn without a window and a device.

use std::cell::Cell;
use std::io::Write;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::ComponentHandle;

use crate::engine::{Check, Failure, Net, Report, Stage, State};
use crate::{lang, languages, server, show, Installer};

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
    let (w, h) = (1040u32, 700u32);
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    lang::choose(lang::index(&std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "ru".into())));
    let ui = Installer::new()?;
    languages(&ui);
    ui.show()?;
    window.set_size(slint::PhysicalSize::new(w, h));
    let list: server::List = serde_json::from_str(r#"{"format":1,"version":"0.7.1","devices":[
        {"product":"cupid","name":"Xiaomi 12","parts":[]},{"product":"piano","name":"Xiaomi Pad 8 Pro","tablet":true,"parts":[]}]}"#)?;
    let (phone, tablet) = (list.devices[0].clone(), list.devices[1].clone());
    let all = [Check::Loader, Check::Unlocked, Check::Battery, Check::Places, Check::Room];
    let report = |bad: &[Check]| State::Checked(Report { device: phone.clone(), slot: 'a', checks: all.iter().map(|c| (*c, !bad.contains(c))).collect() });
    let here = || Net::Here(list.clone());
    let work = |stage, share| State::Work { device: tablet.clone(), stage, share };
    let pages = [
        ("1-connect", State::Search { near: false }, here()),
        ("1-android", State::Search { near: true }, here()),
        ("1-no-net", State::Search { near: false }, Net::Trouble(server::Trouble::Net("dns error".into()))),
        ("2-access", State::Denied { trouble: None }, here()),
        ("2-driver", State::NoDriver { trouble: None }, here()),
        ("2-foreign", State::Foreign { product: "marble".into() }, here()),
        ("2-locked", report(&[Check::Unlocked]), here()),
        ("2-worst", report(&all), here()),
        ("2-ready", report(&[]), here()),
        ("3-download", work(Stage::Download, 0.37), here()),
        ("3-write", work(Stage::Write(2, 3), 0.64), here()),
        ("3-failed", State::Failed { device: phone.clone(), failure: Failure::Refused { begun: true, words: "Error flashing partition : Write Protected".into() } }, here()),
        ("4-done", State::Done { device: tablet.clone() }, here()),
    ];
    for (name, state, net) in pages {
        show(&ui, &state, &net);
        let mut b = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        for _ in 0..60 {
            CLOCK.set(CLOCK.get() + Duration::from_millis(40));
            slint::platform::update_timers_and_animations();
        }
        window.request_redraw();
        window.draw_if_needed(|r| drop(r.render(&mut b, w as usize)));
        // The plainest format there is: the program needs no PNG otherwise.
        let mut f = std::io::BufWriter::new(std::fs::File::create(std::path::Path::new(dir).join(format!("{name}.ppm")))?);
        write!(f, "P6 {w} {h} 255\n")?;
        for p in b {
            f.write_all(&[p.red, p.green, p.blue])?;
        }
    }
    Ok(())
}
