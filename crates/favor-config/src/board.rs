//! What kind of machine this is: a known board (device tree) and whether it is used by touch.

use std::path::{Path, PathBuf};

/// Lenovo Legion Y700 Gen 5 (TB323FU, board "baldur"). Matched by the board, never by its
/// processor: other devices with the same chip need other settings.
pub fn is_tb323fu() -> bool {
    has_compatible(&std::fs::read("/proc/device-tree/compatible").unwrap_or_default(), &["lenovo,tb323fu", "lenovo,baldur"])
}

/// A Legion Y700 with a pen display built upright and held lying: gen 5, gen 3 (TB321FU, board "kirby").
pub fn is_legion_y700() -> bool {
    is_tb323fu() || has_compatible(&std::fs::read("/proc/device-tree/compatible").unwrap_or_default(), &["lenovo,tb321fu"])
}

/// Its screen is written on with a pen of its maker that is also connected over Bluetooth, for its
/// button and its charge (Lenovo Tab Pen Plus): only there is it looked for and offered.
pub fn has_bluetooth_pen() -> bool {
    is_legion_y700()
}

/// The highest refresh rate at which the pen of the built-in screen is seen. One chip drives the
/// picture and looks for the pen, in the pause between two pictures. On the TB323FU the maker
/// leaves a long pause at 120, 60 and 30 Hz only (330 lines; 50 at 90, 144 and 165 Hz). On the
/// TB321FU the pen is seen at the slow speed of the link, that of 120 and 60 Hz.
pub fn pen_max_hz() -> Option<u32> {
    is_legion_y700().then_some(120)
}

/// `pen_max_hz` when `output` is the built-in screen of a tablet.
pub fn pen_max_hz_of(output: &str) -> Option<u32> {
    if output.starts_with("DSI-") { pen_max_hz() } else { None }
}

/// Where the fingerprint reader is on the built-in screen or at its edge, in shares of the panel as
/// it is built, for the light around the finger.
pub fn reader_spot() -> Option<(f32, f32)> {
    spot_of(&std::fs::read("/proc/device-tree/compatible").unwrap_or_default())
}

fn spot_of(compatible: &[u8]) -> Option<(f32, f32)> {
    // Xiaomi Pad 8 Pro: in the power button, at the upper left. Xiaomi 12: under the screen.
    [("xiaomi,piano", (0.0, 0.1)), ("xiaomi,cupid", (0.5, 0.901))].into_iter().find(|(n, _)| has_compatible(compatible, &[n])).map(|(_, s)| s)
}

fn has_compatible(raw: &[u8], names: &[&str]) -> bool {
    raw.split(|&b| b == 0).any(|e| names.iter().any(|n| n.as_bytes() == e))
}

/// Marketing name of the processor for chips that report none themselves.
pub fn soc_name(root: &Path) -> Option<&'static str> {
    let raw = std::fs::read(root.join("proc/device-tree/compatible")).unwrap_or_default();
    [
        ("qcom,kaanapali", "Qualcomm Snapdragon 8 Elite Gen 5"),
        ("qcom,sm8750", "Qualcomm Snapdragon 8 Elite"),
        ("qcom,sm8650", "Qualcomm Snapdragon 8 Gen 3"),
        ("qcom,sm8450", "Qualcomm Snapdragon 8 Gen 1"),
    ]
    .into_iter()
    .find(|(c, _)| has_compatible(&raw, &[c]))
    .map(|(_, name)| name)
}

/// A touch screen and no keyboard to type on: a tablet, or a 2-in-1 with its keyboard taken off.
pub fn touch_without_keyboard() -> bool {
    touch_only(&std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default())
}

/// What a system without settings begins with: a phone or a tablet in the touch mode. Asked once, so
/// that a keyboard plugged in later does not change the defaults of a running program.
pub fn new_system_is_for_fingers() -> bool {
    static IS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS.get_or_init(touch_without_keyboard)
}

/// The device tree calls it a handset.
pub fn is_phone() -> bool {
    std::fs::read("/proc/device-tree/chassis-type").is_ok_and(|t| t.strip_suffix(b"\0").unwrap_or(&t) == b"handset")
}

pub fn has_touch_screen() -> bool {
    touch_and_keyboard(&std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default()).0
}

/// A mouse or a touchpad: a device that moves the pointer.
pub fn has_mouse() -> bool {
    moves_pointer(&std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default())
}

fn moves_pointer(devices: &str) -> bool {
    let bits = |l: &str, name: &str| {
        l.strip_prefix(name).and_then(|w| u64::from_str_radix(w.split_whitespace().last()?, 16).ok()).unwrap_or(0)
    };
    // REL_X with REL_Y, INPUT_PROP_POINTER
    devices.lines().any(|l| bits(l, "B: REL=") & 3 == 3 || bits(l, "B: PROP=") & 1 != 0)
}

/// Panels that change their rate by themselves, unknown to the kernel's modes: "path rest usual" in
/// a file of the device. Called when the resting clock has settled, and before the screen wakes.
pub fn slow_panel(rests: bool) {
    let Ok(text) = std::fs::read_to_string("/usr/share/favoros/panel-rate") else { return };
    if let [path, rest, usual] = text.split_whitespace().collect::<Vec<_>>()[..] {
        let _ = std::fs::write(path, if rests { rest } else { usual });
    }
}

/// Touchscreens as `/sys/class/input/input*`: a direct device with places of fingers.
fn touchscreens(class: &Path) -> Vec<PathBuf> {
    let word = |p: PathBuf| {
        let text = std::fs::read_to_string(p).unwrap_or_default();
        text.split_whitespace().last().and_then(|w| u64::from_str_radix(w, 16).ok()).unwrap_or(0)
    };
    std::fs::read_dir(class)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        // INPUT_PROP_DIRECT, ABS_MT_POSITION_X
        .filter(|p| p.join("properties").is_file() && word(p.join("properties")) & 2 != 0 && word(p.join("capabilities/abs")) >> 0x35 & 1 != 0)
        .collect()
}

/// A touchscreen that sleeps with its panel; one that can stay awake says so with `power/wakeup`.
fn sleeps_with_panel(input: &Path) -> bool {
    input.join("device/of_node/panel").exists()
}

/// Whether a finger is noticed while the screen is off.
pub fn can_feel_when_dark() -> bool {
    touchscreens(Path::new("/sys/class/input")).iter().any(|t| !sleeps_with_panel(t) || t.join("device/power/wakeup").exists())
}

/// Keeps the touchscreens that would sleep with the panel awake, or lets them sleep.
pub fn feel_when_dark(on: bool) {
    for t in touchscreens(Path::new("/sys/class/input")).iter().filter(|t| sleeps_with_panel(t)) {
        let _ = std::fs::write(t.join("device/power/wakeup"), if on { "enabled" } else { "disabled" });
    }
}

/// The names of input devices that tell of two taps on a dark touchscreen: it notices them by
/// itself and wakes the system with them, while everything else sleeps.
pub fn tap_wakers() -> Vec<String> {
    tap_wakers_in(Path::new("/sys/class/input"))
}

fn tap_wakers_in(class: &Path) -> Vec<String> {
    // KEY_WAKEUP is 143: the third word from the end.
    let wakes = |p: &Path| {
        let text = std::fs::read_to_string(p.join("capabilities/key")).unwrap_or_default();
        text.split_whitespace().rev().nth(2).and_then(|w| u64::from_str_radix(w, 16).ok()).unwrap_or(0) >> 15 & 1 != 0
    };
    touchscreens(class)
        .iter()
        .filter(|t| t.join("device/power/wakeup").exists())
        .flat_map(|t| std::fs::read_dir(t.join("device/input")).into_iter().flatten().flatten())
        .map(|e| e.path())
        .filter(|p| wakes(p))
        .filter_map(|p| Some(std::fs::read_to_string(p.join("name")).ok()?.trim().to_string()))
        .collect()
}

/// There may be someone to tell that the device is picked up; `favor-sensors --can-lift` knows.
pub fn may_notice_lift() -> bool {
    Path::new("/usr/bin/favor-sensors").is_file() && (is_tb323fu() || has_sensor_hub())
}

/// The sensors are behind a processor of their own, and the image knows how to start it.
pub fn has_sensor_hub() -> bool {
    let raw = std::fs::read("/proc/device-tree/compatible").unwrap_or_default();
    sensor_hub_in(Path::new("/usr/share/favoros/sensors"), &raw)
}

fn sensor_hub_in(data: &Path, compatible: &[u8]) -> bool {
    compatible
        .split(|&b| b == 0)
        .filter_map(|n| std::str::from_utf8(n).ok())
        .any(|n| !n.is_empty() && data.join(n).join("hub").is_file())
}

/// The device knows how it is held (an accelerometer) and the program that reads it is there.
pub fn can_rotate() -> bool {
    Path::new("/usr/bin/monitor-sensor").is_file()
        && (is_tb323fu()
            || has_sensor_hub()
            || std::fs::read_dir("/sys/bus/iio/devices")
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.path().join("in_accel_x_raw").exists()))
}

/// The device feels the light around it, and its own screen can be made brighter or darker.
pub fn can_sense_light() -> bool {
    let entries = |dir: &str| std::fs::read_dir(dir).into_iter().flatten().flatten();
    Path::new("/usr/bin/monitor-sensor").is_file()
        && entries("/sys/class/backlight").next().is_some()
        && (is_tb323fu()
            || has_sensor_hub()
            || entries("/sys/bus/iio/devices").any(|e| {
                ["in_illuminance_raw", "in_illuminance_input", "in_intensity_both_raw"]
                    .iter()
                    .any(|f| e.path().join(f).exists())
            }))
}

/// `/proc/bus/input/devices`: one paragraph per device, bitmaps as hexadecimal words, highest first.
fn touch_only(list: &str) -> bool {
    let (touch, keyboard) = touch_and_keyboard(list);
    touch && !keyboard
}

fn touch_and_keyboard(list: &str) -> (bool, bool) {
    let (mut touch, mut keyboard) = (false, false);
    for dev in list.split("\n\n") {
        let bits = |name: &str| -> Vec<u64> {
            dev.lines()
                .find_map(|l| l.strip_prefix("B: ")?.strip_prefix(name)?.strip_prefix('='))
                .map(|v| v.split_whitespace().rev().map(|w| u64::from_str_radix(w, 16).unwrap_or(0)).collect())
                .unwrap_or_default()
        };
        let has = |b: &[u64], n: usize| b.get(n / 64).is_some_and(|w| w >> (n % 64) & 1 == 1);
        const INPUT_PROP_DIRECT: usize = 1;
        const ABS_MT_POSITION_X: usize = 0x35;
        const KEY_Q: usize = 16;
        const KEY_P: usize = 25;
        touch |= has(&bits("PROP"), INPUT_PROP_DIRECT) && has(&bits("ABS"), ABS_MT_POSITION_X);
        let keys = bits("KEY");
        // Volume and power buttons, headsets and receivers' extra nodes have no letter row.
        keyboard |= (KEY_Q..=KEY_P).all(|k| has(&keys, k));
    }
    (touch, keyboard)
}

/// Parts a device may have and whose service found them: `modem`, `nfc`. Programs that are good
/// for nothing without one say so in their entry (`X-FavorOS-Needs`).
pub const FOUND: &str = "/run/favor-has";

pub fn has(part: &str) -> bool {
    !part.contains('/') && Path::new(FOUND).join(part).exists()
}

/// From the service, as root. Not taken back: a part that restarts does not leave the device.
pub fn found(part: &str) {
    if !has(part) {
        let _ = std::fs::create_dir_all(FOUND);
        let _ = std::fs::write(Path::new(FOUND).join(part), "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mouse_among_the_devices() {
        assert!(moves_pointer("N: Name=\"Mouse\"\nB: PROP=0\nB: REL=1943\n"));
        assert!(moves_pointer("N: Name=\"Touchpad\"\nB: PROP=5\n"));
        assert!(!moves_pointer("N: Name=\"Keyboard\"\nB: PROP=0\nB: REL=1040\nN: Name=\"fts\"\nB: PROP=2\n"));
    }

    #[test]
    fn touchscreens_that_sleep_with_the_panel() {
        let dir = std::env::temp_dir().join(format!("favor-touch-{}", std::process::id()));
        for (n, prop, abs) in [("input0", "0", "0"), ("input1", "2", "661800000000003"), ("input2", "2", "3")] {
            let d = dir.join(n);
            std::fs::create_dir_all(d.join("capabilities")).unwrap();
            std::fs::write(d.join("properties"), prop).unwrap();
            std::fs::write(d.join("capabilities/abs"), abs).unwrap();
        }
        let found = touchscreens(&dir);
        assert_eq!(found, [dir.join("input1")]);
        assert!(!sleeps_with_panel(&found[0]));
        std::fs::create_dir_all(dir.join("input1/device/of_node")).unwrap();
        std::fs::write(dir.join("input1/device/of_node/panel"), "").unwrap();
        assert!(sleeps_with_panel(&found[0]));
        // Beside it, as the driver of the TB323FU does: a device with nothing but KEY_WAKEUP.
        for (n, keys) in [("input1", "400 0 0 0 0 0"), ("input7", "8000 0 0")] {
            let d = dir.join("input1/device/input").join(n);
            std::fs::create_dir_all(d.join("capabilities")).unwrap();
            std::fs::write(d.join("capabilities/key"), keys).unwrap();
            std::fs::write(d.join("name"), format!("{n} name\n")).unwrap();
        }
        assert!(tap_wakers_in(&dir).is_empty(), "it cannot wake the system");
        std::fs::create_dir_all(dir.join("input1/device/power")).unwrap();
        std::fs::write(dir.join("input1/device/power/wakeup"), "disabled").unwrap();
        assert_eq!(tap_wakers_in(&dir), ["input7 name"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    const TOUCH: &str = "I: Bus=0018\nN: Name=\"NVT touch\"\nB: PROP=2\nB: EV=b\nB: KEY=400 0 0 0 0 0\nB: ABS=661800000000003\n\n";
    const BUTTONS: &str = "I: Bus=0019\nN: Name=\"gpio-keys\"\nB: PROP=0\nB: EV=3\nB: KEY=1c000000000000 0\n\n";
    const KEYBOARD: &str = "I: Bus=0003\nN: Name=\"USB keyboard\"\nB: PROP=0\nB: EV=120013\nB: KEY=1000000000007 ff800000000007ff febeffdff3cfffff fffffffffffffffe\n\n";
    const TOUCHPAD: &str = "I: Bus=0018\nN: Name=\"Touchpad\"\nB: PROP=5\nB: EV=b\nB: KEY=e520 10000 0 0 0 0\nB: ABS=6e0800000000003\n\n";

    #[test]
    fn tablet_is_touch_without_letters() {
        assert!(touch_only(&format!("{TOUCH}{BUTTONS}")));
        assert!(!touch_only(&format!("{TOUCH}{BUTTONS}{KEYBOARD}")));
        assert!(!touch_only(&format!("{TOUCHPAD}{KEYBOARD}")));
        assert!(!touch_only(&format!("{TOUCHPAD}{BUTTONS}")));
        assert!(!touch_only(""));
    }

    #[test]
    fn board_is_not_its_processor() {
        let n = ["lenovo,tb323fu", "lenovo,baldur"];
        assert!(has_compatible(b"lenovo,baldur\0qcom,kaanapali\0", &n));
        assert!(!has_compatible(b"xiaomi,piano\0qcom,kaanapali\0", &n));
        assert!(!has_compatible(b"", &n));
    }
}
