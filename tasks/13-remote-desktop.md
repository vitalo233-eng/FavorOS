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
(допиши сюда)
