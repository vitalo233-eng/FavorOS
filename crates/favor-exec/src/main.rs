use clap::{Parser, Subcommand};
use favor_config::{i18n::pick, tr};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use favor_compat::CompatDb;
use favor_exec::planner::{
    build_execution_plan, diagnose_failure, find_runtime_binary, KernelCapabilities,
};
use favor_pe::builder::PeBuilder;
use favor_pe::PeInfo;
use favor_nt::{RegHive, RegValue, FavorNtClient};
use favor_sysroot::WinSysroot;
use favor_volumed::{discover_drives, sync_drives};

#[derive(Parser)]
#[command(
    name = "favor-win",
    version,
    about = "FavorOS — системный оркестратор запуска Windows-приложений на ядре Linux"
)]
struct Cli {
    /// Корневой каталог FavorOS (по умолчанию $FAVOR_ROOT или ~/.local/share/favoros)
    #[arg(long, global = true)]
    root: Option<PathBuf>,

    /// Имя пользователя Windows внутри C:\Users
    #[arg(long, global = true, default_value = "User")]
    user: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Инициализирует единый системный диск C:\ (без префиксов Wine и без утечки Z:\)
    Init,
    /// Показывает обнаруженные диски в формате Windows (C:, D:, E:, ...)
    Drives {
        /// Синхронизировать найденные диски в dosdevices/
        #[arg(long)]
        sync: bool,
    },
    /// Показывает приложения из меню «Пуск» и Рабочего стола
    Apps,
    /// Экспортирует ярлыки меню «Пуск» Windows в меню приложений FavorOS (~/.local/share/applications)
    SyncMenu,
    /// Анализирует PE-файл (.exe/.dll) и показывает автоподобранный профиль совместимости
    Inspect {
        /// Путь к .exe или .dll
        file: PathBuf,
        /// Извлечь встроенную иконку из .rsrc в указанный .ico файл
        #[arg(long)]
        extract_icon: Option<PathBuf>,
        /// Извлечь лучшую встроенную иконку из .rsrc в указанный .png файл
        #[arg(long)]
        extract_png: Option<PathBuf>,
    },
    /// Прозрачно запускает .exe / .msi / .bat / .lnk (используется ядром через binfmt)
    Run {
        /// Только показать план запуска без реального исполнения
        #[arg(long)]
        dry_run: bool,
        /// Запуск при входе в систему, а не человеком: без вопроса о скачанном файле
        #[arg(long, hide = true)]
        autostart: bool,
        /// Целевой файл (Windows-путь C:\... или Linux-путь)
        target: String,
        /// Аргументы приложения
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Вопрос о первом запуске программы (внутренняя команда): ответ в коде завершения
    #[command(hide = true)]
    AskFirstStart {
        #[arg(long)]
        fd: i32,
        #[arg(long)]
        path: PathBuf,
        #[arg(long)]
        from: String,
        #[arg(long)]
        system: String,
        #[arg(long, default_value = "", allow_hyphen_values = true)]
        runs: String,
        #[arg(long, default_value = "no")]
        admin: String,
    },
    /// Говорит, кто заблокировал программу (внутренняя команда)
    #[command(hide = true)]
    Blocked {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Запускает команду, если её программа не заблокирована (внутренняя команда)
    #[command(hide = true)]
    Start {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Можно ли запустить файл: вопрос слоя Windows (внутренняя команда)
    #[command(hide = true)]
    MayRun { file: PathBuf },
    /// Можно ли запустить программу: вопрос xdg-open и flatpak (внутренняя команда)
    #[command(hide = true)]
    MayStart {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Открывает программу Linux или ярлык после вопроса о первом запуске (внутренняя команда)
    #[command(hide = true)]
    OpenFile {
        #[arg(long, default_value = "")]
        choice: String,
        path: PathBuf,
    },
    /// Окно о программе (внутренняя команда): ответ в коде завершения
    #[command(hide = true)]
    Notice {
        #[arg(long)]
        data: String,
    },
    /// Отменить установку Windows-программы: без параметров показывает записанные установки
    UndoInstall {
        /// Номер записи или ключ программы в списке установленных
        #[arg(default_value = "")]
        key: String,
        /// Файл или ярлык программы
        #[arg(long, default_value = "")]
        target: String,
        /// Без вопроса убрать то, что осталось после собственного удаления программы
        #[arg(long)]
        leftovers: bool,
    },
    /// Записывает, что добавил установщик (внутренняя команда)
    #[command(hide = true)]
    WatchInstall {
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: String,
    },
    /// Пункты Windows-программ в меню файлов: list — спросить расширения оболочки, run — выполнить (внутренняя команда)
    #[command(hide = true)]
    ShellMenu {
        /// list | run
        action: String,
        /// Пустое место открытой папки, а не сами файлы
        #[arg(long)]
        background: bool,
        #[arg(long, default_value = "", allow_hyphen_values = true)]
        id: String,
        #[arg(last = true)]
        paths: Vec<PathBuf>,
    },
    /// Настройки совместимости одной Windows-программы: без флагов открывает окно
    Compat {
        /// Программа (.exe или ярлык .lnk; Windows-путь или Linux-путь)
        target: String,
        /// Версия Windows: win11, win10, win81, win7, winxp; auto — подбирать автоматически
        #[arg(long)]
        windows_version: Option<String>,
        /// Графика: dxvk, wined3d; auto — подбирать автоматически
        #[arg(long)]
        graphics: Option<String>,
        /// Драйвер экрана: x11, wayland; auto — подбирать автоматически
        #[arg(long)]
        display_driver: Option<String>,
        /// Параметры запуска одной строкой
        #[arg(long, allow_hyphen_values = true)]
        args: Option<String>,
        /// Сбросить все настройки программы
        #[arg(long)]
        reset: bool,
        /// Показать текущие настройки
        #[arg(long)]
        show: bool,
    },
    /// Проверяет готовность ядра Linux (ntsync, KVM, Vulkan/DRI, binfmt, casefold, runtime)
    Doctor,
    /// Готовит слой Windows заранее и без окон (после входа в систему)
    Prepare,
    /// Безопасно восстанавливает реестр и системные библиотеки Windows без удаления программ и файлов
    Repair,
    /// Завершает все запущенные Windows-процессы (wineserver -k)
    KillAll,
    /// Устанавливает Windows-драйвер (.inf) в хранилище драйверов FavorOS (с подтверждением)
    InstallInf {
        /// Путь к .inf-файлу
        file: String,
    },
    /// Устанавливает пакет Windows (.msix, .appx, .msixbundle, .appxbundle или URL) в WindowsApps
    InstallAppx {
        /// Локальный путь (Windows или Linux) или http(s):// URL пакета
        source: String,
    },
    /// Удаляет установленный MSIX/AppX-пакет по FullName или FamilyName
    RemoveAppx {
        /// Полное или семейное имя пакета
        package: String,
    },
    /// Выводит список установленных MSIX/AppX-пакетов в WindowsApps
    ListAppx,
    /// Запускает установленное приложение Xbox (XboxPcAppFT + XboxPcAppCE + xodus-service)
    LaunchXbox,
    /// Вход Microsoft поверх окна Xbox: ждёт, пока приложение покажет окно (служебная)
    #[command(hide = true)]
    XboxSignInWhenShown,
    /// Значок игры: квадратный логотип со скруглёнными углами (PNG → PNG)
    GameIcon { src: PathBuf, dst: PathBuf },
    /// Игра из приложения Xbox: запустить (run), закрыть (stop) или удалить (uninstall)
    XboxGame {
        /// run | stop | uninstall
        action: String,
        /// Store ID игры
        id: String,
    },
    /// Мосты устройств Windows-драйверов: COM-порты (/dev/ttyFavorN) и принтеры (CUPS)
    #[command(alias = "serial-bridge")]
    DeviceBridge,
    /// Данные Windows-драйвера принтера (stdin) в USB-принтер: ID = vvvv:pppp[:serial]
    UsbPrint { id: String },
    /// Печать страниц (PNG) через Windows-драйвер принтера (бэкенд CUPS favor-windows)
    PrintPages { printer: String, title: String, copies: u32, pages: Vec<String> },
    /// Checks and stages FavorOS OTA updates (delta server + GitHub Releases fallback)
    Update {
        /// Download and stage the RootFS image for atomic update on reboot
        #[arg(long)]
        apply: bool,
    },
    /// Splits a SquashFS image into FastCDC content-addressed chunks and writes a chunk index JSON
    ChunkImage {
        /// Input SquashFS image path
        #[arg(long)]
        input: PathBuf,
        /// Output store directory (writes chunks/<ab>/<sha>.chunk and index/<version>.json)
        #[arg(long)]
        out: PathBuf,
        /// Release version string (e.g. 0.6.27)
        #[arg(long)]
        version: String,
        /// Mark the input SquashFS as compressed (default: uncompressed)
        #[arg(long)]
        compressed: bool,
    },
    /// Тестирует ядерный драйвер /dev/favor_nt (Реестр NT, Named Pipes, mmap-телеметрия)
    NtCheck,
    /// Генерирует валидный тестовый PE-бинарник (.exe) для проверки пайплайна
    GenTestExe {
        /// Куда сохранить .exe
        output: PathBuf,
        /// Профиль генерации: dx11, dx12, dotnet
        #[arg(long, default_value = "dx11")]
        kind: String,
    },
}

/// A path to a Windows program rather than a subcommand.
fn is_direct_target(arg: &str) -> bool {
    const SUBCOMMANDS: [&str; 34] = [
        "undo-install",
        "watch-install",
        "notice",
        "shell-menu",
        "blocked",
        "start",
        "may-run",
        "may-start",
        "ask-first-start",
        "open-file",
        "compat",
        "init",
        "drives",
        "apps",
        "sync-menu",
        "inspect",
        "run",
        "doctor",
        "prepare",
        "repair",
        "kill-all",
        "install-inf",
        "install-appx",
        "remove-appx",
        "list-appx",
        "serial-bridge",
        "device-bridge",
        "usb-print",
        "print-pages",
        "update",
        "chunk-image",
        "nt-check",
        "gen-test-exe",
        "help",
    ];
    if arg.starts_with('-') || SUBCOMMANDS.contains(&arg) {
        return false;
    }
    let lower = arg.to_ascii_lowercase();
    let windows_ext = [
        ".exe", ".msi", ".msix", ".appx", ".msixbundle", ".appxbundle",
        ".bat", ".cmd", ".lnk", ".com", ".reg", ".inf",
    ]
        .iter()
        .any(|e| lower.ends_with(e));
    windows_ext || std::path::Path::new(arg).is_file()
}

fn init_sysroot_with_drives(root: PathBuf, user: String) -> WinSysroot {
    let mut sysroot = WinSysroot::new(root, user);
    // Programs on other disks are started by their drive letter (favor-init keeps the links).
    for d in discover_drives(&sysroot).unwrap_or_default() {
        let link = sysroot.dosdevices_dir().join(format!("{}:", d.letter.to_ascii_lowercase()));
        if d.letter != 'C' && std::fs::read_link(link).is_ok_and(|t| t == d.mount_point) {
            sysroot.register_drive(d.letter, d.mount_point);
        }
    }
    sysroot
}

fn main() -> ExitCode {
    favor_exec::first_start::limit_the_check(&std::env::args().collect::<Vec<_>>());
    favor_config::i18n::init_from_settings();
    // Direct kernel binfmt mode: if invoked via symlink named `favor-exec`,
    // treat argv[1..] directly as a target executable + arguments.
    let raw_args: Vec<String> = std::env::args().collect();
    if let Some(arg0) = raw_args.first() {
        let bin_name = PathBuf::from(arg0)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if bin_name == "favor-exec" && raw_args.len() >= 2 {
            let sysroot = init_sysroot_with_drives(WinSysroot::default_root(), "User".into());
            return run_target(&sysroot, &raw_args[1], &raw_args[2..], Mode::Quiet);
        }
    }
    // `favor-win <file>` (Files, desktop entries with `Exec=favor-win %f`): run it directly.
    if let Some(first) = raw_args.get(1) {
        if is_direct_target(first) {
            let sysroot = init_sysroot_with_drives(WinSysroot::default_root(), "User".into());
            return run_target(&sysroot, first, &raw_args[2..], Mode::Person);
        }
    }

    let cli = Cli::parse();
    let root = cli.root.unwrap_or_else(WinSysroot::default_root);
    let sysroot = init_sysroot_with_drives(root, cli.user);

    match cli.command {
        Commands::Init => match sysroot.initialize() {
            Ok(status) => {
                println!("{}", pick("FavorOS sysroot инициализирован:", "FavorOS sysroot initialized:", "FavorOS sysroot ініціалізовано:"));
                println!("{}", tr!("  Корень ОС   : {}", "  OS root     : {}", "  Корінь ОС   : {}", status.root_dir.display()));
                println!("{}", tr!("  Диск C:\\    : {}", "  Drive C:\\   : {}", "  Диск C:\\    : {}", status.drive_c.display()));
                println!("{}", tr!("  Кэш шейдеров: {}", "  Shader cache: {}", "  Кеш шейдерів: {}", status.shader_cache.display()));
                println!(
                    "  Casefold    : {}",
                    if status.casefold_enabled {
                        pick("ВКЛЮЧЁН (ядро Linux)", "ENABLED (Linux kernel)", "УВІМКНЕНО (ядро Linux)")
                    } else {
                        pick("программный fallback (ФС без -O casefold)", "software fallback (FS without -O casefold)", "програмний fallback (ФС без -O casefold)")
                    }
                );
                println!(
                    "{}",
                    tr!("  Диск Z:\\    : {}", "  Drive Z:\\   : {}", "  Диск Z:\\    : {}", if status.drive_z_hidden {
                        pick("скрыт (корень Linux изолирован)", "hidden (Linux root isolated)", "приховано (корінь Linux ізольовано)")
                    } else {
                        pick("видим", "visible", "видимий")
                    })
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{}", tr!("Ошибка инициализации: {0}", "Initialization error: {0}", "Помилка ініціалізації: {0}", e));
                ExitCode::FAILURE
            }
        },
        Commands::Drives { sync } => {
            let res = if sync {
                sync_drives(&sysroot)
            } else {
                discover_drives(&sysroot)
            };
            match res {
                Ok(drives) => {
                    println!("{}", pick("Обнаруженные диски FavorOS:", "FavorOS drives found:", "Виявлені диски FavorOS:"));
                    for d in drives {
                        println!(
                            "  {}:\\  [{:?}] \"{}\"  ({} -> {})",
                            d.letter,
                            d.kind,
                            d.label,
                            d.fs_type,
                            d.mount_point.display()
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{}", tr!("Ошибка чтения томов: {0}", "Error reading volumes: {0}", "Помилка читання томів: {0}", e));
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Apps => {
            let apps = sysroot.scan_start_menu();
            if apps.is_empty() {
                println!("{}", tr!("Меню «Пуск» пока пусто ({}).", "The Start menu is empty ({}).", "Меню «Пуск» поки порожнє ({}).", sysroot.drive_c().display()));
            } else {
                println!("{}", tr!("Приложения FavorOS ({}):", "FavorOS apps ({}):", "Програми FavorOS ({}):", apps.len()));
                for app in apps {
                    let kind = if app.is_shortcut { "LNK" } else { "EXE" };
                    let target = app.target_hint.as_deref().unwrap_or("-");
                    println!("  [{kind}] {}  ->  {} (target: {target})", app.name, app.path.display());
                }
            }
            ExitCode::SUCCESS
        }
        Commands::SyncMenu => {
            let report = favor_exec::menu_sync::sync_start_menu(&sysroot);
            println!(
                "favor-win sync-menu: exported={}, removed_stale={}, desktop_cleaned={}, desktop_rewritten={}",
                report.exported,
                report.removed_stale,
                report.desktop_cleaned,
                report.desktop_rewritten
            );
            ExitCode::SUCCESS
        }
        Commands::Inspect {
            file,
            extract_icon,
            extract_png,
        } => match PeInfo::from_file(&file) {
            Ok(pe) => {
                let db = CompatDb::load_from_path_or_default(sysroot.compat_db_path())
                    .unwrap_or_else(|_| CompatDb::load_default().unwrap());
                let exe_name = file
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown.exe");
                let profile = db.build_profile(exe_name, &pe);

                println!("{}", tr!("=== PE-анализ: {} ===", "=== PE analysis: {} ===", "=== PE-аналіз: {} ===", file.display()));
                println!("{}", tr!("  Архитектура    : {}", "  Architecture   : {}", "  Архітектура    : {}", pe.arch.as_str()));
                println!("{}", tr!("  Подсистема     : {}", "  Subsystem      : {}", "  Підсистема     : {}", format!("{:?}", pe.subsystem)));
                println!("{}", tr!("  Тип            : {}", "  Type           : {}", "  Тип            : {}", if pe.is_dll { "DLL" } else { "EXE" }));
                println!("  .NET (CLR)     : {}", if pe.is_dotnet { pick("да", "yes", "так") } else { pick("нет", "no", "ні") });
                println!("{}", tr!("  Установщик     : {}", "  Installer      : {}", "  Інсталятор     : {}", format!("{:?}", pe.installer_kind)));
                println!("{}", tr!("  Секции ({})     : {}", "  Sections ({})   : {}", "  Секції ({})     : {}", pe.sections.len(), pe.sections.iter().map(|s| s.name_str()).collect::<Vec<_>>().join(", ")));
                println!("{}", tr!("  Импорты ({})    : {}", "  Imports ({})    : {}", "  Імпорти ({})    : {}", pe.imports.len(), pe.imported_dlls_lower().join(", ")));
                if let Some(ref m) = pe.manifest {
                    println!("{}", tr!("  Манифест DPI   : {}", "  Manifest DPI   : {}", "  Маніфест DPI   : {}", format!("{:?}", m.dpi_awareness)));
                    println!("{}", tr!("  Манифест UAC   : {}", "  Manifest UAC   : {}", "  Маніфест UAC   : {}", format!("{:?}", m.execution_level)));
                }
                println!("{}", tr!("  Иконок в .rsrc : {}", "  Icons in .rsrc : {}", "  Іконок у .rsrc : {}", pe.icons.len()));

                if let Some(ico_out) = extract_icon {
                    match pe.extract_ico_bytes() {
                        Some(ico) => {
                            if let Err(e) = fs::write(&ico_out, &ico) {
                                eprintln!("{}", tr!("Не удалось записать {}: {1}", "Could not write {}: {1}", "Не вдалося записати {}: {1}", ico_out.display(), e));
                                return ExitCode::FAILURE;
                            }
                            println!("{}", tr!("  Иконка сохранена: {} ({} байт)", "  Icon saved: {} ({} bytes)", "  Іконку збережено: {} ({} байт)", ico_out.display(), ico.len()));
                        }
                        None => {
                            eprintln!("{}", pick("В файле не найдена группа иконок RT_GROUP_ICON.", "No RT_GROUP_ICON icon group found in the file.", "У файлі не знайдено групу іконок RT_GROUP_ICON."));
                        }
                    }
                }

                if let Some(png_out) = extract_png {
                    match pe.extract_best_png() {
                        Some(png) => {
                            if let Some(parent) = png_out.parent() {
                                let _ = fs::create_dir_all(parent);
                            }
                            if let Err(e) = fs::write(&png_out, &png) {
                                eprintln!("{}", tr!("Не удалось записать {}: {1}", "Could not write {}: {1}", "Не вдалося записати {}: {1}", png_out.display(), e));
                                return ExitCode::FAILURE;
                            }
                            println!("{}", tr!("  Иконка сохранена: {} ({} байт)", "  Icon saved: {} ({} bytes)", "  Іконку збережено: {} ({} байт)", png_out.display(), png.len()));
                        }
                        None => {
                            eprintln!("{}", pick("В файле не найдена группа иконок RT_GROUP_ICON.", "No RT_GROUP_ICON icon group found in the file.", "У файлі не знайдено групу іконок RT_GROUP_ICON."));
                            return ExitCode::FAILURE;
                        }
                    }
                }

                println!("{}", pick("\n=== Автопрофиль FavorOS (без ручной настройки) ===", "\n=== FavorOS auto profile (no manual setup) ===", "\n=== Автопрофіль FavorOS (без ручного налаштування) ==="));
                println!("{}", tr!("  Версия Windows : {}", "  Windows version: {}", "  Версія Windows : {}", profile.windows_version.as_deref().unwrap_or("win11")));
                println!("{}", tr!("  Графика        : {}", "  Graphics       : {}", "  Графіка        : {}", format!("{:?}", profile.graphics_backend)));
                println!("  ntsync         : {}", profile.use_ntsync);
                println!("{}", tr!("  Wayland-драйвер: {}", "  Wayland driver : {}", "  Wayland-драйвер: {}", profile.use_wayland));
                if !profile.required_runtimes.is_empty() {
                    println!(
                        "{}",
                        tr!("  Рантаймы       : {}", "  Runtimes       : {}", "  Рантайми       : {}", profile.required_runtimes.iter().cloned().collect::<Vec<_>>().join(", "))
                    );
                }
                if let Some(ovr) = profile.formatted_dll_overrides() {
                    println!("  DLL overrides  : {ovr}");
                }
                if !profile.matched_rules.is_empty() {
                    println!("{}", tr!("  Правила базы   : {}", "  Database rules : {}", "  Правила бази   : {}", profile.matched_rules.join("; ")));
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{}", tr!("Ошибка разбора PE: {0}", "PE parse error: {0}", "Помилка розбору PE: {0}", e));
                ExitCode::FAILURE
            }
        },
        Commands::Run {
            dry_run,
            autostart,
            target,
            args,
        } => run_target(&sysroot, &target, &args, if dry_run { Mode::DryRun } else if autostart { Mode::Quiet } else { Mode::Person }),
        Commands::AskFirstStart { fd, path, from, system, runs, admin } => std::process::exit(favor_exec::first_start::answer(fd, &path, &from, &system, &runs, &admin)),
        Commands::Blocked { command } => std::process::exit(favor_exec::first_start::blocked(&command)),
        Commands::Start { command } => std::process::exit(favor_exec::first_start::start(&command)),
        Commands::MayStart { command } => std::process::exit(favor_exec::first_start::may_start(&command)),
        Commands::MayRun { file } => std::process::exit(favor_exec::first_start::may_run(&file)),
        Commands::OpenFile { choice, path } => std::process::exit(favor_exec::first_start::open_linux(&path, &choice)),
        Commands::Compat { target, windows_version, graphics, display_driver, args, reset, show } => {
            compat(&sysroot, &target, windows_version, graphics, display_driver, args, reset, show)
        }
        Commands::Prepare => prepare(&sysroot),
        Commands::Repair => repair_windows_layer(&sysroot),
        Commands::KillAll => kill_all_windows_processes(&sysroot),
        Commands::InstallInf { file } => run_target(&sysroot, &file, &[], Mode::Person),
        Commands::InstallAppx { source } => install_appx_cmd(&sysroot, &source),
        Commands::RemoveAppx { package } => remove_appx_cmd(&sysroot, &package),
        Commands::ListAppx => {
            for pkg in favor_exec::msix::list_packages(&sysroot.drive_c()) {
                println!(
                    "{}\t{}\t{}\t{}",
                    pkg.manifest.full_name,
                    pkg.manifest.family_name,
                    if pkg.manifest.is_framework { "framework" } else { "app" },
                    pkg.windows_root
                );
            }
            ExitCode::SUCCESS
        }
        Commands::LaunchXbox => launch_xbox_cmd(&sysroot),
        Commands::XboxSignInWhenShown => {
            xbox_sign_in_when_shown();
            ExitCode::SUCCESS
        }
        Commands::GameIcon { src, dst } => match favor_exec::game_icon::tile(&src, &dst) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("favor-win game-icon {}: {e}", src.display());
                ExitCode::FAILURE
            }
        },
        Commands::XboxGame { action, id } => xbox_game_cmd(&action, &id),
        Commands::DeviceBridge => serial_bridge(&sysroot),
        Commands::UsbPrint { id } => match favor_exec::print_bridge::usb_print(&id) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("favor-win usb-print: {e}");
                ExitCode::FAILURE
            }
        },
        Commands::PrintPages { printer, title, copies, pages } => print_pages(&sysroot, &printer, &title, copies, &pages),
        Commands::Notice { data } => std::process::exit(favor_exec::notice::show(&data)),
        Commands::UndoInstall { key, target, leftovers } => {
            use favor_exec::installs;
            if let Some(code) = favor_exec::shell_menu::as_person() {
                return ExitCode::from(u8::try_from(code).unwrap_or(1));
            }
            let store = favor_fileops::trust::Store::system();
            if leftovers {
                installs::clean_up(&sysroot, &store, &key);
                return ExitCode::SUCCESS;
            }
            if key.is_empty() && target.is_empty() {
                for r in installs::records(&store) {
                    println!("{}\t{}\t{}", r.id, r.title, r.folders.iter().map(|f| f.path.display().to_string()).collect::<Vec<_>>().join(", "));
                }
                return ExitCode::SUCCESS;
            }
            let code = installs::undo_with_question(&sysroot, &key, &target);
            if code == 0 {
                let _ = favor_exec::menu_sync::sync_start_menu(&sysroot);
            }
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Commands::WatchInstall { id, name } => {
            use std::io::{Read, Write};
            use std::sync::atomic::{AtomicBool, Ordering};
            // SAFETY: getuid is always safe.
            if unsafe { libc::getuid() } == 0 {
                return ExitCode::FAILURE;
            }
            let ended = std::sync::Arc::new(AtomicBool::new(false));
            let e = ended.clone();
            std::thread::spawn(move || {
                while matches!(std::io::stdin().read(&mut [0; 16]), Ok(1..)) {}
                e.store(true, Ordering::Relaxed);
            });
            let ready = || {
                let mut out = std::io::stdout();
                let _ = out.write_all(b"1").and_then(|()| out.flush());
            };
            match favor_exec::installs::watch(&sysroot, &id, &name, ready, || ended.load(Ordering::Relaxed)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("favor-win: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::ShellMenu { action, background, id, paths } => {
            use favor_fileops::winmenu::On;
            if let Some(code) = favor_exec::shell_menu::as_person() {
                return ExitCode::from(u8::try_from(code).unwrap_or(1));
            }
            let on = if background { On::Background } else { On::Items };
            if action == "run" {
                return ExitCode::from(u8::try_from(favor_exec::shell_menu::run(&sysroot, &id, &paths, on)).unwrap_or(1));
            }
            println!("{}", serde_json::to_string(&favor_exec::shell_menu::list(&sysroot, &paths, on)).unwrap_or_default());
            ExitCode::SUCCESS
        }
        Commands::Doctor => {
            let caps = KernelCapabilities::detect();
            let status = sysroot.status();
            let rt = find_runtime_binary(&sysroot);

            println!("=== FavorOS System Doctor ===");
            let no = || pick("нет", "no", "ні");
            println!(
                "{}",
                tr!("  [{}] Ядро /dev/ntsync  : {}", "  [{}] Kernel /dev/ntsync: {}", "  [{}] Ядро /dev/ntsync  : {}",
                mark(caps.has_ntsync_device),
                if caps.has_ntsync_device {
                    pick("активен", "active", "активний")
                } else {
                    pick("не загружен (выполните: modprobe ntsync)", "not loaded (run: modprobe ntsync)", "не завантажено (виконайте: modprobe ntsync)")
                })
            );
            println!(
                "{}",
                tr!("  [{}] Модуль /dev/favor_nt: {}", "  [{}] Module /dev/favor_nt: {}", "  [{}] Модуль /dev/favor_nt: {}",
                mark(caps.has_favor_nt),
                if caps.has_favor_nt {
                    pick("активен (ядерный Реестр NT + Named Pipes)", "active (kernel NT Registry + Named Pipes)", "активний (ядерний Реєстр NT + Named Pipes)")
                } else {
                    pick("не загружен (используется user-space fallback)", "not loaded (using user-space fallback)", "не завантажено (використовується user-space fallback)")
                })
            );
            println!(
                "{}",
                tr!("  [{}] Модуль binfmt_pe  : {}", "  [{}] Module binfmt_pe  : {}", "  [{}] Модуль binfmt_pe  : {}",
                mark(caps.has_binfmt_pe_kmod || caps.has_binfmt_misc),
                if caps.has_binfmt_pe_kmod {
                    pick("нативный binfmt_pe.ko в ядре", "native binfmt_pe.ko in the kernel", "нативний binfmt_pe.ko в ядрі")
                } else if caps.has_binfmt_misc {
                    pick("активен через binfmt_misc", "active via binfmt_misc", "активний через binfmt_misc")
                } else {
                    pick("не зарегистрирован", "not registered", "не зареєстровано")
                })
            );
            println!(
                "{}",
                tr!("  [{}] Виртуализация KVM : {}", "  [{}] KVM virtualization: {}", "  [{}] Віртуалізація KVM : {}",
                mark(caps.has_kvm),
                if caps.has_kvm { pick("доступен (/dev/kvm)", "available (/dev/kvm)", "доступний (/dev/kvm)") } else { no() })
            );
            println!(
                "  [{}] GPU / DRI         : {}",
                mark(caps.has_dri_gpu),
                if caps.has_dri_gpu { pick("доступен (/dev/dri)", "available (/dev/dri)", "доступний (/dev/dri)") } else { no() }
            );
            println!(
                "{}",
                tr!("  [{}] Wayland сессия    : {}", "  [{}] Wayland session   : {}", "  [{}] Wayland сеанс     : {}",
                mark(caps.has_wayland_session),
                if caps.has_wayland_session { pick("активна", "active", "активний") } else { pick("нет (консоль / X11)", "no (console / X11)", "ні (консоль / X11)") })
            );
            println!(
                "{}",
                tr!("  [{}] Диск C:\\          : {} (casefold={})", "  [{}] Drive C:\\         : {} (casefold={})", "  [{}] Диск C:\\          : {} (casefold={})",
                mark(status.drive_c.exists()),
                status.drive_c.display(),
                status.casefold_enabled)
            );
            println!(
                "{}",
                tr!("  [{}] Движок Win32      : {}", "  [{}] Win32 engine      : {}", "  [{}] Рушій Win32       : {}",
                mark(rt.is_some()),
                rt.map(|p| p.display().to_string())
                    .unwrap_or_else(|| tr!("не установлен (ожидается в {})", "not installed (expected in {})", "не встановлено (очікується в {})", sysroot.runtime_dir().display())))
            );
            let flatpak_ver = Command::new("flatpak")
                .arg("--version")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
            let has_bwrap = std::path::Path::new("/usr/bin/bwrap").exists();
            println!(
                "{}",
                tr!("  [{}] Магазин Flatpak   : {}", "  [{}] Flatpak store     : {}", "  [{}] Магазин Flatpak   : {}",
                mark(flatpak_ver.is_some()),
                match flatpak_ver {
                    Some(v) => tr!("{0} (Flathub, песочница bwrap={1})", "{0} (Flathub, bwrap sandbox={1})", "{0} (Flathub, пісочниця bwrap={1})", v, has_bwrap),
                    None => pick("не установлен", "not installed", "не встановлено").to_string(),
                })
            );
            ExitCode::SUCCESS
        }
        Commands::Update { apply } => run_github_update(&sysroot, apply),
        Commands::ChunkImage {
            input,
            out,
            version,
            compressed,
        } => run_chunk_image(&input, &out, &version, compressed),
        Commands::NtCheck => {
            let mut client = FavorNtClient::connect();
            let mode = if client.is_kernel_accelerated() {
                "Kernel Ring 0 (/dev/favor_nt)"
            } else {
                "User-space fallback"
            };
            println!("=== FavorOS NT Kernel Subsystem Check ({mode}) ===");
            if let Err(e) = client.reg_set(
                RegHive::Hklm,
                r"SOFTWARE\FavorOS\BootCheck",
                "Status",
                RegValue::Sz("KernelRing0Ready".into()),
            ) {
                eprintln!("{}", tr!("Ошибка записи в Реестр NT: {0}", "NT Registry write error: {0}", "Помилка запису в Реєстр NT: {0}", e));
                return ExitCode::FAILURE;
            }
            match client.reg_get(RegHive::Hklm, r"software\favoros\bootcheck", "status") {
                Ok(val) => println!("{}", tr!("  [OK] Case-insensitive Реестр NT : {0}", "  [OK] Case-insensitive NT Registry: {0}", "  [OK] Case-insensitive Реєстр NT : {0}", format!("{:?}", val))),
                Err(e) => {
                    eprintln!("{}", tr!("Ошибка чтения Реестра NT: {0}", "NT Registry read error: {0}", "Помилка читання Реєстру NT: {0}", e));
                    return ExitCode::FAILURE;
                }
            }
            match client.pipe_create(r"\\.\pipe\favor_boot_ipc") {
                Ok(h) => {
                    let msg = b"FavorOS-Ring0-NamedPipe-OK";
                    if let Err(e) = client.pipe_send(h, msg, true) {
                        eprintln!("{}", tr!("Ошибка записи Named Pipe: {0}", "Named Pipe write error: {0}", "Помилка запису Named Pipe: {0}", e));
                        return ExitCode::FAILURE;
                    }
                    match client.pipe_recv(h, 128, true) {
                        Ok(data) => println!(
                            "  [OK] Named Pipe IPC             : {}",
                            String::from_utf8_lossy(&data)
                        ),
                        Err(e) => {
                            eprintln!("{}", tr!("Ошибка чтения Named Pipe: {0}", "Named Pipe read error: {0}", "Помилка читання Named Pipe: {0}", e));
                            return ExitCode::FAILURE;
                        }
                    }
                    let _ = client.close_handle(h);
                }
                Err(e) => {
                    eprintln!("{}", tr!("Ошибка создания Named Pipe: {0}", "Named Pipe creation error: {0}", "Помилка створення Named Pipe: {0}", e));
                    return ExitCode::FAILURE;
                }
            }
            let t = client.telemetry();
            println!(
                "  [OK] Zero-syscall mmap telemetry: kernel={} reg_entries={} reg_writes={} reg_lookups={} pipe_msgs={} open_handles={}",
                t.kernel_accelerated,
                t.reg_entries,
                t.reg_writes,
                t.reg_lookups,
                t.pipe_messages,
                t.handles_open
            );
            ExitCode::SUCCESS
        }
        Commands::GenTestExe { output, kind } => {
            let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#;
            // Spec-compliant CRC32-verified 1x1 sapphire RGBA PNG (70 bytes)
            const VALID_1X1_PNG: &[u8] = &[
                0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
                0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
                0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78,
                0x9c, 0x63, 0x50, 0x4d, 0x7e, 0xfd, 0x1f, 0x00, 0x04, 0x97, 0x02, 0x73, 0x56, 0xdd,
                0xaf, 0x7c, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
            ];
            let bytes = match kind.as_str() {
                "dx12" => PeBuilder::new_x64_gui()
                    .add_import("kernel32.dll", &["ExitProcess"])
                    .add_import("d3d12.dll", &["D3D12CreateDevice"])
                    .add_import("vcruntime140.dll", &["__C_specific_handler"])
                    .with_manifest(manifest)
                    .with_icon(1, 32, 32, VALID_1X1_PNG.to_vec())
                    .build(),
                "dotnet" => PeBuilder::new_x86_console()
                    .add_import("mscoree.dll", &["_CorExeMain"])
                    .with_dotnet_header()
                    .build(),
                _ => PeBuilder::new_x64_gui()
                    .add_import("kernel32.dll", &["ExitProcess"])
                    .add_import("d3d11.dll", &["D3D11CreateDevice"])
                    .add_import("vcruntime140.dll", &["__C_specific_handler"])
                    .with_manifest(manifest)
                    .with_icon(1, 32, 32, VALID_1X1_PNG.to_vec())
                    .build(),
            };
            if let Err(e) = fs::write(&output, &bytes) {
                eprintln!("{}", tr!("Не удалось записать {}: {1}", "Could not write {}: {1}", "Не вдалося записати {}: {1}", output.display(), e));
                return ExitCode::FAILURE;
            }
            println!(
                "{}",
                tr!("Сгенерирован тестовый PE ({2}): {} ({} байт)", "Test PE generated ({2}): {} ({} bytes)", "Згенеровано тестовий PE ({2}): {} ({} байт)",
                output.display(),
                bytes.len(), kind)
            );
            ExitCode::SUCCESS
        }
    }
}

/// Who starts the program.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// A person: a file from elsewhere is asked about the first time.
    Person,
    /// The kernel for another program, or the start of the session.
    Quiet,
    /// Nobody: only the plan is printed.
    DryRun,
}

/// A program that misses its driver gives up soon.
const DRIVER_FAILS_IN: std::time::Duration = std::time::Duration::from_secs(60);

fn run_target(
    sysroot: &WinSysroot,
    target: &str,
    args: &[String],
    mode: Mode,
) -> ExitCode {
    use favor_exec::first_start::{self, Answer};
    let dry_run = mode == Mode::DryRun;
    if !sysroot.drive_c().exists() {
        if let Err(e) = sysroot.initialize() {
            eprintln!("{}", tr!("Не удалось инициализировать C:\\: {0}", "Could not initialize C:\\: {0}", "Не вдалося ініціалізувати C:\\: {0}", e));
            return ExitCode::FAILURE;
        }
    }

    let opened = PathBuf::from(target);
    let opened = if opened.exists() { opened } else { sysroot.win_to_linux(target).unwrap_or(opened) };
    let stopped = |target: &Path| !dry_run && first_start::is_stopped(&opened, target, mode == Mode::Person);
    if stopped(&opened) {
        return ExitCode::from(first_start::BLOCKED as u8);
    }
    if let Some((disk, name)) = favor_place::things::windows_away(&sysroot.drive_c(), target).filter(|_| !dry_run) {
        let _ = Command::new("favor-place").args(["absent", &disk, &name]).status();
        return ExitCode::FAILURE;
    }
    // The plan of a package unpacks it.
    let package = first_start::is_package(&opened);
    if mode == Mode::Person && package && matches!(first_start::ask(&opened, &opened, "", false), Answer::Cancel) {
        return ExitCode::FAILURE;
    }

    let caps = KernelCapabilities::detect();
    let plan = match build_execution_plan(sysroot, target, args, &caps) {
        Ok(p) => p,
        Err(e) => {
            if let favor_exec::planner::ExecError::Pe(_) = e {
                // Of a shortcut it is the program that is wrong.
                let exe = program_of(sysroot, &opened);
                explain(&exe, sysroot, mode);
            }
            eprintln!("{}", tr!("Ошибка подготовки запуска: {0}", "Launch preparation error: {0}", "Помилка підготовки запуску: {0}", e));
            return ExitCode::FAILURE;
        }
    };

    if dry_run {
        println!("=== FavorOS Execution Plan (dry-run) ===");
        println!("{}", tr!("  Тип цели       : {}", "  Target type    : {}", "  Тип цілі       : {}", format!("{:?}", plan.target_kind)));
        println!("{}", tr!("  Linux-путь     : {}", "  Linux path     : {}", "  Linux-шлях     : {}", plan.resolved_linux_path.display()));
        println!(
            "{}",
            tr!("  Windows-путь   : {}", "  Windows path   : {}", "  Windows-шлях   : {}",
            plan.windows_path.as_deref().unwrap_or(pick("(вне C:\\)", "(outside C:\\)", "(поза C:\\)")))
        );
        println!(
            "{}",
            tr!("  Движок Win32   : {}", "  Win32 engine   : {}", "  Рушій Win32    : {}",
            plan.runtime_binary
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| pick("<не установлен>", "<not installed>", "<не встановлено>").into()))
        );
        println!("  ntsync         : {}", plan.ntsync_active);
        println!("  Wayland        : {}", plan.wayland_active);
        if let Some(ref prof) = plan.profile {
            println!("{}", tr!("  Графика        : {}", "  Graphics       : {}", "  Графіка        : {}", format!("{:?}", prof.graphics_backend)));
            println!("{}", tr!("  Версия Windows : {}", "  Windows version: {}", "  Версія Windows : {}", prof.windows_version.as_deref().unwrap_or("win11")));
        }
        println!("{}", tr!("  Команда        : {}", "  Command        : {}", "  Команда        : {}", format!("{:?}", plan.argv)));
        println!("{}", pick("  Окружение      :", "  Environment    :", "  Оточення       :"));
        for (k, v) in &plan.env {
            println!("    {k}={v}");
        }
        return ExitCode::SUCCESS;
    }

    let Some(runtime_bin) = plan.runtime_binary else {
        eprintln!(
            "{}",
            tr!(
                "Не найден встроенный движок Win32 (ожидается в {}/bin/wine или в PATH).\n\
                 На Этапе 2 движок (Wine + DXVK + VKD3D) будет упакован внутрь образа FavorOS.",
                "The built-in Win32 engine was not found (expected in {}/bin/wine or in PATH).\n\
                 In Stage 2 the engine (Wine + DXVK + VKD3D) will be packaged into the FavorOS image.",
                "Не знайдено вбудований рушій Win32 (очікується в {}/bin/wine або в PATH).\n\
                 На Етапі 2 рушій (Wine + DXVK + VKD3D) буде запаковано в образ FavorOS.",
                sysroot.runtime_dir().display()
            )
        );
        return ExitCode::FAILURE;
    };

    if stopped(&plan.resolved_linux_path) {
        return ExitCode::from(first_start::BLOCKED as u8);
    }
    if plan.target_kind == favor_exec::planner::TargetKind::Executable && !explain(&plan.resolved_linux_path, sysroot, mode) {
        return ExitCode::FAILURE;
    }
    let pe_info = (plan.target_kind == favor_exec::planner::TargetKind::Executable).then(|| PeInfo::from_file(&plan.resolved_linux_path).ok()).flatten();
    let admin = favor_exec::support::changes_the_system(plan.target_kind, pe_info.as_ref());
    let mut checked = None;
    if mode == Mode::Person && !package {
        match first_start::ask(&opened, &plan.resolved_linux_path, &plan.argv.join(" "), admin) {
            Answer::Cancel => return ExitCode::FAILURE,
            Answer::Start(p) => checked = Some(p),
            Answer::NotAsked => {}
        }
    }
    if admin {
        checked = first_start::ask_admin(&plan.resolved_linux_path, checked);
        if checked.is_none() {
            return ExitCode::FAILURE;
        }
    }
    // The name under which the Windows layer opens the program; an .msi is read by its installer.
    let main_exe = (plan.target_kind == favor_exec::planner::TargetKind::Executable).then(|| match &plan.windows_path {
        Some(p) => format!("\\??\\{p}"),
        // Outside of all drives.
        None => {
            let root = if sysroot.dosdevices_dir().join("z:").exists() { "Z:" } else { "unix" };
            format!("\\??\\{root}{}", plan.resolved_linux_path.to_string_lossy().replace('/', "\\"))
        }
    });

    // Windows programs run as the desktop user (their prefix belongs to that user), also when
    // started by a root process such as the Files app or the app menu.
    // SAFETY: getuid is always safe.
    let as_user = unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists();
    let env = plan.env.clone();
    let wayland = plan.wayland_active;
    let working_dir = plan.working_dir.clone();
    let runtime = runtime_bin.clone();
    // Any Wine command in this program's environment, as its user (the program itself, or a
    // component installer from the fixer).
    let make_cmd: favor_exec::win_files::WineCommand = std::sync::Arc::new(move |argv: &[String]| -> Command {
        let mut c = if as_user {
            let mut c = Command::new("/usr/bin/favor-box");
            c.arg("as-user").arg("--").arg(&runtime);
            c
        } else {
            Command::new(&runtime)
        };
        c.args(argv);
        if let Some(ref wd) = working_dir {
            if wd.is_dir() {
                c.current_dir(wd);
            }
        }
        for (k, v) in &env {
            c.env(k, v);
        }
        if wayland {
            c.env_remove("DISPLAY");
        }
        c
    });

    // Keep Windows dark/light theme and DPI synced with FavorOS Settings (zero-cost when unchanged).
    // Uses `make_cmd` so it also runs when launched via root -> `favor-box as-user` from Files/Menu.
    let prefix = sysroot.ensure_wine_prefix().unwrap_or_else(|_| sysroot.wine_prefix());
    let _ = favor_exec::theme_sync::sync_if_changed_with(&prefix, &*make_cmd);
    favor_exec::fixer::restore_wine_mono(&prefix, &sysroot.drive_c(), &*make_cmd);

    // Interactive confirmation for Windows registry (.reg) and driver (.inf) files.
    let exe = plan.resolved_linux_path.clone();
    if matches!(
        plan.target_kind,
        favor_exec::planner::TargetKind::RegistryFile | favor_exec::planner::TargetKind::DriverInf
    ) {
        let win_arg = plan
            .windows_path
            .clone()
            .unwrap_or_else(|| exe.to_string_lossy().into_owned());
        let ok = match plan.target_kind {
            favor_exec::planner::TargetKind::RegistryFile => {
                favor_exec::win_files::import_reg_interactive(&exe, &win_arg, &make_cmd)
            }
            favor_exec::planner::TargetKind::DriverInf => favor_exec::win_files::install_inf_interactive(
                &exe,
                &sysroot.drive_c(),
                &win_arg,
                &make_cmd,
            ),
            _ => false,
        };
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }

    // Components the program needs that the Windows layer lacks (.NET 5+, WebView2, VC++, …):
    // offered before it starts, installed silently from Microsoft.
    let app_name = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let x86 = pe_info.as_ref().is_some_and(|pe| pe.arch == favor_pe::PeArch::X86);
    let cache = sysroot.drive_c().join("ProgramData/FavorOS/components");
    let needed = favor_exec::fixer::missing_before_launch(&exe, &sysroot.drive_c(), x86);
    if !needed.is_empty() {
        favor_exec::fixer::offer(&app_name, &needed, &cache, make_cmd.clone());
    }

    // Signal compositor cursor droplet spinner while the app initializes
    // (auto-clears in favor-dwm the instant the app window maps, or on exit).
    let _busy_guard = CursorLaunchGuard::acquire(8_000);

    let is_console = pe_info
        .as_ref()
        .is_some_and(|pe| pe.subsystem == favor_pe::PeSubsystem::WindowsCui);
    // In a terminal the output and the exit code of a batch file belong to the person who
    // started it. Without one (autorun) nothing is there to show them.
    let is_batch = plan.target_kind == favor_exec::planner::TargetKind::BatchScript
        && (std::io::IsTerminal::is_terminal(&std::io::stdin()) || std::io::IsTerminal::is_terminal(&std::io::stdout()));
    if !is_console && !is_batch {
        let sysroot = sysroot.clone();
        favor_exec::jump_lists::watch(favor_exec::menu_sync::recent_dir(), move || {
            let _ = favor_exec::menu_sync::sync_start_menu(&sysroot);
        });
    }
    if checked.as_ref().is_some_and(|p| !p.same()) {
        eprintln!("{}", first_start::changed_text(&exe));
        return ExitCode::FAILURE;
    }
    // What an installer adds is recorded, so that it can be taken back.
    let installs = favor_exec::support::installs(plan.target_kind, pe_info.as_ref(), &exe, args);
    let install = favor_exec::installs::new_id();
    let watcher = installs.then(|| favor_exec::installs::start_watching(&install, &app_name)).flatten();
    let run_once = || -> std::io::Result<(std::process::ExitStatus, String)> {
        let mut cmd = make_cmd(&plan.argv);
        if watcher.is_some() {
            cmd.env(favor_exec::installs::MARK, &install);
        } else {
            cmd.env_remove(favor_exec::installs::MARK);
        }
        if let (Some(p), Some(name)) = (checked.as_ref().filter(|p| p.same()), &main_exe) {
            p.hand_over(&mut cmd, name);
        }
        // Never attach Unix pipes to stdout/stderr of Wine GUI apps: libuv/Electron calls
        // uv_pipe_open() on FILE_TYPE_PIPE handles and crashes with EINVAL on anonymous Unix pipes.
        // Redirect stderr to an unlinked regular temp file (FILE_TYPE_DISK) so diagnostics still work.
        if is_batch {
            let status = cmd.status()?;
            return Ok((status, String::new()));
        }
        if is_console {
            cmd.stdout(Stdio::inherit());
        } else {
            cmd.stdout(Stdio::null());
        }
        use std::os::unix::fs::OpenOptionsExt as _;
        let err_path = std::env::temp_dir().join(format!("favor-win-err-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&err_path);
        // A new file of our own, never a link or file someone left at this name in /tmp.
        if let Ok(mut err_file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&err_path)
        {
            let _ = std::fs::remove_file(&err_path);
            if let Ok(err_dup) = err_file.try_clone() {
                cmd.stderr(Stdio::from(err_dup));
                let status = cmd.status()?;
                use std::io::{Read, Seek, SeekFrom};
                let _ = err_file.seek(SeekFrom::Start(0));
                let mut buf = Vec::new();
                let _ = err_file.take(256 * 1024).read_to_end(&mut buf);
                return Ok((status, String::from_utf8_lossy(&buf).into_owned()));
            }
        }
        cmd.stderr(Stdio::null());
        let status = cmd.status()?;
        Ok((status, String::new()))
    };

    let started = std::time::Instant::now();
    let mut result = run_once();
    // Missing DLLs: install the component that brings them and start again (once); without a
    // known fix, say what is missing.
    if let Ok((status, stderr_text)) = &result {
        if !status.success() {
            let dlls = favor_exec::fixer::missing_dlls(stderr_text);
            if !dlls.is_empty() {
                let mut comps: Vec<favor_exec::fixer::Component> = Vec::new();
                let mut unknown = Vec::new();
                for d in &dlls {
                    match favor_exec::fixer::component_for_dll(d, x86) {
                        Some(c) if !comps.contains(&c) => comps.push(c),
                        Some(_) => {}
                        None => unknown.push(d.clone()),
                    }
                }
                if !comps.is_empty() {
                    if favor_exec::fixer::offer(&app_name, &comps, &cache, make_cmd.clone()) {
                        result = run_once();
                    }
                } else if !unknown.is_empty() {
                    favor_exec::fixer::tell(&app_name, &unknown);
                }
            }
        }
    }

    match result {
        Ok((status, stderr_text)) => {
            // Fast (~3ms) filesystem sync so custom .exe installers/updaters immediately
            // register new Start Menu icons, URI schemes, MIME types, and autorun entries.
            let _ = favor_exec::menu_sync::sync_start_menu(sysroot);
            let _ = favor_exec::autorun_sync::sync_autorun(sysroot);
            // A disk is chosen for new programs: what an installer has just put on C: goes there.
            if favor_config::away::programs_settle(&favor_config::user_home()) {
                let _ = Command::new("favor-place").arg("settle").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            }
            if status.success() {
                ExitCode::SUCCESS
            } else if is_batch {
                exit_code(status)
            } else {
                write_failure_diag(&exe, status.code(), &stderr_text);
                let hints = diagnose_failure(&stderr_text);
                eprintln!(
                    "{}",
                    tr!("Приложение завершилось с кодом {}.", "The app exited with code {}.", "Програма завершилася з кодом {}.", format!("{:?}", status.code()))
                );
                if !hints.is_empty() {
                    eprintln!("{}", pick("Диагностика FavorOS:", "FavorOS diagnostics:", "Діагностика FavorOS:"));
                    for h in hints {
                        eprintln!("  - {h}");
                    }
                } else if !stderr_text.trim().is_empty() {
                    eprintln!("{stderr_text}");
                }
                if let Some(driver) = favor_exec::support::own_driver(&exe).filter(|_| mode == Mode::Person && started.elapsed() < DRIVER_FAILS_IN) {
                    favor_exec::notice::ask(&favor_exec::notice::about_driver(&exe.file_name().unwrap_or_default().to_string_lossy(), &driver));
                }
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("{}", tr!("Ошибка запуска движка {}: {1}", "Error starting engine {}: {1}", "Помилка запуску рушія {}: {1}", runtime_bin.display(), e));
            ExitCode::FAILURE
        }
    }
}

/// `favor-win compat`: the compatibility window of one program, or its settings from flags.
fn compat(
    sysroot: &WinSysroot,
    target: &str,
    windows_version: Option<String>,
    graphics: Option<String>,
    display_driver: Option<String>,
    args: Option<String>,
    reset: bool,
    show: bool,
) -> ExitCode {
    use favor_exec::{app_overrides, compat_ui};
    let caps = KernelCapabilities::detect();
    let plan = match build_execution_plan(sysroot, target, &[], &caps) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", tr!("Ошибка подготовки запуска: {0}", "Launch preparation error: {0}", "Помилка підготовки запуску: {0}", e));
            return ExitCode::FAILURE;
        }
    };
    let exe = plan.resolved_linux_path.clone();
    let Some(runtime) = plan.runtime_binary.clone() else {
        eprintln!("{}", pick("Не найден движок Win32.", "The Win32 engine was not found.", "Не знайдено рушій Win32."));
        return ExitCode::FAILURE;
    };
    // SAFETY: getuid is always safe.
    let as_user = unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists();
    let (env, wayland) = (plan.env.clone(), plan.wayland_active);
    let wine: compat_ui::WineCommand = std::sync::Arc::new(move |argv: &[String]| -> Command {
        let mut c = if as_user {
            let mut c = Command::new("/usr/bin/favor-box");
            c.arg("as-user").arg("--").arg(&runtime);
            c
        } else {
            Command::new(&runtime)
        };
        c.args(argv);
        for (k, v) in &env {
            c.env(k, v);
        }
        if wayland {
            c.env_remove("DISPLAY");
        }
        c
    });
    let x86 = PeInfo::from_file(&exe).is_ok_and(|pe| pe.arch == favor_pe::PeArch::X86);
    let t = compat_ui::Target {
        exe,
        drive_c: sysroot.drive_c(),
        x86,
        cache: sysroot.drive_c().join("ProgramData/FavorOS/components"),
        wine,
    };
    let name = t.exe_name();
    if show {
        let o = app_overrides::load(&t.drive_c, &name);
        println!("{name}");
        println!("  windows-version: {}", o.windows_version.as_deref().unwrap_or("auto"));
        println!("  graphics       : {}", o.graphics.as_deref().unwrap_or("auto"));
        println!("  display-driver : {}", o.display_driver.as_deref().unwrap_or("auto"));
        println!("  args           : {}", app_overrides::join_args(&o.args));
        return ExitCode::SUCCESS;
    }
    if !reset && windows_version.is_none() && graphics.is_none() && display_driver.is_none() && args.is_none() {
        compat_ui::show(t);
        return ExitCode::SUCCESS;
    }
    let mut o = if reset { app_overrides::AppOverrides::default() } else { app_overrides::load(&t.drive_c, &name) };
    let choice = |v: String| Some(v).filter(|v| !v.is_empty() && v != "auto");
    if let Some(v) = windows_version {
        if v != "auto" && !compat_ui::VERSIONS.iter().any(|x| x.0 == v) {
            eprintln!("favor-win compat: unknown Windows version {v}");
            return ExitCode::FAILURE;
        }
        o.windows_version = choice(v);
    }
    if let Some(g) = graphics {
        if g != "auto" && !compat_ui::GRAPHICS.contains(&g.as_str()) {
            eprintln!("favor-win compat: unknown graphics {g}");
            return ExitCode::FAILURE;
        }
        o.graphics = choice(g);
    }
    if let Some(dd) = display_driver {
        if dd != "auto" && !compat_ui::DISPLAY_DRIVERS.contains(&dd.as_str()) {
            eprintln!("favor-win compat: unknown display driver {dd}");
            return ExitCode::FAILURE;
        }
        o.display_driver = choice(dd);
    }
    if let Some(a) = args {
        o.args = app_overrides::split_args(&a);
    }
    match compat_ui::store(&t, &o) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("favor-win compat: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The code of the program, 128 + signal when it was killed.
/// The program behind a shortcut, or the file itself.
fn program_of(sysroot: &WinSysroot, opened: &Path) -> PathBuf {
    let shortcut = opened.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    let lnk = shortcut.then(|| fs::read(opened).ok()).flatten().and_then(|b| favor_sysroot::parse_lnk(&b));
    lnk.and_then(|l| sysroot.resolve_lnk_target(opened, &l)).unwrap_or_else(|| opened.to_path_buf())
}

/// Tells the person what will not work. `false`: the program is not started.
fn explain(exe: &Path, sysroot: &WinSysroot, mode: Mode) -> bool {
    use favor_exec::notice::{self, Choice};
    use favor_fileops::remember::{self, What};
    use favor_fileops::trust::{self, FileId, Store};
    let (eac, battleye) = favor_exec::planner::anticheat_runtimes(&sysroot.drive_c());
    let modules = favor_exec::support::Modules { eac: eac.is_some(), battleye: battleye.is_some() };
    let Some(t) = favor_exec::support::trouble(exe, &sysroot.drive_c(), modules) else { return true };
    let store = Store::system();
    let id = FileId::at(exe).ok();
    if !t.is_final() && (mode != Mode::Person || id.is_some_and(|id| remember::is_known(&store, What::Limits, &id))) {
        return true;
    }
    let name = exe.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let n = notice::about_trouble(&name, t);
    for (label, value) in &n.facts {
        eprintln!("{label}: {value}");
    }
    eprintln!("{}", n.note);
    if mode != Mode::Person {
        return false;
    }
    match notice::ask(&n) {
        // Nothing dangerous was asked: without a screen it starts as before.
        Choice::Primary | Choice::NoWindow => !t.is_final(),
        Choice::Quiet => {
            if let (Some(id), Ok(hash)) = (id, fs::File::open(exe).and_then(|f| trust::hash(&f))) {
                if let Err(e) = remember::keep(&store, What::Limits, exe, &hash, id) {
                    eprintln!("favor-win: {e}");
                }
            }
            !t.is_final()
        }
        Choice::Secondary => false,
    }
}

fn exit_code(status: std::process::ExitStatus) -> ExitCode {
    use std::os::unix::process::ExitStatusExt as _;
    ExitCode::from(status.code().or(status.signal().map(|s| 128 + s)).map_or(1, |c| u8::try_from(c).unwrap_or(1)))
}

/// Persists the last non-zero exit diagnostics to `~/.local/share/favoros/win-diag.log`.
fn write_failure_diag(exe: &Path, code: Option<i32>, stderr: &str) {
    let dir = favor_config::user_home().join(".local/share/favoros");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let tail: Vec<&str> = stderr.lines().rev().take(80).collect::<Vec<_>>().into_iter().rev().collect();
    let content = format!(
        "target: {}\nexit_code: {:?}\n--- stderr (last {} lines) ---\n{}\n",
        exe.display(),
        code,
        tail.len(),
        tail.join("\n")
    );
    let _ = std::fs::write(dir.join("win-diag.log"), content);
}

/// `favor-win serial-bridge`: runs as the session user (started by the compositor after sign-in).
fn serial_bridge(sysroot: &WinSysroot) -> ExitCode {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists() {
        let ok = Command::new("/usr/bin/favor-box")
            .args(["as-user", "--", "/usr/bin/favor-win", "device-bridge"])
            .status()
            .is_ok_and(|s| s.success());
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let Some(runtime) = find_runtime_binary(sysroot) else {
        eprintln!("favor-win serial-bridge: no Win32 engine");
        return ExitCode::FAILURE;
    };
    favor_exec::serial_bridge::run(&runtime, &sysroot.wine_prefix())
}

/// `favor-win print-pages`: prints page images through a Windows printer driver (as the user).
fn print_pages(sysroot: &WinSysroot, printer: &str, title: &str, copies: u32, pages: &[String]) -> ExitCode {
    let Some(runtime) = find_runtime_binary(sysroot) else {
        eprintln!("favor-win print-pages: no Win32 engine");
        return ExitCode::FAILURE;
    };
    let ok = favor_exec::serial_bridge::wine(&runtime, &sysroot.wine_prefix())
        .arg(favor_exec::print_bridge::HELPER)
        .args(["print", printer, title, &copies.max(1).to_string()])
        .args(pages)
        .status()
        .is_ok_and(|s| s.success());
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `favor-win prepare`: creates / updates the user's Windows prefix with no window on screen,
/// so the first program opens at once (run by the compositor right after sign-in).
fn prepare(sysroot: &WinSysroot) -> ExitCode {
    if !sysroot.drive_c().exists() && sysroot.initialize().is_err() {
        return ExitCode::FAILURE;
    }
    let Some(runtime) = find_runtime_binary(sysroot) else {
        eprintln!("favor-win prepare: no Win32 engine");
        return ExitCode::FAILURE;
    };
    let prefix = sysroot.ensure_wine_prefix().unwrap_or_else(|_| sysroot.wine_prefix());
    if leftover_wine_server() {
        println!("favor-win prepare: Windows programs of the previous session are closed");
        let _ = kill_all_windows_processes(sysroot);
    }
    restore_wine_files(sysroot);
    // SAFETY: getuid is always safe.
    let as_user = unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists();
    // Low priority when `nice` is there (the desktop stays responsive while Wine sets up).
    let nice: &[&str] = if Path::new("/usr/bin/nice").exists() { &["/usr/bin/nice", "-n", "19"] } else { &[] };
    let mut has_x11 = Path::new("/tmp/.X11-unix/X0").exists();
    if !has_x11 {
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if Path::new("/tmp/.X11-unix/X0").exists() {
                has_x11 = true;
                break;
            }
        }
    }
    let mut c = if as_user {
        let mut c = Command::new("/usr/bin/favor-box");
        // Keep XWayland (DISPLAY=:0) and drop WAYLAND_DISPLAY so Wine's session-wide
        // `explorer.exe /desktop` binds to winex11.drv instead of silently connecting to
        // `$XDG_RUNTIME_DIR/wayland-0` (which locks the whole wineserver onto winewayland.drv
        // and breaks child-HWND embedding such as Edge WebView2 in Xbox).
        if has_x11 {
            c.args(["as-user", "--", "/usr/bin/env", "-u", "WAYLAND_DISPLAY", "DISPLAY=:0"])
                .args(nice)
                .arg(&runtime);
        } else {
            c.args(["as-user", "--", "/usr/bin/env", "-u", "DISPLAY", "-u", "WAYLAND_DISPLAY"])
                .args(nice)
                .arg(&runtime);
        }
        c
    } else if let Some((n, rest)) = nice.split_first() {
        let mut c = Command::new(n);
        c.args(rest).arg(&runtime);
        c
    } else {
        Command::new(&runtime)
    };
    c.args(["cmd", "/c", "exit"])
        .env("WINEPREFIX", &prefix)
        .env("WINEARCH", "win64")
        .env("WINEDEBUG", "-all")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if has_x11 {
        c.env("DISPLAY", ":0");
    } else {
        c.env_remove("DISPLAY");
    }
    let ok = c.status();
    match ok {
        Ok(s) if s.success() => {
            let _ = favor_exec::menu_sync::sync_start_menu(sysroot);
            favor_exec::wine_files::flush(&prefix);
            ExitCode::SUCCESS
        }
        Ok(s) => {
            eprintln!("favor-win prepare: Wine exited with {s}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("favor-win prepare: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Files of Wine that a sudden power-off left damaged in `C:\Windows` are put back.
fn restore_wine_files(sysroot: &WinSysroot) {
    use favor_exec::wine_files::{restore_damaged, WINE_LIB};
    for f in restore_damaged(Path::new(WINE_LIB), &sysroot.drive_c().join("windows")) {
        println!("favor-win: damaged file put back: {}", f.display());
    }
}

/// A wineserver of this user older than the desktop session that runs `prepare`.
///
/// Background programs (the Xbox tray) keep it alive when the session restarts, and it keeps
/// the X11 window ids of the old X server. The new server gives the same ids to other windows: Wine
/// then hid and moved a game's window where it meant its own one for the pointer. The session's
/// `explorer.exe` is gone as well. A new session starts with a new Windows, as after a sign-out.
fn leftover_wine_server() -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getppid and getuid are always safe.
    let (parent, own_uid) = unsafe { (libc::getppid(), libc::getuid()) };
    let stat = |pid: i32| fs::read_to_string(format!("/proc/{pid}/stat")).ok();
    let Some((name, session_start)) = stat(parent).as_deref().and_then(name_and_start) else { return false };
    if name != "favor-comp" {
        return false;
    }
    let user = if own_uid == 0 { favor_config::session_account().map_or(0, |(_, uid, ..)| uid) } else { own_uid };
    fs::read_dir("/proc").into_iter().flatten().flatten().any(|entry| {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { return false };
        entry.metadata().is_ok_and(|m| m.uid() == user)
            && stat(pid).as_deref().and_then(name_and_start).is_some_and(|(n, start)| n == "wineserver" && start < session_start)
    })
}

/// Program name and start time (clock ticks since boot) of a `/proc/<pid>/stat` line.
fn name_and_start(stat: &str) -> Option<(String, u64)> {
    let (head, tail) = stat.rsplit_once(')')?;
    let name = head.split_once('(')?.1.to_string();
    Some((name, tail.split_whitespace().nth(19)?.parse().ok()?))
}

#[cfg(test)]
mod leftover_tests {
    #[test]
    fn stat_line() {
        let line = "836 (wine server)) S 1 836 836 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 1 0 6780 99 98";
        assert_eq!(super::name_and_start(line), Some(("wine server)".into(), 6780)));
        assert_eq!(super::name_and_start("broken"), None);
    }
}

/// `favor-win kill-all`: cleanly terminates all running Windows processes (`wineserver -k`).
fn kill_all_windows_processes(sysroot: &WinSysroot) -> ExitCode {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists() {
        let ok = Command::new("/usr/bin/favor-box")
            .args(["as-user", "--", "/usr/bin/favor-win", "kill-all"])
            .status()
            .is_ok_and(|s| s.success());
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let Some(runtime) = find_runtime_binary(sysroot) else {
        eprintln!("favor-win kill-all: no Win32 engine");
        return ExitCode::FAILURE;
    };
    let prefix = sysroot.wine_prefix();
    let server = runtime.with_file_name("wineserver");
    if server.exists() {
        let _ = Command::new(&server)
            .arg("-k")
            .env("WINEPREFIX", &prefix)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    println!(
        "{}",
        pick(
            "Все Windows-процессы завершены.",
            "All Windows processes stopped.",
            "Усі Windows-процеси завершено."
        )
    );
    ExitCode::SUCCESS
}

/// `favor-win repair`: rebuilds the Windows registry hives and system DLLs cleanly while
/// keeping `C:\Program Files`, `C:\Program Files (x86)`, `C:\Users`, and user data intact.
fn repair_windows_layer(sysroot: &WinSysroot) -> ExitCode {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists() {
        let ok = Command::new("/usr/bin/favor-box")
            .args(["as-user", "--", "/usr/bin/favor-win", "repair"])
            .status()
            .is_ok_and(|s| s.success());
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    if !sysroot.drive_c().exists() && sysroot.initialize().is_err() {
        return ExitCode::FAILURE;
    }
    let Some(runtime) = find_runtime_binary(sysroot) else {
        eprintln!("favor-win repair: no Win32 engine");
        return ExitCode::FAILURE;
    };
    let prefix = sysroot.ensure_wine_prefix().unwrap_or_else(|_| sysroot.wine_prefix());
    let server = runtime.with_file_name("wineserver");
    if server.exists() {
        let _ = Command::new(&server)
            .arg("-k")
            .env("WINEPREFIX", &prefix)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    restore_wine_files(sysroot);
    // Back up existing registry hives before resetting them.
    let backup = prefix.join("backup-last");
    let _ = fs::create_dir_all(&backup);
    for hive in ["system.reg", "user.reg", "userdef.reg"] {
        let src = prefix.join(hive);
        if src.is_file() {
            let _ = fs::copy(&src, backup.join(hive));
            let _ = fs::remove_file(&src);
        }
    }
    // Clear update/tuning stamps so the launcher re-runs wineboot -u and prefix-tuning.reg cleanly.
    for stamp in [
        ".update-timestamp",
        ".favoros-tuning-2",
        ".favoros-tuning-3",
        ".favoros-tuning-4",
        ".favoros-tuning-5",
        ".favoros-tuning-6",
        ".favoros-tuning-7",
        ".favoros-theme-sync",
    ] {
        let _ = fs::remove_file(prefix.join(stamp));
    }

    let ok = Command::new(&runtime)
        .args(["wineboot", "-u"])
        .env("WINEPREFIX", &prefix)
        .env("WINEARCH", "win64")
        .env("WINEDEBUG", "-all")
        .env("WINEDLLOVERRIDES", "winemenubuilder.exe=d")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if server.exists() {
        for flag in ["-k", "-w"] {
            let _ = Command::new(&server)
                .arg(flag)
                .env("WINEPREFIX", &prefix)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    match ok {
        Ok(s) if s.success() => {
            let _ = favor_exec::theme_sync::sync_if_changed(&runtime, &prefix);
            let _ = favor_exec::menu_sync::sync_start_menu(sysroot);
            println!(
                "{}",
                pick(
                    "Слой Windows восстановлен (резервная копия реестра сохранена в backup-last).",
                    "Windows layer repaired (registry backup saved in backup-last).",
                    "Шар Windows відновлено (резервну копію реєстру збережено в backup-last)."
                )
            );
            ExitCode::SUCCESS
        }
        Ok(s) => {
            eprintln!("favor-win repair: wineboot exited with {s}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("favor-win repair: {e}");
            ExitCode::FAILURE
        }
    }
}

fn mark(ok: bool) -> &'static str {
    if ok { "OK" } else { "--" }
}

#[allow(dead_code)]
fn read_os_release_field(key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    for path in ["/etc/favor-release", "/etc/os-release"] {
        if let Ok(content) = fs::read_to_string(path) {
            if path == "/etc/os-release" {
                let is_favor = content.lines().any(|l| {
                    let t = l.trim();
                    t.eq_ignore_ascii_case("ID=favoros")
                        || t.eq_ignore_ascii_case("ID=\"favoros\"")
                        || t.eq_ignore_ascii_case("ID=favoros")
                        || t.eq_ignore_ascii_case("ID=\"favoros\"")
                });
                if !is_favor {
                    continue;
                }
            }
            for line in content.lines() {
                if let Some(rest) = line.trim().strip_prefix(&prefix) {
                    let val = rest.trim().trim_matches('"').trim_matches('\'').trim();
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }
    None
}

#[allow(dead_code)]
fn extract_json_str(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut esc = false;
    for ch in rest.chars() {
        if esc {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

#[allow(dead_code)]
fn find_sqsh_download_url(json: &str) -> Option<String> {
    let mut rest = json;
    let needle = "\"browser_download_url\"";
    let mut fallback = None;
    while let Some(idx) = rest.find(needle) {
        let slice = &rest[idx..];
        if let Some(url) = extract_json_str(slice, "browser_download_url") {
            let lower = url.to_ascii_lowercase();
            if lower.ends_with(".sqsh") {
                if lower.contains("rootfs") {
                    return Some(url);
                }
                fallback = Some(url);
            }
        }
        rest = &rest[idx + needle.len()..];
    }
    fallback
}

/// `RELEASE.FIXES.BUILD` of a version string ("v0.6.3", "0.6.3 (Uno)", "0.6"); None if not one.
#[allow(dead_code)]
fn version_parts(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches(['v', 'V']).split(['-', '+', ' ']).next()?;
    let mut it = core.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next().map_or(Some(0), |x| x.parse().ok())?;
    let c = it.next().map_or(Some(0), |x| x.parse().ok())?;
    Some((a, b, c))
}

/// True only when `candidate` is a strictly newer version than `current`.
#[allow(dead_code)]
fn is_newer_release(current: &str, candidate: &str) -> bool {
    match (version_parts(current), version_parts(candidate)) {
        (Some(c), Some(n)) => n > c,
        _ => false,
    }
}

#[cfg(test)]
mod update_version_tests {
    use super::*;

    #[test]
    fn only_newer_releases_are_updates() {
        assert!(is_newer_release("0.6.1", "0.6.2"));
        assert!(is_newer_release("0.5.0", "0.6.2"));
        assert!(is_newer_release("0.6.9", "1.0.0"));
        assert!(!is_newer_release("0.6.3", "0.6.2"));
        assert!(!is_newer_release("0.6.2", "0.6.2"));
        assert!(!is_newer_release("0.6.2", "unknown"));
    }
}

fn run_chunk_image(
    input: &std::path::Path,
    out: &std::path::Path,
    version: &str,
    compressed: bool,
) -> ExitCode {
    match favor_sys::chunked_update::chunk_file_to_store(input, out, version, compressed) {
        Ok(stats) => {
            println!("version={}", version);
            println!("total_size={}", stats.total_size);
            println!("rootfs_sha256={}", stats.rootfs_sha256);
            println!("total_chunks={}", stats.total_chunks);
            println!("unique_chunks={}", stats.unique_chunks);
            println!("new_chunks={}", stats.new_chunks_written);
            println!("index_path={}", stats.index_path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("chunk-image error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_github_update(sysroot: &WinSysroot, apply: bool) -> ExitCode {
    use favor_sys::updater::{
        check_github_updates, download_and_stage_update_with_progress, read_installed_version,
        read_update_repo, read_update_server, UpdateCheckResult, UpdatePhase,
    };

    let current = read_installed_version();
    let repo = read_update_repo();
    let server = read_update_server();

    println!("=== FavorOS OTA Updater ===");
    println!(
        "{}",
        tr!(
            "  Текущая версия : {0}",
            "  Current version: {0}",
            "  Поточна версія : {0}",
            current
        )
    );
    if let Some(ref srv) = server {
        println!(
            "{}",
            tr!(
                "  Сервер дельт   : {0}",
                "  Delta server   : {0}",
                "  Сервер дельт   : {0}",
                srv
            )
        );
    }
    println!(
        "{}",
        tr!(
            "  Резерв GitHub  : https://github.com/{0}",
            "  GitHub fallback: https://github.com/{0}",
            "  Резерв GitHub  : https://github.com/{0}",
            repo
        )
    );

    let release = match check_github_updates(&repo, &current) {
        UpdateCheckResult::UpdateAvailable { release, .. } => {
            println!(
                "{}",
                tr!(
                    "  Последний релиз: {0} ({1})",
                    "  Latest release : {0} ({1})",
                    "  Останній реліз : {0} ({1})",
                    release.tag_name,
                    release.html_url
                )
            );
            println!(
                "{}",
                tr!(
                    "  Статус         : доступно обновление {0} -> {1}!",
                    "  Status         : update available {0} -> {1}!",
                    "  Статус         : доступне оновлення {0} -> {1}!",
                    current,
                    release.clean_version()
                )
            );
            release
        }
        UpdateCheckResult::UpToDate { latest, .. } => {
            println!(
                "{}",
                tr!(
                    "  Последний релиз: {0} ({1})",
                    "  Latest release : {0} ({1})",
                    "  Останній реліз : {0} ({1})",
                    latest.tag_name,
                    latest.html_url
                )
            );
            println!(
                "{}",
                tr!(
                    "  Статус         : установлена актуальная версия FavorOS {0}.",
                    "  Status         : FavorOS {0} is up to date.",
                    "  Статус         : встановлено актуальну версію FavorOS {0}.",
                    current
                )
            );
            return ExitCode::SUCCESS;
        }
        UpdateCheckResult::NoReleasesYet { .. } => {
            println!(
                "{}",
                pick(
                    "  Статус         : пока нет опубликованных релизов.",
                    "  Status         : no published releases yet.",
                    "  Статус         : поки немає опублікованих релізів.",
                )
            );
            return ExitCode::SUCCESS;
        }
        UpdateCheckResult::Error(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    if !apply {
        if let Some(chunk) = release.chunk_index_asset() {
            println!(
                "{}",
                tr!(
                    "  Дельта-индекс  : {0}",
                    "  Delta index    : {0}",
                    "  Дельта-індекс  : {0}",
                    chunk.download_url
                )
            );
        }
        if let Some(sqsh) = release.rootfs_asset() {
            println!(
                "{}",
                tr!(
                    "  OTA-образ      : {0}",
                    "  OTA image      : {0}",
                    "  OTA-образ      : {0}",
                    sqsh.download_url
                )
            );
        }
        println!(
            "{}",
            pick(
                "  Подсказка      : выполните `favor-win update --apply` или откройте «Настройки -> Обновление ОС».",
                "  Hint           : run `favor-win update --apply` or open \"Settings -> OS Update\".",
                "  Підказка       : виконайте `favor-win update --apply` або відкрийте «Налаштування -> Оновлення ОС».",
            )
        );
        return ExitCode::SUCCESS;
    }

    let mut last_pct: u8 = 255;
    let mut last_phase = String::new();
    match download_and_stage_update_with_progress(sysroot.root_dir(), &release, |p| {
        let phase_s = p.phase.as_str();
        let pct = p.percent_u8();
        if phase_s != last_phase || pct != last_pct {
            last_phase = phase_s.to_string();
            last_pct = pct;
            let done_mb = p.done_bytes as f64 / (1024.0 * 1024.0);
            let total_mb = p.total_bytes as f64 / (1024.0 * 1024.0);
            match p.phase {
                UpdatePhase::Analyzing
                | UpdatePhase::Downloading
                | UpdatePhase::Assembling
                | UpdatePhase::Verifying => {
                    println!("  [{phase_s}] {pct:3}% ({done_mb:.1} / {total_mb:.1} MB)");
                }
                UpdatePhase::Preparing => println!("  [preparing] staging pending image..."),
                _ => {}
            }
        }
    }) {
        Ok(msg) => {
            println!("  [OK] {msg}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("  [ERR] {e}");
            ExitCode::FAILURE
        }
    }
}

/// Drops a timed `launch-exec-<pid>` token in `$XDG_RUNTIME_DIR/favor-busy.d/` so
/// `favor-dwm` animates the liquid cursor waiting droplet until the app window maps.
struct CursorLaunchGuard {
    token_path: Option<PathBuf>,
}

impl CursorLaunchGuard {
    fn acquire(ttl_ms: u64) -> Self {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let busy_dir = runtime_dir.join("favor-busy.d");
        if fs::create_dir_all(&busy_dir).is_err() {
            return Self { token_path: None };
        }
        let expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() + ttl_ms as u128)
            .unwrap_or(0);
        let path = busy_dir.join(format!("launch-exec-{}", std::process::id()));
        if fs::write(&path, expiry.to_string()).is_ok() {
            Self {
                token_path: Some(path),
            }
        } else {
            Self { token_path: None }
        }
    }
}

impl Drop for CursorLaunchGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.token_path {
            let _ = fs::remove_file(p);
        }
    }
}

fn remove_appx_cmd(sysroot: &WinSysroot, package: &str) -> ExitCode {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists() {
        let ok = Command::new("/usr/bin/favor-box")
            .args(["as-user", "--", "/usr/bin/favor-win", "remove-appx", package])
            .status()
            .is_ok_and(|s| s.success());
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    match favor_exec::msix::remove_package(package, &sysroot.drive_c()) {
        Ok(full) => {
            println!("{full}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("favor-win remove-appx: {e}");
            ExitCode::FAILURE
        }
    }
}

fn install_appx_cmd(sysroot: &WinSysroot, source: &str) -> ExitCode {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists() {
        let ok = Command::new("/usr/bin/favor-box")
            .args(["as-user", "--", "/usr/bin/favor-win", "install-appx", source])
            .status()
            .is_ok_and(|s| s.success());
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let trimmed = source.trim();
    let mut temp_download: Option<PathBuf> = None;

    if trimmed.starts_with("http://") {
        eprintln!("favor-win install-appx: only https:// links are accepted ({trimmed})");
        return ExitCode::FAILURE;
    }
    let pkg_path = if trimmed.starts_with("https://") {
        let tmp = std::env::temp_dir().join(format!("favor-appx-{}.msix", std::process::id()));
        let _ = fs::remove_file(&tmp);
        let status = std::process::Command::new("curl")
            .args(["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "300", "-o"])
            .arg(&tmp)
            .arg(trimmed)
            .status();
        match status {
            Ok(s) if s.success() => {
                temp_download = Some(tmp.clone());
                tmp
            }
            Ok(s) => {
                eprintln!("favor-win install-appx: curl failed ({:?}) for {trimmed}", s.code());
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("favor-win install-appx: failed to run curl: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let cleaned = trimmed
            .strip_prefix("file:///")
            .or_else(|| trimmed.strip_prefix("file://"))
            .unwrap_or(trimmed)
            .replace("%20", " ");
        let candidate = PathBuf::from(&cleaned);
        if candidate.is_file() {
            candidate
        } else {
            let win_style = cleaned.replace('/', "\\");
            let mapped = sysroot
                .win_to_linux(&win_style)
                .unwrap_or_else(|_| PathBuf::from(&cleaned));
            if mapped.is_file() {
                mapped
            } else {
                // Also try leading `/` for `file:///home/...`
                let abs = PathBuf::from(format!("/{cleaned}"));
                if abs.is_file() { abs } else { mapped }
            }
        }
    };

    let res = favor_exec::msix::install_package(&pkg_path, &sysroot.drive_c());
    if let Some(tmp) = temp_download {
        let _ = fs::remove_file(tmp);
    }

    match res {
        Ok(installed) => {
            let com_reg = sysroot.drive_c().join("Program Files/WindowsApps/.favor-msix-com.reg");
            if com_reg.is_file() {
                if let Some(win_reg) = sysroot.linux_to_win(&com_reg) {
                    let wine_bin = [
                        "/opt/favoros/runtime/bin/wine",
                        "/opt/favoros/wine/bin/wine",
                        "/opt/wine-stable/bin/wine",
                    ]
                        .into_iter()
                        .find(|p| Path::new(p).is_file())
                        .unwrap_or("wine");
                    let _ = Command::new(wine_bin)
                        .args(["regedit", "/s", &win_reg])
                        .env("WINEPREFIX", sysroot.wine_prefix())
                        .env_remove("WAYLAND_DISPLAY")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
            println!("{}", installed.manifest.full_name);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("favor-win install-appx: {e}");
            ExitCode::FAILURE
        }
    }
}

fn find_wine_bin() -> &'static str {
    [
        "/opt/favoros/runtime/bin/wine",
        "/opt/favoros/wine/bin/wine",
        "/opt/wine-stable/bin/wine",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file())
    .unwrap_or("wine")
}

/// Id of the open window of `exe` in the answer of `favor-ctl windows`.
fn window_of(listing: &str, exe: &str) -> Option<u64> {
    let mark = format!("app_id=\"{}\"", exe.to_lowercase());
    let before = &listing[..listing.find(&mark)?];
    before[before.rfind(" id=")? + 4..].split_whitespace().next()?.parse().ok()
}

/// The program is open already: brings its window back instead of starting it again.
fn focus_open_window(exe: &str) -> bool {
    if exe.is_empty() {
        return false;
    }
    let ctl = |args: &[&str]| {
        Command::new("/usr/bin/favor-ctl")
            .args(args)
            .env("XDG_RUNTIME_DIR", "/run/user/0")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    ctl(&["windows"])
        .and_then(|l| window_of(&l, exe))
        .is_some_and(|id| ctl(&["focus", &id.to_string()]).is_some())
}

/// Program name of an installed Xbox game, from its menu entry.
fn xbox_game_exe(id: &str) -> Option<String> {
    let entry = favor_config::user_data_dir().join("applications").join(format!("favor-xbox-{}.desktop", id.to_lowercase()));
    let text = fs::read_to_string(entry).ok()?;
    text.lines().find_map(|l| l.strip_prefix("StartupWMClass=")).map(str::to_string)
}

fn session_runtime_dir() -> String {
    std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("/run/user/{}", unsafe { libc::getuid() }))
}

/// Xbox Live identity, installs and launches of games; returns its socket.
fn ensure_xodus_service(runtime_dir: &str) -> PathBuf {
    let sock = PathBuf::from(runtime_dir).join("xodus.sock");
    if !sock.exists() && Path::new("/usr/libexec/favoros/xodus-service").is_file() {
        let _ = Command::new("/usr/libexec/favoros/xodus-service")
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    sock
}

/// One request to xodus-service: magic, type and size (little endian), then XML; same for the answer.
fn xodus_request(sock: &Path, kind: u16, xml: &str) -> std::io::Result<String> {
    use std::io::{Read, Write};
    let mut s = std::os::unix::net::UnixStream::connect(sock)?;
    let mut frame = 0x5844_5358u32.to_le_bytes().to_vec();
    frame.extend(kind.to_le_bytes());
    frame.extend((xml.len() as u16).to_le_bytes());
    frame.extend(xml.as_bytes());
    s.write_all(&frame)?;
    let mut head = [0u8; 8];
    s.read_exact(&mut head)?;
    let mut body = vec![0u8; u16::from_le_bytes([head[6], head[7]]) as usize];
    s.read_exact(&mut body)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Request type and XML for an action on an installed Xbox game.
fn xbox_game_request(action: &str, id: &str) -> Option<(u16, String)> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let control = |a: &str| (19, format!("<GameQueueControlRequest><Action>{a}</Action><InstanceId>{id}</InstanceId></GameQueueControlRequest>"));
    match action {
        "run" => Some((23, format!("<GameLaunchRequest><InstanceId>{id}</InstanceId></GameLaunchRequest>"))),
        "stop" => Some(control("terminate")),
        "uninstall" => Some(control("uninstall")),
        "update" => Some(control("update")),
        _ => None,
    }
}

fn xbox_game_cmd(action: &str, id: &str) -> ExitCode {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists() {
        if action == "run" && xbox_game_exe(id).is_some_and(|exe| focus_open_window(&exe)) {
            return ExitCode::SUCCESS;
        }
        let ok = Command::new("/usr/bin/favor-box")
            .args(["as-user", "--", "/usr/bin/favor-win", "xbox-game", action, id])
            .status()
            .is_ok_and(|s| s.success());
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let Some((kind, xml)) = xbox_game_request(action, id) else {
        eprintln!("favor-win xbox-game: run | stop | update | uninstall <Store ID>");
        return ExitCode::FAILURE;
    };
    let sock = ensure_xodus_service(&session_runtime_dir());
    match xodus_request(&sock, kind, &xml) {
        Ok(r) if r.contains("<Error>0</Error>") || r.contains("<Ok>true</Ok>") => ExitCode::SUCCESS,
        Ok(_) => {
            eprintln!("favor-win xbox-game {action} {id}: {}", favor_config::i18n::pick("не получилось", "failed", "не вдалося"));
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("favor-win xbox-game: xodus-service: {e}");
            ExitCode::FAILURE
        }
    }
}

fn launch_xbox_cmd(sysroot: &WinSysroot) -> ExitCode {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && favor_exec::fixer::session_user_exists() {
        if focus_open_window("XboxPcAppCE.exe") {
            return ExitCode::SUCCESS;
        }
        let ok = Command::new("/usr/bin/favor-box")
            .args(["as-user", "--", "/usr/bin/favor-win", "launch-xbox"])
            .status()
            .is_ok_and(|s| s.success());
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }

    // Raise open-file limit for Chromium/WebView2 renderer and worker processes.
    unsafe {
        let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
            let target = 65536u64.min(rl.rlim_max);
            if rl.rlim_cur < target {
                rl.rlim_cur = target;
                libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
            }
        }
    }

    let runtime_dir = session_runtime_dir();
    ensure_xodus_service(&runtime_dir);
    let signed_out = xbox_signed_out(&Path::new(&runtime_dir).join("xodus.sock"));

    let winapps = sysroot.drive_c().join("Program Files/WindowsApps");
    let app_dir = fs::read_dir(&winapps)
        .ok()
        .and_then(|rd| {
            let mut matches: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("Microsoft.GamingApp_"))
                        && p.join("XboxPcAppCE.exe").is_file()
                })
                .collect();
            matches.sort();
            matches.pop()
        });

    let Some(app_dir) = app_dir else {
        eprintln!("favor-win launch-xbox: Microsoft.GamingApp is not installed in {}", winapps.display());
        return ExitCode::FAILURE;
    };

    let wine_bin = find_wine_bin();
    let wineprefix = sysroot.wine_prefix();

    // Ensure WebView2 skips crashing D3D GPU-process probes on existing prefixes too.
    let sys_reg = wineprefix.join("system.reg");
    let has_gl_disabled = fs::read_to_string(&sys_reg)
        .is_ok_and(|s| s.contains("--use-gl=disabled"));
    if !has_gl_disabled {
        let _ = Command::new(wine_bin)
            .args([
                "reg",
                "add",
                r"HKLM\SOFTWARE\Policies\Microsoft\Edge\WebView2\AdditionalBrowserArguments",
                "/v",
                "*",
                "/t",
                "REG_SZ",
                "/d",
                "--no-sandbox --disable-gpu-sandbox --use-gl=disabled",
                "/f",
            ])
            .env("WINEPREFIX", &wineprefix)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WINEDLLOVERRIDES")
            .env("WINEDEBUG", "-all")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    // The package holds two interfaces: the new one (XboxPcAppCE, a WebView2 window — the one
    // that works here) and the old UWP one. Which one starts is a setting of the program itself;
    // when it is unset or says "old", XboxPcAppCE hands over to the UWP program through the
    // `msxboxl:` link and exits at once — nothing opens. Keep the setting on the new interface.
    let user_reg = fs::read_to_string(wineprefix.join("user.reg")).unwrap_or_default();
    if !xbox_new_interface_selected(&user_reg) {
        let _ = Command::new(wine_bin)
            .args([
                "reg",
                "add",
                r"HKCU\Software\Microsoft\Xbox\GamingApp",
                "/v",
                "XboxPcAppCE",
                "/t",
                "REG_DWORD",
                "/d",
                "1",
                "/f",
            ])
            .env("WINEPREFIX", &wineprefix)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WINEDLLOVERRIDES")
            .env("WINEDEBUG", "-all")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    // Launch XboxPcAppCE.exe under XWayland (winex11.drv) without DXVK/VKD3D overrides so
    // Edge WebView2 renders its embedded child HWND cleanly (winewayland.drv shows a black
    // window for cross-process WebView2 embedding) and activates XboxPcAppFT.exe via COM
    // LocalServer32. Games launched via xodus-service still get DXVK/VKD3D automatically.
    let ce_exe = app_dir.join("XboxPcAppCE.exe");
    let mut ce = Command::new(wine_bin);
    ce.arg(&ce_exe)
        .current_dir(&app_dir)
        .env("WINEPREFIX", &wineprefix)
        .envs(xbox_package_env(&app_dir, &sysroot.drive_c()))
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WINEDLLOVERRIDES")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if std::env::var_os("DISPLAY").is_none() {
        ce.env("DISPLAY", ":0");
    }
    if std::env::var_os("PULSE_SERVER").is_none() && Path::new("/run/user/0/pulse/native").exists() {
        ce.env("PULSE_SERVER", "unix:/run/user/0/pulse/native");
    }
    if std::env::var_os("PIPEWIRE_REMOTE").is_none() && Path::new("/run/user/0/pipewire-0").exists() {
        ce.env("PIPEWIRE_REMOTE", "/run/user/0/pipewire-0");
    }
    if std::env::var_os("WINEDEBUG").is_none() {
        ce.env("WINEDEBUG", "-all");
    }

    match ce.spawn() {
        Ok(_) => {
            // Nobody signed in on this computer yet: the Microsoft sign-in opens over the
            // program once its window is up (opened earlier it ended up under that window).
            // The service follows the new account.
            if signed_out {
                use std::os::unix::process::CommandExt;
                if let Ok(me) = std::env::current_exe() {
                    let _ = Command::new(me)
                        .arg("xbox-sign-in-when-shown")
                        .env("XDG_RUNTIME_DIR", &runtime_dir)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .process_group(0)
                        .spawn();
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("favor-win launch-xbox: failed to spawn XboxPcAppCE.exe: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Package identity and framework folders for the Xbox app's processes, as every MSIX program
/// gets from the planner: the tray started a second time (the app opened again while its
/// background part runs) loads Microsoft.Internal.FrameworkUdk.dll from the Windows App
/// Runtime package and crashed with "module not found" without them.
fn xbox_package_env(app_dir: &Path, drive_c: &Path) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(full_name) = app_dir.file_name().and_then(|n| n.to_str()) {
        env.push(("FAVOR_PACKAGE_FULL_NAME".to_string(), full_name.to_string()));
    }
    let fw = favor_exec::msix::framework_windows_paths(drive_c);
    if !fw.is_empty() {
        let joined = fw.join(";");
        let value = match std::env::var("WINEPATH") {
            Ok(old) if !old.is_empty() => format!("{old};{joined}"),
            _ => joined,
        };
        env.push(("WINEPATH".to_string(), value));
    }
    env
}

/// Waits until the Xbox app draws its page (its WebView2 renderer runs), then opens the
/// Microsoft sign-in, so the sign-in window comes up over the app's window. Gives up after
/// two minutes, or when the app is gone.
fn xbox_sign_in_when_shown() {
    let has_process = |needle: &[&[u8]]| {
        fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
            fs::read(e.path().join("cmdline"))
                .is_ok_and(|c| needle.iter().all(|n| c.windows(n.len()).any(|w| w == *n)))
        })
    };
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(120) {
        if has_process(&[b"msedgewebview2.exe", b"--type=renderer", b"XboxPcApp"]) {
            std::thread::sleep(std::time::Duration::from_secs(3));
            start_xbox_sign_in(&session_runtime_dir());
            return;
        }
        if start.elapsed() > std::time::Duration::from_secs(20) && !has_process(&[b"XboxPcAppCE.exe"]) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// The Xbox service answers that no account is signed in. `false` when it cannot be asked
/// (not started yet, no answer): no sign-in window on a guess.
fn xbox_signed_out(sock: &Path) -> bool {
    use std::io::{Read, Write};
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(sock) else { return false };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(3)));
    // Frame: "JSDX", length, JSON; the reply is length + JSON.
    let body = br#"{"op":"account_status"}"#;
    let mut frame = Vec::with_capacity(body.len() + 8);
    frame.extend_from_slice(&0x5844_534Au32.to_le_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body);
    if stream.write_all(&frame).is_err() {
        return false;
    }
    let mut len = [0u8; 4];
    if stream.read_exact(&mut len).is_err() {
        return false;
    }
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > 1024 * 1024 {
        return false;
    }
    let mut buf = vec![0u8; len];
    if stream.read_exact(&mut buf).is_err() {
        return false;
    }
    account_status_signed_out(&String::from_utf8_lossy(&buf))
}

/// `account_status` reply says "not connected" (a reply without the field says nothing).
fn account_status_signed_out(reply: &str) -> bool {
    let compact: String = reply.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains(r#""connected":false"#)
}

/// Opens the Microsoft sign-in (`xodus-cli login`, a browser window) unless one is open.
fn start_xbox_sign_in(runtime_dir: &str) {
    let cli = "/usr/libexec/favoros/xodus-cli";
    if !Path::new(cli).exists() {
        return;
    }
    let running = fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
        fs::read(e.path().join("cmdline")).is_ok_and(|c| {
            let mut parts = c.split(|b| *b == 0);
            parts.next().is_some_and(|p| p.ends_with(b"xodus-cli")) && parts.next() == Some(b"login".as_slice())
        })
    });
    if running {
        return;
    }
    let _ = Command::new(cli)
        .arg("login")
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// The Xbox program's own setting (in the Wine registry file) selects its new interface.
fn xbox_new_interface_selected(user_reg: &str) -> bool {
    let Some(at) = user_reg.find(r"[Software\\Microsoft\\Xbox\\GamingApp]") else { return false };
    user_reg[at..]
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .any(|l| l.trim() == r#""XboxPcAppCE"=dword:00000001"#)
}

#[cfg(test)]
mod direct_target_tests {
    use super::*;

    #[test]
    fn reads_the_xbox_account_reply() {
        assert!(account_status_signed_out(r#"{"ok":true,"connected":false,"error":"entry not found"}"#));
        assert!(account_status_signed_out("{\"ok\": true, \"connected\": false}"));
        assert!(!account_status_signed_out(r#"{"ok":true,"connected":true,"gamertag":"A"}"#));
        assert!(!account_status_signed_out(r#"{"ok":false,"error":"busy"}"#));
    }

    #[test]
    fn reads_the_xbox_interface_setting() {
        let on = "[Software\\\\Microsoft\\\\Xbox\\\\GamingApp] 1797720658\n#time=1dd\n\"XboxPcAppCE\"=dword:00000001\n\n[Software\\\\Wine] 1\n";
        assert!(xbox_new_interface_selected(on));
        assert!(!xbox_new_interface_selected(&on.replace("00000001", "00000000")));
        assert!(!xbox_new_interface_selected("[Software\\\\Wine] 1\n\"XboxPcAppCE\"=dword:00000001\n"));
    }

    #[test]
    fn finds_open_windows() {
        let l = r#"ok id=10 pid=2663 app_id="favor-monitor" title="x" workspace=1; id=44 pid=455 app_id="xboxpcappce.exe" title="XBOX" workspace=1"#;
        assert_eq!(window_of(l, "XboxPcAppCE.exe"), Some(44));
        assert_eq!(window_of(l, "re2.exe"), None);
    }

    #[test]
    fn xbox_game_requests() {
        assert_eq!(xbox_game_request("run", "9ABC").unwrap().0, 23);
        assert!(xbox_game_request("uninstall", "9ABC").unwrap().1.contains("<Action>uninstall</Action><InstanceId>9ABC<"));
        assert!(xbox_game_request("uninstall", "").is_none() && xbox_game_request("run", "<a>").is_none());
        assert!(xbox_game_request("format", "9ABC").is_none());
    }

    #[test]
    fn files_and_subcommands() {
        assert!(is_direct_target("/home/u/Downloads/Setup.EXE"));
        assert!(is_direct_target("C:\\Games\\game.lnk"));
        assert!(!is_direct_target("run"));
        assert!(!is_direct_target("--help"));
        assert!(!is_direct_target("doctor"));
        assert!(!is_direct_target("sync-menu"));
    }
}
