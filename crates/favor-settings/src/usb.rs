//! Settings → USB devices: live list of connected USB devices from sysfs and per-device
//! Linux / Windows driver selection persisted in `favor.toml [devices]`.

use crate::{PickerEntry, SettingsWindow, UsbDeviceItem, UsbDriverItem};
use favor_sys::usb_drivers::{self, Origin, WinDriver};
use slint::SharedString;
use std::cell::RefCell;
use std::path::PathBuf;
use favor_config::{DriverStyle, Settings};
use favor_sys::usb::{self, UsbClass, UsbDevice};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const PAGE: i32 = 20;
const SYS_USB_ROOT: &str = "/sys/bus/usb/devices";

fn bg<T: Send + 'static>(
    weak: Weak<SettingsWindow>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&SettingsWindow, T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let result = work();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                done(&ui, result);
            }
        });
    });
}

fn icon_kind(dev: &UsbDevice) -> i32 {
    match dev.class {
        UsbClass::Audio => 1,
        UsbClass::Communications => 2,
        UsbClass::Hid => {
            let name = dev.product.to_ascii_lowercase();
            if name.contains("keyboard") || name.contains("kbd") {
                4
            } else if name.contains("gamepad")
                || name.contains("controller")
                || name.contains("joystick")
                || name.contains("xbox")
                || name.contains("dualshock")
                || name.contains("dualsense")
            {
                5
            } else {
                3
            }
        }
        UsbClass::Printer => 6,
        UsbClass::Storage => 7,
        UsbClass::Video => 8,
        UsbClass::Wireless => 9,
        UsbClass::Hub | UsbClass::Vendor | UsbClass::Other => 0,
    }
}

fn format_speed(mbps: u32) -> String {
    match mbps {
        0 => String::new(),
        1 => "USB 1.0 · 1.5 Mbit/s".into(),
        12 => "USB 1.1 · 12 Mbit/s".into(),
        480 => "USB 2.0 · 480 Mbit/s".into(),
        5000 => "USB 3.0 · 5 Gbit/s".into(),
        10000 => "USB 3.1 · 10 Gbit/s".into(),
        20000 => "USB 3.2 · 20 Gbit/s".into(),
        40000 => "USB4 · 40 Gbit/s".into(),
        other => format!("USB · {other} Mbit/s"),
    }
}

struct DeviceSnapshot {
    sys_name: String,
    vendor_id: u16,
    product_id: u16,
    vid_pid: String,
    name: String,
    manufacturer: String,
    serial: String,
    speed: String,
    icon_kind: i32,
    linux_driver: String,
    driver: i32,
    has_windows_driver: bool,
    driver_name: String,
}

impl DeviceSnapshot {
    fn into_item(self) -> UsbDeviceItem {
        UsbDeviceItem {
            sys_name: self.sys_name.into(),
            vendor_id: i32::from(self.vendor_id),
            product_id: i32::from(self.product_id),
            vid_pid: self.vid_pid.into(),
            name: self.name.into(),
            manufacturer: self.manufacturer.into(),
            serial: self.serial.into(),
            speed: self.speed.into(),
            icon_kind: self.icon_kind,
            linux_driver: self.linux_driver.into(),
            driver: self.driver,
            has_windows_driver: self.has_windows_driver,
            driver_name: self.driver_name.into(),
        }
    }
}

fn collect_devices() -> Vec<DeviceSnapshot> {
    let root = favor_config::favor_root();
    let settings = Settings::load(&root);
    let devices = usb::list_devices(Path::new(SYS_USB_ROOT));

    devices
        .into_iter()
        .map(|dev| {
            let found = drivers_for(&dev.sys_name);
            let has_windows_driver = !found.is_empty();
            let chosen_inf = settings.devices.inf_for(dev.vendor_id, dev.product_id, &dev.serial);
            let driver_name = found
                .iter()
                .find(|d| !chosen_inf.is_empty() && d.inf == Path::new(&chosen_inf))
                .or(found.first())
                .map(|d| d.name.clone())
                .unwrap_or_default();
            let chosen = settings
                .devices
                .driver_for(dev.vendor_id, dev.product_id, &dev.serial);
            let driver = match chosen {
                DriverStyle::Windows if has_windows_driver => 1,
                _ => 0,
            };
            let vid_pid = format!("{:04x}:{:04x}", dev.vendor_id, dev.product_id);
            let speed = format_speed(dev.speed_mbps);
            let kind = icon_kind(&dev);
            DeviceSnapshot {
                sys_name: dev.sys_name,
                vendor_id: dev.vendor_id,
                product_id: dev.product_id,
                vid_pid,
                name: dev.product,
                manufacturer: dev.manufacturer,
                serial: dev.serial,
                speed,
                icon_kind: kind,
                linux_driver: dev.linux_driver,
                driver,
                has_windows_driver,
                driver_name,
            }
        })
        .collect()
}

/// Updates the `VecModel` in place so hover states, clicks and transitions stay intact.
fn sync_model(model: &VecModel<UsbDeviceItem>, next: Vec<UsbDeviceItem>) {
    for (i, item) in next.iter().enumerate() {
        if i < model.row_count() {
            if model.row_data(i).as_ref() != Some(item) {
                model.set_row_data(i, item.clone());
            }
        } else {
            model.push(item.clone());
        }
    }
    while model.row_count() > next.len() {
        model.remove(model.row_count() - 1);
    }
}

fn refresh(ui: &SettingsWindow, in_flight: &Arc<AtomicBool>) {
    if in_flight.swap(true, Ordering::AcqRel) {
        return;
    }
    let in_flight = in_flight.clone();
    bg(ui.as_weak(), collect_devices, move |ui, snapshots| {
        in_flight.store(false, Ordering::Release);
        let items: Vec<UsbDeviceItem> = snapshots.into_iter().map(DeviceSnapshot::into_item).collect();
        let rc = ui.get_usb_devices();
        if let Some(model) = rc.as_any().downcast_ref::<VecModel<UsbDeviceItem>>() {
            sync_model(model, items);
        }
    });
}

pub fn wire(ui: &SettingsWindow) {
    let model = Rc::new(VecModel::<UsbDeviceItem>::default());
    ui.set_usb_devices(ModelRc::from(model.clone()));
    let in_flight = Arc::new(AtomicBool::new(false));

    refresh(ui, &in_flight);
    wire_drivers(ui, model.clone());

    {
        let model = model.clone();
        ui.on_usb_set_driver(move |idx, drv| {
            let Ok(row) = usize::try_from(idx) else {
                return;
            };
            let Some(mut item) = model.row_data(row) else {
                return;
            };
            let style = if drv == 1 && item.has_windows_driver {
                DriverStyle::Windows
            } else {
                DriverStyle::Linux
            };
            let next_drv = match style {
                DriverStyle::Linux => 0,
                DriverStyle::Windows => 1,
            };
            if item.driver != next_drv {
                item.driver = next_drv;
                model.set_row_data(row, item.clone());
            }

            let root = favor_config::favor_root();
            let mut settings = Settings::load(&root);
            settings.devices.set_driver(
                item.vendor_id as u16,
                item.product_id as u16,
                item.serial.as_str(),
                style,
            );
            if let Err(e) = settings.save(&root) {
                eprintln!("favor-settings: cannot save USB driver settings: {e}");
            }
            // Chosen again by hand: a fallback to Linux after failures no longer applies.
            if style == DriverStyle::Windows {
                if let Some(d) = favor_sys::usb::list_devices(Path::new(favor_sys::usb_mode::SYS_USB))
                    .into_iter()
                    .find(|d| d.sys_name == item.sys_name.as_str())
                {
                    favor_sys::usb_mode::clear_fallback(&d);
                }
            }
            // Applied at once (favor-init also follows the settings file).
            let devices = settings.devices.clone();
            std::thread::spawn(move || {
                favor_sys::usb_mode::sync(&devices);
            });
        });
    }

    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    let weak = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
        let _ = &keep;
        if let Some(ui) = weak.upgrade() {
            if ui.get_section() == PAGE {
                refresh(&ui, &in_flight);
            }
        }
    });
}

/// Sample devices used exclusively by `--screenshots` for off-screen visual review.
pub fn demo_data(ui: &SettingsWindow) {
    ui.set_usb_devices(ModelRc::new(VecModel::from(vec![
        UsbDeviceItem {
            sys_name: "1-2".into(),
            vendor_id: 0x1532,
            product_id: 0x0084,
            vid_pid: "1532:0084".into(),
            name: "DeathAdder V2".into(),
            manufacturer: "Razer".into(),
            serial: "RZ2024001".into(),
            speed: "USB 2.0 · 480 Mbit/s".into(),
            icon_kind: 3,
            linux_driver: "usbhid".into(),
            driver: 1,
            has_windows_driver: true,
            driver_name: "Razer HID Mouse".into(),
        },
        UsbDeviceItem {
            sys_name: "1-4".into(),
            vendor_id: 0x1235,
            product_id: 0x8210,
            vid_pid: "1235:8210".into(),
            name: "Scarlett 2i2 3rd Gen".into(),
            manufacturer: "Focusrite".into(),
            serial: "FC88120".into(),
            speed: "USB 2.0 · 480 Mbit/s".into(),
            icon_kind: 1,
            linux_driver: "snd-usb-audio".into(),
            driver: 0,
            has_windows_driver: true,
            driver_name: "Razer HID Mouse".into(),
        },
        UsbDeviceItem {
            sys_name: "3-1.4".into(),
            vendor_id: 0x0781,
            product_id: 0x5583,
            vid_pid: "0781:5583".into(),
            name: "Ultra Fit".into(),
            manufacturer: "SanDisk".into(),
            serial: "SD99812".into(),
            speed: "USB 3.0 · 5 Gbit/s".into(),
            icon_kind: 7,
            linux_driver: "usb-storage".into(),
            driver: 0,
            has_windows_driver: false,
            driver_name: "".into(),
        },
    ])));
}

// ── Windows driver panel (task 58.4) ─────────────────────────────────────────────────────────

fn drive_c() -> PathBuf {
    favor_config::favor_root().join("drive_c")
}

/// Windows drivers that fit a connected device, best first.
fn drivers_for(sys_name: &str) -> Vec<WinDriver> {
    let (hw, compat) = usb_drivers::device_ids(Path::new(SYS_USB_ROOT), sys_name);
    usb_drivers::candidates(&drive_c(), Path::new(usb_drivers::STANDARD_DIR), &hw, &compat)
}

/// The device whose drivers the panel shows.
#[derive(Clone, Default)]
struct PanelDevice {
    sys_name: String,
    vendor_id: u16,
    product_id: u16,
    serial: String,
}

thread_local! {
    static PANEL: RefCell<(PanelDevice, Vec<WinDriver>)> = RefCell::new(Default::default());
    static UPK: RefCell<(PathBuf, Vec<favor_ui::picker::Entry>)> = RefCell::new(Default::default());
}

fn tr(ru: &str, en: &str, uk: &str) -> String {
    favor_config::i18n::pick(ru, en, uk).to_string()
}

/// Fills the panel from the device's drivers (in the background) and its saved choice.
fn panel_refresh(ui: &SettingsWindow) {
    let dev = PANEL.with(|p| p.borrow().0.clone());
    bg(ui.as_weak(), move || drivers_for(&dev.sys_name), move |ui, found| {
        let dev = PANEL.with(|p| p.borrow().0.clone());
        let chosen = Settings::load(&favor_config::favor_root()).devices.inf_for(dev.vendor_id, dev.product_id, &dev.serial);
        let auto = chosen.is_empty() || !found.iter().any(|d| d.inf == Path::new(&chosen));
        let items: Vec<UsbDriverItem> = found
            .iter()
            .map(|d| UsbDriverItem {
                name: d.name.as_str().into(),
                provider: d.provider.as_str().into(),
                detail: [d.version.as_str(), d.date.as_str()]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" · ")
                    .into(),
                exact: d.exact,
                signed: d.signed,
                origin: match d.origin {
                    Origin::Installed => 0,
                    Origin::FromFile => 1,
                    Origin::Standard => 2,
                },
                chosen: !auto && d.inf == Path::new(&chosen),
            })
            .collect();
        ui.set_usb_drv_items(ModelRc::new(VecModel::from(items)));
        ui.set_usb_drv_auto(auto);
        PANEL.with(|p| p.borrow_mut().1 = found);
    });
}

/// Saves the device's Windows driver choice (`inf` empty = automatic) and applies it.
fn save_choice(dev: &PanelDevice, inf: &str) {
    let root = favor_config::favor_root();
    let mut settings = Settings::load(&root);
    settings.devices.set_inf(dev.vendor_id, dev.product_id, &dev.serial, inf);
    if let Err(e) = settings.save(&root) {
        eprintln!("favor-settings: cannot save the USB driver choice: {e}");
    }
    let devices = settings.devices.clone();
    std::thread::spawn(move || {
        favor_sys::usb_mode::sync(&devices);
    });
}

fn upk_show(ui: &SettingsWindow, dir: &Path) {
    let entries = favor_ui::picker::list(dir, &["inf", "zip", "cab", "7z", "exe", "msi"]);
    let model: Vec<PickerEntry> = entries
        .iter()
        .map(|e| PickerEntry {
            name: e.name.as_str().into(),
            is_dir: e.is_dir,
            detail: if e.is_dir { SharedString::new() } else { favor_ui::picker::human(e.size).into() },
        })
        .collect();
    ui.set_upk_entries(ModelRc::new(VecModel::from(model)));
    ui.set_upk_current(dir.to_string_lossy().as_ref().into());
    ui.set_upk_can_up(dir.parent().is_some());
    ui.set_upk_selected(-1);
    UPK.with(|s| *s.borrow_mut() = (dir.to_path_buf(), entries));
}

/// Installs the drivers in `path` that fit the panel's device, and picks the best of them.
fn install_from(ui: &SettingsWindow, path: PathBuf) {
    ui.set_usb_picking(false);
    ui.set_usb_drv_busy(true);
    ui.set_usb_drv_message(SharedString::new());
    let dev = PANEL.with(|p| p.borrow().0.clone());
    bg(
        ui.as_weak(),
        move || -> Result<PathBuf, String> {
            // In the system's own cache (root only, on disk: drivers can be large), fresh each
            // time: nothing planted in /tmp is unpacked into or through.
            let scratch = favor_config::favor_root().join("cache").join("driver-unpack");
            let _ = std::fs::remove_dir_all(&scratch);
            let infs = usb_drivers::find_infs(&path, &scratch)?;
            let (hw, compat) = usb_drivers::device_ids(Path::new(SYS_USB_ROOT), &dev.sys_name);
            // Only the INFs that fit this device (an installer may carry drivers for many).
            let mut fitting: Vec<(u32, PathBuf)> = infs
                .iter()
                .filter_map(|inf| {
                    let dir = inf.parent()?;
                    usb_drivers::candidates(Path::new("/nonexistent"), dir, &hw, &compat)
                        .into_iter()
                        .find(|d| d.inf == *inf)
                        .map(|d| (d.rank, inf.clone()))
                })
                .collect();
            fitting.sort();
            let result = if infs.is_empty() {
                Err(tr("Там не найден Windows-драйвер (.inf).", "No Windows driver (.inf) was found there.", "Там не знайдено Windows-драйвер (.inf)."))
            } else if fitting.is_empty() {
                Err(tr("Ни один из найденных драйверов не подходит к этому устройству.", "None of the drivers there fits this device.", "Жоден зі знайдених драйверів не підходить до цього пристрою."))
            } else {
                let mut first = None;
                let mut last_err = String::new();
                for (_, inf) in fitting {
                    match usb_drivers::install(&inf, &drive_c()) {
                        Ok(oem) => {
                            first.get_or_insert(oem);
                        }
                        Err(e) => last_err = e,
                    }
                }
                first.ok_or(last_err)
            };
            let _ = std::fs::remove_dir_all(&scratch);
            result
        },
        move |ui, result| {
            ui.set_usb_drv_busy(false);
            match result {
                Ok(oem) => {
                    let dev = PANEL.with(|p| p.borrow().0.clone());
                    save_choice(&dev, &oem.to_string_lossy());
                }
                Err(e) => ui.set_usb_drv_message(format!("{}: {e}", tr("Не удалось установить драйвер", "Could not install the driver", "Не вдалося встановити драйвер")).into()),
            }
            panel_refresh(ui);
        },
    );
}

pub fn wire_drivers(ui: &SettingsWindow, model: Rc<VecModel<UsbDeviceItem>>) {
    {
        let weak = ui.as_weak();
        ui.on_usb_open_drivers(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(item) = usize::try_from(idx).ok().and_then(|i| model.row_data(i)) else { return };
            let dev = PanelDevice {
                sys_name: item.sys_name.to_string(),
                vendor_id: item.vendor_id as u16,
                product_id: item.product_id as u16,
                serial: item.serial.to_string(),
            };
            PANEL.with(|p| *p.borrow_mut() = (dev, Vec::new()));
            let title = if item.name.is_empty() { tr("USB-устройство", "USB device", "USB-пристрій") } else { item.name.to_string() };
            ui.set_usb_drv_device(format!("{title} · {}", item.vid_pid).into());
            ui.set_usb_drv_items(ModelRc::new(VecModel::<UsbDriverItem>::default()));
            ui.set_usb_drv_message(SharedString::new());
            ui.set_usb_drv_busy(false);
            ui.set_usb_drv_open(true);
            panel_refresh(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_usb_drv_choose(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let (dev, found) = PANEL.with(|p| p.borrow().clone());
            let inf = if i < 0 {
                String::new()
            } else {
                match found.get(i as usize) {
                    Some(d) => d.inf.to_string_lossy().into_owned(),
                    None => return,
                }
            };
            save_choice(&dev, &inf);
            panel_refresh(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_usb_drv_remove(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let (dev, found) = PANEL.with(|p| p.borrow().clone());
            let Some(d) = found.get(i as usize).filter(|d| d.origin == Origin::FromFile) else { return };
            match usb_drivers::remove(&d.inf) {
                Ok(()) => {
                    let chosen = Settings::load(&favor_config::favor_root())
                        .devices
                        .inf_for(dev.vendor_id, dev.product_id, &dev.serial);
                    if Path::new(&chosen) == d.inf {
                        save_choice(&dev, "");
                    }
                }
                Err(e) => ui.set_usb_drv_message(e.into()),
            }
            panel_refresh(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_usb_drv_install(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_pk_places(ModelRc::new(VecModel::from(crate::vpn::places(&ui))));
            let home = crate::vpn::home();
            let dir = favor_ui::picker::places(&home)
                .into_iter()
                .find(|(k, _)| *k == "downloads")
                .map(|(_, p)| p)
                .filter(|p| p.is_dir())
                .unwrap_or(home);
            ui.set_upk_name(SharedString::new());
            upk_show(&ui, &dir);
            ui.set_usb_picking(true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_upk_go(move |p| {
            if let Some(ui) = weak.upgrade() {
                upk_show(&ui, Path::new(p.as_str()));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_upk_up(move || {
            let Some(ui) = weak.upgrade() else { return };
            let cur = UPK.with(|s| s.borrow().0.clone());
            if let Some(p) = cur.parent() {
                upk_show(&ui, p);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_upk_open(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            match UPK.with(|s| s.borrow().1.get(i as usize).cloned()) {
                Some(e) if e.is_dir => upk_show(&ui, &e.path),
                Some(e) => install_from(&ui, e.path),
                None => {}
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_upk_accept(move || {
            let Some(ui) = weak.upgrade() else { return };
            let i = ui.get_upk_selected();
            let (cur, entries) = UPK.with(|s| s.borrow().clone());
            match entries.get(i.max(0) as usize).filter(|_| i >= 0) {
                Some(e) => install_from(&ui, e.path.clone()),
                // Nothing selected: the folder shown is the driver package.
                None => install_from(&ui, cur),
            }
        });
    }
}
