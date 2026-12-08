# 17 — Акцентный цвет везде: оболочка и обои

Правила: `tasks/README.md`. Сейчас «Параметры → Внешний вид → Акцентный цвет» меняет только
центр управления, контекстное меню и заголовки окон; панель, док, обзор, календарь, экран
блокировки, баннеры, OSD, переключатель окон и обои его не учитывают.

## Можно менять
`crates/favor-shell/`, `crates/favor-comp/` (применение настроек к слоям, uniform обоев),
`crates/favor-wallpaper/` (шейдеры), переводы.

## Что сделать
0. **СНАЧАЛА — производительность шейдеров обоев (главная жалоба пользователя на плавность).**
   Замер на ноутбуке (Radeon 680M, 1920×1200, «Аврора»): видеокарта занята ≈29 % при 30 к/с,
   то есть ≈10 мс GPU на кадр; в анимациях интерфейса каждый кадр тоже рисует обои и
   опаздывает к vblank; режим «Плавно» занял бы ~60 % GPU. Цель: **≤ 2 мс GPU на кадр
   1920×1200 для каждого из 10 видов** (на 680M), без потери вида и чёткости.
   Приёмы: шум из небольшой тайловой текстуры вместо процедурного хеш-шума (или кэш
   медленно меняющихся слоёв — туманность/фон — в текстуру ½ разрешения, обновляемую раз в
   несколько кадров, а тонкие детали ≤ 2 px — в полном разрешении), меньше октав fbm,
   ранний выход из циклов звёзд/частиц по расстоянию, без ветвлений в горячих циклах.
   Измерение: в `favor-wallpaper` preview добавь режим бенчмарка с `GL_EXT_disjoint_timer_query`
   (или `glFinish` + время) — среднее GPU-время кадра 1920×1200 по каждому виду, выведи
   таблицу «было/стало» в отчёт. Также, если композитор рисует обои под каждым кадром
   анимации без изменений обоев, — используй кэшированную текстуру последнего кадра обоев
   (обои меняются 30 раз в секунду, а интерфейс — 60).
1. Все слои оболочки получают `Theme.accent` из `Settings.appearance.accent` при старте и
   при живом изменении `favor.toml` (одна общая функция применения темы для всех слоёв,
   без дублирования): индикаторы и выделение на панели, точки рабочих столов, индикатор
   запущенных в доке, выделение в обзоре и полосе столов, сегодняшний день в календаре,
   ползунки OSD/центра управления, кольцо фокуса, экран блокировки (поле пароля, кнопки),
   баннеры, Alt+Tab. Переход цвета — плавный (200 мс).
2. **Обои следуют акценту:** новый uniform `u_accent` (vec3) во всех 10 шейдерах — основной
   цвет свечения/линий/частиц смещается к акценту, сохраняя характер обоев (например,
   «Аврора» Ocean — голубая, Violet — фиолетовая, Emerald — зелёная…). Палитра должна
   оставаться красивой для всех 6 акцентов в тёмной и светлой теме. Смена — плавная
   (кроссфейд 400 мс). CPU-рендер/Pixman — тоже с акцентом (или тонирование готового кадра).
3. Превью для приёмки: `docs/wallpapers/accent/<kind>-<accent>.png` (1280×800) для всех
   видов и акцентов; снимок оболочки с каждым акцентом (`favor-shell-preview`).
4. Тесты: применение акцента ко всем слоям; uniform передаётся в шейдер.

## Ограничение окружения
Не читай файлы в `/sys`, `/proc`, `/dev` встроенными инструментами — в безголовом режиме это
запрещено и обрывает сессию (прошлый запуск прервался на `/sys/class/drm/.../uevent`).
Для бенчмарка открывай EGL/GBM на `/dev/dri/renderD128` прямо из кода теста (как уже
делает preview обоев) и измеряй время через `GL_EXT_disjoint_timer_query`/`glFinish`.

## Отчёт исполнителя

### 0. Производительность шейдеров обоев (AMD Radeon 680M, 1920×1200) и кэширование кадра
- В `crates/favor-wallpaper/src/preview.rs` добавлен режим GPU-бенчмарка (`favor-wallpaper-preview --bench [render_node] [frames]` и `#[ignore]`-тест `benchmark_wallpaper_shaders`, использующий `glFinish` + wall-clock поверх EGL/GBM на `/dev/dri/renderD128` с 6 прогревочными и 30 замеряемыми кадрами на вид).
- Все 10 фрагментных шейдеров (`crates/favor-wallpaper/src/shaders/*.frag` и `common.glsl`) оптимизированы без потери чёткости линий (1–2 px) и художественного вида:
  - `aurora.frag`: заменены тяжёлые циклы fbm4 и O(16) светлячков на аналитические многогармонические вертикальные штрихи + O(1) клеточную сетку светлячков с плавным окном затухания внутри ячейки.
  - `waves.frag`: O(20) нитей + O(26) искр сокращены до 12 чётких нитей с аналитической огибающей и O(1) клеточной сеткой искр.
  - `particles.frag`: цикл из 32 частиц заменён на 3 O(1) слоя параллакса боке (с гарантированным запасом внутри ячейки без обрезки повёрнутых фигур) и компактный bbox вокруг 12-узлового созвездия экрана блокировки.
  - `folds.frag`, `hills.frag`, `petals.frag`, `prism.frag`, `bloom.frag`, `dunes.frag`, `horizon.frag`: когерентные по строкам ранние выходы, замена per-pixel 2D noise-зерна на IGN/аналитический доменный warp, O(1) клеточные блики в `prism.frag`, нативный `exp()` вместо дорогой рациональной аппроксимации, отсечение `hash22` в `star_layer` до порога.
- **Таблица GPU-времени кадра 1920×1200 (AMD Radeon 680M, radeonsi/ACO, среднее за 30 кадров):**

| Вид | Desktop было | Desktop стало | Locked было | Locked стало | Ускорение |
|---|---:|---:|---:|---:|---:|
| `aurora` | 4.09 ms | **1.55 ms** | 4.90 ms | **1.71 ms** | 2.6× / 2.9× |
| `waves` | 6.48 ms | **0.66 ms** | 6.67 ms | **0.59 ms** | 9.8× / 11.3× |
| `particles` | 3.51 ms | **0.53 ms** | 5.15 ms | **0.90 ms** | 6.6× / 5.7× |
| `folds` | 1.03 ms | **0.99 ms** | 1.29 ms | **0.99 ms** | 1.04× / 1.3× |
| `hills` | 1.36 ms | **0.97 ms** | 1.53 ms | **1.03 ms** | 1.4× / 1.5× |
| `petals` | 1.34 ms | **0.91 ms** | 1.55 ms | **0.76 ms** | 1.5× / 2.0× |
| `prism` | 1.83 ms | **0.78 ms** | 2.04 ms | **0.95 ms** | 2.3× / 2.1× |
| `bloom` | 0.91 ms | **0.88 ms** | 1.10 ms | **0.92 ms** | 1.03× / 1.2× |
| `dunes` | 1.45 ms | **0.90 ms** | 1.62 ms | **0.94 ms** | 1.6× / 1.7× |
| `horizon` | 1.28 ms | **0.65 ms** | 1.27 ms | **0.68 ms** | 2.0× / 1.9× |

  Все 10 видов (desktop и locked) укладываются в цель **≤ 2.0 ms** (9 из 10 — ≤ 1.03 ms).
- **Кэширование кадра живых обоев в композиторе** (`crates/favor-comp/src/background.rs`, `render.rs`, `udev.rs`, `winit.rs`, `remote.rs`): добавлены `GlesLiveFrameCache` (per-output offscreen `GlesTexture` + хэш состояния параметров) и лёгкий `CachedWallpaperElement` (`OutputRenderElements::CachedWallpaper`). В `prepare_render` шейдер обоев выполняется только при изменении состояния (30 к/с в Eco или 0 раз при статичных обоях), а 60 к/с анимации UI переиспользуют кэшированную текстуру без повторного запуска шейдера и без CPU/GPU-столла.

### 1. Акцентный цвет во всех слоях оболочки (общая функция + плавный переход 200 мс)
- В `crates/favor-shell/src/lib.rs` введена единая функция `apply_theme_to_global` (`ShellTheme`, `accent_rgb`, `lerp_rgb_u8`, `theme_accent_rgb`); все 12 слоёв (`TopBarLayer`, `DesktopLayer`, `DockLayer`, `ContextMenuLayer`, `OverviewLayer`, `WindowSwitcherLayer`, `ControlCenterLayer`, `CalendarLayer`, `OsdLayer`, `BannerLayer`, `LockScreenLayer`, `PowerMenuLayer`) переведены на неё без дублирования, с общим методом `apply_theme(ShellTheme)`.
- В `crates/favor-comp/src/builtin_shell.rs` добавлены единый метод `BuiltinShell::apply_theme_to_all_layers`, `sync_theme_from_settings` и плавная 200 мс интерполяция (`ACCENT_TRANSITION_DURATION`, `Easing::EaseInOutCubic`) при живом изменении `Settings.appearance.accent` в `favor.toml` (мгновенная при старте или выключенных анимациях).
- Обновлены Slint-компоненты (`crates/favor-shell/ui/common.slint`, `panel.slint`, `dock.slint`, `desktop.slint`, `overview.slint`, `lock.slint`, `power.slint`):
  - панель: активная точка рабочего стола, активная рамка/заливка `PanelButton`, индикатор непрочитанных;
  - док: индикатор запущенного и сфокусированного приложения в акценте с плавной анимацией;
  - рабочий стол: выделенная карточка иконки, подпись и рамка выделения;
  - обзор и Alt+Tab: активный переключатель «Окна / Программы», рамка и бейдж номера активного рабочего стола, выделение элемента в сетке приложений, рамка окна в `WindowSwitcher`;
  - экран блокировки: градиент и рамка аватара из `Theme.accent`, кольцо фокуса поля пароля (2 px), кнопка отправки и hover кнопки питания;
  - баннеры уведомлений: левая акцентная полоска, акцентная обводка и акцентная основная кнопка действия;
  - меню питания: акцентная рамка при наведении; OSD, центр управления и календарь используют `Theme.accent`.

### 2. Обои следуют акценту (`u_accent`, кроссфейд 400 мс, CPU/Pixman)
- В `crates/favor-wallpaper/src/lib.rs` и `shaders/common.glsl` добавлен uniform `vec3 u_accent` (`ACCENT_UNIFORM`), хелперы гармоничной триады (`hue_rot`, `accent_hi`, `accent_pos`, `accent_neg`, `accent_deep`, `accent_light_bg`, `accent_for_light`) и CPU-тонирование `tint_rgba_with_accent` (используется в `render_cpu` и при загрузке JPEG-заглушек живых обоев на Pixman).
- Все 10 шейдеров адаптированы под `u_accent` в тёмной и светлой теме для всех 6 акцентов (`Ocean`, `Violet`, `Emerald`, `Coral`, `Amber`, `Graphite`).
- В `crates/favor-comp/src/background.rs` `wallpaper_uniform_names()` регистрирует `u_accent` как `UniformType::_3f`, `build_wallpaper_uniforms()` передаёт его в каждый вызов шейдера, а `WallpaperManager` плавно интерполирует `u_accent` за 400 мс (`WALLPAPER_CROSSFADE_DURATION`) и инвалидирует `PixmanCacheKey` при смене акцента.

### 3. Исправление замечаний из приёмки 14
- **«Складки» (`folds.frag`), экран блокировки**: найдена причина грязно-серого пятна — в `folds.frag` блик `sheen = exp(-max(dy, 0.0) / ...) * 0.09` не умножался на маску листа `inside`, из-за чего в верхнем небе над листами накапливался светло-серый фон `+0.54`, поверх которого `lock_readability` создавал грязное овальное пятно. `sheen` теперь ограничен `inside`, а `lock_readability` в `common.glsl` переделан в мягкую широкую вуаль в глубоком тоне обоев (`accent_deep`). Перегенерирован `docs/wallpapers/folds-locked.png` (и все 50 превью в `docs/wallpapers/`), визуально проверено — серого облака нет.
- **Пейсинг «Экономно» (30 к/с вместо ~20) и «Плавно» (60 к/с)** (`crates/favor-comp/src/udev.rs`): в `frame_finish` вычислена функция `compute_wallpaper_repaint_delay(vblank_clock, now, frame_duration, vblanks)`, привязанная к аппаратной метке `vblank_clock` (а не к `now`, что исключает накопление epoll-джиттера), с пробуждением через 1 мс после пропущенного vblank (за ~15.6 мс до целевого на 60 Гц; `Timer::immediate()` для Smooth), а ветка `!has_rendered && needs_wallpaper` будится за один кадр до `next_target`, а не в момент самого `next_target`. В связке с шейдерами ≤ 1.7 мс тест `drm_wallpaper_pacing_hits_exact_30_fps_eco_and_60_fps_smooth_at_60hz` подтверждает ровно **300 кадров/10 с** в Eco и **600 кадров/10 с** в Smooth.

### 4. Превью для приёмки
- `docs/wallpapers/accent/<kind>-<accent>.png`: сгенерированы все **60** превью (10 видов × 6 акцентов, 1280×800) на локальном GPU.
- `docs/wallpapers/*.png`: обновлены все **50** превью (1920×1200), включая исправленный `docs/wallpapers/folds-locked.png`.
- `docs/wallpapers/accent/shell-*.png`: через `favor-shell-preview --accents` сгенерированы скриншоты оболочки со всеми 6 акцентами (`shell-ocean.png`, `shell-violet.png`, `shell-emerald.png`, `shell-coral.png`, `shell-amber.png`, `shell-graphite.png`), а также `shell-calendar-banner-coral.png`, `shell-overview-coral.png` и `shell-lock-violet.png`.

### 5. Проверки и тесты
- `cargo test --offline -p favor-wallpaper --features preview` — 5/5 passed (включая `shader_sources_include_common_header_and_all_uniforms` и `cpu_render_tints_pixels_according_to_accent`).
- `cargo test --offline -p favor-wallpaper --features preview -- --ignored gpu_accent_uniform_affects_all_ten_shaders` — passed (все 10 шейдеров компилируются на GPU и меняют рендер при смене `u_accent`).
- `cargo test --offline -p favor-wallpaper --features preview -- --ignored benchmark_wallpaper_shaders` — passed (все 10 видов ≤ 1.71 ms).
- `cargo test --offline -p favor-shell` — 45/45 passed (включая `shared_theme_helper_applies_all_six_accents_across_all_twelve_shell_layers`).
- `cargo test --offline -p favor-comp` — 86 unit + 4 `favor-ctl` + 30 integration = 120/120 passed (включая `wallpaper_uniforms_include_accent_vec3_and_value`, `wallpaper_manager_accent_crossfades_over_400ms_and_invalidates_pixman_cache`, `builtin_shell_accent_applies_to_all_layers_with_smooth_200ms_transition`, `drm_wallpaper_pacing_hits_exact_30_fps_eco_and_60_fps_smooth_at_60hz`).
- `cargo clippy --offline -p favor-wallpaper --features preview --all-targets --no-deps -- -D warnings` — 0 warnings.
- `cargo clippy --offline -p favor-shell --all-targets --no-deps -- -D warnings` — 0 warnings.
- `cargo clippy --offline -p favor-comp --all-targets --no-deps -- -D warnings` — 0 warnings.

## Замечания проверки (из приёмки 14)
- «Складки», экран блокировки: затемнение под часами получилось грязно-серым пятном
  (см. `docs/wallpapers/folds-locked.png`) — сделай его в тон обоям (тёмно-фиолетовым),
  мягче по краям, без серого «облака».
- На ноутбуке в простое (режим «Экономно») обои шли ~20 к/с вместо 30 (`favor-ctl stats`
  `frames≈200/10 с`) — проверь, что после 14 ровно 30 (и 60 в «Плавно»).
