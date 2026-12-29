//! Native hardware support for Lenovo Legion Tab Gen 5 / Legion Y700 5th Gen
//! (`TB323FU`, Qualcomm Snapdragon 8 Elite Gen 5 / SM8850 "kaanapali", board "baldur").
//!
//! Activated automatically at boot only when `/proc/device-tree/compatible` identifies
//! `lenovo,tb323fu` or `lenovo,baldur`. Zero overhead on PC / x86_64 hosts.
//!
//! Hardware bring-up & safety tasks ported directly from `joonhoekim/tb323fu-linux`:
//! - Deterministic per-install Wi-Fi MAC (`ath12k`) and Bluetooth BDADDR from `/etc/machine-id`
//! - ADSP & CDSP remoteproc bring-up (modem `mpss` is strictly left off to prevent SoC crash dump)
//! - Safe Awinic `aw882xx` speaker attenuation (`159` at boot) + continuous PipeWire LADSPA
//!   protection guard (raises gain to `21` ONLY while `effect_input.speakers` is live, and drops
//!   back to `159` immediately if PipeWire exits)
//! - GPU devfreq 160 MHz floor (smooth 120 Hz compositing), USB SDP 900 mA charge limit,
//!   PCIe/USB wakeup hygiene, `/dev/dma_heap/system` permissions, USB-C dual-port routing (`gpio30`)
//! - Emergency return-to-Android chord watcher (`Vol+` + `Vol-` 10 s → `back-to-android`)

use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const SAFE_SPEAKER_ATTEN: u32 = 159;
const PROTECTED_SPEAKER_ATTEN: u32 = 21;
const PROTECTED_SINK_NAME: &str = "effect_input.speakers";
const RAW_SINK_NAME: &str = "alsa_output.platform-sound.HiFi__Speaker__sink";

pub use favor_config::board::is_tb323fu;

/// Derives a stable, locally-administered unicast MAC address from `machine_id` and `label`
/// using the exact same SHA-256 + bit-masking convention as `tb323fu-gen-ids`
/// (MSB bit 1 set, bit 0 clear).
pub fn derive_local_mac(label: &str, machine_id: &str) -> String {
    let mut input = Vec::with_capacity(label.len() + 1 + machine_id.len());
    input.extend_from_slice(label.as_bytes());
    input.push(b':');
    input.extend_from_slice(machine_id.as_bytes());
    let digest = sha256(&input);
    let mut bytes = [0u8; 6];
    bytes.copy_from_slice(&digest[..6]);
    bytes[0] = (bytes[0] | 0x02) & 0xfe;
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    )
}

/// Minimal FIPS 180-4 SHA-256 (zero external crate dependencies, matches `sha256sum`).
fn sha256(msg: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    let mut padded = msg.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Reads `SPEAKER_ATTEN` and `SPEAKER_ATTEN_PROTECTED` overrides from `/etc/tb323fu/audio.conf`.
fn read_audio_conf() -> (u32, u32) {
    let mut safe = SAFE_SPEAKER_ATTEN;
    let mut prot = PROTECTED_SPEAKER_ATTEN;
    if let Ok(text) = fs::read_to_string("/etc/tb323fu/audio.conf") {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().trim_matches('"').trim_matches('\'');
                if let Ok(n) = v.parse::<u32>() {
                    match k.trim() {
                        "SPEAKER_ATTEN" => safe = n,
                        "SPEAKER_ATTEN_PROTECTED" => prot = n,
                        _ => {}
                    }
                }
            }
        }
    }
    (safe, prot)
}

/// Full early-boot TB323FU hardware bring-up inside `favor-init` Stage 2.
pub fn early_bringup() {
    if !is_tb323fu() {
        return;
    }
    println!("[favor-init] Обнаружен планшет Lenovo Legion Y700 Gen 5 (TB323FU / SM8850) — активация аппаратной поддержки");

    spawn_qrtr_ns();
    load_usb_input_modules();
    tune_sysfs_hardware();
    route_usb_port();
    spawn_emergency_key_watcher();

    // Never block PID 1 on slow/unready firmware or Bluetooth management sockets:
    // bring up ADSP/CDSP + fastrpc + hexagonrpcd (SSC sensor hub) + safe speaker defaults in background.
    std::thread::spawn(|| {
        start_dsps();
        load_fastrpc_and_trigger();
        // The common way (sensor_hub.rs) where the image has the settings of the sensors.
        if favor_sys::sensor_hub::of_this_device().is_none() {
            spawn_hexagonrpcd();
        }
        for _ in 0..20 {
            if find_tb323fu_sound_card().is_some() {
                apply_safe_audio_defaults();
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

/// Wi-Fi and Bluetooth with this installation's own addresses. Called once `/etc/machine-id` is its
/// own (`apply_machine_id`): from the image's shared one every tablet would get the same addresses.
pub fn radio_bringup() {
    if !is_tb323fu() {
        return;
    }
    ensure_device_ids();
    // Taken again with the address when udev loaded it earlier.
    let _ = Command::new("modprobe").args(["-q", "-r", "ath12k_wifi7"]).stderr(Stdio::null()).status();
    let _ = Command::new("modprobe").args(["-q", "ath12k_wifi7"]).stderr(Stdio::null()).status();
    std::thread::spawn(apply_bt_address);
}

/// Preloads modular USB HID & hub/adapter drivers so USB-C keyboards, mice, and hubs
/// work immediately on both USB-C ports (TB323FU builds `usbhid` and `hid-generic` as modules).
fn load_usb_input_modules() {
    let modprobe = if Path::new("/sbin/modprobe").is_file() {
        "/sbin/modprobe"
    } else if Path::new("/usr/sbin/modprobe").is_file() {
        "/usr/sbin/modprobe"
    } else {
        return;
    };
    let _ = Command::new(modprobe)
        .args([
            "-a",
            "-q",
            "usbhid",
            "hid-generic",
            "hid-multitouch",
            "usb-storage",
            "cdc_ether",
            "r8152",
            "ax88179_178a",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Loads `fastrpc` (modular on TB323FU) after ADSP starts so `/dev/fastrpc-adsp-secure`
/// appears and udev tags it with `IIO_SENSOR_PROXY_TYPE` + `ACCEL_MOUNT_MATRIX`.
fn load_fastrpc_and_trigger() {
    let modprobe = if Path::new("/sbin/modprobe").is_file() {
        "/sbin/modprobe"
    } else if Path::new("/usr/sbin/modprobe").is_file() {
        "/usr/sbin/modprobe"
    } else {
        return;
    };
    let _ = Command::new(modprobe)
        .args(["-q", "fastrpc"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("udevadm")
        .args(["trigger", "--subsystem-match=rpmsg", "--subsystem-match=misc"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("udevadm")
        .args(["settle", "--timeout=5"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// The filter of this tablet's speakers is in the common image. A card of another board can have the
/// same name ("sound"), and would get the filter and the loudness made for these speakers.
pub fn drop_speaker_filter_elsewhere() {
    if is_tb323fu() {
        return;
    }
    for f in [
        "/usr/share/pipewire/pipewire.conf.d/60-tb323fu-speakers.conf",
        "/usr/share/wireplumber/wireplumber.conf.d/60-tb323fu-speaker-raw.conf",
    ] {
        let _ = fs::remove_file(f);
    }
}

/// Starts Qualcomm QRTR nameservice (`qrtr-ns -f`) required by libssc/QMI sensor & DSP IPC.
fn spawn_qrtr_ns() {
    if !Path::new("/usr/bin/qrtr-ns").is_file() {
        return;
    }
    std::thread::spawn(|| loop {
        let _ = Command::new("/usr/bin/qrtr-ns")
            .arg("-f")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        std::thread::sleep(Duration::from_secs(2));
    });
}

/// Starts `hexagonrpcd` for Qualcomm ADSP SSC sensors once `/dev/fastrpc-adsp-secure` is ready.
fn spawn_hexagonrpcd() {
    let bin = if Path::new("/usr/local/libexec/hexagonrpc/hexagonrpcd").is_file() {
        "/usr/local/libexec/hexagonrpc/hexagonrpcd"
    } else if Path::new("/usr/libexec/hexagonrpc/hexagonrpcd").is_file() {
        "/usr/libexec/hexagonrpc/hexagonrpcd"
    } else if Path::new("/usr/bin/hexagonrpcd").is_file() {
        "/usr/bin/hexagonrpcd"
    } else {
        return;
    };
    let sensors_dir = Path::new("/var/lib/tb323fu/sensors");
    if !sensors_dir.is_dir() {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..40 {
            if Path::new("/dev/fastrpc-adsp-secure").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if !Path::new("/dev/fastrpc-adsp-secure").exists() {
            return;
        }
        loop {
            let mut cmd = Command::new(bin);
            cmd.args(["-f", "/dev/fastrpc-adsp-secure", "-d", "adsp", "-s", "-R", "/var/lib/tb323fu/sensors"])
                .env(
                    "LD_LIBRARY_PATH",
                    "/usr/local/lib/aarch64-linux-gnu:/usr/local/lib:/usr/lib/aarch64-linux-gnu",
                )
                .stdin(Stdio::null());
            let _ = fs::create_dir_all("/var/log/services");
            if let Ok(f) = OpenOptions::new().create(true).append(true).open("/var/log/services/hexagonrpcd.log") {
                if let Ok(f2) = f.try_clone() {
                    cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
                }
            } else {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }
            let _ = cmd.status();
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}

/// Generates persistent `/etc/tb323fu/bt-address` and `/etc/modprobe.d/tb323fu-wlan-mac.conf`
/// on first boot (never overwriting factory values copied into `/etc/tb323fu/`).
fn ensure_device_ids() {
    let Some(machine_id) = fs::read_to_string("/etc/machine-id")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return;
    };

    let _ = fs::create_dir_all("/etc/tb323fu");
    let bt_file = Path::new("/etc/tb323fu/bt-address");
    if !bt_file.exists() {
        let bt = derive_local_mac("tb323fu-bt", &machine_id).to_ascii_uppercase();
        let _ = fs::write(bt_file, format!("{bt}\n"));
    }

    let wlan_conf = Path::new("/etc/modprobe.d/tb323fu-wlan-mac.conf");
    if !wlan_conf.exists() {
        let _ = fs::create_dir_all("/etc/modprobe.d");
        let wlan = derive_local_mac("tb323fu-wlan", &machine_id);
        let _ = fs::write(wlan_conf, format!("options ath12k macaddr={wlan}\n"));
    }
}

/// Opens a device or kernel setting to one group of `/etc/group` (not to every program).
fn give_to_group(path: &str, group: &str, mode: u32) {
    let gid = fs::read_to_string("/etc/group").ok().and_then(|g| {
        g.lines().find_map(|l| {
            let mut f = l.split(':');
            (f.next()? == group).then(|| f.nth(1)?.parse::<u32>().ok())?
        })
    });
    if gid.is_some_and(|g| std::os::unix::fs::chown(path, None, Some(g)).is_ok()) {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
}

/// Applies non-udev-dependent sysfs hardware tuning:
/// - Adreno 840 GPU devfreq floor (160 MHz) to prevent 120 Hz compositing stutter
/// - USB SDP input current limit (900 mA instead of 500 mA default)
/// - `/dev/dma_heap/system` group/mode for libcamera software ISP
/// - Disables PCIe Wi-Fi / USB wakeup sources that spuriously wake from s2idle
fn tune_sysfs_hardware() {
    // GPU devfreq 160 MHz floor
    if let Ok(rd) = fs::read_dir("/sys/class/devfreq") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.contains("gpu") {
                let _ = fs::write(e.path().join("min_freq"), "160000000\n");
            }
        }
    }
    // USB SDP 900 mA charge current limit
    let usb_ps = Path::new("/sys/class/power_supply/qcom-battmgr-usb");
    if usb_ps.is_dir() {
        let _ = fs::write(usb_ps.join("input_current_limit"), "900000\n");
    }
    // /dev/dma_heap/system permissions for camera stack
    if Path::new("/dev/dma_heap/system").exists() {
        give_to_group("/dev/dma_heap/system", "video", 0o660);
    }
    // Allow desktop user (favor-settings) to switch ARM64 cpufreq power profiles.
    if let Ok(rd) = fs::read_dir("/sys/devices/system/cpu/cpufreq") {
        for e in rd.flatten() {
            let gov = e.path().join("scaling_governor");
            if gov.is_file() {
                give_to_group(&gov.to_string_lossy(), "sudo", 0o664);
            }
        }
    }
    // Disable Wi-Fi PCIe wakeup (no WoWLAN)
    let pcie_wake = Path::new("/sys/bus/pci/devices/0000:00:00.0/power/wakeup");
    if pcie_wake.exists() {
        let _ = fs::write(pcie_wake, "disabled\n");
    }
}

/// Starts Qualcomm ADSP and CDSP remoteprocs once `/lib/firmware/qcom/kaanapali/lenovo/baldur/`
/// is available. Strictly skips `mpss` (modem) because starting it resets this Wi-Fi-only tablet.
fn start_dsps() {
    let fw_dir = Path::new("/lib/firmware/qcom/kaanapali/lenovo/baldur");
    let Ok(rd) = fs::read_dir("/sys/class/remoteproc") else {
        return;
    };
    let entries: Vec<_> = rd.flatten().collect();
    for want in ["adsp", "cdsp"] {
        if !fw_dir.join(format!("{want}.mbn")).is_file() {
            continue;
        }
        for e in &entries {
            let name = fs::read_to_string(e.path().join("name"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if name != want {
                continue;
            }
            let state = fs::read_to_string(e.path().join("state"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if state != "running" {
                let _ = fs::write(e.path().join("state"), "start\n");
            }
        }
    }
}

/// Routes the single dwc3 USB controller to whichever USB-C port is active (`gpio30`).
fn route_usb_port() {
    let script = Path::new("/usr/libexec/tb323fu/tb323fu-usb-port");
    if script.is_file() {
        let _ = Command::new(script)
            .arg("boot")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// Gives the Bluetooth controller its public address: the Qualcomm WCN7860 has none of its own and
/// stays "unconfigured", invisible to bluetoothd, until it gets one. bluetoothd then turns it on.
fn apply_bt_address() {
    let out = Command::new("/usr/bin/favor-device")
        .args(["bt-address", "/etc/tb323fu/bt-address"])
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => println!("[favor-init] TB323FU: {}", String::from_utf8_lossy(&o.stdout).trim()),
        Ok(o) => eprintln!("[favor-init] TB323FU: {}", String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => eprintln!("[favor-init] TB323FU: favor-device: {e}"),
    }
}

fn find_tb323fu_sound_card() -> Option<String> {
    let cards = fs::read_to_string("/proc/asound/cards").ok()?;
    for line in cards.lines() {
        if line.contains("LENOVO") || line.contains("TB323FU") {
            return line.split_whitespace().next().map(str::to_string);
        }
    }
    None
}

fn set_aw_attenuation(card: &str, atten: u32) -> bool {
    let val = atten.to_string();
    let ok0 = Command::new("amixer")
        .args(["-q", "-c", card, "cset", "name=aw_dev_0_volume", &val])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let ok1 = Command::new("amixer")
        .args(["-q", "-c", card, "cset", "name=aw_dev_1_volume", &val])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok0 && ok1
}

/// Initializes speaker/DP/mic mixer routes and forces safe speaker attenuation (`159`, -16 dB).
fn apply_safe_audio_defaults() {
    let Some(card) = find_tb323fu_sound_card() else {
        return;
    };
    let script = Path::new("/usr/libexec/tb323fu/tb323fu-audio-defaults");
    if script.is_file() {
        let _ = Command::new(script)
            .arg(&card)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        let (safe, _) = read_audio_conf();
        let _ = set_aw_attenuation(&card, safe);
    }
}

/// Continuously guards the Awinic `aw882xx` speaker amplifiers:
/// - Keeps attenuation at safe boot value (`159`) until PipeWire's LADSPA protection filter
///   sink (`effect_input.speakers`) is confirmed active.
/// - Sets `default.configured.audio.sink` to `effect_input.speakers` when default/raw.
/// - Opens gain to `SPEAKER_ATTEN_PROTECTED` (`21`) ONLY while `effect_input.speakers` exists.
/// - Immediately drops back to safe `159` if PipeWire stops or the filter sink disappears.
pub fn spawn_speaker_protection_guard(pw_socket: &'static str) {
    if !is_tb323fu() {
        return;
    }
    std::thread::spawn(move || {
        let (safe_atten, prot_atten) = read_audio_conf();
        let mut guarded: Option<i32> = None;
        let mut settle = 0u32;
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let Some(card) = find_tb323fu_sound_card() else {
                guarded = None;
                continue;
            };
            // The filter lives inside the PipeWire daemon: as long as that same process is there, so
            // is the filter. Asking PipeWire every two seconds would keep the tablet awake.
            if let Some(pid) = guarded {
                if peer_pid(pw_socket) == Some(pid) {
                    if settle > 0 {
                        // The mixer defaults of the card may arrive after us and close the gain again.
                        settle -= 1;
                        let _ = set_aw_attenuation(&card, prot_atten);
                    }
                    continue;
                }
                let _ = set_aw_attenuation(&card, safe_atten);
                guarded = None;
                eprintln!(
                    "[favor-init] TB323FU: фильтр PipeWire недоступен — возврат безопасного ослабления aw882xx={safe_atten}"
                );
            }

            let Some(pid) = peer_pid(pw_socket) else { continue };
            let nodes = pw_nodes(pw_socket);
            let (Some(_), Some(raw)) = (node_id(&nodes, PROTECTED_SINK_NAME), node_id(&nodes, RAW_SINK_NAME)) else {
                continue;
            };
            // Ensure protected sink is selected as default output if raw/unset.
            let cur = Command::new("pw-metadata")
                .args(["0", "default.configured.audio.sink"])
                .env("PIPEWIRE_REMOTE", pw_socket)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            if cur.is_empty() || cur.contains("HiFi__Speaker__sink") || !cur.contains("\"name\":") {
                let _ = Command::new("pw-metadata")
                    .args([
                        "0",
                        "default.configured.audio.sink",
                        &format!("{{\"name\":\"{PROTECTED_SINK_NAME}\"}}"),
                    ])
                    .env("PIPEWIRE_REMOTE", pw_socket)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            // WirePlumber starts every card at 40 % (-24 dB). The filter's own volume is the one
            // people turn, and its limiter is set for full scale here.
            let _ = Command::new("wpctl")
                .args(["set-volume", &raw.to_string(), "1.0"])
                .env("PIPEWIRE_REMOTE", pw_socket)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if set_aw_attenuation(&card, prot_atten) {
                guarded = Some(pid);
                settle = 5;
                println!(
                    "[favor-init] TB323FU: защита динамиков PipeWire активна ({PROTECTED_SINK_NAME}), усиление aw882xx={prot_atten}"
                );
            }
        }
    });
}

/// The process at the other end of a Unix socket.
pub fn peer_pid(socket: &str) -> Option<i32> {
    use std::os::fd::AsRawFd;
    let s = std::os::unix::net::UnixStream::connect(socket).ok()?;
    // SAFETY: an all-zero ucred is valid; the kernel fills at most `len` bytes of it.
    unsafe {
        let mut c: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut c).cast(), &mut len);
        (r == 0 && c.pid > 0).then_some(c.pid)
    }
}

fn pw_nodes(socket: &str) -> String {
    Command::new("pw-cli")
        .args(["ls", "Node"])
        .env("PIPEWIRE_REMOTE", socket)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The number of the node called `name` in the output of `pw-cli ls Node`.
fn node_id(list: &str, name: &str) -> Option<u32> {
    let wanted = format!("node.name = \"{name}\"");
    let mut id = None;
    for line in list.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("id ") {
            id = rest.split(',').next().and_then(|n| n.trim().parse().ok());
        } else if line == wanted {
            return id;
        }
    }
    None
}

/// Spawns the `Vol+` + `Vol-` 10-second emergency return-to-Android daemon.
fn spawn_emergency_key_watcher() {
    let script = Path::new("/usr/libexec/tb323fu/tb323fu-emergency-key");
    if script.is_file() {
        let _ = Command::new(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_are_found_by_name() {
        let list = "\tid 31, type PipeWire:Interface:Node/3\n \t\tobject.serial = \"31\"\n \t\tnode.name = \"Dummy-Driver\"\n\tid 58, type PipeWire:Interface:Node/3\n \t\tnode.name = \"alsa_output.platform-sound.HiFi__Speaker__sink\"\n";
        assert_eq!(node_id(list, RAW_SINK_NAME), Some(58));
        assert_eq!(node_id(list, PROTECTED_SINK_NAME), None);
        assert_eq!(node_id("", RAW_SINK_NAME), None);
    }

    #[test]
    fn a_socket_tells_its_owner() {
        let path = std::env::temp_dir().join(format!("favor-peer-{}", std::process::id()));
        let _l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert_eq!(peer_pid(path.to_str().unwrap()), Some(std::process::id() as i32));
        fs::remove_file(&path).unwrap();
        assert_eq!(peer_pid(path.to_str().unwrap()), None);
    }

    #[test]
    fn derived_mac_is_stable_unicast_local() {
        let m1 = derive_local_mac("tb323fu-wlan", "57696e4f533035303030303030303031");
        let m2 = derive_local_mac("tb323fu-wlan", "57696e4f533035303030303030303031");
        let bt = derive_local_mac("tb323fu-bt", "57696e4f533035303030303030303031");
        assert_eq!(m1, m2);
        assert_ne!(m1, bt);
        let first_byte = u8::from_str_radix(&m1[0..2], 16).unwrap();
        assert_eq!(first_byte & 0x03, 0x02, "must be locally-administered unicast");
    }
}
