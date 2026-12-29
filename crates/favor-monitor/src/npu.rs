//! Neural modules: of Intel Core Ultra (`intel_vpu`), AMD Ryzen AI (`amdxdna`) and others with an
//! `accel` device, and the Hexagon of a Snapdragon, which the kernel knows as the processor "cdsp".

use crate::sys::{gpu_marketing_name, pci_name, Root};
use std::collections::HashMap;
use std::fs;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum State {
    #[default]
    Running,
    /// Its firmware is not started.
    Off,
    /// The device is there, no driver took it.
    NoDriver,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Npu {
    /// `accel0`, `cdsp`, a PCI address for one without a driver.
    pub id: String,
    /// How [`crate::procs::ProcSampler`] calls it among the devices of programs.
    pub card: String,
    pub name: String,
    pub driver: String,
    pub state: State,
    /// Time it has worked since the start, µs, when the kernel counts it.
    pub busy_us: Option<u64>,
    pub busy: Option<f32>,
    pub mem: Option<u64>,
    pub clock_mhz: Option<u32>,
    pub clock_max_mhz: Option<u32>,
    pub temp: Option<f32>,
    pub pci: String,
    pub ids: String,
    pub firmware: String,
    /// Programs on it: (pid, busy %, memory bytes), busiest first.
    pub procs: Vec<(u32, Option<f32>, u64)>,
}

/// Ids of the modules that the drivers of Linux know: shown also when there is no driver.
const KNOWN: [(&str, &[&str]); 2] = [
    ("8086", &["7d1d", "ad1d", "643e", "b03e", "fd3e", "d71d"]),
    ("1022", &["1502", "17f0", "17f2", "17f3", "1b0b", "1b0c"]),
];

pub fn list(root: &Root, names: &mut HashMap<String, String>) -> Vec<Npu> {
    let mut out = accel(root, names);
    out.extend(without_driver(root, names));
    out.extend(hexagon(root));
    out
}

fn link(root: &Root, rel: &str) -> String {
    fs::read_link(root.path(rel)).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default()
}

/// Vendor and device of a PCI device, without `0x`.
fn ids(root: &Root, dev: &str) -> (String, String) {
    let hex = |f: &str| root.read(&format!("{dev}/{f}")).trim().trim_start_matches("0x").to_ascii_lowercase();
    (hex("vendor"), hex("device"))
}

fn name(root: &Root, names: &mut HashMap<String, String>, dev: &str, card: &str, driver: &str) -> String {
    names
        .entry(format!("npu:{card}"))
        .or_insert_with(|| {
            let (vendor, device) = ids(root, dev);
            // AMD's driver knows the exact one: `NPU Strix Halo`.
            let own = root.read(&format!("{dev}/vbnv"));
            if !own.trim().is_empty() {
                return gpu_marketing_name(&vendor.replace("1022", "1002"), "", own.trim());
            }
            pci_name(root, &vendor, &device).unwrap_or_else(|| match vendor.as_str() {
                "8086" => "Intel NPU".into(),
                "1022" => "AMD NPU".into(),
                _ => driver.to_string(),
            })
        })
        .clone()
}

fn accel(root: &Root, names: &mut HashMap<String, String>) -> Vec<Npu> {
    root.list("sys/class/accel")
        .into_iter()
        .filter(|n| n.starts_with("accel"))
        .map(|id| {
            let dev = format!("sys/class/accel/{id}/device");
            let (driver, card) = (link(root, &format!("{dev}/driver")), link(root, &dev));
            let (vendor, device) = ids(root, &dev);
            let version = root.read(&format!("{dev}/fw_version")).trim().to_string();
            Npu {
                name: name(root, names, &dev, &card, &driver),
                busy_us: root.num(&format!("{dev}/npu_busy_time_us")),
                mem: root.num(&format!("{dev}/npu_memory_utilization")),
                clock_mhz: root.num(&format!("{dev}/npu_current_frequency_mhz")),
                clock_max_mhz: root.num(&format!("{dev}/npu_max_frequency_mhz")).filter(|m| *m > 0),
                pci: if vendor.is_empty() { String::new() } else { card.clone() },
                ids: if vendor.is_empty() { String::new() } else { format!("{vendor}:{device}") },
                firmware: version,
                id,
                card,
                driver,
                ..Default::default()
            }
        })
        .collect()
}

fn without_driver(root: &Root, names: &mut HashMap<String, String>) -> Vec<Npu> {
    root.list("sys/bus/pci/devices")
        .into_iter()
        .filter_map(|pci| {
            let dev = format!("sys/bus/pci/devices/{pci}");
            let (vendor, device) = ids(root, &dev);
            if !KNOWN.iter().any(|(v, d)| *v == vendor && d.contains(&device.as_str())) || !link(root, &format!("{dev}/driver")).is_empty() {
                return None;
            }
            Some(Npu { name: name(root, names, &dev, &pci, ""), id: pci.clone(), card: pci.clone(), state: State::NoDriver, ids: format!("{vendor}:{device}"), pci, ..Default::default() })
        })
        .collect()
}

fn hexagon(root: &Root) -> Option<Npu> {
    let base = root
        .list("sys/class/remoteproc")
        .into_iter()
        .map(|r| format!("sys/class/remoteproc/{r}"))
        .find(|r| root.read(&format!("{r}/name")).trim() == "cdsp")?;
    let running = root.read(&format!("{base}/state")).trim() == "running";
    let compatible = root.read("proc/device-tree/compatible");
    let version = [("qcom,sm8450", " V69"), ("qcom,sm8650", " V75"), ("qcom,sm8750", " V79"), ("qcom,kaanapali", " V81")]
        .into_iter()
        .find(|(c, _)| compatible.split('\0').any(|x| x == *c))
        .map_or("", |(_, v)| v);
    let door = "sys/class/misc/fastrpc-cdsp";
    Some(Npu {
        id: "cdsp".into(),
        card: FASTRPC.into(),
        name: format!("Qualcomm Hexagon{version}"),
        driver: if root.path(door).exists() { "fastrpc".into() } else { String::new() },
        state: if running { State::Running } else { State::Off },
        busy_us: root.num(&format!("{door}/busy_time_us")).filter(|_| running),
        ..Default::default()
    })
}

/// The Hexagon among the devices of programs: `/dev/fastrpc-cdsp` and `-secure` are two doors to it.
pub const FASTRPC: &str = "fastrpc-cdsp";
