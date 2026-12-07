# 13 — Удалённый рабочий стол (VNC + мост xrdp) в новой сессии

Правила: `tasks/README.md`. Нужна до задачи 19 (удаление старых `winos-dwm`/`winos-shell`):
сейчас RDP/VNC из «Параметры → Удалённый доступ» работают только через старый `winos-dwm`.

## Что есть
- `crates/winos-dwm/src/vnc.rs` — VNC-сервер на чистом Rust (RFB 3.8, VNC-пароль/DES,
  слушатель `0.0.0.0:<vnc_port>` + локальный `127.0.0.1:5901` для `xrdp`, конфиг
  `<root>/system/winos-remote.toml`, `keysym_to_evdev`). Интерфейс: `RemoteDesktopHost::start`,
  `has_clients`, `publish_frame(w, h, &[u32])`, `drain_input_events`, `poll_config_reload`.
- `crates/wili-comp`: offscreen-рендер `ScreenshotRenderer::capture_elements_rgba` (GLES и
  Pixman), протокол screencopy.
- `crates/wili-settings/src/system.rs` пишет `winos-remote.toml` (ssh/rdp/vnc вкл/выкл).
- `os-builder/build-image.sh` уже кладёт xrdp с `xrdp.ini`, указывающим на `127.0.0.1:5901`.

## Можно менять
Новый крейт `crates/wili-remote/` (добавь в workspace), `crates/wili-comp/`. В `winos-dwm`
ничего не менять (его удалят в 19) — код VNC перенеси копией в `wili-remote` и отвяжи от
`winos_dwm::input` (свой тип событий ввода).

## Что сделать
1. `crates/wili-remote`: `RemoteDesktopHost` из `vnc.rs` + его тесты, без зависимостей от
   winos-dwm. Конфиг — тот же `winos-remote.toml`, живая перезагрузка.
2. `wili-comp`: если в конфиге включён VNC или RDP — поднять хост. Пока есть клиенты:
   снимать кадр основного вывода (тот же путь, что для `wili-ctl screenshot`) только после
   повреждения (damage) и не чаще 15 к/с; без клиентов — ноль работы и ноль кадров в простое.
   Ввод от клиента: абсолютный указатель (с учётом масштаба), кнопки, колесо, клавиши через
   `keysym_to_evdev` → в seat композитора как обычный ввод (фокус, хоткеи работают).
3. Экран блокировки должен показываться и удалённому клиенту (рисуется в кадр), ввод с
   клиента разблокирует так же, как локальный.
4. Тесты: юнит-тесты протокола (рукопожатие, пароль, FramebufferUpdate raw), интеграционный
   тест в `wili-comp/tests/`: TCP-клиент подключается к хосту на свободном порту, получает
   кадр нужного размера, отправляет клик — композитор получает нажатие.
5. Простой: `wili-ctl stats` без клиентов — 0 кадров/10 с.

## Отчёт исполнителя

### Что сделано
1. **`crates/wili-remote/`** (добавлен в workspace `Cargo.toml`, без зависимостей от `winos-dwm` и без внешних крейтов, без `unsafe` и без `unwrap()` в рабочих путях):
   - Перенесён RFB 3.8 сервер и локальный мост `xrdp` (`127.0.0.1:5901`) с DES-аутентификацией RFC 6143, режимом `view_only`, поддержкой `DesktopSize` (-223) и файлом статуса `/run/winos-vnc.status`.
   - Введён собственный тип событий ввода `RemoteInputEvent` (`Key`, `PointerMotion`, `PointerButton`, `PointerScroll`) и расширенный `keysym_to_evdev` (ASCII, спецклавиши, модификаторы, `Super_L`/`Super_R`, навигация, кириллица).
   - Конфиг `winos-remote.toml` с живой перезагрузкой (`reload_config_now` и `poll_config_reload`), чистой остановкой/перезапуском слушателей и уведомлением цикла композитора через `HostNotifier` (`ClientConnected`, `ClientDisconnected`, `InputReady`) и `Condvar` ожидания кадра.
   - Добавлена конвертация `rgba_to_xrgb_u32` / `publish_frame_rgba` для буферов `Fourcc::Abgr8888` из `ScreenshotRenderer`.
   - Юнит-тесты протокола: NIST-вектор DES и VNC auth, рукопожатие RFB 3.8 с паролем, без пароля и с неверным паролем, `FramebufferUpdate` (Raw), `view_only`, каналы RGBA→XRGB, `keysym_to_evdev`, загрузка и живая перезагрузка `winos-remote.toml`.
2. **`crates/wili-comp/`** (`src/remote.rs`, `src/state.rs`, `src/udev.rs`, `src/winit.rs`, `src/lib.rs`, `Cargo.toml`):
   - Добавлен модуль `remote`: запуск `RemoteDesktopHost` при включённом `vnc_enabled` или `rdp_enabled` в `<root>/system/winos-remote.toml`, живая перезагрузка через существующий `ConfigInotifyWatcher` (добавлен `winos-remote.toml`, без таймеров опроса).
   - Событийная доставка событий хоста в `calloop` через `calloop::channel`: без клиентов — ноль работы, ноль таймеров и ноль кадров в простое; при наличии клиентов — offscreen-захват основного вывода через `ScreenshotRenderer::capture_output_rgba` (GLES и Pixman, тот же путь, что у `wili-ctl screenshot`) только после повреждения (damage) или при подключении клиента, с ограничением не чаще 15 к/с (`REMOTE_FRAME_INTERVAL = 67 ms`) и одноразовым отложенным таймером для доставки последнего повреждённого кадра.
   - Инъекция удалённого ввода через `RemoteInputBackend` в стандартный путь `process_input_event_windowed` (абсолютный указатель с учётом `fractional_scale` основного вывода, кнопки мыши, колесо, клавиши через `keysym_to_evdev` → фокус, хоткеи, переключение рабочих столов и раскладок).
   - Экран блокировки (встроенный `LockScreen` и `ext-session-lock-v1`) попадает в кадр через `output_elements` и разблокируется вводом с удалённого клиента так же, как локальным.
3. **Интеграционные тесты** (`crates/wili-comp/tests/remote_desktop_integration.rs`):
   - `tcp_vnc_client_receives_frame_and_sends_scaled_click_and_hotkeys`: TCP-клиент подключается к хосту на свободном порту с паролем DES, получает кадр 1280×720 (масштаб 2.0), отправляет клик по кнопке ControlCenter (с пересчётом масштаба) → композитор получает нажатие и открывает ControlCenter; проверяются `Escape` и хоткей `Super+2`.
   - `remote_client_sees_lock_screen_and_unlocks_with_password`: клиент видит кадр экрана блокировки (отличается от рабочего стола) и разблокирует сессию вводом пароля + `Enter` по TCP.
   - `idle_without_clients_does_zero_captures_and_live_reload_stops_host`: без клиентов ноль захватов и `frame_stats.snapshot().frames == 0`, живая перезагрузка конфига останавливает слушатель.

### Что не сделано
- Живой ручной прогон `wili-comp` + `wili-ctl stats` на реальном DRM/winit-экране не выполнялся (среда без дисплея); отсутствие кадров и пробуждений в простое без клиентов проверено юнит- и интеграционными тестами (`frame_stats.snapshot().frames == 0`, `needs_immediate_capture() == false`, zero-wakeup inotify/channel).

### Команды проверки
- `cargo test --offline -p wili-remote` — 6 passed, 0 failed.
- `cargo clippy --offline -p wili-remote --all-targets` — 0 warnings.
- `cargo test --offline -p wili-comp` — 77 lib + 4 `wili-ctl` + 27 integration tests (включая 3 новых в `remote_desktop_integration`) passed, 0 failed.
- `cargo clippy --offline -p wili-comp --all-targets` — 0 warnings в `wili-remote` и `wili-comp`.
- `cargo build --offline -p wili-remote` и `cargo build --offline -p wili-comp` — успешно, без предупреждений.

### Вопросы
Нет.
