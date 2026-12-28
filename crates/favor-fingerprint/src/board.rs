//! The devices with a reader behind the secure world.

/// The place of a reader under the screen, in points of the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    /// Width and height of the panel.
    pub panel: (i32, i32),
    pub x: i32,
    pub y: i32,
    /// How far from it a touch is still on the reader, each way.
    pub reach: u32,
    /// Name of the touch screen.
    pub touch: &'static str,
}

/// How the reader is wired and which application talks to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    /// `compatible` of the device tree.
    pub compatible: &'static str,
    /// Name people see.
    pub reader: &'static str,
    pub app: &'static str,
    /// Whether the application is told that its caller has 64 bits. It answers with an error to
    /// the wrong one.
    pub wide: bool,
    /// The library on the factory partition `odm` with the tables for the application
    /// ([`crate::models`]), if it needs any.
    pub models: Option<&'static str>,
    /// Folder of `persist` with the factory calibration, if the application reads it from files.
    pub calibration: Option<&'static str>,
    /// Platform device of the supply switch (`regulator-output`), if the supply is not always on.
    pub supply: Option<&'static str>,
    /// Label of the GPIO controller, and the lines on it.
    pub gpio: &'static str,
    pub reset: u32,
    pub interrupt: u32,
    /// Where it is under the screen ([`crate::screen`]). None: in the power button ([`crate::side`]).
    pub spot: Option<Spot>,
    /// Whether people are offered to add a finger: not before all steps up to the first write were
    /// seen to work on such a device.
    pub tried: bool,
}

/// One entry per device. A device with another kind of reader brings its own
/// [`crate::sensor::Sensor`].
pub const BOARDS: &[Board] = &[
    Board {
        compatible: "xiaomi,piano",
        reader: "Goodix fingerprint reader",
        app: "gfpia",
        wide: true,
        models: Some("lib64/libgf_hal.so"),
        calibration: None,
        supply: Some("fingerprint-supply"),
        gpio: "f100000.pinctrl",
        reset: 73,
        interrupt: 85,
        spot: None,
        tried: true,
    },
    Board {
        compatible: "xiaomi,cupid",
        reader: "Goodix fingerprint reader",
        app: "gfcupid",
        wide: false,
        models: None,
        calibration: Some("goodix"),
        supply: None,
        gpio: "f100000.pinctrl",
        reset: 41,
        interrupt: 40,
        spot: Some(Spot { panel: (1080, 2400), x: 540, y: 2163, reach: 107, touch: "fts" }),
        tried: true,
    },
];

/// Devices whose key application takes requests by the older call of the kernel only
/// ([`crate::qsee`]): SM8450 and before.
const OLDER_CALL: &[&str] = &["xiaomi,cupid"];

fn is_one_of(compatible: &[u8], devices: &[&str]) -> bool {
    compatible.split(|b| *b == 0).any(|n| devices.iter().any(|d| d.as_bytes() == n))
}

/// Whether this is one of them.
pub fn older_call() -> bool {
    std::fs::read("/proc/device-tree/compatible").is_ok_and(|c| is_one_of(&c, OLDER_CALL))
}

fn find(compatible: &[u8]) -> Option<&'static Board> {
    let names = || compatible.split(|b| *b == 0);
    BOARDS.iter().find(|b| names().any(|n| n == b.compatible.as_bytes()))
}

/// This device, if it has such a reader.
pub fn this() -> Option<&'static Board> {
    find(&std::fs::read("/proc/device-tree/compatible").ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn by_device_tree() {
        assert_eq!(find(b"xiaomi,piano\0qcom,sm8750\0").unwrap().app, "gfpia");
        assert_eq!(find(b"xiaomi,cupid\0qcom,sm8450\0").unwrap().app, "gfcupid");
        assert_eq!(find(b"xiaomi,piano2\0qcom,sm8750\0"), None);
        assert_eq!(find(b"").map(|b| b.app), None);
        assert!(is_one_of(b"xiaomi,cupid\0qcom,sm8450\0", OLDER_CALL));
        assert!(!is_one_of(b"xiaomi,piano\0qcom,sm8750\0", OLDER_CALL));
    }
}
