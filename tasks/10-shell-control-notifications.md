# 10 — Центр управления, календарь, уведомления, OSD

План: этап B. Правила: `tasks/README.md`. Опирается на 06.

## Готово у Claude (вид не переписывать)
`crates/favor-shell/ui/control.slint` — `ControlCenter` (плитки Wi-Fi/Bluetooth/«Не
беспокоить»/тема/режим полёта/снимок, ползунки громкости и яркости, батарея, кнопки
Параметры/Блокировка/Питание), `CalendarPopover` (уведомления + календарь месяца),
`lock.slint` — `Osd`, `Banner`; глобал `ShellState` (`common.slint`).

## Можно менять
`crates/favor-comp/`, `crates/favor-shell/`. Системные функции брать из `crates/favor-sys`
(`hardware`: громкость pipewire/wpctl, яркость, батарея, `wireless`: Wi-Fi/Bluetooth) — можно
подключить зависимостью `favor-sys.workspace = true`.

## Что сделать
1. Клик по индикаторам панели — `ControlCenter` (всплывает с анимацией масштаба 0.96→1 и
   прозрачности, 180 мс), клик по часам — `CalendarPopover`; клик вне — закрыть.
2. Состояние `ShellState` живое: Wi-Fi (вкл/выкл, SSID, уровень), Bluetooth (вкл/выкл,
   подключённое устройство), громкость/mute, яркость (если есть подсветка), батарея/зарядка,
   раскладка. Опрос — по событиям, где возможно (inotify на `/sys/class/power_supply`,
   события pipewire через `wpctl` — не чаще 1 раза в 2 с), без таймеров быстрее 1 Гц.
   Действия плиток выполнять в фоновом потоке; ошибки — коротким баннером.
3. Тема: плитка переключает `Settings.appearance.dark` (сохранить), «Не беспокоить» скрывает
   баннеры, «Режим полёта» — `rfkill block all` / `unblock`, «Снимок экрана» — как Print.
4. **Уведомления — сервер уже готов у Claude**: `crates/favor-notifyd` (D-Bus
   `org.freedesktop.Notifications`, активируется шиной; в образе). Композитор с ним говорит
   через `$XDG_RUNTIME_DIR/favor-notify.sock` (строковый протокол описан в начале
   `crates/favor-notifyd/src/main.rs`): `subscribe` → поток `show <json>` / `close <id>` /
   `dnd <0|1>`; `list` для истории; `dismiss <id>`, `action <id> <key>`, `clear`,
   `dnd on|off`. Показ — `Banner` справа сверху (5 с или `timeout_ms`, критические
   `urgency=2` — до закрытия), клик по баннеру — `action <id> default`, кнопки — свои ключи,
   история — `CalendarPopover` (свежие сверху), точка непрочитанных на часах, плитка
   «Не беспокоить» → `dnd on|off`. Иконка: `icon` — путь или имя → `favor_shell::apps::find_icon`.
   Если сессионной шины нет — запусти `dbus-daemon --session` (см. задачу 12, п.7) до первого
   клиента и переподключайся к сокету, если `favor-notifyd` перезапустился.
5. **OSD**: клавиши громкости/яркости (из задачи 05) показывают `Osd` над доком на 1.5 с.
6. Календарь: текущий месяц, листание, сегодня выделено, неделя с понедельника (ru/uk) или
   воскресенья (en); названия месяцев и дней — локализованы.

## Критерии приёмки
Сборка/clippy/тесты (календарная сетка, разбор Notify, очередь баннеров); в QEMU: `notify-send`
показывает баннер и попадает в историю, ползунок громкости меняет громкость, тема
переключается во всех приложениях.

## Отчёт исполнителя

### Что сделано
1. **Всплывающие слои `ControlCenter`, `CalendarPopover`, `Osd`, `Banner` (`crates/favor-shell/`)**:
   - В `crates/favor-shell/ui/shell.slint` добавлены слои-окна `ControlCenterWindow`, `CalendarPopoverWindow`, `OsdWindow`, `BannerStackWindow` (поверх существующих компонентов Claude без переписывания их дизайна) и проброшены `control-open` / `calendar-open` на `TopBar`.
   - В `crates/favor-shell/ui/common.slint`, `panel.slint`, `control.slint`, `lock.slint` добавлены:
     - поля `has-wifi`, `ethernet-connected`, `ethernet-name`, `has-bt` в `ShellState` и `icon` в `Notice` (чтобы растровые/SVG-иконки из `apps::find_icon` не закрашивались белым через `AppTile.colorize`);
     - реальная индикация сети на верхней панели: при активном Wi-Fi — значок уровня сигнала (`wifi-1`/`wifi-2`/`wifi`), при отсутствии Wi-Fi (например, в VM) — проводная сеть (`Icons.globe`) либо «нет сети» (`Icons.wifi-off`), при отсутствии батареи (`battery < 0`) значок и проценты батареи полностью скрыты;
     - локализованная подсветка выходных в календаре (пн–вс для `ru`/`uk`, вс–сб для `en`) и клик по уведомлению в истории (`open-notice`).
   - В `crates/favor-shell/src/topbar.rs` сразу при инициализации `TopBarLayer` сбрасываются превью-заглушки (`76%`, `Home-5G` и т.д.) на нейтральные значения `SystemStatus::default()`, а при старте композитора сразу подставляются реальные данные из sysfs.
   - Добавлен `crates/favor-shell/src/notify.rs`: разбор строкового/JSON-протокола `favor-notifyd` (`show`, `item`, `close`, `dnd`, `end`, `ok`, `error`), очередь баннеров `BannerQueue` (до 3 одновременно, очередь переполнения, таймаут 5 с / `timeout_ms`, липкие критические `urgency=2` и `timeout_ms=0`, замена по `id`, фильтрация DND, локальные баннеры ошибок) и история `NotificationHistory` (свежие сверху, счётчик непрочитанных).
   - Добавлен `crates/favor-shell/src/control.rs`: контроллеры `ControlCenterLayer`, `CalendarLayer`, `OsdLayer`, `BannerLayer`, структура `SystemStatus`, иконки уведомлений через `favor_shell::apps::find_icon` с запасными системными глифами, календарная сетка через `favor_shell::clock::{month_grid, month_title, weekday_headers}`.
   - Обновлён `crates/favor-shell/src/bin/favor-shell-preview.rs` под новое поле `Notice.icon`.

2. **Живое системное состояние, D-Bus, `favor-notifyd`, OSD и анимации (`crates/favor-comp/`)**:
   - В `crates/favor-comp/Cargo.toml` подключена разрешённая зависимость `favor-sys.workspace = true`.
   - Добавлен `crates/favor-comp/src/sys_monitor.rs`:
     - `ensure_session_dbus()` — при отсутствии `DBUS_SESSION_BUS_ADDRESS` запускает `dbus-daemon --session --address=unix:path=$XDG_RUNTIME_DIR/bus --fork` до запуска клиентов и выставляет `DBUS_SESSION_BUS_ADDRESS` и `XDG_CURRENT_DESKTOP=favor` (также пробрасываются дочерним процессам в `builtin_shell.rs`, `input_handler.rs`, `supervisor.rs`, `ipc.rs`);
     - `probe_sysfs_fast()` — быстрый неблокирующий опрос `/sys/class/power_supply`, `/sys/class/backlight`, `/sys/class/net` (Wi-Fi/Ethernet), `/sys/class/rfkill`, `/sys/class/bluetooth` до первого кадра;
     - `SysWorkerHandle` — фоновый поток с объединением быстрых движений ползунков, ограничением частоты опроса `wpctl` не чаще 1 раза в 2 с (фоновый таймер 6 с в простое / 2.5 с при открытом центре управления), выполнением действий плиток Wi-Fi / Bluetooth / «Режим полёта» (`rfkill block/unblock all`) в фоне с выводом ошибок коротким баннером;
     - `PowerSupplyWatcher` — inotify на `/sys/class/power_supply`;
     - `NotifyClientHandle` — клиент `$XDG_RUNTIME_DIR/favor-notify.sock` (`list` + `subscribe`, авто-запуск `favor-notifyd` при отсутствии сокета, автоматическое переподключение при перезапуске демона, неблокирующая отправка `dismiss` / `action` / `clear` / `dnd on|off`).
   - В `crates/favor-comp/src/builtin_shell.rs`, `render.rs`, `input_handler.rs`, `state.rs`:
     - клик по индикаторам открывает `ControlCenter`, клик по часам — `CalendarPopover`, оба с анимацией масштаба `0.96 → 1.0` и прозрачности за 180 мс (`Tween` + `render_element_transformed` для GLES и Software); клик вне или Esc закрывает; перетаскивание ползунков громкости/яркости продолжается даже при выходе курсора за границы поповера;
     - плитка темы переключает `Settings.appearance.dark`, сохраняет `favor.toml` (все приложения подхватывают тему) и обновляет обои/декорации/слои оболочки; «Не беспокоить» отправляет `dnd on|off` и скрывает некритические баннеры; «Снимок экрана» закрывает центр управления и снимает экран как Print;
     - клавиши громкости/mute/яркости обновляют состояние через `SysWorkerHandle` и показывают `Osd` над доком на 1.5 с;
     - исправлено замечание проверки от 07.12 (в VM без батареи и Wi-Fi больше нет заглушек `76%` и Wi-Fi — батарея скрыта, показана проводная сеть или «нет сети»).

3. **Тесты**:
   - В `crates/favor-shell`: тесты парсера JSON/строк `favor-notifyd`, `BannerQueue` (таймауты, критические, переполнение, замены, DND), `NotificationHistory`, листания календаря, программного рендера `ControlCenter`/`CalendarPopover`/`Osd`/`Banner`.
   - В `crates/favor-comp`: unit-тесты `sys_monitor` (парсинг `iw link`, фильтрация сетевых интерфейсов, roundtrip клиента `favor-notifyd` через `UnixListener`) и интеграционный тест `tests/control_notify_integration.rs` (реальный статус без батареи/Wi-Fi, открытие/закрытие поповеров по клику/вне/Esc, баннеры/история/DND/OSD).

### Что не сделано
- Проверка в QEMU (`notify-send`, ползунок громкости, переключение темы в запущенном образе) не запускалась локально в рамках задания — проверяется принимающей стороной.
- Новые строки `@tr(...)` не добавлялись, все используемые строки уже присутствуют в `crates/favor-shell/po/`.

### Проверенные команды
- `cargo build --offline -p favor-shell -p favor-comp` — успешно, 0 предупреждений.
- `cargo clippy --offline -p favor-shell -p favor-comp --no-deps --all-targets -- -D warnings` — успешно, 0 предупреждений.
- `cargo test --offline -p favor-shell -p favor-comp` — все тесты прошли (`favor-shell`: 39 passed; `favor-comp`: 68 unit + 3 `favor-ctl` + 2 `control_notify_integration` + 2 `dock_input_integration` + 10 `input_focus_integration` + 2 `protocols_integration` = 87 passed, 0 failed).

### Вопросы
Нет.

## Готово у Claude дополнительно
`favor_shell::clock::{month_grid, month_title, weekday_headers}` — сетка месяца (6×7, пн/вс),
заголовки дней и месяца на ru/uk/en.

## Замечания проверки (VM, 07.12)
- Верхняя панель в VM без батареи и Wi-Fi показывает «76%», значок батареи и Wi-Fi —
  это заглушки. Значки и проценты должны браться из реальных данных (`/sys/class/power_supply`,
  favor-sys wireless/ethernet); нет батареи — значка батареи нет; нет Wi-Fi — показать
  проводную сеть или «нет сети».
