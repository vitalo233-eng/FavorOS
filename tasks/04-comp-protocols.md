# 04 — Протоколы Wayland в favor-comp

План: `docs/SHELL2-PLAN.md`, этап A. Правила: `tasks/README.md`. Опирается на 01–03.

## Цель
Чтобы обычные программы (Firefox, GTK4/libadwaita, Qt6, mpv, OBS, игры через Wine/Proton
на Wayland, wl-clipboard, grim, swaylock-подобные) работали полноценно: буфер обмена,
перетаскивание, аппаратное видео, захват экрана, блокировка, активация окон.

## Можно менять
`crates/favor-comp/` (новые модули — `src/protocols/*.rs` по одному на группу).
Справка: `../ref/smithay/anvil/` и `../ref/smithay/src/wayland/` (есть `delegate_*!` для всего ниже).

## Что сделать
1. **wlr-layer-shell** (`zwlr_layer_shell_v1`): слои background/bottom/top/overlay, якоря,
   отступы, `exclusive_zone` (рабочая область окон уменьшается — используй ту же функцию, что
   и для панели из задачи 06/зоны исключения в 03), `keyboard_interactivity`
   (none/exclusive/on_demand). Обычные `layer`-клиенты (например, `swaybg`, уведомления)
   должны отображаться.
2. **linux-dmabuf v4** (с feedback: main device = наш render node, tranche для scanout) и
   **wl_drm** для старых EGL-клиентов. В Pixman-режиме dmabuf не объявлять.
3. **viewporter**, **fractional-scale-v1**, **single-pixel-buffer**, **presentation-time**
   (если ещё нет), **content-type** (подсказка для видео/игр — сохранить в состоянии окна).
4. **data-device** (буфер обмена + drag-and-drop между клиентами с иконкой перетаскивания),
   **primary-selection**, **wlr-data-control** (для wl-clipboard/менеджеров буфера).
5. **pointer-constraints** + **relative-pointer** (игры, Blender): lock/confine,
   относительные движения из libinput (unaccelerated дельты). **pointer-gestures**
   (свайпы/щипки тачпада — переслать клиенту, если жест не забран системой).
6. **idle-notify** (ext-idle-notify-v1) + **idle-inhibit** (видео не даёт гасить экран);
   таймер простоя композитора учитывает ингибиторы. Сам таймер гашения экрана —
   `Settings.session` (если поля нет — 10 мин по умолчанию, константой).
7. **screencopy**: `ext-image-copy-capture-v1` + `ext-image-capture-source-v1` (output и
   toplevel), а также старый **wlr-screencopy-unstable-v1** (grim, OBS через
   xdg-desktop-portal-wlr). Копирование через GPU (blit в shm или dmabuf клиента).
8. **ext-session-lock-v1**: при блокировке — только поверхности блокировщика, ввод только им;
   если клиент блокировки упал — экран остаётся заблокированным (сплошной цвет), не
   раскрывать окна.
9. **xdg-activation-v1** (фокус по токену; без токена — пометить окно «требует внимания»,
   флаг в состоянии окна для будущего дока), **xdg-foreign v2**, **xdg-dialog-v1** (модальные
   диалоги поверх родителя, центрирование по родителю), **xdg-toplevel-icon** (сохранить),
   **foreign-toplevel-list** (ext) и **wlr-foreign-toplevel-management** (список окон для
   внешних док-панелей; минимизация/активация/закрытие по запросу).
10. **cursor-shape-v1** (клиенты задают форму курсора по имени — у нас курсоры Adwaita,
    загрузка темы через `xcursor`, кешировать), **tablet v2** (базово, если libinput видит
    планшет), **text-input-v3/input-method-v2** — объявить и пробросить (IME позже).
11. **security-context-v1**: клиенты из Flatpak (`wp_security_context`) не получают
    привилегированных протоколов: data-control, screencopy, foreign-toplevel-management,
    session-lock, layer-shell. Сделай фильтр глобалов (`can_view` у `GlobalDispatch`) —
    это важно, иначе любое Flatpak-приложение сможет читать экран.
12. Xwayland — НЕ в этом задании.

## Тесты
- Модульные: фильтр глобалов для security-context (таблица «протокол → разрешён ли
  песочнице»), расчёт рабочей области с несколькими exclusive_zone на разных краях.
- Протокольный интеграционный тест в `tests/` с `wayland-client` (уже в Cargo.lock через
  smithay? если нет — не добавляй сеть, а сделай тест через `smithay::reexports::wayland_server`
  + `UnixStream` пару и проверь список глобалов после `wl_registry`), запуск headless.

## Критерии приёмки
- Сборка и clippy без предупреждений, тесты проходят.
- Claude проверит в QEMU (virtio-vga-gl): `wl-copy`/`wl-paste` между терминалами, перетаскивание
  текста, `grim` снимок, `wlr-randr`/`wayland-info` список глобалов, видео в mpv
  (dmabuf), блокировка через тестовый клиент session-lock, idle-inhibit через mpv.
- RSS композитора не вырос больше чем на 15 МБ.

## Отчёт исполнителя

### Что сделано
- Создана модульная структура `crates/favor-comp/src/protocols/` (и `crates/favor-comp/src/lib.rs` для интеграционных тестов без изменения зависимостей в `Cargo.toml`):
  1. **wlr-layer-shell** (`src/protocols/layer_shell.rs`): слои `Background`/`Bottom`/`Top`/`Overlay`, якоря, отступы, `exclusive_zone` через общую чистую функцию `compute_work_area` / `output_work_area` (переиспользуется в `wm::output_work_area` и `shell::fixup_positions`, с автоматическим переразмещением максимизированных/пристыкованных окон при изменении рабочей области), `keyboard_interactivity` (`None`/`OnDemand`/`Exclusive`), обработка popup-окон layer-поверхностей (`new_popup` + рендер в `render.rs`), фильтрация через `security-context`.
  2. **linux-dmabuf v4 + wl_drm**: проверено и сохранено — в GLES-режиме `udev.rs`/`winit.rs` объявляют `zwp_linux_dmabuf_v1` v4 с feedback (main device = render node, tranche для scanout) и привязывают `wl_drm` через `bind_wl_display`; в Pixman-режиме dmabuf и `wl_drm` не объявляются.
  3. **viewporter, fractional-scale-v1, single-pixel-buffer, presentation-time, content-type** (`src/protocols/xdg_extras.rs`): добавлен `wp_content_type_manager_v1` (`ContentTypeHint`: None/Photo/Video/Game сохраняется в `WmWindow.content_type` на commit); остальные 4 протокола проверены и активны.
  4. **data-device, primary-selection, wlr-data-control**: буфер обмена, DnD с иконкой перетаскивания, `primary-selection` и `zwlr_data_control_manager_v1` (добавлен фильтр `security-context` для `wlr-data-control`).
  5. **pointer-constraints, relative-pointer, pointer-gestures**: проверено и доработано — исправлен расчёт origin окна в `cursor_position_hint` (с учётом позиции в `Space` и высоты SSD-заголовка), добавлена изоляция при блокировке сессии.
  6. **idle-notify + idle-inhibit** (`src/protocols/idle.rs`): подключены `ext_idle_notifier_v1` и `zwp_idle_inhibit_manager_v1`; любая пользовательская активность (ввод в `udev` и `winit`) уведомляет `ext-idle-notify`, сбрасывает таймер гашения экрана и пробуждает DPMS; ингибиторы на живых видимых поверхностях блокируют переход в idle и гашение экрана; таймер гашения экрана берётся из `Settings.session.screen_off_min` (константа `DEFAULT_SCREEN_OFF_MIN = 10`, `0` = отключено) с переключением DRM DPMS в `udev.rs`.
  7. **screencopy** (`src/protocols/screencopy.rs`): реализованы `zwlr_screencopy_manager_v1` (v3, `capture_output`, `capture_output_region`, `copy`, `copy_with_damage`, shm + dmabuf), `ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1` и `ext_image_copy_capture_manager_v1` (сессии для output и toplevel, флаг `paint_cursors`, копирование через GPU в `dmabuf` напрямую через `Bind<Dmabuf>` или offscreen-рендер в `wl_shm` с конвертацией форматов `XRGB8888`/`ARGB8888`/`XBGR8888`/`ABGR8888`). В Pixman-режиме dmabuf-форматы в screencopy не объявляются. Все глобалы screencopy скрыты от песочницы.
  8. **ext-session-lock-v1** (`src/protocols/session_lock.rs`): при блокировке снимается фокус и захваты со всех обычных клиентов, рисуются только поверхности блокировщика (или сплошной цвет `LOCK_FALLBACK_COLOR`, если клиент упал или поверхность ещё не закоммичена), весь ввод маршрутизируется только в lock-поверхность, системные шорткаты блокируются, screencopy не раскрывает окна; при падении клиента блокировки сессия остаётся заблокированной.
  9. **xdg-activation-v1, xdg-foreign v2, xdg-dialog-v1, xdg-toplevel-icon-v1, ext-foreign-toplevel-list-v1, wlr-foreign-toplevel-management-v1** (`src/protocols/xdg_extras.rs`, `src/protocols/foreign_toplevel.rs`):
     - `xdg-activation-v1`: при валидном токене с актуальным serial переводит фокус и снимает флаг внимания; без токена / с невалидным или просроченным токеном выставляет `WmWindow.demands_attention = true`.
     - `xdg-foreign v2`: подключён и делегирован.
     - `xdg-dialog-v1`: отслеживает `set_modal`/`unset_modal` (`WmWindow.is_modal`), держит модальные диалоги поверх родителя и центрирует дочерние окна/диалоги относительно родителя в пределах рабочей области.
     - `xdg-toplevel-icon-v1`: объявлены размеры `24/32/48/64`, имя иконки и число буферов сохраняются в `WmWindow.icon`.
     - `ext-foreign-toplevel-list-v1` и `zwlr_foreign_toplevel_manager_v1` (v3): синхронизируются с жизненным циклом окон (`title`, `app_id`, `state`, `output_enter`/`output_leave`, `parent`, `closed`), обрабатывают запросы активации, закрытия, максимизации, минимизации и fullscreen; скрыты от песочницы.
  10. **cursor-shape-v1, tablet v2, text-input-v3, input-method-v2** (`src/protocols/cursor_shape.rs`, `src/cursor.rs`): подключён `wp_cursor_shape_manager_v1`, загрузка темы курсоров в `src/cursor.rs` переведена на `Adwaita` по умолчанию (с fallback на `default` и процедурные курсоры), расширены алиасы форм курсора и ограничён размер кеша `MemoryRenderBuffer` (64 записи); `tablet v2`, `text-input-v3`, `input-method-v2` подключены (`input-method-v2` и `virtual-keyboard-v1` дополнительно скрыты от песочницы).
  11. **security-context-v1** (`src/protocols/security.rs`): централизованная таблица политики `ProtocolGlobal::SANDBOX_POLICY_TABLE` и фильтр `can_view` для всех привилегированных протоколов (`wlr-data-control`, `wlr-screencopy`, `ext-image-copy-capture`, `ext-image-capture-source` output/toplevel, `wlr-foreign-toplevel-management`, `ext-foreign-toplevel-list`, `ext-session-lock`, `wlr-layer-shell`, `wp-security-context`, `input-method-v2`, `virtual-keyboard-v1`).
- Добавлены модульные тесты (`protocols::security::tests::*`, `protocols::layer_shell::tests::*`) и headless-интеграционные тесты в `crates/favor-comp/tests/protocols_integration.rs` (проверка полного списка глобалов для обычного клиента, сокрытия привилегированных глобалов для Flatpak-клиента с `wp_security_context`, и сохранности блокировки `ext-session-lock-v1` при падении клиента).

### Что не сделано
- Проверка в QEMU (virtio-vga-gl) с живыми клиентами (`wl-copy`/`wl-paste`, `grim`, `mpv`, `wayland-info` и т.д.) и замер RSS — выполняется на этапе приёмки в QEMU.
- Xwayland — не входило в задание (п. 12).
- `ext_image_copy_capture_cursor_session_v1`: отвечает корректным `leave`/`stopped` (отдельный поток захвата только спрайта курсора не реализуется; курсор композитится в основной кадр через `Options::PaintCursors`).

### Команды проверки
- `cargo check --offline -p favor-comp` — успешно, 0 предупреждений в `favor-comp`.
- `cargo clippy --offline -p favor-comp --all-targets` — успешно, 0 предупреждений в `favor-comp`.
- `cargo test --offline -p favor-comp` — успешно: 44 unit-теста (`lib`), 3 unit-теста (`favor-ctl`), 2 headless-интеграционных теста (`tests/protocols_integration.rs`), всего 49 passed / 0 failed.
- `cargo build --offline -p favor-comp` — успешно, 0 предупреждений в `favor-comp`.

### Вопросы
Нет. Новые зависимости в `Cargo.toml` не потребовались.

## Дополнение после приёмки 03
- Заголовки SSD сейчас рисуются встроенным растровым шрифтом — это временно. НЕ трогай в этом
  задании; в задаче 06 заголовок окна будет рисовать Slint-слой.
