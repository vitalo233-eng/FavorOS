//! The processor: what it is and what it does now, read from `/proc` and `/sys` (Intel, AMD and
//! ARM). What a processor does not tell is `None` and is not shown.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Vendor {
    Intel,
    Amd,
    #[default]
    Other,
}

/// What a group of cores is made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// All cores are alike.
    Same,
    /// The one or two strongest cores of a phone's processor.
    Prime,
    Performance,
    Efficient,
    /// Intel's cores outside the ring, for a resting computer.
    LowPower,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Core {
    /// Counted from 1 over the whole processor.
    pub number: u32,
    /// Its threads, by the kernel's numbers.
    pub cpus: Vec<u32>,
    pub package: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub kind: Kind,
    /// The design of the core, where the processor tells it (`Cortex-A510`).
    pub design: Option<&'static str>,
    pub cores: Vec<Core>,
}

impl Group {
    pub fn cpus(&self) -> impl Iterator<Item = u32> + '_ {
        self.cores.iter().flat_map(|c| c.cpus.iter().copied())
    }
}

/// Cores that take one frequency together (a policy of the kernel's cpufreq). kHz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// The first of its cores.
    pub id: u32,
    pub dir: PathBuf,
    pub cpus: Vec<u32>,
    /// What the hardware can do.
    pub lowest: u32,
    pub highest: u32,
    /// How low the driver goes by itself: amd-pstate stops where less speed saves nothing more.
    pub usual_min: u32,
    pub base: Option<u32>,
    /// The only frequencies it takes, rising; empty: any between the two.
    pub steps: Vec<u32>,
    /// The limits in force now.
    pub min: u32,
    pub max: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    pub level: u8,
    /// All parts of this level together, in bytes.
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cpu {
    pub name: String,
    pub vendor: Vendor,
    pub codename: Option<&'static str>,
    pub process: Option<&'static str>,
    pub sockets: usize,
    /// Strongest first.
    pub groups: Vec<Group>,
    pub offline: Vec<u32>,
    pub caches: Vec<Cache>,
    pub features: Vec<&'static str>,
    pub microcode: Option<String>,
    pub driver: Option<String>,
}

impl Cpu {
    pub fn cores(&self) -> impl Iterator<Item = &Core> {
        self.groups.iter().flat_map(|g| g.cores.iter())
    }
    pub fn threads(&self) -> usize {
        self.cores().map(|c| c.cpus.len()).sum()
    }
}

/// `/`, or a made-up tree in tests.
#[derive(Debug, Clone)]
pub struct Root(pub PathBuf);

impl Default for Root {
    fn default() -> Self {
        Self("/".into())
    }
}

/// `0-3,8` → 0, 1, 2, 3, 8.
pub fn parse_list(text: &str) -> Vec<u32> {
    let mut out = BTreeSet::new();
    for part in text.trim().split([',', ' ']).filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        if let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>()) {
            // A broken file must not fill the memory.
            out.extend(a..=b.min(a.saturating_add(8191)));
        }
    }
    out.into_iter().collect()
}

fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim();
    let (n, k) = match t.as_bytes().last()? {
        b'K' => (&t[..t.len() - 1], 1024),
        b'M' => (&t[..t.len() - 1], 1024 * 1024),
        _ => (t, 1),
    };
    n.parse::<u64>().ok().map(|n| n * k)
}

impl Root {
    pub fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
    pub fn cpu_dir(&self) -> PathBuf {
        self.at("sys/devices/system/cpu")
    }
    fn dirs(&self, rel: &str) -> Vec<(String, PathBuf)> {
        let mut v: Vec<_> = fs::read_dir(self.at(rel)).into_iter().flatten().flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect();
        v.sort_by_key(|(n, _)| (n.trim_end_matches(|c: char| c.is_ascii_digit()).to_string(), trailing(n)));
        v
    }

    /// The policies of cpufreq by their first core.
    pub fn policies(&self) -> Vec<Policy> {
        let mut out: Vec<Policy> = self
            .dirs("sys/devices/system/cpu/cpufreq")
            .into_iter()
            .filter(|(n, _)| n.starts_with("policy"))
            .filter_map(|(_, dir)| {
                let cpus = parse_list(&word(&dir.join("related_cpus"))?);
                let (lowest, highest) = (num(&dir.join("cpuinfo_min_freq"))?, num(&dir.join("cpuinfo_max_freq"))?);
                if highest == 0 || lowest > highest {
                    return None;
                }
                let mut steps: Vec<u32> = ["scaling_available_frequencies", "scaling_boost_frequencies"]
                    .iter()
                    .filter_map(|f| word(&dir.join(f)))
                    .flat_map(|t| t.split_whitespace().filter_map(|w| w.parse().ok()).collect::<Vec<u32>>())
                    .filter(|f| (lowest..=highest).contains(f))
                    .collect();
                steps.sort_unstable();
                steps.dedup();
                let now = |f: &str, none: u32| num::<u32>(&dir.join(f)).unwrap_or(none).clamp(lowest, highest);
                Some(Policy {
                    id: *cpus.first()?,
                    lowest,
                    highest,
                    usual_min: num(&dir.join("amd_pstate_lowest_nonlinear_freq")).filter(|b| (lowest..=highest).contains(b)).unwrap_or(lowest),
                    base: num(&dir.join("base_frequency")).filter(|b| (lowest..=highest).contains(b)),
                    steps,
                    min: now("scaling_min_freq", lowest),
                    max: now("scaling_max_freq", highest),
                    cpus,
                    dir,
                })
            })
            .collect();
        out.sort_by_key(|p| p.id);
        out
    }

    pub fn cpu(&self) -> Cpu {
        let info = fs::read_to_string(self.at("proc/cpuinfo")).unwrap_or_default();
        let blocks = blocks(&info);
        let first = |k: &str| blocks.iter().find_map(|b| b.get(k).copied()).filter(|v| !v.is_empty());
        let vendor = match first("vendor_id") {
            Some("GenuineIntel") => Vendor::Intel,
            Some("AuthenticAMD" | "HygonGenuine") => Vendor::Amd,
            _ => Vendor::Other,
        };
        let n = |k: &str| first(k).and_then(|v| v.parse::<u32>().ok());
        let soc = soc(&fs::read(self.at("proc/device-tree/compatible")).unwrap_or_default());
        let (codename, process) = match (n("cpu family"), n("model")) {
            (Some(f), Some(m)) => x86_make(vendor, f, m),
            _ => (soc.map(|s| s.1), soc.map(|s| s.2)),
        };
        let name = first("model name").map(tidy_name).or_else(|| soc.map(|s| s.0.to_string())).or_else(|| {
            let model = fs::read(self.at("proc/device-tree/model")).ok()?;
            let model = String::from_utf8_lossy(&model).trim_matches('\0').trim().to_string();
            (!model.is_empty()).then_some(model)
        });

        let online = {
            let l = word(&self.cpu_dir().join("online")).map(|t| parse_list(&t)).unwrap_or_default();
            if l.is_empty() { blocks.iter().filter_map(|b| b.get("processor")?.parse().ok()).collect() } else { l }
        };
        let offline = word(&self.cpu_dir().join("present")).map(|t| parse_list(&t)).unwrap_or_default().into_iter().filter(|c| !online.contains(c)).collect();
        let groups = self.groups(&online, &blocks);
        let sockets = groups.iter().flat_map(|g| g.cores.iter().map(|c| c.package)).collect::<HashSet<_>>().len().max(1);
        Cpu {
            name: name.unwrap_or_default(),
            vendor,
            codename,
            process,
            sockets,
            offline,
            caches: self.caches(&online),
            features: features(first("flags").or_else(|| first("Features")).unwrap_or_default()),
            microcode: first("microcode").map(Into::into),
            driver: self.policies().first().and_then(|p| word(&p.dir.join("scaling_driver"))),
            groups,
        }
    }

    fn groups(&self, online: &[u32], blocks: &[HashMap<&str, &str>]) -> Vec<Group> {
        // Threads of one core together, in the kernel's order.
        let mut cores: Vec<Core> = Vec::new();
        let mut seen = HashSet::new();
        for &c in online {
            if !seen.insert(c) {
                continue;
            }
            let topo = self.cpu_dir().join(format!("cpu{c}/topology"));
            let mut cpus: Vec<u32> = word(&topo.join("thread_siblings_list")).map(|t| parse_list(&t)).unwrap_or_default();
            cpus.retain(|s| online.contains(s) && (*s == c || seen.insert(*s)));
            if !cpus.contains(&c) {
                cpus.insert(0, c);
            }
            // -1 where the board does not say.
            let package = num::<i64>(&topo.join("physical_package_id")).unwrap_or(0).max(0) as u32;
            cores.push(Core { number: cores.len() as u32 + 1, cpus, package });
        }
        let top: HashMap<u32, u32> = self.policies().iter().flat_map(|p| p.cpus.iter().map(|c| (*c, p.highest)).collect::<Vec<_>>()).collect();
        let of = |c: &Core| c.cpus.first().copied().unwrap_or_default();

        // Intel names its kinds; on ARM the design and the clock tell them apart.
        let intel = |k: &str| word(&self.at(&format!("sys/devices/{k}/cpus"))).map(|t| parse_list(&t)).unwrap_or_default();
        let (atom, low) = (intel("cpu_atom"), intel("cpu_lowpower"));
        if !atom.is_empty() || !low.is_empty() {
            let mut out = Vec::new();
            for kind in [Kind::Performance, Kind::Efficient, Kind::LowPower] {
                let part: Vec<Core> = cores
                    .iter()
                    .filter(|c| kind == if low.contains(&of(c)) { Kind::LowPower } else if atom.contains(&of(c)) { Kind::Efficient } else { Kind::Performance })
                    .cloned()
                    .collect();
                if !part.is_empty() {
                    out.push(Group { kind, design: None, cores: part });
                }
            }
            return named(out);
        }

        let part_of: HashMap<u32, (u32, u32)> = blocks
            .iter()
            .filter_map(|b| Some((b.get("processor")?.parse().ok()?, (hex(b.get("CPU implementer")?)?, hex(b.get("CPU part")?)?))))
            .collect();
        if part_of.is_empty() {
            // AMD with small cores: they cannot run nearly as fast.
            let fastest = cores.iter().filter_map(|c| top.get(&of(c))).max().copied().unwrap_or(0);
            let (big, small): (Vec<Core>, Vec<Core>) = cores.into_iter().partition(|c| top.get(&of(c)).is_none_or(|t| u64::from(*t) * 100 >= u64::from(fastest) * 85));
            let mut out = vec![Group { kind: Kind::Performance, design: None, cores: big }];
            if !small.is_empty() {
                out.push(Group { kind: Kind::Efficient, design: None, cores: small });
            }
            return named(out);
        }
        let mut by: BTreeMap<(u32, (u32, u32)), Vec<Core>> = BTreeMap::new();
        for c in cores {
            let id = of(&c);
            by.entry((top.get(&id).copied().unwrap_or(0), part_of.get(&id).copied().unwrap_or_default())).or_default().push(c);
        }
        let count = by.len();
        let out = by
            .into_iter()
            .rev()
            .enumerate()
            .map(|(i, ((_, part), cores))| {
                let (design, small) = arm_core(part.0, part.1);
                let kind = if small {
                    Kind::Efficient
                } else if i == 0 && count > 1 && cores.len() <= 2 {
                    Kind::Prime
                } else {
                    Kind::Performance
                };
                Group { kind, design, cores }
            })
            .collect();
        named(out)
    }

    fn caches(&self, online: &[u32]) -> Vec<Cache> {
        let mut levels: BTreeMap<u8, u64> = BTreeMap::new();
        let mut seen = HashSet::new();
        for c in online {
            for (_, dir) in self.dirs(&format!("sys/devices/system/cpu/cpu{c}/cache")).into_iter().filter(|(n, _)| n.starts_with("index")) {
                let (Some(level), Some(size)) = (num::<u8>(&dir.join("level")), word(&dir.join("size")).and_then(|s| parse_size(&s))) else { continue };
                let shared = word(&dir.join("shared_cpu_list")).unwrap_or_else(|| c.to_string());
                if seen.insert((level, word(&dir.join("type")).unwrap_or_default(), shared)) {
                    *levels.entry(level).or_default() += size;
                }
            }
        }
        levels.into_iter().filter(|(_, b)| *b > 0).map(|(level, bytes)| Cache { level, bytes }).collect()
    }
}

/// One group left alone is just "the cores".
fn named(mut groups: Vec<Group>) -> Vec<Group> {
    groups.retain(|g| !g.cores.is_empty());
    if let [only] = groups.as_mut_slice() {
        only.kind = Kind::Same;
    }
    groups
}

pub(crate) fn word(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

pub(crate) fn num<T: std::str::FromStr>(p: &Path) -> Option<T> {
    word(p)?.parse().ok()
}

fn trailing(name: &str) -> u32 {
    let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    name[name.len() - digits..].parse().unwrap_or(0)
}

fn hex(t: &str) -> Option<u32> {
    u32::from_str_radix(t.trim_start_matches("0x"), 16).ok()
}

/// `/proc/cpuinfo` as one table per processor.
fn blocks(info: &str) -> Vec<HashMap<&str, &str>> {
    info.split("\n\n")
        .map(|b| b.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim(), v.trim())).collect::<HashMap<_, _>>())
        .filter(|b| !b.is_empty())
        .collect()
}

/// `Intel(R) Core(TM) i9-14900K` → `Intel Core i9-14900K`; `… 8-Core Processor` goes too.
fn tidy_name(raw: &str) -> String {
    let t = raw.replace("(R)", "").replace("(TM)", "").replace("(tm)", "").replace(" CPU", " ");
    let t = t.split(" @ ").next().unwrap_or_default();
    let mut words: Vec<&str> = t.split_whitespace().collect();
    if words.last() == Some(&"Processor") {
        words.pop();
        if words.last().is_some_and(|w| w.ends_with("-Core")) {
            words.pop();
        }
    }
    words.join(" ")
}

/// ARM processors by the board: name, code name, how it is made. Only what the maker published.
fn soc(compatible: &[u8]) -> Option<(&'static str, &'static str, &'static str)> {
    const KNOWN: [(&str, (&str, &str, &str)); 10] = [
        ("qcom,sm8450", ("Qualcomm Snapdragon 8 Gen 1", "SM8450", "Samsung 4 nm")),
        ("qcom,sm8475", ("Qualcomm Snapdragon 8+ Gen 1", "SM8475", "TSMC 4 nm")),
        ("qcom,sm8550", ("Qualcomm Snapdragon 8 Gen 2", "SM8550", "TSMC 4 nm")),
        ("qcom,sm8650", ("Qualcomm Snapdragon 8 Gen 3", "SM8650", "TSMC 4 nm")),
        ("qcom,sm8750", ("Qualcomm Snapdragon 8 Elite", "SM8750", "TSMC 3 nm")),
        ("qcom,sm8750p", ("Qualcomm Snapdragon 8 Elite", "SM8750P", "TSMC 3 nm")),
        ("qcom,sm8850", ("Qualcomm Snapdragon 8 Elite Gen 5", "SM8850", "TSMC 3 nm")),
        ("qcom,kaanapali", ("Qualcomm Snapdragon 8 Elite Gen 5", "SM8850", "TSMC 3 nm")),
        ("qcom,x1e80100", ("Qualcomm Snapdragon X Elite", "X1E80100", "TSMC 4 nm")),
        ("qcom,x1p42100", ("Qualcomm Snapdragon X Plus", "X1P42100", "TSMC 4 nm")),
    ];
    compatible.split(|b| *b == 0).find_map(|c| KNOWN.iter().find(|(k, _)| k.as_bytes() == c).map(|(_, v)| *v))
}

/// Code name and process by family and model (`arch/x86/include/asm/intel-family.h`, AMD's guides).
/// A model that stands for several generations has no code name here.
fn x86_make(vendor: Vendor, family: u32, model: u32) -> (Option<&'static str>, Option<&'static str>) {
    let (name, process) = match (vendor, family, model) {
        (Vendor::Intel, 6, 0x2A) => ("Sandy Bridge", "32 nm"),
        (Vendor::Intel, 6, 0x3A) => ("Ivy Bridge", "22 nm"),
        (Vendor::Intel, 6, 0x3C | 0x45 | 0x46) => ("Haswell", "22 nm"),
        (Vendor::Intel, 6, 0x3D | 0x47) => ("Broadwell", "14 nm"),
        (Vendor::Intel, 6, 0x4E | 0x5E) => ("Skylake", "14 nm"),
        (Vendor::Intel, 6, 0x8E | 0x9E) => ("", "14 nm"),
        (Vendor::Intel, 6, 0xA5 | 0xA6) => ("Comet Lake", "14 nm"),
        (Vendor::Intel, 6, 0xA7) => ("Rocket Lake", "14 nm"),
        (Vendor::Intel, 6, 0x7D | 0x7E) => ("Ice Lake", "10 nm"),
        (Vendor::Intel, 6, 0x8C | 0x8D) => ("Tiger Lake", "10 nm SuperFin"),
        (Vendor::Intel, 6, 0x97 | 0x9A) => ("Alder Lake", "Intel 7"),
        (Vendor::Intel, 6, 0xBE) => ("Alder Lake-N", "Intel 7"),
        (Vendor::Intel, 6, 0xB7 | 0xBA | 0xBF) => ("Raptor Lake", "Intel 7"),
        (Vendor::Intel, 6, 0xAA | 0xAC) => ("Meteor Lake", "Intel 4"),
        (Vendor::Intel, 6, 0xB5) => ("Arrow Lake", "Intel 3"),
        (Vendor::Intel, 6, 0xC5 | 0xC6) => ("Arrow Lake", "TSMC N3B"),
        (Vendor::Intel, 6, 0xBD) => ("Lunar Lake", "TSMC N3B"),
        (Vendor::Intel, 6, 0xCC) => ("Panther Lake", "Intel 18A"),
        (Vendor::Amd, 0x17, 0x01) => ("Zen", "14 nm"),
        (Vendor::Amd, 0x17, 0x11) => ("Raven Ridge", "14 nm"),
        (Vendor::Amd, 0x17, 0x08) => ("Zen+", "12 nm"),
        (Vendor::Amd, 0x17, 0x18) => ("Picasso", "12 nm"),
        (Vendor::Amd, 0x17, 0x31) => ("Castle Peak", "TSMC 7 nm"),
        (Vendor::Amd, 0x17, 0x60) => ("Renoir", "TSMC 7 nm"),
        (Vendor::Amd, 0x17, 0x68) => ("Lucienne", "TSMC 7 nm"),
        (Vendor::Amd, 0x17, 0x71) => ("Matisse", "TSMC 7 nm"),
        (Vendor::Amd, 0x17, 0x90 | 0x91) => ("Van Gogh", "TSMC 7 nm"),
        (Vendor::Amd, 0x17, 0xA0) => ("Mendocino", "TSMC 6 nm"),
        (Vendor::Amd, 0x19, 0x21) => ("Vermeer", "TSMC 7 nm"),
        (Vendor::Amd, 0x19, 0x50) => ("Cezanne", "TSMC 7 nm"),
        (Vendor::Amd, 0x19, 0x44) => ("Rembrandt", "TSMC 6 nm"),
        (Vendor::Amd, 0x19, 0x61) => ("Raphael", "TSMC 5 nm"),
        (Vendor::Amd, 0x19, 0x74 | 0x75) => ("Phoenix", "TSMC 4 nm"),
        (Vendor::Amd, 0x1A, 0x24) => ("Strix Point", "TSMC 4 nm"),
        (Vendor::Amd, 0x1A, 0x44) => ("Granite Ridge", "TSMC 4 nm"),
        (Vendor::Amd, 0x1A, 0x70) => ("Strix Halo", "TSMC 4 nm"),
        _ => return (None, None),
    };
    (Some(name).filter(|n| !n.is_empty()), Some(process))
}

/// The design of an ARM core and whether it is one of the small ones.
fn arm_core(implementer: u32, part: u32) -> (Option<&'static str>, bool) {
    match (implementer, part) {
        (0x41, 0xD03) => (Some("Cortex-A53"), true),
        (0x41, 0xD04) => (Some("Cortex-A35"), true),
        (0x41, 0xD05) => (Some("Cortex-A55"), true),
        (0x41, 0xD46) => (Some("Cortex-A510"), true),
        (0x41, 0xD80) => (Some("Cortex-A520"), true),
        (0x41, 0xD8A) => (Some("C1-Nano"), true),
        (0x41, 0xD07) => (Some("Cortex-A57"), false),
        (0x41, 0xD08) => (Some("Cortex-A72"), false),
        (0x41, 0xD09) => (Some("Cortex-A73"), false),
        (0x41, 0xD0A) => (Some("Cortex-A75"), false),
        (0x41, 0xD0B) => (Some("Cortex-A76"), false),
        (0x41, 0xD0D) => (Some("Cortex-A77"), false),
        (0x41, 0xD41) => (Some("Cortex-A78"), false),
        (0x41, 0xD44) => (Some("Cortex-X1"), false),
        (0x41, 0xD47) => (Some("Cortex-A710"), false),
        (0x41, 0xD48) => (Some("Cortex-X2"), false),
        (0x41, 0xD4D) => (Some("Cortex-A715"), false),
        (0x41, 0xD4E) => (Some("Cortex-X3"), false),
        (0x41, 0xD81) => (Some("Cortex-A720"), false),
        (0x41, 0xD82) => (Some("Cortex-X4"), false),
        (0x41, 0xD85) => (Some("Cortex-X925"), false),
        (0x41, 0xD87) => (Some("Cortex-A725"), false),
        (0x41, 0xD8B) => (Some("C1-Pro"), false),
        (0x41, 0xD8C) => (Some("C1-Ultra"), false),
        (0x41, 0xD90) => (Some("C1-Premium"), false),
        // Qualcomm's own; the kernel and lscpu know them by these small numbers.
        (0x51, 0x001..=0x00F) => (Some("Oryon"), false),
        (0x51, 0x801 | 0x803 | 0x805) => (Some("Kryo"), true),
        (0x51, 0x800 | 0x802 | 0x804) => (Some("Kryo"), false),
        _ => (None, false),
    }
}

/// The instruction sets people look for, by the kernel's names.
fn features(flags: &str) -> Vec<&'static str> {
    const NAMES: [(&str, &str); 38] = [
        ("sse4_2", "SSE4.2"),
        ("avx", "AVX"),
        ("avx2", "AVX2"),
        ("fma", "FMA3"),
        ("f16c", "F16C"),
        ("avx512f", "AVX-512"),
        ("avx_vnni", "AVX-VNNI"),
        ("avx512_vnni", "AVX-512 VNNI"),
        ("avx512_bf16", "AVX-512 BF16"),
        ("amx_tile", "AMX"),
        ("bmi2", "BMI2"),
        ("aes", "AES"),
        ("vaes", "VAES"),
        ("sha_ni", "SHA"),
        ("gfni", "GFNI"),
        ("rdrand", "RDRAND"),
        ("vmx", "VT-x"),
        ("svm", "AMD-V"),
        ("sme", ""),
        ("ibt", "CET"),
        ("asimd", "NEON"),
        ("asimdhp", "FP16"),
        ("asimddp", "DotProd"),
        ("i8mm", "I8MM"),
        ("bf16", "BF16"),
        ("sve", "SVE"),
        ("sve2", "SVE2"),
        ("sme2", "SME2"),
        ("pmull", "PMULL"),
        ("sha1", "SHA-1"),
        ("sha2", "SHA-2"),
        ("sha3", "SHA-3"),
        ("sha512", "SHA-512"),
        ("crc32", "CRC32"),
        ("atomics", "LSE"),
        ("paca", "PAC"),
        ("bti", "BTI"),
        ("mte", "MTE"),
    ];
    let have: HashSet<&str> = flags.split_whitespace().collect();
    // `sme` is memory encryption on AMD and the matrix extension on ARM.
    let arm = have.contains("asimd");
    NAMES.iter().filter(|(k, _)| have.contains(k)).map(|(k, n)| if *k == "sme" { if arm { "SME" } else { "" } } else { n }).filter(|n| !n.is_empty()).collect()
}

// ───────────────────────────── What it does now ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Now {
    /// 0..1 of the whole processor; `None` until there is something to compare with.
    pub load: Option<f32>,
    pub cpu_load: HashMap<u32, f32>,
    pub cpu_mhz: HashMap<u32, f32>,
    /// Degrees Celsius.
    pub temp: Option<f32>,
    pub cpu_temp: HashMap<u32, f32>,
    /// How many times heat slowed it down since the start.
    pub throttled: Option<u64>,
}

/// Where the temperatures are; found once, read each time.
#[derive(Debug, Clone, Default)]
struct Heat {
    whole: Vec<PathBuf>,
    by_cpu: HashMap<u32, Vec<PathBuf>>,
    /// The whole is the hottest of the cores: the processor tells no other.
    hottest: bool,
    limit: Option<f32>,
}

/// Reads the processor again and again.
pub struct Watch {
    root: Root,
    cpus: Vec<u32>,
    heat: Heat,
    before: HashMap<Option<u32>, (u64, u64)>,
}

fn degrees(p: &Path) -> Option<f32> {
    // A sleeping sensor gives an error or nonsense.
    num::<f32>(p).map(|m| m / 1000.0).filter(|t| (1.0..=150.0).contains(t))
}

/// `/proc/stat`: busy and all ticks, of the whole (`None`) and of each processor.
pub fn ticks(stat: &str) -> HashMap<Option<u32>, (u64, u64)> {
    stat.lines()
        .filter_map(|l| l.strip_prefix("cpu"))
        .filter_map(|l| {
            let (id, rest) = l.split_once(' ')?;
            let id = if id.is_empty() { None } else { Some(id.parse().ok()?) };
            let v: Vec<u64> = rest.split_whitespace().take(8).filter_map(|x| x.parse().ok()).collect();
            let all: u64 = v.iter().sum();
            Some((id, (all - v.get(3)? - v.get(4).unwrap_or(&0), all)))
        })
        .collect()
}

impl Watch {
    pub fn new(root: Root, cpu: &Cpu) -> Self {
        let cpus = cpu.cores().flat_map(|c| c.cpus.iter().copied()).collect();
        let heat = Heat::find(&root, cpu);
        Self { root, cpus, heat, before: HashMap::new() }
    }

    /// The temperature the maker allows.
    pub fn heat_limit(&self) -> Option<f32> {
        self.heat.limit
    }

    pub fn now(&mut self) -> Now {
        let after = ticks(&fs::read_to_string(self.root.at("proc/stat")).unwrap_or_default());
        let load = |id: Option<u32>| {
            let (a, b) = (after.get(&id)?, self.before.get(&id)?);
            let all = a.1.checked_sub(b.1).filter(|d| *d > 0)?;
            Some((a.0.saturating_sub(b.0) as f32 / all as f32).clamp(0.0, 1.0))
        };
        let mut now = Now { load: load(None), ..Default::default() };
        let mut throttled = None;
        for &c in &self.cpus {
            let dir = self.root.cpu_dir().join(format!("cpu{c}"));
            if let Some(l) = load(Some(c)) {
                now.cpu_load.insert(c, l);
            }
            if let Some(k) = num::<f32>(&dir.join("cpufreq/scaling_cur_freq")).filter(|k| *k > 0.0) {
                now.cpu_mhz.insert(c, k / 1000.0);
            }
            if let Some(t) = self.heat.by_cpu.get(&c).and_then(|p| p.iter().filter_map(|p| degrees(p)).reduce(f32::max)) {
                now.cpu_temp.insert(c, t);
            }
            throttled = throttled.max(num::<u64>(&dir.join("thermal_throttle/package_throttle_count")));
        }
        now.throttled = throttled;
        now.temp = self.heat.whole.iter().filter_map(|p| degrees(p)).reduce(f32::max);
        if self.heat.hottest {
            now.temp = now.cpu_temp.values().copied().chain(now.temp).reduce(f32::max);
        }
        self.before = after;
        now
    }
}

impl Heat {
    fn find(root: &Root, cpu: &Cpu) -> Self {
        let mut h = Self::default();
        for (_, dir) in root.dirs("sys/class/hwmon") {
            match word(&dir.join("name")).as_deref() {
                Some("coretemp") => h.coretemp(root, cpu, &dir),
                Some("k10temp" | "zenpower") => h.k10temp(root, cpu, &dir),
                _ => {}
            }
        }
        if h.whole.is_empty() {
            h.zones(root);
        }
        h
    }

    fn labels(dir: &Path) -> Vec<(String, PathBuf)> {
        let mut v: Vec<(u32, String, PathBuf)> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let n: u32 = e.file_name().to_str()?.strip_prefix("temp")?.strip_suffix("_label")?.parse().ok()?;
                Some((n, word(&e.path())?, dir.join(format!("temp{n}_input"))))
            })
            .collect();
        v.sort();
        v.into_iter().map(|(_, l, p)| (l, p)).collect()
    }

    /// Intel: one device per package, a sensor per core.
    fn coretemp(&mut self, root: &Root, cpu: &Cpu, dir: &Path) {
        let labels = Self::labels(dir);
        let package = labels.iter().find_map(|(l, _)| l.strip_prefix("Package id ")?.parse::<u32>().ok()).unwrap_or(0);
        for (l, p) in labels {
            if l.starts_with("Package id ") {
                self.limit = num::<f32>(Path::new(&p.to_string_lossy().replace("_input", "_crit"))).map(|m| m / 1000.0).or(self.limit);
                self.whole.push(p);
            } else if let Some(core) = l.strip_prefix("Core ").and_then(|c| c.parse::<u32>().ok()) {
                for c in cpu.cores().filter(|c| c.package == package).flat_map(|c| c.cpus.iter()) {
                    if num::<u32>(&root.cpu_dir().join(format!("cpu{c}/topology/core_id"))) == Some(core) {
                        self.by_cpu.entry(*c).or_default().push(p.clone());
                    }
                }
            }
        }
        self.hottest |= self.whole.is_empty();
    }

    /// AMD: the die, and a sensor per chiplet with cores.
    fn k10temp(&mut self, root: &Root, cpu: &Cpu, dir: &Path) {
        let labels = Self::labels(dir);
        let whole = labels.iter().find(|(l, _)| l == "Tdie").or_else(|| labels.iter().find(|(l, _)| l == "Tctl")).map(|(_, p)| p.clone());
        self.whole.push(whole.unwrap_or_else(|| dir.join("temp1_input")));
        let chiplets: Vec<&PathBuf> = labels.iter().filter(|(l, _)| l.starts_with("Tccd")).map(|(_, p)| p).collect();
        // Each chiplet holds one or two third-level caches; more packages than one are not told apart.
        let mut parts: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for c in cpu.cores().flat_map(|c| c.cpus.iter()) {
            let shared = word(&root.cpu_dir().join(format!("cpu{c}/cache/index3/shared_cpu_list"))).map(|t| parse_list(&t)).unwrap_or_default();
            if let Some(f) = shared.first() {
                parts.entry(*f).or_default().push(*c);
            }
        }
        if chiplets.is_empty() || parts.is_empty() || parts.len() % chiplets.len() != 0 || cpu.sockets > 1 {
            return;
        }
        let per = parts.len() / chiplets.len();
        for (i, cpus) in parts.into_values().enumerate() {
            for c in cpus {
                self.by_cpu.entry(c).or_default().push(chiplets[i / per].clone());
            }
        }
    }

    /// ARM: zones named after their place, some cores have several.
    fn zones(&mut self, root: &Root) {
        let clusters: Vec<Vec<u32>> = root.policies().into_iter().map(|p| p.cpus).collect();
        for (_, dir) in root.dirs("sys/class/thermal").into_iter().filter(|(n, _)| n.starts_with("thermal_zone")) {
            let Some(kind) = word(&dir.join("type")) else { continue };
            let at = dir.join("temp");
            match zone_place(&kind) {
                Some(Zone::Whole) => self.whole.push(at),
                Some(Zone::Cpu(c)) => self.by_cpu.entry(c).or_default().push(at),
                Some(Zone::Cluster(k, n)) => {
                    if let Some(c) = clusters.get(k).and_then(|c| c.get(n)) {
                        self.by_cpu.entry(*c).or_default().push(at);
                    }
                }
                None => {}
            }
        }
        self.hottest = !self.by_cpu.is_empty();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Zone {
    Whole,
    Cpu(u32),
    /// The core of a cluster, both counted from 0.
    Cluster(usize, usize),
}

fn zone_place(kind: &str) -> Option<Zone> {
    if kind == "x86_pkg_temp" {
        return Some(Zone::Whole);
    }
    let t = kind.replace('_', "-");
    let t = t.strip_suffix("-thermal").unwrap_or(&t).strip_prefix("cpu")?;
    // `cpu-thermal`, `cpuss0-thermal`, `cpullc-0-1-thermal`: what the cores share.
    if t.is_empty() || t.starts_with("ss") || t.starts_with("llc") {
        return Some(Zone::Whole);
    }
    // `cpu4-top-thermal`, or `cpu-1-0-1-thermal`: cluster, core, sensor.
    match t.strip_prefix('-') {
        Some(place) => {
            let n: Vec<usize> = place.split('-').map(str::parse).collect::<Result<_, _>>().ok()?;
            (n.len() == 3).then(|| Zone::Cluster(n[0], n[1]))
        }
        None => t.split('-').next()?.parse().ok().map(Zone::Cpu),
    }
}

/// Made-up processors for tests, here and in `favor-power`.
#[doc(hidden)]
pub mod fake {
    use super::Root;
    use std::fs;
    use std::path::Path;

    pub fn put(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap_or(root)).expect("a folder for the test");
        fs::write(p, format!("{text}\n")).expect("a file for the test");
    }

    fn policy(root: &Path, id: u32, related: &str, driver: &str, low: u32, high: u32, more: &[(&str, &str)]) {
        let d = format!("sys/devices/system/cpu/cpufreq/policy{id}");
        for (f, v) in [
            ("related_cpus", related),
            ("scaling_driver", driver),
            ("cpuinfo_min_freq", &low.to_string()),
            ("cpuinfo_max_freq", &high.to_string()),
            ("scaling_min_freq", &low.to_string()),
            ("scaling_max_freq", &high.to_string()),
        ] {
            put(root, &format!("{d}/{f}"), v);
        }
        for (f, v) in more {
            put(root, &format!("{d}/{f}"), v);
        }
        for c in related.split(' ') {
            put(root, &format!("sys/devices/system/cpu/cpu{c}/cpufreq/scaling_cur_freq"), &(low + 100_000).to_string());
        }
    }

    fn topology(root: &Path, cpu: u32, siblings: &str, core: u32) {
        let d = format!("sys/devices/system/cpu/cpu{cpu}/topology");
        put(root, &format!("{d}/thread_siblings_list"), siblings);
        put(root, &format!("{d}/core_id"), &core.to_string());
        put(root, &format!("{d}/physical_package_id"), "0");
    }

    const EPP: [(&str, &str); 4] = [
        ("scaling_available_governors", "performance powersave"),
        ("scaling_governor", "powersave"),
        ("energy_performance_available_preferences", "default performance balance_performance balance_power power"),
        ("energy_performance_preference", "balance_performance"),
    ];

    /// Two cores with two threads each and two small ones; intel_pstate.
    pub fn intel(root: &Path) -> Root {
        let mut info = String::new();
        for c in 0..6 {
            info += &format!("processor\t: {c}\nvendor_id\t: GenuineIntel\ncpu family\t: 6\nmodel\t\t: 183\nmodel name\t: Intel(R) Core(TM) i9-14900K\nmicrocode\t: 0x133\nflags\t\t: sse4_2 avx avx2 vmx sme\n\n");
        }
        put(root, "proc/cpuinfo", &info);
        put(root, "sys/devices/system/cpu/online", "0-5");
        put(root, "sys/devices/system/cpu/present", "0-6");
        put(root, "sys/devices/cpu_core/cpus", "0-3");
        put(root, "sys/devices/cpu_atom/cpus", "4-5");
        put(root, "sys/devices/system/cpu/intel_pstate/no_turbo", "0");
        for (c, s, core) in [(0, "0-1", 0), (1, "0-1", 0), (2, "2-3", 4), (3, "2-3", 4), (4, "4", 32), (5, "5", 33)] {
            topology(root, c, s, core);
            let (high, base) = if c < 4 { (5_900_000, "3200000") } else { (4_700_000, "2400000") };
            policy(root, c, &c.to_string(), "intel_pstate", 800_000, high, &[&EPP[..], &[("base_frequency", base)]].concat());
        }
        for (n, label, t) in [(1, "Package id 0", 61), (2, "Core 0", 55), (6, "Core 4", 58), (34, "Core 32", 44), (35, "Core 33", 45)] {
            put(root, &format!("sys/class/hwmon/hwmon2/temp{n}_label"), label);
            put(root, &format!("sys/class/hwmon/hwmon2/temp{n}_input"), &(t * 1000).to_string());
        }
        put(root, "sys/class/hwmon/hwmon2/temp1_crit", "100000");
        put(root, "sys/class/hwmon/hwmon2/name", "coretemp");
        Root(root.into())
    }

    /// Two chiplets with two cores each; amd-pstate.
    pub fn amd(root: &Path) -> Root {
        let mut info = String::new();
        for c in 0..4 {
            info += &format!("processor\t: {c}\nvendor_id\t: AuthenticAMD\ncpu family\t: 25\nmodel\t\t: 97\nmodel name\t: AMD Ryzen 9 7950X 16-Core Processor\nflags\t\t: avx512f svm\n\n");
            topology(root, c, &c.to_string(), c);
            policy(root, c, &c.to_string(), "amd-pstate-epp", 400_000, 5_881_000, &[&EPP[..], &[("amd_pstate_lowest_nonlinear_freq", "2983000"), ("scaling_min_freq", "2983000")]].concat());
            put(root, &format!("sys/devices/system/cpu/cpu{c}/cache/index3/shared_cpu_list"), if c < 2 { "0-1" } else { "2-3" });
            put(root, &format!("sys/devices/system/cpu/cpu{c}/cache/index3/size"), "32768K");
            put(root, &format!("sys/devices/system/cpu/cpu{c}/cache/index3/level"), "3");
        }
        put(root, "proc/cpuinfo", &info);
        put(root, "sys/devices/system/cpu/online", "0-3");
        put(root, "sys/devices/system/cpu/cpufreq/boost", "1");
        for (n, label, t) in [(1, "Tctl", 71), (3, "Tccd1", 66), (4, "Tccd2", 52)] {
            put(root, &format!("sys/class/hwmon/hwmon0/temp{n}_label"), label);
            put(root, &format!("sys/class/hwmon/hwmon0/temp{n}_input"), &(t * 1000).to_string());
        }
        put(root, "sys/class/hwmon/hwmon0/name", "k10temp");
        Root(root.into())
    }

    fn arm(root: &Path, compatible: &str, parts: &[(u32, u32)]) {
        let mut info = String::new();
        for (c, (who, part)) in parts.iter().enumerate() {
            info += &format!("processor\t: {c}\nFeatures\t: asimd asimddp sme\nCPU implementer\t: {who:#x}\nCPU architecture: 8\nCPU part\t: {part:#05x}\n\n");
            topology(root, c as u32, &c.to_string(), c as u32);
        }
        put(root, "proc/cpuinfo", &info);
        put(root, "sys/devices/system/cpu/online", "0-7");
        let p = root.join("proc/device-tree/compatible");
        fs::create_dir_all(p.parent().unwrap_or(root)).expect("a folder for the test");
        fs::write(p, compatible).expect("a file for the test");
    }

    fn zone(root: &Path, n: usize, kind: &str, t: u32) {
        put(root, &format!("sys/class/thermal/thermal_zone{n}/type"), kind);
        put(root, &format!("sys/class/thermal/thermal_zone{n}/temp"), &(t * 1000).to_string());
    }

    const GOV: [(&str, &str); 2] = [("scaling_available_governors", "ondemand userspace performance schedutil"), ("scaling_governor", "schedutil")];

    /// Xiaomi 12: three clusters, a clock for each; qcom-cpufreq-hw with a table of frequencies.
    pub fn snapdragon_8_gen_1(root: &Path) -> Root {
        arm(root, "xiaomi,cupid\0qcom,sm8450\0", &[&[(0x41, 0xD46); 4][..], &[(0x41, 0xD47); 3], &[(0x41, 0xD48)]].concat());
        for (id, cpus, low, high, steps) in [
            (0, "0 1 2 3", 307_200, 1_785_600, "307200 844800 1363200 1785600"),
            (4, "4 5 6", 633_600, 2_496_000, "633600 1209600 1996800 2496000"),
            (7, "7", 806_400, 2_995_200, "806400 1728000 2515200 2995200"),
        ] {
            policy(root, id, cpus, "qcom-cpufreq-hw", low, high, &[&GOV[..], &[("scaling_available_frequencies", steps)]].concat());
        }
        for (n, (kind, t)) in [("cpuss0-thermal", 40), ("cpu0-thermal", 41), ("cpu4-top-thermal", 47), ("cpu4-bottom-thermal", 49), ("cpu7-middle-thermal", 55), ("gpuss-0-thermal", 90)].into_iter().enumerate() {
            zone(root, n, kind, t);
        }
        Root(root.into())
    }

    /// Xiaomi Pad 8 Pro, and by its shape Legion Y700 gen 5: six cores and two faster ones; scmi.
    pub fn snapdragon_8_elite(root: &Path) -> Root {
        arm(root, "xiaomi,piano\0qcom,sm8750p\0qcom,sm8750\0", &[(0x51, 0x001); 8]);
        policy(root, 0, "0 1 2 3 4 5", "scmi", 384_000, 3_532_800, &[&GOV[..], &[("scaling_available_frequencies", "384000 1017600 2112000 3532800")]].concat());
        policy(root, 6, "6 7", "scmi", 1_017_600, 4_320_000, &[&GOV[..], &[("scaling_available_frequencies", "1017600 2438400 3840000 "), ("scaling_boost_frequencies", "4320000")]].concat());
        for (n, (kind, t)) in [("cpu-0-0-0-thermal", 41), ("cpu-0-5-1-thermal", 44), ("cpu-1-1-0-thermal", 58), ("cpullc-0-0-thermal", 39)].into_iter().enumerate() {
            zone(root, n, kind, t);
        }
        Root(root.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn shape(c: &Cpu) -> Vec<(Kind, Vec<Vec<u32>>)> {
        c.groups.iter().map(|g| (g.kind, g.cores.iter().map(|c| c.cpus.clone()).collect())).collect()
    }

    #[test]
    fn intel_with_two_kinds_of_cores() {
        let t = dir();
        let root = fake::intel(t.path());
        let c = root.cpu();
        assert_eq!((c.name.as_str(), c.codename, c.process), ("Intel Core i9-14900K", Some("Raptor Lake"), Some("Intel 7")));
        assert_eq!(shape(&c), [(Kind::Performance, vec![vec![0, 1], vec![2, 3]]), (Kind::Efficient, vec![vec![4], vec![5]])]);
        assert_eq!((c.threads(), c.offline.clone(), c.driver.as_deref()), (6, vec![6], Some("intel_pstate")));
        assert_eq!(c.features, ["SSE4.2", "AVX", "AVX2", "VT-x"]);
        let p = root.policies();
        assert_eq!((p.len(), p[0].base, p[4].highest, p[0].steps.len()), (6, Some(3_200_000), 4_700_000, 0));
        let mut w = Watch::new(root, &c);
        let n = w.now();
        assert_eq!((n.temp, n.cpu_temp[&3], n.cpu_temp[&5], w.heat_limit()), (Some(61.0), 58.0, 45.0, Some(100.0)));
        assert_eq!(n.cpu_mhz[&0], 900.0);
        assert_eq!((n.load, n.throttled), (None, None));
    }

    #[test]
    fn amd_has_a_temperature_per_chiplet() {
        let t = dir();
        let root = fake::amd(t.path());
        let c = root.cpu();
        assert_eq!((c.name.as_str(), c.codename, c.vendor), ("AMD Ryzen 9 7950X", Some("Raphael"), Vendor::Amd));
        assert_eq!(c.groups.len(), 1);
        assert_eq!((c.groups[0].kind, c.groups[0].cores.len()), (Kind::Same, 4));
        assert_eq!(c.caches, [Cache { level: 3, bytes: 64 << 20 }]);
        let n = Watch::new(root, &c).now();
        assert_eq!((n.temp, n.cpu_temp[&1], n.cpu_temp[&2]), (Some(71.0), 66.0, 52.0));
    }

    #[test]
    fn small_cores_of_amd_are_told_by_their_clock() {
        let t = dir();
        let root = fake::amd(t.path());
        for c in 2..4 {
            fake::put(t.path(), &format!("sys/devices/system/cpu/cpufreq/policy{c}/cpuinfo_max_freq"), "3300000");
        }
        assert_eq!(shape(&root.cpu()), [(Kind::Performance, vec![vec![0], vec![1]]), (Kind::Efficient, vec![vec![2], vec![3]])]);
    }

    #[test]
    fn snapdragons_have_clusters() {
        let t = dir();
        let root = fake::snapdragon_8_gen_1(t.path());
        let c = root.cpu();
        assert_eq!((c.name.as_str(), c.process), ("Qualcomm Snapdragon 8 Gen 1", Some("Samsung 4 nm")));
        let kinds: Vec<_> = c.groups.iter().map(|g| (g.kind, g.design.unwrap(), g.cores.len())).collect();
        assert_eq!(kinds, [(Kind::Prime, "Cortex-X2", 1), (Kind::Performance, "Cortex-A710", 3), (Kind::Efficient, "Cortex-A510", 4)]);
        assert!(c.features.contains(&"SME") && c.features.contains(&"NEON"));
        let n = Watch::new(root.clone(), &c).now();
        assert_eq!((n.cpu_temp[&4], n.cpu_temp[&0], n.cpu_temp.get(&5), n.temp), (49.0, 41.0, None, Some(55.0)));
        assert_eq!(root.policies()[1].cpus, [4, 5, 6]);

        let t = dir();
        let root = fake::snapdragon_8_elite(t.path());
        let c = root.cpu();
        assert_eq!(c.name, "Qualcomm Snapdragon 8 Elite");
        assert_eq!(shape(&c)[0], (Kind::Prime, vec![vec![6], vec![7]]));
        assert_eq!(c.groups[1].cores.len(), 6);
        assert_eq!(root.policies()[1].steps, [1_017_600, 2_438_400, 3_840_000, 4_320_000]);
        let n = Watch::new(root, &c).now();
        assert_eq!((n.cpu_temp[&5], n.cpu_temp[&7], n.temp), (44.0, 58.0, Some(58.0)));
    }

    #[test]
    fn load_is_the_work_between_two_looks() {
        let t = dir();
        let root = fake::amd(t.path());
        let mut w = Watch::new(root.clone(), &root.cpu());
        fake::put(t.path(), "proc/stat", "cpu  100 0 0 900 0 0 0 0 0 0\ncpu0 100 0 0 100 0 0 0 0 0 0\nintr 5");
        assert_eq!(w.now().load, None);
        fake::put(t.path(), "proc/stat", "cpu  150 0 0 1050 0 0 0 0 0 0\ncpu0 150 0 0 150 0 0 0 0 0 0\nintr 5");
        let n = w.now();
        assert_eq!((n.load, n.cpu_load[&0], n.cpu_load.get(&1)), (Some(0.25), 0.5, None));
    }

    #[test]
    fn a_computer_that_tells_nothing() {
        let t = dir();
        let root = Root(t.path().into());
        let c = root.cpu();
        assert!(c.groups.is_empty() && c.name.is_empty() && root.policies().is_empty());
        assert_eq!(Watch::new(root, &c).now(), Now::default());
    }

    #[test]
    fn names_and_places() {
        assert_eq!(parse_list("0-3,8 10"), [0, 1, 2, 3, 8, 10]);
        assert_eq!(tidy_name("Intel(R) Core(TM) i7-8650U CPU @ 1.90GHz"), "Intel Core i7-8650U");
        assert_eq!(zone_place("cpu_thermal"), Some(Zone::Whole));
        assert_eq!(zone_place("cpuss-1-0-thermal"), Some(Zone::Whole));
        assert_eq!(zone_place("cpu-1-0-1-thermal"), Some(Zone::Cluster(1, 0)));
        assert_eq!(zone_place("quiet-thermal"), None);
        assert_eq!(zone_place("acpitz"), None);
    }

    /// The computer this is built on: only looks.
    #[test]
    fn this_computer_is_read_without_a_fault() {
        let root = Root::default();
        let c = root.cpu();
        assert!(c.threads() > 0);
        let mut w = Watch::new(root, &c);
        w.now();
        std::thread::sleep(std::time::Duration::from_millis(120));
        let n = w.now();
        eprintln!("{c:#?}\n{n:?}");
        assert!(n.load.is_some_and(|l| (0.0..=1.0).contains(&l)));
    }
}
