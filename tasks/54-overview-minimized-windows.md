# 54 — Overview: show minimized windows too (setting)

## Как сейчас
Обзор (overview, Super / свайп тремя пальцами вверх) показывает только несвёрнутые окна текущего
рабочего стола.

## Что сделать
- По умолчанию обзор показывает **все** окна текущего рабочего стола, включая свёрнутые.
  Свёрнутые — в общей сетке, но слегка приглушены (прозрачность ~0.75) с маленьким значком
  «свёрнуто» в углу миниатюры. Миниатюра свёрнутого окна — его последний кадр (если буфера нет —
  значок приложения на стеклянной плашке с названием). Выбор такого окна — разворачивает его с
  обычной анимацией и фокусирует.
- Анимация входа/выхода обзора для свёрнутых окон: появляются из дока (точка минимизации) в
  свою ячейку и уходят обратно, если не выбраны.
- Настройка: `favor-config` `Appearance` или `Multitasking`: `overview_show_minimized: bool`
  (по умолчанию true). Настройки → «Многозадачность»: переключатель
  `@tr("Show minimized windows in Overview")`.
- Найди код обзора в `crates/favor-comp` (overview / wm layout, где отбираются окна) и
  `crates/favor-settings` (страница «Многозадачность»).

## Можно менять
`crates/favor-comp/src/*` (только обзор), `crates/favor-config/src/lib.rs`, `crates/favor-settings/*`.

## Проверка
- `cargo build --offline -p favor-comp -p favor-settings`, `cargo test --offline -p favor-comp --lib`
  (тест: отбор окон для обзора с настройкой и без).
- `--workspace` НЕ запускать. Строки через `@tr`/`tr!`.

## Отчёт исполнителя

### Что сделано
1. **Конфигурация (`crates/favor-config/src/lib.rs`)**:
   - Добавлено поле `overview_show_minimized: bool` (по умолчанию `true`) в `favor_config::Desktop`, где хранятся остальные настройки страницы «Многозадачность» (`hot_corner`, `hot_corners`, `hot_corner_pressure`, `switcher_current_workspace`), с поддержкой `serde(default = "default_true")`.
   - Добавлен модульный тест `tests::overview_show_minimized_default_and_roundtrip`.

2. **Настройки → «Многозадачность» (`crates/favor-settings/*`)**:
   - В `crates/favor-settings/ui/settings.slint` добавлено свойство `overview-show-minimized` на `SettingsWindow` и `MultitaskingPage`, а также группа `@tr("Overview")` с переключателем `@tr("Show minimized windows in Overview")` и подзаголовком `@tr("Show dimmed thumbnails of minimized windows alongside open ones")`.
   - В `crates/favor-settings/src/extras.rs` подключена загрузка и сохранение `desktop.overview_show_minimized`.
   - В `crates/favor-settings/po/ru/LC_MESSAGES/favor-settings.po` и `crates/favor-settings/po/uk/LC_MESSAGES/favor-settings.po` добавлены переводы новых строк (`.po` бандлятся через `build.rs`).

3. **Обзор в композиторе (`crates/favor-comp/src/wm/mod.rs`, `crates/favor-comp/src/builtin_shell.rs`, `crates/favor-comp/src/render.rs`)**:
   - **Отбор окон и размер карточки (`wm/mod.rs`)**: добавлены `include_in_overview`, `overview_window_card_size` (с запасным размером `OVERVIEW_MINIMIZED_FALLBACK_SIZE` для окон без буфера) и `WmState::overview_windows_on_workspace(&self, workspace)` — возвращает все окна рабочего стола (включая свёрнутые, когда `overview_show_minimized == true`, и только несвёрнутые при `false`). В `wm_minimize_window` добавлено сохранение снимка последнего кадра (`needs_snapshot = true`) даже при отключённых анимациях или сворачивании на другом рабочем столе.
   - **Синхронизация оверлея обзора и точки минимизации (`builtin_shell.rs`)**:
     - `sync_overview_state` и `capture_pending_thumbnails` переведены на `overview_windows_on_workspace` и `overview_window_card_size`.
     - Поиск прямоугольника иконки окна в доке вынесен в `BuiltinShell::dock_icon_rect_for_window` (используется и при минимизации, и в анимации обзора).
     - В `on_shell_settings_changed` добавлено немедленное обновление открытого обзора при переключении `overview_show_minimized`.
   - **Рендеринг, миниатюры и анимации (`render.rs`)**:
     - `prepare_window_snapshots` удерживает последний кадр (`window_snapshots`) для свёрнутых окон и очищает вспомогательные кеши (`overview_min_thumbs`, `overview_placeholders`) после разворачивания/закрытия.
     - Для свёрнутых окон в обзоре используется `overview_window_transform`: при входе окна вылетают из своей точки минимизации в доке (или из нижнего центра экрана, если иконка в доке не найдена) в ячейку сетки и плавно доходят до прозрачности `0.75` (`OVERVIEW_MINIMIZED_ALPHA`), а при выходе без выбора возвращаются обратно в док.
     - Отрисовка миниатюры свёрнутого окна (`push_minimized_overview_window`) выбирает источник по приоритету: полноразмерный последний снимок (`WindowSnapshot`) → живой Wayland-буфер → кешированный RGBA-эскиз (`overview_min_thumbs`) → стеклянная плашка (`rasterize_glass_placeholder_rgba`, на GLES с подложкой Mica) со значком приложения и заголовком окна.
     - В нижнем правом углу миниатюры свёрнутого окна рисуется SDF-значок «свёрнуто» (`rasterize_minimized_badge_rgba`, кешируется в `ShaderCache`).
     - При выборе свёрнутого окна (`ActivateWindow` → `close_overview(false)` + `wm_focus_window` → `wm_unminimize_window`) окно с активной `WindowAnim::Unminimize` рендерится напрямую своей штатной анимацией разворачивания (Genie/Scale) поверх закрывающегося обзора и получает фокус.
   - **Модульные тесты**:
     - `wm::fit_tests::overview_window_selection_respects_show_minimized_setting` (отбор окон с включённой и выключенной настройкой);
     - `wm::fit_tests::overview_card_size_falls_back_for_bufferless_minimized_windows`;
     - `render::tests::overview_minimized_transform_animates_from_dock_and_dims_to_75_percent`;
     - `render::tests::minimized_badge_and_glass_placeholder_rasterize_cleanly`.

### Проверки
- `cargo test --offline -p favor-config` — 29 passed, 0 failed (+ 1 doc-test).
- `cargo build --offline -p favor-comp -p favor-settings` — успешно, 0 предупреждений.
- `cargo test --offline -p favor-comp --lib` — 156 passed, 0 failed.
- `cargo clippy --offline -p favor-comp` — exit 0, 0 ошибок и 0 предупреждений в изменённом коде (остались только 7 предсуществующих предупреждений в нетронутых местах).

### Примечания
- Файл `po/translations.tsv` не изменялся, так как находится вне разрешённого списка `Можно менять`; переводы `ru`/`uk` добавлены напрямую в `crates/favor-settings/po/{ru,uk}/LC_MESSAGES/favor-settings.po`.
- В `favor-config` нет отдельной структуры `Multitasking`, все настройки вкладки «Многозадачность» живут в `favor_config::Desktop`, поэтому `overview_show_minimized` размещено там же.
