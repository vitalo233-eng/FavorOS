//! `favor-droid` — FavorOS native Android container manager, session bridge, and CLI (`tasks/59-android.md`).
//!
//! Commands:
//!   favor-droid start [--user <name>]
//!   favor-droid stop [--user <name>] [--force]
//!   favor-droid freeze [--user <name>]
//!   favor-droid thaw [--user <name>]
//!   favor-droid status [--user <name>] [--json]
//!   favor-droid install [--gui] [--user <name>] <file.apk|.apks|.xapk>
//!   favor-droid uninstall [--user <name>] <package>
//!   favor-droid run [--user <name>] <package> [uri_or_file]
//!   favor-droid open-uri [--user <name>] <uri>
//!   favor-droid list [--user <name>] [--json]
//!   favor-droid sync-desktop [--user <name>]
//!   favor-droid config get [--user <name>] [--json]
//!   favor-droid config set [--user <name>] <key> <value>
//!   favor-droid app-config [--user <name>] <package> <key> <value>
//!   favor-droid device [--user <name>] list | set new|<id> <json> | remove <id>
//!   favor-droid adb <on|off|status> [--user <name>]
//!   favor-droid android-id [--user <name>]
//!   favor-droid google-install [remove] [--file <archive>] [--gui]
//!   favor-droid reset [--user <name>]
//!   favor-droid bridge [--user <name>]
//!   favor-droid adb-proxy <container_ip>

mod access;
mod adb;
mod apk;
mod bridge;
mod cameras;
mod clipboard;
mod config;
mod container;
mod daemon;
mod devices;
mod google;
mod google_play;
mod gpu;
mod media;
mod net;
mod notify;
mod pads;
mod pick;
mod questions;
mod renderer;
mod state;
mod touch;
mod windows;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use favor_config::i18n::pick;

use crate::config::{
    host_arch, CloseBehavior, PermDecision, PermKind,
    SystemAndroidConfig, UserAndroidConfig, UserPaths,
};
use crate::state::{memory_usage_bytes, LifecycleState, RuntimeState};

static GUI_MODE: AtomicBool = AtomicBool::new(false);

fn gui() -> bool {
    GUI_MODE.load(Ordering::Relaxed)
}

fn emit_gui(kind: &str, fields: &[&str]) {
    if gui() {
        let clean: Vec<String> = fields
            .iter()
            .map(|f| f.replace(['\t', '\n', '\r'], " "))
            .collect();
        println!("@@{kind}\t{}", clean.join("\t"));
        let _ = std::io::stdout().flush();
    }
}

fn die(msg: &str) -> ! {
    emit_gui("ERROR", &[msg]);
    eprintln!("favor-droid: {msg}");
    std::process::exit(1);
}

fn extract_flag(args: &mut Vec<String>, flag: &str) -> bool {
    if let Some(pos) = args.iter().position(|a| a == flag) {
        args.remove(pos);
        true
    } else {
        false
    }
}

fn extract_opt(args: &mut Vec<String>, opt: &str) -> Option<String> {
    let pos = args.iter().position(|a| a == opt)?;
    args.remove(pos);
    if pos < args.len() {
        Some(args.remove(pos))
    } else {
        None
    }
}

fn main() {
    favor_config::i18n::init_from_settings();
    // `favor-droid status | head` ends quietly. Not for root: a start must not stop half-way
    // because the one who asked for it went away.
    // SAFETY: plain libc calls before any thread is started.
    unsafe {
        if libc::geteuid() != 0 {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }

    let mut raw_args: Vec<String> = std::env::args().skip(1).collect();
    // What was picked for this launch comes from the shell in the environment; the service gets it as options.
    let picked = [
        (favor_config::gpu::ENV_CHOICE, "--card"),
        (favor_config::devices::ENV_CHOICE, "--device"),
        (favor_config::devices::ENV_CORES, "--cores"),
    ];
    for (name, option) in picked {
        let Some(value) = std::env::var(name).ok().filter(|v| !v.is_empty()) else { continue };
        if raw_args.iter().any(|a| a == "run") && !raw_args.iter().any(|a| a == option) {
            raw_args.extend([option.into(), value]);
        }
    }
    if raw_args.first().is_some_and(|a| a == "run") {
        let argv: Vec<String> = std::iter::once("favor-droid".to_string()).chain(raw_args.iter().cloned()).collect();
        favor_fileops::trust_apps::exec_instead(&argv);
    }
    if let Some(first_cmd) = raw_args.iter().find(|a| !a.starts_with('-')) {
        if daemon::command_needs_root(first_cmd) {
            if let Some(code) = daemon::try_forward_to_daemon(&raw_args) {
                std::process::exit(code);
            }
        }
    }

    let mut args = raw_args;
    if extract_flag(&mut args, "--gui") {
        GUI_MODE.store(true, Ordering::Relaxed);
    }
    let json_out = extract_flag(&mut args, "--json");
    let force = extract_flag(&mut args, "--force");
    let explicit_user = extract_opt(&mut args, "--user");
    let token = extract_opt(&mut args, "--token");
    let card = extract_opt(&mut args, "--card");
    let device = extract_opt(&mut args, "--device");
    let cores = extract_opt(&mut args, "--cores");
    let local_file = extract_opt(&mut args, "--file").map(PathBuf::from);
    let paths = UserPaths::current(explicit_user.as_deref());

    let Some(cmd) = args.first().map(String::as_str) else {
        print_usage();
        std::process::exit(2);
    };

    let _in_use = matches!(cmd, "run" | "open-uri" | "install" | "uninstall" | "app-config").then(|| container::in_use(&paths));
    let res = match cmd {
        "start" => cmd_start(&paths),
        "stop" => container::stop(&paths, force),
        "freeze" => container::freeze(&paths),
        "thaw" => container::thaw(&paths),
        "status" => cmd_status(&paths, json_out),
        "install" => {
            let Some(file) = args.get(1) else {
                die("usage: favor-droid install [--gui] <file.apk|.apks|.xapk>");
            };
            cmd_install(&paths, Path::new(file))
        }
        "check" => {
            let Some(file) = args.get(1) else {
                die("usage: favor-droid check <file.apk|.apks|.xapk>");
            };
            cmd_check(&paths, Path::new(file))
        }
        "uninstall" => {
            let Some(pkg) = args.get(1) else {
                die("usage: favor-droid uninstall <package>");
            };
            cmd_uninstall(&paths, pkg)
        }
        "run" => {
            let Some(pkg) = args.get(1) else {
                die("usage: favor-droid run <package> [uri_or_file]");
            };
            // Picked in the menu of the program: kept for its next starts too.
            if let Some(Err(e)) = device.as_deref().map(|id| devices::choose(&paths, Some(pkg), id)) {
                eprintln!("[favor-droid] {pkg}: {e}");
            }
            if let Some(Err(e)) = cores.as_deref().map(|n| devices::choose_cores(&paths, pkg, n)) {
                eprintln!("[favor-droid] {pkg}: {e}");
            }
            cmd_run(&paths, pkg, args.get(2).map(String::as_str), token.as_deref(), card.as_deref())
        }
        "open-uri" => {
            let Some(uri) = args.get(1) else {
                die("usage: favor-droid open-uri <uri>");
            };
            cmd_open_uri(&paths, uri, token.as_deref())
        }
        "list" => cmd_list(&paths, json_out),
        "about" => {
            let Some(pkg) = args.get(1) else {
                die("usage: favor-droid about <package>");
            };
            cmd_about(&paths, pkg)
        }
        "sync-desktop" => cmd_sync_desktop(&paths),
        "config" => cmd_config(&paths, &args[1..], json_out),
        "app-config" => cmd_app_config(&paths, &args[1..]),
        "device" => devices::command(&paths, &args[1..]),
        "touch" => cmd_touch(&paths, &args[1..]),
        "adb" => cmd_adb(&paths, args.get(1).map(String::as_str).unwrap_or("status")),
        "android-id" => cmd_android_id(&paths, json_out),
        "google-install" => cmd_google_install(&paths, args.get(1).map(String::as_str), local_file.as_deref()),
        "reset" => cmd_reset(&paths),
        "daemon" => daemon::run_daemon(),
        "_init-pivot" => {
            let Some(rootfs) = args.get(1) else {
                die("missing rootfs");
            };
            let init_bin = args.get(2).map(String::as_str).unwrap_or("/system/bin/init");
            let cg_dir = args.get(3).map(PathBuf::from);
            container::exec_pivot_init(Path::new(rootfs), init_bin, cg_dir.as_deref())
        }
        "bridge" => bridge::run_bridge(paths.clone()),
        "adb-proxy" => {
            let Some(ip) = args.get(1) else {
                die("usage: favor-droid adb-proxy <container_ip>");
            };
            adb::run_proxy_loop(ip)
        }
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(())
        }
        other => Err(format!("unknown command: {other}")),
    };

    if let Err(e) = res {
        die(&e);
    }
}

fn print_usage() {
    println!("favor-droid — FavorOS native Android subsystem");
    println!("USAGE: favor-droid <COMMAND> [OPTIONS]");
    println!("  start | stop [--force] | freeze | thaw | status [--json]");
    println!("  install [--gui] <file.apk|.apks|.xapk> | check <file> | uninstall <package>");
    println!("  run <package> [uri] | open-uri <uri> | list [--json] | sync-desktop");
    println!("  config get|set | app-config <pkg> <key> <val> | adb on|off|status");
    println!("  android-id | google-install [remove] | reset");
}

fn cmd_start(paths: &UserPaths) -> Result<(), String> {
    container::ensure_running(paths)?;
    Ok(())
}

fn cmd_status(paths: &UserPaths, json_out: bool) -> Result<(), String> {
    let rt = RuntimeState::load(paths);
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    let scfg = SystemAndroidConfig::load(&paths.system_config);
    let image_version = paths.image_version();
    let mem = memory_usage_bytes(&paths.user, rt.init_pid);
    let gstatus = google::status(paths);

    let bg_apps: Vec<serde_json::Value> = ucfg
        .background_apps()
        .into_iter()
        .map(|(pkg, cfg)| {
            serde_json::json!({
                "package": pkg,
                "name": if cfg.name.is_empty() { pkg } else { cfg.name.as_str() },
                "icon": cfg.icon_path,
            })
        })
        .collect();

    if json_out {
        let payload = serde_json::json!({
            "user": paths.user,
            "arch": paths.arch,
            "state": rt.state.as_str(),
            "init_pid": rt.init_pid,
            "memory_bytes": mem,
            "images_installed": paths.has_images(),
            "image_version": image_version,
            "image_id": if image_version.is_empty() { String::new() } else { config::android_image_id(&image_version, &paths.arch) },
            "image_size_bytes": paths.images_size_bytes(),
            "data_size_bytes": paths.data_size_bytes(),
            "close_behavior": ucfg.close_behavior,
            "effective_close_behavior": ucfg.effective_close_behavior(),
            "close_behavior_locked": ucfg.close_behavior_locked(),
            "background_apps": bg_apps,
            "adb_enabled": ucfg.adb_enabled,
            "adb_address": if ucfg.adb_enabled { "127.0.0.1:5555" } else { "" },
            "gpu": ucfg.gpu,
            "card": ucfg.card,
            // Those of the Android that runs; empty while it is off.
            "cards": rt.cards.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            "shared_folders": ucfg.shared_folders,
            "video_driver": rt.video_driver,
            "gapps_variant": scfg.gapps_variant,
            "google_installed": google_play::play_installed(paths),
            "google_download": google_play::download_size(),
            "restart_needed": restart_needed(paths, &rt),
            "google_registered": gstatus.registered,
            "android_id": gstatus.android_id,
            "register_url": gstatus.register_url,
            "active_windows": rt.active_windows,
            "apps_count": ucfg.apps.len(),
            "binderfs_supported": container::kernel_supports_binderfs(),
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else {
        println!("State:          {}", rt.state.as_str());
        println!("User:           {} (arch: {})", paths.user, host_arch());
        println!(
            "Image:          {} ({:.1} MiB)",
            if image_version.is_empty() { "not installed" } else { &image_version },
            paths.images_size_bytes() as f64 / (1024.0 * 1024.0)
        );
        println!(
            "User data:      {:.1} MiB",
            paths.data_size_bytes() as f64 / (1024.0 * 1024.0)
        );
        if mem > 0 {
            println!("Memory RSS:     {:.1} MiB", mem as f64 / (1024.0 * 1024.0));
        }
        println!("Close policy:   {:?}{}", ucfg.effective_close_behavior(), if ucfg.close_behavior_locked() { " (locked by background apps)" } else { "" });
        println!("ADB (127.0.0.1): {}", if ucfg.adb_enabled { "on (127.0.0.1:5555)" } else { "off" });
    }
    Ok(())
}

/// What the install window shows before anything is installed, as JSON.
fn cmd_check(paths: &UserPaths, file: &Path) -> Result<(), String> {
    use favor_authenticode::android::Verdict;
    let meta = apk::inspect_package(access::open_user_file(paths, file)?, file)?;
    let verdict = apk::signature_of(access::open_user_file(paths, file)?, file)?;
    let (signature, author) = match &verdict {
        Verdict::Unsigned => ("none", ""),
        Verdict::Broken => ("damaged", ""),
        Verdict::Unknown => ("unknown", ""),
        Verdict::Signed(s) => ("intact", s.name.as_str()),
    };
    let installed = match &verdict {
        Verdict::Signed(s) => apk::installed_signer(&paths.data_dir, &meta.package).map(|old| if s.may_update(&old) { "same" } else { "other" }),
        _ => None,
    };
    let out = serde_json::json!({
        "label": meta.label, "version": meta.version_name, "package": meta.package,
        "author": author, "signature": signature, "installed": installed,
    });
    println!("{out}");
    Ok(())
}

fn cmd_install(paths: &UserPaths, file: &Path) -> Result<(), String> {
    if !file.is_file() {
        return Err(format!("file not found: {}", file.display()));
    }
    emit_gui(
        "STAGE",
        &[pick(
            "Чтение пакета Android…",
            "Inspecting Android package…",
            "Читання пакета Android…",
        )],
    );
    emit_gui("PROGRESS", &["10"]);

    let meta = apk::inspect_package(access::open_user_file(paths, file)?, file)?;
    if !meta.package.is_empty() {
        access::check_package(&meta.package)?;
    }
    emit_gui(
        "INFO",
        &[
            &meta.label,
            &meta.version_name,
            if meta.package.is_empty() {
                "Android"
            } else {
                &meta.package
            },
        ],
    );

    emit_gui(
        "STAGE",
        &[pick(
            "Запуск среды Android…",
            "Starting Android environment…",
            "Запуск середовища Android…",
        )],
    );
    emit_gui("PROGRESS", &["30"]);
    container::ensure_running(paths)?;

    emit_gui(
        "STAGE",
        &[pick(
            "Установка приложения…",
            "Installing application…",
            "Встановлення застосунку…",
        )],
    );
    emit_gui("PROGRESS", &["55"]);

    // Android gets every package through a pipe. Its `/data` is never written from here: a link
    // left there by Android would lead the root service anywhere in the system.
    let staging = paths.user_dir.join("private/staging");
    let _ = fs::remove_dir_all(&staging);
    let installed = install_packages(paths, file, &staging);
    let _ = fs::remove_dir_all(&staging);
    installed?;

    emit_gui("PROGRESS", &["85"]);
    emit_gui(
        "STAGE",
        &[pick(
            "Добавление значка в меню «Пуск»…",
            "Adding app to the menu…",
            "Додавання значка до меню «Пуск»…",
        )],
    );

    let pkg = if meta.package.is_empty() {
        "unknown.android.app".to_string()
    } else {
        meta.package.clone()
    };
    let (desktop_path, icon_path) = apk::export_desktop_entry(
        paths,
        &pkg,
        &meta.label,
        meta.icon_bytes.as_deref(),
        &meta.icon_ext,
    )?;

    let lock = UserAndroidConfig::lock(&paths.user_config);
    let mut ucfg = UserAndroidConfig::load(&paths.user_config);
    let app_cfg = ucfg.apps.entry(pkg.clone()).or_default();
    app_cfg.name = meta.label.clone();
    app_cfg.version = meta.version_name.clone();
    if let Some(ref ip) = icon_path {
        app_cfg.icon_path = ip.to_string_lossy().into_owned();
    }
    ucfg.save(&paths.user_config)?;
    drop(lock);

    emit_gui(
        "APP",
        &[
            &meta.label,
            icon_path
                .as_deref()
                .map(|p| p.to_string_lossy())
                .unwrap_or_default()
                .as_ref(),
            &desktop_path.to_string_lossy(),
        ],
    );
    emit_gui("PROGRESS", &["100"]);
    emit_gui("DONE", &["0"]);
    Ok(())
}

fn install_packages(paths: &UserPaths, file: &Path, staging: &Path) -> Result<(), String> {
    let (apks, obbs) = apk::unpack_bundle(access::open_user_file(paths, file)?, file, staging)?;
    let open = |p: &Path| -> Result<(fs::File, String), String> {
        let f = if p == file {
            access::open_user_file(paths, p)?
        } else {
            fs::File::open(p).map_err(|e| format!("open {}: {e}", p.display()))?
        };
        let size = f.metadata().map_err(|e| e.to_string())?.len().to_string();
        Ok((f, size))
    };
    if let [one] = apks.as_slice() {
        let (f, size) = open(one)?;
        container::exec_with_input(
            paths,
            &["/system/bin/cmd", "package", "install", "-r", "-S", &size],
            f,
        )?;
    } else {
        // Multi-APK session (`cmd package install-create` / `install-write` / `install-commit`).
        let created = container::exec_in_container(
            paths,
            &["/system/bin/cmd", "package", "install-create", "-r"],
        )?;
        let session = created
            .split('[')
            .nth(1)
            .and_then(|s| s.split(']').next())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| format!("unexpected pm install-create output: {created}"))?
            .to_string();
        for (i, split) in apks.iter().enumerate() {
            let (f, size) = open(split)?;
            container::exec_with_input(
                paths,
                &[
                    "/system/bin/cmd",
                    "package",
                    "install-write",
                    "-S",
                    &size,
                    &session,
                    &format!("split_{i}.apk"),
                    "-",
                ],
                f,
            )?;
        }
        container::exec_in_container(
            paths,
            &["/system/bin/cmd", "package", "install-commit", &session],
        )?;
    }

    // Game data of `.xapk` bundles: `Android/obb/<package>/<file>.obb`.
    for (rel, unpacked) in obbs {
        let parts: Vec<&str> = rel.split('/').collect();
        let ["Android", "obb", package, name] = parts[..] else { continue };
        if !access::valid_package(package) || name.starts_with('.') {
            continue;
        }
        let dir = format!("/data/media/0/Android/obb/{package}");
        container::exec_in_container(paths, &["/system/bin/mkdir", "-p", &dir])?;
        container::write_in_container(paths, &format!("{dir}/{name}"), open(&unpacked)?.0)?;
        container::exec_in_container(
            paths,
            &["/system/bin/chown", "-R", "media_rw:media_rw", &dir],
        )?;
    }
    Ok(())
}

fn cmd_uninstall(paths: &UserPaths, package: &str) -> Result<(), String> {
    access::check_package(package)?;
    if package == google::PLAY_STORE {
        return Err(pick(
            "Google Play удаляется в Настройках → Среды программ → Android.",
            "Google Play is removed in Settings → Program environments → Android.",
            "Google Play видаляється в Налаштуваннях → Середовища програм → Android.",
        )
        .into());
    }
    // Only Android itself can remove it; without this the program would be back at the next start.
    cmd_start(paths)?;
    let answer = container::exec_in_container(
        paths,
        &["/system/bin/cmd", "package", "uninstall", "--user", "0", package],
    );
    // Already gone inside: what is left of it here goes too.
    let known = container::exec_in_container(paths, &["/system/bin/cmd", "package", "list", "packages", package])?;
    if known.lines().any(|l| l.trim() == format!("package:{package}")) {
        return Err(answer.err().unwrap_or_else(|| format!("Android did not remove {package}")));
    }
    forget_app(paths, package)
}

/// What is left of a removed program on this side: its place in the menu and its settings.
fn forget_app(paths: &UserPaths, package: &str) -> Result<(), String> {
    apk::remove_desktop_entry(paths, package);
    touch::forget(paths, package);
    let _lock = UserAndroidConfig::lock(&paths.user_config);
    let mut ucfg = UserAndroidConfig::load(&paths.user_config);
    ucfg.apps.remove(package);
    ucfg.save(&paths.user_config)?;
    Ok(())
}

fn cmd_run(paths: &UserPaths, package: &str, arg: Option<&str>, token: Option<&str>, card: Option<&str>) -> Result<(), String> {
    access::check_package(package)?;
    let opened = cmd_start(paths).and_then(|()| {
        gpu::before_start(paths, package, card);
        devices::before_start(paths, package);
        let uri = arg.map(|a| map_host_arg_to_android_uri(paths, a));
        windows::open(paths, Some(package), uri.as_deref(), token)
    });
    if opened.is_err() {
        say_not_opened(paths, package);
    }
    opened
}

/// The menu shows no output of what it starts: without this a click just does nothing.
fn say_not_opened(paths: &UserPaths, package: &str) {
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    let name = ucfg.apps.get(package).map(|a| a.name.as_str()).filter(|n| !n.is_empty()).unwrap_or(package);
    let list = container::exec_in_container(paths, &["/system/bin/cmd", "package", "list", "packages", package]);
    let text = if list.is_ok_and(|l| !lists_package(&l, package)) {
        pick(
            "Этой программы больше нет в Android. Установите её заново.",
            "This program is no longer in Android. Install it again.",
            "Цієї програми більше немає в Android. Установіть її знову.",
        )
    } else {
        pick(
            "Не удалось открыть эту программу.",
            "That program could not be opened.",
            "Не вдалося відкрити цю програму.",
        )
    };
    notify::tell(paths, name, text);
}

/// Whether the answer of `cmd package list packages` has exactly this one.
fn lists_package(list: &str, package: &str) -> bool {
    list.lines().any(|l| l.trim().strip_prefix("package:") == Some(package))
}

fn cmd_open_uri(paths: &UserPaths, uri: &str, token: Option<&str>) -> Result<(), String> {
    cmd_start(paths)?;
    let mapped = map_host_arg_to_android_uri(paths, uri);
    windows::open(paths, None, Some(&mapped), token)
}

fn map_host_arg_to_android_uri(paths: &UserPaths, arg: &str) -> String {
    if arg.starts_with("market://")
        || arg.starts_with("intent://")
        || arg.starts_with("http://")
        || arg.starts_with("https://")
    {
        return arg.to_string();
    }
    // A document: only one the user may read, by its real place.
    let Ok(real) = access::as_user(paths, || fs::canonicalize(arg)) else {
        return arg.to_string();
    };
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    for (android_name, host_dir) in container::resolve_shared_folders(paths, &ucfg.shared_folders) {
        let host_dir = access::as_user(paths, || fs::canonicalize(&host_dir)).unwrap_or(host_dir);
        if let Ok(rel) = real.strip_prefix(&host_dir) {
            return format!("file:///sdcard/{android_name}/{}", rel.display());
        }
    }
    // Any other document goes to Android as a copy.
    if let (Some(name), Ok(f)) = (real.file_name(), access::open_user_file(paths, &real)) {
        let dir = "/data/local/tmp/shared-open";
        let dst = format!("{dir}/{}", name.to_string_lossy());
        let _ = container::exec_in_container(paths, &["/system/bin/mkdir", "-p", dir]);
        if container::write_in_container(paths, &dst, f).is_ok() {
            let _ = container::exec_in_container(paths, &["/system/bin/chmod", "0644", &dst]);
            return format!("file://{dst}");
        }
    }
    arg.to_string()
}

fn cmd_list(paths: &UserPaths, json_out: bool) -> Result<(), String> {
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    if json_out {
        let list: Vec<serde_json::Value> = ucfg
            .apps
            .iter()
            .map(|(pkg, cfg)| {
                serde_json::json!({
                    "package": pkg,
                    "name": if cfg.name.is_empty() { pkg } else { cfg.name.as_str() },
                    "version": cfg.version,
                    "version_code": cfg.version_code,
                    "icon": cfg.icon_path,
                    "background": cfg.background,
                    "permissions": {
                        "camera": cfg.permissions.camera.as_str(),
                        "microphone": cfg.permissions.microphone.as_str(),
                        "location": cfg.permissions.location.as_str(),
                    },
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&list).unwrap());
    } else {
        for (pkg, cfg) in &ucfg.apps {
            println!(
                "{:<36}  {:<24}  bg={}",
                pkg,
                if cfg.name.is_empty() { pkg } else { &cfg.name },
                if cfg.background { "on" } else { "off" }
            );
        }
    }
    Ok(())
}

/// Size, version and permissions of a program for its page in Settings. Android is not started for it.
fn cmd_about(paths: &UserPaths, package: &str) -> Result<(), String> {
    access::check_package(package)?;
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    let app = ucfg.apps.get(package);
    let running = RuntimeState::load(paths).state == LifecycleState::Running;
    let granted = running
        .then(|| container::exec_in_container(paths, &["/system/bin/dumpsys", "package", package]).ok())
        .flatten()
        .map(|t| granted_groups(&t));
    // Without Android only the answers given on this side are known: "nothing granted" would be a guess.
    let permissions = granted.or_else(|| {
        let p = &app?.permissions;
        let have: Vec<&str> = [("camera", &p.camera), ("microphone", &p.microphone), ("location", &p.location)]
            .into_iter()
            .filter(|(_, d)| d.as_str() == "allow")
            .map(|(n, _)| n)
            .collect();
        (!have.is_empty()).then_some(have)
    });
    let answer = serde_json::json!({
        "size": program_size(&paths.data_dir, package),
        "version": app.map(|a| a.version.as_str()).unwrap_or(""),
        "permissions": permissions,
    });
    println!("{answer}");
    Ok(())
}

/// The program with its data, as `StorageStats` counts them.
fn program_size(data: &Path, package: &str) -> u64 {
    let of = |p: &Path| fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    // `/data/app/~~x/PACKAGE-y`
    let mut left: Vec<PathBuf> = of(&data.join("app"))
        .iter()
        .flat_map(|d| of(d))
        .filter(|d| d.file_name().and_then(|n| n.to_str()).and_then(|n| n.split_once('-')).is_some_and(|(n, _)| n == package))
        .collect();
    left.extend(["data", "user_de/0", "media/0/Android/data", "media/0/Android/obb"].map(|d| data.join(d).join(package)));
    let mut sum = 0;
    while let Some(p) = left.pop() {
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        sum += std::os::unix::fs::MetadataExt::blocks(&m) * 512;
        if m.is_dir() {
            left.extend(of(&p));
        }
    }
    sum
}

/// Groups of permissions a person gave, from `dumpsys package`.
fn granted_groups(dump: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for l in dump.lines().skip_while(|l| l.trim() != "runtime permissions:") {
        let Some((name, rest)) = l.trim().strip_prefix("android.permission.").and_then(|l| l.split_once(": ")) else { continue };
        if !rest.starts_with("granted=true") {
            continue;
        }
        let group = match name {
            "CAMERA" => "camera",
            "RECORD_AUDIO" => "microphone",
            "ACCESS_FINE_LOCATION" | "ACCESS_COARSE_LOCATION" | "ACCESS_BACKGROUND_LOCATION" => "location",
            "READ_CONTACTS" | "WRITE_CONTACTS" | "GET_ACCOUNTS" => "contacts",
            "READ_CALENDAR" | "WRITE_CALENDAR" => "calendar",
            "READ_PHONE_STATE" | "READ_PHONE_NUMBERS" | "CALL_PHONE" | "ANSWER_PHONE_CALLS" | "READ_CALL_LOG" | "WRITE_CALL_LOG" => "phone",
            "SEND_SMS" | "RECEIVE_SMS" | "READ_SMS" => "sms",
            "READ_EXTERNAL_STORAGE" | "WRITE_EXTERNAL_STORAGE" => "files",
            "READ_MEDIA_IMAGES" | "READ_MEDIA_VIDEO" | "READ_MEDIA_VISUAL_USER_SELECTED" => "photos",
            "READ_MEDIA_AUDIO" => "music",
            "BLUETOOTH_SCAN" | "BLUETOOTH_CONNECT" | "BLUETOOTH_ADVERTISE" | "NEARBY_WIFI_DEVICES" => "nearby",
            _ => continue,
        };
        if !out.contains(&group) {
            out.push(group);
        }
    }
    out
}

#[cfg(test)]
mod about_tests {
    #[test]
    fn groups_a_person_gave() {
        let dump = "    install permissions:\n      android.permission.CAMERA: granted=true\n    User 0:\n      runtime permissions:\n        android.permission.RECORD_AUDIO: granted=true, flags=[ USER_SET ]\n        android.permission.CAMERA: granted=false\n        android.permission.READ_CALL_LOG: granted=true\n        android.permission.CALL_PHONE: granted=true\n";
        assert_eq!(super::granted_groups(dump), ["microphone", "phone"]);
    }

    #[test]
    fn a_program_is_measured_with_its_data() {
        let d = std::env::temp_dir().join(format!("favor-about-{}", std::process::id()));
        for (p, n) in [("app/~~a==/org.x.y-b==", 200_000), ("app/~~c==/org.x.yy-d==", 900_000), ("data/org.x.y", 100_000)] {
            std::fs::create_dir_all(d.join(p)).unwrap();
            std::fs::write(d.join(p).join("f"), vec![1u8; n]).unwrap();
        }
        let size = super::program_size(&d, "org.x.y");
        assert!((300_000..400_000).contains(&size), "{size}");
        std::fs::remove_dir_all(&d).unwrap();
    }
}

fn cmd_sync_desktop(paths: &UserPaths) -> Result<(), String> {
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    for (pkg, cfg) in &ucfg.apps {
        let name = if cfg.name.is_empty() { pkg } else { &cfg.name };
        let icon_bytes = (!cfg.icon_path.is_empty())
            .then(|| access::as_user(paths, || fs::read(&cfg.icon_path).ok()))
            .flatten();
        let _ = apk::export_desktop_entry(paths, pkg, name, icon_bytes.as_deref(), "png");
    }
    Ok(())
}

fn cmd_config(paths: &UserPaths, args: &[String], json_out: bool) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("get");
    let lock = UserAndroidConfig::lock(&paths.user_config);
    let mut ucfg = UserAndroidConfig::load(&paths.user_config);
    match sub {
        "get" => {
            if json_out {
                println!("{}", serde_json::to_string_pretty(&ucfg).unwrap());
            } else {
                println!("{}", toml::to_string_pretty(&ucfg).unwrap());
            }
            Ok(())
        }
        "set" => {
            let key = args.get(1).map(String::as_str).ok_or("missing key")?;
            let val = args.get(2).map(String::as_str).ok_or("missing value")?;
            match key {
                "close_behavior" => {
                    if ucfg.close_behavior_locked() {
                        return Err("close_behavior is locked while background Android apps are enabled".into());
                    }
                    ucfg.close_behavior = match val {
                        "stop" => CloseBehavior::Stop,
                        "background" | "freeze" => CloseBehavior::Background,
                        _ => return Err(format!("invalid close_behavior: {val}")),
                    };
                }
                "adb" | "adb_enabled" => {
                    drop(lock);
                    return cmd_adb(paths, if val == "true" || val == "1" || val == "on" { "on" } else { "off" });
                }
                "google_registered" => {
                    ucfg.google_registered = val == "true" || val == "1" || val == "yes";
                }
                "gpu" => ucfg.gpu = parse_bool(val),
                "card" => {
                    ucfg.card = if val == "auto" { String::new() } else { val.to_string() };
                    ucfg.save(&paths.user_config)?;
                    drop(lock);
                    gpu::refresh(paths);
                    return Ok(());
                }
                "game_device" => {
                    drop(lock);
                    return devices::choose(paths, None, val);
                }
                "shared_downloads" => ucfg.shared_folders.downloads = parse_bool(val),
                "shared_documents" => ucfg.shared_folders.documents = parse_bool(val),
                "shared_pictures" => ucfg.shared_folders.pictures = parse_bool(val),
                "shared_music" => ucfg.shared_folders.music = parse_bool(val),
                "shared_videos" => ucfg.shared_folders.videos = parse_bool(val),
                _ => return Err(format!("unknown config key: {key}")),
            }
            ucfg.save(&paths.user_config)
        }
        other => Err(format!("unknown config subcommand: {other}")),
    }
}

fn cmd_app_config(paths: &UserPaths, args: &[String]) -> Result<(), String> {
    let pkg = args.first().ok_or("usage: favor-droid app-config <pkg> <key> <value>")?;
    access::check_package(pkg)?;
    let key = args.get(1).map(String::as_str).ok_or("missing key")?;
    let val = args.get(2).map(String::as_str).ok_or("missing value")?;

    if key == "device" {
        return devices::choose(paths, Some(pkg), val);
    }
    if key == "cores" {
        return devices::choose_cores(paths, pkg, val);
    }
    let lock = UserAndroidConfig::lock(&paths.user_config);
    let mut ucfg = UserAndroidConfig::load(&paths.user_config);
    let app = ucfg.apps.entry(pkg.clone()).or_default();
    match key {
        "background" => app.background = parse_bool(val),
        "camera" | "microphone" | "location" => {
            let kind = PermKind::parse(key).unwrap();
            let dec = PermDecision::parse(val).ok_or_else(|| format!("invalid permission value: {val}"))?;
            app.permissions.set(kind, dec);
            app.permissions_pending = true;
            ucfg.save(&paths.user_config)?;
            drop(lock);
            return apply_permissions(paths);
        }
        _ => return Err(format!("unknown app-config key: {key}")),
    }
    ucfg.save(&paths.user_config)
}

/// Tells Android the permissions set in Settings; while it is off they wait for its start.
pub fn apply_permissions(paths: &UserPaths) -> Result<(), String> {
    if state::RuntimeState::load(paths).state != state::LifecycleState::Running {
        return Ok(());
    }
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    for (package, app) in ucfg.apps.iter().filter(|(_, a)| a.permissions_pending) {
        for kind in [PermKind::Camera, PermKind::Microphone, PermKind::Location] {
            let decision = app.permissions.get(kind);
            if decision == PermDecision::None {
                continue;
            }
            let extras = [("package", Some(package.as_str())), ("kind", Some(kind.as_str())), ("decision", Some(decision.as_str()))];
            if let Err(e) = windows::call(paths, "permission", &extras) {
                // Taking a permission away ends the program, and Android may be stopping after it.
                eprintln!("[favor-droid] waits for the next start: {e}");
                return Ok(());
            }
        }
        // Android has answered meanwhile what it made of it.
        let _lock = UserAndroidConfig::lock(&paths.user_config);
        let mut now = UserAndroidConfig::load(&paths.user_config);
        if let Some(a) = now.apps.get_mut(package) {
            a.permissions_pending = false;
            now.save(&paths.user_config)?;
        }
    }
    Ok(())
}

/// Keys as fingers in a game: `touch get <package>`, `touch set <package> <layout as JSON>`.
fn cmd_touch(paths: &UserPaths, args: &[String]) -> Result<(), String> {
    let [what, package, rest @ ..] = args else { return Err("usage: favor-droid touch get|set <package> [layout]".into()) };
    access::check_package(package)?;
    match (what.as_str(), rest) {
        ("get", []) => {
            println!("{}", serde_json::to_string(&touch::load(paths, package)).map_err(|e| e.to_string())?);
            Ok(())
        }
        ("set", [json]) => {
            let layout = serde_json::from_str(json).map_err(|e| format!("layout: {e}"))?;
            touch::save(paths, package, layout)
        }
        _ => Err("usage: favor-droid touch get|set <package> [layout]".into()),
    }
}

fn cmd_adb(paths: &UserPaths, action: &str) -> Result<(), String> {
    let lock = UserAndroidConfig::lock(&paths.user_config);
    let mut ucfg = UserAndroidConfig::load(&paths.user_config);
    match action {
        "on" => {
            // Only the user's own key opens Android: other users of the PC reach 127.0.0.1 too.
            let key = adb::user_key(paths)?;
            ucfg.adb_enabled = true;
            ucfg.save(&paths.user_config)?;
            drop(lock);
            let mut rt = RuntimeState::load(paths);
            if rt.state == LifecycleState::Running {
                adb::authorize(paths, &key)?;
                let _ = container::exec_in_container(
                    paths,
                    &["/system/bin/setprop", "persist.favor.adb.enabled", "1"],
                );
                let _ = container::exec_in_container(
                    paths,
                    &["/system/bin/setprop", "service.adb.tcp.port", "5555"],
                );
                if rt.adb_proxy_pid.is_none() && !rt.container_ip.is_empty() {
                    if let Ok(pid) = adb::start_proxy(paths, &rt.container_ip) {
                        rt.adb_proxy_pid = Some(pid);
                        let _ = rt.save(paths);
                    }
                }
            }
            println!("127.0.0.1:5555");
            Ok(())
        }
        "off" => {
            ucfg.adb_enabled = false;
            ucfg.save(&paths.user_config)?;
            drop(lock);
            let mut rt = RuntimeState::load(paths);
            if let Some(pid) = rt.adb_proxy_pid.take() {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
                let _ = rt.save(paths);
            }
            if rt.state == LifecycleState::Running {
                let _ = container::exec_in_container(
                    paths,
                    &["/system/bin/setprop", "persist.favor.adb.enabled", "0"],
                );
            }
            Ok(())
        }
        "status" => {
            println!("{}", if ucfg.adb_enabled { "on (127.0.0.1:5555)" } else { "off" });
            Ok(())
        }
        other => Err(format!("unknown adb action: {other}")),
    }
}

fn cmd_android_id(paths: &UserPaths, json_out: bool) -> Result<(), String> {
    let st = google::status(paths);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "android_id": st.android_id,
                "registered": st.registered,
                "register_url": st.register_url,
                "variant": st.variant,
            }))
            .unwrap()
        );
    } else if let Some(id) = st.android_id {
        println!("{id}");
    } else {
        return Err("android_id not generated yet (start Android once first)".into());
    }
    Ok(())
}

/// Google Play with its services: a layer over our Android.
fn cmd_google_install(paths: &UserPaths, what: Option<&str>, local: Option<&Path>) -> Result<(), String> {
    match what {
        None | Some("install") => {
            google_play::install(paths, local, |k, v| emit_gui(k, &[v]))?;
            add_play_to_menu(paths);
        }
        Some("remove") => {
            google_play::remove_play(paths)?;
            forget_app(paths, google::PLAY_STORE)?;
        }
        Some(other) => return Err(format!("google-install: {other}")),
    }
    emit_gui("DONE", &["0"]);
    Ok(())
}

/// Android names its programs itself once it starts, but nothing would start it before the store is
/// in the menu.
fn add_play_to_menu(paths: &UserPaths) {
    if UserAndroidConfig::load(&paths.user_config).apps.contains_key(google::PLAY_STORE) {
        return;
    }
    let apk = google_play::play_apk(paths);
    let meta = fs::File::open(&apk).ok().and_then(|f| apk::inspect_package(f, &apk).ok());
    let (icon, ext) = meta.map(|m| (m.icon_bytes, m.icon_ext)).unwrap_or_default();
    if let Err(e) = apk::export_desktop_entry(paths, google::PLAY_STORE, "Google Play", icon.as_deref(), &ext) {
        eprintln!("[favor-droid] Google Play in the menu: {e}");
    }
}

/// Whether the Android that runs now lacks something installed since, or has something removed.
fn restart_needed(paths: &UserPaths, rt: &RuntimeState) -> bool {
    matches!(rt.state, LifecycleState::Running | LifecycleState::Frozen) && rt.google_play != google_play::play_installed(paths)
}

fn cmd_reset(paths: &UserPaths) -> Result<(), String> {
    let _ = container::stop(paths, true);
    if paths.data_dir.exists() {
        // Does not follow links, whatever Android left there.
        favor_config::away::remove(&paths.data_dir)
            .map_err(|e| format!("remove {}: {e}", paths.data_dir.display()))?;
    }
    apk::remove_all_desktop_entries(paths);
    let _ = fs::remove_dir_all(touch::kept(paths));
    let _ = fs::remove_file(paths.user_dir.join("android_id"));
    let default_cfg = UserAndroidConfig::default();
    default_cfg.save(&paths.user_config)?;
    Ok(())
}

fn parse_bool(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_known_by_its_whole_name() {
        let list = "package:org.app.pro\npackage:org.app\n";
        assert!(lists_package(list, "org.app") && lists_package(list, "org.app.pro"));
        assert!(!lists_package("package:org.app.pro\n", "org.app") && !lists_package("", "org.app"));
    }
}
