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
        /// Целевой файл (Windows-путь C:\... или Linux-путь)
        target: String,
        /// Аргументы приложения
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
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
    /// Мосты устройств Windows-драйверов: COM-порты (/dev/ttyFavorN) и принтеры (CUPS)
    #[command(alias = "serial-bridge")]
    DeviceBridge,
    /// Данные Windows-драйвера принтера (stdin) в USB-принтер: ID = vvvv:pppp[:serial]
    UsbPrint { id: String },
    /// Печать страниц (PNG) через Windows-драйвер принтера (бэкенд CUPS favor-windows)
    PrintPages { printer: String, title: String, copies: u32, pages: Vec<String> },
    /// Проверяет и подготавливает OTA-обновление FavorOS через GitHub Releases (vitalo233-eng/FavorOS)
    Update {
        /// Скачать и подготовить образ RootFS (.sqsh) к атомарной установке при перезагрузке
        #[arg(long)]
        apply: bool,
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
    const SUBCOMMANDS: [&str; 18] = [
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
        "serial-bridge",
        "device-bridge",
        "usb-print",
        "print-pages",
        "update",
        "nt-check",
        "gen-test-exe",
        "help",
    ];
    if arg.starts_with('-') || SUBCOMMANDS.contains(&arg) {
        return false;
    }
    let lower = arg.to_ascii_lowercase();
    let windows_ext = [".exe", ".msi", ".msix", ".appx", ".bat", ".cmd", ".lnk", ".com"]
        .iter()
        .any(|e| lower.ends_with(e));
    windows_ext || std::path::Path::new(arg).is_file()
}

fn main() -> ExitCode {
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
            let sysroot = WinSysroot::new(WinSysroot::default_root(), "User");
            return run_target(&sysroot, &raw_args[1], &raw_args[2..], false);
        }
    }
    // `favor-win <file>` (Files, desktop entries with `Exec=favor-win %f`): run it directly.
    if let Some(first) = raw_args.get(1) {
        if is_direct_target(first) {
            let sysroot = WinSysroot::new(WinSysroot::default_root(), "User");
            return run_target(&sysroot, first, &raw_args[2..], false);
        }
    }

    let cli = Cli::parse();
    let root = cli.root.unwrap_or_else(WinSysroot::default_root);
    let mut sysroot = WinSysroot::new(root, cli.user);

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
                sync_drives(&mut sysroot)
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
                println!("{}", tr!("  Версия Windows : {}", "  Windows version: {}", "  Версія Windows : {}", profile.windows_version));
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
            target,
            args,
        } => run_target(&sysroot, &target, &args, dry_run),
        Commands::Compat { target, windows_version, graphics, args, reset, show } => {
            compat(&sysroot, &target, windows_version, graphics, args, reset, show)
        }
        Commands::Prepare => prepare(&sysroot),
        Commands::Repair => repair_windows_layer(&sysroot),
        Commands::DeviceBridge => serial_bridge(&sysroot),
        Commands::UsbPrint { id } => match favor_exec::print_bridge::usb_print(&id) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("favor-win usb-print: {e}");
                ExitCode::FAILURE
            }
        },
        Commands::PrintPages { printer, title, copies, pages } => print_pages(&sysroot, &printer, &title, copies, &pages),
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

fn run_target(
    sysroot: &WinSysroot,
    target: &str,
    args: &[String],
    dry_run: bool,
) -> ExitCode {
    if !sysroot.drive_c().exists() {
        if let Err(e) = sysroot.initialize() {
            eprintln!("{}", tr!("Не удалось инициализировать C:\\: {0}", "Could not initialize C:\\: {0}", "Не вдалося ініціалізувати C:\\: {0}", e));
            return ExitCode::FAILURE;
        }
    }

    let caps = KernelCapabilities::detect();
    let plan = match build_execution_plan(sysroot, target, args, &caps) {
        Ok(p) => p,
        Err(e) => {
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
            println!("{}", tr!("  Версия Windows : {}", "  Windows version: {}", "  Версія Windows : {}", prof.windows_version));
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

    // Windows programs run as the desktop user (their prefix belongs to that user), also when
    // started by a root process such as the Files app or the app menu.
    // SAFETY: getuid is always safe.
    let as_user = unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && session_user_exists();
    let env = plan.env.clone();
    let wayland = plan.wayland_active;
    let runtime = runtime_bin.clone();
    // Any Wine command in this program's environment, as its user (the program itself, or a
    // component installer from the fixer).
    let make_cmd = std::sync::Arc::new(move |argv: &[String]| -> Command {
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

    // Keep Windows dark/light theme and DPI synced with FavorOS Settings (zero-cost when unchanged).
    let prefix = sysroot.ensure_wine_prefix().unwrap_or_else(|_| sysroot.wine_prefix());
    if !as_user {
        let _ = favor_exec::theme_sync::sync_if_changed(&runtime_bin, &prefix);
    }

    // Components the program needs that the Windows layer lacks (.NET 5+ …): offered before it
    // starts, installed silently from Microsoft.
    let exe = plan.resolved_linux_path.clone();
    let app_name = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let pe_info = PeInfo::from_file(&exe).ok();
    let x86 = pe_info.as_ref().is_some_and(|pe| pe.arch == favor_pe::PeArch::X86);
    let is_installer = matches!(plan.target_kind, favor_exec::planner::TargetKind::MsiInstaller)
        || pe_info.as_ref().is_some_and(|pe| pe.installer_kind.is_some());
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
    let run_once = || -> std::io::Result<(std::process::ExitStatus, String)> {
        let mut cmd = make_cmd(&plan.argv);
        // Never attach Unix pipes to stdout/stderr of Wine GUI apps: libuv/Electron calls
        // uv_pipe_open() on FILE_TYPE_PIPE handles and crashes with EINVAL on anonymous Unix pipes.
        // Redirect stderr to an unlinked regular temp file (FILE_TYPE_DISK) so diagnostics still work.
        if is_console {
            cmd.stdout(Stdio::inherit());
        } else {
            cmd.stdout(Stdio::null());
        }
        let err_path = std::env::temp_dir().join(format!("favor-win-err-{}.log", std::process::id()));
        if let Ok(mut err_file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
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
            if is_installer {
                let _ = favor_exec::menu_sync::sync_start_menu(sysroot);
            }
            if status.success() {
                ExitCode::SUCCESS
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
    let as_user = unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && session_user_exists();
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
        println!("  args           : {}", app_overrides::join_args(&o.args));
        return ExitCode::SUCCESS;
    }
    if !reset && windows_version.is_none() && graphics.is_none() && args.is_none() {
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

/// Persists the last non-zero exit diagnostics to `~/.local/share/favoros/win-diag.log`.
fn write_failure_diag(exe: &Path, code: Option<i32>, stderr: &str) {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else {
        return;
    };
    let dir = PathBuf::from(home).join(".local/share/favoros");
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
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && session_user_exists() {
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
    // SAFETY: getuid is always safe.
    let as_user = unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && session_user_exists();
    // Low priority when `nice` is there (the desktop stays responsive while Wine sets up).
    let nice: &[&str] = if Path::new("/usr/bin/nice").exists() { &["/usr/bin/nice", "-n", "19"] } else { &[] };
    let mut c = if as_user {
        let mut c = Command::new("/usr/bin/favor-box");
        // as-user sets DISPLAY for the session: the warm-up must not show windows.
        c.args(["as-user", "--", "/usr/bin/env", "-u", "DISPLAY", "-u", "WAYLAND_DISPLAY"]).args(nice).arg(&runtime);
        c
    } else if let Some((n, rest)) = nice.split_first() {
        let mut c = Command::new(n);
        c.args(rest).arg(&runtime);
        c
    } else {
        Command::new(&runtime)
    };
    let ok = c
        .args(["cmd", "/c", "exit"])
        .env("WINEPREFIX", &prefix)
        .env("WINEARCH", "win64")
        .env("WINEDEBUG", "-all")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match ok {
        Ok(s) if s.success() => {
            let _ = favor_exec::menu_sync::sync_start_menu(sysroot);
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

/// `favor-win repair`: rebuilds the Windows registry hives and system DLLs cleanly while
/// keeping `C:\Program Files`, `C:\Program Files (x86)`, `C:\Users`, and user data intact.
fn repair_windows_layer(sysroot: &WinSysroot) -> ExitCode {
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && session_user_exists() {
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
    for stamp in [".update-timestamp", ".favoros-tuning-2", ".favoros-tuning-3", ".favoros-theme-sync"] {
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
        let _ = Command::new(&server)
            .arg("-w")
            .env("WINEPREFIX", &prefix)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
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

/// The desktop account programs run as (`user`, see favor-box as-user).
fn session_user_exists() -> bool {
    std::fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .any(|l| l.split(':').nth(2) == Some("1000"))
}

fn mark(ok: bool) -> &'static str {
    if ok { "OK" } else { "--" }
}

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
fn version_parts(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches(['v', 'V']).split(['-', '+', ' ']).next()?;
    let mut it = core.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next().map_or(Some(0), |x| x.parse().ok())?;
    let c = it.next().map_or(Some(0), |x| x.parse().ok())?;
    Some((a, b, c))
}

/// True only when `candidate` is a strictly newer version than `current`.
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

fn run_github_update(sysroot: &WinSysroot, apply: bool) -> ExitCode {
    let current = read_os_release_field("VERSION_ID")
        .or_else(|| read_os_release_field("VERSION"))
        .unwrap_or_else(|| "0.6.0".to_string());
    let repo = read_os_release_field("UPDATE_REPO")
        .unwrap_or_else(|| "vitalo233-eng/FavorOS".to_string());
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    const MARKER: &str = "\n__FAVOR_HTTP__:";

    println!("=== FavorOS OTA Updater (GitHub Releases) ===");
    println!("{}", tr!("  Текущая версия : {0}", "  Current version: {0}", "  Поточна версія : {0}", current));
    println!("{}", tr!("  Репозиторий    : https://github.com/{0}", "  Repository     : https://github.com/{0}", "  Репозиторій    : https://github.com/{0}", repo));

    let curl_bin = if std::path::Path::new("/usr/bin/curl").is_file() {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    let mut cmd = Command::new(curl_bin);
    if std::env::var_os("SSL_CERT_FILE").is_none()
        && std::path::Path::new("/etc/ssl/certs/ca-certificates.crt").is_file()
    {
        cmd.env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt");
    }
    let out = match cmd
        .args([
            "-sS",
            "-L",
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: FavorOS-Updater/0.5",
            "-w",
            &format!("{MARKER}%{{http_code}}"),
            &api_url,
        ])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{}", tr!("Ошибка запуска curl: {0}", "Error starting curl: {0}", "Помилка запуску curl: {0}", e));
            return ExitCode::FAILURE;
        }
    };

    let stdout = String::from_utf8_lossy(&out.stdout);
    let (body, code) = match stdout.rsplit_once(MARKER) {
        Some((b, c)) => (b, c.trim().parse::<u16>().unwrap_or(0)),
        None => {
            eprintln!("{}", pick("Не удалось получить ответ от GitHub API.", "No response from the GitHub API.", "Не вдалося отримати відповідь від GitHub API."));
            return ExitCode::FAILURE;
        }
    };

    if code == 404 {
        println!("{}", pick("  Статус         : в репозитории пока нет опубликованных релизов.", "  Status         : the repository has no published releases yet.", "  Статус         : у репозиторії поки немає опублікованих релізів."));
        println!("{}", tr!("  Страница       : https://github.com/{0}/releases", "  Page           : https://github.com/{0}/releases", "  Сторінка       : https://github.com/{0}/releases", repo));
        return ExitCode::SUCCESS;
    }
    if code != 200 {
        eprintln!("{}", tr!("GitHub API вернул HTTP {0}. Проверьте подключение к интернету.", "GitHub API returned HTTP {0}. Check your internet connection.", "GitHub API повернув HTTP {0}. Перевірте підключення до інтернету.", code));
        return ExitCode::FAILURE;
    }

    let tag = extract_json_str(body, "tag_name").unwrap_or_else(|| "unknown".to_string());
    let html_url = extract_json_str(body, "html_url")
        .unwrap_or_else(|| format!("https://github.com/{repo}/releases"));
    let clean_tag = tag.trim().trim_start_matches(['v', 'V']);
    let clean_cur = current.trim().trim_start_matches(['v', 'V']);

    println!("{}", tr!("  Последний релиз: {0} ({1})", "  Latest release : {0} ({1})", "  Останній реліз : {0} ({1})", tag, html_url));
    // Only a strictly newer release is an update (never offer or apply a downgrade).
    if !is_newer_release(clean_cur, clean_tag) {
        println!("{}", tr!("  Статус         : установлена актуальная версия FavorOS {0}.", "  Status         : FavorOS {0} is up to date.", "  Статус         : встановлено актуальну версію FavorOS {0}.", current));
        return ExitCode::SUCCESS;
    } else {
        println!("{}", tr!("  Статус         : доступно обновление {0} -> {1}!", "  Status         : update available {0} -> {1}!", "  Статус         : доступне оновлення {0} -> {1}!", current, clean_tag));
    }

    let sqsh_url = find_sqsh_download_url(body);
    if !apply {
        match sqsh_url {
            Some(url) => {
                println!("{}", tr!("  OTA-образ      : {0}", "  OTA image      : {0}", "  OTA-образ      : {0}", url));
                println!("{}", pick("  Подсказка      : выполните `favor update --apply` или откройте «Настройки -> Обновление ОС».", "  Hint           : run `favor update --apply` or open \"Settings -> OS Update\".", "  Підказка       : виконайте `favor update --apply` або відкрийте «Налаштування -> Оновлення ОС»."));
            }
            None => {
                println!("{}", pick("  OTA-образ      : не прикреплён (ожидается favoros-rootfs.sqsh в релизе).", "  OTA image      : not attached (expected favoros-rootfs.sqsh in the release).", "  OTA-образ      : не прикріплено (очікується favoros-rootfs.sqsh у релізі)."));
            }
        }
        return ExitCode::SUCCESS;
    }

    let Some(url) = sqsh_url else {
        eprintln!("{}", tr!("В релизе {0} не найден файл *.sqsh для OTA-обновления.", "Release {0} has no *.sqsh file for an OTA update.", "У релізі {0} не знайдено файл *.sqsh для OTA-оновлення.", tag));
        return ExitCode::FAILURE;
    };

    let sys_dir = sysroot.root_dir().join("system");
    if let Err(e) = fs::create_dir_all(&sys_dir) {
        eprintln!("{}", tr!("Не удалось создать {}: {1}", "Could not create {}: {1}", "Не вдалося створити {}: {1}", sys_dir.display(), e));
        return ExitCode::FAILURE;
    }
    let tmp_path = sys_dir.join("favor-rootfs.sqsh.downloading");
    let pending_path = sys_dir.join("favor-rootfs.sqsh.pending");
    let pending_meta = sys_dir.join("update-pending.toml");

    println!("{}", tr!("  Скачивание     : {0}", "  Downloading    : {0}", "  Завантаження   : {0}", url));
    let mut dl_cmd = Command::new(curl_bin);
    if std::env::var_os("SSL_CERT_FILE").is_none()
        && std::path::Path::new("/etc/ssl/certs/ca-certificates.crt").is_file()
    {
        dl_cmd.env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt");
    }
    let st = dl_cmd
        .args([
            "-fL",
            "--progress-bar",
            "-H",
            "User-Agent: FavorOS-Updater/0.5",
            "-o",
            tmp_path.to_str().unwrap_or("/tmp/favor-rootfs.sqsh"),
            &url,
        ])
        .status();
    if !matches!(st, Ok(s) if s.success()) {
        let _ = fs::remove_file(&tmp_path);
        eprintln!("{}", pick("Ошибка скачивания OTA-образа.", "Error downloading the OTA image.", "Помилка завантаження OTA-образу."));
        return ExitCode::FAILURE;
    }

    let valid_sqsh = fs::File::open(&tmp_path)
        .and_then(|mut f| {
            use std::io::Read;
            let mut m = [0u8; 4];
            f.read_exact(&mut m)?;
            Ok(&m == b"hsqs" || &m == b"sqsh")
        })
        .unwrap_or(false);
    if !valid_sqsh {
        let _ = fs::remove_file(&tmp_path);
        eprintln!("{}", pick("Скачанный файл не является корректным образом SquashFS.", "The downloaded file is not a valid SquashFS image.", "Завантажений файл не є коректним образом SquashFS."));
        return ExitCode::FAILURE;
    }

    let _ = fs::remove_file(&pending_path);
    if let Err(e) = fs::rename(&tmp_path, &pending_path) {
        eprintln!("{}", tr!("Ошибка сохранения pending-образа: {0}", "Error saving the pending image: {0}", "Помилка збереження pending-образу: {0}", e));
        return ExitCode::FAILURE;
    }
    let _ = fs::write(
        &pending_meta,
        format!("version = \"{clean_tag}\"\ntag = \"{tag}\"\nurl = \"{html_url}\"\n"),
    );
    println!("{}", tr!("  [OK] Обновление FavorOS {1} подготовлено ({}).", "  [OK] FavorOS {1} update prepared ({}).", "  [OK] Оновлення FavorOS {1} підготовлено ({}).", pending_path.display(), clean_tag));
    println!("{}", pick("       Перезагрузите компьютер — favor-init применит его атомарно с резервной копией .prev.", "       Restart the computer: favor-init will apply it atomically with a .prev backup.", "       Перезавантажте компʼютер — favor-init застосує його атомарно з резервною копією .prev."));
    ExitCode::SUCCESS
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

#[cfg(test)]
mod direct_target_tests {
    use super::*;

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
