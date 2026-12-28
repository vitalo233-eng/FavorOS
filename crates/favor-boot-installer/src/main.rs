//! Favor Boot Installer: finds a supported phone or tablet on the cable, checks that Favor Boot can go on
//! it, takes the current images from the FavorOS server and writes them. One file for Windows and one for
//! Linux, nothing else is needed.
//!
//!   favor-boot-installer --screenshots DIR   pictures of its pages, without a device
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod engine;
mod fastboot;
mod lang;
mod server;
mod shots;
mod usb;
mod view;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use engine::{Engine, Net, Order, State};
use view::Act;

slint::include_modules!();

const SITE: &str = "https://favoros.pp.ua/#download";
const UNLOCK: &str = "https://en.miui.com/unlock/";

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn show(ui: &Installer, state: &State, net: &Net) {
    let v = view::view(state, net);
    // A new page comes in by itself; the same one only changes its numbers.
    let results: String = v.rows.iter().map(|r| if r.good { '1' } else { '0' }).collect();
    let page = SharedString::from(format!("{}{}{results}{}", v.step, v.title, v.list.len()));
    let fresh = ui.get_page() != page;
    if fresh {
        ui.set_page(page);
    }
    ui.set_step(v.step);
    ui.set_mood(v.mood as i32);
    ui.set_heading(v.title.into());
    ui.set_line(v.line.into());
    ui.set_detail(v.detail.into());
    if fresh {
        ui.set_todo(model(v.list.iter().map(SharedString::from).collect()));
        ui.set_rows(model(v.rows.iter().map(|r| CheckRow { good: r.good, text: r.text.as_str().into(), hint: r.hint.as_str().into() }).collect()));
    }
    ui.set_hold(v.act == Act::Install);
    ui.set_button(v.button.into());
    ui.set_second(v.second_button.into());
    ui.set_share(v.share);
    ui.set_tablet(v.tablet);
    ui.set_glow_keys(v.keys);
    ui.set_busy(v.busy);
    ui.set_version(match net {
        Net::Here(l) => l.version.as_str().into(),
        _ => SharedString::new(),
    });
}

fn languages(ui: &Installer) {
    ui.set_languages(model(lang::LANGUAGES.iter().map(|l| SharedString::from(l.1)).collect()));
    ui.set_language(lang::chosen() as i32);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        #[cfg(windows)]
        Some("--driver") => std::process::exit(args.get(2).map_or(1, |id| usb::put_driver(id).err().map_or(0, |e| e as i32))),
        Some("--screenshots") => {
            if let Err(e) = shots::render(args.get(2).map_or(".", String::as_str)) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            return;
        }
        _ => {}
    }
    lang::choose(lang::of_the_system());
    if let Err(e) = run() {
        eprintln!("favor-boot-installer: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), slint::PlatformError> {
    let ui = Installer::new()?;
    let _ = slint::set_xdg_app_id("favor-boot-installer");
    languages(&ui);
    let now = Rc::new(RefCell::new((State::Search { near: false }, Net::Waiting)));
    show(&ui, &now.borrow().0, &now.borrow().1);

    let (orders, taken) = channel();
    let (states, news) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let weak = ui.as_weak();
    let tell = move |s: State, n: Net| {
        let _ = states.send((s, n));
        let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_news());
    };
    let engine = Engine { orders: taken, stop: stop.clone(), tell: Box::new(tell) };
    std::thread::spawn(move || engine.run());

    let (weak, here) = (ui.as_weak(), now.clone());
    ui.on_news(move || {
        if let (Some(last), Some(ui)) = (news.try_iter().last(), weak.upgrade()) {
            *here.borrow_mut() = last;
            let h = here.borrow();
            show(&ui, &h.0, &h.1);
        }
    });
    let (weak, here) = (ui.as_weak(), now.clone());
    ui.on_choose_language(move |i| {
        lang::choose(i as usize);
        if let Some(ui) = weak.upgrade() {
            ui.set_language(i);
            ui.set_page(SharedString::new());
            let h = here.borrow();
            show(&ui, &h.0, &h.1);
        }
    });
    let here = now.clone();
    ui.on_pressed(move |second| {
        let h = here.borrow();
        let v = view::view(&h.0, &h.1);
        let order = match if second { v.second } else { v.act } {
            Act::Access => Order::Access,
            Act::ToLoader => Order::ToLoader,
            Act::Install => Order::Install,
            Act::Again => Order::Again,
            Act::Stop => return stop.store(true, Ordering::Relaxed),
            Act::UnlockPage => {
                let page = match &h.0 {
                    State::Checked(r) => r.device.unlock.clone(),
                    _ => None,
                };
                return usb::browse(page.as_deref().unwrap_or(UNLOCK));
            }
            Act::Site => return usb::browse(SITE),
            Act::None => return,
        };
        let _ = orders.send(order);
    });
    // Between two partitions the window stays: half of a set does not start.
    let here = now.clone();
    ui.window().on_close_requested(move || match &here.borrow().0 {
        State::Work { stage: engine::Stage::Write(..), .. } => slint::CloseRequestResponse::KeepWindowShown,
        _ => slint::CloseRequestResponse::HideWindow,
    });
    ui.run()
}
