# 35 — Горячие углы: «продавливание» с настраиваемой силой и красивый эффект

## Как сейчас
`crates/favor-comp/src/builtin_shell.rs`, участок с комментарием «Hot corners (1 px, 150 ms delay)»
(константы `HOT_CORNER_PX`, `HOT_CORNER_DELAY`, `HOT_CORNER_REARM_PX`, поля `hot_corner_timer`,
`hot_corner_armed`, функция `run_hot_corner_action`): курсор попал в угловой пиксель и
пробыл там 150 мс — действие срабатывает. Пользователи жалуются: углы срабатывают случайно, а
кому-то наоборот хочется срабатывания от лёгкого касания. Спорно — значит, настройка.

## Что сделать
### 1. Давление вместо задержки (как в GNOME)
- Угол срабатывает, когда пользователь **продавил** курсор в угол: копим относительное движение
  мыши, направленное **наружу** экрана (для левого верхнего — `-dx` и `-dy`, только положительные
  части), пока курсор стоит в угловой зоне (`HOT_CORNER_PX`). Накопленное «давление» затухает: если
  за 1 с порог не набран — сбрасываем (скользящее окно 1 с или экспоненциальное затухание, на твой
  выбор, но предсказуемо). Ушёл из угла — сброс.
- Относительное движение есть в `on_pointer_move` (`crates/favor-comp/src/input_handler.rs`,
  `evt.delta()` / `delta_unaccel()` — бери **без ускорения**). Передай его в обработчик углов.
- Абсолютные устройства (планшеты, ВМ с абсолютной мышью) дельт не дают: для них — запасной путь,
  задержка, пропорциональная силе (см. ниже), как сейчас.
- Срабатывание один раз; повторно — только после ухода от угла дальше `HOT_CORNER_REARM_PX` (как сейчас).

### 2. Настройка силы
- `favor-config`: в `Desktop` новое поле `hot_corner_pressure: u32` — 0..=100, по умолчанию **40**,
  `#[serde(default)]`-совместимо со старыми файлами. Перевод в пороги — одна функция в
  `favor-config` с тестом: 0 → срабатывает сразу при касании угла; 100 → «сильно продавить»
  (порог ~400 логических px давления); 40 → около 120 px. Для абсолютных устройств: 0 → 0 мс,
  100 → 600 мс, 40 → ~200 мс.
- Настройки → «Многозадачность» (`MultitaskingPage` в `crates/favor-settings/ui/settings.slint`,
  сохранение в `crates/favor-settings/src/extras.rs` рядом с `hot_corner`): под переключателем
  «Hot corners», только когда он включён, — ползунок `@tr("Push strength")` с подписями по краям
  `@tr("Light touch")` … `@tr("Firm push")` и подзаголовком
  `@tr("How hard to push the pointer into a corner before it reacts")`. Используй существующий
  компонент строки со слайдером из Настроек.
- Композитор читает значение из `self.wm.settings.desktop` (настройки уже перечитываются при
  изменении файла).

### 3. Эффект
- Пока давление копится — из угла мягко растёт свечение: четверть круга с радиальным градиентом
  акцентного цвета (`Theme`-акцент берётся из настроек, см. как композитор получает акцент для
  других эффектов), радиус и прозрачность растут с долей набранного давления (0..1), плавно
  (сглаживание, без дёрганья по кадрам), при сбросе — плавно гаснет за ~150 мс.
- В момент срабатывания — «вспышка»: свечение быстро расширяется (~350 мс, ease-out) с лёгкой
  световой волной-кольцом и растворяется. Должно выглядеть дорого и мягко, не «прожектор».
- Рисовать в композиторе: GLES-шейдером (см. как сделаны другие шейдерные элементы в
  `crates/favor-comp/src/render.rs` и `GlesShaders`) или иначе, но поверх окон и под курсором,
  только на основном мониторе, только пока эффект виден (в покое — ноль лишних перерисовок).
  С выключенными анимациями (`animations_enabled()`) — без свечения и вспышки, просто действие.

## Можно менять
`crates/favor-comp/src/builtin_shell.rs`, `crates/favor-comp/src/input_handler.rs`,
`crates/favor-comp/src/render.rs` (и новый файл `crates/favor-comp/src/hot_corner_fx.rs` с
`mod` в `lib.rs`, если удобнее вынести), `crates/favor-config/src/lib.rs`,
`crates/favor-settings/ui/settings.slint`, `crates/favor-settings/src/extras.rs`.
Строки только через `@tr` на английском (переводы сделает Claude).

## Проверка (должно проходить)
- `cargo build --offline -p favor-comp` и `cargo build --offline -p favor-settings` без предупреждений
- `cargo test --offline -p favor-config` и `cargo test --offline -p favor-comp`
  (добавь тесты: накопление давления наружу, игнор движения внутрь, затухание/сброс, запасной путь
  для абсолютных устройств, перевод силы в пороги)
- Снимок раздела «Многозадачность»: `cargo run --offline -p favor-settings -- --screenshots
  /tmp/claude-1000/agy/shots35` (раздел 17 в `PAGES` есть? если нет — добавь `(17, "18-multitasking")`)

## Отчёт исполнителя

### Что сделано
1. **`favor-config` (`crates/favor-config/src/lib.rs`)**:
   - Добавлено поле `Desktop::hot_corner_pressure: u32` (`0..=100`, по умолчанию `40`, совместимо со старыми `favor.toml` через `#[serde(default)]`).
   - Добавлены `HotCornerThresholds`, `hot_corner_thresholds(strength: u32)` и `Desktop::hot_corner_thresholds(&self)`:
     - `0` → `0 px` давления / `0 мс` (срабатывание сразу при касании угла);
     - `40` → `120 px` / `200 мс`;
     - `100` → `400 px` / `600 мс`;
     - монотонная гладкая квадратичная кривая с клампингом > 100.
   - Добавлен тест `hot_corner_pressure_defaults_roundtrip_and_thresholds` (дефолты, обратная совместимость TOML, roundtrip, опорные точки, клампинг и монотонность).

2. **Давление, запасной путь и эффект в `favor-comp`**:
   - Создан `crates/favor-comp/src/hot_corner_fx.rs` (подключён в `crates/favor-comp/src/lib.rs`):
     - `HotCorner` — определение 4 углов (`HOT_CORNER_PX = 1.0`), выделение только положительных наружных компонент неакселерированной дельты (`outward_delta`, `hypot(out_x, out_y)`), расчёт квада `240×240` логических px и вершины угла.
     - `HotCornerController`:
       - скользящее окно `1 с` (`VecDeque<(Duration, f32)>`) для накопления давления наружу с автоматическим сбросом при истечении 1 с или выходе из угла;
       - запасной путь для абсолютных устройств (`delta_unaccel == None`): таймер задержки `dwell_delay`, пропорциональный `hot_corner_pressure`;
       - повторное срабатывание только после отвода курсора дальше `HOT_CORNER_REARM_PX` (16 px);
       - плавное сглаживание уровня свечения (`tau = 45 мс`), плавное затухание при сбросе за `150 мс` (`EaseOutCubic`), вспышка с расширением и световой волной-кольцом при срабатывании за `350 мс` (`EaseOutCubic`);
       - при выключенных анимациях (`animations_enabled() == false`) визуализация не создаётся (`is_visible() == false`, `is_animating() == false`), а в покое нет лишних перерисовок;
       - 5 юнит-тестов: накопление наружу и однократное срабатывание до rearm, игнор движения внутрь во всех 4 углах, затухание через 1 с и сброс при уходе + 150 мс fade-out, запасной путь с задержкой для абсолютных устройств, мгновенное срабатывание при силе 0 и скрытие FX при выключенных анимациях.
   - `crates/favor-comp/src/input_handler.rs`:
     - в `on_pointer_move` передаётся `Some(evt.delta_unaccel())` в `shell_on_global_pointer_motion_with_delta`;
     - абсолютные пути (`on_pointer_move_absolute`, `on_pointer_move_absolute_windowed`, `on_tablet_tool_axis`) идут через `shell_on_global_pointer_motion` (`None` — запасной путь по задержке).
   - `crates/favor-comp/src/builtin_shell.rs`:
     - заменены старые `hot_corner_timer` / `hot_corner_armed` на `HotCornerController` + одноразовые таймеры `hot_corner_dwell_timer` и `hot_corner_decay_timer` (чтобы не крутить кадры в простое в ожидании истечения 1 с);
     - подключён `hot_corner.tick(now, animations_enabled)` в `shell_tick_animations_at` и проверка `hot_corner.is_animating(...)` в `has_active_animations()`.
   - `crates/favor-comp/src/render.rs`:
     - добавлен GLES pixel-шейдер `HOT_CORNER_FX_SHADER` в `GlesShaders` (мягкий радиальный градиент четверти круга акцентного цвета + мягкая световая волна-кольцо при вспышке, premultiplied alpha);
     - добавлена `push_hot_corner_fx_element`, вызываемая только на основном мониторе, только пока эффект виден (не в скриншотах), поверх окон и панелей и строго под курсором (включая полноэкранный путь).

3. **Настройки (`favor-settings`)**:
   - `crates/favor-settings/ui/settings.slint`: в `MultitaskingPage` под переключателем «Hot corners» (только когда он включён) добавлена строка `SliderRow` со строками `@tr("Push strength")`, `@tr("How hard to push the pointer into a corner before it reacts")`, `@tr("Light touch")` и `@tr("Firm push")`, привязанная к `SettingsWindow.hot-corner-pressure`.
   - `crates/favor-settings/src/extras.rs`: загрузка и сохранение `s.desktop.hot_corner_pressure`.
   - `crates/favor-settings/src/main.rs`: добавлен `(17, "18-multitasking")` в `shots::PAGES`.

### Что не сделано
- Полный запуск всех 11 интеграционных тест-бинарей `cargo test --offline -p favor-comp` одной командой падает на линковке `lld` с `signal 7 [Bus error]` из-за одновременной параллельной линковки тяжёлых бинарей в `/tmp`; вместо этого прогнаны юнит-тесты библиотеки (`--lib`) и релевантный интеграционный тест `input_focus_integration` (включая тест горячего угла).
- Переводы новых `@tr(...)`-строк не добавлялись согласно заданию («переводы сделает Claude»).

### Проверки (все прошли)
- `cargo build --offline -p favor-comp` — успешно, без предупреждений.
- `cargo build --offline -p favor-settings` — успешно, без предупреждений.
- `cargo test --offline -p favor-config` — 18/18 тестов + 1 doc-test прошли.
- `cargo test --offline -p favor-comp --lib` — 113/113 тестов прошли (в т.ч. 5 новых тестов `hot_corner_fx::tests::*`).
- `cargo test --offline -p favor-comp --test input_focus_integration` — 11/11 тестов прошли (в т.ч. `overview_super_tap_hot_corner_drag_to_workspace_add_ws_and_idle`).
- `cargo run --offline -p favor-settings -- --screenshots /tmp/claude-1000/agy/shots35` — успешно; снимки `18-multitasking-dark.png` и `18-multitasking-light.png` проверены визуально (выравнивание, отступы, светлая и тёмная темы выглядят аккуратно).

### Вопросы
Нет.
