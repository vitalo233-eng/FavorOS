# Поддержка Lenovo Legion Y700 Gen 5 (`TB323FU`) в единой сборке FavorOS

Это **не отдельный дистрибутив и не форк на Ubuntu/systemd**, а встроенная поддержка оборудования планшета **Lenovo Legion Tab Gen 5 / Legion Y700 5th Gen** (`TB323FU`, Snapdragon 8 Elite Gen 5 / SM8850 «kaanapali», плата `baldur`) прямо внутри единой ОС **FavorOS**.

## Как это устроено
- **Единый `favor-init` (PID 1)** — [crates/favor-init/src/tb323fu.rs](../../crates/favor-init/src/tb323fu.rs):
  автоматически определяет планшет по `/proc/device-tree/compatible` (`lenovo,tb323fu` / `qcom,kaanapali`) — нулевой оверхед на ПК:
  - кормит аппаратный watchdog `/dev/watchdog0` каждые 10 с;
  - генерирует стабильные MAC-адреса Wi-Fi (`ath12k`) и Bluetooth (`btmgmt`) из `/etc/machine-id` (не перезаписывая заводские из `/etc/tb323fu/`);
  - поднимает ADSP и CDSP через `remoteproc` (модем `mpss` намеренно не запускается, чтобы SoC не уходил в crash dump);
  - включает безопасное ослабление усилителей `aw882xx` (`159`, -16 дБ) на старте и запускает фоновый охранник динамиков, который поднимает усиление до `21` **только** пока активен защитный LADSPA-фильтр PipeWire (`effect_input.speakers`, `swh-plugins` `sc4_1882` + `fast_lookahead_limiter_1913`), и мгновенно возвращает `159` при остановке PipeWire;
  - выставляет floor частоты Adreno 840 (160 МГц), лимит тока USB SDP (900 мА), права `/dev/dma_heap/system`, роутинг двух портов USB-C (`gpio30`) и аварийный возврат в Android по удержанию `Vol+` + `Vol-` 10 с (`keyhold` → `back-to-android`).
- **Единый `favor-comp`** — [crates/favor-comp/src/udev.rs](../../crates/favor-comp/src/udev.rs):
  автоматически распознаёт портретную матрицу `DSI-1` (1904×3040) на `lenovo,tb323fu` и по умолчанию ставит альбомный поворот `270°` + масштаб `2.0x` (1520×952 @ 120 Гц), сохраняя приоритет пользовательских настроек в `favor.toml`.
- **Аппаратные ассеты устройства** — [os-builder/devices/tb323fu/](../../os-builder/devices/tb323fu/):
  ALSA UCM2, PipeWire LADSPA-защита динамиков, WirePlumber override, профили камер `libcamera`, udev-правила, `LENOVO-TB323FU-tplg.bin`, `keyhold.c`, `back-to-android` (взяты из открытой части [joonhoekim/tb323fu-linux](https://github.com/joonhoekim/tb323fu-linux), без проприетарных прошивок).
- **Единый сборщик** — `./os-builder/arm64/build.sh` собирает на ПК `x86_64` без `sudo` общий образ arm64: `build/favor-rootfs.sqsh` + `build/favor-initramfs.cpio.gz`. Это тот же `build-image.sh`, что и для ПК, запущенный внутри корня arm64; то, что нужно только планшету, добавляет слой `os-builder/arm64/devices/tb323fu/pack.sh`. Отдельного сценария для планшета нет.
- **Вариант 1 (immutable SquashFS + OverlayFS + безопасное OTA + OOBE)** — на раздел `baldur-root-sd` / `tb323fu-favoros` кладётся `/system/favor-rootfs.sqsh` + Stage-1 `favor-init`: при старте `favor-init` атомарно применяет `.pending` OTA с автооткатом на `.prev`, монтирует SquashFS + OverlayFS, сохраняет `/usr/lib/modules/<release>`, `/usr/lib/firmware` и `/etc/tb323fu`, и через `pivot_root` переходит в Stage 2. При первом запуске (без `favor-install.toml`) автоматически открывается экран первоначальной настройки `favor-install --oobe` (с экранной клавиатурой `favor-osk`), а после создания пользователя — экран авторизации. На `TB323FU` вместо EFI-синхронизатора `sync_boot_files()` работает обновление ядра в `boot_a` (ниже, 2а), а `updater.rs` строго фильтрует OTA-образы по архитектуре (`aarch64` никогда не скачает x86_64).
- **Единое ядро FavorOS** — `ARCH=arm64 BOARD=tb323fu TB323FU_REPO=/path/to/tb323fu-linux ./os-builder/fetch-and-build-kernel.sh` собирает Linux 7.3 + 235 патчей железа TB323FU + `os-builder/config/favor-kernel-arm64.fragment` + наши модули ядра `favor_nt.ko` и `binfmt_pe.ko` + `snd-soc-aw882xx.ko` + встроенный DTB (`kaanapali-lenovo-baldur-display.dtb`) и встроенный initramfs с `modules.sqfs`.

## Сборка и установка на планшет

### 1. Собрать единый образ FavorOS ARM64 (без `sudo`)
```sh
./os-builder/arm64/build.sh
```
Результат: `build/favor-rootfs.sqsh` и `build/favor-initramfs.cpio.gz`.

### 2. Собрать наше ядро FavorOS для `boot_a` (и перепаковать в `boot.img`)
```sh
ARCH=arm64 BOARD=tb323fu TB323FU_REPO=/path/to/tb323fu-linux \
  STOCK_BOOT_IMG=/path/to/stock-boot.img \
  ./os-builder/fetch-and-build-kernel.sh
```
Результат: `build/arm64/Image-favoros` (и при наличии `STOCK_BOOT_IMG` — готовый `build/arm64/boot-favoros-tb323fu.img` для прошивки в `boot_a`).

### 2а. Обновление ядра вместе с системой
Образ системы везёт ядро планшета с модулями: `/usr/share/favoros/boot/boards/tb323fu/{Image.gz,kernel.json}`
([crates/favor-sys/src/board_kernel.rs](../../crates/favor-sys/src/board_kernel.rs)). Когда рабочий стол проработал
90 секунд, `favor-init`:
1. оставляет ядро, которое шло на пробу, если оно и работает;
2. если в образе другое ядро, сохраняет нынешний `boot_a` в `linux-good.img`, отмечает новое как пробное, меняет в
   образе Android только ядро, пишет `boot_a`, читает обратно и сверяет. Новое ядро работает со следующего запуска.

Три запуска без рабочего стола — и начальная система в самом ядре возвращает `linux-good.img` в `boot_a`. Запись
(`/var/lib/tb323fu/kernel-state`) лежит на первом из разделов `baldur-root`, `baldur-root-sd`, `tb323fu-*` и общая с
tb323fu-linux. Другие разделы не пишутся, `boot_b` хранит ядро Android. При заряде ниже 30 % без зарядки — позже;
каждое ядро ставится один раз.

**Чего это не ловит:** ядро, которое зависло до начальной системы. Тогда `boot_a` возвращают с ПК через EDL. Поэтому
в образ попадает только ядро, которое уже запускалось на планшете: после пробы его сумму записать в
`os-builder/arm64/devices/tb323fu/kernel.sha256`, а сам `Image.gz` (`gzip -9 -n`) положить в `build/boards/tb323fu/`.
Для выпуска собирать без `TB323FU_ANDROID_HASH`: сумма загрузочного образа Android у каждого своя, начальная система
берёт её из `/etc/tb323fu/android-boot.sha256`.

### 3. Записать Вариант 1 на microSD (`/run/media/baldur-root-sd`)
```sh
sudo ./ports/tb323fu/deploy-sd.sh /run/media/baldur-root-sd
```
Скрипт берёт `build/favor-rootfs.sqsh` (или `FAVOROS_SQSH=`), первую ступень — из самого образа. Он автоматически сохранит прошивки `/usr/lib/firmware` и `/etc/tb323fu/android-boot.sha256` с карты, очистит старую систему и развернёт FavorOS (SquashFS + OverlayFS + первый запуск через OOBE → экран входа).

### 4. Установка через мастер `tb323fu-linux`
Из каталога `tb323fu-linux`:
```sh
DISTRO=/path/to/FavorOS/ports/tb323fu/favoros.sh ./tools/install/install.sh
```
