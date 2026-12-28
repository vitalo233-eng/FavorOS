//! Trees of `/proc` and `/sys` like those of our devices, for the tests: names and values as their
//! device trees and drivers make them.

use crate::npu::State;
use crate::procs::ProcSampler;
use crate::sys::{Root, SysSampler};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

struct Tree<'a>(&'a Path);

impl Tree<'_> {
    fn w(&self, rel: &str, text: &str) {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    fn link(&self, rel: &str, to: &str) {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::create_dir_all(self.0.join(to)).unwrap();
        symlink(self.0.join(to), p).unwrap();
    }
    fn zones(&self, zones: &[(&str, &str)]) {
        for (i, (name, temp)) in zones.iter().enumerate() {
            self.w(&format!("sys/class/thermal/thermal_zone{i}/type"), &format!("{name}\n"));
            self.w(&format!("sys/class/thermal/thermal_zone{i}/temp"), &format!("{temp}\n"));
        }
    }
    /// Processors of a Snapdragon: `clusters` = how many cores each has.
    fn cpus(&self, clusters: &[u32]) {
        let n: u32 = clusters.iter().sum();
        self.w("proc/cpuinfo", &(0..n).map(|i| format!("processor\t: {i}\nCPU implementer\t: 0x51\n\n")).collect::<String>());
        self.w("proc/stat", &format!("cpu  100 0 100 800 0 0 0 0 0 0\n{}", (0..n).map(|i| format!("cpu{i} 10 0 10 80 0 0 0 0 0 0\n")).collect::<String>()));
        self.w("proc/meminfo", "MemTotal:       11800000 kB\nMemFree:         2000000 kB\nMemAvailable:    6000000 kB\nCached:          3000000 kB\n");
        let mut cpu = 0;
        for (c, size) in clusters.iter().enumerate() {
            for k in 0..*size {
                let base = format!("sys/devices/system/cpu/cpu{cpu}");
                self.w(&format!("{base}/topology/cluster_id"), &format!("{c}\n"));
                self.w(&format!("{base}/topology/core_id"), &format!("{k}\n"));
                self.w(&format!("{base}/cpufreq/scaling_cur_freq"), "1804800\n");
                self.w(&format!("sys/devices/system/cpu/cpufreq/policy{cpu}/cpuinfo_max_freq"), "2995200\n");
                cpu += 1;
            }
        }
    }
    /// One cache: `cpus` see it as `index`.
    fn cache(&self, index: u32, level: u32, kind: &str, map: &str, cpus: std::ops::Range<u32>, size: Option<&str>) {
        for cpu in cpus {
            let base = format!("sys/devices/system/cpu/cpu{cpu}/cache/index{index}");
            self.w(&format!("{base}/level"), &format!("{level}\n"));
            self.w(&format!("{base}/type"), &format!("{kind}\n"));
            self.w(&format!("{base}/shared_cpu_map"), &format!("{map}\n"));
            if let Some(s) = size {
                self.w(&format!("{base}/size"), &format!("{s}\n"));
            }
        }
    }
    fn adreno(&self, gpu: &str, gmu: &str) {
        let soc = "sys/firmware/devicetree/base/soc@0";
        self.w(&format!("{soc}/gpu@3d00000/compatible"), &format!("{gpu}\0qcom,adreno\0"));
        self.w(&format!("{soc}/gmu@3d6a000/compatible"), &format!("{gmu}\0qcom,adreno-gmu\0"));
        let dev = "sys/devices/platform/soc@0/3d00000.gpu";
        self.link(&format!("{dev}/of_node"), &format!("{soc}/gpu@3d00000"));
        self.link("sys/class/devfreq/3d00000.gpu", &format!("{dev}/devfreq/3d00000.gpu"));
        self.link(&format!("{dev}/devfreq/3d00000.gpu/device"), dev);
        self.w("sys/class/devfreq/3d00000.gpu/cur_freq", "443000000\n");
        self.w("sys/class/devfreq/3d00000.gpu/min_freq", "220000000\n");
        self.w("sys/class/devfreq/3d00000.gpu/max_freq", "818000000\n");
        // The card is the part that drives the screen; the graphics processor is not below it.
        let screen = "sys/devices/platform/soc@0/ae00000.display-subsystem/ae01000.display-controller";
        for node in ["card0", "renderD128"] {
            self.link(&format!("sys/class/drm/{node}/device"), screen);
        }
        self.link(&format!("{screen}/driver"), "sys/bus/platform/drivers/msm_dpu");
        self.w(&format!("{screen}/uevent"), "DRIVER=msm_dpu\nOF_NAME=display-controller\n");
        self.w("usr/share/hwdata/pci.ids", "0001  SafeNet (wrong ID)\n\t0001  Something\n8086  Intel Corporation\n\t643e  Lunar Lake NPU\n");
    }
    fn gpu_time(&self, us: u64) {
        self.w("sys/devices/platform/soc@0/3d00000.gpu/gpu_busy_time_us", &format!("{us}\n"));
    }
    fn hexagon(&self, state: &str) {
        self.w("sys/class/remoteproc/remoteproc0/name", "adsp\n");
        self.w("sys/class/remoteproc/remoteproc0/state", "running\n");
        self.w("sys/class/remoteproc/remoteproc1/name", "cdsp\n");
        self.w("sys/class/remoteproc/remoteproc1/state", &format!("{state}\n"));
    }
    fn dsp_time(&self, us: u64) {
        self.w("sys/class/misc/fastrpc-cdsp/busy_time_us", &format!("{us}\n"));
    }
    fn ram(&self, maker: &str, hz: &str) {
        let base = "sys/bus/platform/drivers/qcom-smem/soc@0:smem";
        self.w(&format!("{base}/dram_type"), "LPDDR5X\n");
        self.w(&format!("{base}/dram_manufacturer_id"), &format!("{maker}\n"));
        self.w(&format!("{base}/dram_max_frequency"), &format!("{hz}\n"));
    }
    /// A program with an open device: its descriptor and what the kernel tells about it.
    fn program(&self, pid: u32, name: &str, fds: &[(u32, &str, &str)]) {
        let stat = format!("{pid} ({name}) S 1 1 1 0 -1 0 0 0 0 0 50 10 0 0 20 0 4 0 100 0 0");
        self.w(&format!("proc/{pid}/stat"), &stat);
        self.w(&format!("proc/{pid}/cmdline"), &format!("/usr/bin/{name}\0"));
        fs::create_dir_all(self.0.join(format!("proc/{pid}/fd"))).unwrap();
        for (fd, node, info) in fds {
            let _ = symlink(node, self.0.join(format!("proc/{pid}/fd/{fd}")));
            self.w(&format!("proc/{pid}/fdinfo/{fd}"), info);
        }
    }
}

/// Xiaomi 12: Snapdragon 8 Gen 1, our kernel with its patches.
fn cupid(dir: &Path) {
    let t = Tree(dir);
    t.cpus(&[4, 3, 1]);
    t.w("proc/device-tree/compatible", "xiaomi,cupid\0qcom,sm8450\0");
    for i in 0..8 {
        t.cache(0, 1, "Data", &format!("{:02x}", 1 << i), i..i + 1, Some(if i < 4 { "32K" } else { "64K" }));
        t.cache(1, 1, "Instruction", &format!("{:02x}", 1 << i), i..i + 1, Some(if i < 4 { "32K" } else { "64K" }));
    }
    t.cache(2, 2, "Unified", "03", 0..2, Some("512K"));
    t.cache(2, 2, "Unified", "0c", 2..4, Some("512K"));
    for i in 4..8 {
        t.cache(2, 2, "Unified", &format!("{:02x}", 1 << i), i..i + 1, Some(if i < 7 { "512K" } else { "1024K" }));
    }
    t.cache(3, 3, "Unified", "ff", 0..8, Some("6144K"));
    t.zones(&[
        ("aoss0-thermal", "31000"), ("cpu0-thermal", "40100"), ("cpu1-thermal", "40200"), ("cpu2-thermal", "40300"), ("cpu3-thermal", "40400"),
        ("cpuss0-thermal", "42000"), ("cpu4-top-thermal", "44000"), ("cpu4-bottom-thermal", "45000"), ("cpu5-top-thermal", "46000"),
        ("cpu5-bottom-thermal", "45500"), ("cpu6-top-thermal", "43000"), ("cpu6-bottom-thermal", "43500"), ("cpu7-top-thermal", "50000"),
        ("cpu7-middle-thermal", "52000"), ("cpu7-bottom-thermal", "51000"), ("gpu-top-thermal", "39000"), ("gpu-bottom-thermal", "39500"),
        ("cdsp0-thermal", "36000"), ("cdsp1-thermal", "36500"), ("mem-thermal", "38000"), ("modem0-thermal", "70000"), ("battery", "30000"),
    ]);
    t.adreno("qcom,adreno-730.1", "qcom,adreno-gmu-730.1");
    t.gpu_time(1_000_000);
    t.hexagon("running");
    t.dsp_time(500_000);
    t.ram("0x06", "3196000000");
    t.program(900, "favor-comp", &[(9, "/dev/dri/card0", "drm-driver:\tmsm\ndrm-client-id:\t7\ndrm-engine-gpu:\t1000000000 ns\ndrm-total-memory:\t65536 KiB\n")]);
    t.program(901, "favor-cut", &[(5, "/dev/fastrpc-cdsp-secure", "pos:\t0\nfastrpc-busy:\t100000000 ns\n")]);
}

/// Xiaomi Pad 8 Pro: Snapdragon 8 Elite, a kernel from before the patches, its Hexagon asleep.
fn piano(dir: &Path) {
    let t = Tree(dir);
    t.cpus(&[6, 2]);
    t.w("proc/device-tree/compatible", "xiaomi,piano\0qcom,sm8750\0");
    for i in 0..8 {
        t.cache(0, 1, "Data", &format!("{:02x}", 1 << i), i..i + 1, None);
    }
    t.cache(2, 2, "Unified", "3f", 0..6, None);
    t.cache(2, 2, "Unified", "c0", 6..8, None);
    t.zones(&[
        ("aoss-0-thermal", "31000"), ("cpu-0-0-0-thermal", "41000"), ("cpu-0-0-1-thermal", "41500"), ("cpu-0-5-0-thermal", "44000"),
        ("cpu-1-0-0-thermal", "55000"), ("cpu-1-0-1-thermal", "54000"), ("cpu-1-1-0-thermal", "57000"), ("cpuss-0-0-thermal", "48000"),
        ("gpuss-0-thermal", "0"), ("nsphvx-0-thermal", "37000"), ("nsphmx-3-thermal", "37800"), ("ddr-thermal", "39000"),
    ]);
    t.adreno("qcom,adreno-44050001", "qcom,adreno-gmu-830.1");
    t.hexagon("offline");
    t.program(900, "favor-comp", &[(9, "/dev/dri/renderD128", "drm-driver:\tmsm\ndrm-client-id:\t7\ndrm-engine-gpu:\t1000000000 ns\n")]);
}

/// A computer with the neural modules of Intel, AMD and one without a driver.
fn computer(dir: &Path) {
    let t = Tree(dir);
    t.w("proc/cpuinfo", "processor\t: 0\nmodel name\t: Intel(R) Core(TM) Ultra 7 258V\n\n");
    t.w("proc/stat", "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 10 0 10 80 0 0 0 0 0 0\n");
    t.w("usr/share/hwdata/pci.ids", "8086  Intel Corporation\n\t643e  Lunar Lake NPU\n");
    t.zones(&[("acpitz", "27800"), ("INT3400 Thermal", "20000"), ("x86_pkg_temp", "61000")]);
    t.w("sys/class/hwmon/hwmon3/name", "coretemp\n");
    t.w("sys/class/hwmon/hwmon3/temp1_input", "61000\n");
    for (i, pci, vendor, device, driver) in [("accel0", "0000:00:0b.0", "0x8086", "0x643e", "intel_vpu"), ("accel1", "0000:c6:00.1", "0x1022", "0x17f0", "amdxdna")] {
        let dev = format!("sys/devices/pci0000:00/{pci}");
        t.link(&format!("sys/class/accel/{i}/device"), &dev);
        t.link(&format!("sys/bus/pci/devices/{pci}"), &dev);
        t.link(&format!("{dev}/driver"), &format!("sys/bus/pci/drivers/{driver}"));
        t.w(&format!("{dev}/vendor"), &format!("{vendor}\n"));
        t.w(&format!("{dev}/device"), &format!("{device}\n"));
    }
    let intel = "sys/devices/pci0000:00/0000:00:0b.0";
    t.w(&format!("{intel}/npu_busy_time_us"), "1000000\n");
    t.w(&format!("{intel}/npu_memory_utilization"), "268435456\n");
    t.w(&format!("{intel}/npu_current_frequency_mhz"), "1950\n");
    t.w(&format!("{intel}/npu_max_frequency_mhz"), "1950\n");
    let amd = "sys/devices/pci0000:00/0000:c6:00.1";
    t.w(&format!("{amd}/vbnv"), "NPU Strix Halo\n");
    t.w(&format!("{amd}/fw_version"), "1.1.2.64\n");
    t.w("sys/bus/pci/devices/0000:00:0c.0/vendor", "0x8086\n");
    t.w("sys/bus/pci/devices/0000:00:0c.0/device", "0x7d1d\n");
    t.program(50, "model", &[(3, "/dev/accel/accel1", "drm-driver:\tamdxdna_accel_driver\ndrm-client-id:\t4\ndrm-pdev:\t0000:c6:00.1\ndrm-engine-npu:\t1000000000 ns\ndrm-total-memory:\t1024 KiB\n")]);
}

fn made(make: fn(&Path)) -> (tempfile::TempDir, Root) {
    let d = tempfile::tempdir().unwrap();
    make(d.path());
    let root = Root(d.path().to_path_buf());
    (d, root)
}

#[test]
fn xiaomi_12_tells_everything() {
    let (d, root) = made(cupid);
    let mut s = SysSampler::new(root.clone());
    let mut p = ProcSampler::new(root);
    assert_eq!(s.info.model, "Qualcomm Snapdragon 8 Gen 1");
    let kib = |k: u64| k * 1024;
    assert_eq!(s.info.caches, vec![("L1".into(), kib(4 * 64 + 4 * 128)), ("L2".into(), kib(2 * 512 + 3 * 512 + 1024)), ("L3".into(), kib(6144))]);
    let a = s.sample();
    p.sample();
    assert_eq!(a.cpu.core_temp, [40.1, 40.2, 40.3, 40.4, 45.0, 46.0, 43.5, 52.0].map(Some).to_vec());
    assert_eq!(a.cpu.temp, Some(52.0));
    assert_eq!((a.mem.temp, a.gpus[0].temp, a.npus[0].temp), (Some(38.0), Some(39.5), Some(36.5)));
    let ram = a.mem.soldered.unwrap();
    assert_eq!((ram.kind.as_str(), ram.maker.as_str(), ram.max_speed), ("LPDDR5X", "SK hynix", Some(6392)));
    let g = &a.gpus[0];
    assert_eq!((g.name.as_str(), g.sclk_mhz, g.freq_max_mhz), ("Qualcomm Adreno 730", Some(443), Some(818)));
    assert_eq!((g.pci.as_str(), g.ids.as_str(), g.busy), ("", "", None));
    assert_eq!((a.npus.len(), a.npus[0].name.as_str(), a.npus[0].state, a.npus[0].busy), (1, "Qualcomm Hexagon V69", State::Running, None));

    // A while later: the graphics worked half of it, the Hexagon a quarter.
    let t = Tree(d.path());
    let start = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(400));
    let us = start.elapsed().as_micros() as u64;
    t.gpu_time(1_000_000 + us / 2);
    t.dsp_time(500_000 + us / 4);
    t.program(900, "favor-comp", &[(9, "/dev/dri/card0", &format!("drm-driver:\tmsm\ndrm-client-id:\t7\ndrm-engine-gpu:\t{} ns\ndrm-total-memory:\t65536 KiB\n", 1_000_000_000 + us * 500))]);
    t.program(901, "favor-cut", &[(5, "/dev/fastrpc-cdsp-secure", &format!("pos:\t0\nfastrpc-busy:\t{} ns\n", 100_000_000 + us * 250))]);
    let b = s.sample();
    let procs = p.sample();
    let near = |v: Option<f32>, want: f32| assert!((v.unwrap() - want).abs() < want * 0.25, "{v:?} {want}");
    near(b.gpus[0].busy, 50.0);
    near(b.npus[0].busy, 25.0);
    let used = &p.cards[&b.gpus[0].device];
    assert_eq!((used.procs[0].0, used.procs[0].2), (900, 64 << 20));
    near(Some(used.engines[0].1), 50.0);
    near(Some(p.cards[&b.npus[0].card].procs[0].1), 25.0);
    // The neural module is not counted as graphics.
    near(procs.iter().find(|p| p.pid == 900).unwrap().gpu, 50.0);
    assert_eq!(procs.iter().find(|p| p.pid == 901).unwrap().gpu, None);
}

#[test]
fn what_the_pad_does_not_tell_is_not_shown() {
    let (d, root) = made(piano);
    let mut s = SysSampler::new(root.clone());
    assert_eq!(s.info.model, "Qualcomm Snapdragon 8 Elite");
    assert!(s.info.caches.is_empty());
    let a = s.sample();
    // Cluster 1 begins with processor 6; cores without a sensor stay without a number.
    assert_eq!(a.cpu.core_temp, vec![Some(41.5), None, None, None, None, Some(44.0), Some(55.0), Some(57.0)]);
    assert_eq!((a.cpu.temp, a.mem.temp, a.gpus[0].temp), (Some(57.0), Some(39.0), None));
    assert_eq!((a.gpus[0].name.as_str(), a.mem.soldered), ("Qualcomm Adreno 830", None));
    let n = &a.npus[0];
    assert_eq!((n.name.as_str(), n.state, n.busy, n.temp), ("Qualcomm Hexagon V79", State::Off, None, Some(37.8)));
    // The kernel does not count the time of the graphics: the programs' own counters do.
    let mut p = ProcSampler::new(root.clone());
    p.sample();
    assert_eq!(p.cards[&a.gpus[0].device].procs[0].0, 900);
    // Kernel without topology: the names of the sensors tell the clusters when they name all cores.
    let _ = fs::remove_dir_all(d.path().join("sys/devices/system/cpu"));
    let t = Tree(d.path());
    t.zones(&(0..6).map(|k| (format!("cpu-0-{k}-0-thermal"), "40000")).chain([("cpu-1-0-0-thermal".into(), "55000"), ("cpu-1-1-0-thermal".into(), "57000")]).collect::<Vec<_>>().iter().map(|(a, b)| (a.as_str(), *b)).collect::<Vec<_>>());
    let c = SysSampler::new(root).sample().cpu.core_temp;
    assert_eq!((c[5], c[6], c[7]), (Some(40.0), Some(55.0), Some(57.0)));
}

#[test]
fn neural_modules_of_computers() {
    let (d, root) = made(computer);
    let mut s = SysSampler::new(root.clone());
    let a = s.sample();
    // The processor's own sensor and no zone in its place.
    assert_eq!((a.cpu.temp, a.cpu.core_temp), (Some(61.0), vec![None]));
    assert_eq!((a.mem.soldered, a.mem.temp), (None, None));
    assert!(a.gpus.is_empty());
    let all: Vec<(&str, State, &str)> = a.npus.iter().map(|n| (n.name.as_str(), n.state, n.ids.as_str())).collect();
    assert_eq!(all, vec![("Intel Lunar Lake NPU", State::Running, "8086:643e"), ("AMD NPU Strix Halo", State::Running, "1022:17f0"), ("Intel NPU", State::NoDriver, "8086:7d1d")]);
    let intel = &a.npus[0];
    assert_eq!((intel.mem, intel.clock_mhz, intel.clock_max_mhz, intel.temp), (Some(256 << 20), Some(1950), Some(1950), None));
    assert_eq!(a.npus[1].firmware, "1.1.2.64");
    let mut p = ProcSampler::new(root);
    p.sample();
    let start = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let us = start.elapsed().as_micros() as u64;
    let t = Tree(d.path());
    t.w("sys/devices/pci0000:00/0000:00:0b.0/npu_busy_time_us", &(1_000_000 + us / 2).to_string());
    t.w("proc/50/fdinfo/3", &format!("drm-driver:\tamdxdna_accel_driver\ndrm-client-id:\t4\ndrm-pdev:\t0000:c6:00.1\ndrm-engine-npu:\t{} ns\n", 1_000_000_000 + us * 800));
    let busy = s.sample().npus[0].busy.unwrap();
    assert!((busy - 50.0).abs() < 12.0, "{busy}");
    assert_eq!(p.sample().iter().find(|p| p.pid == 50).unwrap().gpu, None);
    assert!(p.cards["0000:c6:00.1"].engines[0].1 > 60.0);
}

/// `FAVOR_TREES=dir cargo test -p favor-monitor write_trees -- --ignored`, then
/// `FAVOR_SHOTS_ROOT=dir/cupid favor-monitor --screenshots …`.
#[test]
#[ignore]
fn write_trees() {
    let dir = std::path::PathBuf::from(std::env::var_os("FAVOR_TREES").expect("FAVOR_TREES"));
    for (name, make) in [("cupid", cupid as fn(&Path)), ("piano", piano), ("computer", computer)] {
        fs::create_dir_all(dir.join(name)).unwrap();
        make(&dir.join(name));
    }
}

/// What this computer tells: `cargo test -p favor-monitor this_computer -- --ignored --nocapture`.
#[test]
#[ignore]
fn this_computer() {
    let mut s = SysSampler::new(Root::default());
    s.sample();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let a = s.sample();
    println!("{:?}\n{:?}\n{:?}\n{:?} {:?}\n{:#?}\n{:?}", s.info, a.cpu.temp, a.cpu.core_temp, a.mem.soldered, a.mem.dimms, a.gpus, a.npus);
}
