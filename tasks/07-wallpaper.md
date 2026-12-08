# 07 — Обои в композиторе (живые шейдеры и картинки)

План: этап B. Правила: `tasks/README.md`. Опирается на 01–05.

## Готово у Claude
`crates/favor-wallpaper`: 10 живых обоев — GLSL ES 1.00 пиксельные шейдеры
(`Kind::shader()`, uniform'ы `UNIFORMS`, `Params { time, lock, dark, burst, energy, … }`,
`Params::uniform_values()`), проверенный рендер на GPU — `src/preview.rs` (тот же путь
`compile_custom_pixel_shader` + `render_pixel_shader_to`), CPU-резерв `render_cpu` для Pixman.
Статичные картинки — `/usr/share/favor/wallpapers/*.jpg` и любые пути пользователя
(`Settings.appearance.wallpaper_image`, режим `wallpaper_fit`: cover/contain/center).

## Можно менять
`crates/favor-comp/` (+ зависимость `favor-wallpaper.workspace = true`, она уже есть в workspace).

## Что сделать
1. Фон под всеми окнами (вместо нынешнего градиента): если `wallpaper_image` пустой —
   живые обои `Settings.appearance.wallpaper` шейдером на GPU на весь вывод (учитывать масштаб
   и поворот), `dark` = `appearance.dark`; иначе — картинка, загруженная один раз в
   GlesTexture (декодирование в фоновом потоке, большие изображения уменьшать до размера
   вывода, до 4K), масштаб `cover/contain/center` на GPU, плавная смена 400 мс (перекрёстное
   затухание) при смене обоев.
2. Анимация: `appearance.animate_wallpaper = true` — шейдер получает `time` по времени
   презентации и кадр по vblank, НО: не чаще 30 к/с для обоев (если ничего другого не
   меняется), и пауза, когда фон полностью закрыт развёрнутым окном или экран погашен; `false` —
   один неподвижный кадр (время фиксировано) и 0 кадров в простое.
3. Экран блокировки и обзор: `lock = 1.0` (плавно 0→1 за 300 мс) даёт размытый/притушенный
   вариант шейдера; для картинки — гауссово размытие шейдером (два прохода) + затемнение.
4. Pixman: живые обои через `render_cpu` в низком разрешении (¼) один раз и масштаб в
   `MemoryRenderBuffer`; анимации нет; картинки — масштаб на CPU один раз.
5. Изменения `favor.toml` применяются на лету (событие из 03c/inotify).
6. Миниатюры столов в обзоре (задача 09) будут использовать тот же фон — сделай функцию
   рендера фона в произвольную текстуру.

## Тесты
Расчёт прямоугольника для cover/contain/center, выбор разрешения уменьшения, ограничение
частоты кадров анимации — модульные тесты.

## Критерии приёмки
Сборка/clippy/тесты; в QEMU (virgl): все 10 живых обоев и 3 картинки, смена на лету из
«Параметров», `favor-ctl stats` — в простое без анимации 0 кадров, с анимацией ≤ 30 к/с и
≤ 2 мс на кадр.

## Отчёт исполнителя

### Что сделано
1. **Движок обоев (`crates/favor-comp/src/background.rs`, `Cargo.toml`)**:
   - Подключён `favor-wallpaper.workspace = true`; для уже имеющейся зависимости `image` включены фичи `jpeg`, `webp`, `bmp` (все крейты уже были в `Cargo.lock`, сборка полностью офлайн).
   - Реализован `WallpaperManager` взамен `BackgroundGradient`:
     - При пустом `Settings.appearance.wallpaper_image` — рендер всех 10 живых обоев (`LiveWallpaper` → `favor_wallpaper::Kind`) GPU-шейдером на весь физический размер вывода с учётом масштаба и поворота (`output_phys_size`, `dark = appearance.dark`, ленивая компиляция и кэширование шейдеров по `(ContextId, Kind)` в `ShaderCache`).
     - При заданном `wallpaper_image` — асинхронное декодирование в фоновом потоке (`std::thread` + `calloop::channel`), уменьшение больших картинок под размер вывода с жёстким потолком 4K (`3840×2160`, `choose_downscale_size`), однократная загрузка в `GlesTexture`, GPU-масштабирование `cover`/`contain`/`center` через `WALLPAPER_IMAGE_TEX_SHADER` (`WallpaperImageElement`), плавное перекрёстное затухание 400 мс (`EaseInOutCubic`) при смене обоев и откат на живые обои при ошибке чтения/декодирования.
   - **Анимация и ограничение 30 к/с (`background.rs`, `state.rs`, `udev.rs`, `winit.rs`)**:
     - Реализован `WallpaperFramePacer` (`vblanks_per_wallpaper_frame`, `wallpaper_frame_interval`) и состояние `RenderState::WallpaperScheduled` в `udev.rs` + таймер с шагом 30 к/с в `winit.rs`.
     - При `animate_wallpaper = true` `u_time` продвигается по времени презентации, но не чаще 30 к/с в простое (если приходят события ввода/анимации окон, таймер обоев отменяется для мгновенного кадра без лишней перерисовки фона).
     - Автоматическая пауза при перекрытии фона развёрнутым (`Maximized`) или полноэкранным (`FullscreenSurface`) окном (`is_output_background_occluded`) и при погашенном экране (`idle.is_screen_off()` / `dpms_off`).
     - При `animate_wallpaper = false` — статичный кадр (`t = 37.0`) и 0 кадров в простое.
   - **Экран блокировки и обзор (`background.rs`, `render.rs`, `protocols/session_lock.rs`, `builtin_shell.rs`, `input_handler.rs`)**:
     - Плавный переход `lock` 0→1 за 300 мс (`set_lock_active`) при блокировке сессии (`ext-session-lock-v1`) и открытии обзора (`show_window_preview`).
     - Для живых обоев передаётся `u_lock`; для статичных картинок — двухпроходное сепарабельное гауссово размытие на GPU (`GAUSSIAN_BLUR_TEX_SHADER`, горизонтальный + вертикальный проходы в кэшированную текстуру ¼ разрешения) + затемнение (`LOCK_DIM_STRENGTH = 0.38`) и плавное подмешивание при переходе.
     - На экране блокировки обои рисуются под `LockSurface` (обычные окна и панель не рисуются).
   - **Pixman (`background.rs`)**:
     - Живые обои рендерятся один раз через `favor_wallpaper::render_cpu` в разрешении ¼ и кэшируются в `MemoryRenderBuffer` (без анимации); статичные картинки масштабируются/вписываются на CPU один раз с кэшированием по параметрам вывода и обоев.
   - **Живая перезагрузка `favor.toml` (`state.rs`)**:
     - В `poll_config_changes()` при `changes.visual` вызывается `background.apply_appearance(&appearance, now)` с мгновенным применением и 400 мс кроссфейдом.
   - **Рендер фона в произвольную текстуру (`background.rs`)**:
     - Добавлены `WallpaperManager::render_to_texture` и `WallpaperManager::render_to_new_texture` для миниатюр рабочих столов в обзоре (задача 09).
2. **Исправления замечаний проверки (из приёмки 03c)**:
   - В `input_handler.rs` добавлена поддержка `Super + ПКМ` в любой точке окна → интерактивное изменение размера (выбор квадранта `ResizeEdge` относительно окна, без передачи клика клиенту) в дополнение к `Super + ЛКМ` → перемещение.
   - В `wm/mod.rs`, `shell/grabs.rs` и `render.rs` предпросмотр привязки (`SnapPreviewState`) хранит `window_id` перетаскиваемого окна и теперь рисуется строго **под** перетаскиваемым окном, но **над** остальными окнами.
   - В `tests/input_focus_integration.rs` добавлен интеграционный тест `super_drag_moves_with_lmb_resizes_with_rmb_and_snap_preview_draws_below_dragged_window`, проверяющий `Super+ЛКМ` (перемещение + привязка без `xdg_toplevel.move`), `Super+ПКМ` (изменение размера с `State::Resizing`) и порядок слоёв рендера (перетаскиваемое окно → предпросмотр привязки → фоновое окно).
3. **Модульные тесты (`background.rs`)**:
   - Проверка расчёта прямоугольников и UV для `Cover`, `Contain`, `Center`.
   - Проверка выбора разрешения уменьшения (сохранение мелких картинок, уменьшение под вывод, потолок 4K).
   - Проверка ограничителя частоты кадров (60 Гц, 144 Гц, 1000 Гц ≤ 30 к/с).
   - Проверка переходов кроссфейда (400 мс) и `lock_morph` (300 мс).

### Что не сделано
- Проверка в реальном QEMU (virgl) и замер `favor-ctl stats` на живом стенде не запускались в текущей песочнице (доступны только локальные офлайн-сборка, clippy и тесты).

### Проверки
- `cargo clippy --offline -p favor-comp --all-targets --no-deps -- -D warnings` — прошло без предупреждений (Примечание: без `--no-deps` clippy выдаёт 4 существующих предупреждения в чужом крейте `favor-wallpaper`, который нельзя менять по правилам `tasks/README.md`).
- `cargo test --offline -p favor-comp` — прошло: 62 unit-теста (`lib`), 3 unit-теста (`favor-ctl`), 7 интеграционных тестов (`input_focus_integration`), 2 интеграционных теста (`protocols_integration`) — всего 74/74 OK.
- `cargo build --offline -p favor-comp` — собралось без предупреждений.

### Вопросы
Нет.

## Замечания проверки (из приёмки 03c)
- Добавь интеграционный тест (как `tests/input_focus_integration.rs`): Super зажат + ЛКМ в
  любой точке окна → перемещение окна; Super+ПКМ — изменение размера. WezTerm с
  `INTEGRATED_BUTTONS` сам не шлёт `xdg_toplevel.move` при перетаскивании полосы вкладок,
  поэтому для него Super+перетаскивание — основной способ; должен работать надёжно.
- Предпросмотр привязки сейчас рисуется поверх перетаскиваемого окна (окно «синеет»).
  Рисуй предпросмотр ПОД перетаскиваемым окном, но над остальными.
