# 11 — Блокировка, вход, меню питания

План: этап B. Правила: `tasks/README.md`. Опирается на 04 (session-lock), 06, 10.

## Готово у Claude
`crates/favor-shell/ui/lock.slint` — `LockScreen`; `power.slint` — `PowerMenu`;
`favor-install` хранит пароль в `<root>/system/favor-install.toml` (`password_hash` формата
`favor-sha256:<salt>:<hex>`, проверка — `favor_install::auth::verify_password`).

## Можно менять
`crates/favor-comp/`, `crates/favor-shell/`; зависимость `favor-install = { path = "../favor-install" }`
для `auth::verify_password` разрешена.

## Что сделать
1. Встроенная блокировка (без внешнего клиента): Super+L, кнопка в центре управления, простой
   `Settings.session.lock_after_min`, перед сном. Экран блокировки поверх всего, ввод — только
   ему; обои — вариант `lock` текущих живых обоев (размытие/затемнение шейдером, `u_lock`).
   Часы крупно; клик/клавиша — поле пароля (анимация сдвига, `unlock-stage`), Enter — проверка
   в фоновом потоке, неверно — встряхивание поля и сообщение, после 5 ошибок — пауза 30 с.
   Без пароля — разблокировка любой клавишей.
2. Автовход (`Settings.session.auto_login`): при запуске сессии без пароля сразу рабочий стол;
   иначе — экран блокировки как экран входа.
3. `PowerMenu` (кнопка питания на панели, клавиша XF86PowerOff): Заблокировать, Выйти
   (перезапуск сессии), Сон (`echo mem > /sys/power/state`, перед ним блокировка), Перезагрузка
   (сигнал SIGTERM процессу 1 — так требует `favor-init`), Выключение (SIGUSR2 процессу 1).
   Esc — отмена. Анимация появления 200 мс.
4. Гашение экрана по `Settings.session.screen_off_min` (DPMS из задачи 04) — до блокировки,
   если блокировка раньше.

## Критерии приёмки
Сборка/clippy/тесты (паузы после ошибок, выбор действий); в QEMU: блокировка/разблокировка
паролем, автовход, перезагрузка и выключение из меню.

## Отчёт исполнителя

### Сделано
1. **Встроенный экран блокировки (`LockScreen`)**:
   - Добавлен слой `LockScreenLayer` в `crates/favor-shell/src/lock.rs` (GL/FemtoVG и software рендер) и `LockScreenWindow` в `crates/favor-shell/ui/shell.slint`; в `crates/favor-shell/ui/lock.slint` фон прозрачен при `wallpaper.width == 0`, чтобы снизу рисовались живые обои композитора с `u_lock` (размытие/затемнение шейдером), сохранена совместимость с `ShellPreview`.
   - Подключена зависимость `favor-install = { path = "../favor-install" }` в `crates/favor-shell/Cargo.toml`: чтение `password_hash` из `<root>/system/favor-install.toml` и проверка через `favor_install::auth::verify_password` в фоновом потоке с немедленным пробуждением event loop через `calloop::ping`.
   - Реализованы крупный экран часов, переход по клику/клавише к полю пароля (`unlock-stage`), встряхивание поля при неверном пароле (380 мс) с сообщением об ошибке, блокировка ввода на 30 с после 5 неудачных попыток (`LockThrottle`), и мгновенная разблокировка любой клавишей/кликом при отсутствии пароля.
   - В `crates/favor-comp/` (`builtin_shell.rs`, `input_handler.rs`, `render.rs`, `state.rs`, `udev.rs`): активация по `Super+L`, кнопке в `ControlCenter`, таймеру простоя `Settings.session.lock_after_min`, перед `Sleep` и при запуске сессии. Экран блокировки рисуется поверх всего (с опциональным `PowerMenu` поверх него), перехватывает весь клавиатурный и указательный ввод, отключает хот-корнер, DnD и все десктопные шорткаты.
2. **Автовход (`Settings.session.auto_login`)**:
   - В `FavorState::apply_startup_lock_policy()` (вызывается при старте сессии в `FavorState::init`) при отсутствии пароля или `auto_login = true` сразу открывается рабочий стол; при установленном пароле и `auto_login = false` сессия стартует на встроенном `LockScreen`.
3. **Меню питания (`PowerMenu`)**:
   - Добавлен слой `PowerMenuLayer` в `crates/favor-shell/src/power.rs` и `PowerMenuWindow` в `crates/favor-shell/ui/shell.slint`; в `crates/favor-shell/ui/power.slint` добавлены `show-lock`, `show-logout` и `progress` для 200 мс анимации появления/закрытия.
   - Открытие по кнопке питания на верхней панели (`TopBar`), кнопке питания в `ControlCenter`, клавише `XF86PowerOff` (в т.ч. поверх экрана блокировки) и иконке питания на `LockScreen`; `Esc` или клик по фону закрывают меню.
   - Реализованы действия: Заблокировать (`lock_builtin_session`), Выйти (чистое завершение композитора для перезапуска сессии через `favor-init`), Сон (блокировка экрана + запись `mem` в `/sys/power/state`), Перезагрузка (`SIGTERM` процессу PID 1), Выключение (`SIGUSR2` процессу PID 1).
4. **Таймеры простоя (`lock_after_min` и `screen_off_min`)**:
   - В `crates/favor-comp/src/protocols/idle.rs` и `state.rs` добавлен независимый таймер `lock_after_min` рядом с DPMS `screen_off_min`: гашение экрана по DPMS работает согласованно с автоблокировкой (как до, так и после неё), а активность пользователя пробуждает DPMS без снятия блокировки.
5. **Исправление всех замечаний проверки из задачи 10**:
   - **Геометрия/hit-testing `TopBar`**: `PanelButton` (`ui/common.slint`) получил явные `width: parent.width; height: parent.height;` для `TouchArea`; в `ui/panel.slint` панель переведена на явную 3-зонную вёрстку со строго центрированной кнопкой даты/часов, правой группой индикаторов по `preferred-width` и отдельной кнопкой питания. Заодно исправлена утечка неявного `ClickGrab` в `shell_on_pointer_button_pre`/`on_pointer_button` при отпускании клика в `ControlCenter`. Добавлены unit-тест (`topbar_1600_button_hit_regions`) и интеграционный тест в `control_notify_integration.rs` на `1600×1000` масштаб 1 (клик по центру часов → `CalendarPopover`, клик по `x=880` не открывает `ControlCenter`, клик по индикаторам → `ControlCenter`, клик по кнопке питания → `PowerMenu`).
   - **Плитки Wi-Fi и Bluetooth без адаптера**: в `ui/control.slint` добавлено свойство `enabled` для `QuickTile`; при отсутствии адаптера (`!has-wifi` / `!has-bt`) выводится `@tr("No adapter")` («Нет адаптера» / «Немає адаптера»), плитка визуально неактивна и не реагирует на клики (дополнительно защищено в `handle_control_action`). Переводы добавлены в `crates/favor-shell/po/translations.tsv`, `po/ru/LC_MESSAGES/favor-shell.po` и `po/uk/LC_MESSAGES/favor-shell.po` в формате `tools/po.py` (обновлены напрямую, так как запуск `python3` в оболочке не разрешён).
   - **`favor-ctl notify <заголовок> [текст]`**: реализован чистый Rust-клиент D-Bus (`org.freedesktop.Notifications.Notify`) в `crates/favor-comp/src/bin/favor-ctl.rs` без внешних зависимостей, с поддержкой `DBUS_SESSION_BUS_ADDRESS` и `FAVOR_NOTIFY_NAME` и unit-тестом wire-обмена.

### Не сделано / оставлено на приёмку
- Интерактивная проверка в QEMU (блокировка/разблокировка паролем, автовход, перезагрузка/выключение из `PowerMenu`, живой D-Bus `favor-ctl notify`) выполняется на этапе приёмки с образом VM.

### Проверки
- `cargo clippy --offline --manifest-path /home/sotiomake/.gemini/antigravity/scratch/favoros/Cargo.toml -p favor-shell --no-deps --all-targets -- -D warnings` — OK (0 предупреждений).
- `cargo clippy --offline --manifest-path /home/sotiomake/.gemini/antigravity/scratch/favoros/Cargo.toml -p favor-comp --no-deps --all-targets -- -D warnings` — OK (0 предупреждений).
- `cargo test --offline --manifest-path /home/sotiomake/.gemini/antigravity/scratch/favoros/Cargo.toml -p favor-shell` — OK (44 passed, 0 failed).
- `cargo test --offline --manifest-path /home/sotiomake/.gemini/antigravity/scratch/favoros/Cargo.toml -p favor-comp` — OK (94 passed, 0 failed: 68 lib + 4 `favor-ctl` + 3 `control_notify_integration` + 2 `dock_input_integration` + 10 `input_focus_integration` + 5 `lock_power_integration` + 2 `protocols_integration`).
- `cargo build --offline --manifest-path /home/sotiomake/.gemini/antigravity/scratch/favoros/Cargo.toml -p favor-comp` — OK.

## Замечания проверки (из приёмки 10, QEMU 1600×1000, масштаб 1)
- Клик по дате/часам в центре верхней панели НЕ открывает календарь: при x≈840 нет даже
  подсветки нажатия, при x≈880 открывается центр управления (а не календарь). Индикаторы
  справа (x≈1522) открывают центр управления правильно. Проверь, какие кнопки `TopBar`
  получают клик (позиции `PanelButton` в Slint против того, что считает композитор),
  и добавь интеграционный тест: клик по середине часов открывает `CalendarPopover`,
  клик по индикаторам — `ControlCenter`.
- Плитка Wi‑Fi в VM без Wi‑Fi-адаптера пишет «Выключено»; без адаптера пиши
  «Нет адаптера» и делай плитку неактивной (то же для Bluetooth).
- В образе нет `notify-send`: добавь в `favor-ctl` команду `notify <заголовок> [текст]`
  (через org.freedesktop.Notifications) — нужна для проверки баннеров.
