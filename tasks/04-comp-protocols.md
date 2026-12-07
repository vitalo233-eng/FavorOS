# 04 — Протоколы Wayland в wili-comp

План: `docs/SHELL2-PLAN.md`, этап A. Правила: `tasks/README.md`. Опирается на 01–03.

## Цель
Чтобы обычные программы (Firefox, GTK4/libadwaita, Qt6, mpv, OBS, игры через Wine/Proton
на Wayland, wl-clipboard, grim, swaylock-подобные) работали полноценно: буфер обмена,
перетаскивание, аппаратное видео, захват экрана, блокировка, активация окон.

## Можно менять
`crates/wili-comp/` (новые модули — `src/protocols/*.rs` по одному на группу).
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
(допиши сюда)

## Дополнение после приёмки 03
- Заголовки SSD сейчас рисуются встроенным растровым шрифтом — это временно. НЕ трогай в этом
  задании; в задаче 06 заголовок окна будет рисовать Slint-слой.
