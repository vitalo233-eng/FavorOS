# 15 — Жесты тачпада как в GNOME

Правила: `tasks/README.md`. Проверка на ноутбуке (Lenovo, тачпад i2c-hid, libinput).

## Можно менять
`crates/favor-comp/` (ввод, обзор, рабочие столы), `crates/favor-config/` (новые поля с
`#[serde(default)]`), `crates/favor-settings/` (раздел настроек), `crates/favor-shell/`
(если нужно состояние прогресса в обзоре), переводы + `python3 tools/po.py <крейт>`.

## Что сделать (поведение GNOME 45+)
1. **Три пальца вверх** — обзор открывается, следуя за пальцами (прогресс 0→1 анимации
   обзора напрямую от смещения, без запуска готовой анимации); отпускание — доводка пружиной
   до открытого/закрытого состояния по порогу (≥ 30 % или скорость). Из обзора — ещё раз
   вверх: сетка программ. **Вниз** — обратно (сетка → обзор → рабочий стол).
2. **Три пальца влево/вправо** — переключение рабочих столов 1:1 за пальцами (полоса столов
   едет вместе с пальцами), на краях — «резиновое» сопротивление, отпускание — пружина к
   ближайшему/следующему по скорости. Работает и в обзоре.
3. **Четыре пальца** — то же, что три (как в GNOME при включённой опции), количество пальцев
   настраивается.
4. **Тачпад по умолчанию:** касание = клик (tap-to-click), двумя пальцами = правый клик,
   естественная прокрутка, отключение во время набора (dwt). В «Параметрах» — раздел
   «Мышь и тачпад»: скорость, естественная прокрутка, касание для клика, жесты вкл/выкл,
   число пальцев для жестов. Живое применение.
5. Кинетика: после свайпа без пальцев продолжать по инерции не нужно (как в GNOME), но
   анимации должны идти на частоте экрана (используй существующее планирование кадров).
6. Тесты: синтетические события `GestureSwipeBegin/Update/End` (как в
   `tests/input_focus_integration.rs`) — обзор частично открыт при 50 % пути, доводка,
   отмена; переключение столов с резиной на краю; настройки по умолчанию.

## Отчёт исполнителя

### Что сделано
1. **Конфигурация и значения по умолчанию (`crates/favor-config/src/lib.rs`, `crates/favor-comp/src/input_devices.rs`):**
   - В `favor_config::Pointer` (с `#[serde(default)]`) добавлены поля `touchpad_gestures: bool` (по умолчанию `true`) и `gesture_fingers: GestureFingers` (`three` / `four` / `both`, по умолчанию `both` — работают и 3, и 4 пальца).
   - Подтверждены и сохранены настройки тачпада по умолчанию: `tap_to_click = true`, `click_method = ClickMethod::Clickfinger` (правый клик двумя пальцами), `touchpad_natural_scroll = true`, `disable_while_typing = true`, `two_finger_scroll = true`.
   - В `input_devices::configure_input_device` дополнительно задаётся `TapButtonMap::LeftRightMiddle` (1 палец — ЛКМ, 2 пальца — ПКМ, 3 — СКМ) и учтена способность `DeviceCapability::Gesture` при определении тачпада.

2. **Жесты тачпада GNOME 45+ (`crates/favor-comp/src/gestures.rs`, `input_handler.rs`, `anim.rs`, `wm/workspace.rs`, `wm/mod.rs`, `builtin_shell.rs`, `render.rs`, `state.rs`, `udev.rs`, `winit.rs`):**
   - Реализован контроллер жестов `SwipeGestureState` с блокировкой оси (горизонталь/вертикаль), расчётом сглаженной скорости отпускания и отсечкой устаревшей скорости после паузы пальцев.
   - **Вертикальный жест (3/4 пальца вверх/вниз):** 1:1 отслеживание прогресса `0→1` обзора и `0→1` сетки программ (`overview_spring` и `overview_apps_spring` переводятся через `set_immediate` без запуска готовой анимации пока пальцы на тачпаде). При отпускании — доводка критически затухающей пружиной (`Spring1D::set_target_with_velocity` с защитой от перелёта) по порогу ≥ 30 % или скорости, либо возврат при отмене. Цепочка переходов: `Desktop ↔ Overview ↔ AppGrid`.
   - **Горизонтальный жест (3/4 пальца влево/вправо):** `WorkspaceManager` переведён на непрерывную координату полосы столов `position` с гиперболическим «резиновым» сопротивлением на краях (`WORKSPACE_RUBBER_BAND_LIMIT = 0.25`) и доводкой пружиной к ближайшему/следующему по скорости столу без инерционного пролёта через несколько столов. Работает как на рабочем столе, так и в открытом обзоре (`render.rs` сдвигает разложенные окна текущего и соседнего столов, а `overview.slint` смещает оверлей карточек на `workspace-offset`).
   - Обработка `GestureSwipeBegin/Update/End` (и `Pinch`/`Hold`) перенесена в общий `impl<BackendData: Backend> FavorState<BackendData>` и подключена в `process_input_event` и `process_input_event_windowed`. Если жест перехвачен композитором, события не дублируются клиентам; при отключённых жестах или несовпадении числа пальцев события пробрасываются Wayland-клиентам как раньше.
   - Анимации доводки и отрисовка при свайпе идут на частоте экрана через существующие `mark_dirty()` и `has_active_animations()` / `frame_finish()`.

3. **Поддержка прогресса в обзоре (`crates/favor-shell/ui/overview.slint`, `ui/shell.slint`, `src/overview.rs`):**
   - В `Overview` и `OverviewWindowLayer` добавлены свойства `apps-progress` (непрерывный переход 0..1 между окнами и сеткой программ) и `workspace-offset` (горизонтальный сдвиг карточек при свайпе столов в обзоре), а в `OverviewLayer` — методы `set_apps_progress` и `set_workspace_offset`.

4. **Раздел «Мышь и тачпад» в параметрах (`crates/favor-settings/ui/settings.slint`, `src/main.rs`, `po/`):**
   - Добавлен раздел «Мышь и тачпад» (`PointerPage`, `page = 13`, `--page touchpad|mouse|pointer`): скорость тачпада, естественная прокрутка, касание для клика, отключение при наборе текста, включение жестов, выбор числа пальцев (`3` / `4` / `3 и 4`), а также скорость и естественная прокрутка мыши. Изменения сразу сохраняются в `favor.toml` и применяются в `favor-comp` на лету через `inotify` + `apply_pointer_config`.
   - Добавлены переводы ru/uk в `crates/favor-settings/po/translations.tsv`, `crates/favor-settings/po/ru/LC_MESSAGES/favor-settings.po` и `crates/favor-settings/po/uk/LC_MESSAGES/favor-settings.po`.

5. **Тесты:**
   - Новый интеграционный тест `crates/favor-comp/tests/touchpad_gestures_integration.rs` с синтетическими `GestureSwipeBegin/Update/End`: частичное открытие обзора при 50 % пути, доводка пружиной, 3-ступенчатый переход `Desktop ↔ Overview ↔ AppGrid`, отмена и возврат ниже 30 %; переключение рабочих столов 1:1, свайп по скорости, «резина» на левом и правом краях, переключение столов в обзоре; 4-пальцевый жест, переключение настроек числа пальцев и отключения жестов; проверка значений `Pointer::default()`.
   - Юнит-тесты в `crates/favor-comp/src/gestures.rs`, `crates/favor-comp/src/wm/workspace.rs` и `crates/favor-config/src/lib.rs`.

### Что не сделано / примечания
- Команда `python3 tools/po.py crates/favor-settings` не запускалась из-за ограничений на команды оболочки; оба файла `po/ru/LC_MESSAGES/favor-settings.po` и `po/uk/LC_MESSAGES/favor-settings.po` обновлены вручную в точном формате `tools/po.py` и успешно скомпилированы `slint-build` (`with_bundled_translations("po")`). При желании можно дополнительно прогнать `python3 tools/po.py crates/favor-settings` на хосте для сверки.
- Проверка на реальном железе (Lenovo i2c-hid тачпад) в этой среде невозможна — проверено на синтетических событиях `GestureSwipeBegin/Update/End` в интеграционных и юнит-тестах.

### Пройденные команды проверки
- `cargo test --offline -p favor-config` — 4/4 passed
- `cargo test --offline -p favor-shell` — 44/44 passed
- `cargo test --offline -p favor-settings` — 11/11 passed
- `cargo test --offline -p favor-comp --test touchpad_gestures_integration` — 3/3 passed
- `cargo test --offline -p favor-comp` — 82 unit + 30 integration (включая `touchpad_gestures_integration`) passed, 0 failed
- `cargo clippy --offline -p favor-config --all-targets` — 0 warnings
- `cargo clippy --offline -p favor-shell --all-targets` — 0 warnings
- `cargo clippy --offline -p favor-settings --all-targets` — 0 warnings в изменённых файлах
- `cargo clippy --offline -p favor-comp --all-targets` — 0 warnings

### Вопросы
Нет.
