# 48 — Dock: visible drop target when dragging an app icon onto the dock

## Как сейчас (реальный ПК пользователя)
Значок приложения перетаскивают в док (из сетки приложений/меню/рабочего стола) — док **никак
не реагирует**, хотя после отпускания значок закрепляется. Сам перетаскиваемый значок во время
перетаскивания рисуется **под** доком (док его закрывает), пока не отпустишь мышь.

## Что сделать
- Пока значок над доком: док **расступается** в месте будущей вставки — между соседними
  значками плавно раскрывается пустой слот (та же анимация, что появление значка в задаче 38:
  `DisplaySlot`/`merge_display`, пружина), слот следует за курсором, при уходе курсора из дока
  слот плавно схлопывается. Стеклянная подложка дока растёт вместе со слотом. Лёгкая подсветка
  слота (акцентный контур/свечение), чтобы было видно «сюда можно положить». Если приложение уже
  закреплено — его значок «уезжает» в новый слот (как перестановка).
- Перетаскиваемый значок (drag-иконка) всегда рисуется **поверх** дока и всех слоёв оболочки.
  Найти, как сейчас рисуется DnD-иконка в композиторе (`crates/favor-comp`, `dnd_icon` /
  `DndIcon` / порядок элементов в `render.rs` / `output_elements`), и поставить её выше слоёв
  оболочки.
- Отпускание в слоте — закрепление ровно в этом месте (`pin_at`, `crates/favor-shell/src/dock.rs`).
- Без анимаций — слот появляется сразу.

## Можно менять
`crates/favor-shell/src/dock.rs`, `crates/favor-shell/ui/dock.slint`, `crates/favor-shell/ui/common.slint`,
`crates/favor-comp/src/render.rs` и место обработки DnD над доком в `crates/favor-comp/src/builtin_shell.rs`
(только DnD/док). Не трогай обработку быстрых настроек (control center) и `theme_transition`.

## Проверка
- `cargo build --offline -p favor-comp -p favor-shell`, `cargo test --offline -p favor-shell`,
  `cargo test --offline -p favor-comp --lib` (тест: вычисление индекса слота по координате курсора).
- `--workspace` НЕ запускать.

## Отчёт исполнителя
- **Видимый drop-слот и плавное расступание дока** (`crates/favor-shell/src/dock.rs`, `crates/favor-shell/ui/dock.slint`, `crates/favor-shell/ui/common.slint`):
  - Исправлена причина, по которой док не реагировал на перетаскивание: раньше `set_drop_slot` менял только `items`, не обновляя анимированный `display`, а `merge_display` отбрасывал `DROP_PLACEHOLDER_ID` без анимации.
  - Разделены канонический список `base_items` и целевой `items`; добавлены `dock_drop_slot_at`, `drop_slot_at_for_app`, `set_drop_target`, `commit_drop_slot` и `apply_drop_transition` на базе `DisplaySlot`/`merge_display` с прерываемой пружинной анимацией появления/схлопывания (`appear_look`/`vanish_look`), так что слот плавно раскрывается под курсором, перемещается между соседями и схлопывается при уходе курсора. Стеклянная подложка `Glass` и `window_rect` расширяются и сжимаются вместе со слотом.
  - Для новых приложений рисуется подсвеченный пустой слот (`drop-kind == 1`) с акцентным градиентом, контуром, внутренним бликом, мягким свечением и значком `+` в тёмной и светлой темах (для горизонтальной и вертикальной раскладок). Если приложение уже есть в доке, его существующий значок плавно переезжает в новый слот (`drop-kind == 3`), а старое место закрывается невидимым спейсером (`drop-kind == 2`).
  - При отключённых анимациях (`!animations`) слот появляется, перемещается и исчезает мгновенно.
- **Z-порядок перетаскиваемой иконки поверх дока и слоёв оболочки** (`crates/favor-comp/src/render.rs`, `crates/favor-comp/src/builtin_shell.rs`):
  - Wayland `dnd_icon` остаётся в `custom_elements` на самом верхнем уровне; для перетаскивания приложения из сетки `Overview` (`is_overview_app_dragging`) прозрачный слой `Overview` переносится в `output_elements_base` выше `Dock`, `TopBar`, `DockPreview`, `ContextMenu`, `ControlCenter`, `CalendarPopover`, `Banner`, `OSD`, `WindowSwitcher` и `WlrLayer::{Overlay, Top}`.
  - Для перетаскивания `.desktop`-ярлыка с рабочего стола в док добавлено отслеживание drop-слота, закрепление в нужной позиции и подъём слоя рабочего стола выше дока (целиком без открытых окон или обрезанной по зоне дока полосой `CroppedShell`/`CroppedMemory` через `CropRenderElement` при наличии открытых окон).
- **Закрепление ровно в слоте** (`crates/favor-comp/src/builtin_shell.rs`, `crates/favor-shell/src/dock.rs`):
  - Вычисление индекса с учётом смещения автоскрытия дока (`dock_slide_offset`) и `pinned_index_for_slot_excluding` + `pin_at`, а также бесшовная передача геометрии слота через `commit_drop_slot` без скачка ширины дока при отпускании. Док остаётся видимым в режимах `AutoHide`/`Intelligent`, пока активен drop-слот.
- **Исправлено замечание проверки** (`crates/favor-shell/ui/dock.slint`, `crates/favor-shell/src/dock.rs`):
  - Оба обработчика правого клика на значках дока (в `row` и `col`) переведены с `PointerEventKind.down` на `PointerEventKind.up`, чтобы при открытии контекстного меню значок не удерживал захват указателя. Добавлена проверка этого поведения в юнит-тест.
- **Проверки**:
  - `cargo build --offline -p favor-comp -p favor-shell` — успешно, без предупреждений.
  - `cargo test --offline -p favor-shell` — 86 passed, 0 failed (включая `dock_drop_slot_at_computes_slot_across_positions_and_respects_launcher`, `drop_slot_animates_open_move_collapse_and_snaps_when_animations_off` с программным рендером в тёмной и светлой темах, и проверку открытия контекстного меню на отпускании ПКМ).
  - `cargo test --offline -p favor-comp --lib` — 138 passed, 0 failed (включая `dock_drop_slot_index_from_cursor_coords_and_pin_at_order` и `drag_overlay_z_order_elevates_dragged_icon_above_dock_and_shell_layers`).

## Замечания проверки
- Контекстное меню значка дока (`dock.slint`, обработчики `pointer-event` с
  `PointerEventKind.down && PointerEventButton.right`) открывать на **отпускании** (`up`), как
  сделано в Проводнике/рабочем столе: при открытии на нажатии захват мыши остаётся у значка, и
  меню не подсвечивает пункты, а первый щелчок уходит мимо.
