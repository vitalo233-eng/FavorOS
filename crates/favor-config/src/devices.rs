//! Devices an Android program can be shown instead of this computer: games open their settings by
//! the name of the phone, its processor and its video card, and know no PC.
//!
//! Only names change. Android's build fingerprint stays ours, and Google's own programs are never
//! told another name.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// The device picked for this launch, for `favor-droid run`.
pub const ENV_CHOICE: &str = "FAVOR_DEVICE";
/// Before the id where menus pass one string per launch (a video card otherwise).
pub const CHOICE_PREFIX: &str = "device:";
/// The number of processor cores picked for this launch, for `favor-droid run`; 0: all.
pub const ENV_CORES: &str = "FAVOR_CORES";
/// Before that number in menus.
pub const CORES_PREFIX: &str = "cores:";

/// Games get [`DEFAULT_FOR_GAMES`], other programs this computer.
pub const AUTO: &str = "auto";
/// The names of this computer, with its real video card.
pub const REAL: &str = "real";
pub const DEFAULT_FOR_GAMES: &str = "snapdragon-8-elite-gen-5";

/// Names of a device. An empty one stays that of this computer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    /// For people: in menus and Settings.
    pub name: String,
    pub maker: String,
    pub brand: String,
    pub model: String,
    pub code: String,
    pub soc_maker: String,
    pub soc: String,
    pub platform: String,
    pub gpu_maker: String,
    pub gpu: String,
}

/// A device and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub device: Device,
    /// Made by the user: can be changed and removed.
    pub own: bool,
}

/// id, name, processor, platform, video card.
const CHIPS: &[(&str, &str, &str, &str, &str)] = &[
    ("snapdragon-8-elite-extreme-gen-6", "Snapdragon 8 Elite Extreme Gen 6", "SM8975", "sm8975", "850"),
    ("snapdragon-8-elite-gen-6", "Snapdragon 8 Elite Gen 6", "SM8950", "sm8950", "845"),
    ("snapdragon-8-elite-gen-5", "Snapdragon 8 Elite Gen 5", "SM8850", "canoe", "840"),
    ("snapdragon-8-gen-5", "Snapdragon 8 Gen 5", "SM8845", "sm8845", "829"),
    ("snapdragon-8-elite", "Snapdragon 8 Elite", "SM8750", "sun", "830"),
    ("snapdragon-8s-gen-4", "Snapdragon 8s Gen 4", "SM8735", "sm8735", "825"),
    ("snapdragon-8-gen-3", "Snapdragon 8 Gen 3", "SM8650", "pineapple", "750"),
    ("snapdragon-8s-gen-3", "Snapdragon 8s Gen 3", "SM8635", "sm8635", "735"),
    ("snapdragon-8-gen-2", "Snapdragon 8 Gen 2", "SM8550", "kalama", "740"),
    ("snapdragon-8-plus-gen-1", "Snapdragon 8+ Gen 1", "SM8475", "sm8475", "730"),
    ("snapdragon-8-gen-1", "Snapdragon 8 Gen 1", "SM8450", "taro", "730"),
];

/// id, name, maker, model, code, chip.
const PHONES: &[(&str, &str, &str, &str, &str, &str)] = &[
    ("galaxy-s25-ultra", "Galaxy S25 Ultra", "samsung", "SM-S938B", "pa3q", "snapdragon-8-elite"),
    ("galaxy-s24-ultra", "Galaxy S24 Ultra", "samsung", "SM-S928B", "e3q", "snapdragon-8-gen-3"),
    ("galaxy-s23-ultra", "Galaxy S23 Ultra", "samsung", "SM-S918B", "dm3q", "snapdragon-8-gen-2"),
    ("galaxy-tab-s9-ultra", "Galaxy Tab S9 Ultra", "samsung", "SM-X910", "gts9u", "snapdragon-8-gen-2"),
    ("xiaomi-15", "Xiaomi 15", "Xiaomi", "24129PN74G", "dada", "snapdragon-8-elite"),
];

fn chip(id: &str) -> Option<Device> {
    let (_, name, soc, platform, gpu) = CHIPS.iter().find(|c| c.0 == id)?;
    Some(Device {
        name: name.to_string(),
        soc_maker: "QTI".into(),
        soc: soc.to_string(),
        platform: platform.to_string(),
        gpu_maker: "Qualcomm".into(),
        gpu: format!("Adreno (TM) {gpu}"),
        ..Default::default()
    })
}

/// Processors with their video cards from the newest to the oldest, then phones.
pub fn known() -> Vec<Entry> {
    let chips = CHIPS.iter().filter_map(|c| Some((c.0, chip(c.0)?)));
    let phones = PHONES.iter().filter_map(|(id, name, maker, model, code, of)| {
        let device = Device {
            name: name.to_string(),
            maker: maker.to_string(),
            brand: maker.to_string(),
            model: model.to_string(),
            code: code.to_string(),
            ..chip(of)?
        };
        Some((*id, device))
    });
    chips.chain(phones).map(|(id, device)| Entry { id: id.to_string(), device, own: false }).collect()
}

/// The longest value Android keeps under a name.
const LONGEST: usize = 91;

impl Device {
    /// One the user wrote: without what Android cannot keep, the makers filled in by the names.
    pub fn tidy(mut self) -> Device {
        let fields = [
            &mut self.name, &mut self.maker, &mut self.brand, &mut self.model, &mut self.code,
            &mut self.soc_maker, &mut self.soc, &mut self.platform, &mut self.gpu_maker, &mut self.gpu,
        ];
        for field in fields {
            let clean: String = field.chars().filter(|c| !c.is_control()).collect();
            let mut end = clean.trim().len().min(LONGEST / 2);
            while !clean.trim().is_char_boundary(end) {
                end -= 1;
            }
            *field = clean.trim()[..end].trim_end().to_string();
        }
        self.gpu_maker = self.gpu_maker.replace(',', " ");
        let starts = |text: &str, list: &[(&str, &str)]| {
            let text = text.to_lowercase();
            list.iter().find(|(p, _)| text.starts_with(p)).map(|(_, maker)| maker.to_string()).unwrap_or_default()
        };
        self.gpu_maker = match self.gpu.is_empty() {
            true => String::new(),
            false => Some(starts(&self.gpu, &[("adreno", "Qualcomm"), ("mali", "ARM"), ("immortalis", "ARM"), ("powervr", "Imagination Technologies")]))
                .filter(|m| !m.is_empty())
                .or(Some(self.gpu_maker).filter(|m| !m.is_empty()))
                .unwrap_or_else(|| "Qualcomm".into()),
        };
        if self.soc.is_empty() {
            self.soc_maker = String::new();
            self.platform = String::new();
        } else {
            let maker = starts(&self.soc, &[("sm", "QTI"), ("mt", "Mediatek"), ("tensor", "Google"), ("s5e", "Samsung")]);
            if !maker.is_empty() {
                self.soc_maker = maker;
            }
            let chip = CHIPS.iter().find(|c| c.2.eq_ignore_ascii_case(&self.soc));
            self.platform = chip.map_or_else(|| self.soc.to_lowercase().replace(' ', ""), |c| c.3.to_string());
        }
        if self.model.is_empty() {
            self.maker = String::new();
        }
        self.brand = self.maker.clone();
        if self.maker.is_empty() || !PHONES.iter().any(|p| p.3 == self.model && p.4 == self.code) {
            self.code = PHONES.iter().find(|p| p.3 == self.model).map(|p| p.4.to_string()).unwrap_or_default();
        }
        if self.name.is_empty() {
            self.name = [&self.model, &self.soc, &self.gpu].into_iter().find(|v| !v.is_empty()).cloned().unwrap_or_default();
        }
        self
    }

    /// Android's own properties with these names.
    pub fn properties(&self) -> [(&'static str, &str); 9] {
        [
            ("ro.product.model", &self.model),
            ("ro.product.brand", &self.brand),
            ("ro.product.manufacturer", &self.maker),
            ("ro.product.device", &self.code),
            ("ro.product.name", &self.code),
            ("ro.soc.manufacturer", &self.soc_maker),
            ("ro.soc.model", &self.soc),
            ("ro.board.platform", &self.platform),
            ("ro.chipname", &self.soc),
        ]
    }

    /// "SM-S928B · SM8650 · Adreno (TM) 750"
    pub fn details(&self) -> String {
        [&self.model, &self.soc, &self.gpu].into_iter().filter(|v| !v.is_empty()).cloned().collect::<Vec<_>>().join(" · ")
    }
}

/// Programs that must know this computer: they answer for it to Google.
pub fn offered_for(package: &str) -> bool {
    !(package == "com.android.vending" || package == "com.google.android.gms" || package == "com.google.android.gsf")
}

/// The Android program behind a menu entry or a window (`favordroid-<package>[.desktop]`, or a path
/// to such an entry), if it can be shown another device.
pub fn package_of(key: &str) -> Option<&str> {
    let name = key.rsplit('/').next()?;
    let package = name.strip_suffix(".desktop").unwrap_or(name).strip_prefix("favordroid-")?;
    (!package.is_empty() && offered_for(package)).then_some(package)
}

/// What the user chose, from the settings of their Android.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct Choices {
    /// For games without a choice of their own.
    pub game_device: String,
    pub devices: BTreeMap<String, Device>,
    pub apps: BTreeMap<String, AppChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct AppChoice {
    pub name: String,
    pub game: bool,
    pub device: String,
    /// Processor cores the program sees; 0: all.
    pub cores: u32,
}

/// Processor cores of this computer.
pub fn computer_cores() -> u32 {
    let online = std::fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default();
    match count_cores(&online) {
        0 => std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
        n => n,
    }
}

/// "0-7,16" is 9.
fn count_cores(list: &str) -> u32 {
    let range = |r: &str| {
        let (from, to) = r.split_once('-').unwrap_or((r, r));
        Some((to.parse::<u32>().ok()?.checked_sub(from.parse().ok()?)?) + 1)
    };
    list.trim().split(',').filter_map(range).sum()
}

/// Numbers of cores worth offering, as processors have them.
const CORE_COUNTS: &[u32] = &[128, 96, 64, 48, 32, 24, 16, 12, 10, 8, 6, 4, 2, 1];

impl Choices {
    /// Those of the person at the screen.
    pub fn load(root: &Path) -> Choices {
        let login = crate::users::session_login(root).unwrap_or_else(|| crate::users::primary_login(root));
        std::fs::read_to_string(root.join("android/users").join(login).join("config.toml"))
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// The user's own devices first.
    pub fn all(&self) -> Vec<Entry> {
        let own = self.devices.iter().map(|(id, d)| Entry { id: id.clone(), device: d.clone(), own: true });
        own.chain(known()).collect()
    }

    pub fn exists(&self, id: &str) -> bool {
        id == REAL || self.devices.contains_key(id) || known().iter().any(|e| e.id == id)
    }

    /// What games get without a choice of their own.
    pub fn for_games(&self) -> &str {
        let id = self.game_device.as_str();
        // An ARM computer has names of its own.
        match self.exists(id) {
            true => id,
            false if cfg!(target_arch = "x86_64") => DEFAULT_FOR_GAMES,
            false => REAL,
        }
    }

    /// The choice for a program: [`AUTO`], [`REAL`] or a device.
    pub fn chosen(&self, package: &str) -> &str {
        self.apps.get(package).map(|a| a.device.as_str()).filter(|id| self.exists(id)).unwrap_or(AUTO)
    }

    /// Rows of a menu for a program: id, name (empty for [`AUTO`] and [`REAL`]), whether it is the
    /// chosen one. Of the user's own devices only the first: a menu does not scroll.
    pub fn rows(&self, package: &str) -> Vec<(String, String, bool)> {
        let chosen = self.chosen(package);
        let mut own = 0;
        let listed = self.all().into_iter().filter(|e| {
            own += e.own as usize;
            !e.own || own <= 6 || e.id == chosen
        });
        let fixed = [AUTO, REAL].map(|id| (id.to_string(), String::new()));
        let all = fixed.into_iter().chain(listed.map(|e| (e.id, e.device.name)));
        all.map(|(id, name)| (id == chosen, id, name)).map(|(now, id, name)| (id, name, now)).collect()
    }

    /// How many of the computer's `total` cores a program sees; 0: all of them.
    pub fn cores_of(&self, package: &str, total: u32) -> u32 {
        let cores = self.apps.get(package).map_or(0, |a| a.cores);
        if offered_for(package) && cores < total { cores } else { 0 }
    }

    /// Rows of a menu for a program: the number of cores (0: all) and whether it is the chosen one.
    /// Empty where there is nothing to choose.
    pub fn core_rows(&self, package: &str, total: u32) -> Vec<(u32, bool)> {
        let chosen = self.cores_of(package, total);
        let mut counts: Vec<u32> = CORE_COUNTS.iter().copied().filter(|n| *n < total).collect();
        if counts.is_empty() {
            return vec![];
        }
        if chosen > 0 && !counts.contains(&chosen) {
            counts.push(chosen);
            counts.sort_unstable_by(|a, b| b.cmp(a));
        }
        std::iter::once(0).chain(counts).map(|n| (n, n == chosen)).collect()
    }

    /// The device a program is shown; `None`: this computer.
    pub fn device_of(&self, package: &str) -> Option<Device> {
        if !offered_for(package) {
            return None;
        }
        let id = match self.chosen(package) {
            AUTO if self.apps.get(package).is_some_and(|a| a.game) => self.for_games(),
            AUTO => REAL,
            id => id,
        };
        self.all().into_iter().find(|e| e.id == id).map(|e| e.device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(text: &str) -> Choices {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn the_list_is_whole() {
        let all = known();
        assert_eq!(all.len(), CHIPS.len() + PHONES.len());
        assert!(all.iter().any(|e| e.id == DEFAULT_FOR_GAMES && e.device.soc == "SM8850" && e.device.gpu == "Adreno (TM) 840"));
        let s24 = all.iter().find(|e| e.id == "galaxy-s24-ultra").unwrap();
        assert_eq!(s24.device.details(), "SM-S928B · SM8650 · Adreno (TM) 750");
        let mut ids: Vec<_> = all.iter().map(|e| &e.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
    }

    #[test]
    fn a_choice_wins_over_automatic() {
        let c = choices("[apps.\"a.game\"]\ngame = true\n[apps.\"a.real\"]\ngame = true\ndevice = \"real\"\n[apps.\"a.phone\"]\ndevice = \"galaxy-s24-ultra\"\n[apps.\"a.lost\"]\ndevice = \"own-9\"\n[apps.\"com.android.vending\"]\ndevice = \"galaxy-s24-ultra\"\n");
        #[cfg(target_arch = "x86_64")]
        assert_eq!(c.device_of("a.game").unwrap().soc, "SM8850");
        assert_eq!(c.device_of("a.real"), None);
        assert_eq!(c.device_of("a.phone").unwrap().model, "SM-S928B");
        assert_eq!(c.device_of("a.lost"), None);
        assert_eq!(c.device_of("a.unknown"), None);
        assert_eq!(c.device_of("com.android.vending"), None);
    }

    #[test]
    fn cores() {
        assert_eq!([count_cores("0-31\n"), count_cores("0-7,16,18-19"), count_cores("0"), count_cores("")], [32, 11, 1, 0]);
        let c = choices("[apps.\"a.few\"]\ncores = 8\n[apps.\"a.odd\"]\ncores = 5\n[apps.\"com.android.vending\"]\ncores = 8\n");
        assert_eq!([c.cores_of("a.few", 32), c.cores_of("a.few", 8), c.cores_of("a.none", 32), c.cores_of("com.android.vending", 32)], [8, 0, 0, 0]);
        let chosen = |package: &str, total| c.core_rows(package, total).into_iter().filter(|r| r.1).map(|r| r.0).collect::<Vec<_>>();
        assert_eq!(chosen("a.few", 32), [8]);
        assert_eq!(chosen("a.few", 4), [0]);
        assert_eq!(c.core_rows("a.odd", 8).iter().map(|r| r.0).collect::<Vec<_>>(), [0, 6, 5, 4, 2, 1]);
        assert!(c.core_rows("a.few", 1).is_empty());
    }

    #[test]
    fn menus() {
        assert_eq!(package_of("favordroid-a.game.desktop"), Some("a.game"));
        assert_eq!(package_of("/home/u/Desktop/favordroid-a.game.desktop"), Some("a.game"));
        assert_eq!(package_of("favordroid-com.android.vending"), None);
        assert_eq!(package_of("org.gnome.Calculator.desktop"), None);
        let rows = choices("[apps.\"a.game\"]\ndevice = \"real\"\n").rows("a.game");
        assert_eq!(rows.iter().filter(|r| r.2).map(|r| r.0.as_str()).collect::<Vec<_>>(), [REAL]);
    }

    #[test]
    fn games_follow_their_setting() {
        let c = choices("game_device = \"own-1\"\n[devices.own-1]\nname = \"Mine\"\ngpu = \"Mali-G720\"\n[apps.\"a.game\"]\ngame = true\n");
        assert_eq!(c.device_of("a.game").unwrap().name, "Mine");
        assert!(c.all()[0].own);
    }

    #[test]
    fn what_the_user_wrote_is_made_whole() {
        let d = Device { name: " My\nphone ".into(), model: "X1".into(), maker: "Acme".into(), soc: "SM8650".into(), gpu: "Mali-G720".into(), ..Default::default() }.tidy();
        assert_eq!((d.name.as_str(), d.brand.as_str(), d.soc_maker.as_str(), d.platform.as_str(), d.gpu_maker.as_str()), ("Myphone", "Acme", "QTI", "pineapple", "ARM"));
        let real_card = Device { name: "n".into(), soc: "MT6991".into(), ..Default::default() }.tidy();
        assert_eq!((real_card.gpu_maker.as_str(), real_card.soc_maker.as_str()), ("", "Mediatek"));
        let long = Device { model: "я".repeat(200), maker: "m".into(), ..Default::default() }.tidy();
        assert!(long.model.len() <= LONGEST);
    }
}
