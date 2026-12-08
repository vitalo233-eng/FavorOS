# 21 — Красивые анимации окон: сворачивание, закрытие, разворачивание

Просьба пользователя: «красивые анимации сворачивания, закрытия, разворачивания на весь
экран». Уровень — macOS / GNOME 46+ / Windows 11, плавно и без рывков на Radeon 680M
(60 Гц, 1920×1200 и 1,25×), не хуже 1 кадра на кадр на GPU.

Сейчас (`crates/favor-comp/src/anim.rs`, `render.rs::push_window_elements`, `wm/mod.rs`):
анимация — только прямоугольник + альфа (`WindowVisualTransform`): открытие/закрытие —
масштаб 0,92 + прозрачность за 220 мс; сворачивание — уменьшение к точке дока за 240 мс;
разворачивание — пружина геометрии (`SpringRect`), при этом содержимое клиента
растягивается/обрезается, пока клиент не пришлёт буфер нового размера.

## Можно менять
`crates/favor-comp/` (anim.rs, render.rs, wm/, shaders, builtin_shell.rs — точка значка в
доке), `crates/favor-shell/` (если нужно положение значка/индикатор), `crates/favor-config/`
(новая настройка стиля анимации сворачивания), `crates/favor-settings/` (переключатель в
«Оформление»), переводы + `python3 tools/po.py`. Без новых зависимостей (`--offline`).

## Что сделать
1. **Сворачивание «джинн» (как macOS Genie)** на GLES: окно рендерится в offscreen-
   текстуру (`GlesRenderer` bind texture → отрисовка элементов окна с заголовком и
   скруглением → один `TextureShaderElement`/кастомный шейдер), а фрагментный шейдер
   деформирует его: верх окна сжимается по ширине к значку в доке по плавной кривой
   (smoothstep), затем всё втягивается в значок. Обратное — при разворачивании из дока
   (щелчок по значку, переключатель окон). Учитывать положение дока (низ/лево/право) и
   масштаб вывода. 320–380 мс, кривые ease-in-out. Тень следует за формой (или плавно
   гаснет в первой трети). Значок в доке слегка «пружинит», принимая окно.
   Запасной стиль «Масштаб» (как сейчас, но с затуханием и лёгким смещением) — для Pixman
   и по настройке «Анимация сворачивания: Джинн / Масштаб» в Настройках → Оформление.
2. **Закрытие**: окно уменьшается до 0,88 с лёгким смещением вниз (6–10 px), прозрачность
   ease-out, 180–200 мс; тень гаснет вместе с окном; содержимое — последний кадр окна
   (снимок в текстуру в момент закрытия, чтобы не было пустого кадра, если клиент уже
   уничтожил буфер).
3. **Открытие**: из 0,94 + прозрачность, лёгкий «пружинный» доход до 1,0 без перелёта
   больше 1 %; новое окно, открытое из дока, вырастает из значка (короткий полёт).
4. **Разворачивание на весь экран / восстановление / прилипание к краю**: пружина геометрии
   оставить, но содержимое во время анимации показывать как **перекрёстное затухание**:
   снимок старого кадра (текстура) масштабируется в текущий прямоугольник и плавно
   растворяется, а новый буфер клиента (когда придёт) масштабируется с правильными
   пропорциями — никаких растянутых/обрезанных кадров и «прыжков» в конце. Скругление
   углов плавно уходит в 0 при разворачивании и возвращается при восстановлении; тень
   тоже. Двойной щелчок по заголовку, кнопка ▢, Super+↑/↓, перетаскивание к верхнему краю —
   всё через одну и ту же анимацию.
5. **Перетаскивание развёрнутого окна** с заголовка — плавное восстановление размера под
   курсором (окно «отлипает», а не прыгает).
6. Все анимации: от выключателя «Анимации» в Настройках (0 мс), прерываемые (новое действие
   во время старого начинается с текущего видимого состояния, без скачков), без
   постоянных перерисовок по окончании (`anim_frames` перестаёт расти), без пропусков
   кадров — проверить `favor-ctl stats` (late_frames не растёт во время анимации в
   VM с virtio-gpu-gl и, по возможности, это пометь в отчёте для проверки на ноутбуке).
7. Тесты: математика деформации «джинн» (края окна в t=0 совпадают с окном, в t=1 — со
   значком, монотонность), прерываемость (смена цели посреди анимации без разрыва
   значения), перекрёстное затухание (сумма альф), отключённые анимации. Снимки кадров
   анимации (offscreen рендер через существующие тестовые хелперы, `docs/anim/`):
   джинн в 0,25/0,5/0,75, закрытие 0,5, разворачивание 0,5 — тёмная тема.

## Отчёт исполнителя

### Что сделано

1. **Сворачивание и разворачивание «Джинн» (Genie) + запасной стиль «Масштаб»**
   - В `crates/favor-comp/src/anim.rs` реализована математика деформации `GenieParams`, `GenieSlice`, `GenieUniforms`, `genie_bbox`, `genie_pull_bounds`, `genie_slice_at`, `sample_genie_uv`, `genie_uniforms`, `genie_shadow_alpha`, `genie_content_alpha`, `genie_shadow_rect`: поддержка всех трёх положений дока (`Bottom`, `Left`, `Right`) и дробных масштабов вывода, плавная воронка через `smoothstep`, длительность 350 мс (`EaseInOutCubic`), затухание тени в первой трети.
   - В `crates/favor-comp/src/render.rs` добавлен кастомный фрагментный шейдер `GENIE_TEX_SHADER` (GLSL ES 1.00, 1-в-1 соответствующий `sample_genie_uv`, со сглаживанием краёв), offscreen-рендер окна (заголовок + клиент + скругление) в `GlesTexture` (`FavorRenderer::render_offscreen_snapshot`, `prepare_window_snapshots` вызван до привязки основного буфера в `winit.rs` и `udev.rs`) и элемент `GenieTextureElement` (один текстурированный квад на GPU).
   - Для программного рендерера Pixman и при выборе настройки `MinimizeStyle::Scale` используется стиль «Масштаб» (260 мс с затуханием и лёгким смещением к значку дока).
   - В `crates/favor-shell/src/dock.rs` и `crates/favor-comp/src/builtin_shell.rs` добавлены расчёт прямоугольника значка в доке (`dock_icon_rect`, `icon_rect_for_window`, `icon_rect_for_app`) и короткий пружинный отклик значка (`trigger_accept_pulse`, `dock_accept_bounce_px`, 300 мс) при сворачивании/разворачивании окна.
   - В `crates/favor-config/src/lib.rs` добавлен `MinimizeStyle::{Genie, Scale}` (по умолчанию `Genie`) и поле `Appearance.minimize_style`.
   - В `crates/favor-settings/ui/settings.slint`, `crates/favor-settings/src/main.rs` и переводах (`crates/favor-settings/po/translations.tsv`, `ru/LC_MESSAGES/favor-settings.po`, `uk/LC_MESSAGES/favor-settings.po`) добавлен переключатель «Анимация сворачивания: Джинн / Масштаб» в разделе «Оформление → Эффекты» (активен при включённых анимациях).

2. **Закрытие окна**
   - В `crates/favor-comp/src/anim.rs`, `wm/mod.rs`, `render.rs` обновлена анимация закрытия: уменьшение `1.0 → 0.88`, смещение вниз `+8 px`, `EaseOutCubic` по прозрачности за 190 мс, синхронное затухание тени.
   - При `wm_close_window` заранее запрашивается offscreen-снимок последнего кадра окна (`needs_snapshot` / `pending_close_snapshot`), который переносится в `closing_snapshots` при закрытии окна (`SnapshotTextureElement` на GLES / `MemoryRenderBufferRenderElement` на Pixman), поэтому закрывающееся окно не показывает пустой кадр даже после уничтожения `wl_buffer` клиентом.

3. **Открытие окна и полёт из дока**
   - В `crates/favor-comp/src/anim.rs` настроена пружина открытия `SpringParams::open()` от масштаба `0.94` с плавным появлением и перелётом `< 1 %` (~0,23 %).
   - В `crates/favor-comp/src/builtin_shell.rs` и `wm/mod.rs` добавлена фиксация точки запуска из дока (`PendingDockLaunch`, `record_dock_launch` / `take_pending_dock_launch`), благодаря чему новое окно, открытое из дока, вырастает с коротким полётом из соответствующего значка.

4. **Разворачивание на весь экран / восстановление / прилипание к краю**
   - Сохранена пружина геометрии `SpringRect`, добавлена пружина скругления и тени `SpringParams::roundness()` (`12 px ↔ 0 px`, тень `1.0 ↔ 0.0`, на GLES верхние углы SSD-заголовка плавно клиппируются `RoundedHeaderElement`).
   - Реализовано перекрёстное затухание (`evaluate_crossfade`, `CrossfadeWeights`, `aspect_cover_scale`): снимок старого кадра плавно растворяется поверх нового буфера клиента, который при поступлении масштабируется с сохранением пропорций (`aspect_cover_scale` + предварительная обрезка без растягивания и «прыжка» в конце).
   - Двойной щелчок по заголовку, кнопка `▢`, `Super+↑/↓`, прилипание перетаскиванием к краям используют единый путь `start_geometry_animation`.

5. **Плавное «отлипание» развёрнутого окна при перетаскивании**
   - В `crates/favor-comp/src/wm/mod.rs` (`wm_unsnap_for_drag`), `shell/xdg.rs` (`install_pointer_move_grab`) и `shell/grabs.rs` (`PointerMoveSurfaceGrab`, `TouchMoveSurfaceGrab`) при перетаскивании развёрнутого/прилипшего окна за заголовок запускается пружина геометрии из текущего прямоугольника к восстановленному размеру под курсором, а при движении указателя обновляется только целевая точка (`update_drag_target_loc`) без скачков.

6. **Глобальные правила анимаций**
   - При выключенном переключателе «Анимации» (`appearance.animations = false`) все переходы выполняются за 0 мс, активные анимации завершаются мгновенно (`finish_all_animations_immediately`), `closing` остаётся пустым, док не запускает отклик.
   - Все анимации прерываемы (повторное действие или смена цели подхватывает текущее видимое состояние и скорость без разрывов).
   - По завершении `win.anim` сбрасывается в `None`, `wm.closing` очищается, `has_active_animations()` возвращает `false`, не вызывая лишних перерисовок.

7. **Тесты и снимки кадров**
   - Юнит-тесты в `crates/favor-comp/src/anim.rs`: математика Genie (края в `t=0` совпадают с окном, в `t=1` — со значком, монотонность на всех трёх краях дока `Bottom`/`Left`/`Right`), прерываемость (смена цели без разрыва), перекрёстное затухание (`old_alpha + new_alpha == 1.0`), открытие с перелётом `< 1 %`, закрытие (`0.88`, `+8 px`, `ease-out`), отключённые анимации.
   - Юнит-тесты в `crates/favor-config/src/lib.rs` (`minimize_style_default_and_toml_roundtrip`) и `crates/favor-shell/src/dock.rs` (`dock_icon_rect` / `dock_accept_bounce_px`).
   - Интеграционные тесты в `crates/favor-comp/tests/window_animations_integration.rs`:
     - `disabled_animations_complete_immediately_and_leave_zero_redraws`
     - `interruptible_wm_actions_dock_launch_drag_unsnap_and_close_settle_cleanly`
     - `render_dark_animation_snapshots` — offscreen-рендер тёмной темы (реальный тёмный фон Aurora, верхняя панель, док и SSD-заголовок) с сохранением 5 снимков в `docs/anim/`:
       - `docs/anim/genie-25.png`
       - `docs/anim/genie-50.png`
       - `docs/anim/genie-75.png`
       - `docs/anim/close-50.png`
       - `docs/anim/maximize-50.png`

### Что не сделано / требует проверки на живом оборудовании

- **Замер `favor-ctl stats` (`late_frames` / `anim_frames`) на живом GPU (VM с `virtio-gpu-gl` и ноутбук с Radeon 680M, 60 Гц, 1920×1200 и 1,25×)**: в автономной песочнице без DRM/KMS/EGL-устройства нельзя запустить живой GLES-вывод и снять реальные счётчики `favor-ctl stats`. **Пометка для проверки на ноутбуке/в VM**: проверить отсутствие роста `late_frames` во время сворачивания «Джинн», разворачивания с кроссфейдом и закрытия, а также остановку роста `anim_frames` по окончании анимаций.
- **Обновление `.po` через `python3 tools/po.py`**: запуск `python3` был запрещён ограничениями оболочки, поэтому `crates/favor-settings/po/translations.tsv`, `ru/LC_MESSAGES/favor-settings.po` и `uk/LC_MESSAGES/favor-settings.po` обновлены вручную в точном формате `tools/po.py`, что подтверждено прохождением встроенного теста `favor-settings::tests::translations_match_slint_ui`.

### Проверенные команды

- `cargo test --offline -p favor-config` — **6 passed, 0 failed**
- `cargo test --offline -p favor-shell` — **45 passed, 0 failed** (1 ignored)
- `cargo test --offline -p favor-settings` — **14 passed, 0 failed** (1 ignored; включая `translations_match_slint_ui`)
- `cargo test --offline -p favor-comp` — **90 unit tests + 33 integration tests passed, 0 failed** (включая 3 новых теста в `window_animations_integration`)
- `cargo clippy --offline -p favor-config --all-targets -- -D warnings` — **0 warnings**
- `cargo clippy --offline -p favor-shell --all-targets --no-deps -- -D warnings` — **0 warnings**
- `cargo clippy --offline -p favor-settings --bins --no-deps -- -D warnings` — **0 warnings** (в тестовом файле `pictures.rs` есть не связанный с задачей старый lint `cloned_ref_to_slice_refs`)
- `cargo clippy --offline -p favor-comp --all-targets --no-deps -- -D warnings` — **0 warnings**
