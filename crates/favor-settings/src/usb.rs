//! Settings → USB devices: live list of connected USB devices from sysfs and per-device
//! Linux / Windows driver selection persisted in `favor.toml [devices]`.

use crate::{SettingsWindow, UsbDeviceItem};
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
        }
    }
}

fn collect_devices() -> Vec<DeviceSnapshot> {
    let root = favor_config::favor_root();
    let settings = Settings::load(&root);
    let inf_dir = root.join("drive_c/windows/inf");
    let devices = usb::list_devices(Path::new(SYS_USB_ROOT));

    devices
        .into_iter()
        .map(|dev| {
            let has_windows_driver =
                !usb::windows_driver_infs(&inf_dir, dev.vendor_id, dev.product_id).is_empty();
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
        },
    ])));
}
