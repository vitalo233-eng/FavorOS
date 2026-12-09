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
//! Host commands (symlinks): apt, apt-get, dpkg, dnf, yum, rpm, pacman, yay, paru.

mod export;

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
    Distro { id: "ubuntu", title: "Ubuntu", lxc: "ubuntu", releases: &["resolute", "questing", "noble"] },
    Distro { id: "debian", title: "Debian", lxc: "debian", releases: &["trixie", "bookworm"] },
    Distro { id: "fedora", title: "Fedora", lxc: "fedora", releases: &[] },
    Distro { id: "arch", title: "Arch Linux", lxc: "archlinux", releases: &["current"] },
];

fn distro(id: &str) -> Option<&'static Distro> {
    let id = match id {
        "archlinux" => "arch",
        o => o,
    };
    DISTROS.iter().find(|d| d.id == id)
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

/// Clears the case-insensitive flag (ext4 casefold) on a new empty directory: a Linux root
/// file system needs exact names.
fn clear_casefold(dir: &Path) {
    const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
    const FS_IOC_SETFLAGS: libc::c_ulong = 0x4008_6602;
    const FS_CASEFOLD_FL: libc::c_long = 0x4000_0000;
    let Ok(f) = fs::File::open(dir) else { return };
    use std::os::unix::io::AsRawFd;
    let mut flags: libc::c_long = 0;
    // SAFETY: ioctl on an open directory with a valid pointer.
    unsafe {
        if libc::ioctl(f.as_raw_fd(), FS_IOC_GETFLAGS, &mut flags) == 0 && flags & FS_CASEFOLD_FL != 0 {
            flags &= !FS_CASEFOLD_FL;
            libc::ioctl(f.as_raw_fd(), FS_IOC_SETFLAGS, &flags);
        }
    }
}

fn sh(cmd: &mut Command) -> ExitStatus {
    cmd.status().unwrap_or_else(|e| die(&format!("{:?}: {e}", cmd.get_program())))
}

/// HTTPS download with certificate checks (curl); busybox wget does not verify TLS, so it
/// is not used for root file systems.
fn fetch(url: &str, out: Option<&Path>) -> std::io::Result<std::process::Output> {
    let mut c = Command::new("curl");
    c.args(["-fL", "--proto", "=https", "--tlsv1.2", "--retry", "3"]);
    match out {
        Some(p) => {
            c.arg("--progress-bar").arg("-o").arg(p).stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }
        None => {
            c.arg("-sS");
        }
    }
    c.arg(url).output()
}

/// Download with a progress range [from, to] reported to the installer window.
fn download_with_progress(url: &str, out: &Path, from: f64, to: f64) -> bool {
    // Size from the headers of the final redirect target.
    let total: u64 = Command::new("curl")
        .args(["-sIL", "--proto", "=https", "--tlsv1.2", url])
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
        .args(["-fsSL", "--proto", "=https", "--tlsv1.2", "--retry", "3", "-o"])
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

/// Picks the image path from the LXC index.
fn image_path(d: &Distro) -> Result<String, String> {
    let out = fetch(&format!("{LXC}/meta/1.0/index-system"), None).map_err(|e| format!("curl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if text.is_empty() {
        return Err(pick("нет доступа к images.linuxcontainers.org — проверьте интернет", "cannot reach images.linuxcontainers.org: check your internet connection", "немає доступу до images.linuxcontainers.org — перевірте інтернет").into());
    }
    let rows: Vec<Vec<&str>> = text
        .lines()
        .map(|l| l.split(';').collect::<Vec<_>>())
        .filter(|f| f.len() >= 6 && f[0] == d.lxc && f[2] == "amd64" && f[3] == "default")
        .collect();
    let pick = if d.releases.is_empty() {
        rows.iter().filter(|f| f[1].parse::<u32>().is_ok()).max_by_key(|f| f[1].parse::<u32>().unwrap_or(0))
    } else {
        d.releases.iter().find_map(|r| rows.iter().find(|f| f[1] == *r))
    };
    pick.map(|f| f[5].to_string()).ok_or_else(|| tr!("в каталоге нет образа {}", "no {} image in the catalog", "у каталозі немає образу {}", d.title))
}

fn create(b: &str) {
    let d = distro(b).unwrap_or_else(|| die(&tr!("неизвестный дистрибутив «{0}» (есть: ubuntu, debian, fedora, arch)", "unknown distribution \"{0}\" (available: ubuntu, debian, fedora, arch)", "невідомий дистрибутив «{0}» (є: ubuntu, debian, fedora, arch)", b)));
    if exists(b) {
        say(&tr!("Контейнер {} уже есть", "The {} container already exists", "Контейнер {} уже є", d.title));
        return;
    }
    let dir = boxes_dir().join(b);
    let _ = fs::create_dir_all(boxes_dir());
    clear_casefold(&boxes_dir());
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("rootfs")).unwrap_or_else(|e| die(&format!("{}: {e}", dir.display())));
    // Until setup finishes the box does not count as existing (an interrupted download
    // starts over next time instead of leaving a broken box).
    let _ = fs::write(dir.join(".partial"), "");
    clear_casefold(&dir);
    clear_casefold(&dir.join("rootfs"));
    say(&tr!("Загрузка компонентов {}…", "Downloading {} components…", "Завантаження компонентів {}…", d.title));
    let path = image_path(d).unwrap_or_else(|e| die(&e));
    let tarball = dir.join("rootfs.tar.xz");
    let url = format!("{LXC}{path}rootfs.tar.xz");
    let ok = if gui() { download_with_progress(&url, &tarball, 2.0, 30.0) } else { fetch(&url, Some(&tarball)).is_ok_and(|o| o.status.success()) };
    if !ok {
        let _ = fs::remove_dir_all(&dir);
        die(pick("не удалось загрузить компоненты — проверьте подключение к интернету", "could not download the components: check your internet connection", "не вдалося завантажити компоненти — перевірте підключення до інтернету"));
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
    match d.id {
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
            let _ = fs::write(root.join("etc/pacman.d/mirrorlist"), ARCH_MIRRORS);
            say(pick("Подготавливаю ключи pacman…", "Preparing pacman keys…", "Готую ключі pacman…"));
            let _ = run_in(d.id, &["sh", "-c", "pacman-key --init && pacman-key --populate archlinux && pacman -Sy --noconfirm"], false);
        }
        _ => {}
    }
}

fn set_exec(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
}

fn host_home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/root".into())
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
    /// Supplementary groups for devices: video (GPU), audio, input, render.
    groups: Vec<u32>,
}

fn session_user() -> Option<SessionUser> {
    let (name, uid, gid, home) = favor_config::session_account()?;
    let gr = fs::read_to_string("/etc/group").unwrap_or_default();
    let mut groups = vec![gid];
    for l in gr.lines() {
        let g: Vec<&str> = l.split(':').collect();
        let member = g.get(3).is_some_and(|m| m.split(',').any(|x| x == name));
        if member || matches!(g.first(), Some(&"video" | &"audio" | &"input" | &"render")) {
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
        ("PULSE_SERVER".to_string(), "unix:/run/user/0/pulse/native".to_string()),
        ("PIPEWIRE_REMOTE".to_string(), "/run/user/0/pipewire-0".to_string()),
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
    // ensure_wayland_link): what toolkits and Flatpak's sandbox expect.
    v.push(("WAYLAND_DISPLAY".to_string(), "wayland-0".to_string()));
    v.extend(wayland_first_env());
    v
}

/// Native Wayland first for toolkits that do not pick it on their own, with X11 as the fallback
/// (Qt builds without the Wayland plugin, old Electron). GTK and Qt 6 choose Wayland already.
pub fn wayland_first_env() -> Vec<(String, String)> {
    [
        ("QT_QPA_PLATFORM", "wayland;xcb"),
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

/// `/run/user/<uid>/wayland-0` → the compositor socket (as root, before dropping privileges).
fn ensure_wayland_link(u: &SessionUser) {
    let wl = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "favor-0".into());
    let target = if wl.starts_with('/') {
        wl
    } else {
        format!("{}/{wl}", std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into()))
    };
    let link = PathBuf::from(format!("/run/user/{}/wayland-0", u.uid));
    if fs::read_link(&link).ok().as_deref() != Some(Path::new(&target)) {
        let _ = fs::create_dir_all(link.parent().unwrap_or(Path::new("/run/user")));
        let _ = fs::remove_file(&link);
        let _ = std::os::unix::fs::symlink(&target, &link);
        let _ = std::os::unix::fs::lchown(&link, Some(u.uid), Some(u.gid));
    }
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

/// `favor-box as-user -- program args…`: runs a host program as the desktop user.
fn as_user(argv: &[&str]) -> ! {
    let mut c = Command::new(argv[0]);
    c.args(&argv[1..]);
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        match session_user() {
            Some(u) => {
                ensure_wayland_link(&u);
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

/// The session user inside a box: same uid/gid and home as on the host.
fn ensure_box_user(b: &str, u: &SessionUser) {
    let root = root_of(b);
    let pw_path = root.join("etc/passwd");
    let pw = fs::read_to_string(&pw_path).unwrap_or_default();
    let line_for_uid = pw.lines().find(|l| l.split(':').nth(2) == Some(&u.uid.to_string()));
    let want = format!("{}:x:{}:{}:FavorOS User:{}:/bin/bash", u.name, u.uid, u.gid, u.home);
    match line_for_uid {
        Some(l) if l == want => {}
        Some(l) => {
            // The image's own uid-1000 account (e.g. "ubuntu") becomes ours.
            let _ = fs::write(&pw_path, pw.replace(l, &want));
        }
        None => {
            let _ = fs::write(&pw_path, format!("{}\n{want}\n", pw.trim_end()));
        }
    }
    let gr_path = root.join("etc/group");
    let gr = fs::read_to_string(&gr_path).unwrap_or_default();
    if !gr.lines().any(|l| l.split(':').nth(2) == Some(&u.gid.to_string())) {
        let _ = fs::write(&gr_path, format!("{}\n{}:x:{}:\n", gr.trim_end(), u.name, u.gid));
    }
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
    let mut ids = user.map(|spec| box_user(b, spec).map(|(u, g, h)| (u, g, h, vec![g])).unwrap_or_else(|| die(&tr!("пользователь «{0}» не найден в контейнере {1}", "user \"{0}\" not found in container {1}", "користувача «{0}» не знайдено в контейнері {1}", spec, b))));
    if let Some(su) = session {
        ensure_box_user(b, su);
        ensure_wayland_link(su);
        ids = Some((su.uid, su.gid, su.home.clone(), su.groups.clone()));
    }
    let root = root_of(b);
    let home = session.map(|s| s.home.clone()).unwrap_or_else(host_home);
    let mut binds: Vec<(String, bool)> = vec![];
    for p in ["/dev", "/proc", "/sys", "/tmp", "/run/user", "/run/dbus", "/media", "/mnt"] {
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
    let root_c = CString::new(root.to_string_lossy().as_bytes()).unwrap_or_default();
    let cwd = cwd.map(PathBuf::from).unwrap_or_else(|| {
        std::env::current_dir()
            .ok()
            .filter(|d| d.starts_with(&home) || d.starts_with("/tmp"))
            .unwrap_or_else(|| PathBuf::from("/"))
    });
    let cwd_c = CString::new(cwd.to_string_lossy().as_bytes()).unwrap_or_default();
    let slash = CString::new("/").unwrap_or_default();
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
            libc::mount(std::ptr::null(), slash.as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null());
            // The box root becomes a mount point of its own: tools that look at mountinfo
            // (pacman's disk-space check, df) see "/" inside the box.
            if libc::mount(root_c.as_ptr(), root_c.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REC, std::ptr::null()) != 0 {
                return Err(std::io::Error::last_os_error());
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
    let log = fs::read_to_string(log_file()).unwrap_or_default().to_lowercase();
    let has = |p: &[&str]| p.iter().any(|x| log.contains(x));
    let why = if has(&["no space left", "not enough free disk space", "you don't have enough free space"]) {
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
    };
    tr!("{1} Подробности: {}", "{1} Details: {}", "{1} Подробиці: {}", log_file().display(), why)
}

/// Full output of package tools while the installer window shows progress.
fn log_file() -> PathBuf {
    PathBuf::from(format!("/tmp/favor-install-{}.log", std::process::id()))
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
    let current: Vec<String> = wanted_units(&root_of(b)).into_iter().filter(|n| !base.contains(n)).collect();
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

fn sync_box(b: &str, quiet: bool) {
    let Some(d) = distro(b) else { return };
    if !exists(b) {
        return;
    }
    start_package_services(b);
    let _ = d;
    let added = export::sync(b, &root_of(b), &export::apps_dir());
    // Console programs as host commands (`apt install mc`, then just `mc`), run as the user.
    export::sync_bins(b, &root_of(b), &boxes_dir().join(b), &export::bin_dir());
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        if let Some(su) = session_user() {
            ensure_box_user(b, &su);
        }
        // Mount points for exported commands run as the user (favor-box exec).
        for p in ["home", "media", "mnt", "var/lib/favoros/drive_c"] {
            let _ = fs::create_dir_all(root_of(b).join(p));
        }
    }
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
    let b = if b == "ubuntu" && !exists("ubuntu") && exists("debian") { "debian" } else { b };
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
    if b == "ubuntu" || b == "debian" {
        sync_host_apt(b);
    }
    let mut argv: Vec<String> = vec![];
    if cmd == "yay" || cmd == "paru" {
        ensure_yay();
        argv.extend(["sudo", "-H", "-u", "builder", "yay"].map(String::from));
    } else {
        argv.push(cmd.to_string());
    }
    argv.extend(args.iter().cloned());
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let code = run_in(b, &refs, false);
    sync_box(b, false);
    if is_removal(cmd, args) {
        drop_box_if_unused(b);
    }
    code
}

/// AUR: a `builder` user with password-less sudo and yay (from yay-bin) in the Arch box.
/// Box tweaks added after a box was created (older favor-box): applied again, idempotent.
/// Several Arch mirrors (the image ships one; when it is slow every install fails).
const ARCH_MIRRORS: &str = "# FavorOS: geo-routed mirror first, pacman falls back to the next one.\n\
Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch\n\
Server = https://mirror.rackspace.com/archlinux/$repo/os/$arch\n\
Server = https://mirrors.edge.kernel.org/archlinux/$repo/os/$arch\n\
Server = https://mirror.leaseweb.net/archlinux/$repo/os/$arch\n\
Server = https://mirrors.kernel.org/archlinux/$repo/os/$arch\n";

fn refresh_setup(b: &str) {
    if b == "arch" {
        let ml = root_of(b).join("etc/pacman.d/mirrorlist");
        if !fs::read_to_string(&ml).unwrap_or_default().contains("# FavorOS") {
            let _ = fs::write(&ml, ARCH_MIRRORS);
        }
        let conf = root_of(b).join("etc/pacman.conf");
        if let Ok(t) = fs::read_to_string(&conf) {
            if !t.lines().any(|l| l.trim() == "DisableSandbox") {
                let _ = fs::write(&conf, t.replacen("[options]", "[options]\nDisableSandbox", 1));
            }
        }
    }
}

fn ensure_yay() {
    if root_of("arch").join("usr/bin/yay").exists() {
        return;
    }
    say(pick("Готовлю сборку пакетов AUR (base-devel, git, yay)…", "Preparing AUR package builds (base-devel, git, yay)…", "Готую збирання пакетів AUR (base-devel, git, yay)…"));
    let script = "set -e\n\
        pacman -S --needed --noconfirm base-devel git sudo\n\
        id builder >/dev/null 2>&1 || useradd -m builder\n\
        echo 'builder ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/builder\n\
        rm -rf /tmp/yay-bin-build\n\
        sudo -H -u builder git clone https://aur.archlinux.org/yay-bin.git /tmp/yay-bin-build\n\
        cd /tmp/yay-bin-build && sudo -H -u builder makepkg -si --noconfirm\n\
        rm -rf /tmp/yay-bin-build\n";
    if run_in("arch", &["sh", "-c", script], false) != 0 {
        die(pick("не удалось подготовить yay", "could not set up yay", "не вдалося підготувати yay"));
    }    // yay and its build tools belong to the box, not to the user.
    write_baseline_pkgs("arch");
}

/// Installs a package file into the matching box (dependencies from the distro's repositories).
/// Package name, version and summary read from the package file inside its box.
fn package_info(b: &str, staged_in_box: &str, kind: &str) -> Option<(String, String, String)> {
    let script = match kind {
        "deb" => format!("dpkg-deb -f '{staged_in_box}' Package Version Description"),
        "rpm" => format!("rpm -qp --qf 'Package: %{{NAME}}\\nVersion: %{{VERSION}}\\nDescription: %{{SUMMARY}}\\n' '{staged_in_box}'"),
        _ => format!("pacman -Qip '{staged_in_box}' | sed -e 's/^Name *:/Package:/' -e 's/^Version *:/Version:/' -e 's/^Description *:/Description:/'"),
    };
    let out = enter_cmd(b, &["sh", "-c", &script]).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string())).unwrap_or_default();
    let name = get("Package:");
    (!name.is_empty()).then(|| (name, get("Version:"), get("Description:")))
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
    progress(1.0);
    ensure(b, true);
    if kind == "deb" {
        sync_host_apt(b);
    }
    let _lock = lock_box(b);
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
        let deps = enter_cmd(b, &["sh", "-c", &format!("dpkg-deb -f '{in_box}' Pre-Depends Depends Recommends")])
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
    ensure(b, true);
    refresh_setup(b);
    let _lock = lock_box(b);
    let argv: Vec<String> = match (b, source, remove) {
        ("arch", _, true) => vec!["pacman".into(), "-Rns".into(), "--noconfirm".into(), pkg.into()],
        ("arch", "aur", false) => {
            say(pick("Подготовка…", "Preparing…", "Підготовка…"));
            ensure_yay();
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
    let code = run_tracked(b, &refs, 42.0, 97.0);
    sync_box(b, false);
    if remove {
        drop_box_if_unused(b);
    }
    if code == 0 {
        progress(100.0);
        event("DONE", &["0"]);
    } else {
        event("ERROR", &[&explain_failure()]);
    }
    code
}

/// Package names installed in a box (for the Store's "Installed" marks).
fn installed(b: &str) -> i32 {
    if !exists(b) {
        return 0;
    }
    let argv: &[&str] = match b {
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
    let script = match b {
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

/// Records the box's own packages (its base system and FavorOS's setup) right after setup.
fn write_baseline_pkgs(b: &str) {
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
    if !exists(b) {
        return;
    }
    let Ok(base) = fs::read_to_string(boxes_dir().join(b).join(".baseline-pkgs")) else { return };
    let base: std::collections::BTreeSet<&str> = base.lines().collect();
    let Some(now) = user_packages(b) else { return };
    if now.iter().any(|p| !base.contains(p.as_str())) {
        return;
    }
    // Anything still running inside it (its root is the box)?
    let root = fs::canonicalize(root_of(b)).unwrap_or_else(|_| root_of(b));
    let busy = fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
        e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit())
            && fs::read_link(e.path().join("root")).is_ok_and(|r| r == root)
    });
    if busy {
        return;
    }
    export::remove_all(b, &export::apps_dir());
    export::sync_bins(b, Path::new("/nonexistent"), Path::new("/nonexistent"), &export::bin_dir());
    let _ = fs::remove_dir_all(boxes_dir().join(b));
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

fn remove_app(b: &str, stem: &str) -> i32 {
    if !exists(b) {
        return 1;
    }
    let file = format!("/usr/share/applications/{stem}.desktop");
    let owner: &[&str] = match b {
        "arch" => &["pacman", "-Qqo"],
        "fedora" => &["rpm", "-qf", "--qf", "%{NAME}\\n"],
        _ => &["dpkg", "-S"],
    };
    let mut argv: Vec<&str> = owner.to_vec();
    argv.push(&file);
    let Ok(out) = enter_cmd(b, &argv).stderr(Stdio::null()).output() else { return 1 };
    let text = String::from_utf8_lossy(&out.stdout);
    // dpkg -S prints "pkg: /path", the others just the name.
    let Some(pkg) = text.lines().next().map(|l| l.split(':').next().unwrap_or(l).trim().to_string()).filter(|p| !p.is_empty()) else {
        return 1;
    };
    let remove: Vec<&str> = match b {
        "arch" => vec!["pacman", "-Rns", "--noconfirm", &pkg],
        "fedora" => vec!["dnf", "remove", "-y", &pkg],
        _ => vec!["apt-get", "remove", "-y", &pkg],
    };
    let code = run_in(b, &remove, false);
    sync_box(b, true);
    drop_box_if_unused(b);
    code
}

/// Starts the program a package installed (its exported menu entry).
fn launch(b: &str, pkg: &str) -> i32 {
    let list: &[&str] = match b {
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
    let clean: String = {
        let mut out = String::new();
        let mut it = cmd.chars();
        while let Some(c) = it.next() {
            if c == '%' {
                if it.next() == Some('%') {
                    out.push('%');
                }
            } else {
                out.push(c);
            }
        }
        out
    };
    let e = Command::new("sh").arg("-c").arg(format!("exec {clean}")).exec();
    die(&format!("{e}"))
}

fn list() -> i32 {
    println!("{:<8} {:<12} {:<10} {}", "BOX", "DISTRO", "SIZE", "STATUS");
    for d in DISTROS {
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
        println!("{:<8} {:<12} {:<10} {st}", d.id, d.title, size);
    }
    0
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
            let root = root_of(b);
            if !root.join("etc/os-release").exists() {
                die(&tr!("контейнера «{0}» нет", "no container \"{0}\"", "контейнера «{0}» немає", b));
            }
            let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string());
            // SAFETY: getuid is always safe.
            if unsafe { libc::getuid() } == 0 {
                let e = enter_cmd_full(b, &cmd, None, cwd.as_deref(), None).exec();
                die(&format!("{}: {e}", cmd[0]))
            }
            let mut c = Command::new("/usr/bin/bwrap");
            c.arg("--bind").arg(&root).arg("/");
            c.args(["--dev-bind", "/dev", "/dev", "--proc", "/proc", "--ro-bind", "/sys", "/sys"]);
            c.args(["--bind", "/tmp", "/tmp", "--bind", "/run", "/run"]);
            // Mount points must exist inside the box (sync_box creates them as root).
            for p in ["/home", "/media", "/mnt", "/var/lib/favoros/drive_c"] {
                if Path::new(p).exists() && root.join(&p[1..]).is_dir() {
                    c.args(["--bind", p, p]);
                }
            }
            for f in ["/etc/resolv.conf", "/etc/hosts"] {
                if Path::new(f).exists() {
                    c.args(["--ro-bind", f, f]);
                }
            }
            let dir = cwd.filter(|d| Path::new(d).is_dir()).or_else(|| std::env::var("HOME").ok()).unwrap_or_else(|| "/".into());
            c.args(["--chdir", &dir, "--die-with-parent", "--"]).args(&cmd);
            let e = c.exec();
            die(&format!("{}: {e}", cmd[0]))
        }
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
            if !root_of(b).join("etc/os-release").exists() {
                die(&tr!("контейнера «{0}» нет", "no container \"{0}\"", "контейнера «{0}» немає", b));
            }
            // SAFETY: getuid is always safe.
            let su = if session && unsafe { libc::getuid() } == 0 { session_user() } else { None };
            let e = enter_cmd_full(b, &cmd, user, cwd, su.as_ref()).exec();
            die(&format!("{}: {e}", cmd[0]))
        }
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
            as_user(&cmd)
        }
        Some("installed") => installed(rest.get(1).map(String::as_str).unwrap_or("arch")),
        Some("launch") => match (rest.get(1), rest.get(2)) {
            (Some(b), Some(p)) => launch(b, p),
            _ => die(pick("favor-box launch <box> <пакет>", "favor-box launch <box> <package>", "favor-box launch <box> <пакет>")),
        },
        Some("remove-app") => match (rest.get(1), rest.get(2)) {
            (Some(b), Some(stem)) => remove_app(b, stem),
            _ => die("favor-box remove-app <box> <desktop-stem>"),
        },
        Some("sync") => {
            for d in DISTROS {
                sync_box(d.id, false);
            }
            0
        }
        Some("rm") | Some("remove") => {
            for b in &rest[1..] {
                if distro(b).is_some() {
                    export::remove_all(b, &export::apps_dir());
                    let _ = fs::remove_dir_all(boxes_dir().join(b));
                    export::sync_bins(b, Path::new("/nonexistent"), Path::new("/nonexistent"), &export::bin_dir());
                    say(&tr!("Контейнер {0} удалён", "Container {0} removed", "Контейнер {0} видалено", b));
                }
            }
            0
        }
        Some(pm_cmd @ ("apt" | "apt-get" | "dnf" | "pacman" | "yay")) => pm(pm_cmd, &rest[1..]),
        Some(o) => {
            eprintln!("{}", tr!("favor-box: неизвестная команда «{0}»\n  list | create <box> | enter <box> | run <box> -- cmd | install <файл> | sync | rm <box>", "favor-box: unknown command \"{0}\"\n  list | create <box> | enter <box> | run <box> -- cmd | install <file> | sync | rm <box>", "favor-box: невідома команда «{0}»\n  list | create <box> | enter <box> | run <box> -- cmd | install <файл> | sync | rm <box>", o));
            1
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines() {
        assert_eq!(parse_progress("dlstatus:libx:50.0:Retrieving file 3 of 9"), Some((20.0, "Retrieving file 3 of 9".into())));
        assert_eq!(parse_progress("pmstatus:gimp:50:Installing gimp"), Some((70.0, "Installing gimp".into())));
        assert_eq!(parse_progress("  ( 3/12) installing gimp").map(|p| p.0), Some(25.0));
        assert_eq!(parse_progress("[2/4] Installing x").map(|p| p.0), Some(50.0));
        assert_eq!(parse_progress("Reading package lists..."), None);
    }
}
