# 05 — Экраны, раскладки и системные сочетания в favor-comp

План: `docs/SHELL2-PLAN.md`, этап A. Правила: `tasks/README.md`. Опирается на 01–04.

## Цель
Управление дисплеями на лету (разрешение, частота, масштаб, поворот, несколько мониторов) и
полноценная клавиатура/мышь/тачпад из настроек FavorOS — без перезапуска композитора.

## Можно менять
`crates/favor-comp/`. Читать/использовать: `crates/favor-config` (Settings), `crates/favor-input`
(`layout.rs` — InputConfig/xkb_options, `shortcuts.rs` — ACTIONS/Shortcuts). В `favor-config`
можно ДОБАВИТЬ раздел `display` (см. п.1) — только добавлять поля с `#[serde(default)]`, ничего
не переименовывать; обнови тест сериализации в этом крейте.

## Что сделать
1. **Конфиг дисплеев** `favor_config::Display { outputs: Vec<OutputConfig> }`, где
   `OutputConfig { name (коннектор, напр. "eDP-1"), make_model (для узнавания монитора при
   смене порта), enabled, mode: Option<(w,h,refresh_mhz)>, scale: f64 (1.0..3.0, шаг 0.25),
   transform ("normal"/"90"/"180"/"270"), position: Option<(x,y)>, vrr: bool, primary: bool }`.
   По умолчанию: предпочтительный режим монитора с наибольшей частотой при этом разрешении,
   масштаб авто (≥ 2.0 при DPI > 190, 1.5 при > 140, иначе 1.0), мониторы слева направо.
2. **Применение на лету** (udev): смена режима через атомарный коммит DRM (test-only коммит
   сначала; если не прошёл — откат и сообщение в журнал); масштаб — `Output::change_current_state`
   + `wl_output.scale`/fractional-scale; поворот — transform; VRR — свойство `VRR_ENABLED`,
   если коннектор поддерживает `vrr_capable`. Перечитывать при изменении файла
   (`favor_config::Watcher`) и по IPC.
3. **Горячее подключение**: новый монитор — включить по конфигу или по умолчанию, окна с
   отключённого монитора перенести на основной (с сохранением относительного положения),
   рабочие столы — общие для всех мониторов (как GNOME по умолчанию), панель/док позже
   будут на основном.
4. **IPC** (сокет из 02, + `favor-ctl`): `outputs` (JSON: имя, производитель/модель, режимы
   со списком частот, текущий режим, масштаб, transform, vrr_capable, физический размер мм),
   `output <name> mode <w>x<h>@<hz>`, `output <name> scale <f>`, `output <name> transform <t>`,
   `output <name> enable|disable`, `output <name> primary`, `output <name> position <x>,<y>`. Команда сразу
   применяет и сохраняет в `favor.toml`. Для Settings нужен «пробный режим»: `output ... mode
   ... --try 15` — через 15 с откат, если не пришло `output-confirm`.
5. **Клавиатура**: раскладки/варианты/опции xkb из `favor_input::InputConfig` (файл
   `input.conf`, как в старой системе), переключение по сочетанию из `xkb_options`
   (grp:...) и по IPC `layout next|<index>`; текущая раскладка — в IPC `status` и
   событием в сокет-подписку (`subscribe` → поток строк `layout <idx> <short-name>`,
   `workspace <n>`, `focus <id>`) для панели. Повтор клавиш (delay/rate) из конфига.
   NumLock включён при старте (опция). Перечитывать при изменении файла.
6. **Мышь и тачпад** (libinput): скорость, профиль ускорения (flat/adaptive), естественная
   прокрутка (отдельно мышь/тачпад), tap-to-click, прокрутка двумя пальцами, отключение
   тачпада при наборе (dwt), правый клик по углу/двумя пальцами. Если в `Settings` нет
   полей — добавь раздел `pointer` в `favor-config` (как в п.1, с `#[serde(default)]`).
7. **Системные сочетания** — по таблице `favor_input::Shortcuts` (`shortcuts.conf`), вызывают
   внутренние действия композитора: переключение раскладки, столы, окна (уже из 03),
   скриншот (весь экран/окно/область → `~/Изображения/Снимки экрана/…png` с локализованным
   именем папки по `xdg-user-dirs`, если нет — `~/Pictures/Screenshots`), громкость и яркость
   (XF86Audio*/XF86MonBrightness* — через `favor-sys`, если функции есть; иначе `wpctl` /
   запись в `/sys/class/backlight/*/brightness`), блокировка (Super+L — пока просто событие
   `lock` в сокет-подписку), выключение (XF86PowerOff — событие `power-menu`).
8. Мультимедиа-клавиши не должны теряться при фокусе в клиенте: системные сочетания
   перехватываются до отправки клиенту (кроме session-lock — там только блокировщику).

## Тесты
- Модульные: выбор режима по умолчанию, авто-масштаб по DPI, раскладка позиций мониторов,
  разбор команд `output ...`, перенос окон при отключении монитора (чистая функция),
  сериализация новых полей `favor-config` (старый `favor.toml` без них читается).

## Критерии приёмки
- Сборка и clippy без предупреждений, тесты проходят.
- Claude проверит в QEMU: `favor-ctl outputs`, смена разрешения virtio-gpu (1280×800 ↔
  1920×1080) на лету, масштаб 1.25/1.5/2 с WezTerm, переключение раскладки ru/us/ua
  сочетанием и через IPC, подписка на события, скриншот по Print.

## Отчёт исполнителя

### Что сделано
1. **Конфигурация (`crates/favor-config/src/lib.rs`)**:
   - Добавлены разделы с `#[serde(default)]` (старый `favor.toml` читается без ошибок):
     - `Display { outputs: Vec<OutputConfig> }` (`name`, `make_model`, `enabled`, `mode`, `scale`, `transform`, `position`, `vrr`, `primary`);
     - `Pointer` (`mouse_speed`, `mouse_accel_profile`, `mouse_natural_scroll`, `touchpad_speed`, `touchpad_accel_profile`, `touchpad_natural_scroll`, `tap_to_click`, `two_finger_scroll`, `disable_while_typing`, `click_method`);
     - `Keyboard` (`repeat_delay`, `repeat_rate`, `numlock_on_start`).
   - Добавлен модульный тест сериализации и обратной совместимости со старым `favor.toml`.
2. **Логика дисплеев (`crates/favor-comp/src/display.rs`)**:
   - Разбор EDID (PNP-код производителя и название модели из дескриптора `0xFC`) для узнавания монитора при смене порта (`make_model`).
   - Выбор режима по умолчанию (`select_default_mode`: предпочтительное разрешение с максимальной частотой), авто-масштаб по DPI (`auto_scale_for_dpi`: ≥ 2.0 при DPI > 190, 1.5 при > 140, иначе 1.0), раскладка мониторов слева направо с поддержкой явных позиций (`compute_output_positions`), перенос окон при отключении/выключении монитора на основной с сохранением относительного положения (`relocate_window_rect`).
   - Сериализация `favor-ctl outputs` в требуемый однострочный JSON (уникальные разрешения по убыванию площади, частоты по убыванию), разбор команд `output <name> ... [--try N]`, состояние пробного режима (`DisplayTrial`) с подтверждением и откатом.
3. **Применение на лету и горячее подключение (`crates/favor-comp/src/udev.rs`, `state.rs`, `winit.rs`, `wm/mod.rs`)**:
   - В `udev`: атомарная смена режима через `DrmOutput::use_mode` (сначала `DRM_MODE_ATOMIC_TEST_ONLY` внутри Smithay; при ошибке — откат состояния `Output` и запись в журнал), смена масштаба с немедленной рассылкой `wp_fractional_scale_v1` и `wl_output.scale`, поворот (`transform`), управление VRR (`VRR_ENABLED` при `vrr_capable`), включение/отключение монитора с защитой от отключения последнего экрана, перенос окон со всех рабочих столов на основной монитор при отключении.
   - Фоновый опрос изменений `favor.toml`, `input.conf`, `shortcuts.conf` (таймер 500 мс в event loop + при вводе/рендере) для применения настроек на лету без перезапуска композитора.
4. **IPC и `favor-ctl` (`crates/favor-comp/src/ipc.rs`, `crates/favor-comp/src/bin/favor-ctl.rs`)**:
   - `outputs` возвращает однострочный JSON-массив мониторов.
   - `output <name> mode <w>x<h>[@<hz>] | scale <f> | transform <t> | enable | disable | primary | position <x>,<y> | vrr <on|off>` с поддержкой `--try <sec>`, `output-confirm` и `output-revert` (ответ `ok` или `error: <текст>`, сохранение в `favor.toml` сразу или после `output-confirm`).
   - `layout next|<index>`, `status` (рабочий стол, фокус, основная панель, индекс/имя раскладки и список раскладок), потоковая подписка `subscribe` (`layout <idx> <short-name>`, `workspace <n>`, `focus <id>`, `lock`, `power-menu`).
   - В `favor-ctl` добавлена поддержка JSON-ответа `outputs` и потокового чтения без таймаута для `subscribe`.
5. **Клавиатура, мышь и тачпад (`crates/favor-comp/src/state.rs`, `input_devices.rs`, `input_handler.rs`)**:
   - Инициализация и горячая перезагрузка XKB из `favor_input::InputConfig` (`input.conf`: раскладки, варианты, `xkb_options` включая `grp:...`), настройка повтора клавиш (`repeat_delay`/`repeat_rate`), включение NumLock при старте по опции, защита от двойного переключения при совпадении `grp:win_space_toggle` и `Super+Space`.
   - Применение настроек мыши и тачпада в libinput (скорость, профиль `flat`/`adaptive`, естественная прокрутка раздельно для мыши и тачпада, `tap-to-click`, прокрутка двумя пальцами, `disable-while-typing`, метод правого клика `clickfinger`/`button_areas`) при подключении устройств и при изменении `favor.toml`.
6. **Системные сочетания, скриншоты и мультимедиа (`crates/favor-comp/src/input_handler.rs`, `screenshot.rs`, `render.rs`)**:
   - Перехват системных сочетаний из `favor_input::Shortcuts` (`shortcuts.conf`) и аппаратных клавиш (`FIXED_KEYS` + `XF86Audio*`/`XF86MonBrightness*`/`XF86PowerOff`) до отправки клиенту (при активном `ext-session-lock-v1` все события идут только блокировщику).
   - Скриншоты: весь экран (`Print`), активное окно (`Alt+Print`), интерактивный выбор области (`Shift+Print`, отмена по `Esc`/ПКМ) с сохранением в локализованную папку по `xdg-user-dirs` (например `~/Изображения/Снимки экрана/…png`, при отсутствии — `~/Pictures/Screenshots/…png`).
   - Громкость через неблокирующий вызов `wpctl`, яркость через `/sys/class/backlight/*/brightness` (`favor-sys` не подключён в `favor-comp/Cargo.toml`, по правилам зависимости не добавлялись).
   - `Super+L` отправляет событие `lock`, `XF86PowerOff` / `Ctrl+Alt+Delete` — событие `power-menu` в подписку `subscribe`.

### Что не сделано
- Проверка в QEMU не выполнялась (по критериям приёмки её проводит проверяющий).

### Команды проверки
- `cargo test --offline -p favor-config` — 3 passed, 0 failed.
- `cargo test --offline -p favor-comp` — 56 lib + 3 `favor-ctl` + 2 integration (`protocols_integration`) = 61 passed, 0 failed.
- `cargo clippy --offline -p favor-config --all-targets --no-deps -- -D warnings` — 0 предупреждений.
- `cargo clippy --offline -p favor-comp --all-targets --no-deps -- -D warnings` — 0 предупреждений.
- `cargo build --offline -p favor-comp` — успешно, без предупреждений.

### Вопросы
- Зависимость `favor-sys` не указана в `crates/favor-comp/Cargo.toml`, поэтому громкость и яркость реализованы напрямую через `wpctl` и `/sys/class/backlight/*/brightness` согласно п.7 задания. При необходимости можно подключить `favor-sys` позже.

## Формат `favor-ctl outputs` (обязателен — его уже читает приложение «Параметры»)
Одна строка JSON — массив мониторов:
```json
[{"name":"eDP-1","make":"BOE","model":"NE160QDM","physical_mm":[344,215],
  "enabled":true,"primary":true,
  "current":{"width":2560,"height":1600,"refresh_mhz":165000},
  "modes":[{"width":2560,"height":1600,"refresh_mhz":[165000,60000],"preferred":true},
           {"width":1920,"height":1200,"refresh_mhz":[60000],"preferred":false}],
  "scale":1.5,"transform":"normal","position":[0,0],"vrr_capable":true,"vrr":false}]
```
Режимы — уникальные разрешения по убыванию площади, частоты по убыванию. Команды из п.4
отвечают `ok` или `error: <текст>`; `output-confirm` подтверждает пробный режим, а
`output-revert` откатывает сразу.
