//! Settings → Printers: CUPS queues with live state, adding USB / network printers (discovery
//! or by address), default printer, test page, cancel jobs, remove. All CUPS calls run on
//! worker threads; the page refreshes every 3 s while it is open.

use crate::{DeviceItem, PrinterItem, SettingsWindow};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use favor_sys::printers::{self, Device, Printer};

const PAGE: i32 = 19;

thread_local! {
    /// Devices found by the last discovery (UI thread only).
    static DEVICES: RefCell<Vec<Device>> = const { RefCell::new(Vec::new()) };
}

fn bg<T: Send + 'static>(weak: Weak<SettingsWindow>, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&SettingsWindow, T) + Send + 'static) {
    std::thread::spawn(move || {
        let r = work();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                done(&ui, r);
            }
        });
    });
}

fn push_printers(ui: &SettingsWindow, list: &[Printer]) {
    let items: Vec<PrinterItem> = list
        .iter()
        .map(|p| PrinterItem {
            name: p.name.as_str().into(),
            title: p.info.as_str().into(),
            model: p.model.as_str().into(),
            uri: p.uri.as_str().into(),
            state: p.state,
            reasons: p.reasons.replace(',', ", ").into(),
            is_default: p.is_default,
            jobs: p.jobs as i32,
        })
        .collect();
    ui.set_pr_printers(ModelRc::new(VecModel::from(items)));
}

fn refresh(ui: &SettingsWindow) {
    bg(ui.as_weak(), || (printers::available(), printers::list()), |ui, (ok, list)| {
        ui.set_pr_available(ok);
        push_printers(ui, &list);
    });
}

/// Runs a CUPS action, shows its error (if any) and refreshes the list.
fn action(ui: &SettingsWindow, work: impl FnOnce() -> Result<(), String> + Send + 'static) {
    ui.set_pr_busy(true);
    ui.set_pr_message(SharedString::new());
    bg(ui.as_weak(), work, |ui, r| {
        ui.set_pr_busy(false);
        if let Err(e) = r {
            ui.set_pr_message(e.into());
        }
        refresh(ui);
    });
}

pub fn wire(ui: &SettingsWindow) {
    refresh(ui);

    {
        let weak = ui.as_weak();
        ui.on_pr_discover(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_pr_discovering(true);
            bg(ui.as_weak(), printers::discover, move |ui, found| {
                ui.set_pr_discovering(false);
                let items: Vec<DeviceItem> = found
                    .iter()
                    .map(|d| {
                        let network = !(d.uri.starts_with("usb:") || d.uri.starts_with("parallel:") || d.uri.starts_with("serial:"));
                        let title = if d.make_model.is_empty() || d.make_model == "Unknown" { d.info.clone() } else { d.make_model.clone() };
                        let detail = if network { ui.get_t_network_printer().to_string() } else { ui.get_t_usb_printer().to_string() };
                        DeviceItem { uri: d.uri.as_str().into(), title: title.into(), detail: detail.into(), network }
                    })
                    .collect();
                DEVICES.with(|d| *d.borrow_mut() = found);
                ui.set_pr_devices(ModelRc::new(VecModel::from(items)));
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pr_add_device(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(dev) = DEVICES.with(|d| d.borrow().get(i as usize).cloned()) else { return };
            action(&ui, move || printers::add(&dev).map(|_| ()));
            ui.set_pr_adding(false);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pr_add_address(move |a| {
            let Some(ui) = weak.upgrade() else { return };
            let a = a.to_string();
            ui.set_pr_busy(true);
            ui.set_pr_message(SharedString::new());
            bg(ui.as_weak(), move || printers::add_by_address(&a), |ui, r| {
                ui.set_pr_busy(false);
                match r {
                    Ok(_) => {
                        ui.set_pr_adding(false);
                        ui.set_pr_address(SharedString::new());
                    }
                    Err(e) => ui.set_pr_message(format!("{}: {e}", ui.get_t_cannot_add_printer()).into()),
                }
                refresh(ui);
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pr_default(move |n| {
            if let Some(ui) = weak.upgrade() {
                let n = n.to_string();
                action(&ui, move || printers::set_default(&n));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pr_test(move |n| {
            if let Some(ui) = weak.upgrade() {
                let n = n.to_string();
                action(&ui, move || printers::test_page(&n));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pr_cancel(move |n| {
            if let Some(ui) = weak.upgrade() {
                let n = n.to_string();
                action(&ui, move || printers::cancel_all(&n));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pr_remove(move |n| {
            if let Some(ui) = weak.upgrade() {
                let n = n.to_string();
                action(&ui, move || printers::remove(&n));
            }
        });
    }

    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    let weak = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(3), move || {
        let _ = &keep;
        if let Some(ui) = weak.upgrade() {
            if ui.get_section() == PAGE && !ui.get_pr_busy() {
                refresh(&ui);
            }
        }
    });
}
