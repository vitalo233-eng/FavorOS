# 46 — Быстрые настройки: при первом открытии панель обрезана снизу

## Как сейчас (на реальном ПК пользователя)
После входа в систему **первое** открытие панели быстрых настроек (клик по Wi-Fi/звук/батарея
в верхней панели) показывает её обрезанной: нижняя часть (строка с батареей «100%» и круглые
кнопки Настройки/блокировка/питание) срезана — видна только верхняя половина кнопок. Второе и
следующие открытия — нормальные. Похоже, размер слоя/окна панели берётся до того, как Slint
посчитал настоящую высоту содержимого (`height: cc.preferred-height` в
`crates/favor-shell/ui/control.slint`; панель — слой композитора, см. `ControlCenterLayer` и
место, где задаётся/меняется его размер, в `crates/favor-comp/src/builtin_shell.rs` и
`crates/favor-shell/src/control.rs`). Возможно, высота меняется после первого кадра (шрифты,
подписи Wi-Fi/Bluetooth, слайдер подсветки клавиатуры появляется позже), а буфер/область
отрисовки уже выделены под старую высоту.

## Что сделать
- Найти причину и сделать так, чтобы панель **всегда**, включая первое открытие, была целиком:
  размер слоя пересчитывается, когда меняется `preferred-height` содержимого (появились
  строки — подсветка клавиатуры, батарея, устройства), и анимация открытия идёт уже с верной
  высотой.
- Если панель выше экрана — ограничить высотой экрана с прокруткой (как меню Проводника в 40).
- Проверить и другие всплывающие панели оболочки с `preferred-height` (календарь
  `control.slint:361` и т.п.) — тот же механизм.
- Тест на функцию, решающую «нужно ли пересоздать/изменить размер слоя» (высота содержимого
  изменилась → да).

## Можно менять
`crates/favor-shell/ui/control.slint`, `crates/favor-shell/src/control.rs`,
`crates/favor-comp/src/builtin_shell.rs` — **только** код размера/показа слоёв панелей.
Не трогай обработку `ControlAction::ToggleTheme` и `theme_transition` — это параллельно правит
Claude.

## Проверка
- `cargo build --offline -p favor-comp -p favor-shell`, `cargo test --offline -p favor-shell`
  и `cargo test --offline -p favor-comp --lib`.
- Полный прогон всего проекта (`--workspace`) НЕ запускать.

## Отчёт исполнителя

### Причина бага
В Slint 1.19 условные элементы (`if ...`) и повторители (`for ...`) инстанцируются только внутри `WindowInner::draw_contents()` при первом рендере (`ensure_tree_instantiated()`), а не при вызове сеттеров свойств или `get_panel_height()`. При первом открытии `ControlCenterLayer` вызывал `recompute_layout()` до первого рендера, когда условные блоки (ряд «Режим полёта»/VPN, слайдеры яркости экрана и подсветки клавиатуры, блок батареи) ещё не были созданы в дереве, из-за чего `get_panel_height()` возвращал заниженную высоту (а `est_h = 412.0` тоже был занижен относительно реальных 484+ px и не учитывал VPN/список аудиовыходов/крупный шрифт). Во время первого рендера Slint инстанцировал эти блоки и `cc.preferred-height` вырастал уже внутри FBO/буфера старого размера, обрезая нижнюю строку кнопок. На втором открытии условные элементы уже существовали, поэтому `open()` получал верную высоту. Та же проблема затрагивала динамическое раскрытие списка устройств вывода (`sinks-open`), `CalendarLayer` (`for n in root.notices`) и `BannerLayer` (`for b in root.banners`).

### Что сделано
- `crates/favor-shell/src/control.rs`:
  - Добавлены чистые функции `max_popover_panel_height`, `resolve_popover_panel_height` и `popover_layer_needs_resize` (решает, нужно ли изменить размер буфера/окна слоя при изменении `preferred-height` содержимого с учётом ограничения по высоте экрана; убрано произвольное ограничение `<= 660.0`).
  - В `ControlCenterLayer`, `CalendarLayer` и `BannerLayer` добавлен метод `sync_content_size(&mut self) -> bool` и проверка после `draw_contents()` внутри `render_gl_if_needed(&mut self)` и `render_software_if_needed(&mut self)`: если `preferred-height` изменилась при инстанцировании условных строк или измерении текста, слой немедленно переразмеряется и перерисовывается в том же кадре до композитинга (так что уже первый кадр анимации открытия имеет точную высоту).
  - Уточнён стартовый расчёт `estimated_panel_height` (484 px + VPN/подсветка экрана/подсветка клавиатуры), добавлен пересчёт раскладки при любых изменениях `SystemStatus` и `Settings` (`large_text`/язык), а также `on_pointer_scroll` для `ControlCenterLayer` и `CalendarLayer`.
  - Добавлены юнит-тесты `popover_layer_needs_resize_detects_content_height_changes`, `control_center_first_open_is_unclipped_and_tracks_dynamic_rows` и `control_center_and_calendar_clamp_height_on_short_output`.
- `crates/favor-shell/ui/control.slint`:
  - Добавлен общий компонент `PopoverBox` для `ControlCenter` и `CalendarPopover`: внешние компоненты сохраняют `height: <layout>.preferred-height` (для точного измерения в Rust) и берут доступную высоту окна через `preferred-height: 100%`, а внутренний `PopoverBox` ограничивает видимую высоту экраном и включает прокрутку (`Flickable`) с мягкими верхним/нижним градиентами и стрелками-подсказками (как `MenuPopup` в задании 40) в тёмной и светлой темах с учётом `Theme.animations`.
- `crates/favor-comp/src/builtin_shell.rs`:
  - В `prepare_render` для `ControlCenter`, `CalendarPopover` и `Banner` вызывается `sync_content_size()`, а `backing.set_logical_rect(...)` обновляется **после** `render_layer_backing`, чтобы логический прямоугольник композитора всегда точно совпадал с переразмеренной текстурой на первом же кадре анимации.
  - В `init_control_center`, `init_calendar`, `init_banner` восстановление EGL-контекста Smithay перенесено после начального `apply_system_status`/`set_notices`/`sync_banners`.
  - В `shell_pointer_scroll` добавлена передача прокрутки в `ControlCenter` и `CalendarPopover`.
  - Обработка `ControlAction::ToggleTheme` и `theme_transition` не затрагивались.

### Что не сделано
- Всё из задания выполнено.

### Проверка
- `cargo test --offline -p favor-shell` — прошёл (83 passed, 0 failed).
- `cargo build --offline -p favor-comp -p favor-shell` — прошёл без предупреждений.
- `cargo test --offline -p favor-comp --lib` — прошёл (133 passed, 0 failed).
- `cargo clippy --offline -p favor-shell` — прошёл без новых предупреждений.

### Вопросы
- Нет.

### Правка проверяющего (Claude)
В ВМ первая версия уронила GPU (page fault в amdgpu, сброс кольца gfx): `render_gl_if_needed`
пересоздавал GL-текстуру слоя прямо внутри отрисовки, а композитор продолжал использовать
импортированную старую. Пересчёт высоты после первой отрисовки перенесён в `prepare_render`
композитора: `sync_content_size()` → повторный `render_layer_backing(..., resized = true)`, который
заново импортирует текстуру. Проверено в ВМ: панель с первого открытия целиком, ошибок GPU нет.
