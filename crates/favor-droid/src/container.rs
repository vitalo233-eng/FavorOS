//! Android container runtime (`59.3`):
//! - Shared read-only `system.img` + `vendor.img` mounted via loop/ext4/erofs + optional
//!   the OverlayFS layer of Google Play
//! - Per-user writable `/data` in `/var/lib/favoros/android/users/<user>/data`
//! - Dedicated `binderfs` per container (`binder`, `hwbinder`, `vndbinder` via `BINDER_CTL_ADD`)
//! - Isolated PID, mount, network (`veth` + NAT), IPC, UTS namespaces
//! - Cgroup v2 lifecycle management (`cgroup.freeze` for 0% CPU background pause, `cgroup.kill`)
//! - Shared host user folders (Downloads, Documents, Pictures, Music, Videos) with UID mapping
//! - Atomic `.pending` image promotion and automatic `.prev` rollback on failed boot

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::access;
use crate::config::{
    clear_casefold, CloseBehavior, SharedFoldersConfig,
    UserAndroidConfig, UserPaths,
};
use crate::state::{
    cgroup_dir, ensure_dir, now_unix, pid_alive, user_subnet, InstanceLock, LifecycleState,
    RuntimeState,
};

/// `struct binderfs_device` from `<linux/android/binderfs.h>` (`BINDER_CTL_ADD`).
#[repr(C)]
struct BinderfsDevice {
    name: [u8; 256],
    major: u32,
    minor: u32,
}

/// `_IOWR('b', 1, struct binderfs_device)` = `(3 << 30) | (264 << 16) | ('b' << 8) | 1`.
const BINDER_CTL_ADD: libc::c_ulong =
    (3u64 << 30 | (std::mem::size_of::<BinderfsDevice>() as u64) << 16 | (b'b' as u64) << 8 | 1)
        as libc::c_ulong;

fn add_binder_device(ctl: &File, dev_name: &str) -> Result<(), String> {
    let mut dev = BinderfsDevice {
        name: [0u8; 256],
        major: 0,
        minor: 0,
    };
    let bytes = dev_name.as_bytes();
    dev.name[..bytes.len()].copy_from_slice(bytes);
    // SAFETY: BINDER_CTL_ADD ioctl takes a valid mutable BinderfsDevice pointer.
    let rc = unsafe { libc::ioctl(ctl.as_raw_fd(), BINDER_CTL_ADD, &mut dev) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return Err(format!("BINDER_CTL_ADD {dev_name}: {err}"));
        }
    }
    Ok(())
}

/// Creates `binder`, `hwbinder`, and `vndbinder` nodes inside a mounted `binderfs` directory.
pub fn create_binder_devices(binderfs_dir: &Path) -> Result<(), String> {
    let ctl_path = binderfs_dir.join("binder-control");
    let ctl = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&ctl_path)
        .map_err(|e| format!("open {}: {e} (is CONFIG_ANDROID_BINDERFS enabled?)", ctl_path.display()))?;

    for dev_name in ["binder", "hwbinder", "vndbinder"] {
        let node = binderfs_dir.join(dev_name);
        // Kernels built with CONFIG_ANDROID_BINDER_DEVICES bring the nodes along, for root only.
        if !node.exists() {
            add_binder_device(&ctl, dev_name)?;
        }
        // World read/write inside container namespace so Android services (system, radio, app UIDs) can talk.
        if let Ok(c) = CString::new(node.as_os_str().as_encoded_bytes()) {
            unsafe {
                libc::chmod(c.as_ptr(), 0o666);
            }
        }
    }
    Ok(())
}

/// Checks if the running kernel supports `binderfs` (reads `/proc/filesystems`).
pub fn kernel_supports_binderfs() -> bool {
    fs::read_to_string("/proc/filesystems")
        .map(|s| s.lines().any(|l| l.trim().ends_with("binder")))
        .unwrap_or(false)
}

/// Snapdragon 8 Elite Gen 5. A single program can be shown another device, see `devices.rs`.
const PHONE_PROCESSOR: [&str; 4] =
    ["ro.soc.manufacturer=QTI", "ro.soc.model=SM8850", "ro.board.platform=canoe", "ro.chipname=SM8850"];

/// What the firmware of an ARM computer calls its processor, and what its own Android calls it.
const PROCESSORS: [(&str, &str, &str); 5] = [
    ("qcom,sm8450", "SM8450", "taro"),
    ("qcom,sm8550", "SM8550", "kalama"),
    ("qcom,sm8650", "SM8650", "pineapple"),
    ("qcom,sm8750", "SM8750", "sun"),
    ("qcom,kaanapali", "SM8850", "canoe"),
];

/// The same names of the processor of this ARM computer, by `/proc/device-tree/compatible`.
fn own_processor(compatible: &str) -> Vec<String> {
    let Some((_, model, platform)) = PROCESSORS.iter().find(|p| compatible.split('\0').any(|c| c == p.0)) else {
        return Vec::new();
    };
    vec![
        "ro.soc.manufacturer=QTI".into(),
        format!("ro.soc.model={model}"),
        format!("ro.board.platform={platform}"),
        format!("ro.chipname={model}"),
    ]
}

/// Devices of ours by what their firmware says, with what their makers call them: compatible, brand,
/// maker, model, device. Programs choose their settings by these names.
const DEVICES: [(&str, [&str; 4]); 4] = [
    ("lenovo,baldur", ["Lenovo", "LENOVO", "TB323FU", "TB323FU"]),
    ("lenovo,tb321fu", ["Lenovo", "LENOVO", "TB321FU", "TB321FU"]),
    ("xiaomi,piano", ["Xiaomi", "Xiaomi", "25091RP04C", "piano"]),
    ("xiaomi,cupid", ["Xiaomi", "Xiaomi", "2201123G", "cupid"]),
];

/// The names of this tablet or phone. The fingerprint stays that of FavorOS: it names the system.
fn own_device(compatible: &str) -> Vec<String> {
    let Some((_, names)) = DEVICES.iter().find(|d| compatible.split('\0').any(|c| c == d.0)) else {
        return Vec::new();
    };
    let parts = ["", "product.", "odm.", "vendor.", "system.", "system_ext."];
    parts.iter().flat_map(|p| ["brand", "manufacturer", "model", "device"].iter().zip(names).map(move |(k, v)| format!("ro.product.{p}{k}={v}"))).collect()
}

/// Generates container-specific `favor.prop`, copied to `/data/favor.prop` before Android starts,
/// reflecting host language, dark theme and ADB state.
pub fn generate_runtime_props(
    user_cfg: &UserAndroidConfig,
    host_settings: &favor_config::Settings,
    gpu: &crate::gpu::Cards,
    runs_arm: bool,
    runs_32_bit: bool,
) -> String {
    let mut lines = Vec::new();
    lines.push("# Generated by favor-droid at container boot".to_string());
    lines.push("ro.favor.container=1".to_string());
    lines.push("ro.boot.selinux=permissive".to_string());
    lines.push("ro.hardware.egl=angle".to_string());
    lines.push(format!("ro.hardware.vulkan={}", gpu.system_driver()));
    lines.push("ro.hardware.gralloc=minigbm".to_string());
    lines.push("ro.hardware.hwcomposer=favor".to_string());
    lines.push("ro.hardware.audio.primary=favor".to_string());
    lines.push("ro.hardware.camera=favor".to_string());
    lines.push("ro.opengles.version=196610".to_string());
    // Games open their settings by the name of the processor and know no PC. An ARM computer has a
    // name of its own.
    if cfg!(target_arch = "x86_64") {
        lines.extend(PHONE_PROCESSOR.map(String::from));
    } else {
        let compatible = fs::read_to_string("/proc/device-tree/compatible").unwrap_or_default();
        lines.extend(own_processor(&compatible));
        lines.extend(own_device(&compatible));
    }

    // Language & dark mode from FavorOS settings (`59.5`).
    let lang = favor_config::i18n::language(&host_settings.locale.language);
    let android_locale = lang.locale.replace('_', "-");
    lines.push(format!("persist.sys.locale={android_locale}"));
    if let Some(zone) = crate::bridge::time_zone() {
        lines.push(format!("persist.sys.timezone={zone}"));
    }
    lines.push(format!(
        "persist.favor.dark_theme={}",
        if host_settings.appearance.dark { "1" } else { "0" }
    ));

    // ADB strictly bound to localhost (`59.8`).
    if user_cfg.adb_enabled {
        lines.push("persist.favor.adb.enabled=1".to_string());
        lines.push("service.adb.tcp.port=5555".to_string());
    } else {
        lines.push("persist.favor.adb.enabled=0".to_string());
        lines.push("service.adb.tcp.port=-1".to_string());
    }

    // Images older than the translator name processors whose programs they cannot run: those must
    // be refused, not installed to crash.
    if !runs_arm {
        lines.push("ro.dalvik.vm.native.bridge=0".to_string());
        lines.push("ro.product.cpu.abilist=x86_64,x86".to_string());
        lines.push("ro.product.cpu.abilist64=x86_64".to_string());
        lines.push("ro.product.cpu.abilist32=x86".to_string());
    }
    // An image for both: without this it starts its 32-bit programs, and stops at the first one.
    if !runs_32_bit {
        lines.push("ro.zygote=zygote64".to_string());
        for part in ["", "system.", "vendor.", "odm."] {
            lines.push(format!("ro.{part}product.cpu.abilist=arm64-v8a"));
            lines.push(format!("ro.{part}product.cpu.abilist64=arm64-v8a"));
            lines.push(format!("ro.{part}product.cpu.abilist32="));
        }
    }

    lines.join("\n") + "\n"
}

/// Resolves the 5 shared host user folders (`Downloads`, `Documents`, `Pictures`, `Music`, `Videos`)
/// that are mapped into Android internal storage (`ANDROID-PLAN.md` §1, `59.5`).
pub fn resolve_shared_folders(
    paths: &UserPaths,
    cfg: &SharedFoldersConfig,
) -> Vec<(&'static str, PathBuf)> {
    let candidates: [(&str, bool, &[&str]); 5] = [
        ("Download", cfg.downloads, &["Downloads", "Загрузки", "Завантаження"]),
        ("Documents", cfg.documents, &["Documents", "Документы", "Документи"]),
        ("Pictures", cfg.pictures, &["Pictures", "Изображения", "Зображення"]),
        ("Music", cfg.music, &["Music", "Музыка", "Музика"]),
        ("Movies", cfg.videos, &["Videos", "Видео", "Відео"]),
    ];
    let mut out = Vec::new();
    for (android_name, enabled, host_names) in candidates {
        if !enabled {
            continue;
        }
        let chosen = host_names
            .iter()
            .map(|n| paths.home.join(n))
            .find(|p| access::as_user(paths, || p.is_dir()))
            .unwrap_or_else(|| paths.home.join(host_names[0]));
        let _ = access::as_user(paths, || fs::create_dir_all(&chosen));
        out.push((android_name, chosen));
    }
    out
}

/// Ensures the Android container for `paths` is running (cold starts or thaws from frozen).
pub fn ensure_running(paths: &UserPaths) -> Result<RuntimeState, String> {
    let _lock = InstanceLock::acquire(paths)?;
    let st = RuntimeState::load(paths);

    match st.state {
        LifecycleState::Running => return Ok(st),
        LifecycleState::Frozen => {
            thaw_locked(paths)?;
            return Ok(RuntimeState::load(paths));
        }
        LifecycleState::NotInstalled => {
            return Err("this build of FavorOS comes without Android".into());
        }
        LifecycleState::Starting | LifecycleState::Stopped => {}
    }

    // An Android that ended on its own leaves its mounts, and they block the next start.
    if st.init_pid.is_some() || st.state == LifecycleState::Starting {
        let _ = stop_locked(paths, true);
    }
    unmount_tree(&paths.run_dir);
    let started = start_locked(paths);
    if started.is_err() {
        let _ = stop_locked(paths, true);
    }
    started
}

fn start_locked(paths: &UserPaths) -> Result<RuntimeState, String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("starting Android container requires root privileges".into());
    }
    if !kernel_supports_binderfs() {
        return Err("kernel does not support binderfs (CONFIG_ANDROID_BINDERFS=y required)".into());
    }

    if !paths.has_images() {
        return Err(format!(
            "missing Android images in {} (expected system.img and vendor.img)",
            paths.images_dir.display()
        ));
    }

    let user_cfg = UserAndroidConfig::load(&paths.user_config);
    let image_version = paths.image_version();
    let host_settings = favor_config::Settings::load(&favor_config::favor_root());

    let (host_ip, container_ip, veth_host) = user_subnet(paths.uid);
    let mut rt = RuntimeState {
        state: LifecycleState::Starting,
        init_pid: None,
        bridge_pid: None,
        adb_proxy_pid: None,
        container_ip: container_ip.clone(),
        host_ip: host_ip.clone(),
        veth_host: veth_host.clone(),
        started_at: now_unix(),
        active_windows: Vec::new(),
        ..Default::default()
    };
    crate::google_play::sweep(paths);
    rt.save(paths)?;

    if let Some((_, disk)) = favor_config::away::link(&paths.data_dir) {
        return Err(favor_config::tr!("Подключите диск «{}»", "Connect the disk “{}”", "Під'єднайте диск «{}»", disk));
    }

    // Prepare directories with casefold disabled on Android `/data`.
    ensure_dir(&paths.run_dir)?;
    close_dir(&paths.private_dir)?;
    close_dir(&paths.user_dir.join("private"))?;
    ensure_dir(&paths.share_dir)?;
    ensure_dir(&paths.rootfs_dir)?;
    ensure_dir(&paths.binderfs_dir)?;
    if !paths.data_dir.exists() {
        ensure_dir(&paths.data_dir)?;
        clear_casefold(&paths.data_dir);
    }

    // Mount system.img (read-only) and vendor.img (read-only), optionally layered with overlays.
    let sys_ro = paths.private_dir.join("system-ro");
    let ven_ro = paths.private_dir.join("vendor-ro");
    let sys_work = paths.private_dir.join("overlay-work-sys");
    let sys_upper = paths.private_dir.join("overlay-upper-sys");
    // Nothing an earlier start wrote over the system image may survive.
    let ven_work = paths.private_dir.join("overlay-work-ven");
    let ven_upper = paths.private_dir.join("overlay-upper-ven");
    for d in [&sys_work, &sys_upper, &ven_work, &ven_upper] {
        let _ = fs::remove_dir_all(d);
        ensure_dir(d)?;
    }
    ensure_dir(&sys_ro)?;
    ensure_dir(&ven_ro)?;

    mount_image_ro(&paths.system_img, &sys_ro)?;
    mount_image_ro(&paths.vendor_img, &ven_ro)?;

    // Google Play lies over the system image. A layer covers the root of Android and has `system` inside.
    let mut lowers: Vec<String> = Vec::new();
    rt.google_play = crate::google_play::play_installed(paths);
    if paths.device_overlay_dir.join("system").is_dir() {
        lowers.push(paths.device_overlay_dir.to_string_lossy().into_owned());
    }
    if paths.gapps_overlay_dir.join("system").is_dir() {
        lowers.push(paths.gapps_overlay_dir.to_string_lossy().into_owned());
    }
    lowers.push(sys_ro.to_string_lossy().into_owned());

    mount_overlay(&lowers.join(":"), &sys_upper, &sys_work, &paths.rootfs_dir)?;
    harden_system(&paths.rootfs_dir)?;

    let vendor_mnt = paths.rootfs_dir.join("vendor");
    ensure_dir(&vendor_mnt)?;
    mount_overlay(&ven_ro.to_string_lossy(), &ven_upper, &ven_work, &vendor_mnt)?;
    harden_vendor(&paths.rootfs_dir, &vendor_mnt)?;
    // Android gives UID 1000 and up to its own services, and the first user of the PC is 1000 too:
    // a process whose program its own UID cannot read cannot be entered or traced by that UID.
    close_programs(&paths.rootfs_dir, &["system/bin", "system/system_ext/bin", "system/product/bin", "vendor/bin", "vendor/bin/hw"])?;

    // Mount per-user writable /data.
    let data_mnt = paths.rootfs_dir.join("data");
    ensure_dir(&data_mnt)?;
    run_checked(
        Command::new("mount").args([
            "--bind",
            &paths.data_dir.to_string_lossy(),
            &data_mnt.to_string_lossy(),
        ]),
        "bind-mount /data",
    )?;

    // Runtime properties: `exec_pivot_init` puts them into `/data`, from inside Android's own root.
    let hw = paths.rootfs_dir.join("vendor/lib64/hw");
    let gpu = crate::gpu::list(
        user_cfg.gpu,
        |d| hw.join(format!("vulkan.{d}.so")).exists(),
        |kernel| crate::renderer::driver_file(kernel, &image_version),
    );
    eprintln!("[favor-droid] video cards: {}", gpu.0.iter().map(crate::gpu::Card::prop).collect::<Vec<_>>().join(", "));
    rt.video_driver = gpu.system_driver().to_string();
    rt.cards = gpu.0.iter().map(|c| crate::state::CardState { id: c.id.clone(), prop: c.prop() }).collect();
    rt.renderers = crate::renderer::start(paths, &gpu);
    rt.save(paths)?;
    let runs_arm = crate::config::runs_arm(crate::config::host_arch(), &image_version);
    let mut props = generate_runtime_props(&user_cfg, &host_settings, &gpu, runs_arm, crate::config::runs_32_bit());
    let programs = crate::devices::props(&user_cfg, &crate::gpu::packages(paths));
    for p in crate::gpu::props(paths, &gpu, &host_settings.graphics, &user_cfg).into_iter().chain(programs) {
        props.push_str(&p);
        props.push('\n');
    }
    fs::write(paths.share_dir.join("favor.prop"), props).map_err(|e| format!("favor.prop: {e}"))?;

    // Mount isolated tmpfs on `/dev` inside container rootfs so Android `init` can freely create
    // `/dev/socket/*`, `/dev/__properties__`, `/dev/.booting`, and `/dev/binder*` symlinks.
    let container_dev = paths.rootfs_dir.join("dev");
    ensure_dir(&container_dev)?;
    run_checked(
        Command::new("mount").args([
            "-t",
            "tmpfs",
            "-o",
            "mode=0755,nosuid",
            "tmpfs",
            &container_dev.to_string_lossy(),
        ]),
        "mount container /dev tmpfs",
    )?;
    let _ = ensure_dir(&container_dev.join("socket"));

    // Ensure required kernel modules are loaded (`erofs` for Android 17 APEXes, `uinput` for Wayland input).
    for kmod in ["erofs", "uinput", "dm_verity"] {
        let _ = Command::new("modprobe")
            .arg(kmod)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    // Mount dedicated binderfs and create binder/hwbinder/vndbinder nodes.
    run_checked(
        Command::new("mount").args([
            "-t",
            "binder",
            "binder",
            &paths.binderfs_dir.to_string_lossy(),
        ]),
        "mount binderfs",
    )?;
    create_binder_devices(&paths.binderfs_dir)?;

    // Mount binderfs at `/dev/favor-binderfs` AND bind-mount the individual device nodes directly
    // onto `/dev/{binder,hwbinder,vndbinder}` so Android `init.rc`'s own
    // `mount binder binder /dev/binderfs stats=global` (which starts empty when
    // `CONFIG_ANDROID_BINDER_DEVICES=""`) cannot shadow our allocated binder nodes.
    let container_binderfs = container_dev.join("favor-binderfs");
    ensure_dir(&container_binderfs)?;
    run_checked(
        Command::new("mount").args([
            "--bind",
            &paths.binderfs_dir.to_string_lossy(),
            &container_binderfs.to_string_lossy(),
        ]),
        "bind-mount binderfs into container",
    )?;
    for bdev in ["binder", "hwbinder", "vndbinder"] {
        let src = paths.binderfs_dir.join(bdev);
        let dst = container_dev.join(bdev);
        let _ = File::create(&dst);
        run_checked(
            Command::new("mount").args([
                "--bind",
                &src.to_string_lossy(),
                &dst.to_string_lossy(),
            ]),
            &format!("bind-mount /dev/{bdev}"),
        )?;
    }

    // The screen, for Android's compositor only (AID_GRAPHICS): a program that reached it would see
    // and drive the desktop. Sound goes through the bridge, which asks before opening a microphone.
    let display = paths.share_dir.join("display");
    ensure_dir(&display)?;
    let own = std::os::unix::fs::chown(&display, Some(0), Some(AID_GRAPHICS));
    let mode = fs::set_permissions(&display, std::os::unix::fs::PermissionsExt::from_mode(0o710));
    own.and(mode).map_err(|e| format!("{}: {e}", display.display()))?;
    let session = PathBuf::from(format!("/run/user/{}", paths.uid));
    let places = [session.join("wayland-0"), session.join("favor-0"), PathBuf::from("/run/user/0/favor-0")];
    if let Some(sock) = places.iter().find_map(|p| access::open_user_socket(paths, p)) {
        let dst = display.join("wayland-0");
        let _ = File::create(&dst);
        bind_open(&sock, &dst, "bind")?;
    }
    let link = paths.share_dir.join("wayland-0");
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink("display/wayland-0", &link).map_err(|e| format!("wayland-0: {e}"))?;

    // Shared folders of the user. `exec_pivot_init` moves them to `/data/favor-shared` (`init.rc`
    // hides anything under `/mnt`).
    let shared_root = paths.share_dir.join("shared");
    ensure_dir(&shared_root)?;
    let media_uid = media_provider_uid(paths);
    for (android_name, e) in mount_shared(paths, &user_cfg, &shared_root, media_uid.unwrap_or(AID_MEDIA_RW)) {
        eprintln!("[favor-droid] {android_name} is not shared: {e}");
    }

    crate::touch::hand_over(paths)?;

    let host_run_mnt = paths.rootfs_dir.join("run/favor-host");
    ensure_dir(&host_run_mnt)?;
    run_checked(
        Command::new("mount").args([
            "--rbind",
            &paths.share_dir.to_string_lossy(),
            &host_run_mnt.to_string_lossy(),
        ]),
        "bind-mount favor-host runtime",
    )?;

    // GPU, dma-buf, uinput, loop/dm (apexd) and cameras: Android gets nodes of its own. It changes
    // their rights, and on a bind-mounted node that would open the PC's own device to everyone.
    // Numbers are Android's: 1000 system, 1004 input, 1016 vpn.
    for (name, mode, uid, gid) in [
        ("null", 0o666, 0, 0),
        ("zero", 0o666, 0, 0),
        ("full", 0o666, 0, 0),
        ("random", 0o666, 0, 0),
        ("urandom", 0o666, 0, 0),
        ("kmsg", 0o600, 0, 0),
        ("fuse", 0o600, 0, 0),
        ("loop-control", 0o600, 0, 0),
        ("mapper/control", 0o600, 0, 0),
        ("net/tun", 0o660, 1000, 1016),
        ("dma_heap/system", 0o444, 1000, 1000),
        ("udmabuf", if rt.renderers.is_empty() { 0 } else { 0o600 }, 1000, 1000),
        ("uinput", 0o660, 0, 1004),
    ] {
        let dst = container_dev.join(name);
        copy_device_node(&Path::new("/dev").join(name), &dst);
        let _ = std::os::unix::fs::chown(&dst, Some(uid), Some(gid));
        let _ = fs::set_permissions(&dst, std::os::unix::fs::PermissionsExt::from_mode(mode));
    }
    // Android's own keyboard appears here (the window service makes it), nothing of the PC's.
    let input = container_dev.join("input");
    let _ = ensure_dir(&input);
    let _ = std::os::unix::fs::chown(&input, Some(1000), Some(1004));
    let _ = fs::set_permissions(&input, std::os::unix::fs::PermissionsExt::from_mode(0o2775));
    crate::pads::prepare(&container_dev);
    for src in gpu.0.iter().filter_map(|c| c.node.as_ref()) {
        // Every program draws for itself, as on a phone.
        let dst = container_dev.join(src.strip_prefix("/dev").unwrap_or(src));
        copy_device_node(src, &dst);
        let _ = fs::set_permissions(&dst, std::os::unix::fs::PermissionsExt::from_mode(0o666));
    }
    // Android's name for `/dev/mapper/control`.
    copy_device_node(Path::new("/dev/mapper/control"), &container_dev.join("device-mapper"));

    // Create `/dev/block/loop0..loop63` device nodes inside container tmpfs `/dev` so Android's
    // `apexd` can attach and mount `.apex`/`.capex` payloads via `/dev/loop-control`.
    let dev_block = container_dev.join("block");
    let _ = ensure_dir(&dev_block);
    for i in 0u32..64 {
        let node = dev_block.join(format!("loop{i}"));
        if let Ok(c) = CString::new(node.to_string_lossy().as_bytes()) {
            unsafe {
                let dev = libc::makedev(7, i);
                libc::mknod(c.as_ptr(), libc::S_IFBLK | 0o660, dev);
            }
        }
    }

    // Create cgroup v2 slice for memory telemetry & instant cgroup.freeze (`59.3`).
    let cg = cgroup_dir(&paths.user);
    let _ = fs::create_dir_all(&cg);
    // Enable memory/cpu/cpuset/io/pids controllers in parent root so container's cgroup2
    // sub-hierarchy (`/sys/fs/cgroup/system` & `/apps`) can activate controllers cleanly.
    let _ = fs::write("/sys/fs/cgroup/cgroup.subtree_control", "+memory +cpu +cpuset +io +pids\n");

    // Start host session bridge daemon before Android init so HALs can connect immediately.
    let bridge_child = spawn_bridge_daemon(paths)?;
    rt.bridge_pid = Some(bridge_child);
    rt.save(paths)?;

    fs::write(paths.share_dir.join("ipconfig.txt"), crate::net::android_ip_config(&container_ip, 30, &host_ip))
        .map_err(|e| format!("ipconfig.txt: {e}"))?;

    // Launch container init inside isolated PID, mount, network, IPC, and UTS namespaces.
    let init_pid = match spawn_container_init(paths, &cg, &container_ip, &host_ip) {
        Ok(pid) => pid,
        Err(e) => {
            let _ = stop_locked(paths, true);
            return Err(e);
        }
    };
    rt.init_pid = Some(init_pid);
    rt.save(paths)?;

    // Setup host <-> container veth pair and NAT masquerading.
    if let Err(e) = setup_container_network(init_pid, &veth_host, &host_ip, &container_ip) {
        eprintln!("[favor-droid] warning: container network setup failed: {e}");
    }

    // Start localhost-only ADB forwarder if enabled (`59.8`).
    if user_cfg.adb_enabled {
        if let Ok(adb_pid) = crate::adb::start_proxy(paths, &container_ip) {
            rt.adb_proxy_pid = Some(adb_pid);
        }
    }

    let boot_ok = wait_for_boot(paths, init_pid, BOOT_TIMEOUT);
    if !boot_ok {
        let exited = !pid_alive(init_pid);
        let _ = stop_locked(paths, true);
        return Err(if exited {
            "Android stopped while starting; the kernel log (dmesg) tells which of its services failed".into()
        } else {
            format!("Android did not start in {} seconds", BOOT_TIMEOUT.as_secs())
        });
    }

    // The first start of an image: the media service has got its UID only now.
    if media_uid.is_none() {
        if let Err(e) = remap_shared(paths, &user_cfg, init_pid) {
            eprintln!("[favor-droid] programs cannot save into the shared folders until the next start: {e}");
        }
    }

    rt.state = LifecycleState::Running;
    rt.save(paths)?;
    if user_cfg.adb_enabled {
        if let Err(e) = crate::adb::user_key(paths).and_then(|k| crate::adb::authorize(paths, &k)) {
            eprintln!("[favor-droid] adb: {e}");
        }
    }
    Ok(rt)
}

const AID_GRAPHICS: u32 = 1003;
const AID_MEDIA_RW: u32 = 1023;

/// The UID of Android's media service in this installation. Every file a program saves into the
/// shared storage is made by that service, under that UID.
fn media_provider_uid(paths: &UserPaths) -> Option<u32> {
    media_uid_in(&fs::read_to_string(paths.data_dir.join("system/packages.list")).ok()?)
}

/// `packages.list`: one program per line, its name and UID first.
fn media_uid_in(list: &str) -> Option<u32> {
    list.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let name = words.next()?;
        matches!(name, "com.android.providers.media.module" | "com.google.android.providers.media.module")
            .then(|| words.next()?.parse().ok())
            .flatten()
            .filter(|uid| (10_000..20_000).contains(uid))
    })
}

/// Mounts the user's folders under `root`. The UID map lets Android's `android_id` write there
/// while the files stay the user's. Returns what could not be mounted.
fn mount_shared(
    paths: &UserPaths,
    user_cfg: &UserAndroidConfig,
    root: &Path,
    android_id: u32,
) -> Vec<(String, String)> {
    let idmap = format!("bind,nosuid,nodev,X-mount.idmap=u:{}:{android_id}:1 g:{}:{android_id}:1", paths.uid, paths.gid);
    let mut failed = Vec::new();
    for (android_name, host_dir) in resolve_shared_folders(paths, &user_cfg.shared_folders) {
        let target = root.join(&android_name);
        let mounted = ensure_dir(&target).and_then(|()| access::open_user_dir(paths, &host_dir)).and_then(|dir| {
            bind_open(&dir, &target, &idmap).or_else(|_| bind_open(&dir, &target, "bind,nosuid,nodev"))
        });
        if let Err(e) = mounted {
            failed.push((android_name.to_string(), e));
        }
    }
    failed
}

/// Puts the shared folders into the running Android again, now for its media service.
fn remap_shared(paths: &UserPaths, user_cfg: &UserAndroidConfig, init_pid: u32) -> Result<(), String> {
    let uid = media_provider_uid(paths).ok_or("the media service is not installed")?;
    let staging = paths.private_dir.join("shared-media");
    ensure_dir(&staging)?;
    let skipped = mount_shared(paths, user_cfg, &staging, uid);
    let namespace = File::open(format!("/proc/{init_pid}/ns/mnt")).map_err(|e| format!("Android's mounts: {e}"))?;
    let mut result = Ok(());
    for (name, _) in resolve_shared_folders(paths, &user_cfg.shared_folders) {
        if skipped.iter().any(|(s, _)| *s == name.to_string()) {
            continue;
        }
        let from = staging.join(&name);
        let to = Path::new("/data/media/0").join(&name);
        result = result.and(move_into(&from, &namespace, &to));
        let _ = Command::new("umount").args(["-l", "--no-canonicalize"]).arg(&from).status();
    }
    result
}

/// Copies the mount at `from` to the path `to` of another mount namespace.
fn move_into(from: &Path, namespace: &File, to: &Path) -> Result<(), String> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let from_c = CString::new(from.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let to_c = CString::new(to.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let err = |what: &str, code: i32| format!("{what} {}: {}", to.display(), std::io::Error::from_raw_os_error(code));
    // SAFETY: valid path; the new descriptor is owned below.
    let tree = unsafe {
        libc::syscall(libc::SYS_open_tree, libc::AT_FDCWD, from_c.as_ptr(), libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC)
    };
    if tree < 0 {
        return Err(err("open_tree", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
    }
    // SAFETY: just returned by the kernel.
    let tree = unsafe { OwnedFd::from_raw_fd(tree as i32) };
    // SAFETY: the child of this threaded process makes async-signal-safe calls only and exits.
    let status = unsafe {
        let pid = libc::fork();
        if pid == 0 {
            let done = libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWNS) == 0
                && libc::syscall(
                    libc::SYS_move_mount,
                    tree.as_raw_fd(),
                    c"".as_ptr(),
                    libc::AT_FDCWD,
                    to_c.as_ptr(),
                    libc::MOVE_MOUNT_F_EMPTY_PATH,
                ) == 0;
            libc::_exit(if done { 0 } else { *libc::__errno_location() });
        }
        if pid < 0 {
            return Err(err("fork", *libc::__errno_location()));
        }
        let mut status = 0;
        while libc::waitpid(pid, &mut status, 0) < 0 && *libc::__errno_location() == libc::EINTR {}
        status
    };
    match libc::WEXITSTATUS(status) {
        0 if libc::WIFEXITED(status) => Ok(()),
        code => Err(err("move_mount", code)),
    }
}

/// A folder only root may enter.
fn close_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    ensure_dir(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

/// Binds an already opened file or folder: the path the user gave is not looked up again.
fn bind_open(src: &File, target: &Path, options: &str) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let fd = src.as_raw_fd();
    let mut cmd = Command::new("mount");
    cmd.args(["--no-canonicalize", "-o", options, &format!("/proc/self/fd/{fd}")]).arg(target);
    // SAFETY: fcntl is async-signal-safe; the descriptor outlives the child's exec.
    unsafe {
        cmd.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    run_checked(&mut cmd, &format!("bind-mount {}", target.display()))
}

/// Makes a node for the same device as `src`, with rights of its own.
fn copy_device_node(src: &Path, dst: &Path) {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let Ok(meta) = fs::metadata(src) else { return };
    if !(meta.file_type().is_char_device() || meta.file_type().is_block_device()) {
        return;
    }
    if let Some(parent) = dst.parent() {
        let _ = ensure_dir(parent);
    }
    if let Ok(c) = CString::new(dst.as_os_str().as_encoded_bytes()) {
        // SAFETY: valid path; the mode carries the type and rights of the source node.
        unsafe {
            if libc::mknod(c.as_ptr(), meta.mode(), meta.rdev() as libc::dev_t) == 0 {
                libc::chmod(c.as_ptr(), meta.mode() & 0o777);
            }
        }
    }
}

/// Closes the ways to Android's root that a debug image leaves open, whatever image is installed.
/// Android has no user namespace here, so its root would be root of the PC.
fn harden_system(rootfs: &Path) -> Result<(), String> {
    for tool in ["system/xbin/su", "system/xbin/overlay_remounter", "adb_keys"] {
        let p = rootfs.join(tool);
        match fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("remove {}: {e}", p.display()));
            }
            _ => {}
        }
    }
    let prop = rootfs.join("system/build.prop");
    let text = fs::read_to_string(&prop).map_err(|e| format!("read {}: {e}", prop.display()))?;
    fs::write(&prop, release_props(&text)).map_err(|e| format!("write {}: {e}", prop.display()))
}

/// `build.prop` with debugging closed: no `adb root`, keys required.
fn release_props(text: &str) -> String {
    const CLOSED: [&str; 4] =
        ["ro.debuggable=0", "ro.force.debuggable=0", "ro.secure=1", "ro.adb.secure=1"];
    let name = |line: &str| line.split('=').next().unwrap_or("").trim().to_string();
    let mut out: Vec<&str> = CLOSED.to_vec();
    out.extend(text.lines().filter(|l| !CLOSED.iter().any(|c| name(c) == name(l))));
    out.join("\n") + "\n"
}

/// Images before 0.6.93 say there is Bluetooth and start its service, which has no driver: it would
/// fail and start again for ever. Later ones (`ro.favor.bluetooth`) do not start it, and there the
/// feature stays: Google Play hides programs that ask for Bluetooth from devices without it.
fn harden_vendor(rootfs: &Path, vendor: &Path) -> Result<(), String> {
    let prop = fs::read_to_string(rootfs.join("system/build.prop")).unwrap_or_default();
    if prop.lines().any(|l| l.trim() == "ro.favor.bluetooth=absent") {
        return Ok(());
    }
    let core = vendor.join("etc/permissions/handheld_core_hardware.xml");
    let Ok(text) = fs::read_to_string(&core) else { return Ok(()) };
    let kept = without_bluetooth(&text);
    if kept == text {
        return Ok(());
    }
    fs::write(&core, kept).map_err(|e| format!("write {}: {e}", core.display()))
}

fn without_bluetooth(features: &str) -> String {
    features.lines().filter(|l| !l.contains("android.hardware.bluetooth")).fold(String::new(), |t, l| t + l + "\n")
}

/// Takes the right to read programs (not to run them) from everyone but their owner and group.
fn close_programs(rootfs: &Path, dirs: &[&str]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    for dir in dirs {
        let Ok(list) = fs::read_dir(rootfs.join(dir)) else { continue };
        for path in list.flatten().map(|e| e.path()) {
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            // Scripts have to be read by the shell that runs them.
            if !meta.is_file() || meta.permissions().mode() & 0o004 == 0 || !is_elf(&path) {
                continue;
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(meta.permissions().mode() & 0o7773))
                .map_err(|e| format!("close {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn is_elf(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == *b"\x7fELF"
}

/// `metacopy`: a changed mode does not copy the whole file.
fn mount_overlay(lower: &str, upper: &Path, work: &Path, target: &Path) -> Result<(), String> {
    let options = format!("metacopy=on,lowerdir={lower},upperdir={},workdir={}", upper.display(), work.display());
    run_checked(
        Command::new("mount").args(["-t", "overlay", "overlay", "-o", &options]).arg(target),
        &format!("mount {}", target.display()),
    )
}

fn mount_image_ro(img: &Path, target: &Path) -> Result<(), String> {
    run_checked(
        Command::new("mount").args([
            "-o",
            "loop,ro",
            &img.to_string_lossy(),
            &target.to_string_lossy(),
        ]),
        &format!("mount {}", img.display()),
    )
}

fn spawn_bridge_daemon(paths: &UserPaths) -> Result<u32, String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/favor-droid"));
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.log_file)
        .map_err(|e| format!("open {}: {e}", paths.log_file.display()))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    let child = Command::new(exe)
        .args(["bridge", "--user", &paths.user])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|e| format!("spawn favor-droid bridge: {e}"))?;
    Ok(child.id())
}

fn spawn_container_init(
    paths: &UserPaths,
    cg: &Path,
    _container_ip: &str,
    _host_ip: &str,
) -> Result<u32, String> {
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.log_file)
        .map_err(|e| format!("open {}: {e}", paths.log_file.display()))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;

    let init_bin = if paths.rootfs_dir.join("system/bin/init").exists() {
        "/system/bin/init"
    } else if paths.rootfs_dir.join("init").exists() {
        "/init"
    } else {
        return Err("no /system/bin/init or /init inside Android rootfs".into());
    };

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/favor-droid"));
    let child = Command::new("unshare")
        .args([
            "--fork",
            "--pid",
            "--mount",
            "--net",
            "--ipc",
            "--uts",
            "--mount-proc",
        ])
        .arg(&exe)
        .args([
            "_init-pivot",
            &paths.rootfs_dir.to_string_lossy(),
            init_bin,
            &cg.to_string_lossy(),
        ])
        .env("ANDROID_ROOT", "/system")
        .env("ANDROID_DATA", "/data")
        .env("WAYLAND_DISPLAY", "/run/favor-host/wayland-0")
        .env("FAVOR_DROID_BRIDGE", "/run/favor-host/bridge.sock")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|e| format!("spawn unshare Android init: {e}"))?;

    let unshare_pid = child.id();
    let _ = fs::write(cg.join("cgroup.procs"), format!("{unshare_pid}\n"));

    // `unshare --fork --pid` stays in the host PID namespace and rootfs while its forked child
    // executes `_init-pivot` -> `pivot_root` -> `/system/bin/init second_stage` as container PID 1.
    // Only that child is inside Android's PID namespace: everything that enters Android goes there.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && pid_alive(unshare_pid) {
        if let Some(child) = child_of(unshare_pid) {
            return Ok(child);
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(format!("Android did not start, see {}", paths.log_file.display()))
}

/// The first child of a process. `/proc/<pid>/task/<pid>/children` depends on a kernel option.
fn child_of(parent: u32) -> Option<u32> {
    let pids = fs::read_dir("/proc").ok()?.flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
    pids.into_iter().find(|pid| {
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| parent_in_stat(&stat) == Some(parent))
    })
}

/// The parent in `/proc/<pid>/stat`: the second field after the name, which may hold anything.
fn parent_in_stat(stat: &str) -> Option<u32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// Internal PID-1 trampoline (`favor-droid _init-pivot <rootfs> <init_bin> [cg_dir]`):
/// enters an isolated cgroup2 namespace, performs `pivot_root` so Android 17
/// `SetupMountNamespaces()` sees the container rootfs as real `/`, mounts `/proc`, `/sys`,
/// `/dev/pts`, `/apex`, `/bootstrap-apex`, `/linkerconfig`, `/metadata`, masks host-dangerous
/// `/proc/sysrq-trigger`, drops `CAP_SYS_BOOT`, wires `/dev/binder*`, and execs
/// `/system/bin/init second_stage`.
pub fn exec_pivot_init(rootfs: &Path, init_bin: &str, cg_dir: Option<&Path>) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    use std::ptr;

    fn cstr(s: &str) -> CString {
        CString::new(s).unwrap()
    }
    fn cpath(p: &Path) -> CString {
        CString::new(p.as_os_str().as_bytes()).unwrap()
    }

    unsafe {
        // Enter the container's dedicated cgroup v2 slice and isolate its cgroup namespace BEFORE
        // pivot_root so Android's `CgroupSetup()` sees `/sys/fs/cgroup` rooted strictly inside
        // `favor-droid-<user>`.
        if let Some(cg) = cg_dir {
            let _ = fs::create_dir_all(cg);
            let _ = fs::write(cg.join("cgroup.procs"), format!("{}\n", std::process::id()));
            let _ = libc::unshare(libc::CLONE_NEWCGROUP);
        }

        // Detach mount propagation from host before pivot_root.
        let root_c = cstr("/");
        libc::mount(
            ptr::null(),
            root_c.as_ptr(),
            ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            ptr::null(),
        );

        // Ensure rootfs itself is a mount point for pivot_root.
        let r_c = cpath(rootfs);
        libc::mount(
            r_c.as_ptr(),
            r_c.as_ptr(),
            ptr::null(),
            libc::MS_BIND | libc::MS_REC,
            ptr::null(),
        );

        for (sub, fstype, opts) in [
            ("proc", "proc", ""),
            ("sys", "sysfs", ""),
            ("sys/fs/bpf", "bpf", ""),
            ("dev/pts", "devpts", "newinstance,ptmxmode=0666,mode=0620"),
            ("metadata", "tmpfs", "mode=0755"),
            ("cache", "tmpfs", "mode=0770"),
            // The first stage of init, which does not run here, makes this one: vold keeps the
            // mount points of the storage programs see in it.
            ("mnt", "tmpfs", "mode=0755,gid=1000"),
        ] {
            let p = rootfs.join(sub);
            let _ = fs::create_dir_all(&p);
            let target = cpath(&p);
            let fs_c = cstr(fstype);
            let opts_c = cstr(opts);
            let data = if opts.is_empty() {
                ptr::null()
            } else {
                opts_c.as_ptr().cast::<libc::c_void>()
            };
            libc::mount(fs_c.as_ptr(), target.as_ptr(), fs_c.as_ptr(), 0, data);
            if sub == "sys" {
                read_only(&p)?;
            }
        }
        // Android has numbers of processes of its own, and a limit too: its programs with 32-bit code
        // end at once in a thread with a larger number. The PC's limit stays as it is.
        let _ = fs::write(rootfs.join("proc/sys/kernel/pid_max"), "65535");
        // Settings of the kernel are the PC's: Android's start would turn off module loading, make any
        // kernel warning fatal and so on. The network ones belong to Android's own network.
        read_only(&rootfs.join("proc/sys"))?;
        let net = cpath(&rootfs.join("proc/sys/net"));
        libc::mount(net.as_ptr(), net.as_ptr(), ptr::null(), libc::MS_BIND, ptr::null());
        libc::mount(ptr::null(), net.as_ptr(), ptr::null(), libc::MS_REMOUNT | libc::MS_BIND, ptr::null());

        // Ensure mountpoint directories exist for Android `init` (`MountExtraFilesystems()`).
        for d in ["apex", "bootstrap-apex", "linkerconfig"] {
            let _ = fs::create_dir_all(rootfs.join(d));
        }

        // Mask `/proc/sysrq-trigger` with an isolated sink file (NOT `/dev/null`, because Android's
        // `init.rc` runs `chmod 0220 /proc/sysrq-trigger` which would otherwise strip read/other
        // bits from the shared `/dev/null` inode!).
        let sysrq_sink = rootfs.join("metadata/.sysrq-sink");
        let _ = fs::write(&sysrq_sink, b"");
        let sink_c = cpath(&sysrq_sink);
        let sysrq_c = cpath(&rootfs.join("proc/sysrq-trigger"));
        libc::mount(sink_c.as_ptr(), sysrq_c.as_ptr(), ptr::null(), libc::MS_BIND, ptr::null());

        let _ = fs::create_dir_all(rootfs.join("dev/socket"));
        let _ = std::os::unix::fs::symlink("pts/ptmx", rootfs.join("dev/ptmx"));

        let old_root = rootfs.join(".old_root");
        let _ = fs::create_dir_all(&old_root);

        if libc::chdir(r_c.as_ptr()) != 0 {
            return Err(format!("chdir {}: {}", rootfs.display(), std::io::Error::last_os_error()));
        }
        let dot = cstr(".");
        let old_c = cstr(".old_root");
        if libc::syscall(libc::SYS_pivot_root, dot.as_ptr(), old_c.as_ptr()) != 0 {
            return Err(format!("pivot_root: {}", std::io::Error::last_os_error()));
        }
        let _ = libc::chdir(root_c.as_ptr());
        let old_abs = cstr("/.old_root");
        libc::umount2(old_abs.as_ptr(), libc::MNT_DETACH);
        let _ = fs::remove_dir("/.old_root");

        // From here every path is looked up inside Android's root.
        prepare_data()?;

        // Never needed by Android: kernel modules, raw I/O, reboot, the PC's clock, MAC policy.
        for cap in [16, 17, 22, 25, 32, 33] as [libc::c_ulong; 6] {
            if libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) != 0 {
                return Err(format!("drop capability {cap}: {}", std::io::Error::last_os_error()));
            }
        }

        let host = cstr("favor-android");
        libc::sethostname(host.as_ptr(), 13);

        // Nothing the service or its caller had open goes into Android: such a file would lead out
        // of the container (and zygote refuses to run with one).
        if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, libc::CLOSE_RANGE_CLOEXEC) != 0 {
            return Err(format!("close_range: {}", std::io::Error::last_os_error()));
        }

        let prog = cstr(init_bin);
        let arg1 = cstr("second_stage");
        let argv = [prog.as_ptr(), arg1.as_ptr(), ptr::null()];
        libc::execv(prog.as_ptr(), argv.as_ptr());
        Err(format!("execv {init_bin}: {}", std::io::Error::last_os_error()))
    }
}

/// Android may look here but not write: through `/sys/power` it would put the whole PC to sleep.
fn read_only(dir: &Path) -> Result<(), String> {
    let c = CString::new(dir.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: valid NUL-terminated paths; the calls keep no pointers.
    let ok = unsafe {
        libc::mount(c.as_ptr(), c.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) == 0
            && libc::mount(
                std::ptr::null(),
                c.as_ptr(),
                std::ptr::null(),
                libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV,
                std::ptr::null(),
            ) == 0
    };
    if ok {
        Ok(())
    } else {
        Err(format!("{}: {}", dir.display(), std::io::Error::last_os_error()))
    }
}

/// Fills `/data` before Android starts, already inside its root: a link Android left there on an
/// earlier run cannot lead out of it.
fn prepare_data() -> Result<(), String> {
    use std::os::unix::fs::{chown, PermissionsExt};
    let prop = Path::new("/data/favor.prop");
    let _ = fs::remove_file(prop);
    fs::copy("/run/favor-host/favor.prop", prop).map_err(|e| format!("favor.prop: {e}"))?;

    // The address of the wired network, where Android's own settings would keep it.
    let ethernet = Path::new("/data/misc/apexdata/com.android.tethering/misc/ethernet");
    let _ = fs::create_dir_all(ethernet);
    for dir in [ethernet, ethernet.parent().unwrap_or(ethernet)] {
        let _ = chown(dir, Some(1000), Some(1000));
    }
    let config = ethernet.join("ipconfig.txt");
    let _ = fs::remove_file(&config);
    if fs::copy("/run/favor-host/ipconfig.txt", &config).is_ok() {
        let _ = chown(&config, Some(1000), Some(1000));
    }

    // `keystore2` starts before `post-fs-data` and needs its folder (UID/GID 1017).
    let keystore = Path::new("/data/misc/keystore");
    let _ = fs::create_dir_all(keystore);
    let _ = chown(keystore, Some(1017), Some(1017));
    let _ = fs::set_permissions(keystore, fs::Permissions::from_mode(0o700));

    let Ok(shared) = fs::read_dir("/run/favor-host/shared") else { return Ok(()) };
    for src in shared.flatten() {
        let dst = Path::new("/data/favor-shared").join(src.file_name());
        let _ = fs::create_dir_all(&dst);
        let c = |p: &Path| CString::new(p.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string());
        let (from, to) = (c(&src.path())?, c(&dst)?);
        // SAFETY: valid NUL-terminated paths; a bind mount takes no type or data.
        unsafe {
            libc::mount(from.as_ptr(), to.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null());
        }
    }
    Ok(())
}

fn setup_container_network(
    init_pid: u32,
    veth_host: &str,
    host_ip: &str,
    container_ip: &str,
) -> Result<(), String> {
    let veth_peer = format!("{veth_host}p");
    // Clean up any stale veth from a previous crash.
    let _ = Command::new("ip")
        .args(["link", "del", veth_host])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    run_checked(
        Command::new("ip").args([
            "link", "add", veth_host, "type", "veth", "peer", "name", &veth_peer,
        ]),
        "create veth pair",
    )?;
    run_checked(
        Command::new("ip").args(["addr", "add", &format!("{host_ip}/30"), "dev", veth_host]),
        "assign host veth IP",
    )?;
    run_checked(
        Command::new("ip").args(["link", "set", veth_host, "up"]),
        "bring up host veth",
    )?;
    run_checked(
        Command::new("ip").args(["link", "set", &veth_peer, "netns", &init_pid.to_string()]),
        "move peer veth into container netns",
    )?;

    // Configure container side inside its network namespace.
    let pid_s = init_pid.to_string();
    let _ = Command::new("nsenter")
        .args(["-t", &pid_s, "-n", "ip", "link", "set", "lo", "up"])
        .status();
    let _ = Command::new("nsenter")
        .args(["-t", &pid_s, "-n", "ip", "link", "set", &veth_peer, "name", "eth0"])
        .status();
    let _ = Command::new("nsenter")
        .args([
            "-t",
            &pid_s,
            "-n",
            "ip",
            "addr",
            "add",
            &format!("{container_ip}/30"),
            "dev",
            "eth0",
        ])
        .status();
    let _ = Command::new("nsenter")
        .args(["-t", &pid_s, "-n", "ip", "link", "set", "eth0", "up"])
        .status();
    let _ = Command::new("nsenter")
        .args([
            "-t",
            &pid_s,
            "-n",
            "ip",
            "route",
            "replace",
            "default",
            "via",
            host_ip,
        ])
        .status();

    // Enable IPv4 forwarding + nftables NAT masquerading: one rule for the Androids of all users.
    let _ = fs::write("/proc/sys/net/ipv4/ip_forward", "1\n");
    let nft_rules = "add table ip favor_droid_nat\n\
         add chain ip favor_droid_nat postrouting { type nat hook postrouting priority srcnat; policy accept; }\n\
         flush chain ip favor_droid_nat postrouting\n\
         add rule ip favor_droid_nat postrouting ip saddr 10.200.0.0/16 masquerade\n";
    if let Ok(mut child) = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(nft_rules.as_bytes());
        }
        let _ = child.wait();
    }
    Ok(())
}

/// The first start on a slow PC prepares all the system programs and takes minutes.
const BOOT_TIMEOUT: Duration = Duration::from_secs(300);

fn wait_for_boot(paths: &UserPaths, init_pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let ready_flag = paths.run_dir.join("boot_completed");
    let _ = fs::remove_file(&ready_flag);

    while Instant::now() < deadline {
        if !pid_alive(init_pid) {
            return false;
        }
        if ready_flag.exists() {
            return true;
        }
        if let Ok(out) = exec_in_container_pid(init_pid, &["/system/bin/getprop", "sys.boot_completed"]) {
            if out.trim() == "1" {
                let _ = fs::write(&ready_flag, "1\n");
                return true;
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    false
}

/// Executes a command inside the running Android container's namespaces.
pub fn exec_in_container(paths: &UserPaths, args: &[&str]) -> Result<String, String> {
    let st = RuntimeState::load(paths);
    let pid = st
        .init_pid
        .ok_or_else(|| "Android container is not running".to_string())?;
    exec_in_container_pid(pid, args)
}

/// Like [`exec_in_container`], with `input` as the command's standard input.
pub fn exec_with_input(paths: &UserPaths, args: &[&str], input: impl Into<Stdio>) -> Result<String, String> {
    let pid = RuntimeState::load(paths)
        .init_pid
        .ok_or_else(|| "Android container is not running".to_string())?;
    exec_pid(pid, args, input.into())
}

/// Writes a file from inside Android, so that links in its folders stay within it.
pub fn write_in_container(paths: &UserPaths, dst: &str, input: impl Into<Stdio>) -> Result<(), String> {
    exec_with_input(paths, &["/system/bin/dd", "bs=1048576", &format!("of={dst}")], input).map(|_| ())
}

pub fn exec_in_container_pid(init_pid: u32, args: &[&str]) -> Result<String, String> {
    exec_pid(init_pid, args, Stdio::null())
}

/// Where Android keeps its Java code: tools written in Java do not start without these variables.
/// They change with the image, so they are read once for each start.
fn java_env(init_pid: u32) -> Vec<String> {
    static CACHE: std::sync::Mutex<(u32, Vec<String>)> = std::sync::Mutex::new((0, Vec::new()));
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.0 != init_pid || cache.1.is_empty() {
        let text = exec_pid_env(init_pid, &[], &["/system/bin/cat", "/data/system/environ/classpath"], Stdio::null());
        *cache = (init_pid, parse_exports(&text.unwrap_or_default()));
    }
    cache.1.clone()
}

/// `export NAME VALUE` lines as `NAME=VALUE`.
fn parse_exports(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("export ")?.split_once(' '))
        .map(|(name, value)| format!("{name}={value}"))
        .collect()
}

/// Tools of Android written in Java. Without [`java_env`] they crash before doing anything.
fn is_java(tool: &str) -> bool {
    ["content", "am", "pm", "settings", "input", "svc"].iter().any(|t| tool.strip_prefix("/system/bin/") == Some(t))
}

/// As the power button of a phone does: Android writes down what it keeps in memory (answers about
/// permissions, programs just installed or removed) and then ends.
const SHUTDOWN: [&str; 3] = ["/system/bin/svc", "power", "shutdown"];

fn exec_pid(init_pid: u32, args: &[&str], input: Stdio) -> Result<String, String> {
    let env = if args.first().is_some_and(|a| is_java(a)) { java_env(init_pid) } else { Vec::new() };
    exec_pid_env(init_pid, &env, args, input)
}

fn exec_pid_env(init_pid: u32, env: &[String], args: &[&str], input: Stdio) -> Result<String, String> {
    let pid_s = init_pid.to_string();
    let out = Command::new("nsenter")
        .args([
            "-t",
            &pid_s,
            "-m",
            "-u",
            "-i",
            "-n",
            "-p",
            "-r",
            "-w",
            "--",
            "/system/bin/env",
            "PATH=/system/bin:/system/xbin:/vendor/bin",
            "ANDROID_ROOT=/system",
            "ANDROID_DATA=/data",
            "ANDROID_ART_ROOT=/apex/com.android.art",
            "ANDROID_I18N_ROOT=/apex/com.android.i18n",
            "ANDROID_TZDATA_ROOT=/apex/com.android.tzdata",
        ])
        .args(env)
        .args(args)
        .stdin(input)
        .output()
        .map_err(|e| format!("nsenter {}: {e}", args.first().copied().unwrap_or("")))?;
    if !out.status.success() {
        return Err(format!(
            "container command {:?} failed ({}): {}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Freezes the running Android container (0% CPU via cgroup v2 `cgroup.freeze`).
pub fn freeze(paths: &UserPaths) -> Result<(), String> {
    let _lock = InstanceLock::acquire(paths)?;
    freeze_locked(paths)
}

pub fn freeze_locked(paths: &UserPaths) -> Result<(), String> {
    let mut rt = RuntimeState::load(paths);
    if rt.state != LifecycleState::Running {
        return Ok(());
    }
    let freeze_file = cgroup_dir(&paths.user).join("cgroup.freeze");
    fs::write(&freeze_file, "1\n")
        .map_err(|e| format!("freeze {}: {e}", freeze_file.display()))?;
    rt.state = LifecycleState::Frozen;
    rt.save(paths)
}

/// Thaws a frozen Android container for instant resume.
pub fn thaw(paths: &UserPaths) -> Result<(), String> {
    let _lock = InstanceLock::acquire(paths)?;
    thaw_locked(paths)
}

pub fn thaw_locked(paths: &UserPaths) -> Result<(), String> {
    let mut rt = RuntimeState::load(paths);
    let freeze_file = cgroup_dir(&paths.user).join("cgroup.freeze");
    if freeze_file.exists() {
        fs::write(&freeze_file, "0\n")
            .map_err(|e| format!("thaw {}: {e}", freeze_file.display()))?;
    }
    if rt.init_pid.is_some_and(pid_alive) {
        rt.state = LifecycleState::Running;
        rt.save(paths)?;
    }
    Ok(())
}

/// Stops the Android container completely, unmounting filesystems and freeing RAM/CPU.
pub fn stop(paths: &UserPaths, force: bool) -> Result<(), String> {
    let _lock = InstanceLock::acquire(paths)?;
    stop_locked(paths, force)
}

pub fn stop_locked(paths: &UserPaths, force: bool) -> Result<(), String> {
    let mut rt = RuntimeState::load(paths);
    let cg = cgroup_dir(&paths.user);

    // Ensure unfrozen before termination so signals are delivered.
    let _ = fs::write(cg.join("cgroup.freeze"), "0\n");

    if let Some(pid) = rt.init_pid {
        if pid_alive(pid) {
            if !force {
                // The second way is for one that does not answer.
                let ways: [(&[&str], u64); 2] = [
                    (&SHUTDOWN, 12),
                    (&["/system/bin/setprop", "sys.powerctl", "shutdown"], 5),
                ];
                for (command, seconds) in ways {
                    if exec_in_container_pid(pid, command).is_err() && pid_alive(pid) {
                        continue;
                    }
                    let deadline = Instant::now() + Duration::from_secs(seconds);
                    while Instant::now() < deadline && pid_alive(pid) {
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            if pid_alive(pid) {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
        }
    }

    // Whatever is left of it, also after an Android that ended on its own.
    if cg.join("cgroup.kill").exists() {
        let _ = fs::write(cg.join("cgroup.kill"), "1\n");
    }

    // Stop host helper daemons (bridge, ADB proxy).
    for helper in [rt.bridge_pid, rt.adb_proxy_pid].into_iter().flatten() {
        // The bridge stops Android itself when nobody needs it, and has to finish here first.
        if helper != std::process::id() && pid_alive(helper) {
            unsafe {
                libc::kill(helper as libc::pid_t, libc::SIGTERM);
            }
        }
    }

    for group in std::mem::take(&mut rt.renderers) {
        crate::renderer::stop(group);
    }

    // Tear down host veth interface.
    if !rt.veth_host.is_empty() {
        let _ = Command::new("ip")
            .args(["link", "del", &rt.veth_host])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    // Unmount all mounts under run_dir in reverse depth order.
    unmount_tree(&paths.run_dir);
    let _ = fs::remove_dir(&cg);

    rt.state = if paths.has_images() {
        LifecycleState::Stopped
    } else {
        LifecycleState::NotInstalled
    };
    rt.init_pid = None;
    rt.bridge_pid = None;
    rt.adb_proxy_pid = None;
    rt.active_windows.clear();
    rt.save(paths)
}

/// Held by a command that works with Android, so that it does not go to rest meanwhile.
pub fn in_use(paths: &UserPaths) -> Option<fs::File> {
    fs::create_dir_all(&paths.run_dir).ok()?;
    let file = fs::File::create(paths.run_dir.join("in-use")).ok()?;
    file.lock_shared().ok()?;
    Some(file)
}

/// Nobody needs Android: stops or freezes it, as the user chose. True when it was stopped.
pub fn rest(paths: &UserPaths) -> Result<bool, String> {
    let cfg = UserAndroidConfig::load(&paths.user_config);
    // Programs that run in the background, and a developer connected without any window.
    if cfg.must_stay_awake() || cfg.adb_enabled {
        return Ok(false);
    }
    let file = fs::File::create(paths.run_dir.join("in-use")).map_err(|e| e.to_string())?;
    if file.try_lock().is_err() {
        return Ok(false);
    }
    let _lock = InstanceLock::acquire(paths)?;
    if !RuntimeState::load(paths).active_windows.is_empty() {
        return Ok(false);
    }
    match cfg.effective_close_behavior() {
        CloseBehavior::Stop => stop_locked(paths, false).map(|()| true),
        CloseBehavior::Background => freeze_locked(paths).map(|()| false),
    }
}

fn unmount_tree(base: &Path) {
    let Ok(mounts) = fs::read_to_string("/proc/self/mounts") else {
        return;
    };
    let prefix = base.to_string_lossy().into_owned();
    let mut targets: Vec<String> = mounts
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter(|m| m.starts_with(&prefix))
        .map(str::to_string)
        .collect();
    // Deepest mount points first.
    targets.sort_by(|a, b| b.len().cmp(&a.len()));
    for m in targets {
        let _ = Command::new("umount").args(["-l", &m]).status();
    }
}

fn run_checked(cmd: &mut Command, label: &str) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("{label}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{label} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_arm_computer_names_its_own_processor() {
        let legion = own_processor("lenovo,baldur\0qcom,kaanapali\0");
        assert!(legion.contains(&"ro.soc.model=SM8850".to_string()));
        assert!(own_processor("xiaomi,cupid\0qcom,sm8450\0").contains(&"ro.board.platform=taro".to_string()));
        assert!(own_processor("raspberrypi,5\0").is_empty() && own_device("raspberrypi,5\0").is_empty());
        let names = own_device("lenovo,baldur\0qcom,kaanapali\0");
        assert!(names.contains(&"ro.product.model=TB323FU".to_string()) && names.contains(&"ro.product.vendor.manufacturer=LENOVO".to_string()));
    }

    #[test]
    fn programs_are_closed_and_scripts_stay_readable() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("favor-droid-close-{}", std::process::id()));
        let bin = root.join("system/bin");
        fs::create_dir_all(&bin).unwrap();
        let outside = root.join("outside");
        for (p, text) in [(bin.join("tool"), &b"\x7fELFxx"[..]), (bin.join("script"), b"#!/system/bin/sh"), (outside.clone(), b"\x7fELFxx")] {
            fs::write(&p, text).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::os::unix::fs::symlink(&outside, bin.join("link")).unwrap();
        close_programs(&root, &["system/bin", "vendor/bin"]).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&bin.join("tool")), mode(&bin.join("script")), mode(&outside)), (0o751, 0o755, 0o755));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn media_service_uid_comes_from_the_package_list() {
        let list = "com.android.shell 2000 0 /data/user_de/0/com.android.shell platform 3002 0 37 1 @system\n\
                    com.android.providers.media.module 10092 0 /data/user/0/x media:privapp none 0 37 1 @system\n";
        assert_eq!(media_uid_in(list), Some(10092));
        assert_eq!(media_uid_in("com.android.providers.media.module 0 0 /x"), None);
        assert_eq!(media_uid_in(""), None);
    }

    #[test]
    fn a_child_is_found_by_its_parent() {
        assert_eq!(parent_in_stat("12 (a) b) 3 (c) S 77 12 12 0"), Some(77));
        let mut child = Command::new("sleep").arg("5").spawn().unwrap();
        // Other tests may have children of their own.
        assert!(child_of(std::process::id()).is_some());
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn bluetooth_is_taken_out_of_the_features() {
        let xml = "<permissions>\n<feature name=\"android.hardware.bluetooth_le\" />\n<feature name=\"android.hardware.wifi\" />\n</permissions>\n";
        assert_eq!(without_bluetooth(xml), "<permissions>\n<feature name=\"android.hardware.wifi\" />\n</permissions>\n");
    }


    #[test]
    fn the_shutdown_command_gets_the_java_variables() {
        assert!(is_java(SHUTDOWN[0]) && is_java("/system/bin/pm"));
        assert!(!is_java("/system/bin/setprop") && !is_java("svc"));
    }

    #[test]
    fn java_variables_are_read_from_exports() {
        assert_eq!(parse_exports("export BOOTCLASSPATH /a.jar:/b.jar\nnoise\nexport X y z\n"), ["BOOTCLASSPATH=/a.jar:/b.jar", "X=y z"]);
    }

    #[test]
    fn runtime_props_include_locale_theme_adb_and_processors() {
        let mut ucfg = UserAndroidConfig::default();
        ucfg.adb_enabled = true;
        let mut settings = favor_config::Settings::default();
        settings.locale.language = "ru".into();
        settings.appearance.dark = true;

        let props = generate_runtime_props(&ucfg, &settings, &crate::gpu::Cards::default(), true, true);
        assert!(props.contains("ro.hardware.vulkan=lvp"));
        assert!(props.contains("persist.sys.locale=ru-RU"));
        assert!(props.contains("persist.favor.dark_theme=1"));
        assert!(props.contains("service.adb.tcp.port=5555"));
        // The image itself knows what it runs; only one without the translator is corrected.
        assert!(!props.contains("abilist"));
        let only64 = generate_runtime_props(&ucfg, &settings, &crate::gpu::Cards::default(), true, false);
        assert!(only64.contains("ro.zygote=zygote64\n") && only64.contains("\nro.product.cpu.abilist32=\n"));
        let old = generate_runtime_props(&ucfg, &settings, &crate::gpu::Cards::default(), false, true);
        assert!(old.contains("ro.product.cpu.abilist=x86_64,x86\n") && old.contains("native.bridge=0"));
    }

    #[test]
    fn debug_image_is_closed() {
        let out = release_props("a=1\nro.debuggable=1\nro.adb.secure=0\nro.adb.secure.x=0\nro.secure=0\n");
        assert_eq!(out.matches("ro.debuggable=").count(), 1);
        assert!(out.contains("ro.debuggable=0\n") && out.contains("ro.adb.secure=1\n"));
        assert!(out.contains("ro.secure=1\n") && out.contains("\na=1\n") && out.contains("ro.adb.secure.x=0"));
    }

    #[test]
    fn shared_folders_respect_toggles() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = SharedFoldersConfig {
            downloads: true,
            documents: false,
            pictures: true,
            music: false,
            videos: false,
        };
        let paths = UserPaths::for_user("u", 1000, 1000, tmp.path().into());
        let list = resolve_shared_folders(&paths, &cfg);
        let names: Vec<&str> = list.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, vec!["Download", "Pictures"]);
    }
}
