//! favor-pkg FILE — installs a .deb / .rpm / Arch package with a FavorOS window instead of a
//! terminal, OR (`favor-pkg --fix-deps FILE [--missing a,b,c]`) resolves missing shared libraries
//! for a Linux program / `.run` installer into `/var/lib/favoros/extra-libs` so it runs natively
//! on the main FavorOS host.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use favor_config::i18n::pick;
use slint::ComponentHandle;

slint::include_modules!();

/// Package name from the file name: `name_ver_arch.deb`, `name-ver-rel.arch.rpm`,
/// `name-ver-rel-arch.pkg.tar.zst`.
fn name_from_file(path: &Path) -> String {
    let n = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    // Drop `count` trailing "-part"s (version, release, arch) when there are enough.
    let strip = |s: &str, count: usize| {
        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() > count { parts[..parts.len() - count].join("-") } else { s.to_string() }
    };
    if let Some(stem) = n.split(".pkg.tar").next().filter(|_| n.contains(".pkg.tar")) {
        return strip(stem, 3);
    }
    if let Some(stem) = n.strip_suffix(".rpm") {
        let no_arch = stem.rsplit_once('.').map(|(a, _)| a).unwrap_or(stem);
        return strip(no_arch, 2);
    }
    if let Some(stem) = n.strip_suffix(".xapk").or_else(|| n.strip_suffix(".apks")).or_else(|| n.strip_suffix(".apk")) {
        return stem.split('_').next().unwrap_or(stem).to_string();
    }
    let stem = n.strip_suffix(".deb").unwrap_or(&n);
    stem.split('_').next().unwrap_or(stem).to_string()
}

/// Human-friendly program title from a Linux executable / `.run` / `.AppImage` filename.
fn program_name_from_file(path: &Path) -> String {
    let n = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    for ext in [".AppImage", ".appimage", ".run", ".RUN", ".sh", ".bin"] {
        if let Some(stem) = n.strip_suffix(ext) {
            return pretty(stem);
        }
    }
    pretty(&n)
}

/// Formats a compact list of missing libraries for the confirmation card.
fn format_missing_summary(libs: &[String]) -> String {
    if libs.is_empty() {
        return String::new();
    }
    const MAX_SHOWN: usize = 4;
    if libs.len() <= MAX_SHOWN {
        libs.join(" · ")
    } else {
        format!(
            "{} (+{})",
            libs[..MAX_SHOWN].join(" · "),
            libs.len() - MAX_SHOWN
        )
    }
}

/// Detects missing host shared libraries via `ldd` when `--missing` wasn't pre-supplied.
fn detect_ldd_missing(path: &Path) -> Vec<String> {
    let Ok(out) = favor_fileops::unpriv::as_session_user(&mut Command::new("ldd")).arg(path).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    let mut missing = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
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

/// Launches a Linux program or `.run` installer after its dependencies have been resolved.
fn launch_resolved_program(path: &Path) {
    let is_run = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("run"));
    let is_appimage = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("appimage"));
    let mut cmd = if is_run && Path::new("/usr/bin/favor-box").exists() {
        if Path::new("/usr/bin/favor-terminal").exists() {
            let mut c = Command::new("favor-terminal");
            c.args(["-e", "favor-box", "run-app"]).arg(path);
            c
        } else {
            let mut c = Command::new("favor-box");
            c.arg("run-app").arg(path);
            c
        }
    } else if Path::new("/usr/bin/favor-box").exists() {
        let mut c = Command::new("favor-box");
        c.arg("as-user").arg("--").arg(path);
        c
    } else {
        Command::new(path)
    };
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    if is_appimage {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
    }
    let _ = cmd.stdin(Stdio::null()).spawn();
}

mod ask;
mod info;
mod pkexec;

use info::{Info, Signature};

/// Where the file came from, and places for what is still being read.
fn show_origin(ui: &PkgWindow, file: &Path, android: bool) {
    let from = favor_fileops::scripts::origin(file);
    let net = matches!(from, favor_fileops::scripts::Origin::Internet(_));
    ui.set_from_label(if net { pick("Откуда", "Downloaded from", "Звідки") } else { pick("Источник", "File source", "Джерело") }.into());
    ui.set_from(favor_fileops::trust::origin_text(&from).into());
    ui.set_author_label(pick("Автор", "Author", "Автор").into());
    ui.set_author("…".into());
    ui.set_signature_label(pick("Подпись", "Signature", "Підпис").into());
    if android {
        ui.set_signature(pick("Проверяется…", "Checking…", "Перевіряється…").into());
    }
}

fn show_info(ui: &PkgWindow, i: &Info, android: bool) {
    if ui.get_phase() != Phase::Confirm {
        return;
    }
    if !i.name.is_empty() {
        ui.set_app_name(if android { i.name.clone() } else { pretty(&i.name) }.into());
    }
    ui.set_version(i.version.as_str().into());
    if !android {
        ui.set_summary(i.summary.as_str().into());
    }
    ui.set_author(
        if i.author.is_empty() {
            pick("Не указан", "Not stated", "Не вказано").to_string()
        } else {
            favor_config::tr!("{0} (указан в пакете)", "{0} (stated in the package)", "{0} (вказано в пакеті)", i.author)
        }
        .into(),
    );
    if !android {
        return;
    }
    let (level, text) = match i.signature {
        Signature::NotChecked => (1, pick("Не проверялась", "Not checked", "Не перевірявся")),
        Signature::None => (
            1,
            pick(
                "Нет. Android не устанавливает пакеты без подписи.",
                "Not signed. Android does not install packages without a signature.",
                "Немає. Android не встановлює пакети без підпису.",
            ),
        ),
        Signature::Damaged => (
            2,
            pick(
                "Повреждена: пакет изменён после подписания, Android его не установит.",
                "Damaged: the package was changed after it was signed, Android will not install it.",
                "Пошкоджений: пакет змінено після підписання, Android його не встановить.",
            ),
        ),
        Signature::Intact => (
            0,
            pick(
                "Целая: пакет не менялся после подписания.",
                "Intact: the package has not changed since it was signed.",
                "Цілий: пакет не змінювався після підписання.",
            ),
        ),
        Signature::AsInstalled => (
            0,
            pick(
                "Целая, та же, что у установленной программы.",
                "Intact, the same as that of the installed program.",
                "Цілий, той самий, що у встановленої програми.",
            ),
        ),
        Signature::NotAsInstalled => (
            2,
            pick(
                "Не та, что у установленной программы. Android откажется её обновить.",
                "Not the one of the installed program. Android will refuse to update it.",
                "Не той, що у встановленої програми. Android відмовиться її оновити.",
            ),
        ),
    };
    ui.set_signature_level(level);
    ui.set_signature(text.into());
}

enum Mode {
    InstallPackage(PathBuf),
    InstallAndroid(PathBuf),
    FixDeps { file: PathBuf, missing: Vec<String> },
}

fn is_android_pkg(path: &Path) -> bool {
    let n = path.to_string_lossy().to_ascii_lowercase();
    n.ends_with(".apk") || n.ends_with(".apks") || n.ends_with(".xapk")
}

fn parse_cli(args: &[String]) -> Result<Mode, String> {
    if args.get(1).map(String::as_str) == Some("--fix-deps") {
        let file = args
            .get(2)
            .map(PathBuf::from)
            .ok_or_else(|| "usage: favor-pkg --fix-deps FILE [--missing a,b,c]".to_string())?;
        let mut missing = Vec::new();
        let mut i = 3;
        while i < args.len() {
            if args[i] == "--missing" {
                i += 1;
                if let Some(csv) = args.get(i) {
                    for part in csv.split(',') {
                        let p = part.trim();
                        if !p.is_empty() && !missing.iter().any(|m| m == p) {
                            missing.push(p.to_string());
                        }
                    }
                }
            }
            i += 1;
        }
        return Ok(Mode::FixDeps { file, missing });
    }
    let file = args
        .get(1)
        .map(PathBuf::from)
        .ok_or_else(|| "usage: favor-pkg FILE | favor-pkg --fix-deps FILE [--missing a,b,c]".to_string())?;
    if is_android_pkg(&file) {
        return Ok(Mode::InstallAndroid(file));
    }
    Ok(Mode::InstallPackage(file))
}

/// "google-chrome-stable" → "Google Chrome Stable" (until the package says better).
fn pretty(name: &str) -> String {
    name.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn origin(path: &Path) -> String {
    let n = path.to_string_lossy().to_lowercase();
    if n.ends_with(".apk") || n.ends_with(".apks") || n.ends_with(".xapk") {
        pick("Приложение Android (.apk)", "Android application (.apk)", "Застосунок Android (.apk)").into()
    } else if n.ends_with(".deb") {
        pick("Пакет .deb (Debian / Ubuntu)", ".deb package (Debian / Ubuntu)", "Пакет .deb (Debian / Ubuntu)").into()
    } else if n.ends_with(".rpm") {
        pick("Пакет .rpm (Fedora / Red Hat)", ".rpm package (Fedora / Red Hat)", "Пакет .rpm (Fedora / Red Hat)").into()
    } else {
        pick("Пакет Arch Linux", "Arch Linux package", "Пакет Arch Linux").into()
    }
}

/// Starts the program of an exported desktop entry (Exec= without field codes).
fn launch_desktop(path: &Path) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let mut inside = false;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            inside = t == "[Desktop Entry]";
            continue;
        }
        if let Some(cmd) = t.strip_prefix("Exec=").filter(|_| inside) {
            // The entry sits in the user's folder: its line is split, never given to a shell,
            // and runs as the user unless it is a FavorOS program (favor-box switches itself).
            let Some((prog, args)) = favor_fileops::apps::expand_exec_standalone(cmd) else { return };
            let mut argv = vec![prog];
            argv.extend(args);
            let argv = favor_fileops::apps::as_user_argv(&argv);
            if let Some((first, rest)) = argv.split_first() {
                let _ = Command::new(first).args(rest).stdin(Stdio::null()).spawn();
            }
            return;
        }
    }
}

/// One `@@KIND\tfields` event from favor-box applied to the window.
fn apply_event(ui: &PkgWindow, line: &str) {
    let Some(rest) = line.strip_prefix("@@") else { return };
    let f: Vec<&str> = rest.split('\t').collect();
    match f[0] {
        "STAGE" => ui.set_stage(f.get(1).copied().unwrap_or("").into()),
        "DETAIL" => ui.set_detail(f.get(1).copied().unwrap_or("").into()),
        "PROGRESS" => {
            if let Some(p) = f.get(1).and_then(|v| v.parse::<f32>().ok()) {
                ui.set_progress(p.max(ui.get_progress()));
            }
        }
        "INFO" => {
            if let Some(n) = f.get(1).filter(|n| !n.is_empty()) {
                ui.set_app_name(pretty(n).into());
            }
            ui.set_version(f.get(2).copied().unwrap_or("").into());
            ui.set_summary(f.get(3).copied().unwrap_or("").into());
        }
        "APP" => {
            // The first program the package put into the menu: its real name and icon.
            if ui.get_open_target().is_empty() {
                if let Some(n) = f.get(1) {
                    ui.set_app_name((*n).into());
                }
                if let Some(icon) = f.get(2).filter(|i| i.starts_with('/')) {
                    if let Ok(img) = slint::Image::load_from_path(Path::new(icon)) {
                        ui.set_app_icon(img);
                    }
                }
                if let Some(d) = f.get(3) {
                    ui.set_open_target((*d).into());
                    ui.set_can_open(true);
                }
            }
        }
        "ERROR" => {
            let msg = f.get(1).copied().unwrap_or("");
            // favor-box writes "<why> Details: <log>" in its own language (see explain_failure).
            let split = [" Подробности: ", " Details: ", " Подробиці: "].iter().find_map(|s| msg.split_once(s));
            if let Some((text, log)) = split {
                ui.set_error(text.into());
                ui.set_log_path(log.trim().into());
            } else {
                ui.set_error(msg.into());
            }
            ui.set_phase(Phase::Failed);
        }
        "DONE" => {
            ui.set_progress(100.0);
            ui.set_phase(Phase::Done);
        }
        _ => {}
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `/usr/bin/pkexec` is this program: administrator rights asked by programs of other systems.
    let argv: Vec<String> = std::env::args().collect();
    if argv.first().and_then(|a| Path::new(a).file_name()).is_some_and(|n| n == "pkexec") {
        std::process::exit(pkexec::run(&argv[1..]));
    }
    if argv.get(1).is_some_and(|a| a == "--ask") {
        return ask::run();
    }
    // Started without rights (from the browser, say): the shell starts it again as the system.
    if favor_config::open_request::handed_over("favor-pkg", &std::env::args().collect::<Vec<_>>()) {
        return Ok(());
    }
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = PkgWindow::new()?;
    favor_ui::init_app("favor-pkg", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);

    let args: Vec<String> = std::env::args().collect();
    let mode = parse_cli(&args)?;

    let (is_fix_deps, is_android, target_file, missing_libs) = match mode {
        Mode::InstallPackage(file) => {
            ui.set_app_name(pretty(&name_from_file(&file)).into());
            ui.set_origin(origin(&file).into());
            (false, false, file, Vec::new())
        }
        Mode::InstallAndroid(file) => {
            ui.set_app_name(pretty(&name_from_file(&file)).into());
            ui.set_origin(origin(&file).into());
            if !Path::new("/usr/bin/favor-droid").exists() {
                ui.set_error(
                    pick(
                        "Программы Android в этой версии FavorOS пока не поддерживаются.",
                        "This version of FavorOS does not run Android apps yet.",
                        "Програми Android у цій версії FavorOS поки не підтримуються.",
                    )
                    .into(),
                );
                ui.set_phase(Phase::Failed);
            }
            (false, true, file, Vec::new())
        }
        Mode::FixDeps { file, mut missing } => {
            if missing.is_empty() {
                missing = detect_ldd_missing(&file);
            }
            let title = program_name_from_file(&file);
            ui.set_app_name(title.into());
            ui.set_custom_title(pick("Решить зависимости", "Resolve dependencies", "Вирішити залежності").into());
            ui.set_custom_action_label(pick("Решить зависимости", "Resolve dependencies", "Вирішити залежності").into());
            ui.set_custom_open_label(pick("Запустить", "Launch", "Запустити").into());
            ui.set_custom_done_title(pick("Зависимости установлены", "Dependencies resolved", "Залежності встановлено").into());
            ui.set_custom_done_subtitle(
                pick(
                    "Библиотеки подключены к системе. Можно запускать программу.",
                    "Libraries are connected to the host system. You can launch the program now.",
                    "Бібліотеки підключено до системи. Можна запускати програму.",
                )
                .into(),
            );
            ui.set_custom_failed_title(
                pick(
                    "Не удалось решить зависимости",
                    "Could not resolve dependencies",
                    "Не вдалося вирішити залежності",
                )
                .into(),
            );
            let summary = if missing.is_empty() {
                pick(
                    "Проверить и подключить недостающие системные библиотеки для запуска в основной системе.",
                    "Check and connect missing system libraries to run natively on the host.",
                    "Перевірити й підключити відсутні системні бібліотеки для запуску в основній системі.",
                )
            } else {
                pick(
                    "Для запуска программы не хватает системных библиотек. FavorOS загрузит и подключит их автоматически.",
                    "Some system libraries are missing to run this program. FavorOS will fetch and connect them automatically.",
                    "Для запуску програми бракує системних бібліотек. FavorOS завантажить і підключить їх автоматично.",
                )
            };
            ui.set_summary(summary.into());
            ui.set_missing_list(format_missing_summary(&missing).into());
            ui.set_open_target(file.to_string_lossy().to_string().into());
            ui.set_can_open(true);
            (true, false, file, missing)
        }
    };

    if !is_fix_deps {
        show_origin(&ui, &target_file, is_android);
        let (weak, file) = (ui.as_weak(), target_file.clone());
        std::thread::spawn(move || {
            let i = info::read(&file);
            let _ = weak.upgrade_in_event_loop(move |ui| show_info(&ui, &i, is_android));
        });
    }

    // Opened through pkexec by a program that waits (an update it downloaded): it gets the
    // result, and the window closes by itself once the program is installed.
    let request = (!is_fix_deps).then(|| pkexec::Request::for_file(&target_file)).flatten().filter(|r| r.waited_for());
    if let Some(r) = &request {
        r.mark("started", "");
    }
    let waited = request.is_some();
    {
        let (weak, file, missing) = (ui.as_weak(), target_file.clone(), missing_libs.clone());
        ui.on_install(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_phase(Phase::Working);
            ui.set_stage(pick("Подготовка…", "Preparing…", "Підготовка…").into());
            let weak = ui.as_weak();
            let file = file.clone();
            let missing = missing.clone();
            std::thread::spawn(move || {
                let mut cmd = if is_android {
                    let mut c = Command::new("favor-droid");
                    c.args(["install", "--gui"]).arg(&file);
                    c
                } else {
                    let mut c = Command::new("favor-box");
                    if is_fix_deps {
                        c.args(["fetch-libs", "--gui", "--target"]).arg(&file);
                        for lib in &missing {
                            c.arg(lib);
                        }
                    } else {
                        c.args(["install", "--gui"]).arg(&file);
                    }
                    c
                };
                let child = cmd
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn();
                let mut child = match child {
                    Ok(c) => c,
                    Err(e) => {
                        let msg = format!("@@ERROR\tfavor-box: {e}");
                        let _ = weak.upgrade_in_event_loop(move |ui| apply_event(&ui, &msg));
                        return;
                    }
                };
                if let Some(out) = child.stdout.take() {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        let w = weak.clone();
                        let _ = w.upgrade_in_event_loop(move |ui| apply_event(&ui, &line));
                    }
                }
                let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if ui.get_phase() == Phase::Working {
                        if code == 0 {
                            apply_event(&ui, "@@DONE\t0");
                            if waited {
                                slint::Timer::single_shot(std::time::Duration::from_millis(1500), || {
                                    let _ = slint::quit_event_loop();
                                });
                            }
                        } else {
                            let msg = format!(
                                "@@ERROR\t{}",
                                if is_fix_deps {
                                    pick(
                                        "Не удалось установить необходимые библиотеки.",
                                        "Could not install the required libraries.",
                                        "Не вдалося встановити необхідні бібліотеки.",
                                    )
                                } else {
                                    pick("Установка не удалась.", "Installation failed.", "Встановлення не вдалося.")
                                }
                            );
                            apply_event(&ui, &msg);
                        }
                    }
                });
            });
        });
    }
    ui.on_cancel(|| {
        let _ = slint::quit_event_loop();
    });
    {
        let weak = ui.as_weak();
        ui.on_open_app(move || {
            if let Some(ui) = weak.upgrade() {
                let target = ui.get_open_target().to_string();
                if is_fix_deps {
                    launch_resolved_program(Path::new(&target));
                } else {
                    launch_desktop(Path::new(&target));
                }
            }
            let _ = slint::quit_event_loop();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_show_log(move || {
            if let Some(ui) = weak.upgrade() {
                let log = ui.get_log_path().to_string();
                if !log.is_empty() {
                    let _ = Command::new("favor-text").arg(log).spawn();
                }
            }
        });
    }
    ui.run()?;
    if let Some(r) = &request {
        r.mark("done", if ui.get_phase() == Phase::Done { "0" } else { "1" });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Offscreen(Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>);
    impl slint::platform::Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            *self.0.borrow_mut() = Some(w.clone());
            Ok(w)
        }
    }

    /// The rows about the package; with FAVOR_SHOTS=<folder> pictures too.
    #[test]
    fn rows_and_pictures() {
        let made = Rc::new(RefCell::new(None));
        slint::platform::set_platform(Box::new(Offscreen(made.clone()))).unwrap();
        let lang = std::env::var("FAVOR_LANG").unwrap_or_else(|_| "ru".into());
        favor_config::i18n::set_lang(&lang);
        let d = tempfile::tempdir().unwrap();
        let info = |signature| Info { name: "Good".into(), version: "1.2".into(), summary: "Does good".into(), author: "Good Maker".into(), signature };
        let all = [
            ("deb", "good_1.2_amd64.deb", Info::default()),
            ("deb-author", "good_1.2_amd64.deb", info(Signature::NotChecked)),
            ("apk", "good.apk", info(Signature::Intact)),
            ("apk-same", "good.apk", info(Signature::AsInstalled)),
            ("apk-other", "good.apk", info(Signature::NotAsInstalled)),
            ("apk-damaged", "good.apk", Info { author: String::new(), ..info(Signature::Damaged) }),
            ("apk-none", "good.apk", Info { author: String::new(), ..info(Signature::None) }),
        ];
        for (name, file, i) in all {
            for (dark, theme) in [(true, "dark"), (false, "light")] {
                for (x, y) in [(540u32, 0u32), (340, 640)] {
                    let ui = PkgWindow::new().unwrap();
                    ui.global::<Theme>().set_dark(dark);
                    ui.global::<Theme>().set_narrow(x < 400);
                    let (file, android) = (d.path().join(file), file.ends_with("apk"));
                    ui.set_origin(origin(&file).into());
                    show_origin(&ui, &file, android);
                    assert_eq!(ui.get_author(), "…");
                    show_info(&ui, &i, android);
                    assert_eq!(ui.get_author().contains("Good Maker"), !i.author.is_empty());
                    assert_eq!(ui.get_signature().is_empty(), !android);
                    assert_eq!(ui.get_signature_level() == 2, matches!(i.signature, Signature::Damaged | Signature::NotAsInstalled));
                    ui.show().unwrap();
                    let w = made.borrow().clone().unwrap();
                    let y = if y == 0 { if android { 560 } else { 500 } } else { y };
                    w.set_size(slint::PhysicalSize::new(x, y));
                    slint::platform::update_timers_and_animations();
                    let mut buf = vec![PremultipliedRgbaColor::default(); (x * y) as usize];
                    for _ in 0..2 {
                        w.request_redraw();
                        w.draw_if_needed(|r| {
                            r.render(&mut buf, x as usize);
                        });
                    }
                    let Some(dir) = std::env::var_os("FAVOR_SHOTS") else { continue };
                    std::fs::create_dir_all(&dir).unwrap();
                    let raw: Vec<u8> = buf.iter().flat_map(|c| [c.red, c.green, c.blue, 255]).collect();
                    image::RgbaImage::from_raw(x, y, raw).unwrap().save(Path::new(&dir).join(format!("{lang}-{name}-{theme}-{x}.png"))).unwrap();
                }
            }
        }
    }

    #[test]
    fn names() {
        assert_eq!(name_from_file(Path::new("/d/google-chrome-stable_131.0-1_amd64.deb")), "google-chrome-stable");
        assert_eq!(pretty("google-chrome-stable"), "Google Chrome Stable");
        assert_eq!(name_from_file(Path::new("yay-bin-12.4.2-1-x86_64.pkg.tar.zst")), "yay-bin");
        assert_eq!(name_from_file(Path::new("code-1.95.3-1731513157.el8.x86_64.rpm")), "code");
        assert_eq!(
            program_name_from_file(Path::new("/home/u/Downloads/DaVinci_Resolve_19.1_Linux.run")),
            "DaVinci Resolve 19.1 Linux"
        );
    }

    #[test]
    fn parses_fix_deps_cli_and_formats_missing() {
        let args: Vec<String> = [
            "favor-pkg",
            "--fix-deps",
            "/home/u/DaVinci_Resolve_19.run",
            "--missing",
            "libapr-1.so.0,libGLU.so.1,libapr-1.so.0",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        match parse_cli(&args).unwrap() {
            Mode::FixDeps { file, missing } => {
                assert_eq!(file, PathBuf::from("/home/u/DaVinci_Resolve_19.run"));
                assert_eq!(missing, vec!["libapr-1.so.0", "libGLU.so.1"]);
            }
            _ => panic!("expected FixDeps mode"),
        }

        let many: Vec<String> = ["a.so.1", "b.so.1", "c.so.1", "d.so.1", "e.so.1", "f.so.1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(format_missing_summary(&many), "a.so.1 · b.so.1 · c.so.1 · d.so.1 (+2)");
    }
}
