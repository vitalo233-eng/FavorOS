# 02b — Ввод без udevd (libinput path backend)

Правила: `tasks/README.md`. Опирается на 01–02.

## Проблема (найдено Claude в QEMU)
В FavorOS нет systemd-udevd (используется busybox mdev), поэтому `Libinput::new_with_udev`
не находит ни одного устройства: мышь и клавиатура не работают, хотя `/dev/input/event*`
есть и seatd открывает сессию.

## Можно менять
`crates/favor-comp/` (`udev.rs`, новый `src/input_devices.rs`). Новых зависимостей не нужно
(inotify — через `libc`/`rustix`, уже в дереве зависимостей Smithay; если не получается —
опрос каталога раз в 2 секунды).

## Что сделать
1. Создавать libinput через path-интерфейс (`input::Libinput::new_from_path` с тем же
   `LibinputSessionInterface`, что и сейчас) и добавлять все `/dev/input/event*` через
   `path_add_device`; устройства, которые libinput отверг, пропускать без ошибок.
2. Горячее подключение: следить за появлением/удалением `/dev/input/event*` (inotify на
   `/dev/input`, либо опрос раз в 2 с) и добавлять/удалять устройства (`path_remove_device`).
3. Если в системе всё же есть рабочий udev (`/run/udev/control` существует) — оставлять
   udev-режим, как сейчас.
4. Тачпад: включить tap-to-click и естественную прокрутку по умолчанию, ускорение — adaptive.

## Критерии приёмки
- Сборка, clippy, тесты — чисто.
- В QEMU (usb-mouse, usb-kbd) курсор двигается, клик фокусирует окно WezTerm, текст
  набирается; подключение второй мыши на лету подхватывается.

## Отчёт исполнителя

### Что сделано
- Создан модуль `crates/favor-comp/src/input_devices.rs` (подключён из `crates/favor-comp/src/udev.rs` через `#[path = "input_devices.rs"] mod input_devices;`, новые зависимости в `Cargo.toml` не добавлялись):
  - `has_udev_daemon()` проверяет наличие `/run/udev/control`: при наличии рабочего udevd сохраняется прежний режим `Libinput::new_with_udev` + `udev_assign_seat`; при отсутствии используется `Libinput::new_from_path` с `LibinputSessionInterface<LibSeatSession>`.
  - `scan_event_devices()` / `is_event_device_name()` отбирают только узлы `event<число>` в `/dev/input` в детерминированном числовом порядке.
  - `PathDeviceTracker` добавляет устройства через `path_add_device` (отвергнутые libinput пропускаются без ошибок с записью в debug-лог, не спамя повторными попытками при опросе), удаляет исчезнувшие через `path_remove_device`, очищает трекинг при `InputEvent::DeviceRemoved` по идентичности устройства и учитывает паузу/возобновление сессии (`PauseSession` / `ActivateSession` с повторной синхронизацией при активации).
  - `InotifyInputWatcher` на базе `smithay::reexports::rustix::fs::inotify` (неблокирующий fd, встроен в `calloop` через `Generic`) отслеживает `CREATE`, `DELETE`, `MOVED_TO`, `MOVED_FROM`, `ATTRIB` и `QUEUE_OVERFLOW` в `/dev/input`; при первоначальном отказе на `CREATE` для существующего узла планируется одна повторная попытка через 250 мс. При ошибке инициализации или чтения inotify происходит автоматический откат на опрос каталога раз в 2 секунды (`Timer`).
  - `configure_input_device()` настраивает тачпады (`config_tap_finger_count() > 0`): включает tap-to-click, естественную прокрутку и профиль ускорения `AccelProfile::Adaptive`. Вызывается сразу после `path_add_device` и при `InputEvent::DeviceAdded` (работает и в udev-, и в path-режиме).
  - Добавлено 8 модульных тестов в `crates/favor-comp/src/input_devices.rs` (фильтрация имён `event*`, проверка `/run/udev/control`, сортировка при сканировании, добавление/пропуск отвергнутых/удаление, пауза/возобновление сессии, повторное использование пути после `DeviceRemoved`, работа inotify на одиночных событиях и на переполнении одного буфера >4 КБ).
- Обновлён `crates/favor-comp/src/udev.rs`: выбор udev/path-режима, регистрация inotify-наблюдателя (с fallback на 2-секундный таймер), интеграция `PathDeviceTracker` с `DeviceAdded`/`DeviceRemoved` и `PauseSession`/`ActivateSession`.

### Что не сделано
- Проверка в реальной среде QEMU (usb-mouse, usb-kbd, горячее подключение второй мыши и клик по WezTerm) не выполнялась, так как запуск QEMU недоступен в рамках разрешённых команд проверки.

### Проверки
Все команды выполнены без ошибок и без предупреждений в `favor-comp`:
- `cargo check --offline -p favor-comp` — ok
- `cargo build --offline -p favor-comp` — ok
- `cargo clippy --offline -p favor-comp --all-targets -- -D warnings` — ok
- `cargo test --offline -p favor-comp` — ok (22 теста в `favor-comp`, включая 8 новых в `udev::input_devices::tests`, и 3 теста в `favor-ctl`)

### Вопросы
Нет.
