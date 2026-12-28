//! Settings → Device Link → Phone as camera. What is connected by USB: cameras, and phones that could be one. A phone with Android 14 or
//! later can be an ordinary USB camera, which every program here knows how to use.

use std::fs;
use std::path::Path;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::watched::Watched;
use crate::{CamUi, SettingsWindow};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Seen {
    /// Names of USB cameras, phones among them.
    cameras: Vec<String>,
    /// Phones that are connected but are no camera now.
    phones: Vec<String>,
    /// An iPhone or iPad: it has no such mode.
    apple: bool,
}

fn text(p: &Path) -> String {
    fs::read_to_string(p).map(|t| t.trim().to_string()).unwrap_or_default()
}

/// Looks through `/sys/bus/usb/devices`.
fn look(usb: &Path) -> Seen {
    let mut all: Vec<_> = fs::read_dir(usb).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    all.sort();
    let mut out = Seen::default();
    for dev in all.iter().filter(|n| !n.contains(':')) {
        let (mut camera, mut files) = (false, false);
        for i in all.iter().filter(|n| n.split_once(':').is_some_and(|(d, _)| d == dev)) {
            let at = usb.join(i);
            let kind = text(&at.join("bInterfaceClass"));
            camera |= kind == "0e";
            // Phones offer their files as a "still image" device or under the name MTP.
            files |= kind == "06" || text(&at.join("interface")).to_uppercase().contains("MTP");
        }
        let at = usb.join(dev);
        let apple = text(&at.join("idVendor")).eq_ignore_ascii_case("05ac");
        let product = text(&at.join("product"));
        let maker = text(&at.join("manufacturer"));
        let name = match (product.is_empty(), maker.is_empty() || product.to_lowercase().contains(&maker.to_lowercase())) {
            (true, _) if maker.is_empty() => format!("USB {}:{}", text(&at.join("idVendor")), text(&at.join("idProduct"))),
            (true, _) => maker,
            (false, true) => product,
            (false, false) => format!("{maker} {product}"),
        };
        if camera {
            out.cameras.push(name);
        } else if files && apple {
            out.apple = true;
        } else if files {
            out.phones.push(name);
        }
    }
    out
}

fn show(ui: &SettingsWindow, s: &Seen, blocked: bool) {
    let page = ui.global::<CamUi>();
    page.set_cameras(ModelRc::new(VecModel::from(s.cameras.iter().map(SharedString::from).collect::<Vec<_>>())));
    page.set_phone(s.phones.first().map(SharedString::from).unwrap_or_default());
    page.set_apple(s.apple);
    page.set_blocked(blocked);
}

pub fn shown(ui: &SettingsWindow, page: i32) {
    static PAGE: Watched = Watched::new();
    let weak = ui.as_weak();
    let mut before = None;
    PAGE.shown(page == 27, move || {
        let now = look(Path::new("/sys/bus/usb/devices"));
        if before.as_ref() != Some(&now) {
            before = Some(now.clone());
            if weak.upgrade_in_event_loop(move |ui| show(&ui, &now, ui.get_privacy_camera_off())).is_err() {
                return false;
            }
        }
        std::thread::sleep(Duration::from_secs(1));
        true
    });
    ui.global::<CamUi>().set_blocked(ui.get_privacy_camera_off());
}

pub fn demo_data(ui: &SettingsWindow) {
    show(ui, &Seen { cameras: vec!["Google Pixel 8".into()], ..Default::default() }, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(root: &Path, name: &str, files: &[(&str, &str)]) {
        let d = root.join(name);
        fs::create_dir_all(&d).unwrap();
        files.iter().for_each(|(f, t)| fs::write(d.join(f), format!("{t}\n")).unwrap());
    }

    #[test]
    fn a_phone_before_and_after_it_is_a_camera() {
        let t = tempfile::tempdir().unwrap();
        device(t.path(), "1-2", &[("idVendor", "18d1"), ("product", "Pixel 8"), ("manufacturer", "Google")]);
        device(t.path(), "1-2:1.0", &[("bInterfaceClass", "06"), ("interface", "MTP")]);
        device(t.path(), "1-3", &[("idVendor", "046d"), ("product", "Logitech C920"), ("manufacturer", "Logitech")]);
        device(t.path(), "1-3:1.0", &[("bInterfaceClass", "0e")]);
        device(t.path(), "1-3:1.1", &[("bInterfaceClass", "0e")]);
        // A keyboard, and a hub whose number begins like that of the phone.
        device(t.path(), "1-21", &[("product", "Keyboard")]);
        device(t.path(), "1-21:1.0", &[("bInterfaceClass", "03")]);
        assert_eq!(look(t.path()), Seen { cameras: vec!["Logitech C920".into()], phones: vec!["Google Pixel 8".into()], apple: false });
        device(t.path(), "1-2:1.0", &[("bInterfaceClass", "0e"), ("interface", "UVC")]);
        assert_eq!(look(t.path()).cameras, vec!["Google Pixel 8".to_string(), "Logitech C920".into()]);
        assert!(look(t.path()).phones.is_empty());
    }

    #[test]
    fn an_iphone_and_a_nameless_camera() {
        let t = tempfile::tempdir().unwrap();
        device(t.path(), "3-1", &[("idVendor", "05ac"), ("product", "iPhone")]);
        device(t.path(), "3-1:1.0", &[("bInterfaceClass", "06")]);
        device(t.path(), "3-2", &[("idVendor", "1234"), ("idProduct", "0001")]);
        device(t.path(), "3-2:1.0", &[("bInterfaceClass", "0e")]);
        assert_eq!(look(t.path()), Seen { cameras: vec!["USB 1234:0001".into()], phones: vec![], apple: true });
        assert_eq!(look(Path::new("/nonexistent")), Seen::default());
    }
}
