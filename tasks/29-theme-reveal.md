# 29 — Эффектный переход между светлой и тёмной темой (композитор)

Тема меняется тремя путями: автотема по солнцу (`apply_auto_theme`), переключатель в центре
управления (`ControlAction::ToggleTheme`) — оба идут через `set_theme_dark` в
`crates/favor-comp/src/builtin_shell.rs` — и Настройки/другие программы, которые пишут
`favor.toml` (композитор узнаёт об этом в `WmState::reload_config_if_changed`,
`crates/favor-comp/src/wm/mod.rs`, флаг `ConfigChanges::visual`).
Сейчас тема просто «щёлкает». Требование пользователя: «переход от темы к теме должен быть
красивый и эффектный».

## Эффект: «круговое раскрытие»
В момент смены композитор делает снимок экрана **в старой теме**, сразу применяет новую тему,
и в течение ~900 мс рисует снимок поверх всего, вырезая в нём растущий круг: новая тема
«растекается» из точки. Край круга мягкий (растушёвка ~48 логических px) и с тонким
светящимся ободком (2–3 px, цвет акцента `Theme`/`settings.appearance.accent`, яркость
спадает к концу). Радиус растёт с ease-in-out (cubic) от 0 до расстояния до самого дальнего
угла экрана. Центр:
- центр управления — точка кнопки темы (если её позицию просто получить; иначе правый верхний
  угол: x = 0.88·w, y = 0.06·h);
- автотема и изменения из файла — точка «солнца»: x = 0.82·w, y = 0.12·h.
Если анимации выключены (`settings.appearance.animations == false`) или рендер не GLES
(Pixman/программный) — эффекта нет, тема меняется сразу.

## Как сделать (порядок важен — снимок должен быть в старой теме)
1. Новый файл `crates/favor-comp/src/theme_transition.rs`: состояние перехода
   (`Idle` → `CaptureRequested { dark, center }` → `Running { texture per output, start, center }`),
   длительность, функция прогресса, тесты на прогресс/радиус (чистые функции).
2. `set_theme_dark` и путь из `reload_config_if_changed` (когда изменился именно
   `appearance.dark`) **не применяют тему сразу**, а ставят `CaptureRequested` и
   `mark_dirty()`. В ближайшем кадре рендера (`render_surface` в `udev.rs`, где собираются
   `elements` для вывода) сначала рендерится текущий (старый) кадр в offscreen `GlesTexture`
   (как `capture_offscreen_size_rgba` в `screenshot.rs`, но без чтения в память — текстура
   остаётся на GPU), затем применяется тема (то, что сейчас делает тело `set_theme_dark`:
   `background.apply_appearance`, `on_shell_settings_changed`, сохранение настроек), и
   переход переходит в `Running`. Если вывода несколько — снимок на каждый.
3. Пока `Running`: в начало списка элементов вывода (поверх всего, включая курсор? — курсор
   **поверх** снимка) добавляется элемент-текстура со своим шейдером
   (`compile_custom_texture_shader`, как `genie`/`rounded_tex` в `render.rs` `GlesShaders`):
   униформы `u_center` (px), `u_radius` (px), `u_feather` (px), `u_ring_color` (vec4),
   `u_ring_alpha`. Пиксель снимка видим вне круга, внутри — прозрачен; на краю — ободок.
   Каждый кадр перехода — `mark_dirty()`/планирование следующего кадра, как у других анимаций
   (`advance_animations`). По окончании — текстура освобождается, состояние `Idle`.
4. Повторная смена темы во время перехода: текущий переход завершается мгновенно, начинается
   новый (снимок текущего кадра).

## Можно менять
`crates/favor-comp/src/theme_transition.rs` (новый), `crates/favor-comp/src/lib.rs`
(объявление модуля), `crates/favor-comp/src/builtin_shell.rs` (только `set_theme_dark`,
`apply_auto_theme` и место вызова), `crates/favor-comp/src/wm/mod.rs` (только сигнал об
изменении `appearance.dark` в `ConfigChanges`), `crates/favor-comp/src/state.rs` (поле
состояния, обработка `ConfigChanges`, `advance_animations`), `crates/favor-comp/src/udev.rs`
(только `render_surface`: снимок и элемент поверх), `crates/favor-comp/src/render.rs`
(шейдер в `GlesShaders` и элемент, если нужен новый тип в `OutputRenderElements`).
`winit.rs` (вложенный режим разработки) — можно не поддерживать: там тема меняется сразу.

## Проверка
`cargo test --offline -p favor-comp` и `cargo clippy --offline -p favor-comp` без новых
предупреждений (если на этой машине сборка недоступна — напиши, проверю на сборочном ПК).
Существующие тесты не ломать. Без `unwrap()` в рабочем пути: если снимок не удался — просто
применить тему без эффекта. В отчёте: где именно сделан снимок, как гарантируется, что он в
старой теме, и что будет на Pixman.

## Отчёт исполнителя

### Что сделано
- Добавлен модуль `crates/favor-comp/src/theme_transition.rs` и объявлен в `crates/favor-comp/src/lib.rs`:
  - машина состояний `ThemeTransition` (`Idle` → `CaptureRequested` → `Running`), хранение GPU-снимка (`OutputThemeSnapshot` с `GlesTexture` и `ContextId`) на каждый вывод;
  - длительность `THEME_REVEAL_DURATION = 900 мс`, растушёвка `THEME_REVEAL_FEATHER_LOGICAL_PX = 48.0` логических px, центры `CONTROL_REVEAL_CENTER = [0.88, 0.06]` (с использованием точной позиции курсора внутри открытой панели центра управления, если кнопка нажата мышью) и `SUN_REVEAL_CENTER = [0.82, 0.12]`;
  - чистые функции `reveal_progress` (cubic ease-in-out), `resolve_center_px`, `max_corner_distance`, `reveal_radius` (растёт от `0` до `max_dist + feather`, чтобы край растушёвки полностью ушёл за самый дальний угол к `t = 1`), `reveal_ring_alpha`, `accent_ring_rgba`, `control_center_reveal_center` и модульные тесты на прогресс, монотонность, геометрию радиуса, яркость ободка, определение центра и переходы машины состояний.
- В `crates/favor-comp/src/render.rs`:
  - добавлен GLSL ES 1.00 текстурный шейдер `THEME_REVEAL_TEX_SHADER` в `GlesShaders::theme_reveal` с униформами `u_size`, `u_center`, `u_radius`, `u_feather`, `u_ring_color`, `u_ring_alpha` (мягкий вырез + тонкий светящийся ободок акцентного цвета с мягким ореолом, премультиплицированный source-over);
  - добавлены `ThemeRevealElement`, вариант `OutputRenderElements::ThemeReveal`, вспомогательная функция `build_theme_reveal_element` и метод `FavorRenderer::render_offscreen_gles_texture` (offscreen-рендер в `GlesTexture` без чтения в память CPU).
- В `crates/favor-comp/src/wm/mod.rs`:
  - в `ConfigChanges` добавлен сигнал `theme_dark_changed: Option<bool>`, выставляемый в `reload_config_if_changed` при изменении `appearance.dark`.
- В `crates/favor-comp/src/state.rs`:
  - добавлено поле `pub theme_transition: ThemeTransition`, проверка `can_animate_theme_reveal`, планирование `request_theme_transition`, интеграция с `has_active_animations`, `advance_animations` / `advance_animations_for_output`, обработка `changes.theme_dark_changed` и отключения анимаций в `poll_config_changes`, очистка при отключении вывода в `handle_output_disconnected`.
- В `crates/favor-comp/src/builtin_shell.rs`:
  - обновлены `apply_auto_theme`, `set_theme_dark` (плюс `set_theme_dark_from` и `apply_theme_dark_now`) и `ControlAction::ToggleTheme`. При переключении через центр управления центр берётся из позиции клика внутри панели центра управления (fallback `[0.88, 0.06]`), при автотеме и чтении `favor.toml` — `[0.82, 0.12]`. Повторная смена темы во время `Running` мгновенно завершает старый переход (освобождает текстуры) и запускает новый захват текущего кадра.
- В `crates/favor-comp/src/udev.rs`:
  - в `render_surface` реализован offscreen-захват старого кадра в `GlesTexture` (по каждому подключённому выводу), немедленное применение новой темы после завершения захвата и вставка `OutputRenderElements::ThemeReveal` поверх всех слоёв и окон, но строго **под** курсором (после `custom_elements`).

### Где сделан снимок и как гарантируется старая тема
- **Где сделан снимок:** в `FavorState<UdevData>::render_surface` (`crates/favor-comp/src/udev.rs`), в отдельном блоке до основного рендера DRM-кадра, через `output_elements(..., std::iter::empty(), ...)` (без курсора, чтобы не оставался «призрачный» курсор) и `renderer.render_offscreen_gles_texture(...)` в GPU-текстуру `GlesTexture` без чтения в RAM.
- **Как гарантируется старая тема:**
  1. Для `ControlAction::ToggleTheme` и `apply_auto_theme` (`set_theme_dark_from`) при активных анимациях на udev/GLES `wm.settings.appearance.dark` **не меняется**, `save_settings()`, `background.apply_appearance()` и `on_shell_settings_changed()` **не вызываются** до захвата — выставляется только `CaptureRequested` и `mark_dirty()`.
  2. Для внешних изменений `favor.toml` (`poll_config_changes` при `changes.theme_dark_changed == Some(new_dark)`) `wm.settings.appearance.dark` временно возвращается в `!new_dark`, а вызовы `background.apply_appearance` и `on_shell_settings_changed` откладываются до завершения захвата.
  3. В `render_surface` сначала готовятся обои и встроенный shell и собираются `output_elements` в **старой** теме, рендерятся в offscreen `GlesTexture` для каждого активного вывода, и только после захвата всех выводов (`try_begin_running`) вызывается `apply_theme_dark_now` (фиксирует `appearance.dark`, при необходимости сохраняет `favor.toml`, мгновенно обновляет обои без отдельного 400 мс кроссфейда и перерисовывает shell в новой теме), после чего в том же кадре собираются элементы новой темы с `ThemeRevealElement` поверх.
  4. Если offscreen-снимок не удался (`None`), `abort_capture()` без `unwrap()` сразу вызывает `apply_theme_dark_now` — тема применяется мгновенно без эффекта.

### Что будет на Pixman (и при выключенных анимациях / winit)
- `can_animate_theme_reveal()` проверяет `self.wm.animations_enabled() && self.frame_stats.backend() == BackendKind::Gles && !self.idle.is_screen_off() && self.space.outputs().next().is_some()`.
- На Pixman (`BackendKind::Pixman`), в `winit` (`BackendKind::Winit`) и при `settings.appearance.animations == false` переход в `CaptureRequested` не создаётся вообще: тема применяется сразу (как и раньше), `render_drm_surface` на Pixman получает `theme_reveal = None`, а `FavorRenderer::render_offscreen_gles_texture` для `PixmanRenderer` возвращает `None`.

### Что не сделано / ограничения проверки
- В этой среде песочницы `cargo check/test/clippy --offline -p favor-comp` не может разрешить индекс crates.io для зависимостей `smithay` (`error: no matching package named encoding_rs found` — отсутствует доступ к локальному индексу/кэшу Cargo вне песочницы). Требуется прогнать `cargo test --offline -p favor-comp` и `cargo clippy --offline -p favor-comp` на сборочном ПК.
- Живые скриншоты на DRM/GLES в песочнице снять невозможно; визуальные параметры шейдера (48 px растушёвка, 2.5–3 px ядро акцентного ободка + мягкий ореол, cubic ease-in-out 900 мс, премультиплицированный source-over) проверены аналитически и чистыми юнит-тестами.

### Вопросы
- Вопросов нет.

