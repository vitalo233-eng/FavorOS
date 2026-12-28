//! What a phone or a tablet tells about itself in other places than a computer: temperatures by the
//! names of the thermal zones, memory by the notes of its boot loader. Nothing is guessed: what the
//! kernel does not tell is `None`.

use crate::sys::Root;
use std::collections::BTreeMap;

// ───────────────────────────── Temperatures ─────────────────────────────

/// What a thermal zone measures.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Place {
    /// Logical processor by its number (`cpu4-top-thermal`).
    Cpu(u32),
    /// Core of a cluster (`cpu-1-0-0-thermal`: the first sensor of core 0 of cluster 1).
    Core(u32, u32),
    /// The rest of the processor (`cpuss-0-0-thermal`, `cpu-thermal`).
    CpuOther,
    Gpu,
    Npu,
    Ram,
}

fn place(zone: &str) -> Option<Place> {
    let zone = zone.strip_suffix("-thermal").or_else(|| zone.strip_suffix("_thermal")).unwrap_or(zone);
    let starts = |names: &[&str]| names.iter().any(|n| zone.starts_with(n));
    if let Some(rest) = zone.strip_prefix("cpu") {
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let mut numbers = rest.split('-').map_while(|t| t.parse::<u32>().ok());
        return Some(match (numbers.next(), numbers.next()) {
            (Some(cluster), Some(core)) => Place::Core(cluster, core),
            (Some(cpu), None) => Place::Cpu(cpu),
            _ => Place::CpuOther,
        });
    }
    if starts(&["gpu"]) {
        Some(Place::Gpu)
    } else if starts(&["cdsp", "nsp", "npu"]) {
        Some(Place::Npu)
    } else if starts(&["ddr", "mem"]) {
        Some(Place::Ram)
    } else {
        None
    }
}

/// Temperatures of one moment, °C: the hottest sensor of each part.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Heat {
    /// Per logical processor.
    pub cores: Vec<Option<f32>>,
    pub cpu: Option<f32>,
    pub gpu: Option<f32>,
    pub npu: Option<f32>,
    pub ram: Option<f32>,
}

/// The thermal zones whose names say what they measure.
#[derive(Debug, Default)]
pub struct Zones {
    zones: Vec<(String, Place)>,
    /// (cluster, core) → logical processor.
    cores: BTreeMap<(u32, u32), usize>,
    threads: usize,
}

impl Zones {
    pub fn find(root: &Root, threads: u32) -> Self {
        let zones: Vec<(String, Place)> = root
            .list("sys/class/thermal")
            .into_iter()
            .filter(|z| z.starts_with("thermal_zone"))
            .filter_map(|z| {
                let base = format!("sys/class/thermal/{z}");
                Some((format!("{base}/temp"), place(root.read(&format!("{base}/type")).trim())?))
            })
            .collect();
        Zones { cores: core_numbers(root, threads, &zones), zones, threads: threads as usize }
    }

    pub fn read(&self, root: &Root) -> Heat {
        let mut h = Heat { cores: vec![None; self.threads], ..Default::default() };
        let hotter = |old: &mut Option<f32>, t: f32| *old = Some(old.map_or(t, |o| o.max(t)));
        for (file, place) in &self.zones {
            // A sensor of a part that is switched off gives an error, a zero or nonsense.
            let Some(t) = root.num::<f32>(file).map(|m| m / 1000.0).filter(|t| *t != 0.0 && (-40.0..=150.0).contains(t)) else { continue };
            let cpu = match place {
                Place::Cpu(n) => Some(*n as usize),
                Place::Core(cluster, core) => self.cores.get(&(*cluster, *core)).copied(),
                _ => None,
            };
            if let Some(c) = cpu.and_then(|c| h.cores.get_mut(c)) {
                hotter(c, t);
            }
            match place {
                Place::Cpu(_) | Place::Core(..) | Place::CpuOther => hotter(&mut h.cpu, t),
                Place::Gpu => hotter(&mut h.gpu, t),
                Place::Npu => hotter(&mut h.npu, t),
                Place::Ram => hotter(&mut h.ram, t),
            }
        }
        h
    }
}

/// Which logical processor is core K of cluster C: by the topology of the kernel, else in the order
/// of the clusters.
fn core_numbers(root: &Root, threads: u32, zones: &[(String, Place)]) -> BTreeMap<(u32, u32), usize> {
    let mut map = BTreeMap::new();
    for cpu in 0..threads {
        let topology = format!("sys/devices/system/cpu/cpu{cpu}/topology");
        let id = |f: &str| root.num::<i64>(&format!("{topology}/{f}")).and_then(|v| u32::try_from(v).ok()).filter(|v| *v < 0xffff);
        if let (Some(cluster), Some(core)) = (id("cluster_id"), id("core_id")) {
            map.insert((cluster, core), cpu as usize);
        }
    }
    if map.len() == threads as usize {
        return map;
    }
    let mut sizes: BTreeMap<u32, u32> = BTreeMap::new();
    for (_, p) in zones {
        if let Place::Core(cluster, core) = p {
            let size = sizes.entry(*cluster).or_default();
            *size = (*size).max(core + 1);
        }
    }
    map.clear();
    if sizes.values().sum::<u32>() == threads {
        let mut first = 0;
        for (cluster, size) in sizes {
            map.extend((0..size).map(|core| ((cluster, core), (first + core) as usize)));
            first += size;
        }
    }
    map
}

// ───────────────────────────── Memory ─────────────────────────────

/// Soldered memory, as the boot loader of a Snapdragon notes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ram {
    /// `LPDDR5X`.
    pub kind: String,
    pub maker: String,
    /// The most it does, MT/s.
    pub max_speed: Option<u32>,
}

pub fn ram(root: &Root) -> Option<Ram> {
    let base = "sys/bus/platform/drivers/qcom-smem";
    let mut found = root.list(base).into_iter().find_map(|d| {
        let read = |f: &str| root.read(&format!("{base}/{d}/{f}")).trim().to_string();
        let ram = Ram {
            kind: read("dram_type"),
            maker: maker(&read("dram_manufacturer_id")).to_string(),
            max_speed: read("dram_max_frequency").parse().ok().and_then(transfers),
        };
        (ram != Ram::default()).then_some(ram)
    });
    // Kernels without these files tell the clocks for debugging.
    if found.as_ref().is_none_or(|r| r.max_speed.is_none()) {
        let max = root.read("sys/kernel/debug/qcom_smem/dram_frequencies").lines().filter_map(|l| l.trim().parse().ok()).max();
        if let Some(speed) = max.and_then(transfers) {
            found.get_or_insert_default().max_speed = Some(speed);
        }
    }
    found
}

/// Two transfers in a period of the clock (Hz → MT/s).
fn transfers(hz: u64) -> Option<u32> {
    (hz > 0).then_some((hz * 2 / 1_000_000) as u32)
}

/// JEDEC's numbers of the makers in mode register 5 of LPDDR memory.
fn maker(id: &str) -> &'static str {
    match id {
        "0x01" => "Samsung",
        "0x06" => "SK hynix",
        "0xff" => "Micron",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_by_name() {
        for (zone, want) in [
            ("cpu0-thermal", Some(Place::Cpu(0))),
            ("cpu7-middle-thermal", Some(Place::Cpu(7))),
            ("cpu-1-0-1-thermal", Some(Place::Core(1, 0))),
            ("cpu0-3-top-thermal", Some(Place::Core(0, 3))),
            ("cpuss-0-1-thermal", Some(Place::CpuOther)),
            ("cpullc-0-0-thermal", Some(Place::CpuOther)),
            ("cpu-thermal", Some(Place::CpuOther)),
            ("gpuss-10-thermal", Some(Place::Gpu)),
            ("gpu-top-thermal", Some(Place::Gpu)),
            ("cdsp1-thermal", Some(Place::Npu)),
            ("nsphmx-3-thermal", Some(Place::Npu)),
            ("ddr-thermal", Some(Place::Ram)),
            ("mem-thermal", Some(Place::Ram)),
            ("aoss0-thermal", None),
            ("battery-thermal", None),
            ("x86_pkg_temp", None),
            ("acpitz", None),
            ("INT3400 Thermal", None),
        ] {
            assert_eq!(place(zone), want, "{zone}");
        }
    }
}
