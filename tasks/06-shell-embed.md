# 06 — Встроенная оболочка: Slint внутри favor-comp

План: `docs/SHELL2-PLAN.md`, этап B. Правила: `tasks/README.md`. Опирается на 01–03.

## Цель
Оболочка (панель, док, обзор, центр управления, блокировка…) рисуется Slint'ом на GPU
внутри процесса композитора и анимируется строго по vblank. В этом задании — механизм
встраивания и первый слой: верхняя панель-заглушка с часами, чтобы проверить весь путь.

## Можно менять
`crates/favor-comp/` и `crates/favor-shell/` (крейт уже создан Claude, в workspace;
зависимости в его Cargo.toml можно дополнять крейтами, которые уже есть в Cargo.lock).

## Технические факты (проверены Claude, прототип рабочий)
- Прототип уже в репозитории: `crates/favor-shell/src/gl_layer.rs` + `src/bin/favor-shell-proto.rs`
  (рендер TopBar на GPU в текстуру: первый кадр 32 мс, далее 0.28 мс). **Строй на нём.**
- Slint FemtoVG всегда рисует в кадровый буфер 0. `GlLayer` создаёт EGL-контекст, общий с
  контекстом Smithay (`EGLContext::new_shared`), текстуру + FBO (+ stencil — нужен FemtoVG), а
  `OpenGLInterface::get_proc_address` подменяет `glBindFramebuffer`: привязка 0 → FBO слоя.
- Текстуру слоя композитор оборачивает `GlesTexture::from_raw(...)` (контексты общие) и рисует
  как render element поверх окон; после рендера слоя вернуть текущим контекст Smithay.
- Без GPU (Pixman) — Slint `renderer-software` в буфер памяти → `MemoryRenderBuffer`.

## Что сделать
1. `favor-shell`: своя `slint::platform::Platform` (`set_platform` один раз при старте),
   `WindowAdapter` на каждый слой (размер, масштаб, `request_redraw` → флаг «нужен кадр»),
   доставка ввода в Slint (`WindowEvent::PointerMoved/Pressed/Released/Scrolled`,
   `KeyPressed/Released` с текстом из xkb) — когда курсор над слоем оболочки, события не
   уходят клиентам; таймеры/анимации Slint через `update_timers_and_animations()` в цикле
   кадра и `duration_until_next_timer_update()` для пробуждения calloop (не чаще нужного).
2. **Слой «верхняя панель» — готовый UI**: Claude уже написал компоненты оболочки в
   `crates/favor-shell/ui/` (`shell.slint`: `TopBar`, глобал `ShellState`; `panel.slint`,
   `dock.slint`, `desktop.slint`, `control.slint`, `power.slint`; модуль `favor_shell::ui`,
   офскрин-предпросмотр `src/bin/favor-shell-preview.rs`). НЕ переписывай их вид; можно
   добавлять колбэки/свойства. В этом задании встрой `TopBar` (высота 34 px) как слой поверх
   окон: заполняй `ShellState` (часы `clock` и `date-short` локализованно, без новых крейтов;
   обновление раз в минуту или раз в секунду при `panel.show_seconds`; `workspace`/`workspaces`
   и `active-app` из менеджера окон задачи 03; `layout` — текущая раскладка), колбэк
   `overview` и клик по точкам рабочих столов — переключение стола. Индикаторы сети/звука/
   батареи пока статичны (следующие задачи). Переводы: `crates/favor-shell/po/translations.tsv`
   + `python3 tools/po.py crates/favor-shell` (новые @tr-строки добавляй туда с ru и uk).
3. Окна не залезают под панель (зона исключения: развёрнутые/привязанные окна начинаются
   под панелью).
4. Тема и язык из `favor_config::Settings` (`Theme.dark`, `Theme.accent`, `apply_language`),
   изменения файла применяются на лету через `favor_config::Watcher`.
5. В простое — 0 кадров; при наведении/анимации — кадры по vblank, только для повреждённой
   области слоя.

## Критерии приёмки
- Сборка и clippy без предупреждений.
- В QEMU (virtio-vga-gl) и в winit-режиме: панель видна, время верное, наведение подсвечивает
  кнопку, `favor-ctl stats` в простое — `frames=0`; при движении мыши над панелью кадры есть.
- RSS процесса favor-comp с панелью — не больше 120 МБ (`favor-ctl stats`).

## Отчёт исполнителя

### Что сделано
1. **Slint Platform и `WindowAdapter` (`crates/favor-shell`)**:
   - Добавлен [`crates/favor-shell/src/platform.rs`](../crates/favor-shell/src/platform.rs): собственная `slint::platform::Platform` (`init_platform` вызывает `set_platform` однократно), послойный `LayerWindowAdapter` (размер, масштаб, `request_redraw` → флаг перерисовки, поддержка GPU FemtoVG и CPU `SoftwareRenderer`), маппинг evdev-кнопок и XKB keysym/UTF-8 в `WindowEvent`, обёртки над `update_timers_and_animations()` и `duration_until_next_timer_update()`.
   - Доработан [`crates/favor-shell/src/gl_layer.rs`](../crates/favor-shell/src/gl_layer.rs): добавлены `size()`, `generation()`, `take_texture_ownership()` (предотвращает двойное удаление GL-текстуры после передачи в `GlesTexture::from_raw`), `CLAMP_TO_EDGE` и корректный `Drop` FBO/stencil. Прототип `favor-shell-proto` сохранён совместимым.

2. **Встроенная верхняя панель `TopBar` (`crates/favor-shell` + `crates/favor-comp`)**:
   - В [`crates/favor-shell/ui/shell.slint`](../crates/favor-shell/ui/shell.slint) без изменения внешнего вида добавлены `accent`, `workspace(int)`, `toggle-calendar()`, `toggle-control()` и экспорт `WindowTitleBar`.
   - Добавлен [`crates/favor-shell/src/topbar.rs`](../crates/favor-shell/src/topbar.rs): `TopBarLayer` (GPU FemtoVG и CPU software fallback), заполнение `ShellState` часами/датой через `favor_shell::clock` (`now(zone)`, `time_text`, `short_date`), расчёт интервала до следующего тика (минутный или секундный при `panel.show_seconds`), синхронизация `workspace`/`workspaces`/`active-app`/`layout`, доставка событий указателя/клавиатуры и очередь действий (`TopBarAction::SwitchWorkspace`, `Overview`, и др.).
   - Добавлен [`crates/favor-comp/src/builtin_shell.rs`](../crates/favor-comp/src/builtin_shell.rs): `BuiltinShell` и `ShellGlesTextureElement` (`Transform::Flipped180` для FBO, damage tracking через `DamageBag`/`DamageSnapshot`). На GLES панель рендерится в `GlLayer` до `backend.bind()` / `render_drm_surface` с последующим возвратом текущего EGL-контекста Smithay; на Pixman — через `SoftwareRenderer` → `MemoryRenderBuffer` с передачей повреждённых прямоугольников.
   - В [`crates/favor-comp/src/render.rs`](../crates/favor-comp/src/render.rs), [`winit.rs`](../crates/favor-comp/src/winit.rs) и [`udev.rs`](../crates/favor-comp/src/udev.rs) слой панели встроен поверх окон (и ниже `Overlay`/курсора) и включён в скриншоты.
   - В [`crates/favor-comp/src/focus.rs`](../crates/favor-comp/src/focus.rs) и [`input_handler.rs`](../crates/favor-comp/src/input_handler.rs) добавлена цель `ShellLayer(ShellLayerId)`: события указателя и клавиатуры над панелью доставляются в Slint и не утекают Wayland-клиентам, не включают resize-курсор и не перехватываются Super-drag.

3. **Зона исключения (34 px)**:
   - В [`crates/favor-comp/src/protocols/layer_shell.rs`](../crates/favor-comp/src/protocols/layer_shell.rs) добавлена `output_work_area_with_top_inset`, в [`wm/mod.rs`](../crates/favor-comp/src/wm/mod.rs) — `WmState::top_panel_height` (34 px в активном режиме) и `FavorState::work_area_for_output`, в [`shell/grabs.rs`](../crates/favor-comp/src/shell/grabs.rs) перетаскиваемые окна ограничиваются сверху границей рабочей области.

4. **Живые настройки, таймеры и 0 кадров в простое**:
   - В [`crates/favor-comp/src/state.rs`](../crates/favor-comp/src/state.rs) и `builtin_shell.rs` изменения `favor_config::Settings` (`theme`, `accent`, `language`, `animations`, `panel`) применяются на лету (`Theme.dark`, `Theme.accent`, `favor_ui::apply_language`, смена периода таймера часов).
   - Таймеры часов и Slint-таймеры ставятся однократными `calloop::timer::Timer` ровно на нужную задержку; в простое перерисовка не планируется (`frames=0`), при наведении/анимации (`has_active_animations`) кадры идут по vblank.

5. **Исправление замечаний проверки (из приёмки 05)**:
   - **Возврат плавающих окон при смене масштаба/разрешения**: в `wm_relayout_for_work_area_change` ([`crates/favor-comp/src/wm/mod.rs`](../crates/favor-comp/src/wm/mod.rs)) добавлен возврат (и сжатие, если окно крупнее нового экрана) всех плавающих окон и `saved_floating_geo` внутрь обновлённой логической рабочей области; добавлен вызов при `WinitEvent::Resized` ([`winit.rs`](../crates/favor-comp/src/winit.rs)).
   - **SSD-заголовки на Slint вместо растрового шрифта**: создан компонент [`crates/favor-shell/ui/titlebar.slint`](../crates/favor-shell/ui/titlebar.slint) (`WindowTitleBar` — тот же шрифт UI, градиент активного/неактивного заголовка, 3 круглые кнопки) и рендерер [`crates/favor-shell/src/titlebar.rs`](../crates/favor-shell/src/titlebar.rs); [`crates/favor-comp/src/decorations.rs`](../crates/favor-comp/src/decorations.rs) полностью переведён на Slint-рендер (с поддержкой дробного масштаба), встроенный 5×7 растровый шрифт и ручная растеризация удалены.
   - **Часы/дата через `favor_shell::clock`**: `TopBarLayer::update_clock` использует `clock::now(zone)`, `clock::time_text`, `clock::short_date`.

### Проверка
Выполнены локальные проверки (офлайн, без модификации файлов вне `crates/favor-shell/` и `crates/favor-comp/`):
- `cargo clippy --offline -p favor-shell --all-targets -- -D warnings` — 0 предупреждений.
- `cargo clippy --offline -p favor-comp --all-targets -- -D warnings` — 0 предупреждений.
- `cargo test --offline -p favor-shell` — 17/17 тестов пройдено (включая новые тесты `platform`, `titlebar` с кириллицей/латиницей, `topbar` idle/hover/click и расчёт тиков часов).
- `cargo test --offline -p favor-comp` — 68/68 тестов пройдено (57 lib + 3 `favor-ctl` + 6 `input_focus_integration` + 2 `protocols_integration`, включая интеграционные тесты `topbar_reserves_exclusive_zone_consumes_input_and_switches_workspaces` и `scale_change_returns_floating_windows_inside_new_work_area`).
- `cargo build --offline -p favor-shell` и `cargo build --offline -p favor-comp` — успешная сборка без предупреждений.

### Что не проверялось в этой среде
- Интерактивный запуск в QEMU (`virtio-vga-gl`) и в `winit`-режиме (визуальная проверка панели, подсветки по наведению, живой замер `favor-ctl stats` по `frames=0` и RSS <= 120 МБ) не запускались, так как в текущей среде доступны только офлайн-сборка и автоматические тесты Cargo.

## Замечания проверки (из приёмки 05)
- После `output ... scale 1.5` окна остаются за пределами новой (меньшей в логических px)
  рабочей области — при смене масштаба/разрешения возвращать плавающие окна внутрь экрана.
- Заголовки SSD рисуются встроенным растровым шрифтом (кривые буквы «ПаРаметРы»). Сделай
  заголовок окна Slint-слоем (компонент в `crates/favor-shell/ui/`, шрифт как в остальном UI,
  кнопки — те же три круга), растровый шрифт удали.

- Часы/дата на панели: используй `favor_shell::clock` (`now(zone)`, `time_text`, `short_date`,
  `long_date`, `part_of_day`) — он уже есть и покрыт тестами.
