# 22 — Док: превью окон при наведении (как Windows 11 / macOS / GNOME Dash-to-Dock)

Просьба пользователя: «прокачать док: при наведении мышью на открытое приложение в доке
показывать превью открытых окон с возможностью выбрать нужное окно».

Основа уже есть: `render_window_thumbnail_rgba` (favor-comp, используется обзором
`favor-shell/src/overview.rs` и Alt+Tab `switcher.rs` — premultiplied RGBA из offscreen-
рендера окна), док — `crates/favor-shell/src/dock.rs` + `ui/dock.slint` (`hovered-app-id`,
контекстное меню, индикатор запущенного приложения, увеличение значков), композитор —
`crates/favor-comp/src/builtin_shell.rs`.

## Можно менять
`crates/favor-shell/` (dock.rs, ui/dock.slint, новый компонент превью), `crates/favor-comp/`
(builtin_shell.rs — передача миниатюр в док, фокус/закрытие окна по выбору, input),
`crates/favor-config/` (настройка «Показывать превью окон» в разделе дока), `crates/favor-settings/`
(переключатель), переводы + `python3 tools/po.py`. Без новых зависимостей (`--offline`).
Не трогай файлы, которые меняет задача 21, сверх необходимого (anim.rs, render.rs —
только если без этого никак).

## Поведение
1. Наведение на значок **запущенного** приложения дольше ~350 мс (или сразу, если панель
   превью уже открыта для соседнего значка — «скольжение» вдоль дока) показывает над доком
   плашку (стекло в стиле дока: тёмная/светлая тема, акцент, скругление, тень) с
   **живыми миниатюрами всех окон этого приложения** на всех рабочих столах: заголовок
   окна (с многоточием), значок приложения, кнопка ✕ (закрыть окно) при наведении,
   отметка свёрнутого окна (приглушено + значок), номер рабочего стола, если не текущий.
   Миниатюры сохраняют пропорции окна, высота ~140–160 px (масштаб вывода учитывать),
   при многих окнах — ряд прокручивается колесом / уменьшается до 100 px; максимум 8,
   дальше «+N».
2. Щелчок по миниатюре — активировать окно (развернуть из свёрнутого с анимацией из
   задачи 21, переключить рабочий стол при необходимости). Щелчок по ✕ — закрыть окно
   (обычный close-запрос клиенту). Средняя кнопка по миниатюре — закрыть. Колесо над
   значком приложения — перебирать его окна (необязательно).
3. **Наведение на миниатюру** — «подсмотр» (как Aero Peek в Windows): выбранное окно
   показывается поверх, остальные окна приглушаются/становятся полупрозрачными;
   уход с миниатюры — всё возвращается; плавно, ~150 мс.
4. Плашка плавно появляется (масштаб 0,96→1 + прозрачность, 140 мс) и исчезает с
   небольшой задержкой (~250 мс) после ухода мыши с дока и плашки, чтобы до неё можно было
   довести курсор; не мешает увеличению значков; закрывается при щелчке мимо, Esc, начале
   перетаскивания, открытии контекстного меню значка.
5. Положение: над значком по центру, не выходя за край экрана; для вертикального дока
   (слева/справа) — сбоку, миниатюры в столбик.
6. Миниатюры обновляются, пока плашка открыта (≤ 10 раз в секунду, только видимые,
   рендер в маленький размер — без заметной нагрузки на GPU); для свёрнутых окон —
   последний кадр до сворачивания (запомнить снимок при сворачивании).
7. Одна миниатюра для одного окна: щелчок по значку приложения с одним окном — как
   сейчас (активировать/свернуть); с несколькими окнами — показать плашку превью
   (как macOS «Show windows»), если она ещё не показана.
8. Настройка «Показывать превью окон в доке» (по умолчанию вкл.), выключатель анимаций
   — мгновенное появление.

## Проверки и тесты
- Тесты: раскладка плашки (по центру значка, у края экрана, вертикальный док), выбор
  окна щелчком, закрытие ✕, задержки показа/скрытия, «скольжение» между значками,
  фильтр окон по app_id (в т.ч. Flatpak/StartupWMClass через `apps::for_window`).
- Снимки `docs/dock/` (тёмная и светлая): плашка с 1, 3 и 9 окнами, наведение на
  миниатюру (подсмотр), вертикальный док.
- `cargo test --offline -p favor-shell -p favor-comp`, clippy без новых предупреждений.

## Отчёт исполнителя

### Что сделано
1. **Настройка и переводы**
   - В `Settings.dock` (`crates/favor-config/src/lib.rs`) добавлено поле `window_previews: bool` (по умолчанию `true`) и тест `dock_window_previews_default_and_roundtrip`.
   - В `favor-settings` (`ui/settings.slint`, `src/main.rs`) в раздел настроек дока добавлен переключатель «Показывать превью окон» (`dock-window-previews`) с сохранением и загрузкой.
   - Обновлены `crates/favor-settings/po/translations.tsv`, `po/ru/LC_MESSAGES/favor-settings.po` и `po/uk/LC_MESSAGES/favor-settings.po` (соответствие всех `@tr(...)` подтверждено тестом `translations_match_slint_ui`; `python3 tools/po.py` не запускался из-за ограничения набора разрешённых команд оболочки).

2. **Компонент и слой превью (`favor-shell`)**
   - Добавлен компонент `ui/dock_preview.slint` (`DockPreview`, `DockPreviewItem`) и слой `DockPreviewWindow` в `ui/shell.slint` в стиле стекла дока (тёмная/светлая тема, акцент, скругление, тень): заголовок с многоточием, значок приложения, бейдж рабочего стола (если окно не на текущем), кнопка `✕` при наведении, приглушённый вид + значок для свёрнутых окон, закрытие средней кнопкой мыши, горизонтальный ряд для нижнего дока и вертикальный столбец для бокового дока, закреплённый бейдж `+N` при более чем 8 окнах.
   - В `ui/dock.slint` добавлено свойство `preview-app-id`, подавляющее текстовую подсказку значка, пока для него открыта плашка превью.
   - Добавлен модуль `crates/favor-shell/src/dock_preview.rs`:
     - `compute_dock_preview_layout` — центрирование над значком, ограничение в пределах экрана, боковое размещение и вертикальная колонка для `Left`/`Right`, сохранение пропорций миниатюр (высота 148 px с уменьшением до 100 px при большом числе окон), ограничение до 8 карточек с индикатором `+N`, расчёт диапазона прокрутки колесом.
     - `DockPreviewHoverState` — задержка показа 350 мс, задержка скрытия 250 мс при уходе курсора с дока и плашки, мгновенное «скольжение» при переходе на другой запущенный значок.
     - `DockPreviewLayer` — GL- и software-рендер, расчёт видимых запросов миниатюр с учётом масштаба вывода (`visible_thumb_requests`), прокрутка колесом, маршрутизация событий активации, закрытия и наведения.
   - В `crates/favor-shell/src/dock.rs` добавлены `DockClickDecision::ShowPreviews`, `dock_click_decision_with_previews` (щелчок по приложению с 1 окном фокусирует/сворачивает как раньше, с несколькими — открывает превью), `filter_windows_for_app` (сопоставление по `app_id`, Flatpak и `StartupWMClass` через `apps::for_window`), `set_preview_app_id` и доступ к каталогу приложений.

3. **Интеграция в композитор и Aero Peek (`favor-comp`)**
   - В `crates/favor-comp/src/builtin_shell.rs` добавлен слой `ShellLayerId::DockPreview`:
     - Таймеры наведения/скрытия (350 мс / 250 мс), скольжение между значками, плавное появление/исчезновение (масштаб `0.96 → 1.0` + прозрачность за 140 мс, мгновенно при отключённых анимациях).
     - Живое обновление миниатюр через `render_window_thumbnail_rgba` не чаще 10 Гц (интервал 100 мс) только пока плашка открыта и только для видимых карточек; при сворачивании окна (`wm/mod.rs`) запоминается последний кадр (`minimized_thumbs`), при разворачивании кэш очищается.
     - Выбор миниатюры активирует окно (разворачивает с анимацией задачи 21 и переключает рабочий стол при необходимости); `✕` и средняя кнопка отправляют обычный запрос закрытия; колесо над значком дока перебирает окна приложения.
     - Подсмотр (Aero Peek): наведение на миниатюру плавно (~150 мс) поднимает выбранное окно на передний план и приглушает остальные в `crates/favor-comp/src/render.rs`, уход курсора плавно возвращает исходное состояние.
     - Плашка не мешает увеличению значков дока, удерживает автоскрытый док видимым пока открыта, закрывается при щелчке мимо, `Esc` (`input_handler.rs`), начале перетаскивания, открытии контекстного меню/обзора/переключателя/поповеров/блокировки и при выключении настройки `window_previews`.

4. **Снимки в `docs/dock/`**
   - В `crates/favor-shell/src/bin/favor-shell-preview.rs` добавлен режим `--dock-previews` и тест `generate_docs_dock_previews`, сгенерированы и визуально проверены 10 снимков (тёмная и светлая темы):
     - `docs/dock/preview-1-dark.png`, `docs/dock/preview-1-light.png`
     - `docs/dock/preview-3-dark.png`, `docs/dock/preview-3-light.png`
     - `docs/dock/preview-9-dark.png`, `docs/dock/preview-9-light.png`
     - `docs/dock/preview-peek-dark.png`, `docs/dock/preview-peek-light.png`
     - `docs/dock/preview-vertical-dark.png`, `docs/dock/preview-vertical-light.png`

### Проверки и тесты
- `cargo test --offline -p favor-config -p favor-settings -p favor-shell -p favor-comp` — все тесты прошли (`favor-config`: 7 passed, `favor-settings`: 14 passed включая `translations_match_slint_ui`, `favor-shell`: 50 passed включая модульные тесты `dock_preview` и `dock::tests::filter_windows_for_app_matches_flatpak_and_startup_wm_class`, `favor-comp`: 90 unit + 4 `favor-ctl` + 35 integration tests, включая новый `tests/dock_preview_integration.rs`).
- `cargo clippy --offline -p favor-config -p favor-settings -p favor-shell -p favor-comp --tests` — 0 предупреждений в `favor-config`, `favor-shell`, `favor-comp` и изменённых файлах `favor-settings`.
- Финальный прогон `cargo test --offline -p favor-shell -p favor-comp` после правок по clippy — все тесты зелёные.

### Изменённые и добавленные файлы
- `crates/favor-config/src/lib.rs`
- `crates/favor-settings/ui/settings.slint`, `crates/favor-settings/src/main.rs`, `crates/favor-settings/po/translations.tsv`, `crates/favor-settings/po/ru/LC_MESSAGES/favor-settings.po`, `crates/favor-settings/po/uk/LC_MESSAGES/favor-settings.po`
- `crates/favor-shell/ui/dock_preview.slint` (новый), `crates/favor-shell/ui/dock.slint`, `crates/favor-shell/ui/shell.slint`
- `crates/favor-shell/src/dock_preview.rs` (новый), `crates/favor-shell/src/dock.rs`, `crates/favor-shell/src/lib.rs`, `crates/favor-shell/src/bin/favor-shell-preview.rs`
- `crates/favor-comp/src/builtin_shell.rs`, `crates/favor-comp/src/render.rs`, `crates/favor-comp/src/input_handler.rs`, `crates/favor-comp/src/wm/mod.rs`, `crates/favor-comp/tests/dock_preview_integration.rs` (новый)
- `docs/dock/preview-{1,3,9,peek,vertical}-{dark,light}.png` (10 новых снимков)
- `tasks/22-dock-previews.md`
