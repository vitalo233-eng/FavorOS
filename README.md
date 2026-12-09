<div align="center">

<img src="assets/brand/favoros-mark.svg" width="96" alt="FavorOS">

# FavorOS

**Красивая и быстрая система, где программы Windows и Linux работают бок о бок.**

*A fast, beautiful OS where Windows and Linux apps live side by side.*

[![Релиз](https://img.shields.io/github/v/release/vitalo233-eng/FavorOS?label=%D1%80%D0%B5%D0%BB%D0%B8%D0%B7&color=38bdf8)](https://github.com/vitalo233-eng/FavorOS/releases/latest)
[![CI](https://github.com/vitalo233-eng/FavorOS/actions/workflows/ci.yml/badge.svg)](https://github.com/vitalo233-eng/FavorOS/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-Slint%20%C2%B7%20Smithay-6366f1)
[![Лицензия](https://img.shields.io/badge/%D0%BB%D0%B8%D1%86%D0%B5%D0%BD%D0%B7%D0%B8%D1%8F-GPL--3.0-0ea5e9)](LICENSE)

**Текущий релиз — 0.6 «Uno»** · [Что нового](docs/releases/v0.6.2.md) · [Скачать](https://github.com/vitalo233-eng/FavorOS/releases/latest)

<img src="docs/readme/desktop.png" width="860" alt="Рабочий стол FavorOS">

</div>

## Что это

FavorOS — самостоятельная операционная система на ядре Linux, у которой всё своё: композитор,
оболочка, приложения и установщик написаны на Rust. Она запускает `.exe` двойным щелчком (Wine
спрятан внутрь системы), ставит программы из `apt`, `dnf`, `pacman` и AUR так, будто они
родные, и при этом выглядит и ощущается как одно целое — с плавной анимацией, стеклянными
окнами и вниманием к мелочам.

## Возможности

| | |
|---|---|
| 🪟 **Программы Windows** | `.exe` запускается как обычная программа: единый диск `C:\`, буквы дисков, автоподбор DXVK / VKD3D-Proton / `ntsync` по анализу PE-файла, иконки и ярлыки в меню. |
| 🐧 **Программы Linux как родные** | `apt install`, `dnf install`, `pacman -S`, AUR и `.deb/.rpm` ставятся в невидимые контейнеры, появляются в меню, их службы запускаются сами, а лишний контейнер удаляется сам. |
| ✨ **Красота** | Собственный композитор на Smithay: матовое стекло окон (Mica и Acrylic), живые обои, анимации окон, дока, папок и смены темы, горячие углы, ночной свет. |
| 🧰 **Свои приложения** | Проводник, Настройки, Терминал, Магазин, Монитор системы, Просмотр, Текст, Калькулятор, PDF, Медиа, Запись экрана, Брандмауэр — в едином стиле, на 47 языках. |
| 🔄 **Обновления по воздуху** | Атомарная замена системы из GitHub Releases с проверкой SHA-256 и откатом при неудачной загрузке: «Настройки → Обновления». |
| 💽 **Установка за минуты** | Графический установщик: один диск или RAID 0/1/5/10, UEFI, загрузка с Ventoy. |

<div align="center">
<img src="docs/readme/about-uno.png" width="420" alt="О системе — релиз Uno">
<img src="docs/readme/quick-settings-light.png" width="420" alt="Быстрые настройки">
<br>
<img src="docs/files/01-icons-dark.png" width="420" alt="Проводник">
<img src="docs/settings/06-appearance-dark.png" width="420" alt="Настройки — внешний вид">
</div>

## Установка

1. Скачайте `favoros-<версия>-x86_64.iso` из [последнего релиза](https://github.com/vitalo233-eng/FavorOS/releases/latest).
2. Скопируйте его на флешку с [Ventoy](https://www.ventoy.net) или запишите напрямую:
   ```bash
   sudo dd if=favoros-0.6.2-x86_64.iso of=/dev/sdX bs=4M status=progress oflag=sync
   ```
3. Загрузитесь с флешки (UEFI) и следуйте установщику.

Установленная система обновляется сама: **Настройки → Обновления → Проверить обновления**
(или `favor update --apply` в Терминале).

## Версии и релизы

Версия — `РЕЛИЗ.ИСПРАВЛЕНИЯ.СБОРКА`, у каждого релиза своё имя: **0.6 «Uno»**, дальше — «Dos»,
«Tres»… Новый релиз встречает праздничной заставкой при первом запуске.

<div align="center"><img src="docs/readme/intro-uno.png" width="520" alt="Заставка релиза Uno"></div>

## Сборка из исходников

Нужны Rust (stable), `pkg-config` и dev-пакеты Wayland/libinput/libseat/GBM/DRM/pixman
(список — в [`.github/workflows/ci.yml`](.github/workflows/ci.yml)).

```bash
cargo test --workspace                 # тесты всех компонентов
./os-builder/fetch-and-build-kernel.sh # ядро Linux 7.3 + модули binfmt_pe, favor_nt
./os-builder/fetch-drivers.sh          # драйверы GPU, Wi-Fi, звука, прошивки
./os-builder/fetch-win32-runtime.sh    # Wine + DXVK + VKD3D
./os-builder/build-all.sh              # образ системы + ISO (версия из release.env)
```

Готовый образ — `build/favoros-<версия>-x86_64.iso`; после каждой сборки номер сборки
увеличивается сам (`tools/version.sh` — сменить релиз или выпустить исправления).
Проверка в виртуальной машине — [`tools/qa`](tools/qa/README.md).

## Из чего состоит

| Каталог | Что внутри |
|---|---|
| `crates/favor-comp` | Wayland-композитор (Smithay): окна, стекло, анимации, встроенная оболочка |
| `crates/favor-shell`, `favor-ui` | Верхняя панель, док, быстрые настройки, общие компоненты интерфейса (Slint) |
| `crates/favor-settings`, `favor-files`, `favor-terminal`, `favor-store`, … | Приложения системы |
| `crates/favor-box` | Контейнеры дистрибутивов: `apt`/`dnf`/`pacman`/AUR как родные программы |
| `crates/favor-exec`, `favor-pe`, `favor-compat`, `favor-sysroot`, `favor-volumed` | Запуск программ Windows, диск `C:\`, буквы дисков |
| `crates/favor-init`, `favor-svc`, `favor-install` | PID 1, службы (совместимо с systemd-юнитами), установщик |
| `kernel/` | Модули ядра `binfmt_pe` и `favor_nt` |
| `os-builder/` | Сборка ядра, драйверов, образа системы и ISO |
| `i18n/` | Переводы на 47 языков |

## Лицензия

FavorOS распространяется по [GPL-3.0](LICENSE); модули ядра — по [GPL-2.0](LICENSE-KERNEL).
