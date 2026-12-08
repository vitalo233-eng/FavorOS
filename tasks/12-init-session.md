# 12 — Запуск новой оболочки из init, резервный режим

План: этап D. Правила: `tasks/README.md`. Опирается на 01–11.

## Можно менять
`crates/favor-init/` (функции запуска сессии), `os-builder/build-image.sh` (только
добавление файлов новой оболочки), `crates/favor-comp/` (флаги командной строки).

## Уже сделано Claude (не переделывать, только опираться)
`crates/favor-init/src/main.rs`: `launch_favor_session()` — seatd, сессионный D-Bus,
окружение (`favor_session_env`), `setsid` для всех процессов сессии, перезапуск favor-comp с
откатом на favor-dwm после 3 падений за минуту, `favor.legacy=1`, журнал
`/var/log/favor-session.log`, в живом режиме — `favor-install` как клиент (код 3 → остаётся
рабочий стол), иначе `favor-help --first-run`; подборка осиротевших зомби. Это пункты 1, 6, 7.
Проверено в QEMU (живой режим, установка на RAID 1, загрузка с дисков).

## Что сделать (оставшееся)
1. `favor-init` запускает `seatd` и `favor-comp` (вместо `favor-dwm` + `favor-shell`) с
   окружением сессии (`XDG_RUNTIME_DIR=/run/user/0` или текущее, `FAVOR_ROOT`, локаль из
   `Settings.locale`, `XCURSOR_THEME=Adwaita`), перезапуск при падении (до 3 раз за минуту),
   после — откат на старую сессию `favor-dwm` (пока она в образе) и запись причины в
   `/var/log/favor-session.log`.
2. Живой режим с флешки: `favor-comp --installer` — сессия без дока, сразу окно `favor-install`
   (полноэкранное, без заголовка), кнопка «Попробовать FavorOS без установки» завершает установщик
   с кодом 3 — тогда запусти обычную сессию (док, панель) поверх той же `favor-comp`. Установленная система — обычная сессия.
3. `favor-comp --exec <cmd>` уже есть — добавить автозапуск из
   `C:\Users\<имя>\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup` и
   `~/.config/autostart/*.desktop`.
4. Логи композитора — `/var/log/favor-comp.log` с ротацией (1 МБ × 3).

## Критерии приёмки
Сборка/clippy/тесты; Claude проверит в QEMU: загрузка образа сразу в новую оболочку,
установщик в живом режиме, откат при искусственном падении (`FAVOR_COMP_CRASH=1`).

## Отчёт исполнителя

### Что сделано
1. **Живой режим `favor-comp --installer` и переход в обычную сессию без перезапуска (пп. 2, 8):**
   - В `crates/favor-comp/src/main.rs` добавлен флаг `--installer`, передаваемый в `udev::run_udev` и `winit::run_winit`.
   - В `crates/favor-comp/src/builtin_shell.rs`, `state.rs`, `wm/mod.rs`, `shell/xdg.rs`, `input_handler.rs` реализован режим установщика:
     - скрыты и не инициализируются верхняя панель, док, рабочий стол, обзор, поповеры и экран блокировки; рабочая область занимает весь экран;
     - корневое окно установщика (`favor-install`) разворачивается на весь экран без заголовка (`State::Fullscreen`, `decoration_mode = ServerSide`, `is_ssd = false`), запрещены его перемещение/изменение размера/выход из полноэкранного режима и десктопные горячие клавиши (при сохранении переключения раскладки `LayoutNext`, громкости/яркости, скриншотов и меню питания).
   - В `crates/favor-comp/src/supervisor.rs` добавлен `spawn_installer_supervisor`: следит за кодом выхода установщика (`--exec /usr/bin/favor-install` или `/usr/bin/favor-install` по умолчанию); при выходе с кодом `3` («Попробовать FavorOS без установки») отправляет сигнал в event loop (`exit_installer_mode()`), который включает обычную сессию (верхняя панель, док, рабочий стол, обзор, автозапуск и `favor-help --first-run`) без перезапуска композитора; при другом коде выхода перезапускает установщик с backoff.
   - В `crates/favor-init/src/main.rs` внесена минимальная правка в `launch_favor_session()`: в живом режиме запускает `favor-comp --installer --exec /usr/bin/favor-install` (вместо отдельного клиента `favor-install`), а сырой stdout/stderr композитора перенаправляет в `/var/log/favor-session.log`, чтобы не мешать ротации `/var/log/favor-comp.log`.
2. **Автозапуск при входе в обычную сессию (п. 3):**
   - Добавлен модуль `crates/favor-comp/src/autostart.rs`: сканирует `C:\Users\<имя>\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup` (`.exe`, `.msi`, `.bat`, `.cmd`, `.lnk` через `favoros`, `.desktop`, `.sh` и исполняемые файлы; пропускает `desktop.ini` и скрытые файлы) и `~/.config/autostart/*.desktop` (учитывает `Hidden`, `X-GNOME-Autostart-enabled`, `X-FavorOS-Autostart-enabled`, `OnlyShowIn`/`NotShowIn`, `TryExec`, `Terminal`, `Path` и коды полей `%U`/`%f`).
   - Автозапуск выполняется один раз через `FavorState::run_autostart_once()` при старте обычной сессии (или после выхода из режима установщика по коду `3`), дочерние процессы отслеживаются и убираются через `reap_children()`.
3. **Ротация логов композитора `/var/log/favor-comp.log` 1 МБ × 3 (п. 4) и `FAVOR_COMP_CRASH=1`:**
   - Добавлен модуль `crates/favor-comp/src/logging.rs` с `RotatingLogFile` и `RotatingMakeWriter` (1 МБ, до 3 архивов `.1`, `.2`, `.3`, fallback на stderr при отсутствии прав записи, логирование паник через `panic::set_hook`).
   - В `crates/favor-comp/src/main.rs` добавлена проверка `FAVOR_COMP_CRASH=1` после инициализации логов (логирует причину и завершается с кодом `1` для проверки отката на `favor-dwm` в QEMU).
4. **Защита управляющего сокета IPC (п. 5):**
   - В `crates/favor-comp/src/ipc.rs` сразу после `bind` выставляются явные права `0600` (`bind_secured_listener`), а при каждом `accept` проверяется `SO_PEERCRED` (`rustix::net::sockopt::socket_peercred`) — принимаются только клиенты с `uid` сессии или `0`.
5. **Исправления по замечаниям проверки (из приёмки 10–11):**
   - Поповеры (`ControlCenter`, `CalendarPopover`) в `crates/favor-shell/ui/common.slint` и `crates/favor-shell/ui/control.slint`: при отсутствии размытия фона (`ShellState.has-blur == false`, в т.ч. на программном рендере) фон поповеров делается почти непрозрачным (`alpha = 0.96`, ≥ 0.94) в тёмной и светлой темах.
   - Экран блокировки в `crates/favor-shell/ui/lock.slint`: добавлен `wrap: word-wrap;` для подсказки разблокировки и статусной строки, чтобы русская подсказка «Нажмите любую клавишу или кликните, чтобы разблокировать» не обрезалась.
6. **`os-builder/build-image.sh`:** проверен — все бинарники и файлы новой оболочки (`favor-comp`, `favor-ctl`, `favor-install`, `favor-help`, `favor-portal`, `favor-notifyd`, `seatd`, `udevd`, `dbus-daemon`, `.desktop`, иконки, порталы) уже упакованы, правок не потребовалось.

### Что не сделано
- Проверка в QEMU не запускалась (выполняется при приёмке Claude).

### Проверки
- `cargo test --offline -p favor-shell` — прошёл (44/44 теста, включая проверку `alpha >= 240` у программно отрендеренного `CalendarPopover`).
- `cargo test --offline -p favor-comp` — прошёл (75 unit-тестов + 4 теста `favor-ctl` + 24 интеграционных теста в 6 наборах, включая новые тесты `logging`, `autostart`, `ipc` (`0600` + `SO_PEERCRED`) и `tests/installer_session_integration.rs`).
- `cargo clippy --offline -p favor-comp --no-deps --all-targets -- -D warnings` — без предупреждений.
- `cargo clippy --offline -p favor-shell --no-deps --all-targets -- -D warnings` — без предупреждений.
- `cargo clippy --offline -p favor-init --no-deps` — без предупреждений в изменённом коде (2 старых предупреждения в `try_switch_root_live_media`, не относящихся к заданию).
- `cargo build --offline -p favor-init` и `cargo build --offline -p favor-comp` — сборка успешна.

### Вопросы
Нет.

## Дополнительно (замечание проверки)
5. Управляющий сокет `/run/favor-comp.sock` умеет `exec` — выставь ему права `0600` сразу
   после `bind` и проверяй `SO_PEERCRED` (принимать только uid сессии/0). Внутри Flatpak он
   не виден (свой /run), но права должны быть явными, а не зависеть от umask.

6. При входе в обычную сессию запускай `favor-help --first-run` (он сам ничего не покажет,
   если пользователь выключил «Показывать при запуске»).
7. Сессия: запусти `dbus-daemon --session --address=unix:path=$XDG_RUNTIME_DIR/bus --fork`
   (если задача 10 ещё не сделала), выстави `DBUS_SESSION_BUS_ADDRESS`, `XDG_CURRENT_DESKTOP=favor`,
   `XDG_SESSION_TYPE=wayland`, `WAYLAND_DISPLAY` всем дочерним процессам — тогда Flatpak-
   приложения найдут xdg-desktop-portal и наш бэкенд `favor-portal` (выбор файлов, тёмная
   тема; он активируется через D-Bus сам, файлы уже в образе).

8. Пункт 2 в новой форме: init (живой режим) запускает `favor-comp --installer`; в этом режиме
   композитор не показывает док и обзор, окно `favor-install` разворачивает на весь экран без
   заголовка; когда процесс `favor-install` завершился с кодом 3 (его запускает init — передай
   его PID через `FAVOR_INSTALLER_PID` или пусть композитор сам запускает установщик через
   `--exec favor-install` и следит за кодом выхода) — переход в обычную сессию без перезапуска.
   Правку в init сделай минимальной, в стиле существующего `launch_favor_session()`.

## Замечания проверки (из приёмки 10–11)
- Поповеры (календарь, центр управления) на программном рендере слишком прозрачные: сквозь
  календарь читается текст окна под ним. Без размытия делай фон почти непрозрачным (≥ 0.94).
- Экран блокировки: подсказка «Нажмите любую клавишу или кликните, чтобы ра…» обрезана —
  перенос строки или ширина по тексту.
