use clap::{Parser, Subcommand};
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
    /// Анализирует PE-файл (.exe/.dll) и показывает автоподобранный профиль совместимости
    Inspect {
        /// Путь к .exe или .dll
        file: PathBuf,
        /// Извлечь встроенную иконку из .rsrc в указанный .ico файл
        #[arg(long)]
        extract_icon: Option<PathBuf>,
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
    /// Проверяет готовность ядра Linux (ntsync, KVM, Vulkan/DRI, binfmt, casefold, runtime)
    Doctor,
    /// Проверяет и подготавливает OTA-обновление FavorOS через GitHub Releases (vitalo233-eng/WiLi-OS)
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
    const SUBCOMMANDS: [&str; 10] = ["init", "drives", "apps", "inspect", "run", "doctor", "update", "nt-check", "gen-test-exe", "help"];
    if arg.starts_with('-') || SUBCOMMANDS.contains(&arg) {
        return false;
    }
    let lower = arg.to_ascii_lowercase();
    let windows_ext = [".exe", ".msi", ".bat", ".cmd", ".lnk", ".com"].iter().any(|e| lower.ends_with(e));
    windows_ext || std::path::Path::new(arg).is_file()
}

fn main() -> ExitCode {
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
                println!("FavorOS sysroot инициализирован:");
                println!("  Корень ОС   : {}", status.root_dir.display());
                println!("  Диск C:\\    : {}", status.drive_c.display());
                println!("  Кэш шейдеров: {}", status.shader_cache.display());
                println!(
                    "  Casefold    : {}",
                    if status.casefold_enabled {
                        "ВКЛЮЧЁН (ядро Linux)"
                    } else {
                        "программный fallback (ФС без -O casefold)"
                    }
                );
                println!(
                    "  Диск Z:\\    : {}",
                    if status.drive_z_hidden {
                        "скрыт (корень Linux изолирован)"
                    } else {
                        "видим"
                    }
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Ошибка инициализации: {e}");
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
                    println!("Обнаруженные диски FavorOS:");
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
                    eprintln!("Ошибка чтения томов: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Apps => {
            let apps = sysroot.scan_start_menu();
            if apps.is_empty() {
                println!("Меню «Пуск» пока пусто ({}).", sysroot.drive_c().display());
            } else {
                println!("Приложения FavorOS ({}):", apps.len());
                for app in apps {
                    let kind = if app.is_shortcut { "LNK" } else { "EXE" };
                    let target = app.target_hint.as_deref().unwrap_or("-");
                    println!("  [{kind}] {}  ->  {} (target: {target})", app.name, app.path.display());
                }
            }
            ExitCode::SUCCESS
        }
        Commands::Inspect { file, extract_icon } => match PeInfo::from_file(&file) {
            Ok(pe) => {
                let db = CompatDb::load_from_path_or_default(sysroot.compat_db_path())
                    .unwrap_or_else(|_| CompatDb::load_default().unwrap());
                let exe_name = file
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown.exe");
                let profile = db.build_profile(exe_name, &pe);

                println!("=== PE-анализ: {} ===", file.display());
                println!("  Архитектура    : {}", pe.arch.as_str());
                println!("  Подсистема     : {:?}", pe.subsystem);
                println!("  Тип            : {}", if pe.is_dll { "DLL" } else { "EXE" });
                println!("  .NET (CLR)     : {}", if pe.is_dotnet { "да" } else { "нет" });
                println!("  Установщик     : {:?}", pe.installer_kind);
                println!("  Секции ({})     : {}", pe.sections.len(), pe.sections.iter().map(|s| s.name_str()).collect::<Vec<_>>().join(", "));
                println!("  Импорты ({})    : {}", pe.imports.len(), pe.imported_dlls_lower().join(", "));
                if let Some(ref m) = pe.manifest {
                    println!("  Манифест DPI   : {:?}", m.dpi_awareness);
                    println!("  Манифест UAC   : {:?}", m.execution_level);
                }
                println!("  Иконок в .rsrc : {}", pe.icons.len());

                if let Some(ico_out) = extract_icon {
                    match pe.extract_ico_bytes() {
                        Some(ico) => {
                            if let Err(e) = fs::write(&ico_out, &ico) {
                                eprintln!("Не удалось записать {}: {e}", ico_out.display());
                                return ExitCode::FAILURE;
                            }
                            println!("  Иконка сохранена: {} ({} байт)", ico_out.display(), ico.len());
                        }
                        None => {
                            eprintln!("В файле не найдена группа иконок RT_GROUP_ICON.");
                        }
                    }
                }

                println!("\n=== Автопрофиль FavorOS (без ручной настройки) ===");
                println!("  Версия Windows : {}", profile.windows_version);
                println!("  Графика        : {:?}", profile.graphics_backend);
                println!("  ntsync         : {}", profile.use_ntsync);
                println!("  Wayland-драйвер: {}", profile.use_wayland);
                if !profile.required_runtimes.is_empty() {
                    println!(
                        "  Рантаймы       : {}",
                        profile.required_runtimes.iter().cloned().collect::<Vec<_>>().join(", ")
                    );
                }
                if let Some(ovr) = profile.formatted_dll_overrides() {
                    println!("  DLL overrides  : {ovr}");
                }
                if !profile.matched_rules.is_empty() {
                    println!("  Правила базы   : {}", profile.matched_rules.join("; "));
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Ошибка разбора PE: {e}");
                ExitCode::FAILURE
            }
        },
        Commands::Run {
            dry_run,
            target,
            args,
        } => run_target(&sysroot, &target, &args, dry_run),
        Commands::Doctor => {
            let caps = KernelCapabilities::detect();
            let status = sysroot.status();
            let rt = find_runtime_binary(&sysroot);

            println!("=== FavorOS System Doctor ===");
            println!(
                "  [{}] Ядро /dev/ntsync  : {}",
                mark(caps.has_ntsync_device),
                if caps.has_ntsync_device {
                    "активен"
                } else {
                    "не загружен (выполните: modprobe ntsync)"
                }
            );
            println!(
                "  [{}] Модуль /dev/favor_nt: {}",
                mark(caps.has_favor_nt),
                if caps.has_favor_nt {
                    "активен (ядерный Реестр NT + Named Pipes)"
                } else {
                    "не загружен (используется user-space fallback)"
                }
            );
            println!(
                "  [{}] Модуль binfmt_pe  : {}",
                mark(caps.has_binfmt_pe_kmod || caps.has_binfmt_misc),
                if caps.has_binfmt_pe_kmod {
                    "нативный binfmt_pe.ko в ядре"
                } else if caps.has_binfmt_misc {
                    "активен через binfmt_misc"
                } else {
                    "не зарегистрирован"
                }
            );
            println!(
                "  [{}] Виртуализация KVM : {}",
                mark(caps.has_kvm),
                if caps.has_kvm { "доступен (/dev/kvm)" } else { "нет" }
            );
            println!(
                "  [{}] GPU / DRI         : {}",
                mark(caps.has_dri_gpu),
                if caps.has_dri_gpu { "доступен (/dev/dri)" } else { "нет" }
            );
            println!(
                "  [{}] Wayland сессия    : {}",
                mark(caps.has_wayland_session),
                if caps.has_wayland_session { "активна" } else { "нет (консоль / X11)" }
            );
            println!(
                "  [{}] Диск C:\\          : {} (casefold={})",
                mark(status.drive_c.exists()),
                status.drive_c.display(),
                status.casefold_enabled
            );
            println!(
                "  [{}] Движок Win32      : {}",
                mark(rt.is_some()),
                rt.map(|p| p.display().to_string())
                    .unwrap_or_else(|| format!("не установлен (ожидается в {})", sysroot.runtime_dir().display()))
            );
            let flatpak_ver = Command::new("flatpak")
                .arg("--version")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
            let has_bwrap = std::path::Path::new("/usr/bin/bwrap").exists();
            println!(
                "  [{}] Магазин Flatpak   : {}",
                mark(flatpak_ver.is_some()),
                match flatpak_ver {
                    Some(v) => format!("{v} (Flathub, песочница bwrap={has_bwrap})"),
                    None => "не установлен".to_string(),
                }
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
                eprintln!("Ошибка записи в Реестр NT: {e}");
                return ExitCode::FAILURE;
            }
            match client.reg_get(RegHive::Hklm, r"software\favoros\bootcheck", "status") {
                Ok(val) => println!("  [OK] Case-insensitive Реестр NT : {val:?}"),
                Err(e) => {
                    eprintln!("Ошибка чтения Реестра NT: {e}");
                    return ExitCode::FAILURE;
                }
            }
            match client.pipe_create(r"\\.\pipe\favor_boot_ipc") {
                Ok(h) => {
                    let msg = b"FavorOS-Ring0-NamedPipe-OK";
                    if let Err(e) = client.pipe_send(h, msg, true) {
                        eprintln!("Ошибка записи Named Pipe: {e}");
                        return ExitCode::FAILURE;
                    }
                    match client.pipe_recv(h, 128, true) {
                        Ok(data) => println!(
                            "  [OK] Named Pipe IPC             : {}",
                            String::from_utf8_lossy(&data)
                        ),
                        Err(e) => {
                            eprintln!("Ошибка чтения Named Pipe: {e}");
                            return ExitCode::FAILURE;
                        }
                    }
                    let _ = client.close_handle(h);
                }
                Err(e) => {
                    eprintln!("Ошибка создания Named Pipe: {e}");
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
                eprintln!("Не удалось записать {}: {e}", output.display());
                return ExitCode::FAILURE;
            }
            println!(
                "Сгенерирован тестовый PE ({kind}): {} ({} байт)",
                output.display(),
                bytes.len()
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
            eprintln!("Не удалось инициализировать C:\\: {e}");
            return ExitCode::FAILURE;
        }
    }

    let caps = KernelCapabilities::detect();
    let plan = match build_execution_plan(sysroot, target, args, &caps) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Ошибка подготовки запуска: {e}");
            return ExitCode::FAILURE;
        }
    };

    if dry_run {
        println!("=== FavorOS Execution Plan (dry-run) ===");
        println!("  Тип цели       : {:?}", plan.target_kind);
        println!("  Linux-путь     : {}", plan.resolved_linux_path.display());
        println!(
            "  Windows-путь   : {}",
            plan.windows_path.as_deref().unwrap_or("(вне C:\\)")
        );
        println!(
            "  Движок Win32   : {}",
            plan.runtime_binary
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<не установлен>".into())
        );
        println!("  ntsync         : {}", plan.ntsync_active);
        println!("  Wayland        : {}", plan.wayland_active);
        if let Some(ref prof) = plan.profile {
            println!("  Графика        : {:?}", prof.graphics_backend);
            println!("  Версия Windows : {}", prof.windows_version);
        }
        println!("  Команда        : {:?}", plan.argv);
        println!("  Окружение      :");
        for (k, v) in &plan.env {
            println!("    {k}={v}");
        }
        return ExitCode::SUCCESS;
    }

    let Some(runtime_bin) = plan.runtime_binary else {
        eprintln!(
            "Не найден встроенный движок Win32 (ожидается в {}/bin/wine или в PATH).\n\
             На Этапе 2 движок (Wine + DXVK + VKD3D) будет упакован внутрь образа FavorOS.",
            sysroot.runtime_dir().display()
        );
        return ExitCode::FAILURE;
    };

    // Windows programs run as the desktop user (their prefix belongs to that user), also when
    // started by a root process such as the Files app or the app menu.
    // SAFETY: getuid is always safe.
    let as_user = unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && session_user_exists();
    let mut cmd = if as_user {
        let mut c = Command::new("/usr/bin/favor-box");
        c.arg("as-user").arg("--").arg(&runtime_bin);
        c
    } else {
        Command::new(&runtime_bin)
    };
    cmd.args(&plan.argv);
    for (k, v) in &plan.env {
        cmd.env(k, v);
    }
    if plan.wayland_active {
        cmd.env_remove("DISPLAY");
    }
    cmd.stderr(Stdio::piped());

    // Signal compositor cursor droplet spinner while the app initializes
    // (auto-clears in favor-dwm the instant the app window maps, or on exit).
    let _busy_guard = CursorLaunchGuard::acquire(8_000);

    match cmd.output() {
        Ok(output) => {
            if !output.stdout.is_empty() {
                let _ = std::io::Write::write_all(&mut std::io::stdout(), &output.stdout);
            }
            if output.status.success() {
                ExitCode::SUCCESS
            } else {
                let stderr_text = String::from_utf8_lossy(&output.stderr);
                let hints = diagnose_failure(&stderr_text);
                eprintln!(
                    "Приложение завершилось с кодом {:?}.",
                    output.status.code()
                );
                if !hints.is_empty() {
                    eprintln!("Диагностика FavorOS:");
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
            eprintln!("Ошибка запуска движка {}: {e}", runtime_bin.display());
            ExitCode::FAILURE
        }
    }
}

/// The desktop account programs run as (`user`, see favor-box as-user).
fn session_user_exists() -> bool {
    let name = std::env::var("FAVOR_SESSION_USER").unwrap_or_else(|_| "user".into());
    std::fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .any(|l| l.split(':').next() == Some(name.as_str()) && l.split(':').nth(2) != Some("0"))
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

fn run_github_update(sysroot: &WinSysroot, apply: bool) -> ExitCode {
    let current = read_os_release_field("VERSION_ID")
        .or_else(|| read_os_release_field("VERSION"))
        .unwrap_or_else(|| "0.5.0".to_string());
    let repo = read_os_release_field("UPDATE_REPO")
        .unwrap_or_else(|| "vitalo233-eng/WiLi-OS".to_string());
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    const MARKER: &str = "\n__FAVOR_HTTP__:";

    println!("=== FavorOS OTA Updater (GitHub Releases) ===");
    println!("  Текущая версия : {current}");
    println!("  Репозиторий    : https://github.com/{repo}");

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
            eprintln!("Ошибка запуска curl: {e}");
            return ExitCode::FAILURE;
        }
    };

    let stdout = String::from_utf8_lossy(&out.stdout);
    let (body, code) = match stdout.rsplit_once(MARKER) {
        Some((b, c)) => (b, c.trim().parse::<u16>().unwrap_or(0)),
        None => {
            eprintln!("Не удалось получить ответ от GitHub API.");
            return ExitCode::FAILURE;
        }
    };

    if code == 404 {
        println!("  Статус         : в репозитории пока нет опубликованных релизов.");
        println!("  Страница       : https://github.com/{repo}/releases");
        return ExitCode::SUCCESS;
    }
    if code != 200 {
        eprintln!("GitHub API вернул HTTP {code}. Проверьте подключение к интернету.");
        return ExitCode::FAILURE;
    }

    let tag = extract_json_str(body, "tag_name").unwrap_or_else(|| "unknown".to_string());
    let html_url = extract_json_str(body, "html_url")
        .unwrap_or_else(|| format!("https://github.com/{repo}/releases"));
    let clean_tag = tag.trim().trim_start_matches(['v', 'V']);
    let clean_cur = current.trim().trim_start_matches(['v', 'V']);

    println!("  Последний релиз: {tag} ({html_url})");
    if clean_tag == clean_cur {
        println!("  Статус         : установлена актуальная версия FavorOS {current}.");
        if !apply {
            return ExitCode::SUCCESS;
        }
    } else {
        println!("  Статус         : доступно обновление {current} -> {clean_tag}!");
    }

    let sqsh_url = find_sqsh_download_url(body);
    if !apply {
        match sqsh_url {
            Some(url) => {
                println!("  OTA-образ      : {url}");
                println!("  Подсказка      : выполните `favor update --apply` или откройте «Настройки -> Обновление ОС».");
            }
            None => {
                println!("  OTA-образ      : не прикреплён (ожидается favoros-rootfs.sqsh в релизе).");
            }
        }
        return ExitCode::SUCCESS;
    }

    let Some(url) = sqsh_url else {
        eprintln!("В релизе {tag} не найден файл *.sqsh для OTA-обновления.");
        return ExitCode::FAILURE;
    };

    let sys_dir = sysroot.root_dir().join("system");
    if let Err(e) = fs::create_dir_all(&sys_dir) {
        eprintln!("Не удалось создать {}: {e}", sys_dir.display());
        return ExitCode::FAILURE;
    }
    let tmp_path = sys_dir.join("favor-rootfs.sqsh.downloading");
    let pending_path = sys_dir.join("favor-rootfs.sqsh.pending");
    let pending_meta = sys_dir.join("update-pending.toml");

    println!("  Скачивание     : {url}");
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
        eprintln!("Ошибка скачивания OTA-образа.");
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
        eprintln!("Скачанный файл не является корректным образом SquashFS.");
        return ExitCode::FAILURE;
    }

    let _ = fs::remove_file(&pending_path);
    if let Err(e) = fs::rename(&tmp_path, &pending_path) {
        eprintln!("Ошибка сохранения pending-образа: {e}");
        return ExitCode::FAILURE;
    }
    let _ = fs::write(
        &pending_meta,
        format!("version = \"{clean_tag}\"\ntag = \"{tag}\"\nurl = \"{html_url}\"\n"),
    );
    println!("  [OK] Обновление FavorOS {clean_tag} подготовлено ({}).", pending_path.display());
    println!("       Перезагрузите компьютер — favor-init применит его атомарно с резервной копией .prev.");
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
    }
}
