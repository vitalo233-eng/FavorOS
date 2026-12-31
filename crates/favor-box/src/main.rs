//! favor-box — Linux distributions in containers, so packages from their repositories work on
//! FavorOS: Ubuntu / Debian (.deb, apt), Fedora (.rpm, dnf) and Arch (pacman, AUR via yay).
//!
//! A box is a distro root file system (official LXC image) in `<favor_root>/boxes/<name>`, run
//! in its own mount namespace (chroot): host network, devices, /tmp, the Wayland/X11/PipeWire sockets and the home
//! folder are shared, so GUI programs just work. Their menu entries are exported to
//! `~/.local/share/applications`.
//!
//!   favor-box list | create <box> | enter <box> | run <box> -- cmd… | rm <box>
//!   favor-box install <file.deb|.rpm|.pkg.tar.zst> | sync
//!   favor-box choices | choose <program> [place | ask]   programs that are in several places
//! Host commands (symlinks): apt, apt-get, dpkg, dnf, yum, rpm, pacman, yay, paru.

mod export;
mod hostgpu;
mod machine;
mod translated;
mod native;
mod versions;

use std::fs;
use std::io::{IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use favor_config::{i18n::pick, tr};

const LXC: &str = "https://images.linuxcontainers.org";

struct Distro {
    /// Box name and the name used on the command line.
    id: &'static str,
    title: &'static str,
    lxc: &'static str,
    /// Preferred releases, newest first; empty = highest numbered release.
    releases: &'static [&'static str],
}

const DISTROS: &[Distro] = &[
    Distro { id: "ubuntu", title: "Ubuntu", lxc: "ubuntu", releases: &["stonking", "resolute", "questing", "noble"] },
    Distro { id: "debian", title: "Debian", lxc: "debian", releases: &["trixie", "bookworm"] },
    Distro { id: "fedora", title: "Fedora", lxc: "fedora", releases: &[] },
    Distro { id: "arch", title: "Arch Linux", lxc: "archlinux", releases: &["current"] },
    // The same for programs made for PCs, on ARM devices only: they run through the translator.
    Distro { id: "x86ubuntu", title: "Ubuntu (x86-64)", lxc: "ubuntu", releases: &["stonking", "resolute", "questing", "noble"] },
    Distro { id: "x86fedora", title: "Fedora (x86-64)", lxc: "fedora", releases: &[] },
    Distro { id: "x86arch", title: "Arch Linux (x86-64)", lxc: "archlinux", releases: &["current"] },
];

/// The boxes this device can have.
fn distros() -> impl Iterator<Item = &'static Distro> {
    DISTROS.iter().filter(|d| !machine::translated(d.id) || machine::translator())
}

/// The distribution of a box: `x86arch` is an `arch` like the other.
fn kind(b: &str) -> &str {
    b.strip_prefix(machine::X86).unwrap_or(b)
}

fn distro(id: &str) -> Option<&'static Distro> {
    let id = match id {
        "archlinux" => "arch",
        o => o,
    };
    distros().find(|d| d.id == id)
}

fn boxes_dir() -> PathBuf {
    favor_config::favor_root().join("boxes")
}

fn root_of(b: &str) -> PathBuf {
    boxes_dir().join(b).join("rootfs")
}

fn exists(b: &str) -> bool {
    root_of(b).join("etc/os-release").exists() && !boxes_dir().join(b).join(".partial").exists()
}

/// `--gui`: progress for the FavorOS package installer window on stdout, one event per line
/// (`@@STAGE\ttext`, `@@PROGRESS\tpercent`, `@@INFO\tname\tversion\tsummary`,
/// `@@APP\tname\ticon\tdesktop-file`, `@@ERROR\ttext`); tool output goes to the log.
static GUI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn gui() -> bool {
    GUI.load(std::sync::atomic::Ordering::Relaxed)
}

fn event(kind: &str, fields: &[&str]) {
    if gui() {
        let clean: Vec<String> = fields.iter().map(|f| f.replace(['\t', '\n'], " ")).collect();
        println!("@@{kind}\t{}", clean.join("\t"));
        let _ = std::io::stdout().flush();
    }
}

fn progress(p: f64) {
    event("PROGRESS", &[&format!("{:.0}", p.clamp(0.0, 100.0))]);
}

/// Serializes box creation and package transactions (two installs at once).
struct BoxLock(#[allow(dead_code)] fs::File);

fn lock_box(b: &str) -> BoxLock {
    let _ = fs::create_dir_all(boxes_dir());
    let f = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(boxes_dir().join(format!(".{b}.lock")))
        .unwrap_or_else(|e| die(&format!("{}: {e}", boxes_dir().display())));
    use std::os::unix::io::AsRawFd;
    // SAFETY: flock on an open file; released when the file is closed.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
    BoxLock(f)
}

fn say(msg: &str) {
    if gui() {
        event("STAGE", &[msg]);
        return;
    }
    if std::io::stderr().is_terminal() {
        eprintln!("\x1b[1;36m::\x1b[0m \x1b[1m{msg}\x1b[0m");
    } else {
        eprintln!(":: {msg}");
    }
}

fn die(msg: &str) -> ! {
    event("ERROR", &[msg]);
    eprintln!("favor-box: {msg}");
    std::process::exit(1)
}

fn sh(cmd: &mut Command) -> ExitStatus {
    cmd.status().unwrap_or_else(|e| die(&format!("{:?}: {e}", cmd.get_program())))
}

/// A stalled connection (Wi-Fi hiccup, a mirror that stops sending) must not hang an install
/// forever: under 1 KB/s for 30 s is a failure, retried, and the file resumes where it stopped.
const CURL_RESILIENT: [&str; 13] = [
    "--connect-timeout", "20", "--speed-limit", "1024", "--speed-time", "30",
    "--retry", "5", "--retry-delay", "2", "--retry-all-errors", "-C", "-",
];

/// HTTPS download with certificate checks (curl); busybox wget does not verify TLS, so it
/// is not used for root file systems.
fn fetch(url: &str, out: Option<&Path>) -> std::io::Result<std::process::Output> {
    let mut c = Command::new("curl");
    c.args(["-fL", "--proto", "=https", "--tlsv1.2"]);
    match out {
        Some(p) => {
            c.args(CURL_RESILIENT).arg("--progress-bar").arg("-o").arg(p).stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }
        None => {
            c.args(["-sS", "--connect-timeout", "20", "--max-time", "120", "--retry", "3", "--retry-all-errors"]);
        }
    }
    c.arg(url).output()
}

/// Download with a progress range [from, to] reported to the installer window.
fn download_with_progress(url: &str, out: &Path, from: f64, to: f64) -> bool {
    // Size from the headers of the final redirect target.
    let total: u64 = Command::new("curl")
        .args(["-sIL", "--proto", "=https", "--tlsv1.2", "--connect-timeout", "20", "--max-time", "30", url])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .and_then(|h| {
            h.lines()
                .filter_map(|l| {
                    let l = l.to_ascii_lowercase();
                    l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<u64>().ok())
                })
                .last()
        })
        .unwrap_or(0);
    let Ok(mut child) = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--tlsv1.2"])
        .args(CURL_RESILIENT)
        .arg("-o")
        .arg(out)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) => {}
            Err(_) => return false,
        }
        if total > 0 {
            let got = fs::metadata(out).map(|m| m.len()).unwrap_or(0);
            progress(from + (to - from) * (got as f64 / total as f64).min(1.0));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

/// The SHA-256 of `rootfs.tar.xz` in the image's SHA256SUMS equals the file's.
fn rootfs_matches_sums(sums_url: &str, file: &Path) -> bool {
    let Ok(out) = fetch(sums_url, None) else { return false };
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(want) = sums_entry(&text, "rootfs.tar.xz") else { return false };
    Command::new("sha256sum")
        .arg(file)
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next().map(str::to_ascii_lowercase))
        .is_some_and(|got| got == want)
}

/// The hash listed for `name` in a SHA256SUMS text.
fn sums_entry(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (h, n) = l.split_once(char::is_whitespace)?;
        (n.trim().trim_start_matches('*') == name && h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| h.to_ascii_lowercase())
    })
}

/// Picks the image path from the LXC index.
/// The architecture of a box in the words of Debian and of the image server.
fn deb_arch(b: &str) -> &'static str {
    if machine::translated(b) { "amd64" } else { favor_config::arch::DEB_ARCH }
}

fn image_path(d: &Distro) -> Result<String, String> {
    let out = fetch(&format!("{LXC}/meta/1.0/index-system"), None).map_err(|e| format!("curl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if text.is_empty() {
        return Err(pick("нет доступа к images.linuxcontainers.org — проверьте интернет", "cannot reach images.linuxcontainers.org: check your internet connection", "немає доступу до images.linuxcontainers.org — перевірте інтернет").into());
    }
    let rows: Vec<Vec<&str>> = text
        .lines()
        .map(|l| l.split(';').collect::<Vec<_>>())
        .filter(|f| f.len() >= 6 && f[0] == d.lxc && f[2] == deb_arch(d.id) && f[3] == "default")
        .collect();
    let pick = if d.releases.is_empty() {
        rows.iter().filter(|f| f[1].parse::<u32>().is_ok()).max_by_key(|f| f[1].parse::<u32>().unwrap_or(0))
    } else {
        d.releases.iter().find_map(|r| rows.iter().find(|f| f[1] == *r))
    };
    pick.map(|f| f[5].to_string()).ok_or_else(|| tr!("в каталоге нет образа {}", "no {} image in the catalog", "у каталозі немає образу {}", d.title))
}

/// The box was moved to a disk that is not connected: it is not gone, and no new one is made.
fn needs_disk(b: &str) {
    if let Some((_, disk)) = favor_config::away::link(&boxes_dir().join(b)) {
        die(&tr!("Подключите диск «{}»", "Connect the disk “{}”", "Під'єднайте диск «{}»", disk));
    }
}

fn create(b: &str) {
    needs_disk(b);
    let d = distro(b).unwrap_or_else(|| die(&tr!("неизвестный дистрибутив «{0}» (есть: ubuntu, debian, fedora, arch)", "unknown distribution \"{0}\" (available: ubuntu, debian, fedora, arch)", "невідомий дистрибутив «{0}» (є: ubuntu, debian, fedora, arch)", b)));
    if exists(b) {
        say(&tr!("Контейнер {} уже есть", "The {} container already exists", "Контейнер {} уже є", d.title));
        return;
    }
    let dir = boxes_dir().join(b);
    let _ = fs::create_dir_all(boxes_dir());
    favor_sys::extras::clear_casefold(&boxes_dir());
    let _ = favor_config::away::remove(&dir);
    fs::create_dir_all(dir.join("rootfs")).unwrap_or_else(|e| die(&format!("{}: {e}", dir.display())));
    // Until setup finishes the box does not count as existing (an interrupted download
    // starts over next time instead of leaving a broken box).
    let _ = fs::write(dir.join(".partial"), "");
    favor_sys::extras::clear_casefold(&dir);
    favor_sys::extras::clear_casefold(&dir.join("rootfs"));
    say(&tr!("Загрузка компонентов {}…", "Downloading {} components…", "Завантаження компонентів {}…", d.title));
    let path = image_path(d).unwrap_or_else(|e| die(&e));
    let tarball = dir.join("rootfs.tar.xz");
    let url = format!("{LXC}{path}rootfs.tar.xz");
    let ok = if gui() { download_with_progress(&url, &tarball, 2.0, 30.0) } else { fetch(&url, Some(&tarball)).is_ok_and(|o| o.status.success()) };
    if !ok {
        let _ = fs::remove_dir_all(&dir);
        die(pick("не удалось загрузить компоненты — проверьте подключение к интернету", "could not download the components: check your internet connection", "не вдалося завантажити компоненти — перевірте підключення до інтернету"));
    }
    // The checksum the image server lists for it: a damaged or swapped download is not unpacked.
    if !rootfs_matches_sums(&format!("{LXC}{path}SHA256SUMS"), &tarball) {
        let _ = fs::remove_dir_all(&dir);
        die(pick("загруженные компоненты повреждены (контрольная сумма не совпала) — попробуйте ещё раз", "the downloaded components are damaged (checksum mismatch): try again", "завантажені компоненти пошкоджені (контрольна сума не збіглася) — спробуйте ще раз"));
    }
    say(pick("Подготовка…", "Preparing…", "Підготовка…"));
    progress(31.0);
    if !sh(Command::new("tar").args(["-xJf", &tarball.to_string_lossy(), "-C", &dir.join("rootfs").to_string_lossy()])).success() {
        let _ = fs::remove_dir_all(&dir);
        die(pick("распаковка не удалась", "unpacking failed", "розпакування не вдалося"));
    }
    let _ = fs::remove_file(&tarball);
    progress(36.0);
    setup(d);
    // Its own base commands stay inside; what gets installed later is exported (sync_bins).
    export::write_baseline_bins(&root_of(b), &dir);
    // Its own packages: when only these are left, the box removes itself (drop_box_if_unused).
    write_baseline_pkgs(b);
    // The box's own base services: never started for the host (see favor-svc).
    let _ = fs::write(dir.join(".baseline-units"), wanted_units(&root_of(b)).join("\n"));
    let _ = fs::write(dir.join(".fresh"), "");
    let _ = fs::remove_file(dir.join(".partial"));
    progress(40.0);
    if !gui() {
        say(&tr!("Контейнер {} готов. Программы из него появятся в меню FavorOS.", "The {} container is ready. Its programs will appear in the FavorOS menu.", "Контейнер {} готовий. Програми з нього зʼявляться в меню FavorOS.", d.title));
    }
}

/// One-time adjustments so package managers work inside bubblewrap as root.
fn setup(d: &Distro) {
    let root = root_of(d.id);
    let resolv = root.join("etc/resolv.conf");
    let _ = fs::remove_file(&resolv);
    let _ = fs::copy("/etc/resolv.conf", &resolv);
    let _ = fs::write(root.join("etc/hostname"), format!("{}\n", d.id));
    if machine::translated(d.id) {
        translated::allow_32bit(&root, kind(d.id));
    }
    match kind(d.id) {
        "ubuntu" | "debian" => {
            let _ = fs::write(
                root.join("etc/apt/apt.conf.d/99favoros"),
                "APT::Sandbox::User \"root\";\nAPT::Install-Recommends \"false\";\nDpkg::Options { \"--force-confdef\"; \"--force-confold\"; };\n",
            );
            // No init system in a box: package scripts must not try to start services.
            let _ = fs::write(root.join("usr/sbin/policy-rc.d"), "#!/bin/sh\nexit 101\n");
            set_exec(&root.join("usr/sbin/policy-rc.d"));
            say(pick("Обновляю список пакетов…", "Updating the package list…", "Оновлюю список пакетів…"));
            let _ = run_in(d.id, &["apt-get", "update"], false);
        }
        "fedora" => {
            let conf = root.join("etc/dnf/dnf.conf");
            if let Ok(t) = fs::read_to_string(&conf) {
                if !t.contains("install_weak_deps") {
                    let _ = fs::write(&conf, t + "install_weak_deps=False\nmax_parallel_downloads=10\n");
                }
            }
        }
        "arch" => {
            let conf = root.join("etc/pacman.conf");
            if let Ok(t) = fs::read_to_string(&conf) {
                // The stock file has a commented "#DisableSandbox": look for an active line.
                if !t.lines().any(|l| l.trim() == "DisableSandbox") {
                    // pacman's download sandbox needs Landlock and a user switch; not in a box.
                    let _ = fs::write(&conf, t.replacen("[options]", "[options]\nDisableSandbox\nParallelDownloads = 8", 1));
                }
            }
            let _ = fs::write(root.join("etc/pacman.d/mirrorlist"), arch_mirrors(d.id));
            say(pick("Подготавливаю ключи pacman…", "Preparing pacman keys…", "Готую ключі pacman…"));
            let _ = run_in(d.id, &["sh", "-c", &format!("pacman-key --init && pacman-key --populate {} && pacman -Sy --noconfirm", arch_keyring(d.id))], false);
        }
        _ => {}
    }
    write_box_desktop_config(&root);
    ensure_desktop_base(d.id);
}

/// Text in container programs looks as in the rest of FavorOS: the system's interface font goes
/// in before the container's own choice (`60-latin.conf` prefers DejaVu), its rendering rules
/// last, over the container's subpixel/hinting defaults. Kept current on every run as root
/// (system updates change them).
fn sync_font_rendering(root: &Path) {
    let dir = root.join("etc/fonts/conf.d");
    if !dir.is_dir() {
        return;
    }
    for (ours, name) in [("family.conf", "55-favoros-family.conf"), ("render.conf", "99-favoros-render.conf")] {
        let Ok(body) = fs::read(Path::new("/usr/share/fonts/favoros").join(ours)) else { continue };
        let dst = dir.join(name);
        if fs::read(&dst).ok().as_deref() != Some(body.as_slice()) {
            let _ = fs::write(&dst, body);
        }
    }
}

/// Writes default GTK3/GTK4 icon theme settings and ALSA->PulseAudio routing inside a container
/// so boxed Linux apps always have Adwaita icons and working audio without manual setup.
fn write_box_desktop_config(root: &Path) {
    sync_font_rendering(root);
    let gtk_ini = "[Settings]\ngtk-icon-theme-name=Adwaita\ngtk-fallback-icon-theme=hicolor\ngtk-cursor-theme-name=Adwaita\ngtk-font-name=Inter 10\ngtk-xft-antialias=1\ngtk-xft-hinting=1\ngtk-xft-hintstyle=hintslight\ngtk-xft-rgba=none\n";
    for sub in ["etc/gtk-3.0", "etc/gtk-4.0"] {
        let dir = root.join(sub);
        let _ = fs::create_dir_all(&dir);
        let ini = dir.join("settings.ini");
        if !ini.exists() {
            let _ = fs::write(ini, gtk_ini);
        }
    }
    let asound = root.join("etc/asound.conf");
    if !asound.exists() {
        let _ = fs::write(
            asound,
            "pcm.!default {\n    type pulse\n    fallback \"sysdefault\"\n}\nctl.!default {\n    type pulse\n    fallback \"sysdefault\"\n}\n",
        );
    }
}

/// The package that lets ALSA programs of the box play through the system's sound server, when
/// the box lacks it: `asound.conf` names the plugin, and without it no device opens at all.
fn missing_alsa_plugin(root: &Path, distro: &str) -> Option<&'static str> {
    let (package, dirs): (_, &[&str]) = match distro {
        "ubuntu" | "debian" => ("libasound2-plugins", &["usr/lib/x86_64-linux-gnu", "usr/lib/aarch64-linux-gnu"]),
        "fedora" => ("alsa-plugins-pulseaudio", &["usr/lib64"]),
        "arch" => ("alsa-plugins", &["usr/lib"]),
        _ => return None,
    };
    let there = dirs.iter().any(|d| root.join(d).join("alsa-lib/libasound_module_pcm_pulse.so").exists());
    (!there).then_some(package)
}

/// Installs the desktop runtime baseline (icon themes, SVG loader, Mesa OpenGL/Vulkan/EGL,
/// Qt5/Qt6 Wayland/XCB/SVG plugins, GTK3, GSettings schemas, NSS, audio, fonts, CA certs,
/// xdg-utils) once per box so GUI apps installed via .deb/.rpm/apt/dnf/pacman work like Ubuntu.
fn ensure_desktop_base(b: &str) {
    let stamp = boxes_dir().join(b).join(".desktop-base-v1");
    let root = root_of(b);
    write_box_desktop_config(&root);
    let Some(d) = distro(b) else { return };
    if stamp.exists() {
        // Boxes made before the plugin was part of the base.
        if let Some(package) = missing_alsa_plugin(&root, kind(d.id)) {
            let install: &[&str] = match kind(d.id) {
                "ubuntu" | "debian" => &["env", "DEBIAN_FRONTEND=noninteractive", "apt-get", "install", "-y", "-q"],
                "fedora" => &["dnf", "install", "-y"],
                _ => &["pacman", "-S", "--noconfirm", "--needed"],
            };
            let _ = run_in(b, &[install, &[package]].concat(), false);
        }
        return;
    }
    say(pick(
        "Настройка графической базы Linux (иконки, шрифты, OpenGL/Vulkan, Qt/GTK)…",
        "Setting up Linux desktop base (icons, fonts, OpenGL/Vulkan, Qt/GTK)…",
        "Налаштування графічної бази Linux (іконки, шрифти, OpenGL/Vulkan, Qt/GTK)…",
    ));
    let ok = match kind(d.id) {
        "ubuntu" | "debian" => {
            // Filter requested packages through `apt-cache show` so Debian vs Ubuntu t64 package
            // renames never abort the baseline install.
            let script = r#"
PKGS="adwaita-icon-theme hicolor-icon-theme librsvg2-common fonts-dejavu-core fonts-liberation2 \
ca-certificates xdg-utils dbus-x11 gsettings-desktop-schemas \
libgl1 libegl1 libgles2 libglx-mesa0 libvulkan1 mesa-vulkan-drivers libgbm1 \
libpulse0 libasound2-plugins libnss3 libsecret-1-0 \
libxkbcommon-x11-0 libxcb-cursor0 libxcb-icccm4 libxcb-keysyms1 libxcb-shape0 \
libxcb-render-util0 libxcb-xinerama0 libgtk-3-0t64 libgtk-3-0 \
qt6-wayland qtwayland5 libqt5svg5 qt6-svg-plugins"
AVAIL=""
for p in $PKGS; do
    if apt-cache show "$p" >/dev/null 2>&1; then
        AVAIL="$AVAIL $p"
    fi
done
[ -n "$AVAIL" ] && DEBIAN_FRONTEND=noninteractive apt-get install -y -q $AVAIL
"#;
            run_in(b, &["sh", "-c", script], false) == 0
        }
        "fedora" => {
            let script = "dnf install -y --skip-unavailable \
adwaita-icon-theme hicolor-icon-theme librsvg2 dejavu-sans-fonts ca-certificates xdg-utils \
mesa-dri-drivers mesa-vulkan-drivers mesa-libEGL mesa-libGL pulseaudio-libs alsa-plugins-pulseaudio \
libxkbcommon-x11 xcb-util-cursor nss gsettings-desktop-schemas qt5-qtwayland qt6-qtwayland \
qt5-qtsvg qt6-qtsvg gtk3";
            run_in(b, &["sh", "-c", script], false) == 0
        }
        "arch" => {
            let script = "pacman -S --noconfirm --needed \
adwaita-icon-theme hicolor-icon-theme librsvg ttf-dejavu ca-certificates xdg-utils \
mesa libpulse alsa-plugins libxkbcommon-x11 xcb-util-cursor nss gsettings-desktop-schemas \
qt5-wayland qt6-wayland qt5-svg qt6-svg gtk3";
            run_in(b, &["sh", "-c", script], false) == 0
        }
        _ => false,
    };
    if ok {
        let _ = fs::write(&stamp, "1\n");
    }
}

fn set_exec(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
}

fn host_home() -> String {
    home_or_root(std::env::var("HOME").ok())
}

/// The home folder is mounted into the box. What the first process starts has `/` for it, and
/// that would put the whole of FavorOS over the box.
fn home_or_root(home: Option<String>) -> String {
    home.filter(|h| h.starts_with('/') && !h.trim_end_matches('/').is_empty()).unwrap_or_else(|| "/root".into())
}

/// Command running `argv` inside box `b`: a private mount namespace with the host's /dev,
/// /proc, /sys, /tmp, runtime sockets and home bound into the box, then chroot. (No
/// no_new_privs, unlike bubblewrap, so sudo / su work for AUR builds.)
fn enter_cmd(b: &str, argv: &[&str]) -> Command {
    enter_cmd_as(b, argv, None, None)
}

/// The desktop user programs run as (not root): `user` (uid 1000) unless FAVOR_SESSION_USER.
#[derive(Clone, Debug)]
struct SessionUser {
    name: String,
    uid: u32,
    gid: u32,
    home: String,
    /// Supplementary groups for devices: video (GPU), audio, input, render, kvm.
    groups: Vec<u32>,
}

fn session_user() -> Option<SessionUser> {
    let (name, uid, gid, home) = favor_config::session_account()?;
    let gr = fs::read_to_string("/etc/group").unwrap_or_default();
    let mut groups = vec![gid];
    for l in gr.lines() {
        let g: Vec<&str> = l.split(':').collect();
        let member = g.get(3).is_some_and(|m| m.split(',').any(|x| x == name));
        if member || matches!(g.first(), Some(&"video" | &"audio" | &"input" | &"render" | &"kvm")) {
            if let Some(id) = g.get(2).and_then(|x| x.parse().ok()) {
                if !groups.contains(&id) {
                    groups.push(id);
                }
            }
        }
    }
    Some(SessionUser { name, uid, gid, home, groups })
}

/// Environment of a program in the user's session: its own runtime dir and D-Bus, and the
/// compositor / sound sockets of the system session (absolute paths, opened up by favor-init).
fn user_env(u: &SessionUser) -> Vec<(String, String)> {
    let rt = format!("/run/user/{}", u.uid);
    let mut v = vec![
        ("HOME".to_string(), u.home.clone()),
        ("USER".to_string(), u.name.clone()),
        ("LOGNAME".to_string(), u.name.clone()),
        ("XDG_RUNTIME_DIR".to_string(), rt.clone()),
        ("DBUS_SESSION_BUS_ADDRESS".to_string(), format!("unix:path={rt}/bus")),
        // A remote desktop session has its own sound server (sent to the viewer).
        ("PULSE_SERVER".to_string(), std::env::var("PULSE_SERVER").unwrap_or_else(|_| "unix:/run/user/0/pulse/native".to_string())),
        ("PIPEWIRE_REMOTE".to_string(), std::env::var("PIPEWIRE_REMOTE").unwrap_or_else(|_| "/run/user/0/pipewire-0".to_string())),
    ];
    // Started outside the session (services, consoles): the system language, and the X server
    // the compositor runs for X11 programs (Wine uses X11 by default).
    if std::env::var_os("LANG").is_none() {
        let code = favor_config::Settings::load(&favor_config::favor_root()).locale.language;
        let lang = favor_config::i18n::language(&code);
        v.push(("LANG".to_string(), format!("{}.UTF-8", lang.locale)));
        let base = lang.code.split('_').next().unwrap_or("en");
        v.push(("LANGUAGE".to_string(), if base == lang.code { base.to_string() } else { format!("{}:{base}", lang.code) }));
    }
    if std::env::var_os("DISPLAY").is_none() && std::path::Path::new("/tmp/.X11-unix/X0").exists() {
        v.push(("DISPLAY".to_string(), ":0".to_string()));
    }
    // `wayland-0` in the user's own runtime dir (a link to the compositor socket, see
    // ensure_session_links): what toolkits and Flatpak's sandbox expect.
    v.push(("WAYLAND_DISPLAY".to_string(), "wayland-0".to_string()));
    v.push(("XDG_SESSION_TYPE".to_string(), "wayland".to_string()));
    v.push(("XDG_CURRENT_DESKTOP".to_string(), "favor".to_string()));
    // Chromium and Electron keep logins in the system's secret store (Secret Service) only
    // on desktops they know; this marker makes them use it (see favor-init, oo7-daemon).
    v.push(("GNOME_DESKTOP_SESSION_ID".to_string(), "this-is-deprecated".to_string()));
    // Flatpak apps too: a browser started here finds Telegram for `tg://` links (paths a box
    // does not have are skipped).
    v.push(("XDG_DATA_DIRS".to_string(), favor_config::DATA_DIRS.to_string()));
    v.push(("GTK_USE_PORTAL".to_string(), "1".to_string()));
    // GTK reads theme, dark mode and fonts from GSettings: the same keyfile the FavorOS theme
    // writes (~/.config/glib-2.0/settings/keyfile), not the container's empty defaults.
    v.push(("GSETTINGS_BACKEND".to_string(), "keyfile".to_string()));
    v.extend(wayland_first_env());
    v
}

/// Native Wayland first for toolkits that do not pick it on their own, with X11 as the fallback
/// (Qt builds without the Wayland plugin, old Electron). GTK and Qt 6 choose Wayland already.
pub fn wayland_first_env() -> Vec<(String, String)> {
    [
        ("QT_QPA_PLATFORM", "wayland;xcb"),
        ("QT_QPA_PLATFORMTHEME", "gtk3"),
        ("ELECTRON_OZONE_PLATFORM_HINT", "auto"),
        ("MOZ_ENABLE_WAYLAND", "1"),
        ("MOZ_GTK_TITLEBAR_DECORATION", "system"),
        // Java (AWT) has no Wayland backend: behave well on XWayland with our window manager.
        ("_JAVA_AWT_WM_NONREPARENTING", "1"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// `wayland-0` and `pipewire-0` in `/run/user/<uid>` → the sockets of the session (as root, before
/// dropping privileges).
fn ensure_session_links(u: &SessionUser) {
    let wl = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "favor-0".into());
    let target = if wl.starts_with('/') {
        wl
    } else {
        format!("{}/{wl}", std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into()))
    };
    let dir = PathBuf::from(format!("/run/user/{}", u.uid));
    link_socket(&dir.join("wayland-0"), Path::new(&target), u);
    // Flatpak gives a program PipeWire only as `$XDG_RUNTIME_DIR/pipewire-0` and says nothing when
    // it is not there: the program (Mumble) picks PipeWire and stays without a single device.
    let sound = std::env::var("PIPEWIRE_REMOTE").ok().filter(|p| p.starts_with('/')).unwrap_or_else(|| "/run/user/0/pipewire-0".into());
    link_socket(&dir.join("pipewire-0"), Path::new(&sound), u);
}

/// Points `link` at a socket of the session. A real file there is somebody's own server: kept.
fn link_socket(link: &Path, target: &Path, u: &SessionUser) {
    if link == target
        || fs::symlink_metadata(link).is_ok_and(|m| !m.file_type().is_symlink())
        || fs::read_link(link).is_ok_and(|t| t == target)
    {
        return;
    }
    let _ = fs::create_dir_all(link.parent().unwrap_or(Path::new("/run/user")));
    let _ = fs::remove_file(link);
    let _ = std::os::unix::fs::symlink(target, link);
    let _ = std::os::unix::fs::lchown(link, Some(u.uid), Some(u.gid));
}

/// Drops root to the session user in a `pre_exec` (setgroups, setgid, setuid).
fn drop_to(c: &mut Command, u: &SessionUser) {
    let (uid, gid, groups) = (u.uid, u.gid, u.groups.clone());
    // SAFETY: only setgroups/setgid/setuid between fork and exec.
    unsafe {
        c.pre_exec(move || {
            if libc::setgroups(groups.len(), groups.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// The command line of a program in a box.
fn of_box(b: &str, cmd: &[&str]) -> Vec<String> {
    ["favor-box", "run", b, "--"].iter().chain(cmd).map(|a| a.to_string()).collect()
}

/// `favor-box as-user -- program args…`: runs a host program as the desktop user.
fn as_user(argv: &[&str]) -> ! {
    let mut c = Command::new(argv[0]);
    c.args(&argv[1..]);
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        match session_user() {
            Some(mut u) => {
                // Include container group gids of existing boxes so unprivileged bwrap children
                // spawned later from this session (e.g. CLI tools in Terminal) keep access to
                // container service sockets like /run/lactd.sock.
                for d in distros() {
                    if exists(d.id) {
                        u.groups = box_user_groups(&root_of(d.id), &u);
                    }
                }
                ensure_session_links(&u);
                c.envs(user_env(&u));
                if std::env::current_dir().is_err() || std::env::current_dir().is_ok_and(|d| d.starts_with("/root")) {
                    c.current_dir(&u.home);
                }
                drop_to(&mut c, &u);
            }
            None => eprintln!("favor-box: {}", pick("пользователь сеанса не найден, запуск от root", "session user not found, running as root", "користувача сеансу не знайдено, запуск від root")),
        }
    }
    let e = c.exec();
    die(&format!("{}: {e}", argv[0]))
}

/// Container groups the session user is added to (when present in the box's `/etc/group`).
const BOX_USER_GROUPS: &[&str] = &["wheel", "sudo", "adm", "video", "render", "input", "audio", "kvm"];

/// The session user inside a box: same uid/gid and home as on the host, plus membership in the
/// box's administrative and device groups (`BOX_USER_GROUPS`) without touching anything else.
fn ensure_box_user(b: &str, u: &SessionUser) {
    ensure_box_user_in(&root_of(b), u);
}

fn ensure_box_user_in(root: &Path, u: &SessionUser) {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        align_box_gids(root, Path::new("/etc/group"));
    }
    let pw_path = root.join("etc/passwd");
    let pw = fs::read_to_string(&pw_path).unwrap_or_default();
    let uid_s = u.uid.to_string();
    let line_for_uid = pw.lines().find(|l| l.split(':').nth(2) == Some(uid_s.as_str()));
    let want = format!("{}:x:{}:{}:FavorOS User:{}:/bin/bash", u.name, u.uid, u.gid, u.home);
    match line_for_uid {
        Some(l) if l == want => {}
        Some(l) => {
            // The image's own uid-1000 account (e.g. "ubuntu") becomes ours.
            let _ = fs::write(&pw_path, pw.replace(l, &want));
        }
        None => {
            let next = if pw.trim_end().is_empty() {
                format!("{want}\n")
            } else {
                format!("{}\n{want}\n", pw.trim_end())
            };
            let _ = fs::write(&pw_path, next);
        }
    }

    let gr_path = root.join("etc/group");
    let gr = fs::read_to_string(&gr_path).unwrap_or_default();
    let gid_s = u.gid.to_string();
    let mut has_primary = false;
    let mut lines: Vec<String> = Vec::new();
    for line in gr.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.get(2) == Some(&gid_s.as_str()) {
            has_primary = true;
        }
        if parts.len() == 4 && BOX_USER_GROUPS.contains(&parts[0]) {
            let members = parts[3];
            if !members.split(',').any(|m| m == u.name) {
                let updated = if members.is_empty() {
                    format!("{}:{}:{}:{}", parts[0], parts[1], parts[2], u.name)
                } else {
                    format!("{}:{}:{}:{members},{}", parts[0], parts[1], parts[2], u.name)
                };
                lines.push(updated);
                continue;
            }
        }
        lines.push(line.to_string());
    }
    if !has_primary {
        lines.push(format!("{}:x:{}:", u.name, u.gid));
    }
    let next_gr = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    if next_gr != gr {
        let _ = fs::write(&gr_path, next_gr);
    }
}

/// `name -> gid` of a group file.
fn group_gids(text: &str) -> Vec<(String, u32)> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            Some((f.first()?.to_string(), f.get(2)?.parse().ok()?))
        })
        .collect()
}

/// Gives the box's administrative and device groups (`BOX_USER_GROUPS`) the host's numbers.
/// Programs from the menu run in the box as the person through unprivileged bubblewrap, which
/// keeps the host's group list: a daemon in the box that hands its socket to `wheel`
/// (`lactd`) must hand it to the same gid the person has on the host. A host gid already taken
/// by another group of the box is left alone. Files of the box with the old gid follow.
fn align_box_gids(root: &Path, host_group: &Path) {
    let gr_path = root.join("etc/group");
    let Ok(gr) = fs::read_to_string(&gr_path) else { return };
    let host = group_gids(&fs::read_to_string(host_group).unwrap_or_default());
    let boxed = group_gids(&gr);
    let mut moves: Vec<(u32, u32)> = vec![];
    for name in BOX_USER_GROUPS {
        let (Some(&(_, h)), Some(&(_, b))) = (host.iter().find(|(n, _)| n == name), boxed.iter().find(|(n, _)| n == name)) else {
            continue;
        };
        if h == b || boxed.iter().any(|(n, g)| *g == h && n != name) || moves.iter().any(|(_, to)| *to == h) {
            continue;
        }
        moves.push((b, h));
    }
    if moves.is_empty() {
        return;
    }
    let renumber = |line: &str, field: usize| -> String {
        let mut f: Vec<String> = line.split(':').map(String::from).collect();
        if let Some(g) = f.get(field).and_then(|g| g.parse::<u32>().ok()) {
            if let Some(&(_, to)) = moves.iter().find(|(from, _)| *from == g) {
                f[field] = to.to_string();
            }
        }
        f.join(":")
    };
    let new_gr: Vec<String> = gr.lines().map(|l| renumber(l, 2)).collect();
    let _ = fs::write(&gr_path, new_gr.join("\n") + "\n");
    let pw_path = root.join("etc/passwd");
    if let Ok(pw) = fs::read_to_string(&pw_path) {
        let new_pw: Vec<String> = pw.lines().map(|l| renumber(l, 3)).collect();
        let _ = fs::write(&pw_path, new_pw.join("\n") + "\n");
    }
    chgrp_tree(root, root, &moves);
}

/// Files of the box owned by a moved group get its new number (mount points of the host —
/// home, media, proc… — are not the box's and are skipped).
fn chgrp_tree(root: &Path, dir: &Path, moves: &[(u32, u32)]) {
    use std::os::unix::fs::MetadataExt;
    const SKIP: [&str; 10] = ["proc", "sys", "dev", "home", "media", "mnt", "tmp", "run/user", "run/media", "var/lib/favoros"];
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().into_owned();
        if SKIP.contains(&rel.as_str()) {
            continue;
        }
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if let Some(&(_, to)) = moves.iter().find(|(from, _)| *from == m.gid()) {
            let _ = std::os::unix::fs::lchown(&p, None, Some(to));
            if m.mode() & 0o7000 != 0 && !m.file_type().is_symlink() {
                // chown clears setgid/setuid bits: put them back.
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(m.mode() & 0o7777));
            }
        }
        if m.is_dir() {
            chgrp_tree(root, &p, moves);
        }
    }
}

/// `xdg-open` inside a box: links go to FavorOS (portal OpenURI → the default browser — a box
/// has none, so «Sign in with Google» in Claude/ChatGPT opened nothing); files stay with the
/// box's own xdg-open. In /usr/local/bin, ahead of the distribution's on PATH, and bound over
/// /usr/bin/xdg-open in the sandbox: Electron programs start that file by its full path.
const XDG_OPEN_SHIM: &str = r#"#!/bin/sh
# FavorOS: links open in the FavorOS default browser through the desktop portal.
case "$1" in
  *://*|mailto:*|tel:*|magnet:*)
    if command -v gdbus >/dev/null 2>&1 && gdbus call --session --dest org.freedesktop.portal.Desktop \
        --object-path /org/freedesktop/portal/desktop --method org.freedesktop.portal.OpenURI.OpenURI \
        "" "$1" "{}" >/dev/null 2>&1; then exit 0; fi
    if command -v busctl >/dev/null 2>&1 && busctl --user call org.freedesktop.portal.Desktop \
        /org/freedesktop/portal/desktop org.freedesktop.portal.OpenURI OpenURI 'ssa{sv}' "" "$1" 0 >/dev/null 2>&1; then exit 0; fi
    ;;
esac
own=/usr/local/lib/favoros/xdg-open
[ -s "$own" ] || own=/usr/bin/xdg-open
exec sh "$own" "$@"
"#;

/// Where the sandbox shows the distribution's own xdg-open; an empty file outside of it.
const XDG_OPEN_OWN: &str = "usr/local/lib/favoros/xdg-open";

/// bwrap arguments that put the FavorOS xdg-open in place of the distribution's.
fn xdg_open_binds(root: &Path) -> Vec<String> {
    let (shim, system, own) = (root.join("usr/local/bin/xdg-open"), root.join("usr/bin/xdg-open"), root.join(XDG_OPEN_OWN));
    if !shim.is_file() || !system.is_file() || !own.is_file() {
        return Vec::new();
    }
    let path = |p: &Path| p.to_string_lossy().into_owned();
    [
        ["--ro-bind".to_string(), path(&system), format!("/{XDG_OPEN_OWN}")],
        ["--ro-bind".to_string(), path(&shim), "/usr/bin/xdg-open".to_string()],
    ]
    .concat()
}

const SERVICES_SOCK: &str = "run/favor-svc.sock";

/// `x86arch` of `…/boxes/x86arch/rootfs`.
fn box_name(root: &Path) -> String {
    root.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy().into_owned()
}

/// The 32-bit libraries of a box of PC programs, once: for the first program that needs them.
fn ensure_32bit(b: &str) {
    let stamp = boxes_dir().join(b).join(".libraries-32");
    if stamp.exists() || !machine::translated(b) {
        return;
    }
    say(pick(
        "Скачиваю библиотеки для 32-битных программ, один раз…",
        "Downloading the libraries for 32-bit programs, once…",
        "Завантажую бібліотеки для 32-бітних програм, один раз…",
    ));
    translated::allow_32bit(&root_of(b), kind(b));
    let before = user_packages(b).unwrap_or_default();
    if run_in(b, &["sh", "-c", translated::install_32bit(kind(b))], false) != 0 {
        return;
    }
    let _ = fs::write(&stamp, "1\n");
    // They belong to the box: its menu and its removal go by what the person installed.
    let base = boxes_dir().join(b).join(".baseline-pkgs");
    if let (Ok(old), Some(now)) = (fs::read_to_string(&base), user_packages(b)) {
        let new: Vec<&str> = old.lines().chain(now.difference(&before).map(String::as_str)).collect();
        let _ = fs::write(&base, new.join("\n"));
    }
}

/// What a program inside a box needs to manage services: our commands and the manager's socket.
fn manager_binds(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let sock = Path::new("/").join(SERVICES_SOCK);
    if !sock.exists() || !root.join(SERVICES_SOCK).exists() {
        return vec![];
    }
    let name = box_name(root);
    // Our commands are for this processor: a box of PC programs has no libraries for them.
    let mut v = if machine::translated(&name) { vec![] } else { native::management(Path::new("/"), root) };
    // The log files of services are outside, the distribution's journalctl has nothing to show.
    v.retain(|(_, rel)| !rel.ends_with("journalctl"));
    v.push((sock, PathBuf::from(SERVICES_SOCK)));
    // Windows of the system a program asks for (the installer of pkexec).
    if Path::new("/").join(OPEN_SOCK).exists() && root.join(OPEN_SOCK).exists() {
        v.push((Path::new("/").join(OPEN_SOCK), PathBuf::from(OPEN_SOCK)));
    }
    v
}

const OPEN_SOCK: &str = "run/favor-open.sock";

fn install_xdg_open_shim(root: &Path) {
    let own = root.join(XDG_OPEN_OWN);
    if !own.exists() {
        let _ = own.parent().map(fs::create_dir_all);
        let _ = fs::write(&own, "");
    }
    let dst = root.join("usr/local/bin/xdg-open");
    if fs::read_to_string(&dst).ok().as_deref() == Some(XDG_OPEN_SHIM) {
        return;
    }
    let _ = fs::create_dir_all(root.join("usr/local/bin"));
    if fs::write(&dst, XDG_OPEN_SHIM).is_ok() {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o755));
    }
}

/// Packages some programs install on first start through `pkexec apt-get` — impossible in the
/// user's sandbox («pkexec must be setuid root»). Installed right after the program, as root.
const RUNTIME_DEPS: [(&str, &[&str]); 1] = [
    // Steam's launcher (steam_latest.deb) wants its 64- and 32-bit runtime libraries.
    // The portal pair is what its dependency check asks for in a box that has no other desktop
    // program yet.
    (
        "steam-launcher",
        &["steam-libs-amd64", "steam-libs-i386:i386", "xdg-desktop-portal", "xdg-desktop-portal-gtk"],
    ),
];

/// The packages named in the line Steam's own dependency check prints for a dry run
/// (`Would run: apt-get install … libc6:amd64 libgl1:i386 …`).
fn steamdeps_wanted(report: &str) -> Vec<String> {
    let Some(line) = report.lines().find_map(|l| l.trim().strip_prefix("Would run:")) else { return Vec::new() };
    let mut words = line.split_whitespace().skip_while(|w| *w != "install");
    words.next();
    words.filter(|w| !w.starts_with('-') && valid_deb_name(w)).map(String::from).collect()
}

/// Whatever Steam's dependency check would still ask for on start (it changes with Steam's
/// versions and with the graphics driver): installed here, so that the question never comes.
fn ensure_steam_deps(b: &str) {
    if !root_of(b).join("usr/bin/steamdeps").exists() {
        return;
    }
    let Ok(out) = enter_cmd(b, &["steamdeps", "--dry-run"]).stderr(Stdio::null()).output() else { return };
    let wanted = steamdeps_wanted(&String::from_utf8_lossy(&out.stdout));
    if wanted.is_empty() {
        return;
    }
    say(pick("Установка компонентов программы…", "Installing the program's components…", "Встановлення компонентів програми…"));
    let script = format!("apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install --no-remove -y -q {}", wanted.join(" "));
    let _ = run_tracked(b, &["sh", "-c", &script], 97.0, 99.0);
}

fn ensure_runtime_deps(b: &str) {
    ensure_desktop_base(b);
    if machine::translated(b) && translated::has_32bit_graphics(&root_of(b)) {
        ensure_32bit(b);
    }
    if !matches!(kind(b), "ubuntu" | "debian") {
        return;
    }
    let installed = |pkg: &str| {
        enter_cmd(b, &["dpkg-query", "-W", "-f", "${Status}", pkg])
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("install ok installed"))
    };
    for (program, deps) in RUNTIME_DEPS {
        if !installed(program) {
            continue;
        }
        let missing: Vec<&str> = deps.iter().copied().filter(|d| !installed(d)).collect();
        if missing.is_empty() {
            continue;
        }
        say(pick("Установка компонентов программы…", "Installing the program's components…", "Встановлення компонентів програми…"));
        let mut cmd = vec!["sh".to_string(), "-c".to_string()];
        cmd.push(format!(
            "apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -q {}",
            missing.join(" ")
        ));
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        let _ = run_tracked(b, &refs, 97.0, 99.0);
    }
    ensure_steam_deps(b);
}

/// Supplementary groups for `u` inside a box at `root`: the host's device/user groups combined
/// with the container's own gids from `root/etc/group` for groups the user belongs to (and
/// `BOX_USER_GROUPS`).
fn box_user_groups(root: &Path, u: &SessionUser) -> Vec<u32> {
    let mut groups = Vec::new();
    let mut push = |id: u32| {
        if !groups.contains(&id) {
            groups.push(id);
        }
    };
    push(u.gid);
    for &id in &u.groups {
        push(id);
    }
    if let Ok(gr) = fs::read_to_string(root.join("etc/group")) {
        for line in gr.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() < 4 {
                continue;
            }
            let member = parts[3].split(',').any(|m| m == u.name);
            if member || BOX_USER_GROUPS.contains(&parts[0]) {
                if let Ok(id) = parts[2].parse::<u32>() {
                    push(id);
                }
            }
        }
    }
    groups
}

/// uid, gid, home of `user[:group]` from the box's own account files.
fn box_user(b: &str, spec: &str) -> Option<(u32, u32, String)> {
    let root = root_of(b);
    let (user, group) = match spec.split_once(':') {
        Some((u, g)) => (u, Some(g)),
        None => (spec, None),
    };
    let pw = fs::read_to_string(root.join("etc/passwd")).ok()?;
    let f: Vec<String> = pw.lines().find(|l| l.split(':').next() == Some(user))?.split(':').map(String::from).collect();
    let uid: u32 = f.get(2)?.parse().ok()?;
    let mut gid: u32 = f.get(3)?.parse().ok()?;
    if let Some(g) = group {
        let gr = fs::read_to_string(root.join("etc/group")).ok()?;
        gid = gr.lines().find(|l| l.split(':').next() == Some(g))?.split(':').nth(2)?.parse().ok()?;
    }
    Some((uid, gid, f.get(5).cloned().unwrap_or_else(|| "/".into())))
}

/// `enter_cmd` as another user of the box and/or in a given directory of the box (services).
fn enter_cmd_as(b: &str, argv: &[&str], user: Option<&str>, cwd: Option<&str>) -> Command {
    enter_cmd_full(b, argv, user, cwd, None)
}

/// `session`: run as the desktop user (GUI programs), with the user's environment.
fn enter_cmd_full(b: &str, argv: &[&str], user: Option<&str>, cwd: Option<&str>, session: Option<&SessionUser>) -> Command {
    use std::ffi::CString;
    open_look_dirs(&root_of(b));
    sync_font_rendering(&root_of(b));
    let mut ids = user.map(|spec| box_user(b, spec).map(|(u, g, h)| (u, g, h, vec![g])).unwrap_or_else(|| die(&tr!("пользователь «{0}» не найден в контейнере {1}", "user \"{0}\" not found in container {1}", "користувача «{0}» не знайдено в контейнері {1}", spec, b))));
    if let Some(su) = session {
        ensure_box_user(b, su);
        ensure_session_links(su);
        let groups = box_user_groups(&root_of(b), su);
        ids = Some((su.uid, su.gid, su.home.clone(), groups));
    }
    let root = root_of(b);
    let home = session.map(|s| s.home.clone()).unwrap_or_else(host_home);
    let mut binds: Vec<(String, bool)> = vec![];
    // Drives are mounted in /run/media (udisks, FavorOS automount): a Steam library or a project
    // there must be the same path inside the box as in the file picker that chose it.
    for p in ["/dev", "/proc", "/sys", "/tmp", "/run/user", "/run/dbus", "/run/media", "/media", "/mnt"] {
        if Path::new(p).is_dir() {
            binds.push((p.to_string(), true));
        }
    }
    if Path::new(&home).is_dir() && home != "/root" {
        binds.push((home.clone(), true));
    }
    if Path::new("/etc/resolv.conf").exists() {
        binds.push(("/etc/resolv.conf".to_string(), false));
    }
    // Share host Adwaita icon theme and system fonts into /usr/local/share inside minimal
    // containers so GTK/Qt/Electron apps never show missing-icon placeholders.
    let mut ro_map_binds: Vec<(String, String)> = vec![];
    if Path::new("/usr/share/icons/Adwaita/symbolic").is_dir()
        && !root.join("usr/share/icons/Adwaita/symbolic").is_dir()
    {
        ro_map_binds.push((
            "/usr/share/icons/Adwaita".to_string(),
            "/usr/local/share/icons/Adwaita".to_string(),
        ));
    }
    if Path::new("/usr/share/fonts").is_dir() {
        ro_map_binds.push((
            "/usr/share/fonts".to_string(),
            "/usr/local/share/fonts/favoros".to_string(),
        ));
    }
    if machine::translated(b) {
        ro_map_binds.push((machine::TRANSLATOR.to_string(), machine::TRANSLATOR.to_string()));
    }
    let mut mounts: Vec<(CString, CString)> = vec![];
    for (src, dir) in &binds {
        let dst = root.join(src.trim_start_matches('/'));
        if *dir {
            let _ = fs::create_dir_all(&dst);
        } else if !dst.exists() || fs::symlink_metadata(&dst).is_ok_and(|m| m.file_type().is_symlink()) {
            let _ = fs::remove_file(&dst);
            let _ = fs::write(&dst, "");
        }
        if let (Ok(a), Ok(b)) = (CString::new(src.as_bytes()), CString::new(dst.to_string_lossy().as_bytes())) {
            mounts.push((a, b));
        }
    }
    sync_host_driver(&root);
    // The person's programs manage services through FavorOS. Package scripts (no session) keep
    // the distribution's systemctl: it does nothing in a chroot, as they expect.
    if session.is_some() {
        for (src, rel) in manager_binds(&root) {
            if let (Ok(a), Ok(b)) = (CString::new(src.as_os_str().as_encoded_bytes()), CString::new(root.join(rel).as_os_str().as_encoded_bytes())) {
                mounts.push((a, b));
            }
        }
    }
    for (src, dst) in hostgpu::binds(Path::new("/"), &root) {
        if let (Ok(a), Ok(b)) = (CString::new(src.as_os_str().as_encoded_bytes()), CString::new(dst.as_os_str().as_encoded_bytes())) {
            mounts.push((a, b));
        }
    }
    for (src, dst_in_box) in &ro_map_binds {
        let dst = root.join(dst_in_box.trim_start_matches('/'));
        let _ = fs::create_dir_all(&dst);
        if let (Ok(a), Ok(b)) = (CString::new(src.as_bytes()), CString::new(dst.to_string_lossy().as_bytes())) {
            mounts.push((a, b));
        }
    }
    let root_c = CString::new(root.to_string_lossy().as_bytes()).unwrap_or_default();
    let cwd = cwd.map(PathBuf::from).unwrap_or_else(|| {
        std::env::current_dir()
            .ok()
            .filter(|d| d.starts_with(&home) || d.starts_with("/tmp"))
            .unwrap_or_else(|| PathBuf::from("/"))
    });
    let cwd_c = CString::new(cwd.to_string_lossy().as_bytes()).unwrap_or_default();
    let slash = CString::new("/").unwrap_or_default();
    let moved = boxes_dir().join(b).is_symlink();
    let mut c = Command::new(argv[0]);
    c.args(&argv[1..]);
    c.env("container", "favor-box").env("FAVOR_BOX", b);
    c.env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin");
    match &ids {
        Some((_, _, h, _)) => c.env("HOME", h),
        None => c.env("HOME", &home),
    };
    if let Some(su) = session {
        c.envs(user_env(su));
    }
    let ids = ids.map(|(u, g, _, gs)| (u, g, gs));
    if std::env::var_os("LANG").is_none() {
        c.env("LANG", "C.UTF-8");
    }
    // SAFETY: only syscalls between fork and exec; all strings prepared above.
    unsafe {
        c.pre_exec(move || {
            if libc::unshare(libc::CLONE_NEWNS) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Slave, not private: a drive mounted on the host later still shows up inside
            // (/run/media), while nothing mounted inside reaches the host.
            libc::mount(std::ptr::null(), slash.as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_SLAVE, std::ptr::null());
            // The box root becomes a mount point of its own: tools that look at mountinfo
            // (pacman's disk-space check, df) see "/" inside the box.
            if libc::mount(root_c.as_ptr(), root_c.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REC, std::ptr::null()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Moved to another disk, which is mounted without set-user-ID programs: sudo needs them.
            // The box is as trusted there as here; only root writes to it.
            if moved {
                libc::mount(std::ptr::null(), root_c.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REMOUNT, std::ptr::null());
            }
            for (src, dst) in &mounts {
                if libc::mount(src.as_ptr(), dst.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REC, std::ptr::null()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if libc::chroot(root_c.as_ptr()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some((uid, gid, groups)) = &ids {
                if libc::setgroups(groups.len(), groups.as_ptr()) != 0 || libc::setgid(*gid) != 0 || libc::setuid(*uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if libc::chdir(cwd_c.as_ptr()) != 0 {
                libc::chdir(slash.as_ptr());
            }
            Ok(())
        });
    }
    c
}

fn run_in(b: &str, argv: &[&str], replace: bool) -> i32 {
    // The root file system is enough (setup runs commands before the box is marked ready).
    needs_disk(b);
    if !root_of(b).join("etc/os-release").exists() {
        die(&tr!("контейнера «{0}» нет: favor-box create {0}", "no container \"{0}\": favor-box create {0}", "контейнера «{0}» немає: favor-box create {0}", b));
    }
    let mut c = enter_cmd(b, argv);
    if replace {
        let e = c.exec();
        die(&format!("{}: {e}", argv[0]));
    }
    if gui() {
        if let Ok(f) = fs::OpenOptions::new().create(true).append(true).open(log_file()) {
            if let Ok(f2) = f.try_clone() {
                c.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
            }
        }
    }
    sh(&mut c).code().unwrap_or(1)
}

/// A human explanation of a failed package transaction, from its log.
fn explain_failure() -> String {
    let why = failure_reason(&fs::read_to_string(log_file()).unwrap_or_default());
    tr!("{1} Подробности: {}", "{1} Details: {}", "{1} Подробиці: {}", log_file().display(), why)
}

fn failure_reason(log: &str) -> &'static str {
    // pacman says these two at every installation, also when nothing is in conflict.
    let log = log.to_lowercase().replace("looking for conflicting packages", "").replace("checking for file conflicts", "");
    let has = |p: &[&str]| p.iter().any(|x| log.contains(x));
    if has(&["does not match system", "package architecture is not valid", "does not have a compatible architecture", "intended for a different architecture", "is not available for the"]) {
        pick("Этот пакет собран для другого процессора и на этом устройстве не запустится.", "This package is built for another processor and will not start on this device.", "Цей пакет зібрано для іншого процесора, на цьому пристрої він не запуститься.")
    } else if has(&["no space left", "not enough free disk space", "you don't have enough free space"]) {
        pick("Недостаточно места на диске.", "Not enough disk space.", "Недостатньо місця на диску.")
    } else if has(&["failed retrieving", "could not resolve", "temporary failure resolving", "failed to fetch", "connection timed out", "cannot download", "curl error", "failed to download"]) {
        pick(
            "Не удалось скачать файлы — проверьте подключение к интернету и попробуйте ещё раз.",
            "Could not download the files. Check your internet connection and try again.",
            "Не вдалося завантажити файли — перевірте підключення до інтернету та спробуйте ще раз.",
        )
    } else if has(&["target not found", "unable to locate package", "no match for argument", "could not find"]) {
        pick("Пакет не найден в репозиториях.", "Package not found in the repositories.", "Пакет не знайдено в репозиторіях.")
    } else if has(&["conflict", "breaks", "unmet dependencies", "could not satisfy dependencies"]) {
        pick("Пакет конфликтует с уже установленными программами.", "The package conflicts with programs already installed.", "Пакет конфліктує з уже встановленими програмами.")
    } else {
        pick("Установка не удалась.", "Installation failed.", "Встановлення не вдалося.")
    }
}

/// Full output of package tools while the installer window shows progress.
fn log_file() -> PathBuf {
    // /run when root (nobody else writes there), /tmp otherwise.
    let dir = if unsafe { libc::getuid() } == 0 { "/run" } else { "/tmp" };
    PathBuf::from(format!("{dir}/favor-install-{}.log", std::process::id()))
}

/// Runs a package transaction, turning its output into progress in [from, to].
fn run_tracked(b: &str, argv: &[&str], from: f64, to: f64) -> i32 {
    if !gui() {
        return run_in(b, argv, false);
    }
    use std::io::BufRead;
    let mut c = enter_cmd(b, argv);
    c.env("DEBIAN_FRONTEND", "noninteractive").stdin(Stdio::null()).stdout(Stdio::piped());
    if let Ok(f) = fs::OpenOptions::new().create(true).append(true).open(log_file()) {
        c.stderr(Stdio::from(f));
    }
    let Ok(mut child) = c.spawn() else { return 1 };
    let mut log = fs::OpenOptions::new().create(true).append(true).open(log_file()).ok();
    if let Some(out) = child.stdout.take() {
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(l) = log.as_mut() {
                let _ = writeln!(l, "{line}");
            }
            if let Some((p, msg)) = parse_progress(&line) {
                progress(from + (to - from) * p / 100.0);
                if !msg.is_empty() {
                    event("DETAIL", &[&msg]);
                }
            }
        }
    }
    child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
}

/// apt `Status-Fd` lines (`dlstatus:pkg:42.5:Downloading…`, `pmstatus:pkg:70:Installing…`;
/// downloads count for the first 40 %), dnf / pacman `[ 3/10]` / `( 3/10)` counters.
fn parse_progress(line: &str) -> Option<(f64, String)> {
    let mut it = line.splitn(4, ':');
    let kind = it.next()?;
    if kind == "dlstatus" || kind == "pmstatus" {
        let _pkg = it.next()?;
        let pct: f64 = it.next()?.trim().parse().ok()?;
        let msg = it.next().unwrap_or("").trim().to_string();
        let p = if kind == "dlstatus" { pct * 0.4 } else { 40.0 + pct * 0.6 };
        return Some((p, msg));
    }
    let t = line.trim_start();
    let (open, close) = match t.chars().next()? {
        '(' => ('(', ')'),
        '[' => ('[', ']'),
        _ => return None,
    };
    let inner = t.strip_prefix(open)?.split(close).next()?;
    let (a, b) = inner.split_once('/')?;
    let (a, b): (f64, f64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (b > 0.0 && a <= b).then(|| (100.0 * a / b, t.split(close).nth(1).unwrap_or("").trim().to_string()))
}

/// Creates the box on first use, silently: the user only asked for a program.
fn ensure(b: &str, _assume_yes: bool) {
    if exists(b) {
        return;
    }
    let _lock = lock_box(b);
    if !exists(b) {
        create(b);
    }
}

/// The boxes every FavorOS has, for a system that did not get them from its installation media.
/// Each one in a process of its own: a failure of one leaves the others.
fn fill() -> i32 {
    let Ok(me) = std::env::current_exe() else { return 1 };
    let mut code = 0;
    for b in favor_sys::extras::BOXES {
        if exists(b) {
            continue;
        }
        let _ = fs::create_dir_all(boxes_dir());
        if favor_sys::extras::free_bytes(&boxes_dir()) < favor_sys::extras::KEEP_FREE + (4 << 30) {
            break;
        }
        if !Command::new(&me).args(["fill", b]).status().is_ok_and(|s| s.success()) {
            code = 1;
        }
    }
    code
}

/// `*.wants/*.service` in a box (what its packages enabled).
fn wanted_units(root: &Path) -> Vec<String> {
    let mut v = vec![];
    for e in fs::read_dir(root.join("etc/systemd/system")).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().ends_with(".wants") {
            for u in fs::read_dir(e.path()).into_iter().flatten().flatten() {
                if let Some(n) = u.file_name().to_string_lossy().strip_suffix(".service") {
                    if !n.contains('@') {
                        v.push(n.to_string());
                    }
                }
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Installable service units shipped in a box (`[Install]` section, not templates).
fn installable_units(root: &Path) -> Vec<String> {
    let mut v = vec![];
    for dir in ["usr/lib/systemd/system", "lib/systemd/system", "etc/systemd/system"] {
        for e in fs::read_dir(root.join(dir)).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(n) = name.strip_suffix(".service") else { continue };
            if n.contains('@') || !e.path().is_file() {
                continue;
            }
            let text = fs::read_to_string(e.path()).unwrap_or_default();
            if text.lines().any(|l| l.trim_start().starts_with("WantedBy=")) {
                v.push(n.to_string());
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Units that appeared since the last snapshot (`known`) and are not enabled yet: a program
/// installed together with its daemon (LACT and `lactd`, Arch ships it disabled).
fn units_to_enable(now: &[String], known: &[String], wanted: &[String]) -> Vec<String> {
    now.iter().filter(|n| !known.contains(n) && !wanted.contains(n)).cloned().collect()
}

/// The candidate units whose unit file is one of the given package files.
fn units_of_packages(candidates: &[String], files: &[String]) -> Vec<String> {
    candidates
        .iter()
        .filter(|n| {
            let tail = format!("/systemd/system/{n}.service");
            files.iter().any(|f| f.ends_with(&tail))
        })
        .cloned()
        .collect()
}

/// A program the person installed from the menu that brings its own service gets it running,
/// as its setup guide would tell them to (`systemctl enable --now`). Only when the same install
/// added an app to the menu; libraries and servers pulled in otherwise stay as packaged.
fn enable_new_app_services(b: &str, app_added: bool) {
    let root = root_of(b);
    let snap = boxes_dir().join(b).join(".unit-files");
    let now = installable_units(&root);
    let first = !snap.exists();
    let known: Vec<String> = fs::read_to_string(&snap).unwrap_or_default().lines().map(String::from).collect();
    let _ = fs::write(&snap, now.join("\n"));
    if first || !app_added || !Path::new("/run/favor-svc.sock").exists() {
        return;
    }
    let candidates = units_to_enable(&now, &known, &wanted_units(&root));
    if candidates.is_empty() {
        return;
    }
    // Only the services of packages the person asked for (lactd of `lact`), not those of
    // dependencies pulled in with it (lm_sensors, sensord).
    let base: std::collections::BTreeSet<String> =
        fs::read_to_string(boxes_dir().join(b).join(".baseline-pkgs")).unwrap_or_default().lines().map(String::from).collect();
    let mut files: Vec<String> = vec![];
    for p in user_packages(b).unwrap_or_default().iter().filter(|p| !base.contains(*p)) {
        files.extend(package_files(b, p));
    }
    for n in units_of_packages(&candidates, &files) {
        say(&tr!("Запуск службы {0}…", "Starting service {0}…", "Запуск служби {0}…", n));
        let _ = Command::new("systemctl").args(["enable", "--now", &n]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// Services a package just enabled start right away, as on the distro itself
/// (favor-svc runs them inside the box; base-system units of the box are skipped there).
fn start_package_services(b: &str) {
    if !Path::new("/run/favor-svc.sock").exists() {
        return;
    }
    let base_file = boxes_dir().join(b).join(".baseline-units");
    if !base_file.exists() {
        // Box from before baselines: its current services are its base system.
        let _ = fs::write(&base_file, wanted_units(&root_of(b)).join("\n"));
    }
    let base: Vec<String> = fs::read_to_string(&base_file)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    let _ = Command::new("systemctl").arg("daemon-reload").stdout(Stdio::null()).stderr(Stdio::null()).status();
    let current: Vec<String> = wanted_units(&root_of(b))
        .into_iter()
        .filter(|n| !base.contains(n) && !favor_config::services::never_from_box(n))
        .collect();
    // Services of packages removed since last time stop (no init in the box ran their prerm).
    let seen_file = boxes_dir().join(b).join(".package-units");
    for n in fs::read_to_string(&seen_file).unwrap_or_default().lines().filter(|n| !n.is_empty() && !current.iter().any(|c| c == n)) {
        let _ = Command::new("systemctl").args(["stop", n]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let _ = fs::write(&seen_file, current.join("\n"));
    for n in current {
        let active = Command::new("systemctl")
            .args(["is-active", "-q", &n])
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !active {
            say(&tr!("Запуск службы {0}…", "Starting service {0}…", "Запуск служби {0}…", n));
            let _ = Command::new("systemctl").args(["start", &n]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }
}

/// Core system/ABI/GPU/Wayland/audio/IPC libraries that must NEVER be exported from a distro
/// container onto the main FavorOS host (the host image's own copies always own these).
const NEVER_EXPORT_HOST_LIB_PREFIXES: &[&str] = &[
    "libc.so",
    "ld-linux",
    "libm.so",
    "libmvec.so",
    "libdl.so",
    "librt.so",
    "libpthread.so",
    "libresolv.so",
    "libnss_",
    "libnsl.so",
    "libutil.so",
    "libanl.so",
    "libBrokenLocale.so",
    "libstdc++.so",
    "libgcc_s.so",
    "libwayland-",
    "libEGL",
    "libGL.so",
    "libGLX",
    "libGLES",
    "libGLdispatch",
    "libOpenGL",
    "libvulkan",
    "libdrm",
    "libgbm",
    "libgallium",
    "libpipewire",
    "libspa-",
    "libdbus-1.so",
    "libsystemd",
    "libudev",
    "libpam",
    "libselinux",
    "libcap.so",
];

/// True when `name` is a safe supplemental shared library to symlink into `/var/lib/favoros/extra-libs`.
fn is_exportable_host_lib(name: &str) -> bool {
    if name.is_empty() || name.starts_with('.') {
        return false;
    }
    if !(name.ends_with(".so") || name.contains(".so.")) {
        return false;
    }
    !NEVER_EXPORT_HOST_LIB_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// Resolves a library entry inside a container `rootfs`, anchoring absolute symlink targets
/// (such as `/lib/x86_64-linux-gnu/libfoo.so.1.2`) to `rootfs` instead of the host filesystem.
/// Returns the resolved host-side file path if it points to a regular file inside `rootfs`.
fn resolve_container_lib_target(rootfs: &Path, entry_path: &Path) -> Option<PathBuf> {
    let mut cur = entry_path.to_path_buf();
    for _ in 0..8 {
        let meta = fs::symlink_metadata(&cur).ok()?;
        if meta.file_type().is_file() {
            return Some(cur);
        }
        if !meta.file_type().is_symlink() {
            return None;
        }
        let link = fs::read_link(&cur).ok()?;
        cur = if link.is_absolute() {
            rootfs.join(link.strip_prefix("/").ok()?)
        } else {
            cur.parent()?.join(link)
        };
    }
    None
}

/// Exposes missing shared libraries from installed distro containers (`ubuntu`, `debian`, `fedora`,
/// `arch`) as fallback symlinks in `extra_dir` (e.g. `/var/lib/favoros/extra-libs`).
///
/// Any library that already exists in `host_lib_dirs` is skipped (and previously exported symlinks
/// for it are pruned) so the atomic FavorOS host always wins. Returns `true` if `extra_dir` changed.
fn sync_host_extra_libs_in(
    extra_dir: &Path,
    host_lib_dirs: &[&Path],
    box_lib_dirs: &[(PathBuf, PathBuf)],
) -> bool {
    let mut desired: std::collections::BTreeMap<String, PathBuf> = std::collections::BTreeMap::new();
    for (rootfs, dir) in box_lib_dirs {
        let Ok(rd) = fs::read_dir(dir) else { continue };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_exportable_host_lib(&name) {
                continue;
            }
            if desired.contains_key(&name) {
                continue;
            }
            if host_lib_dirs.iter().any(|hd| hd.join(&name).exists()) {
                continue;
            }
            if let Some(target) = resolve_container_lib_target(rootfs, &entry.path()) {
                desired.insert(name, target);
            }
        }
    }

    if desired.is_empty() && !extra_dir.is_dir() {
        return false;
    }
    if fs::create_dir_all(extra_dir).is_err() {
        return false;
    }

    let mut changed = false;

    // Remove stale, broken, or now-redundant symlinks from extra_dir.
    if let Ok(rd) = fs::read_dir(extra_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            match desired.get(&name) {
                Some(want_target) => {
                    if fs::read_link(&path).ok().as_ref() != Some(want_target) {
                        let _ = fs::remove_file(&path);
                        if std::os::unix::fs::symlink(want_target, &path).is_ok() {
                            changed = true;
                        }
                    }
                }
                None => {
                    if fs::remove_file(&path).is_ok() {
                        changed = true;
                    }
                }
            }
        }
    }

    // Add newly available symlinks.
    for (name, target) in &desired {
        let dst = extra_dir.join(name);
        if dst.symlink_metadata().is_err() {
            if std::os::unix::fs::symlink(target, &dst).is_ok() {
                changed = true;
            }
        }
    }

    changed
}

/// Syncs container-provided supplemental `.so` libraries into `/var/lib/favoros/extra-libs`
/// and refreshes `/etc/ld.so.cache` via `/sbin/ldconfig -X` so native host apps use them immediately.
fn sync_host_extra_libs() {
    let extra_dir = favor_config::favor_root().join("extra-libs");
    let host_dirs = [
        Path::new(favor_config::arch::LIB_DIR),
        Path::new(&favor_config::arch::LIB_DIR["/usr".len()..]),
    ];
    let mut box_lib_dirs = Vec::new();
    for (id, rel) in [
        ("ubuntu", &favor_config::arch::LIB_DIR[1..]),
        ("debian", &favor_config::arch::LIB_DIR[1..]),
        ("fedora", "usr/lib64"),
        ("arch", "usr/lib"),
    ] {
        if exists(id) {
            let root = root_of(id);
            let p = root.join(rel);
            if p.is_dir() {
                box_lib_dirs.push((root, p));
            }
        }
    }
    let changed = sync_host_extra_libs_in(&extra_dir, &host_dirs, &box_lib_dirs);
    if changed && unsafe { libc::getuid() } == 0 && Path::new("/sbin/ldconfig").is_file() {
        let _ = Command::new("/sbin/ldconfig")
            .arg("-X")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Checks `ldd` on the main FavorOS host and returns missing shared library SONAMEs.
fn host_missing_libs(path: &Path) -> Vec<String> {
    let Ok(out) = favor_fileops::unpriv::as_session_user(&mut Command::new("ldd")).arg(path).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut missing = Vec::new();
    for line in text.lines() {
        if let Some((left, right)) = line.split_once("=>") {
            if right.trim() == "not found" {
                let lib = left.trim().to_string();
                if !lib.is_empty() && !missing.contains(&lib) {
                    missing.push(lib);
                }
            }
        }
    }
    missing
}

/// Well-known host libraries required by `.run` installers such as DaVinci Resolve.
fn known_installer_missing_libs(path: &Path) -> Vec<String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !(name.contains("davinci") || name.contains("resolve")) {
        return Vec::new();
    }
    const RESOLVE_LIBS: &[&str] = &[
        "libapr-1.so.0",
        "libaprutil-1.so.0",
        "libGLU.so.1",
        "libOpenCL.so.1",
        "libxcb-cursor.so.0",
        "libxcb-icccm.so.4",
        "libxcb-image.so.0",
        "libxcb-keysyms.so.1",
        "libxcb-render-util.so.0",
        "libxcb-xinerama.so.0",
        "libxkbcommon-x11.so.0",
        "libfuse.so.2",
        "libasound.so.2",
        "libcrypt.so.1",
    ];
    let extra = favor_config::favor_root().join("extra-libs");
    RESOLVE_LIBS
        .iter()
        .filter(|lib| {
            !Path::new(favor_config::arch::LIB_DIR).join(lib).exists()
                && !Path::new(&favor_config::arch::LIB_DIR["/usr".len()..]).join(lib).exists()
                && !extra.join(lib).exists()
        })
        .map(|s| (*s).to_string())
        .collect()
}

/// Installs candidate Debian/Ubuntu packages providing `items` (SONAMEs or package names) into `b`.
fn install_deb_candidates(b: &str, items: &[String], from: f64, to: f64) -> i32 {
    let mut wanted_pkgs: Vec<String> = Vec::new();
    for spec in items {
        for cand in soname_to_deb_candidates(spec) {
            if !wanted_pkgs.contains(&cand) {
                wanted_pkgs.push(cand);
            }
        }
    }
    // Names come from an untrusted program's library list and go into a shell line: only
    // what a Debian package name may be (lower-case letters, digits, + - . and an :arch).
    wanted_pkgs.retain(|p| valid_deb_name(p));
    if wanted_pkgs.is_empty() {
        return 0;
    }
    let list = wanted_pkgs.join(" ");
    let script = format!(
        "set -e; export DEBIAN_FRONTEND=noninteractive; \
         apt-get update -qq >/dev/null 2>&1 || true; \
         avail=''; \
         for p in {list}; do \
           dpkg -s \"$p\" >/dev/null 2>&1 && continue; \
           apt-cache show \"$p\" >/dev/null 2>&1 && avail=\"$avail $p\"; \
         done; \
         if [ -n \"$avail\" ]; then \
           apt-get install -y --no-install-recommends -o APT::Status-Fd=1 $avail; \
         fi"
    );
    if gui() {
        run_tracked(b, &["sh", "-c", &script], from, to)
    } else {
        run_in(b, &["sh", "-c", &script], false)
    }
}

/// Fetches packages providing `sonames` (and any missing libs of `target`) into the `ubuntu`
/// service container and exposes the resulting missing `.so` libraries onto the main FavorOS host
/// via `/var/lib/favoros/extra-libs` + `/sbin/ldconfig -X`.
fn fetch_libs_for_host_with_target(sonames: &[String], target: Option<&Path>) -> i32 {
    let mut wanted: Vec<String> = sonames.to_vec();
    if let Some(t) = target {
        for lib in host_missing_libs(t) {
            if !wanted.contains(&lib) {
                wanted.push(lib);
            }
        }
        for lib in known_installer_missing_libs(t) {
            if !wanted.contains(&lib) {
                wanted.push(lib);
            }
        }
    }
    if wanted.is_empty() {
        sync_host_extra_libs();
        progress(100.0);
        event("DONE", &["0"]);
        return 0;
    }

    progress(2.0);
    let b = if !exists("ubuntu") && exists("debian") { "debian" } else { "ubuntu" };
    if !exists(b) {
        say(&tr!(
            "Подготовка сервисной среды {0} для загрузки библиотек…",
            "Preparing {0} service container to fetch libraries…",
            "Підготовка сервісного середовища {0} для завантаження бібліотек…",
            b
        ));
    }
    ensure(b, true);
    clear_stale_locks(b);
    sync_host_apt(b);
    let _lock = lock_box(b);

    say(pick(
        "Поиск и загрузка недостающих библиотек…",
        "Searching and downloading missing libraries…",
        "Пошук і завантаження відсутніх бібліотек…",
    ));
    progress(42.0);
    let code = install_deb_candidates(b, &wanted, 42.0, 86.0);
    if code != 0 {
        event("ERROR", &[&explain_failure()]);
        return code;
    }

    say(pick(
        "Подключение библиотек к основной системе…",
        "Connecting libraries to the host system…",
        "Підключення бібліотек до основної системи…",
    ));
    progress(88.0);
    sync_host_extra_libs();

    // Second pass for transitive dependencies newly revealed by `ldd` after the first wave.
    if let Some(t) = target {
        let still_missing: Vec<String> = host_missing_libs(t)
            .into_iter()
            .filter(|lib| !wanted.contains(lib))
            .collect();
        if !still_missing.is_empty() {
            say(pick(
                "Догрузка связанных библиотек…",
                "Downloading transitive libraries…",
                "Дозавантаження пов'язаних бібліотек…",
            ));
            let code2 = install_deb_candidates(b, &still_missing, 90.0, 96.0);
            if code2 != 0 {
                event("ERROR", &[&explain_failure()]);
                return code2;
            }
            sync_host_extra_libs();
        }
    }

    progress(100.0);
    event("DONE", &["0"]);
    0
}

fn fetch_libs_for_host(sonames: &[String]) -> i32 {
    fetch_libs_for_host_with_target(sonames, None)
}

/// The system's language inside a box. The images of Arch have none, not even English, and a C++
/// program that asks for the person's language (`std::locale("")`) ends right at its start.
/// $1 is the language (`ru_RU`). As a folder of its own: Arch empties the common archive.
const MAKE_LOCALE: &str = r#"
there() { locale -a 2>/dev/null | grep -qixE "$1\.utf-?8"; }
there "$1" && exit 0
if [ ! -e "/usr/share/i18n/locales/$1" ]; then
    if command -v apt-get; then DEBIAN_FRONTEND=noninteractive timeout 120 apt-get install -y -q locales
    elif command -v dnf; then timeout 120 dnf install -y "glibc-langpack-${1%%_*}"
    fi
    there "$1" && exit 0
fi
mkdir -p /usr/lib/locale
localedef -i "$1" -f UTF-8 --no-archive "/usr/lib/locale/$1.UTF-8"
there "$1"
"#;

fn system_locale() -> &'static str {
    favor_config::i18n::language(&favor_config::Settings::load(&favor_config::favor_root()).locale.language).locale
}

fn has_locale_folder(root: &Path, locale: &str) -> bool {
    ["UTF-8", "utf8"].iter().any(|c| root.join("usr/lib/locale").join(format!("{locale}.{c}")).join("LC_CTYPE").exists())
}

/// Where a box notes the language it could not get.
fn no_locale_note(b: &str) -> PathBuf {
    boxes_dir().join(b).join(".no-locale")
}

fn ensure_locale(b: &str) {
    let locale = system_locale();
    if has_locale_folder(&root_of(b), locale) {
        return;
    }
    let note = no_locale_note(b);
    // Not at every start: it may need the network.
    let tried = fs::metadata(&note).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age.as_secs() < 24 * 3600));
    if tried && fs::read_to_string(&note).is_ok_and(|t| t == locale) {
        return;
    }
    let made = enter_cmd(b, &["sh", "-c", MAKE_LOCALE, "sh", locale])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let _ = if made { fs::remove_file(&note) } else { fs::write(&note, locale) };
}

fn sync_box(b: &str, quiet: bool) {
    let Some(d) = distro(b) else { return };
    if !exists(b) {
        return;
    }
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        ensure_locale(b);
    }
    start_package_services(b);
    let _ = d;
    // Only the programs the person installed reach the menu, not those pulled in as
    // dependencies (XTerm came with Steam and could not be removed on its own).
    let allowed = user_desktop_files(b);
    let added = export::sync(b, &root_of(b), &export::apps_dir(), allowed.as_ref());
    // Console programs of user-installed packages as host commands (`apt install mc`, then `mc`).
    let before = unanswered();
    versions::sync_menu();
    if let Some(mut pkgs) = user_packages(b) {
        let asked = asked_packages(b);
        pkgs.extend(asked.iter().cloned());
        let along = came_along(b, &pkgs, &asked);
        export::sync_user_bins(
            b,
            &root_of(b),
            &boxes_dir().join(b),
            &export::bin_dir(),
            &pkgs,
            &asked,
            &along,
            |pkg| package_files(b, pkg),
        );
    }
    if !quiet && !gui() {
        for p in unanswered().into_iter().filter(|p| !before.iter().any(|q| q.id == p.id && q.places == p.places)) {
            say(&tr!(
                "{0} есть в нескольких местах: {1}. Какую версию запускать, система спросит при первом запуске",
                "{0} is in several places: {1}. The system will ask which one to use at the first start",
                "{0} є в кількох місцях: {1}. Яку версію запускати, система запитає під час першого запуску",
                p.title,
                place_names(&p.places)
            ));
        }
    }
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        if let Some(su) = session_user() {
            ensure_box_user(b, &su);
        }
        install_xdg_open_shim(&root_of(b));
        // Mount points for exported commands run as the user (favor-box exec / bwrap).
        for p in ["home", "media", "mnt", "run/user", "run/dbus", "run/media", "var/lib/favoros/drive_c"] {
            let _ = fs::create_dir_all(root_of(b).join(p));
        }
        if machine::translated(b) {
            let _ = fs::create_dir_all(root_of(b).join(machine::TRANSLATOR.trim_start_matches('/')));
        }
        for s in [SERVICES_SOCK, OPEN_SOCK] {
            let sock = root_of(b).join(s);
            if !sock.exists() {
                let _ = fs::write(sock, "");
            }
        }
    }
    enable_new_app_services(b, !added.is_empty());
    maybe_notify_lact_gpu(b);
    sync_host_extra_libs();
    for a in &added {
        event("APP", &[&a.name, &a.icon, &a.desktop.to_string_lossy()]);
        if !quiet && !gui() {
            say(&tr!("В меню добавлено: {}", "Added to the menu: {}", "Додано до меню: {}", a.name));
        }
    }
}

/// Package-manager front-end on the host: forwards into the right box, then refreshes the menu.
/// Repositories and keys added "on FavorOS" the Debian way (`/etc/apt/sources.list.d`,
/// `/usr/share/keyrings`, `/etc/apt/trusted.gpg.d`, `/etc/apt/preferences.d` — favor-init points
/// these at `system/apt`) go into the Ubuntu/Debian box before apt runs there, so install
/// instructions written for Ubuntu work word for word. What came from outside is listed in
/// `.favor-host` in each box folder and goes away when it is removed outside; the box's own
/// files are never touched.
fn sync_host_apt(b: &str) {
    if machine::translated(b) {
        return;
    }
    let host = favor_config::favor_root().join("system/apt");
    let root = root_of(b);
    let pairs = [
        (host.join("sources.list.d"), root.join("etc/apt/sources.list.d")),
        (host.join("trusted.gpg.d"), root.join("etc/apt/trusted.gpg.d")),
        (host.join("preferences.d"), root.join("etc/apt/preferences.d")),
        (host.join("keyrings"), root.join("usr/share/keyrings")),
    ];
    for (src, dst) in pairs {
        let _ = fs::create_dir_all(&dst);
        let manifest = dst.join(".favor-host");
        let before: Vec<String> =
            fs::read_to_string(&manifest).unwrap_or_default().lines().map(str::to_string).filter(|l| !l.is_empty()).collect();
        let mut now: Vec<String> = Vec::new();
        for e in fs::read_dir(&src).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || !e.path().is_file() {
                continue;
            }
            let target = dst.join(&name);
            // A box file of the same name that did not come from outside stays the box's.
            if target.exists() && !before.contains(&name) {
                continue;
            }
            if fs::read(e.path()).ok() != fs::read(&target).ok() {
                let _ = fs::copy(e.path(), &target);
            }
            now.push(name);
        }
        for gone in before.iter().filter(|n| !now.contains(n)) {
            let _ = fs::remove_file(dst.join(gone));
        }
        let _ = fs::write(&manifest, now.join("\n"));
    }
}

fn pm(cmd: &str, args: &[String]) -> i32 {
    let b = match cmd {
        "apt" | "apt-get" | "apt-cache" | "dpkg" => "ubuntu",
        "dnf" | "yum" | "rpm" => "fedora",
        _ => "arch",
    };
    let b = if kind(b) == "ubuntu" && !exists("ubuntu") && exists("debian") { "debian" } else { b };
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } != 0 {
        // As in Ubuntu: searching and listing need no sudo, installing does.
        let root = root_of(b);
        if pm_read_only(cmd, args) && root.join("etc/os-release").exists() {
            let mut argv = vec![cmd];
            argv.extend(args.iter().map(String::as_str));
            let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string());
            let e = bwrap_cmd(&root, &argv, cwd.as_deref()).exec();
            die(&format!("{cmd}: {e}"));
        }
        eprintln!(
            "{}",
            tr!(
                "{0}: нужны права администратора — запустите: sudo {0} {1}",
                "{0}: administrator rights are needed — run: sudo {0} {1}",
                "{0}: потрібні права адміністратора — запустіть: sudo {0} {1}",
                cmd,
                args.join(" ")
            )
        );
        return 100;
    }
    if exists(b) {
        clear_stale_locks(b);
    }
    let yes = args.iter().any(|a| a == "-y" || a == "--yes" || a == "--assumeyes" || a == "--noconfirm");
    // `dpkg -i x.deb` / `rpm -i x.rpm`: install with dependency resolution.
    if (cmd == "dpkg" && args.iter().any(|a| a == "-i" || a == "--install"))
        || (cmd == "rpm" && args.iter().any(|a| a.starts_with("-i") || a.starts_with("-U") || a.starts_with("--install")))
    {
        let files: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
        let mut code = 0;
        for f in files {
            code = code.max(install(Path::new(f), false));
        }
        return code;
    }
    ensure(b, yes);
    refresh_setup(b);
    if kind(b) == "ubuntu" || kind(b) == "debian" {
        sync_host_apt(b);
    }
    if is_install(cmd, args) {
        freshen(b);
    }
    let mut argv: Vec<String> = vec![];
    if cmd == "yay" || cmd == "paru" {
        ensure_yay(b);
        argv.extend(["sudo", "-H", "-u", "builder", "yay"].map(String::from));
    } else {
        argv.push(cmd.to_string());
    }
    argv.extend(args.iter().cloned());
    // Ubuntu and Debian have no package "python" any more, only this one with the command.
    if kind(b) == "ubuntu" || kind(b) == "debian" {
        for a in argv.iter_mut().filter(|a| *a == "python") {
            *a = "python-is-python3".into();
        }
    }
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let code = run_in(b, &refs, false);
    ensure_runtime_deps(b);
    if code == 0 {
        note_asked(b, cmd, args);
    }
    sync_box(b, false);
    if is_removal(cmd, args) {
        drop_box_if_unused(b);
    }
    code
}

/// Package-manager calls that only read (search, show, list, query).
fn pm_read_only(cmd: &str, args: &[String]) -> bool {
    let first = args.iter().find(|a| !a.starts_with('-')).map(String::as_str);
    let has = |flags: &[&str]| args.iter().any(|a| flags.contains(&a.as_str()));
    match cmd {
        "apt-cache" => true,
        "apt" | "apt-get" => matches!(
            first,
            Some("search" | "show" | "list" | "policy" | "depends" | "rdepends" | "showsrc" | "madison")
        ),
        "dpkg" => has(&["-l", "--list", "-L", "--listfiles", "-s", "--status", "-S", "--search", "-p", "--print-avail", "--print-architecture", "--version"]),
        "rpm" => args.iter().any(|a| a.starts_with("-q") || a == "--query"),
        "pacman" => args.iter().any(|a| {
            a.starts_with("-Q") || a.starts_with("-F") || (a.len() > 2 && a.starts_with("-S") && a[2..].chars().all(|c| c == 's' || c == 'i'))
        }),
        _ => false,
    }
}

/// AUR: a `builder` user with password-less sudo and yay (from yay-bin) in the Arch box.
/// Box tweaks added after a box was created (older favor-box): applied again, idempotent.
/// Several Arch mirrors (the image ships one; when it is slow every install fails).
const PC_MIRRORS: &str = "# FavorOS: geo-routed mirror first, pacman falls back to the next one.\n\
Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch\n\
Server = https://mirror.rackspace.com/archlinux/$repo/os/$arch\n\
Server = https://mirrors.edge.kernel.org/archlinux/$repo/os/$arch\n\
Server = https://mirror.leaseweb.net/archlinux/$repo/os/$arch\n\
Server = https://mirrors.kernel.org/archlinux/$repo/os/$arch\n";
/// Arch on ARM is a distribution of its own, with other servers and another folder order.
const ARM_MIRRORS: &str = "# FavorOS: the servers of Arch Linux ARM, pacman falls back to the next one.\n\
Server = https://de3.mirror.archlinuxarm.org/$arch/$repo\n\
Server = https://ca.us.mirror.archlinuxarm.org/$arch/$repo\n\
Server = https://fl.us.mirror.archlinuxarm.org/$arch/$repo\n\
Server = http://mirror.archlinuxarm.org/$arch/$repo\n";
/// Whose signatures the packages of the Arch box carry.
fn arch_keyring(b: &str) -> &'static str {
    if arch_for_pc(b) { "archlinux" } else { "archlinuxarm" }
}

fn arch_mirrors(b: &str) -> &'static str {
    if arch_for_pc(b) { PC_MIRRORS } else { ARM_MIRRORS }
}

fn arch_for_pc(b: &str) -> bool {
    cfg!(not(target_arch = "aarch64")) || machine::translated(b)
}

fn refresh_setup(b: &str) {
    if kind(b) == "arch" {
        // A box from the installation media has no secret key: every computer makes its own.
        if !root_of(b).join("etc/pacman.d/gnupg/private-keys-v1.d").is_dir() {
            let _ = fs::remove_dir_all(root_of(b).join("etc/pacman.d/gnupg"));
            say(pick("Подготавливаю ключи pacman…", "Preparing pacman keys…", "Готую ключі pacman…"));
            let _ = run_in(b, &["sh", "-c", &format!("pacman-key --init && pacman-key --populate {}", arch_keyring(b))], false);
        }
        let ml = root_of(b).join("etc/pacman.d/mirrorlist");
        if !fs::read_to_string(&ml).unwrap_or_default().contains("# FavorOS") {
            let _ = fs::write(&ml, arch_mirrors(b));
        }
        let conf = root_of(b).join("etc/pacman.conf");
        if let Ok(t) = fs::read_to_string(&conf) {
            if !t.lines().any(|l| l.trim() == "DisableSandbox") {
                let _ = fs::write(&conf, t.replacen("[options]", "[options]\nDisableSandbox", 1));
            }
        }
    }
}

/// Package lists older than a day name files the mirrors no longer have: refreshed before an
/// install. Arch is brought up to date as a whole, its packages fit only each other's newest
/// versions. Fedora looks after its lists itself.
fn freshen(b: &str) {
    let stamp = boxes_dir().join(b).join(".fresh");
    let recent = fs::metadata(&stamp).and_then(|m| m.modified()).is_ok_and(|t| {
        // A clock that was set back must not keep old lists for years.
        t.elapsed().map_or(false, |age| age < std::time::Duration::from_secs(24 * 3600))
    });
    if recent {
        return;
    }
    let args: &[&str] = match kind(b) {
        "ubuntu" | "debian" => &["apt-get", "update"],
        "arch" => &["pacman", "-Syu", "--noconfirm"],
        _ => return,
    };
    say(pick("Обновляю список пакетов…", "Updating the package list…", "Оновлюю список пакетів…"));
    if run_in(b, args, false) == 0 {
        let _ = fs::write(&stamp, "");
    }
}

/// `apt install …`, `pacman -S …`, `yay …`: something new comes in.
fn is_install(cmd: &str, args: &[String]) -> bool {
    match cmd {
        "apt" | "apt-get" => args.iter().any(|a| a == "install"),
        "pacman" | "yay" | "paru" => args.iter().any(|a| a.starts_with("-S") && !a.contains(['s', 'i', 'c', 'y'])),
        _ => false,
    }
}

/// The account in the Arch box that builds AUR packages (makepkg refuses root). A system account:
/// an ordinary one got the number 1000, which `ensure_box_user` then gave to the person, and after
/// the first package no other could be built. Boxes from before get it back here.
const MAKE_BUILDER: &str = "set -e\n\
    groupadd -r -f favor-aur\n\
    useradd -r -m -d /home/builder -s /bin/bash -g favor-aur builder\n\
    chown -R builder:favor-aur /home/builder\n\
    echo 'builder ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/builder\n";

fn has_account(passwd: &str, name: &str) -> bool {
    passwd.lines().any(|l| l.split(':').next() == Some(name))
}

fn ensure_builder(b: &str) {
    // Entering the box gives the person their number first.
    if run_in(b, &["true"], false) != 0 || has_account(&fs::read_to_string(root_of(b).join("etc/passwd")).unwrap_or_default(), "builder") {
        return;
    }
    if run_in(b, &["sh", "-c", MAKE_BUILDER], false) != 0 {
        die(pick("не удалось подготовить yay", "could not set up yay", "не вдалося підготувати yay"));
    }
}

fn ensure_yay(b: &str) {
    if machine::translated(b) {
        translated::quick_packages(&root_of(b));
    }
    if root_of(b).join("usr/bin/yay").exists() {
        ensure_builder(b);
        return;
    }
    say(pick("Готовлю сборку пакетов AUR (base-devel, git, yay)…", "Preparing AUR package builds (base-devel, git, yay)…", "Готую збирання пакетів AUR (base-devel, git, yay)…"));
    if run_in(b, &["pacman", "-S", "--needed", "--noconfirm", "base-devel", "git", "sudo"], false) != 0 {
        die(pick("не удалось подготовить yay", "could not set up yay", "не вдалося підготувати yay"));
    }
    ensure_builder(b);
    let script = "set -e\n\
        rm -rf /tmp/yay-bin-build\n\
        sudo -H -u builder git clone https://aur.archlinux.org/yay-bin.git /tmp/yay-bin-build\n\
        cd /tmp/yay-bin-build && sudo -H -u builder makepkg -si --noconfirm\n\
        rm -rf /tmp/yay-bin-build\n";
    if run_in(b, &["sh", "-c", script], false) != 0 {
        die(pick("не удалось подготовить yay", "could not set up yay", "не вдалося підготувати yay"));
    }
    // yay and its build tools belong to the box, not to the user.
    write_baseline_pkgs(b);
}

/// Installs a package file into the matching box (dependencies from the distro's repositories).
/// A Debian package name (`libfoo1`, `libc6:i386`): nothing a shell would read.
fn valid_deb_name(p: &str) -> bool {
    let (name, arch) = p.split_once(':').unwrap_or((p, ""));
    name.len() >= 2
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.'))
        && arch.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Package name, version and summary read from the package file inside its box.
fn package_info(b: &str, staged_in_box: &str, kind: &str) -> Option<(String, String, String)> {
    // The file name is the user's: passed as an argument, never inside a shell line.
    let argv: Vec<&str> = match kind {
        "deb" => vec!["dpkg-deb", "-f", staged_in_box, "Package", "Version", "Description"],
        "rpm" => vec!["rpm", "-qp", "--qf", "Package: %{NAME}\nVersion: %{VERSION}\nDescription: %{SUMMARY}\n", staged_in_box],
        _ => vec!["pacman", "-Qip", staged_in_box],
    };
    let out = enter_cmd(b, &argv).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    // pacman: "Name            : foo" → "Package: foo".
    let get = |k: &str| {
        let alt = match k {
            "Package:" => "Name",
            "Version:" => "Version",
            _ => "Description",
        };
        text.lines()
            .find_map(|l| {
                l.strip_prefix(k).map(|v| v.trim().to_string()).or_else(|| {
                    let (key, v) = l.split_once(':')?;
                    (key.trim() == alt).then(|| v.trim().to_string())
                })
            })
            .unwrap_or_default()
    };
    let name = get("Package:");
    (!name.is_empty()).then(|| (name, get("Version:"), get("Description:")))
}

/// Converts a missing ELF SONAME (e.g. `libapr-1.so.0`, `libfuse.so.2`, `libGLU.so.1`) OR a
/// Debian package name (e.g. `libapr1`, `libasound2` from DaVinci Resolve's error output) into
/// likely Debian/Ubuntu package names to install automatically in an Ubuntu/Debian container.
fn soname_to_deb_candidates(soname: &str) -> Vec<String> {
    let lower = soname.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    match lower.as_str() {
        "libglu.so.1" => {
            out.push("libglu1-mesa".into());
            return out;
        }
        "libopencl.so.1" => {
            out.push("ocl-icd-libopencl1".into());
            return out;
        }
        "libasound.so.2" => {
            out.push("libasound2t64".into());
            out.push("libasound2".into());
            return out;
        }
        "libapr-1.so.0" => {
            out.push("libapr1t64".into());
            out.push("libapr1".into());
            return out;
        }
        "libaprutil-1.so.0" => {
            out.push("libaprutil1t64".into());
            out.push("libaprutil1".into());
            return out;
        }
        "libfuse.so.2" => {
            out.push("libfuse2t64".into());
            out.push("libfuse2".into());
            return out;
        }
        "libcrypt.so.1" => {
            out.push("libcrypt1".into());
            return out;
        }
        _ => {}
    }
    if let Some((base, ver_rest)) = lower.split_once(".so.") {
        let major = ver_rest.split('.').next().unwrap_or("");
        let clean_base = base.replace('_', "-");
        if !clean_base.is_empty() && !major.is_empty() && major.chars().all(|c| c.is_ascii_digit()) {
            let joined = if clean_base.ends_with(|c: char| c.is_ascii_digit()) {
                format!("{clean_base}-{major}")
            } else {
                format!("{clean_base}{major}")
            };
            out.push(format!("{joined}t64"));
            out.push(joined);
        }
        if !clean_base.is_empty() {
            out.push(clean_base);
        }
    } else if !lower.is_empty()
        && !lower.contains(".so")
        && lower
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '+'))
        && !lower.starts_with('-')
    {
        // Direct package name (e.g. `libapr1`, `libasound2`, `libglib2.0-0` from installer output).
        if !lower.ends_with("t64") {
            out.push(format!("{lower}t64"));
        }
        out.push(lower);
    }
    out
}

/// Runs a downloaded Linux executable or `.run` installer (such as DaVinci Resolve) inside a
/// distro container, creating the `ubuntu` container automatically if none exists yet, installing
/// missing runtime libraries when needed, and exporting any newly installed `.desktop` menu entries.
fn run_app(file: &Path, args: &[&str]) -> i32 {
    let src = fs::canonicalize(file).unwrap_or_else(|e| die(&format!("{}: {e}", file.display())));
    let src_str = src.to_string_lossy().into_owned();
    let name = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    let is_run_installer = lower.ends_with(".run");

    // Ensure the file is executable on the host and inside containers.
    let _ = fs::metadata(&src).and_then(|m| {
        use std::os::unix::fs::PermissionsExt;
        let mode = m.permissions().mode();
        if mode & 0o111 == 0 {
            fs::set_permissions(&src, fs::Permissions::from_mode(mode | 0o755))
        } else {
            Ok(())
        }
    });

    // Host-first path for native ELF programs: use the Ubuntu service container solely to fetch
    // missing .so libraries, symlink them into /var/lib/favoros/extra-libs, refresh ldconfig,
    // and execute the program natively on the main FavorOS host!
    let for_pc = machine::translator()
        && (machine::program_is_for_pc(&src) || is_run_installer && ["x86_64", "x86-64", "amd64"].iter().any(|m| lower.contains(m)));
    let is_appimage = lower.ends_with(".appimage");
    if !is_run_installer && !for_pc {
        let missing_before = host_missing_libs(&src);
        if !missing_before.is_empty() {
            fetch_libs_for_host(&missing_before);
        } else {
            sync_host_extra_libs();
        }
        if host_missing_libs(&src).is_empty() {
            let mut host_cmd: Vec<&str> = Vec::with_capacity(args.len() + 1);
            host_cmd.push(src_str.as_str());
            host_cmd.extend_from_slice(args);
            as_user(&host_cmd);
        }
    }

    // Pick an existing box (preferring ubuntu/debian for .run & ELF compatibility), or create ubuntu.
    let b = ["ubuntu", "debian", "fedora", "arch"]
        .into_iter()
        .find(|d| exists(d))
        .unwrap_or("ubuntu");
    let b = if for_pc { "x86ubuntu" } else { b };

    if !exists(b) {
        say(&tr!(
            "Подготовка среды {0} для запуска {1}…",
            "Preparing {0} environment to run {1}…",
            "Підготовка середовища {0} для запуску {1}…",
            b,
            name
        ));
    }
    ensure(b, true);
    clear_stale_locks(b);
    if matches!(kind(b), "ubuntu" | "debian") {
        sync_host_apt(b);
    }

    let host_visible = src_str.starts_with("/home/")
        || src_str.starts_with("/var/lib/favoros/")
        || src_str.starts_with("/mnt/")
        || src_str.starts_with("/media/")
        || src_str.starts_with("/tmp/");

    let mut staged_cleanup: Option<PathBuf> = None;
    let in_box_path = if host_visible {
        src_str.clone()
    } else {
        let staging = root_of(b).join("var/tmp/favor-run");
        let _ = fs::create_dir_all(&staging);
        let dst = staging.join(&name);
        if let Err(e) = fs::copy(&src, &dst) {
            die(&format!("{}: {e}", src.display()));
        }
        staged_cleanup = Some(dst);
        format!("/var/tmp/favor-run/{name}")
    };

    // Proactively install missing libraries inside Ubuntu/Debian boxes.
    if matches!(kind(b), "ubuntu" | "debian") {
        let mut wanted_pkgs: Vec<String> = Vec::new();

        // Known heavy pro-app .run installers (e.g. DaVinci Resolve) check these before unpacking.
        if is_run_installer && (lower.contains("davinci") || lower.contains("resolve")) {
            for p in [
                "libapr1t64",
                "libaprutil1t64",
                "libasound2t64",
                "libfuse2t64",
                "libglu1-mesa",
                "libxcb-composite0",
                "libxcb-cursor0",
                "libxcb-damage0",
                "libxcb-icccm4",
                "libxcb-image0",
                "libxcb-keysyms1",
                "libxcb-render-util0",
                "libxcb-xinerama0",
                "libxcb-xinput0",
                "ocl-icd-libopencl1",
                "xorriso",
                "fakeroot",
            ] {
                wanted_pkgs.push(p.to_string());
            }
        }

        let is_32bit = for_pc && translated::program_bits(&src) == Some(32);
        if is_32bit {
            ensure_32bit(b);
        }

        // An AppImage brings most of its libraries, but counts on these being in the system.
        if for_pc && is_appimage {
            let usual = [
                "libgl1", "libegl1", "libgles2", "libglu1-mesa", "libgbm1", "libnss3", "libgtk-3-0t64", "libatk-bridge2.0-0t64",
                "libasound2t64", "libxss1", "libxtst6", "libxkbcommon-x11-0", "libxcb-cursor0", "libsecret-1-0", "libwebkit2gtk-4.1-0",
            ];
            wanted_pkgs.extend(usual.map(|p| if is_32bit { format!("{p}:i386") } else { p.to_string() }));
        }

        // Probe ldd inside the box to catch any remaining missing .so for native ELF binaries.
        if let Ok(ldd_out) = enter_cmd(b, &["ldd", &in_box_path])
            .stderr(Stdio::null())
            .output()
        {
            let text = String::from_utf8_lossy(&ldd_out.stdout);
            for line in text.lines() {
                if let Some((left, right)) = line.split_once("=>") {
                    if right.trim() == "not found" {
                        for cand in soname_to_deb_candidates(left.trim()) {
                            let cand = if is_32bit { cand + ":i386" } else { cand };
                            if !wanted_pkgs.contains(&cand) {
                                wanted_pkgs.push(cand);
                            }
                        }
                    }
                }
            }
        }

        if !wanted_pkgs.is_empty() {
            say(pick(
                "Установка недостающих библиотек в контейнер…",
                "Installing missing libraries into the container…",
                "Встановлення відсутніх бібліотек у контейнер…",
            ));
            let list = wanted_pkgs.join(" ");
            let script = format!(
                "export DEBIAN_FRONTEND=noninteractive; \
                 avail=''; \
                 for p in {list}; do \
                   dpkg -s \"$p\" >/dev/null 2>&1 && continue; \
                   apt-cache show \"$p\" >/dev/null 2>&1 && avail=\"$avail $p\"; \
                 done; \
                 if [ -n \"$avail\" ]; then apt-get update -qq && apt-get install -y --no-install-recommends $avail; fi"
            );
            let _ = run_in(b, &["sh", "-c", &script], false);
        }
    }

    let cwd_str = src
        .parent()
        .filter(|_| host_visible)
        .map(|p| p.to_string_lossy().into_owned());
    let mut cmd_vec: Vec<&str> = Vec::with_capacity(args.len() + 1);
    cmd_vec.push(in_box_path.as_str());
    cmd_vec.extend_from_slice(args);

    let code = if is_run_installer {
        // Installers like DaVinci Resolve write to /opt and /usr/share/applications inside the box,
        // so run inside the box root namespace (preserving Wayland/X11 env from the session user).
        let su = session_user();
        if let Some(su_ref) = su.as_ref() {
            ensure_box_user(b, su_ref);
            ensure_session_links(su_ref);
        }
        let mut c = enter_cmd_full(b, &cmd_vec, None, cwd_str.as_deref(), su.as_ref());
        // DaVinci Resolve checks pre-t64 Debian package names (libapr1, libasound2, ...); skip
        // its legacy check once we have installed the actual libraries.
        if lower.contains("davinci") || lower.contains("resolve") {
            c.env("SKIP_PACKAGE_CHECK", "1");
        }
        // Pass DISPLAY/WAYLAND_DISPLAY for GUI installers without dropping write access to /opt.
        if let Some(su_ref) = su.as_ref() {
            for (k, v) in user_env(su_ref) {
                if matches!(
                    k.as_str(),
                    "DISPLAY" | "WAYLAND_DISPLAY" | "XDG_RUNTIME_DIR" | "QT_QPA_PLATFORM" | "DBUS_SESSION_BUS_ADDRESS"
                ) {
                    c.env(k, v);
                }
            }
        }
        c.status().ok().and_then(|s| s.code()).unwrap_or(1)
    } else if unsafe { libc::getuid() } == 0 {
        if let Some(su) = session_user() {
            let root = root_of(b);
            ensure_box_user(b, &su);
            ensure_session_links(&su);
            let dir = cwd_str.unwrap_or_else(|| su.home.clone());
            let mut c = bwrap_cmd(&root, &cmd_vec, Some(dir.as_str()));
            c.envs(user_env(&su));
            if for_pc && is_appimage {
                // Mounting itself takes a helper with root's rights, which a box does not give.
                c.env("APPIMAGE_EXTRACT_AND_RUN", "1");
            }
            let mut u = su.clone();
            u.groups = box_user_groups(&root, &su);
            drop_to(&mut c, &u);
            c.status().ok().and_then(|s| s.code()).unwrap_or(1)
        } else {
            enter_cmd_full(b, &cmd_vec, None, cwd_str.as_deref(), None)
                .status()
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(1)
        }
    } else {
        bwrap_cmd(&root_of(b), &cmd_vec, cwd_str.as_deref())
            .status()
            .ok()
            .and_then(|s| s.code())
            .unwrap_or(1)
    };

    if let Some(staged) = staged_cleanup {
        let _ = fs::remove_file(staged);
    }

    // Export any newly installed desktop apps (e.g. /usr/share/applications/com.blackmagicdesign.resolve.desktop).
    if is_run_installer {
        sync_box(b, false);
    }
    code
}

/// Installs a package file into the matching box (dependencies from the distro's repositories).
fn install(file: &Path, wait: bool) -> i32 {
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let lower = name.to_lowercase();
    let (b, kind, argv): (&str, &str, Vec<String>) = if lower.ends_with(".deb") {
        let b = if !exists("ubuntu") && exists("debian") { "debian" } else { "ubuntu" };
        (b, "deb", vec!["apt-get".into(), "install".into(), "-y".into(), "-o".into(), "APT::Status-Fd=1".into()])
    } else if lower.ends_with(".rpm") {
        ("fedora", "rpm", vec!["dnf".into(), "install".into(), "-y".into()])
    } else if lower.contains(".pkg.tar") {
        ("arch", "pkg", vec!["pacman".into(), "-U".into(), "--noconfirm".into()])
    } else {
        die(&tr!("{0}: неизвестный тип пакета (нужен .deb, .rpm или .pkg.tar.zst)", "{0}: unknown package type (need .deb, .rpm or .pkg.tar.zst)", "{0}: невідомий тип пакета (потрібен .deb, .rpm або .pkg.tar.zst)", name));
    };
    let src = fs::canonicalize(file).unwrap_or_else(|e| die(&format!("{}: {e}", file.display())));
    let b = match kind {
        _ if !machine::translator() || !machine::package_is_for_pc(&src, kind) => b,
        "deb" => "x86ubuntu",
        "rpm" => "x86fedora",
        _ => "x86arch",
    };
    progress(1.0);
    ensure(b, true);
    clear_stale_locks(b);
    refresh_setup(b);
    if kind == "deb" {
        sync_host_apt(b);
    }
    let _lock = lock_box(b);
    freshen(b);
    // The file may live outside the shared folders: copy it into the box.
    let staging = root_of(b).join("var/tmp/favor-install");
    let _ = fs::create_dir_all(&staging);
    let staged = staging.join(&name);
    if let Err(e) = fs::copy(&src, &staged) {
        die(&format!("{}: {e}", src.display()));
    }
    let in_box = format!("/var/tmp/favor-install/{name}");
    let info = package_info(b, &in_box, kind);
    if let Some((pkg, ver, summary)) = info.as_ref() {
        event("INFO", &[pkg, ver, summary]);
    }
    // 32-bit dependencies (Steam's official .deb, Wine builds, old games): the box needs the
    // i386 architecture, otherwise apt cannot resolve `libc6:i386` & co. and gives up.
    if kind == "deb" {
        let is_steam = info.as_ref().is_some_and(|(p, _, _)| p.starts_with("steam"));
        let deps = enter_cmd(b, &["dpkg-deb", "-f", &in_box, "Pre-Depends", "Depends", "Recommends"])
            .stderr(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        if is_steam || deps.contains(":i386") {
            say(pick("Подготовка 32-битных библиотек…", "Preparing 32-bit libraries…", "Підготовка 32-бітних бібліотек…"));
            progress(20.0);
            let script = "dpkg --print-foreign-architectures | grep -qx i386 || { dpkg --add-architecture i386 && apt-get update; }";
            if run_in(b, &["sh", "-c", script], false) != 0 {
                // apt below reports what exactly is missing.
                say(pick("Не удалось включить 32-битную архитектуру", "Could not enable the 32-bit architecture", "Не вдалося ввімкнути 32-бітну архітектуру"));
            }
        }
    }
    say(pick("Установка…", "Installing…", "Встановлення…"));
    progress(42.0);
    let mut argv = argv;
    argv.push(in_box);
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let code = run_tracked(b, &refs, 42.0, 97.0);
    let _ = fs::remove_file(&staged);
    if code == 0 {
        ensure_runtime_deps(b);
    }
    sync_box(b, false);
    if code == 0 {
        progress(100.0);
        event("DONE", &["0"]);
        if !gui() {
            say(pick("Готово.", "Done.", "Готово."));
        }
    } else {
        event("ERROR", &[&explain_failure()]);
        if !gui() {
            eprintln!("{}", tr!("Установка не удалась (код {0}).", "Installation failed (code {0}).", "Встановлення не вдалося (код {0}).", code));
        }
    }
    if wait && !gui() && std::io::stdin().is_terminal() {
        eprint!("{}", pick("\nНажмите Enter, чтобы закрыть окно…", "\nPress Enter to close the window…", "\nНатисніть Enter, щоб закрити вікно…"));
        let _ = std::io::stderr().flush();
        let mut s = String::new();
        let _ = std::io::stdin().read_line(&mut s);
    }
    code
}

/// Store installs: `favor-box get [--gui] [--remove] arch|aur <package>`.
/// Something running inside the box (a process whose root is the box)?
fn box_busy(b: &str) -> bool {
    let root = fs::canonicalize(root_of(b)).unwrap_or_else(|_| root_of(b));
    fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
        e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit())
            && fs::read_link(e.path().join("root")).is_ok_and(|r| r == root)
    })
}

/// pacman's lock is a plain file: a power cut during an install leaves it behind and every later
/// install fails with "unable to lock database". With nothing running in the box it is stale.
fn clear_stale_locks(b: &str) {
    let lock = root_of(b).join("var/lib/pacman/db.lck");
    if lock.exists() && !box_busy(b) {
        let _ = fs::remove_file(&lock);
    }
}

/// Whether an AUR package is for this device; what cannot be asked is looked at after the build.
fn aur_fit(pkg: &str) -> machine::Fit {
    let text = |url: String| fetch(&url, None).ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let of = |name: &str| name.replace('+', "%2B").replace('@', "%40");
    text(format!("https://aur.archlinux.org/rpc/v5/info?arg%5B%5D={}", of(pkg)))
        .and_then(|j| machine::package_base(&j))
        .and_then(|base| text(format!("https://aur.archlinux.org/cgit/aur.git/plain/.SRCINFO?h={}", of(&base))))
        .map_or(machine::Fit::Maybe, |info| machine::fit(&info, pkg, machine::HERE))
}

/// The box a package of the Store is in: the ordinary one or the one for programs of PCs.
fn holder<'a>(b: &'a str, pkg: &str) -> &'a str {
    let other = DISTROS.iter().map(|d| d.id).find(|id| machine::translated(id) && kind(id) == b);
    match other {
        Some(x) if exists(x) && !package_files(x, pkg).is_empty() => {
            let here = package_files(b, pkg);
            if here.is_empty() || machine::only_foreign(&root_of(b), &here, machine::HERE).is_some() { x } else { b }
        }
        _ => b,
    }
}

fn not_for_this_device(made_for: &str) -> String {
    if machine::can_translate(made_for) {
        return pick(
            "Эта программа сделана для ПК и поставлена до того, как FavorOS научилась их переводить. Удалите её и установите заново.",
            "This program is made for PCs and was installed before FavorOS learned to translate them. Remove it and install it again.",
            "Ця програма зроблена для ПК і встановлена до того, як FavorOS навчилася їх перекладати. Видаліть її та встановіть знову.",
        )
        .into();
    }
    tr!(
        "Эта программа собрана для процессоров {0} и на этом устройстве не запустится.",
        "This program is built for {0} processors and will not start on this device.",
        "Ця програма зібрана для процесорів {0} і на цьому пристрої не запуститься.",
        made_for
    )
}

/// Whether the programs of an installed package can start here: 1 and the reason when not.
fn usable(b: &str, pkg: &str) -> i32 {
    if machine::translated(holder(b, pkg)) {
        return 0;
    }
    match machine::only_foreign(&root_of(b), &package_files(b, pkg), machine::HERE) {
        Some(made_for) => {
            println!("{}", not_for_this_device(made_for));
            1
        }
        None => 0,
    }
}

fn get(source: &str, pkg: &str, remove: bool) -> i32 {
    if !pkg.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+@".contains(c)) || pkg.starts_with('-') {
        die(pick("недопустимое имя пакета", "invalid package name", "неприпустима назва пакета"));
    }
    let b = match source {
        "arch" | "aur" => "arch",
        "ubuntu" | "debian" | "fedora" => source,
        _ => die(pick("неизвестный источник", "unknown source", "невідоме джерело")),
    };
    progress(1.0);
    if remove {
        return get_into(holder(b, pkg), source, pkg, true, false);
    }
    // Before anything is downloaded, the box itself included.
    match if source == "aur" { aur_fit(pkg) } else { machine::Fit::Yes } {
        machine::Fit::No(made_for) if machine::can_translate(&made_for) => get_translated(source, pkg),
        machine::Fit::No(made_for) => die(&not_for_this_device(&made_for)),
        fit => get_into(b, source, pkg, false, fit == machine::Fit::Maybe),
    }
}

/// Into the box of programs for PCs, where the translator runs them.
fn get_translated(source: &str, pkg: &str) -> i32 {
    const BOX: &str = "x86arch";
    if !exists(BOX) {
        say(pick(
            "Эта программа сделана для ПК. Один раз скачиваю для таких программ отдельную среду, около 1 ГБ…",
            "This program is made for PCs. Downloading a separate environment for such programs once, about 1 GB…",
            "Ця програма зроблена для ПК. Один раз завантажую для таких програм окреме середовище, близько 1 ГБ…",
        ));
    }
    let code = get_into(BOX, source, pkg, false, false);
    // An older FavorOS put it into the ordinary box, where it never started.
    if code == 0 && machine::only_foreign(&root_of("arch"), &package_files("arch", pkg), machine::HERE).is_some() {
        let _ = run_in("arch", &["pacman", "-Rns", "--noconfirm", pkg], false);
        sync_box("arch", true);
    }
    code
}

/// Whether the servers of Arch Linux ARM lack a package (then the one for PCs is taken).
fn missing_on_arm(b: &str, pkg: &str) -> bool {
    let out = enter_cmd(b, &["pacman", "-Slq"]).stderr(Stdio::null()).output();
    out.is_ok_and(|o| o.status.success() && !o.stdout.is_empty() && !String::from_utf8_lossy(&o.stdout).lines().any(|l| l == pkg))
}

/// `check`: look afterwards whether the programs are for this device.
fn get_into(b: &str, source: &str, pkg: &str, remove: bool, check: bool) -> i32 {
    ensure(b, true);
    clear_stale_locks(b);
    refresh_setup(b);
    let lock = lock_box(b);
    if !remove {
        freshen(b);
        if b == "arch" && source == "arch" && machine::translator() && missing_on_arm(b, pkg) {
            drop(lock);
            return get_translated(source, pkg);
        }
    }
    let argv: Vec<String> = match (kind(b), source, remove) {
        ("arch", _, true) => vec!["pacman".into(), "-Rns".into(), "--noconfirm".into(), pkg.into()],
        ("arch", "aur", false) => {
            say(pick("Подготовка…", "Preparing…", "Підготовка…"));
            ensure_yay(b);
            ["sudo", "-H", "-u", "builder", "yay", "-S", "--noconfirm", "--needed", "--answerdiff", "None", "--answerclean", "None", "--removemake", pkg]
                .iter()
                .map(|s| s.to_string())
                .collect()
        }
        ("arch", _, false) => vec!["pacman".into(), "-S".into(), "--noconfirm".into(), "--needed".into(), pkg.into()],
        ("fedora", _, r) => vec!["dnf".into(), if r { "remove".into() } else { "install".into() }, "-y".into(), pkg.into()],
        (_, _, r) => vec![
            "apt-get".into(),
            if r { "purge".into() } else { "install".into() },
            "-y".into(),
            "-o".into(),
            "APT::Status-Fd=1".into(),
            pkg.into(),
        ],
    };
    say(if remove { pick("Удаление…", "Removing…", "Видалення…") } else { pick("Установка…", "Installing…", "Встановлення…") });
    progress(42.0);
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let mut code = run_tracked(b, &refs, 42.0, 97.0);
    let foreign = (code == 0 && check).then(|| machine::only_foreign(&root_of(b), &package_files(b, pkg), machine::HERE)).flatten();
    if foreign.is_some() {
        let _ = run_tracked(b, &["pacman", "-Rns", "--noconfirm", pkg], 97.0, 99.0);
        code = 1;
    }
    ensure_runtime_deps(b);
    sync_box(b, false);
    if remove || foreign.is_some() {
        drop_box_if_unused(b);
    }
    if foreign.as_deref().is_some_and(machine::can_translate) {
        drop(lock);
        return get_translated(source, pkg);
    }
    if code == 0 {
        progress(100.0);
        event("DONE", &["0"]);
    } else if let Some(made_for) = foreign {
        event("ERROR", &[&not_for_this_device(made_for)]);
        eprintln!("favor-box: {}", not_for_this_device(made_for));
    } else {
        event("ERROR", &[&explain_failure()]);
    }
    code
}

/// Package names installed in a box (for the Store's "Installed" marks).
fn installed(b: &str) -> i32 {
    if let Some(x) = distros().find(|d| machine::translated(d.id) && kind(d.id) == b) {
        installed(x.id);
    }
    if !exists(b) {
        return 0;
    }
    let argv: &[&str] = match kind(b) {
        "arch" => &["pacman", "-Qq"],
        "fedora" => &["rpm", "-qa", "--qf", "%{NAME}\\n"],
        _ => &["dpkg-query", "-W", "-f", "${Package}\\n"],
    };
    let out = enter_cmd(b, argv).stderr(Stdio::null()).output();
    if let Ok(o) = out {
        print!("{}", String::from_utf8_lossy(&o.stdout));
    }
    0
}

/// Removes the program behind a box menu entry (`stem` = the original `.desktop` name inside the
/// box): finds the package that owns it, removes it with the box's package manager, refreshes the
/// menu (Settings → Apps → Remove).
/// Packages the user asked for in box `b` (not pulled in as dependencies); `None` = unknown.
fn user_packages(b: &str) -> Option<std::collections::BTreeSet<String>> {
    let script = match kind(b) {
        "arch" => "pacman -Qqe",
        "fedora" => "dnf repoquery --userinstalled --queryformat '%{name}\\n' 2>/dev/null || dnf history userinstalled",
        _ => "apt-mark showmanual",
    };
    let out = enter_cmd(b, &["sh", "-c", script]).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

/// Desktop entries (file names) of the packages the person installed (not the box's base).
/// None for boxes without a recorded base: everything is shown, as before.
fn user_desktop_files(b: &str) -> Option<std::collections::HashSet<String>> {
    let base: std::collections::BTreeSet<String> =
        fs::read_to_string(boxes_dir().join(b).join(".baseline-pkgs")).ok()?.lines().map(String::from).collect();
    let mut out = std::collections::HashSet::new();
    for p in user_packages(b)?.iter().filter(|p| !base.contains(*p)) {
        for f in package_files(b, p) {
            if let Some(name) = f.strip_prefix("/usr/share/applications/") {
                if name.ends_with(".desktop") && !name.contains('/') {
                    out.insert(name.to_string());
                }
            }
        }
    }
    Some(out)
}

/// Packages asked for by name although the box had them from the start: kept in `.asked-pkgs`,
/// since the package manager only says "already installed" and nothing changes in its lists.
fn asked_packages(b: &str) -> std::collections::BTreeSet<String> {
    fs::read_to_string(boxes_dir().join(b).join(".asked-pkgs")).unwrap_or_default().lines().map(str::to_string).filter(|l| !l.is_empty()).collect()
}

/// Notes what a package manager command names: `apt install python3 vim=2:9.1/stable`.
fn note_asked(b: &str, cmd: &str, args: &[String]) {
    let names = package_names(args);
    let mut all = asked_packages(b);
    let before = all.len();
    if is_removal(cmd, args) {
        all.retain(|p| !names.contains(p));
    } else if names_new_packages(cmd, args) {
        let base: std::collections::BTreeSet<String> =
            fs::read_to_string(boxes_dir().join(b).join(".baseline-pkgs")).unwrap_or_default().lines().map(String::from).collect();
        // The others are in the package manager's own list of what the person installed. A package
        // that had come as a part of another stays "a dependency" there (pacman).
        let listed = user_packages(b).unwrap_or_default();
        all.extend(names.into_iter().filter_map(|n| installed_name(b, &n)).filter(|n| base.contains(n) || !listed.contains(n)));
    }
    if all.len() != before {
        let _ = fs::write(boxes_dir().join(b).join(".asked-pkgs"), all.into_iter().collect::<Vec<_>>().join("\n"));
    }
}

/// `apt install …`, `dnf install …`, `pacman -S …`, also together with an update (`-Syu …`).
fn names_new_packages(cmd: &str, args: &[String]) -> bool {
    match cmd {
        "dnf" | "yum" => args.iter().any(|a| a == "install"),
        "pacman" | "yay" | "paru" => args.iter().any(|a| a.starts_with("-S") && !a.contains(['s', 'i', 'c', 'l', 'g'])),
        _ => is_install(cmd, args),
    }
}

/// The installed package behind a name on the command line: Fedora takes `python` for python3.
fn installed_name(b: &str, name: &str) -> Option<String> {
    if !package_files(b, name).is_empty() {
        return Some(name.to_string());
    }
    if kind(b) != "fedora" {
        return None;
    }
    let out = enter_cmd(b, &["rpm", "-q", "--whatprovides", "--qf", "%{NAME}\n", name]).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// Package names among the arguments, without version, release and architecture.
fn package_names(args: &[String]) -> std::collections::BTreeSet<String> {
    args.iter()
        .filter(|a| !a.starts_with(['-', '/', '.']))
        .filter_map(|a| a.split(['=', '/', ':']).next())
        .filter(|n| !matches!(*n, "" | "install" | "remove" | "purge" | "autoremove" | "erase"))
        .map(str::to_string)
        .collect()
}

/// What a stock Ubuntu or Debian has and any instruction for it takes for granted.
const STOCK: [&str; 4] = ["python3", "python3-minimal", "perl-base", "openssh-client"];

/// Those of `pkgs` that hold nothing themselves and only name others: `ssh`, `build-essential`.
fn holding_nothing(b: &str, pkgs: &[&str]) -> Vec<String> {
    let with = export::packages_with_commands(&boxes_dir().join(b));
    let left: Vec<&str> = pkgs.iter().copied().filter(|p| !with.contains(*p)).collect();
    if left.is_empty() {
        return vec![];
    }
    let text = |argv: &[&str]| {
        let argv: Vec<&str> = argv.iter().chain(&left).copied().collect();
        let out = enter_cmd(b, &argv).env("LC_ALL", "C").stderr(Stdio::null()).output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    };
    let holds: std::collections::BTreeSet<String> = match kind(b) {
        "arch" => text(&["pacman", "-Ql"]).lines().filter_map(|l| l.split(' ').next()).map(str::to_string).collect(),
        "fedora" => text(&["rpm", "-q", "--qf", "%{NAME} [%{FILENAMES}]\n"])
            .lines()
            .filter_map(|l| l.split_once(' ').filter(|(_, f)| !f.is_empty()))
            .map(|(n, _)| n.to_string())
            .collect(),
        _ => left
            .iter()
            .filter(|p| {
                let info = root_of(b).join("var/lib/dpkg/info");
                let list = fs::read_to_string(info.join(format!("{p}.list")))
                    .or_else(|_| fs::read_to_string(info.join(format!("{p}:{}.list", deb_arch(b)))));
                // Its folders and its licence are in every package.
                !list.is_ok_and(|t| t.lines().all(|l| matches!(l, "/." | "/usr" | "/usr/share") || l.starts_with("/usr/share/doc") || l.starts_with("/usr/share/lintian")))
            })
            .map(|p| p.to_string())
            .collect(),
    };
    left.into_iter().filter(|p| !holds.contains(*p)).map(str::to_string).collect()
}

/// The files of packages that came with those the person installed.
fn came_along(b: &str, pkgs: &std::collections::BTreeSet<String>, asked: &std::collections::BTreeSet<String>) -> export::Along {
    let base: std::collections::BTreeSet<String> =
        fs::read_to_string(boxes_dir().join(b).join(".baseline-pkgs")).unwrap_or_default().lines().map(String::from).collect();
    let mine: Vec<&str> = pkgs.iter().filter(|p| !base.contains(*p) || asked.contains(*p)).map(String::as_str).collect();
    // A script inside the box, its arguments the packages; answers with file paths.
    let ask = |script: &str, args: &[&str]| -> Vec<String> {
        let mut argv = vec!["sh", "-c", script, "sh"];
        argv.extend(args);
        let out = enter_cmd(b, &argv).env("LC_ALL", "C").stderr(Stdio::null()).output();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        text.lines().filter(|l| export::bin_command_name(l).is_some()).map(str::to_string).collect()
    };
    let empty = holding_nothing(b, &mine);
    match kind(b) {
        "ubuntu" | "debian" => {
            const LIST: &str = "apt-cache depends --installed --no-suggests --no-conflicts --no-breaks --no-replaces --no-enhances";
            const FILES: &str = "| sed 's/^[ |]*//; s/^[A-Za-z]*: *//; s/[<>]//g' | sort -u | xargs -r dpkg-query -L";
            let mut near = ask("dpkg-query -L \"$@\"", &STOCK);
            if mine.is_empty() {
                return export::Along { near, ..Default::default() };
            }
            near.extend(ask(&format!("{LIST} \"$@\" {FILES}"), &mine));
            let of = |p: &str| ask(&format!("{LIST} \"$@\" {FILES}"), &[p]);
            let meant = empty.iter().flat_map(|p| of(p).into_iter().map(|f| (p.clone(), f))).collect();
            export::Along { near, far: ask(&format!("{LIST} --recurse \"$@\" {FILES}"), &mine), meant }
        }
        "fedora" if !mine.is_empty() => {
            const NEAR: &str = "rpm -qR \"$@\" | grep -v '^rpmlib' | cut -d' ' -f1 | sort -u | xargs -r rpm -q --whatprovides --qf '%{NAME}\\n' | grep -v ' ' | sort -u | xargs -r rpm -ql";
            let meant = empty.iter().flat_map(|p| ask(NEAR, &[p]).into_iter().map(|f| (p.clone(), f))).collect();
            export::Along { near: ask(NEAR, &mine), far: vec![], meant }
        }
        "arch" if !mine.is_empty() => {
            const NEAR: &str = "pacman -Qi \"$@\" | sed -n 's/^Depends On *: *//p' | tr -s ' ' '\\n' | sed 's/[<>=].*//' | sort -u | xargs -r pacman -Qlq";
            let meant = empty.iter().flat_map(|p| ask(NEAR, &[p]).into_iter().map(|f| (p.clone(), f))).collect();
            export::Along { near: ask(NEAR, &mine), far: vec![], meant }
        }
        _ => export::Along::default(),
    }
}

/// File paths owned by installed package `pkg` in box `b`.
fn package_files(b: &str, pkg: &str) -> Vec<String> {
    let list: &[&str] = match kind(b) {
        "arch" => &["pacman", "-Qlq", pkg],
        "fedora" => &["rpm", "-ql", pkg],
        _ => &["dpkg", "-L", pkg],
    };
    let Ok(out) = enter_cmd(b, list).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Records the box's own packages (its base system and FavorOS's setup) right after setup.
fn write_baseline_pkgs(b: &str) {
    // The box's own services too: what a later install brings is the program's (LACT's lactd).
    let snap = boxes_dir().join(b).join(".unit-files");
    let mut units: Vec<String> = fs::read_to_string(&snap).unwrap_or_default().lines().filter(|l| !l.is_empty()).map(String::from).collect();
    units.extend(installable_units(&root_of(b)));
    units.sort();
    units.dedup();
    let _ = fs::write(&snap, units.join("\n"));
    if let Some(set) = user_packages(b) {
        let path = boxes_dir().join(b).join(".baseline-pkgs");
        let mut all: std::collections::BTreeSet<String> =
            fs::read_to_string(&path).unwrap_or_default().lines().map(str::to_string).filter(|l| !l.is_empty()).collect();
        all.extend(set);
        let _ = fs::write(path, all.into_iter().collect::<Vec<_>>().join("\n"));
    }
}

/// A box nothing was installed into any more goes away by itself (its disk space back). Only
/// when its base package list is known and no program from it is running; repositories added
/// on FavorOS stay (system/apt) and come back with a new box.
fn drop_box_if_unused(b: &str) {
    if !exists(b) || favor_sys::extras::BOXES.contains(&b) {
        return;
    }
    let Ok(base) = fs::read_to_string(boxes_dir().join(b).join(".baseline-pkgs")) else { return };
    let base: std::collections::BTreeSet<&str> = base.lines().collect();
    let Some(now) = user_packages(b) else { return };
    if now.iter().any(|p| !base.contains(p.as_str())) || !asked_packages(b).is_empty() {
        return;
    }
    // Anything still running inside it (its root is the box)?
    if box_busy(b) {
        return;
    }
    export::remove_all(b, &export::apps_dir());
    let _ = favor_config::away::remove(&boxes_dir().join(b));
    export::drop_bins(&export::bin_dir());
    versions::sync_menu();
    say(&tr!("Контейнер {0} больше не нужен — удалён", "Container {0} is no longer needed — removed", "Контейнер {0} більше не потрібен — видалено", b));
    event("BOXREMOVED", &[b]);
}

/// `apt remove …`, `dnf remove …`, `pacman -R…`: an uninstall.
fn is_removal(cmd: &str, args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(a.as_str(), "remove" | "purge" | "autoremove" | "erase" | "autopurge")
            || ((cmd == "pacman" || cmd == "yay" || cmd == "paru") && a.starts_with("-R"))
    })
}

/// The package a menu entry of a box belongs to.
fn owner_of(b: &str, stem: &str) -> Option<String> {
    let file = format!("/usr/share/applications/{stem}.desktop");
    let owner: &[&str] = match kind(b) {
        "arch" => &["pacman", "-Qqo"],
        "fedora" => &["rpm", "-qf", "--qf", "%{NAME}\\n"],
        _ => &["dpkg", "-S"],
    };
    let mut argv: Vec<&str> = owner.to_vec();
    argv.push(&file);
    let out = enter_cmd(b, &argv).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // dpkg -S prints "pkg: /path", the others just the name.
    text.lines().next().map(|l| l.split(':').next().unwrap_or(l).trim().to_string()).filter(|p| !p.is_empty())
}

/// `version<TAB>bytes` of the package behind a menu entry, for its page in Settings.
fn app_info(b: &str, stem: &str) -> i32 {
    if !exists(b) {
        return 1;
    }
    let Some(pkg) = owner_of(b, stem) else { return 1 };
    let ask: Vec<&str> = match kind(b) {
        "arch" => vec!["env", "LC_ALL=C", "pacman", "-Qi", &pkg],
        "fedora" => vec!["rpm", "-q", "--qf", "%{VERSION}\\t%{SIZE}\\n", &pkg],
        _ => vec!["dpkg-query", "-W", "-f", "${Version}\\t${Installed-Size}\\n", &pkg],
    };
    let Ok(out) = enter_cmd(b, &ask).stderr(Stdio::null()).output() else { return 1 };
    let Some((version, size)) = package_size(b, &String::from_utf8_lossy(&out.stdout)) else { return 1 };
    println!("{version}\t{size}");
    0
}

/// Version and bytes from what the package manager said.
fn package_size(b: &str, text: &str) -> Option<(String, u64)> {
    if kind(b) == "arch" {
        let field = |k: &str| text.lines().find_map(|l| l.split_once(" : ").filter(|(n, _)| n.trim() == k)).map(|(_, v)| v.trim());
        let (n, unit) = field("Installed Size")?.split_once(' ')?;
        let k = ["B", "KiB", "MiB", "GiB"].iter().position(|u| *u == unit)? as u32;
        return Some((field("Version")?.to_string(), (n.parse::<f64>().ok()? * 1024f64.powi(k as i32)) as u64));
    }
    let (version, size) = text.lines().next()?.split_once('\t')?;
    let size: u64 = size.trim().parse().ok()?;
    // dpkg counts in KiB.
    Some((version.to_string(), if kind(b) == "fedora" { size } else { size * 1024 }))
}

fn remove_app(b: &str, stem: &str) -> i32 {
    if !exists(b) {
        return 1;
    }
    let Some(pkg) = owner_of(b, stem) else {
        eprintln!("{}", pick("программа не принадлежит ни одному пакету", "the program belongs to no package", "програма не належить жодному пакету"));
        return 1;
    };
    // A dependency of another installed program (XTerm pulled in by Steam): removing it would
    // take that program away too, so refuse and name it.
    if kind(b) != "arch" && kind(b) != "fedora" {
        if let Ok(sim) = enter_cmd(b, &["apt-get", "-s", "remove", &pkg]).stderr(Stdio::null()).output() {
            let mine = user_packages(b).unwrap_or_default();
            let others: Vec<String> = dependants_removed(&String::from_utf8_lossy(&sim.stdout), &pkg)
                .into_iter()
                .filter(|p| mine.contains(p))
                .collect();
            if !others.is_empty() {
                eprintln!("{}", tr!("нужна для: {0}", "required by: {0}", "потрібна для: {0}", others.join(", ")));
                return 1;
            }
        }
    }
    let remove: Vec<&str> = match kind(b) {
        "arch" => vec!["pacman", "-Rns", "--noconfirm", &pkg],
        "fedora" => vec!["dnf", "remove", "-y", &pkg],
        _ => vec!["apt-get", "remove", "-y", &pkg],
    };
    let code = run_in(b, &remove, false);
    sync_box(b, true);
    drop_box_if_unused(b);
    code
}

/// Other packages an `apt-get -s remove <pkg>` would take away ("Remv name [ver]" lines).
fn dependants_removed(sim: &str, pkg: &str) -> Vec<String> {
    sim.lines()
        .filter_map(|l| l.strip_prefix("Remv "))
        .filter_map(|l| l.split_whitespace().next())
        .map(|n| n.split(':').next().unwrap_or(n).to_string())
        .filter(|n| n != pkg)
        .collect()
}

/// Starts the program a package installed (its exported menu entry).
fn launch(b: &str, pkg: &str) -> i32 {
    let b = holder(b, pkg);
    let list: &[&str] = match kind(b) {
        "arch" => &["pacman", "-Qlq", pkg],
        "fedora" => &["rpm", "-ql", pkg],
        _ => &["dpkg", "-L", pkg],
    };
    let files = enter_cmd(b, list).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    // The first of the package's desktop entries that is in the menu (hidden ones are not).
    let text = files
        .lines()
        .filter(|l| l.starts_with("/usr/share/applications/") && l.ends_with(".desktop"))
        .filter_map(|d| {
            let name = Path::new(d).file_name()?.to_string_lossy().to_string();
            fs::read_to_string(export::apps_dir().join(format!("{}{b}-{name}", export::PREFIX))).ok()
        })
        .next()
        .unwrap_or_else(|| die(pick("у этого пакета нет программы с окном — запустите её из Терминала", "this package has no windowed program: start it from the Terminal", "цей пакет не має програми з вікном — запустіть її з Термінала")));
    let Some(cmd) = text.lines().find_map(|l| l.strip_prefix("Exec=")) else { die(pick("программа не найдена в меню", "program not found in the menu", "програму не знайдено в меню")) };
    // The menu entry sits in the user's folder: split, never given to a shell, and run as
    // the user unless it is a FavorOS program.
    let Some((prog, args)) = favor_fileops::apps::expand_exec_standalone(cmd) else { die(pick("программа не найдена в меню", "program not found in the menu", "програму не знайдено в меню")) };
    let mut argv = vec![prog];
    argv.extend(args);
    let argv = favor_fileops::apps::as_user_argv(&argv);
    let e = Command::new(&argv[0]).args(&argv[1..]).exec();
    die(&format!("{e}"))
}

fn list() -> i32 {
    println!("{:<10} {:<20} {:<10} {}", "BOX", "DISTRO", "SIZE", "STATUS");
    for d in distros() {
        let st = if exists(d.id) { pick("установлен", "installed", "встановлено") } else { "—" };
        let size = if exists(d.id) {
            Command::new("du")
                .args(["-sh", &root_of(d.id).to_string_lossy()])
                .stderr(Stdio::null())
                .output()
                .ok()
                .and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next().map(String::from))
                .unwrap_or_default()
        } else {
            String::new()
        };
        println!("{:<10} {:<20} {:<10} {st}", d.id, d.title, size);
    }
    0
}

/// The host's NVIDIA driver in the box (Steam: "glXChooseVisual failed" on an NVIDIA-only
/// computer), its library cache rebuilt with the driver bound in when that changed. As root only.
fn sync_host_driver(root: &Path) {
    // SAFETY: geteuid is always safe.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let mut changed = hostgpu::sync(Path::new("/"), root);
    if machine::translated(&box_name(root)) && machine::translator() {
        translated::sync_sandboxes(root);
        let ours = Path::new(machine::TRANSLATOR).join("mesa/64").is_dir();
        changed |= translated::sync_graphics(root, ours && favor_config::arch::has_adreno(Path::new("/sys/bus/platform/devices")));
    }
    if changed {
        let _ = bwrap_cmd(root, &["ldconfig"], Some("/")).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// PATH inside a box: its own folders, /usr/local first (FavorOS shims such as xdg-open).
const BOX_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Folders of the box the look of FavorOS is mounted into.
const LOOK_DIRS: [&str; 2] = ["usr/local/share/icons/Adwaita", "usr/local/share/fonts/favoros"];

/// Makes them as root. bubblewrap makes the ones above a missing mount point for root only, and
/// then no program of the person starts in the box; boxes where it did are put right.
fn open_look_dirs(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for rel in LOOK_DIRS {
        let dir = root.join(rel);
        let _ = fs::create_dir_all(&dir);
        for d in dir.ancestors().take(2) {
            let Ok(m) = fs::symlink_metadata(d) else { continue };
            if m.is_dir() && m.permissions().mode() & 0o055 != 0o055 {
                let _ = fs::set_permissions(d, fs::Permissions::from_mode(0o755));
            }
        }
    }
}

/// Unprivileged bubblewrap command for entering `root`. Keeps the container's own `/run` so
/// sockets created by container services (e.g. `/run/lactd.sock`) match `enter_cmd_full`,
/// binding only host `/run/user` and `/run/dbus`.
fn bwrap_cmd(root: &Path, cmd: &[&str], cwd: Option<&str>) -> Command {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        open_look_dirs(root);
    }
    sync_font_rendering(root);
    sync_host_driver(root);
    let mut c = Command::new("/usr/bin/bwrap");
    c.arg("--bind").arg(root).arg("/");
    // The box's own PATH (the host's has /opt/favoros… and no /usr/local/bin): FavorOS's
    // xdg-open in /usr/local/bin must come first, or links open in a box app (ChatGPT claimed
    // https in the Ubuntu box) instead of the FavorOS default browser.
    c.args(["--setenv", "PATH", BOX_PATH]);
    c.args(["--dev-bind", "/dev", "/dev", "--proc", "/proc", "--ro-bind", "/sys", "/sys"]);
    c.args(["--bind", "/tmp", "/tmp"]);
    for p in ["/run/user", "/run/dbus"] {
        if Path::new(p).is_dir() && root.join(&p[1..]).is_dir() {
            c.args(["--bind", p, p]);
        }
    }
    // Mount points must exist inside the box (sync_box creates them as root).
    for p in ["/home", "/run/media", "/media", "/mnt", "/var/lib/favoros/drive_c"] {
        if Path::new(p).exists() && root.join(&p[1..]).is_dir() {
            c.args(["--bind", p, p]);
        }
    }
    for f in ["/etc/resolv.conf", "/etc/hosts"] {
        if Path::new(f).exists() {
            c.args(["--ro-bind", f, f]);
        }
    }
    let translator = root.join(machine::TRANSLATOR.trim_start_matches('/'));
    if translator.is_dir() && machine::translator() {
        c.args(["--ro-bind", machine::TRANSLATOR, machine::TRANSLATOR]);
    }
    // Without the system's language programs start in English instead of not at all.
    if root.parent().is_some_and(|dir| fs::read_to_string(dir.join(".no-locale")).is_ok_and(|t| t == system_locale())) {
        c.args(["--setenv", "LANG", "C.UTF-8"]);
    }
    c.args(xdg_open_binds(root));
    for (src, rel) in manager_binds(root) {
        c.arg("--ro-bind").arg(src).arg(Path::new("/").join(rel));
    }
    // Inside the user namespace root's files belong to "nobody", and ssh refuses every file
    // included from ssh_config.d then ("Bad owner or permissions": no ssh, no git over ssh).
    // What distributions put there (systemd's proxy for unix/vsock hosts) means nothing in a box.
    if root.join("etc/ssh/ssh_config.d").is_dir() {
        c.args(["--tmpfs", "/etc/ssh/ssh_config.d"]);
    }
    for (src, dst) in hostgpu::binds(Path::new("/"), root) {
        if let Ok(rel) = dst.strip_prefix(root) {
            c.arg("--ro-bind").arg(src).arg(Path::new("/").join(rel));
        }
    }
    // Share host Adwaita icons and system fonts when the minimal container lacks them.
    if Path::new("/usr/share/icons/Adwaita/symbolic").is_dir()
        && !root.join("usr/share/icons/Adwaita/symbolic").is_dir()
    {
        c.args(["--ro-bind", "/usr/share/icons/Adwaita", "/usr/local/share/icons/Adwaita"]);
    }
    if Path::new("/usr/share/fonts").is_dir() {
        c.args(["--ro-bind", "/usr/share/fonts", "/usr/local/share/fonts/favoros"]);
    }
    let dir = cwd
        .filter(|d| Path::new(d).is_dir())
        .map(String::from)
        .or_else(|| std::env::var("HOME").ok())
        .unwrap_or_else(|| "/".into());
    c.args(["--chdir", &dir, "--die-with-parent", "--"]).args(cmd);
    c
}

const AMDGPU_OVERCLOCK_ARG: &str = "amdgpu.ppfeaturemask=0xffffffff";

fn has_amd_gpu_in(drm_dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(drm_dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        if let Ok(vendor) = fs::read_to_string(entry.path().join("device/vendor")) {
            let v = vendor.trim().to_ascii_lowercase();
            if v == "0x1002" || v == "1002" {
                return true;
            }
        }
    }
    false
}

fn lact_installed_in(root: &Path) -> bool {
    [
        "usr/bin/lact",
        "usr/bin/lactd",
        "usr/lib/systemd/system/lactd.service",
        "lib/systemd/system/lactd.service",
    ]
    .iter()
    .any(|p| root.join(p).exists())
}

fn should_notify_lact_gpu(root: &Path, drm_dir: &Path, cmdline: &str, marker: &Path) -> bool {
    if marker.exists() {
        return false;
    }
    if !lact_installed_in(root) || !has_amd_gpu_in(drm_dir) {
        return false;
    }
    !cmdline.split_whitespace().any(|t| t == AMDGPU_OVERCLOCK_ARG)
}

fn lact_hint_marker() -> PathBuf {
    favor_config::favor_root().join("system/.lact-amdgpu-hint-shown")
}

/// Shows one unobtrusive notification linking to Settings when `lact` is installed on an AMD GPU
/// without `amdgpu.ppfeaturemask=0xffffffff`.
fn maybe_notify_lact_gpu(b: &str) {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let marker = lact_hint_marker();
    if !should_notify_lact_gpu(&root_of(b), Path::new("/sys/class/drm"), &cmdline, &marker) {
        return;
    }
    if let Some(parent) = marker.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&marker, "1\n");
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut c = Command::new(exe);
    c.arg("_lact-gpu-hint")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = c.spawn();
}

fn parse_gdbus_notify_id(output: &str) -> Option<u32> {
    // gdbus prints `(uint32 42,)`.
    let rest = output.split("uint32").nth(1)?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn session_bus_address() -> Option<String> {
    if let Ok(addr) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        if !addr.is_empty() {
            return Some(addr);
        }
    }
    if Path::new("/run/user/0/bus").exists() {
        return Some("unix:path=/run/user/0/bus".into());
    }
    if let Some(su) = session_user() {
        let p = format!("/run/user/{}/bus", su.uid);
        if Path::new(&p).exists() {
            return Some(format!("unix:path={p}"));
        }
    }
    None
}

/// Background helper spawned by `maybe_notify_lact_gpu`: posts a low-urgency notification via
/// `gdbus` and opens Settings → About/System if the user clicks its action button.
fn run_lact_gpu_hint() -> i32 {
    use std::io::BufRead;
    let Some(bus) = session_bus_address() else {
        return 0;
    };
    let summary = pick(
        "Разгон видеокарты AMD",
        "AMD GPU tuning",
        "Розгін відеокарти AMD",
    );
    let body = pick(
        "Чтобы LACT мог управлять частотами и напряжением, включите «Расширенная настройка видеокарты (разгон)» в Настройках → О системе.",
        "For LACT to control clocks and voltage, enable \"Advanced GPU tuning (overclocking)\" in Settings → About.",
        "Щоб LACT міг керувати частотами й напругою, увімкніть «Розширене налаштування відеокарти (розгін)» в Налаштуваннях → Про систему.",
    );
    let action_label = pick(
        "Открыть Настройки",
        "Open Settings",
        "Відкрити Налаштування",
    );
    let actions = format!("['open', '{}']", action_label.replace('\'', "\\'"));
    let out = Command::new("gdbus")
        .env("DBUS_SESSION_BUS_ADDRESS", &bus)
        .args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.Notifications",
            "--object-path",
            "/org/freedesktop/Notifications",
            "--method",
            "org.freedesktop.Notifications.Notify",
            "FavorOS",
            "0",
            "favor-settings",
            summary,
            body,
            &actions,
            "{'urgency': <byte 0>}",
            "12000",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(out) = out else {
        return 0;
    };
    if !out.status.success() {
        return 0;
    }
    let Some(id) = parse_gdbus_notify_id(&String::from_utf8_lossy(&out.stdout)) else {
        return 0;
    };
    let Ok(mut mon) = Command::new("gdbus")
        .env("DBUS_SESSION_BUS_ADDRESS", &bus)
        .args([
            "monitor",
            "--session",
            "--dest",
            "org.freedesktop.Notifications",
            "--object-path",
            "/org/freedesktop/Notifications",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return 0;
    };
    let mon_pid = mon.id() as libc::pid_t;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(180));
        // SAFETY: sending SIGTERM to our own child process if it is still waiting.
        unsafe {
            libc::kill(mon_pid, libc::SIGTERM);
        }
    });
    let action_needle = format!("ActionInvoked (uint32 {id},");
    let closed_needle = format!("NotificationClosed (uint32 {id},");
    if let Some(stdout) = mon.stdout.take() {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.contains(&action_needle) {
                let mut settings = Command::new("favor-settings");
                settings
                    .args(["--page", "system"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
                    settings.env("XDG_RUNTIME_DIR", "/run/user/0");
                }
                if std::env::var_os("WAYLAND_DISPLAY").is_none() {
                    settings.env("WAYLAND_DISPLAY", "favor-0");
                }
                let _ = settings.spawn();
                break;
            }
            if line.contains(&closed_needle) {
                break;
            }
        }
    }
    let _ = mon.kill();
    let _ = mon.wait();
    0
}

fn place_names(places: &[String]) -> String {
    places.iter().map(|p| favor_config::versions::place_name(p)).collect::<Vec<_>>().join(", ")
}

/// Everything known about programs from several places.
struct Known {
    table: versions::Table,
    groups: Vec<versions::AppGroup>,
    choices: favor_config::versions::Choices,
}

impl Known {
    fn load() -> Self {
        Known {
            table: versions::table(&boxes_dir(), &export::host_has_command),
            groups: versions::groups(&versions::Menu::of_the_person()),
            choices: favor_config::versions::Choices::load(),
        }
    }

    fn programs(&self) -> Vec<versions::Program> {
        versions::programs(&self.table, &self.groups, &self.choices)
    }

    /// Keeps the answer and brings the menu in line with it.
    fn decide(&mut self, p: &versions::Program, place: Option<&str>) -> std::io::Result<()> {
        versions::decide(p, place, &self.table, &self.groups, &mut self.choices);
        self.choices.save()?;
        versions::sync_menu();
        let group = p.app.as_ref().and_then(|k| self.groups.iter().find(|g| g.key == *k));
        if let Some((g, to)) = group.and_then(|g| Some((g, g.at(place?)?))) {
            let path = favor_config::user_home().join(".config/mimeapps.list");
            if let Ok(text) = fs::read_to_string(&path) {
                let new = versions::move_defaults(&text, g, to);
                // In place: the file stays the person's.
                if new != text {
                    let _ = fs::write(&path, new);
                }
            }
        }
        Ok(())
    }
}

/// Programs the person has not been asked about yet.
fn unanswered() -> Vec<versions::Program> {
    Known::load().programs().into_iter().filter(|p| p.chosen.is_none()).collect()
}

/// The version of a package in a place, for the question (`3.14.2-1`).
fn package_version(place: &str, package: &str) -> Option<String> {
    if package.is_empty() || !exists(place) {
        return None;
    }
    let argv: Vec<&str> = match place {
        "arch" => vec!["pacman", "-Q", package],
        "fedora" => vec!["rpm", "-q", "--qf", "- %{VERSION}\n", package],
        _ => vec!["dpkg-query", "-W", "-f", "- ${Version}\n", package],
    };
    let out = bwrap_cmd(&root_of(place), &argv, Some("/")).stderr(Stdio::null()).stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let v = text.lines().next()?.split_whitespace().nth(1)?;
    // Without the epoch: `1:9.1` is 9.1 to a person.
    out.status.success().then(|| v.split_once(':').map_or(v, |(_, v)| v).to_string())
}

/// Asks in the terminal. `now`: the place an empty answer means. None: the person gave up.
fn ask_in_terminal(title: &str, places: &[(String, Option<String>)], now: &str) -> Option<String> {
    let at = places.iter().position(|(p, _)| p == now).unwrap_or(0);
    let mut err = std::io::stderr();
    let _ = writeln!(
        err,
        "\x1b[1;36m::\x1b[0m \x1b[1m{}\x1b[0m",
        tr!("{} есть в нескольких местах. Какую версию запускать?", "{} is in several places. Which one to use?", "{} є в кількох місцях. Яку версію запускати?", title)
    );
    for (i, (p, version)) in places.iter().enumerate() {
        let version = version.as_deref().map(|v| format!("  \x1b[2m{v}\x1b[0m")).unwrap_or_default();
        let _ = writeln!(err, "   \x1b[1;36m{}\x1b[0m  {}{version}", i + 1, favor_config::versions::place_name(p));
    }
    loop {
        let _ = write!(err, "   [1-{}, Enter = {}] ", places.len(), at + 1);
        let _ = err.flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).ok()? == 0 {
            let _ = writeln!(err);
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
            return Some(places[at].0.clone());
        }
        let by_name = places.iter().find(|(p, _)| p.eq_ignore_ascii_case(line) || favor_config::versions::place_name(p).eq_ignore_ascii_case(line));
        let by_number = line.parse::<usize>().ok().and_then(|n| places.get(n.checked_sub(1)?));
        if let Some((p, _)) = by_number.or(by_name) {
            return Some(p.clone());
        }
    }
}

/// A person typed this very command at a prompt: all three streams are the terminal and the
/// shell gave the command a process group of its own. In a script or a pipe nobody can answer.
fn typed_by_a_person() -> bool {
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && std::io::stderr().is_terminal();
    // SAFETY: neither call has preconditions.
    tty && unsafe { libc::getpgrp() == libc::getpid() }
}

/// Command `name` that several places have: the chosen one, asked for once. `place`: which one
/// runs without an answer.
fn pick_command(place: &str, name: &str, args: &[String]) -> ! {
    let table = versions::table(&boxes_dir(), &export::host_has_command);
    let choices = favor_config::versions::Choices::load();
    let mut place = versions::command_choice(&table, &choices, name).unwrap_or_else(|| {
        let v = table.get(name).map(Vec::as_slice).unwrap_or_default();
        if !versions::contested(v) || !typed_by_a_person() {
            return place.to_string();
        }
        let mut known = Known { table: table.clone(), groups: versions::groups(&versions::Menu::of_the_person()), choices: choices.clone() };
        let offers: Vec<_> = v.iter().filter(|v| v.own).map(|v| (v.place.clone(), package_version(&v.place, &v.package))).collect();
        let Some(to) = ask_in_terminal(name, &offers, place) else { std::process::exit(130) };
        if let Some(p) = known.programs().into_iter().find(|p| p.commands.iter().any(|c| c == name)) {
            match known.decide(&p, Some(&to)) {
                Ok(()) => eprintln!(
                    "\x1b[2m   {}\x1b[0m",
                    tr!("Запомнил. Изменить: favor-box choose {}", "Remembered. To change it: favor-box choose {}", "Запам'ятав. Змінити: favor-box choose {}", name)
                ),
                Err(e) => eprintln!("favor-box: {}: {e}", favor_config::versions::Choices::path().display()),
            }
        }
        to
    });
    // The box may be gone since.
    if place != favor_config::versions::SYSTEM && !exists(&place) && export::host_has_command(name) {
        place = favor_config::versions::SYSTEM.into();
    }
    if place == favor_config::versions::SYSTEM {
        let Some(program) = export::host_command(name) else { die(&format!("{name}: {}", pick("команда не найдена", "command not found", "команду не знайдено"))) };
        let e = Command::new(program).args(args).exec();
        die(&format!("{name}: {e}"))
    }
    let cmd: Vec<&str> = std::iter::once(name).chain(args.iter().map(String::as_str)).collect();
    exec_in(&place, &cmd)
}

/// Runs a menu command line as the desktop does: split, never given to a shell, as the person.
fn exec_menu(argv: Vec<String>) -> ! {
    let argv = favor_fileops::apps::as_user_argv(&argv);
    if argv.is_empty() {
        die(pick("программа не найдена в меню", "program not found in the menu", "програму не знайдено в меню"));
    }
    let e = Command::new(&argv[0]).args(&argv[1..]).exec();
    die(&format!("{}: {e}", argv[0]))
}

/// `ask-app <program> <place> [files…] -- <command line>`: a menu entry whose program is in
/// several places, before the person has chosen one.
fn ask_app(args: &[String]) -> ! {
    let at = args.iter().position(|a| a == "--").filter(|i| *i >= 2).unwrap_or_else(|| die("favor-box ask-app <program> <place> [files…] -- <command>"));
    let (key, place, files, own) = (&args[0], &args[1], &args[2..at], args[at + 1..].to_vec());
    let mut known = Known::load();
    let Some(p) = known.programs().into_iter().find(|p| p.app.as_ref() == Some(key)) else { exec_menu(own) };
    let to = match p.chosen.clone() {
        Some(to) => to,
        None => {
            let group = known.groups.iter().find(|g| g.key == *key).unwrap_or_else(|| die(key));
            let mut ask = Command::new("favor-ask");
            ask.args([
                "--title",
                &tr!("Какую версию «{}» открывать?", "Which version of “{}” to open?", "Яку версію «{}» відкривати?", p.title),
                "--subtitle",
                pick("Программа установлена в нескольких местах. Выбор запомнится, изменить его можно в меню программы и в Настройках.", "The program is installed in several places. The choice is remembered; change it in the menu of the program or in Settings.", "Програму встановлено в кількох місцях. Вибір запам'ятається, змінити його можна в меню програми та в Налаштуваннях."),
                "--icon",
                &p.icon,
                "--deny",
                pick("Отмена", "Cancel", "Скасувати"),
                "--grant",
                pick("Открыть", "Open", "Відкрити"),
                "--pick",
                "place",
                place,
                &group.apps.len().to_string(),
            ]);
            for a in &group.apps {
                ask.args([a.place.as_str(), favor_config::versions::place_name(&a.place), &place_note(&a.place)]);
            }
            let out = ask.stdin(Stdio::null()).stderr(Stdio::inherit()).output();
            let text = match out {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
                Ok(_) => std::process::exit(0),
                Err(e) => {
                    eprintln!("favor-box: favor-ask: {e}");
                    exec_menu(own)
                }
            };
            let to = text.lines().find_map(|l| l.strip_prefix("place=")).unwrap_or(place).to_string();
            if let Err(e) = known.decide(&p, Some(&to)) {
                eprintln!("favor-box: {}: {e}", favor_config::versions::Choices::path().display());
            }
            to
        }
    };
    if to == *place {
        exec_menu(own)
    }
    let argv = known.groups.iter().find(|g| g.key == *key).and_then(|g| versions::command_line(g.at(&to)?, files));
    exec_menu(argv.unwrap_or(own))
}

/// Under the name of a place in the question.
fn place_note(place: &str) -> String {
    match place {
        favor_config::versions::SYSTEM => pick("Входит в систему", "Part of the system", "Входить до системи").into(),
        favor_config::versions::FLATPAK => "Flatpak".into(),
        b => tr!("Из пакетов {}", "From the packages of {}", "З пакунків {}", favor_config::versions::place_name(b)),
    }
}

/// `open-app <program> <place>`: another version picked in the menu of the program: kept, and
/// started.
fn open_app(key: &str, place: &str) -> ! {
    let mut known = Known::load();
    let p = known.programs().into_iter().find(|p| p.app.as_deref() == Some(key));
    let argv = known.groups.iter().find(|g| g.key == key).and_then(|g| versions::command_line(g.at(place)?, &[]));
    let (Some(p), Some(argv)) = (p, argv) else {
        die(pick("программа не найдена в меню", "program not found in the menu", "програму не знайдено в меню"))
    };
    if let Err(e) = known.decide(&p, Some(place)) {
        eprintln!("favor-box: {}: {e}", favor_config::versions::Choices::path().display());
    }
    exec_menu(argv)
}

/// `favor-box choices`: programs from several places and what is chosen. `--list` is for
/// Settings: id, title, icon, chosen place, places, commands.
fn choices(list: bool) -> i32 {
    let programs = Known::load().programs();
    if list {
        for p in programs {
            let f = [p.id, p.title, p.icon, p.chosen.unwrap_or_default(), p.places.join(","), p.commands.join(",")];
            println!("{}", f.map(|s| s.replace(char::is_control, " ")).join("\t"));
        }
        return 0;
    }
    if programs.is_empty() {
        println!("{}", pick("Программ, которые есть сразу в нескольких местах, нет", "No program is in several places", "Програм, які є відразу в кількох місцях, немає"));
        return 0;
    }
    for p in &programs {
        let places = p
            .places
            .iter()
            .map(|x| {
                let name = favor_config::versions::place_name(x);
                if p.chosen.as_ref() == Some(x) { format!("\x1b[1;36m{name}\x1b[0m") } else { name.to_string() }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let state = match &p.chosen {
            Some(c) => favor_config::versions::place_name(c).to_string(),
            None => pick("Спрашивать при запуске", "Ask at start", "Запитувати під час запуску").to_string(),
        };
        println!("{:<24} {:<24} {places}", p.id, state);
    }
    println!("\n{}", pick("Изменить: favor-box choose <программа> [место | ask]", "To change: favor-box choose <program> [place | ask]", "Змінити: favor-box choose <програма> [місце | ask]"));
    0
}

/// `favor-box choose <program or command> [place | ask]`.
fn choose(name: &str, place: Option<&str>) -> i32 {
    let mut known = Known::load();
    let programs = known.programs();
    let found = programs.iter().find(|p| p.id.eq_ignore_ascii_case(name)).or_else(|| programs.iter().find(|p| p.commands.iter().any(|c| c == name)));
    let p = match (found, known.table.get(name)) {
        (Some(p), _) => p.clone(),
        // In two places, though one only came along with something: a person may still choose.
        (None, Some(v)) if v.len() > 1 => versions::Program {
            id: name.into(),
            title: name.into(),
            commands: vec![name.into()],
            places: v.iter().map(|v| v.place.clone()).collect(),
            chosen: versions::command_choice(&known.table, &known.choices, name),
            ..Default::default()
        },
        _ => {
            eprintln!("favor-box: {}", tr!("«{}» есть только в одном месте или не установлена", "\"{}\" is in one place only or not installed", "«{}» є лише в одному місці або не встановлена", name));
            return 1;
        }
    };
    let place = match place {
        Some("ask") => None,
        Some(x) => {
            let known = p.places.iter().find(|p| p.eq_ignore_ascii_case(x) || favor_config::versions::place_name(p).eq_ignore_ascii_case(x));
            let Some(x) = known else {
                eprintln!("favor-box: {}: {}", p.title, place_names(&p.places));
                return 1;
            };
            Some(x.clone())
        }
        None => {
            let offers: Vec<_> = p.places.iter().map(|x| (x.clone(), None)).collect();
            let now = p.chosen.clone().unwrap_or_else(|| p.places[0].clone());
            match ask_in_terminal(&p.title, &offers, &now) {
                Some(x) => Some(x),
                None => return 130,
            }
        }
    };
    if let Err(e) = known.decide(&p, place.as_deref()) {
        eprintln!("favor-box: {}: {e}", favor_config::versions::Choices::path().display());
        return 1;
    }
    let now = place.as_deref().map(favor_config::versions::place_name).unwrap_or(pick("Спрашивать при запуске", "Ask at start", "Запитувати під час запуску"));
    println!("{}: {now}", p.title);
    0
}

/// A console command of box `b` in the current folder, in place of this process.
fn exec_in(b: &str, cmd: &[&str]) -> ! {
    let root = root_of(b);
    if !root.join("etc/os-release").exists() {
        die(&tr!("контейнера «{0}» нет", "no container \"{0}\"", "контейнера «{0}» немає", b));
    }
    let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string());
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        let e = enter_cmd_full(b, cmd, None, cwd.as_deref(), None).exec();
        die(&format!("{}: {e}", cmd[0]))
    }
    let e = bwrap_cmd(&root, cmd, cwd.as_deref()).exec();
    die(&format!("{}: {e}", cmd[0]))
}

fn main() {
    favor_config::i18n::init_from_settings();
    let args: Vec<String> = std::env::args().collect();
    let argv0 = Path::new(&args[0]).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let rest: Vec<String> = args[1..].to_vec();
    if matches!(argv0.as_str(), "apt" | "apt-get" | "apt-cache" | "dpkg" | "dnf" | "yum" | "rpm" | "pacman" | "yay" | "paru") {
        std::process::exit(pm(&argv0, &rest));
    }
    let code = match rest.first().map(String::as_str) {
        Some("list") | Some("ls") | None => list(),
        Some("create") => {
            for b in &rest[1..] {
                create(b);
            }
            0
        }
        Some("fill") => match rest.get(1) {
            Some(b) => {
                ensure(b, true);
                0
            }
            None => fill(),
        },
        Some("enter") | Some("shell") => {
            let b = rest.get(1).map(String::as_str).unwrap_or("ubuntu");
            ensure(b, false);
            let shell = if root_of(b).join("bin/bash").exists() { "bash" } else { "sh" };
            run_in(b, &[shell, "-l"], true)
        }
        Some("exec") => {
            // favor-box exec <box> <cmd> args… — an exported console command (see
            // export::sync_bins), in the current folder. As root through the box as usual; as
            // the user without any privilege: bubblewrap in a user namespace (like Flatpak), so
            // the program has exactly the user's rights.
            let b = rest.get(1).map(String::as_str).unwrap_or_else(|| die("favor-box exec <box> <cmd> args…"));
            let cmd: Vec<&str> = rest[2.min(rest.len())..].iter().map(String::as_str).collect();
            if cmd.is_empty() {
                die(pick("нет команды", "no command", "немає команди"));
            }
            exec_in(b, &cmd)
        }
        // What the commands and menu entries of programs from several places run (versions.rs).
        Some("pick") => match rest.get(1..) {
            Some([place, name, args @ ..]) => pick_command(place, name, args),
            _ => die("favor-box pick <place> <cmd> args…"),
        },
        Some("ask-app") => ask_app(&rest[1..]),
        Some("open-app") => match (rest.get(1), rest.get(2)) {
            (Some(key), Some(place)) => open_app(key, place),
            _ => die("favor-box open-app <program> <place>"),
        },
        Some("sync-menu") => {
            versions::sync_menu();
            0
        }
        Some("choices") => choices(rest.iter().any(|a| a == "--list")),
        Some("choose") => match rest.get(1) {
            Some(name) => choose(name, rest.get(2).map(String::as_str)),
            None => choices(false),
        },
        Some("run") => {
            // favor-box run <box> [--user U[:G]] [--cwd DIR] -- cmd…
            let b = rest.get(1).map(String::as_str).unwrap_or_else(|| die("favor-box run <box> -- cmd"));
            let (mut user, mut cwd, mut i) = (None, None, 2);
            let mut session = false;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--as-user" => {
                        session = true;
                        i += 1;
                    }
                    "--user" => {
                        user = rest.get(i + 1).map(String::as_str);
                        i += 2;
                    }
                    "--cwd" => {
                        cwd = rest.get(i + 1).map(String::as_str);
                        i += 2;
                    }
                    "--" => {
                        i += 1;
                        break;
                    }
                    _ => break,
                }
            }
            let cmd: Vec<&str> = rest[i.min(rest.len())..].iter().map(String::as_str).collect();
            if cmd.is_empty() {
                die(pick("нет команды", "no command", "немає команди"));
            }
            // SAFETY: getuid is always safe.
            if session || unsafe { libc::getuid() } != 0 {
                favor_fileops::trust_apps::exec_instead(&of_box(b, &cmd));
            }
            // A Chromium-based program (Electron programs, Chrome…) tells where its text cursor
            // is only with these switches: the layout indicator sits above the cursor.
            let text_cursor_flags = {
                let mut extra: Vec<String> = Vec::new();
                if !cmd.iter().any(|a| *a == favor_config::text_cursor::FLAGS[0]) {
                    favor_config::text_cursor::add_flags(&root_of(b), cmd[0], &mut extra);
                }
                extra
            };
            let cmd: Vec<&str> = cmd.into_iter().chain(text_cursor_flags.iter().map(String::as_str)).collect();
            if !root_of(b).join("etc/os-release").exists() {
                die(&tr!("контейнера «{0}» нет", "no container \"{0}\"", "контейнера «{0}» немає", b));
            }
            // SAFETY: getuid is always safe.
            if unsafe { libc::getuid() } != 0 && user.is_none() {
                let e = bwrap_cmd(&root_of(b), &cmd, cwd).exec();
                die(&format!("{}: {e}", cmd[0]))
            }
            // SAFETY: getuid is always safe.
            let su = if session && unsafe { libc::getuid() } == 0 { session_user() } else { None };
            // Programs started for the person from the menu (root → user): bubblewrap as the
            // user, not a chroot — inside a chroot the kernel refuses user namespaces, which
            // Chromium/Electron need for their sandbox (ChatGPT, Claude, Steam, VS Code:
            // «No usable sandbox!» and an immediate exit).
            if let (Some(su), None) = (su.as_ref(), user) {
                let root = root_of(b);
                // Steam installed before this was known: its missing packages now, as root,
                // instead of its own question that cannot be answered in the sandbox.
                if cmd[0].rsplit('/').next() == Some("steam") {
                    ensure_steam_deps(b);
                }
                ensure_box_user(b, su);
                // Boxes made before an update have the old shim until their next package change.
                install_xdg_open_shim(&root);
                ensure_session_links(su);
                let dir = cwd.map(String::from).unwrap_or_else(|| su.home.clone());
                let mut c = bwrap_cmd(&root, &cmd, Some(dir.as_str()));
                c.envs(user_env(su));
                let mut u = su.clone();
                u.groups = box_user_groups(&root, su);
                drop_to(&mut c, &u);
                let e = c.exec();
                die(&format!("{}: {e}", cmd[0]))
            }
            let e = enter_cmd_full(b, &cmd, user, cwd, su.as_ref()).exec();
            die(&format!("{}: {e}", cmd[0]))
        }
        Some("native") => {
            // favor-box native <box> [--as-user] -- cmd… — trial, see native.rs.
            let b = rest.get(1).map(String::as_str).unwrap_or_else(|| die("favor-box native <box> [--as-user] -- cmd"));
            let at = rest.iter().position(|a| a == "--").unwrap_or_else(|| die("favor-box native <box> [--as-user] -- cmd"));
            let cmd: Vec<&str> = rest[at + 1..].iter().map(String::as_str).collect();
            // SAFETY: getuid is always safe.
            if cmd.is_empty() || !exists(b) || unsafe { libc::getuid() } != 0 {
                die("favor-box native: a command, an existing box and root are needed");
            }
            let root = root_of(b);
            sync_host_driver(&root);
            let as_user = rest[2..at].iter().any(|a| a == "--as-user");
            let mut mounts = native::plan(Path::new("/"), &root, &hostgpu::binds(Path::new("/"), &root));
            let own = root.parent().unwrap_or(&root).join("native-etc");
            if let Err(e) = native::own_settings(&mut mounts, Path::new("/"), &own, !as_user) {
                die(&e.to_string());
            }
            let mut c = Command::new(cmd[0]);
            c.args(&cmd[1..]).env("FAVOR_BOX", b).env("PATH", BOX_PATH);
            if let Err(e) = native::apply(&mut c, &mounts) {
                die(&e.to_string());
            }
            if as_user {
                let su = session_user().unwrap_or_else(|| die("no session user"));
                ensure_session_links(&su);
                c.envs(user_env(&su)).current_dir(&su.home);
                drop_to(&mut c, &su);
            }
            let e = c.exec();
            die(&format!("{}: {e}", cmd[0]))
        }
        Some("fetch-libs") => {
            let mut target: Option<PathBuf> = None;
            let mut libs: Vec<String> = Vec::new();
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--gui" => GUI.store(true, std::sync::atomic::Ordering::Relaxed),
                    "--target" => {
                        i += 1;
                        if let Some(p) = rest.get(i) {
                            target = Some(PathBuf::from(p));
                        }
                    }
                    other => {
                        if !other.starts_with("--") {
                            libs.push(other.to_string());
                        }
                    }
                }
                i += 1;
            }
            if libs.is_empty() && target.is_none() {
                die("favor-box fetch-libs [--gui] [--target <program>] [libfoo.so.1 …]");
            }
            fetch_libs_for_host_with_target(&libs, target.as_deref())
        }
        Some("run-app") => {
            let target = rest.get(1).map(String::as_str).unwrap_or_else(|| {
                die("favor-box run-app <program-or-installer.run> [args…]")
            });
            let extra: Vec<&str> = rest.get(2..).unwrap_or(&[]).iter().map(String::as_str).collect();
            favor_fileops::trust_apps::exec_instead(&[target.to_string()]);
            run_app(Path::new(target), &extra)
        }
        Some("_lact-gpu-hint") => run_lact_gpu_hint(),
        Some("install") => {
            let wait = rest.iter().any(|a| a == "--wait");
            if rest.iter().any(|a| a == "--gui") {
                GUI.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let files: Vec<&String> = rest[1..].iter().filter(|a| !a.starts_with("--")).collect();
            if files.is_empty() {
                die(pick("favor-box install <файл.deb|.rpm|.pkg.tar.zst>", "favor-box install <file.deb|.rpm|.pkg.tar.zst>", "favor-box install <файл.deb|.rpm|.pkg.tar.zst>"));
            }
            files.iter().map(|f| install(Path::new(f), wait)).max().unwrap_or(0)
        }
        Some("get") => {
            if rest.iter().any(|a| a == "--gui") {
                GUI.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let remove = rest.iter().any(|a| a == "--remove");
            let pos: Vec<&String> = rest[1..].iter().filter(|a| !a.starts_with("--")).collect();
            match (pos.first(), pos.get(1)) {
                (Some(src), Some(pkg)) => get(src, pkg, remove),
                _ => die(pick("favor-box get [--gui] [--remove] arch|aur|ubuntu|fedora <пакет>", "favor-box get [--gui] [--remove] arch|aur|ubuntu|fedora <package>", "favor-box get [--gui] [--remove] arch|aur|ubuntu|fedora <пакет>")),
            }
        }
        Some("as-user") => {
            let cmd: Vec<&str> = rest[1..].iter().map(String::as_str).skip_while(|a| *a == "--").collect();
            if cmd.is_empty() {
                die(pick("favor-box as-user -- программа [аргументы]", "favor-box as-user -- program [arguments]", "favor-box as-user -- програма [аргументи]"));
            }
            let argv: Vec<String> = cmd.iter().map(|a| a.to_string()).collect();
            favor_fileops::trust_apps::exec_instead(&argv);
            as_user(&cmd)
        }
        Some("installed") => installed(rest.get(1).map(String::as_str).unwrap_or("arch")),
        Some("launch") => match (rest.get(1), rest.get(2)) {
            (Some(b), Some(p)) => launch(b, p),
            _ => die(pick("favor-box launch <box> <пакет>", "favor-box launch <box> <package>", "favor-box launch <box> <пакет>")),
        },
        Some("usable") => match (rest.get(1), rest.get(2)) {
            (Some(b), Some(p)) => usable(b, p),
            _ => die("favor-box usable <box> <package>"),
        },
        Some("remove-app") => match (rest.get(1), rest.get(2)) {
            (Some(b), Some(stem)) => remove_app(b, stem),
            _ => die("favor-box remove-app <box> <desktop-stem>"),
        },
        Some("app-info") => match (rest.get(1), rest.get(2)) {
            (Some(b), Some(stem)) => app_info(b, stem),
            _ => die("favor-box app-info <box> <desktop-stem>"),
        },
        Some("sync") => {
            for d in distros() {
                sync_box(d.id, false);
            }
            0
        }
        Some("rm") | Some("remove") => {
            for b in &rest[1..] {
                if distro(b).is_some() {
                    export::remove_all(b, &export::apps_dir());
                    let _ = favor_config::away::remove(&boxes_dir().join(b));
                    export::drop_bins(&export::bin_dir());
                    versions::sync_menu();
                    sync_host_extra_libs();
                    say(&tr!("Контейнер {0} удалён", "Container {0} removed", "Контейнер {0} видалено", b));
                }
            }
            0
        }
        Some(pm_cmd @ ("apt" | "apt-get" | "dnf" | "pacman" | "yay")) => pm(pm_cmd, &rest[1..]),
        Some(o) => {
            eprintln!("{}", tr!("favor-box: неизвестная команда «{0}»\n  list | create <box> | enter <box> | run <box> -- cmd | install <файл> | choices | choose | sync | rm <box>", "favor-box: unknown command \"{0}\"\n  list | create <box> | enter <box> | run <box> -- cmd | install <file> | choices | choose | sync | rm <box>", "favor-box: невідома команда «{0}»\n  list | create <box> | enter <box> | run <box> -- cmd | install <файл> | choices | choose | sync | rm <box>", o));
            1
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    #[test]
    fn folders_of_the_look_are_open_to_the_person() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("favor-box-look-{}", std::process::id()));
        let fonts = root.join("usr/local/share/fonts");
        std::fs::create_dir_all(&fonts).unwrap();
        std::fs::set_permissions(&fonts, std::fs::Permissions::from_mode(0o700)).unwrap();
        super::open_look_dirs(&root);
        for d in ["fonts", "fonts/favoros", "icons", "icons/Adwaita"] {
            let mode = root.join("usr/local/share").join(d).metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o055, 0o055, "{d}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_whole_system_is_never_the_home_folder() {
        let home = |h: &str| super::home_or_root(Some(h.into()));
        assert_eq!((home("/"), home("//"), home(""), home("x")), ("/root".into(), "/root".into(), "/root".into(), "/root".into()));
        assert_eq!((home("/home/a"), super::home_or_root(None)), ("/home/a".into(), "/root".into()));
    }

    #[test]
    fn names_of_packages_in_a_command() {
        let args: Vec<String> = ["install", "-y", "ssh", "python3", "vim=2:9.1", "mc/stable", "./a.deb", "libc6:i386"].map(String::from).to_vec();
        assert_eq!(package_names(&args).into_iter().collect::<Vec<_>>(), ["libc6", "mc", "python3", "ssh", "vim"]);
    }

    #[test]
    fn installs_are_told_from_searches_and_updates() {
        let is = |cmd: &str, line: &str| names_new_packages(cmd, &line.split(' ').map(str::to_string).collect::<Vec<_>>());
        assert!(is("pacman", "-S python") && is("pacman", "-Syu openssh") && is("yay", "-S --needed git"));
        assert!(!is("pacman", "-Ss python") && !is("pacman", "-Si python") && !is("pacman", "-Rns python"));
        assert!(is("dnf", "-y install python3") && !is("dnf", "search python3"));
        assert!(is("apt", "install ssh") && !is("apt", "update"));
    }

    #[test]
    fn package_names_carry_no_shell() {
        use super::valid_deb_name;
        assert!(valid_deb_name("libapr1") && valid_deb_name("libc6:i386") && valid_deb_name("libstdc++6"));
        let report = "Package xdg-desktop-portal needs to be installed\nWould run: apt-get install --no-remove -y libc6:amd64 libgl1:i386 xdg-desktop-portal xdg-desktop-portal-gtk\n";
        assert_eq!(steamdeps_wanted(report), vec!["libc6:amd64", "libgl1:i386", "xdg-desktop-portal", "xdg-desktop-portal-gtk"]);
        assert!(steamdeps_wanted("Unable to determine whether the expected Nvidia drivers are available.\n").is_empty());
        assert!(!valid_deb_name("x;reboot") && !valid_deb_name("$(id)") && !valid_deb_name("a b") && !valid_deb_name("-x"));
    }

    #[test]
    fn package_queries_need_no_sudo_installs_do() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(super::pm_read_only("apt", &a(&["search", "vim"])));
        assert!(super::pm_read_only("apt-cache", &a(&["policy", "vim"])));
        assert!(super::pm_read_only("dpkg", &a(&["-l"])));
        assert!(super::pm_read_only("rpm", &a(&["-qa"])));
        assert!(super::pm_read_only("pacman", &a(&["-Ss", "vim"])));
        assert!(!super::pm_read_only("apt", &a(&["install", "vim"])));
        assert!(!super::pm_read_only("apt", &a(&["-y", "remove", "vim"])));
        assert!(!super::pm_read_only("pacman", &a(&["-Syu"])));
        assert!(super::is_install("apt", &a(&["install", "mc"])) && super::is_install("pacman", &a(&["-S", "mc"])));
        assert!(!super::is_install("pacman", &a(&["-Ss", "mc"])) && !super::is_install("apt", &a(&["update"])));
        assert!(!super::pm_read_only("dpkg", &a(&["-i", "x.deb"])));
    }

    use super::*;

    #[test]
    fn exports_only_missing_safe_host_extra_libs_and_prunes_stale() {
        assert!(!is_exportable_host_lib("libc.so.6"));
        assert!(!is_exportable_host_lib("libstdc++.so.6"));
        assert!(!is_exportable_host_lib("libvulkan.so.1"));
        assert!(!is_exportable_host_lib("libwayland-client.so.0"));
        assert!(!is_exportable_host_lib("README.txt"));
        assert!(is_exportable_host_lib("libapr-1.so.0"));
        assert!(is_exportable_host_lib("libcustom_codec.so.2"));

        let dir = tempfile::tempdir().unwrap();
        let host_lib = dir.path().join("host-lib");
        let box_root = dir.path().join("box-root");
        let box_lib = box_root.join("usr/lib/x86_64-linux-gnu");
        let box_opt = box_root.join("opt/vendor");
        let extra_dir = dir.path().join("extra-libs");
        fs::create_dir_all(&host_lib).unwrap();
        fs::create_dir_all(&box_lib).unwrap();
        fs::create_dir_all(&box_opt).unwrap();

        fs::write(host_lib.join("libalready.so.1"), b"host").unwrap();
        fs::write(box_lib.join("libalready.so.1"), b"box").unwrap();
        fs::write(box_lib.join("libc.so.6"), b"box-libc").unwrap();
        fs::write(box_lib.join("libapr-1.so.0"), b"box-apr").unwrap();
        // Absolute symlink inside container rootfs should resolve inside box_root.
        fs::write(box_opt.join("libvendor.so.1.2"), b"vendor").unwrap();
        std::os::unix::fs::symlink("/opt/vendor/libvendor.so.1.2", box_lib.join("libvendor.so.1")).unwrap();

        let changed = sync_host_extra_libs_in(
            &extra_dir,
            &[host_lib.as_path()],
            &[(box_root.clone(), box_lib.clone())],
        );
        assert!(changed);
        assert!(extra_dir.join("libapr-1.so.0").symlink_metadata().is_ok());
        assert_eq!(
            fs::read_link(extra_dir.join("libvendor.so.1")).unwrap(),
            box_opt.join("libvendor.so.1.2")
        );
        assert!(extra_dir.join("libalready.so.1").symlink_metadata().is_err());
        assert!(extra_dir.join("libc.so.6").symlink_metadata().is_err());

        // Second sync with nothing changed should be a no-op.
        assert!(!sync_host_extra_libs_in(
            &extra_dir,
            &[host_lib.as_path()],
            &[(box_root.clone(), box_lib.clone())],
        ));

        // If a later FavorOS OTA adds libapr-1.so.0 directly to the host, sync prunes the symlink.
        fs::write(host_lib.join("libapr-1.so.0"), b"host-apr").unwrap();
        let changed2 = sync_host_extra_libs_in(
            &extra_dir,
            &[host_lib.as_path()],
            &[(box_root, box_lib)],
        );
        assert!(changed2);
        assert!(extra_dir.join("libapr-1.so.0").symlink_metadata().is_err());
    }

    #[test]
    fn maps_sonames_to_ubuntu_packages() {
        assert_eq!(soname_to_deb_candidates("libGLU.so.1"), vec!["libglu1-mesa"]);
        assert_eq!(soname_to_deb_candidates("libcrypt.so.1"), vec!["libcrypt1"]);
        assert_eq!(
            soname_to_deb_candidates("libapr-1.so.0"),
            vec!["libapr1t64", "libapr1"]
        );
        assert_eq!(
            soname_to_deb_candidates("libapr1"),
            vec!["libapr1t64", "libapr1"]
        );
        assert_eq!(
            soname_to_deb_candidates("libasound2"),
            vec!["libasound2t64", "libasound2"]
        );
        assert_eq!(
            soname_to_deb_candidates("libfuse.so.2"),
            vec!["libfuse2t64", "libfuse2"]
        );
        let xcb = soname_to_deb_candidates("libxcb-composite.so.0");
        assert!(xcb.contains(&"libxcb-composite0".to_string()));
    }

    #[test]
    fn progress_lines() {
        assert_eq!(parse_progress("dlstatus:libx:50.0:Retrieving file 3 of 9"), Some((20.0, "Retrieving file 3 of 9".into())));
        assert_eq!(parse_progress("pmstatus:gimp:50:Installing gimp"), Some((70.0, "Installing gimp".into())));
        assert_eq!(parse_progress("  ( 3/12) installing gimp").map(|p| p.0), Some(25.0));
        assert_eq!(parse_progress("[2/4] Installing x").map(|p| p.0), Some(50.0));
        assert_eq!(parse_progress("Reading package lists..."), None);
    }

    #[test]
    fn ensure_box_user_adds_container_groups_and_merges_gids() {
        let root = tempfile::tempdir().unwrap();
        let etc = root.path().join("etc");
        fs::create_dir_all(&etc).unwrap();
        fs::write(etc.join("passwd"), "root:x:0:0:root:/root:/bin/bash\nubuntu:x:1000:1000:Ubuntu:/home/ubuntu:/bin/bash\n").unwrap();
        fs::write(
            etc.join("group"),
            "root:x:0:\n\
             adm:x:4:syslog\n\
             wheel:x:998:\n\
             sudo:x:27:other\n\
             video:x:44:\n\
             render:x:989:\n\
             input:x:994:\n\
             audio:x:29:\n\
             shadow:x:42:\n\
             custom:x:777:alex\n",
        )
        .unwrap();

        let su = SessionUser {
            name: "alex".into(),
            uid: 1000,
            gid: 1000,
            home: "/var/lib/favoros/drive_c/Users/Alex".into(),
            // Host gids (different from container gids for render/wheel/etc.).
            groups: vec![1000, 44, 29, 104, 992],
        };

        ensure_box_user_in(root.path(), &su);
        let gr_once = fs::read_to_string(etc.join("group")).unwrap();
        assert!(gr_once.contains("adm:x:4:syslog,alex\n"));
        assert!(gr_once.contains("wheel:x:998:alex\n"));
        assert!(gr_once.contains("sudo:x:27:other,alex\n"));
        assert!(gr_once.contains("video:x:44:alex\n"));
        assert!(gr_once.contains("render:x:989:alex\n"));
        assert!(gr_once.contains("input:x:994:alex\n"));
        assert!(gr_once.contains("audio:x:29:alex\n"));
        assert!(gr_once.contains("alex:x:1000:\n"));
        // Untouched unrelated groups stay intact.
        assert!(gr_once.contains("root:x:0:\n"));
        assert!(gr_once.contains("shadow:x:42:\n"));
        assert!(gr_once.contains("custom:x:777:alex\n"));

        // Running again is idempotent (no duplicate usernames).
        ensure_box_user_in(root.path(), &su);
        assert_eq!(fs::read_to_string(etc.join("group")).unwrap(), gr_once);

        // Merged supplementary groups contain both host gids and container gids, no duplicates,
        // and exclude groups the user is not in (root=0, shadow=42).
        let merged = box_user_groups(root.path(), &su);
        for expected in [1000, 44, 29, 104, 992, 4, 998, 27, 989, 994, 777] {
            assert!(merged.contains(&expected), "missing gid {expected} in {merged:?}");
        }
        assert!(!merged.contains(&0));
        assert!(!merged.contains(&42));
        let unique: std::collections::HashSet<u32> = merged.iter().copied().collect();
        assert_eq!(unique.len(), merged.len());
    }

    #[test]
    fn session_sockets_are_linked_and_a_real_one_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: getuid and getgid are always safe.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let u = SessionUser { name: "u".into(), uid, gid, home: "/".into(), groups: vec![] };
        let link = dir.path().join("rt/pipewire-0");
        link_socket(&link, Path::new("/run/a"), &u);
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("/run/a"));
        link_socket(&link, Path::new("/run/b"), &u);
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("/run/b"));
        fs::remove_file(&link).unwrap();
        fs::write(&link, "own").unwrap();
        link_socket(&link, Path::new("/run/a"), &u);
        assert_eq!(fs::read_to_string(&link).unwrap(), "own");
    }

    #[test]
    fn a_box_without_the_alsa_plugin_gets_it() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(missing_alsa_plugin(root.path(), "arch"), Some("alsa-plugins"));
        assert_eq!(missing_alsa_plugin(root.path(), "ubuntu"), Some("libasound2-plugins"));
        assert_eq!(missing_alsa_plugin(root.path(), "other"), None);
        let dir = root.path().join("usr/lib/alsa-lib");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("libasound_module_pcm_pulse.so"), "").unwrap();
        assert_eq!(missing_alsa_plugin(root.path(), "arch"), None);
    }

    #[test]
    fn bwrap_keeps_container_run_for_service_sockets() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("run/user")).unwrap();
        fs::create_dir_all(root.path().join("run/dbus")).unwrap();
        let cmd = bwrap_cmd(root.path(), &["lact"], Some("/tmp"));
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        // Must never bind host /run over container /run (would hide /run/lactd.sock).
        for pair in args.windows(3) {
            assert!(
                !(pair[0] == "--bind" && pair[1] == "/run" && pair[2] == "/run"),
                "bwrap must not overwrite container /run: {args:?}"
            );
        }
        assert!(args.windows(3).any(|w| w == ["--bind", "/tmp", "/tmp"]));
        if Path::new("/run/user").is_dir() {
            assert!(args.windows(3).any(|w| w == ["--bind", "/run/user", "/run/user"]));
        }
        // Drives in /run/media are seen at the same path inside.
        fs::create_dir_all(root.path().join("run/media")).unwrap();
        let cmd = bwrap_cmd(root.path(), &["steam"], Some("/tmp"));
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        if Path::new("/run/media").is_dir() {
            assert!(args.windows(3).any(|w| w == ["--bind", "/run/media", "/run/media"]));
        }
        // ssh would refuse the distribution's ssh_config.d files (owned by "nobody" inside).
        assert!(!args.windows(2).any(|w| w == ["--tmpfs", "/etc/ssh/ssh_config.d"]));
        fs::create_dir_all(root.path().join("etc/ssh/ssh_config.d")).unwrap();
        let cmd = bwrap_cmd(root.path(), &["ssh"], Some("/tmp"));
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.windows(2).any(|w| w == ["--tmpfs", "/etc/ssh/ssh_config.d"]));
    }

    #[test]
    fn lact_gpu_hint_conditions_and_gdbus_id() {
        let root = tempfile::tempdir().unwrap();
        let drm = tempfile::tempdir().unwrap();
        let marker = root.path().join(".hint");

        // No lact, no AMD GPU -> false.
        assert!(!should_notify_lact_gpu(root.path(), drm.path(), "quiet", &marker));

        // Add AMD GPU + lact binary.
        fs::create_dir_all(drm.path().join("card0/device")).unwrap();
        fs::write(drm.path().join("card0/device/vendor"), "0x1002\n").unwrap();
        fs::create_dir_all(root.path().join("usr/bin")).unwrap();
        fs::write(root.path().join("usr/bin/lact"), b"").unwrap();
        assert!(should_notify_lact_gpu(root.path(), drm.path(), "quiet", &marker));

        // Already enabled in kernel cmdline -> false.
        assert!(!should_notify_lact_gpu(
            root.path(),
            drm.path(),
            "quiet amdgpu.ppfeaturemask=0xffffffff rdinit=/init",
            &marker
        ));

        // Marker present -> false (notify only once).
        fs::write(&marker, "1\n").unwrap();
        assert!(!should_notify_lact_gpu(root.path(), drm.path(), "quiet", &marker));

        assert_eq!(parse_gdbus_notify_id("(uint32 42,)\n"), Some(42));
        assert_eq!(parse_gdbus_notify_id("unexpected"), None);
    }
}

#[cfg(test)]
mod app_service_tests {
    use super::*;

    #[test]
    fn only_new_disabled_units_are_enabled() {
        let d = std::env::temp_dir().join(format!("fbx-units-{}", std::process::id()));
        let sys = d.join("usr/lib/systemd/system");
        fs::create_dir_all(&sys).unwrap();
        fs::write(sys.join("lactd.service"), "[Service]\nExecStart=/usr/bin/lact daemon\n[Install]\nWantedBy=multi-user.target\n").unwrap();
        fs::write(sys.join("static.service"), "[Service]\nExecStart=/bin/true\n").unwrap();
        fs::write(sys.join("getty@.service"), "[Install]\nWantedBy=getty.target\n").unwrap();
        let now = installable_units(&d);
        assert_eq!(now, vec!["lactd".to_string()]);
        assert_eq!(units_to_enable(&now, &[], &[]), vec!["lactd".to_string()]);
        assert!(units_to_enable(&now, &["lactd".into()], &[]).is_empty());
        assert!(units_to_enable(&now, &[], &["lactd".into()]).is_empty());
        let files = vec!["/usr/bin/lact".to_string(), "/usr/lib/systemd/system/lactd.service".to_string()];
        let cands = vec!["lactd".to_string(), "sensord".to_string()];
        assert_eq!(units_of_packages(&cands, &files), vec!["lactd".to_string()]);
        let _ = fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod locale_tests {
    use super::*;

    #[test]
    fn a_language_made_for_the_box_is_seen() {
        let root = tempfile::tempdir().unwrap();
        assert!(!has_locale_folder(root.path(), "ru_RU"));
        let dir = root.path().join("usr/lib/locale/ru_RU.UTF-8");
        fs::create_dir_all(&dir).unwrap();
        // A folder without the files is a cut-off attempt.
        assert!(!has_locale_folder(root.path(), "ru_RU"));
        fs::write(dir.join("LC_CTYPE"), "").unwrap();
        assert!(has_locale_folder(root.path(), "ru_RU") && !has_locale_folder(root.path(), "uk_UA"));
    }

    #[test]
    fn the_script_is_one_a_shell_reads() {
        let ok = Command::new("sh").args(["-n", "-c", MAKE_LOCALE]).status().unwrap();
        assert!(ok.success());
    }
}

#[cfg(test)]
mod aur_tests {
    use super::*;

    #[test]
    fn what_pacman_always_says_is_no_conflict() {
        let usual = "resolving dependencies...\nlooking for conflicting packages...\nchecking for file conflicts...\n";
        let conflict = failure_reason("error: unresolvable package conflicts detected\n");
        let plain = failure_reason("");
        assert_ne!(conflict, plain);
        assert_eq!(failure_reason(&format!("sudo: unknown user builder\n{usual}")), plain);
        assert_eq!(failure_reason(&format!("{usual}:: a and b are in conflict\n")), conflict);
        assert_eq!(failure_reason(&format!("{usual}error: failed to commit transaction (conflicting files)\n")), conflict);
    }

    #[test]
    fn the_person_does_not_take_the_place_of_the_builder() {
        let root = std::env::temp_dir().join(format!("fbx-aur-{}", std::process::id()));
        fs::create_dir_all(root.join("etc")).unwrap();
        let person = SessionUser { name: "alex".into(), uid: 1000, gid: 1000, home: "/home/Alex".into(), groups: vec![] };
        let passwd = || fs::read_to_string(root.join("etc/passwd")).unwrap();
        // As it was: the ordinary account had the number of the person.
        fs::write(root.join("etc/passwd"), "root:x:0:0::/root:/bin/sh\nbuilder:x:1000:1000::/home/builder:/bin/bash\n").unwrap();
        ensure_box_user_in(&root, &person);
        assert!(has_account(&passwd(), "alex") && !has_account(&passwd(), "builder"));
        fs::write(root.join("etc/passwd"), "root:x:0:0::/root:/bin/sh\nbuilder:x:965:965::/home/builder:/bin/bash\n").unwrap();
        ensure_box_user_in(&root, &person);
        assert!(has_account(&passwd(), "alex") && has_account(&passwd(), "builder"));
        assert!(!has_account(&passwd(), "build"));
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod align_gid_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn box_admin_groups_take_host_numbers() {
        let d = std::env::temp_dir().join(format!("fbx-gid-{}", std::process::id()));
        let root = d.join("root");
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/group"), "root:x:0:\nwheel:x:998:alex\nuucp:x:10:\nvideo:x:983:alex\nfoo:x:44:\n").unwrap();
        fs::write(root.join("etc/passwd"), "root:x:0:0::/root:/bin/sh\n").unwrap();
        fs::write(d.join("host-group"), "root:x:0:\nwheel:x:20:alex\nvideo:x:44:alex\n").unwrap();
        align_box_gids(&root, &d.join("host-group"));
        let gr = fs::read_to_string(root.join("etc/group")).unwrap();
        assert!(gr.contains("wheel:x:20:alex"));
        // Host gid 44 is the box's "foo": video keeps its own number.
        assert!(gr.contains("video:x:983:alex") && gr.contains("foo:x:44:"));
        assert!(gr.contains("uucp:x:10:"));
        // Nothing to do the second time.
        align_box_gids(&root, &d.join("host-group"));
        assert_eq!(fs::read_to_string(root.join("etc/group")).unwrap(), gr);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn chgrp_follows_moved_groups() {
        // Only the current user's own gid can be set without root: move it to itself's peer.
        let d = std::env::temp_dir().join(format!("fbx-chgrp-{}", std::process::id()));
        fs::create_dir_all(d.join("etc/lact")).unwrap();
        fs::write(d.join("etc/lact/config.yaml"), "x").unwrap();
        let g = fs::metadata(d.join("etc/lact/config.yaml")).unwrap().gid();
        chgrp_tree(&d, &d, &[(g, g)]);
        assert_eq!(fs::metadata(d.join("etc/lact/config.yaml")).unwrap().gid(), g);
        let _ = fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod removal_tests {
    #[test]
    fn sums_entry_finds_the_rootfs_line() {
        let t = "f4c97680b1535420e0af2fb0d50124344af699f7e09e271f28e47735f3e90e14  rootfs.tar.xz\n9e77  rootfs.squashfs\n";
        assert_eq!(sums_entry(t, "rootfs.tar.xz").as_deref(), Some("f4c97680b1535420e0af2fb0d50124344af699f7e09e271f28e47735f3e90e14"));
        assert_eq!(sums_entry(t, "rootfs.squashfs"), None);
        assert_eq!(sums_entry("<html>302</html>", "rootfs.tar.xz"), None);
    }

    use super::*;


    #[test]
    fn removal_names_dependants() {
        let sim = "NOTE: simulation\nRemv steam-launcher [1:1.0.0.81]\nRemv xterm [390-1ubuntu3]\nRemv steam-libs-i386:i386 [1]\n";
        assert_eq!(dependants_removed(sim, "xterm"), vec!["steam-launcher", "steam-libs-i386"]);
        assert!(dependants_removed("Remv xterm [1]\n", "xterm").is_empty());
    }

    #[test]
    fn the_sandbox_replaces_the_distribution_xdg_open() {
        let root = std::env::temp_dir().join(format!("favor-box-xdg-{}", std::process::id()));
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        install_xdg_open_shim(&root);
        assert!(xdg_open_binds(&root).is_empty());
        fs::write(root.join("usr/bin/xdg-open"), "#!/bin/sh\n").unwrap();
        let args = xdg_open_binds(&root);
        assert_eq!(args.len(), 6);
        assert_eq!(args[2], "/usr/local/lib/favoros/xdg-open");
        assert_eq!(args[5], "/usr/bin/xdg-open");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sizes_from_the_package_managers() {
        assert_eq!(package_size("ubuntu", "1:2.4-3\t2000\n"), Some(("1:2.4-3".into(), 2_048_000)));
        assert_eq!(package_size("fedora", "9.1\t5000\n"), Some(("9.1".into(), 5000)));
        let arch = "Name            : vlc\nVersion         : 3.0-1\nInstalled Size  : 1.50 MiB\n";
        assert_eq!(package_size("arch", arch), Some(("3.0-1".into(), 1_572_864)));
        assert_eq!(package_size("ubuntu", ""), None);
    }
}
