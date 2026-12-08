# 08b — Док не получает указатель (исправление после 08)

Правила: `tasks/README.md`. Можно менять: `crates/favor-comp/`, `crates/favor-shell/`.

## Что найдено при проверке в QEMU (установленная система, pixman, 1600×1000, масштаб 1)
- Курсор над значками дока: нет увеличения, нет подсказок, `favor-ctl stats` за 10 с
  движения над доком — `frames=1`. Клик по «Файлам» ничего не запускает, в журнале нет
  «Launching application».
- Контекстное меню рабочего стола (ПКМ по столу) при этом работает, его пункты — тоже.
- Значит, `shell_layer_under` → `ShellLayerId::Dock` не срабатывает или события доходят,
  но `DockWindow` их не обрабатывает (проверь `hit_rect` относительно `window_rect`,
  локальные координаты, которые передаются в Slint, и пересчёт после смены размера вывода
  и настроек `dock`).
- RSS композитора 198 МБ после загрузки 4K-кадра обоев (было ~145): проверь, что
  декодированная картинка и промежуточные буферы освобождаются после построения кэша.

## Что сделать
1. Найти и исправить причину; интеграционный тест в `tests/` (как
   `input_focus_integration.rs`): движение над доком меняет наведённый значок, клик
   запускает приложение (подмени запуск в тесте), ПКМ открывает меню значка.
2. Проверить, что то же самое работает при `dock.position = left/right` и масштабе 1.5.
3. RSS: не держать полноразмерные RGBA-картинки после загрузки в `MemoryRenderBuffer`.

## Отчёт исполнителя

### Что сделано
1. **Исправлена обработка указателя и геометрия дока (`crates/favor-shell/ui/dock.slint`, `crates/favor-shell/ui/shell.slint`, `crates/favor-shell/src/dock.rs`)**:
   - Расширены `TouchArea` (`item-ta` для `bottom`, `vitem-ta` для `left`/`right`), чтобы они покрывали всю высоту/ширину увеличенного и подпрыгивающего значка, 10px межзначковые зазоры (по `gap/2` в каждую сторону без перекрытий) и всю подложку вплоть до самого края экрана (закон Фиттса), а также добавлена явная блокировка неактивной ориентации (`enabled: !root.vertical` / `enabled: root.vertical`) и отключение фоновой `ta` в режиме `external-pointer`.
   - Убрано ошибочное смещение `- pad` (10 px) из формулы `axis-pointer` в `dock.slint`, сдвигавшее пик увеличения относительно курсора, и привязаны длительности анимаций дока к `Theme.animations ? 90ms : 0ms`.
   - Добавлено отслеживание наведённого значка (`hovered-app-id` в `Dock`/`DockWindow` и `DockLayer::hovered_app_id()`), сбрасываемое при `on_pointer_leave()` и смене позиции дока.
   - В `dock_window_geometry()` `window_rect` привязан к точным целым логическим координатам в границах вывода (`[0, output]`), устранено расхождение округления между `shell_layer_under`, `LayerWindowAdapter` и `dock_backing.logical_rect` (особенно на `scale = 1.5` и позициях `bottom`/`right`), а `hit_rect` расширен по обеим осям до полной зоны увеличенных значков. Убрано лишнее промежуточное изменение размера адаптера с пустым списком в `DockLayer::finish_init`.
2. **Синхронизация геометрии слоёв и попадания у краёв экрана в композиторе (`crates/favor-comp/src/input_handler.rs`, `crates/favor-comp/src/builtin_shell.rs`, `crates/favor-comp/src/state.rs`)**:
   - В `FavorState::surface_under()` и `top_layer_or_fullscreen_covers()` проверка принадлежности указателя выводу переведена с `geometry.contains(pos.to_i32_round())` на `geometry.to_f64().contains(pos)` (согласованно с `clamp_coords`), что исправило потерю фокуса на нижней/правой кромке (`[H-0.5, H)` / `[W-0.5, W)`), где располагаются нижний и правый доки.
   - Добавлен `FavorState::sync_shell_output_geometry(&output)`, вызываемый из `relayout_outputs()`, и немедленное обновление `dock_backing` + `schedule_pointer_focus_refresh()` в `on_shell_settings_changed()`, чтобы `hit_rect`/`window_rect` обновлялись сразу после смены режима/масштаба вывода или настроек дока, не дожидаясь следующего кадра.
   - Добавлен перехватчик запуска команд `BuiltinShell::set_command_launcher()` для интеграционных тестов.
3. **Снижение RSS при загрузке 4K-обоев (`crates/favor-comp/src/background.rs`)**:
   - `WallpaperLayer::Image` переведён на `cpu: Option<Arc<DecodedWallpaperImage>>` с сохранением `path`: полноразмерный RGBA-буфер немедленно освобождается (`cpu = None`) после построения Pixman `MemoryRenderBuffer` или загрузки в GLES-текстуру (при последующей перестройке кэша после ресайза/смены `fit`/`locked` картинка читается повторно с диска и сразу освобождается).
   - Убран промежуточный `image::DynamicImage::resize_exact` (создававший полноразмерные RGBA-копии) и промежуточный `Vec<u8>` в `push_pixman_element`: и 4K-кадры живых обоев, и пользовательские изображения на Pixman масштабируются билинейно напрямую из `RGB8`/`RGBA8` `DynamicImage` в целевой `MemoryRenderBuffer::render().draw(...)`, после чего декодированный `DynamicImage` немедленно сбрасывается.
4. **Тесты**:
   - Добавлены интеграционные тесты в `crates/favor-comp/tests/dock_input_integration.rs`: наведение/смена значка, анимация увеличения, клик ЛКМ (с подменой запуска) в том числе на кромке `y = 999.7`, ПКМ-меню значка при `1600×1000 @ 1.0`, а также динамическая смена `dock.position = left/right/bottom` и масштаба `1.0 -> 1.5` через `relayout_outputs()` и `on_shell_settings_changed()`.
   - Добавлены модульные тесты в `crates/favor-shell/src/dock.rs` (целочисленная геометрия и наведение/клик/ПКМ для всех позиций и масштабов) и в `crates/favor-comp/src/background.rs` (проверка освобождения `cpu` после построения `MemoryRenderBuffer` и перестройки при смене размера).

### Что не сделано
- Всё из задания выполнено. Проверка живого RSS в QEMU выполняется на стороне приёмки.

### Проверки
- `cargo test --offline -p favor-shell` — прошёл (32/32 теста).
- `cargo test --offline -p favor-comp` — прошёл (65 unit + 3 `favor-ctl` + 2 `dock_input_integration` + 10 `input_focus_integration` + 2 `protocols_integration` = 82/82).
- `cargo clippy --offline --no-deps -p favor-shell --all-targets -- -D warnings` — прошёл без предупреждений.
- `cargo clippy --offline --no-deps -p favor-comp --all-targets -- -D warnings` — прошёл без предупреждений.
- `cargo build --offline -p favor-comp` — сборка прошла чисто.

### Вопросы
Нет.
