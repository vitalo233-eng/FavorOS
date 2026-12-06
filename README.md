# WiLi OS

> Официальный репозиторий и канал OTA-обновлений: **[github.com/vitalo233-eng/WiLi-OS](https://github.com/vitalo233-eng/WiLi-OS)**

Windows-совместимая операционная система на базе ядра **Linux** и системной оркестрации на **Rust**.

Главная цель — убрать ручные «танцы с бубном» вокруг Wine (префиксы, `winetricks`, ручные DLL overrides, регистр имён файлов, утечку `Z:\`) за счёт архитектуры самой ОС:
- **Единый системный диск `C:\`** с поддержкой `ext4`/`f2fs` **`casefold`** и программным регистронезависимым fallback;
- **Нативная регистрация PE (`.exe`) в ядре Linux** (`kernel/binfmt_pe` проверяет реальную сигнатуру `PE\0\0` + fallback через `binfmt_misc`);
- **Автоанализ PE до запуска (`winos-pe` + `winos-compat`)** — чтение Import Table, XML-манифеста (DPI, UAC, SxS) и иконок `.rsrc` для автоматического выбора DXVK / VKD3D-Proton / `ntsync` / Wayland;
- **Привычные буквы дисков (`C:\`, `D:\`, `E:\`)** через `winos-volumed` без утечки корня Linux `Z:\`;
- **Атомарные OTA-обновления через GitHub Releases (`vitalo233-eng/WiLi-OS`)** — проверка новых версий в «Настройки системы → Обновление ОС» или `wili update`, проверка SHA-256 по `SHA256SUMS.txt`, атомарная подмена RootFS в Stage-1 `winos-init` и автоматический откат на `.prev` при сбое загрузки;
- **Собственный PID 1 (`winos-init`)** и сборщик автономного образа ОС (`os-builder/`) для реальных ПК (UEFI / Ventoy) и QEMU/KVM.

## Структура проекта

- `crates/winos-pe` — парсер PE32 / PE32+ (архитектура, GUI/Console, Import Table, XML-манифест, извлечение `.ico` из `.rsrc`, эвристики установщиков).
- `crates/winos-compat` — автоподбор профиля совместимости на базе `config/compat-db.toml`.
- `crates/winos-sysroot` — управление единым диском `C:\`, `casefold`, трансляция путей `C:\ ↔ Linux`, сканирование меню «Пуск» / `.lnk`.
- `crates/winos-volumed` — сопоставление дисков Linux в Windows-буквы `C:`, `D:`, `E:`.
- `crates/winos-exec` — системный раннер (`winos` / `winos-exec`), цель `binfmt`, диагностика ошибок запуска.
- `crates/winos-init` — автономный PID 1 (`/init`) для загрузки WiLi OS в QEMU/KVM.
- `crates/winos-nt` — Rust-клиент (`ioctl` + zero-syscall `mmap`) к ядерному модулю `/dev/winos_nt` (NT-реестр, Named Pipes IPC, таблица хендлов) с совместимым fallback.
- `crates/winos-dwm` — собственный pure-Rust Wayland-композитор и оконный менеджер (`wayland-server` `server_rs`, `xdg-shell`, `wl_shm` с динамическим `resize`, `wl_output`, `wl_seat` + US/RU XKB keymap, аппаратный вывод **DRM/KMS `/dev/dri` + `/dev/fb0`**, сглаженный SDF-курсор с анимированной «капелькой» ожидания при запуске приложений и автозавершением при появлении окна, быстрый курсорный dirty-rect + SIMD-блит 250 Гц, горячее подключение **`evdev` `/dev/input/event*`** и мультитач-тачпады, Windows Snap, виртуальные рабочие столы, глобальная раскладка RU/EN).
- `crates/winos-shell` — графическая оболочка WiLi OS v0.5 на Rust (`iced 0.14`: **4 живых анимированных обоев** во главе с **«Аврора OVI»** по умолчанию — аква-фиолетовые FBM-ленты, туманность, 14 светлячков боке, световая волна `burst` и плавный морфинг на экране блокировки, а также *Шёлковые волны*, *Северное сияние* и *Космическая туманность*; автоматическое включение анимации по умолчанию только при наличии аппаратного GPU-ускорения `/dev/dri/renderD*` + автопауза при полном перекрытии окном; выбор **собственных обоев-изображений** PNG/JPEG/WebP/BMP через встроенный обзор файлов или ПКМ в Проводнике; 3 виртуальных рабочих стола, Windows Snap, resize окон, настраиваемый Док/полноширинная панель и верхняя панель, встроенный **Терминал WiLi OS**, встроенный **Магазин WiLi OS** на базе **Flatpak 1.18.4 + Flathub** с песочницей `bwrap`, полноценное приложение **«Настройки системы»** с боковой панелью, поиском и 14 разделами: **Пользователь** (20 векторных аватарок, имя, SHA-256 пароль, автовход), Wi-Fi/сеть/DNS, Bluetooth BlueZ, Оформление (живые и пользовательские обои), **Док и панели** (режим плавающего Дока / полноширинной панели, расположение снизу/слева/справа, автоскрытие и умное скрытие, задержка появления, размер и волновое увеличение иконок, прозрачность, настройки верхней панели — плавающая капсула, высота, позиция часов, дата/секунды, индикаторы), Дисплей/GPU/яркость, Звук, Питание/профили CPU, Клавиатура/тачпад, Диски/RAID, Приложения/Wine, Дата/время, **Обновление ОС** (OTA через GitHub Releases `vitalo233-eng/WiLi-OS` с проверкой SHA-256 и откатом), О системе — с сохранением в `winos-settings.toml`, Корзина `C:\$Recycle.Bin`, Экран блокировки с паролем и аватаркой, завершение процессов `SIGTERM`, живой редактор NT-реестра).
- `crates/winos-installer` — графический и CLI-установщик WiLi OS с интуитивным мастером, настройкой учётной записи (имя, пароль с SHA-256 и автоматический вход с переносом в `winos-settings.toml`), ручной разметкой дисков и нативной поддержкой **RAID 0 / RAID 1 / RAID 5 / RAID 10** (включая установку на **RAID 0 из 2× NVMe** с автозеркалом UEFI ESP на каждый диск, `256K` страйпингом, `ext4 casefold` и безопасным режимом предпросмотра на хосте).
- `kernel/binfmt_pe` — нативный модуль ядра Linux (`register_binfmt`) для формата PE (`MZ` + `PE\0\0`).
- `kernel/winos_nt` — нативный модуль ядра Linux (`/dev/winos_nt`) для быстрого ядерного NT-реестра, именованных IPC-каналов и zero-syscall `mmap`-телеметрии.
- `os-builder/` — сборка новейшего ядра **Linux 7.3.8** (`1000Hz` + `CONFIG_NTSYNC=y` + `CONFIG_UNICODE=y` + `SQUASHFS_ZSTD` + `OVERLAY_FS`), обширный пакет драйверов уровня Ubuntu (**NVIDIA 620-open (`620.73.04`)** с GSP-прошивками/Vulkan/EGL/GLX/DLSS/`nvidia-smi`, Intel `i915`/`xe`, AMD `amdgpu`/`radeon`, `nouveau`, полная **Mesa 3D/DRI**, Wi-Fi PCIe/USB Intel/Realtek/MediaTek/Qualcomm/Broadcom, **Bluetooth BlueZ + D-Bus**, звук HDA + Intel SOF + USB Audio, Ethernet/USB-LAN, веб-камеры UVC, кардридеры, WMI-клавиши ноутбуков), модули `binfmt_pe.ko` и `winos_nt.ko`, Win32-движок (**Wine 10.0 WoW64 + DXVK 2.6 + VKD3D + Vulkan ICD**), двухэтапная загрузка `initramfs` → `switch_root` в неизменяемый `winos-rootfs.sqsh` + `OverlayFS`, и гибридный Ventoy-совместимый UEFI ISO.

## Быстрый старт

```bash
# 1. Тесты всех 10 Rust-крейтов (включая E2E-тест Wayland/DRM композитора winos-dwm)
cargo test --workspace

# 2. Загрузка NVIDIA 620-open (620.73.04) и системного D-Bus без sudo
./os-builder/fetch-drivers.sh

# 3. Сборка ядра Linux 7.3.8, всех драйверов (включая nvidia*.ko) и модулей binfmt_pe.ko + winos_nt.ko
./os-builder/fetch-and-build-kernel.sh

# 4. Загрузка встроенного Win32-движка (Wine 10.0 + DXVK 2.6 + VKD3D) без sudo
./os-builder/fetch-win32-runtime.sh

# 5. Сборка образов ОС (initramfs + SquashFS rootfs + 4G casefold drive_c.img)
./os-builder/build-image.sh

# 6. Сборка гибридного загрузочного UEFI USB/ISO образа (build/wili-os-0.5-x86_64.iso)
./os-builder/build-iso.sh

# 7. Запись на реальную USB-флешку — ПРОСТО СКИНУТЬ ISO на Ventoy (exFAT/NTFS/FAT32/ext4)
#    либо записать напрямую через dd / Rufus / BalenaEtcher:
# sudo dd if=build/wili-os-0.5-x86_64.iso of=/dev/sdX bs=4M status=progress oflag=sync

# 8. Тест реальной UEFI-загрузки (OVMF, без -kernel/-initrd) с Live USB + 2× NVMe
./os-builder/run-qemu-uefi.sh

# 9. Холодная UEFI-загрузка установленной WiLi OS напрямую с 2× NVMe RAID 0 (USB отключена!)
WINOS_BOOT_RAID=1 ./os-builder/run-qemu-uefi.sh

# 10. Быстрый запуск в QEMU/KVM напрямую (direct kernel boot)
./os-builder/run-qemu.sh
```

## Обновление системы (GitHub Releases OTA)

WiLi OS обновляется атомарно напрямую из релизов **[vitalo233-eng/WiLi-OS/releases](https://github.com/vitalo233-eng/WiLi-OS/releases)**:

1. **В графической оболочке**: откройте **Настройки системы → Обновление ОС** и нажмите **«Проверить обновления»**.
2. **В терминале**:
   ```bash
   wili update          # проверить последний релиз на GitHub
   wili update --apply  # скачать wili-os-rootfs.sqsh и подготовить к установке при перезагрузке
   ```
3. **Механизм безопасности**: скачанный `wili-os-rootfs.sqsh` проверяется по заголовку SquashFS и контрольной сумме `SHA256SUMS.txt`, сохраняется в `system/winos-rootfs.sqsh.pending`, а при перезагрузке Stage-1 `winos-init` атомарно переключает образ, сохраняя предыдущую версию в `winos-rootfs.sqsh.prev` с автоматическим откатом при сбое монтирования.
4. **Публикация нового релиза**:
   ```bash
   GITHUB_TOKEN=<token> ./os-builder/publish-release.sh v0.6.0
   ```
