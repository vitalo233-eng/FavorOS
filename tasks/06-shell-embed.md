# 06 — Встроенная оболочка: Slint внутри wili-comp

План: `docs/SHELL2-PLAN.md`, этап B. Правила: `tasks/README.md`. Опирается на 01–03.

## Цель
Оболочка (панель, док, обзор, центр управления, блокировка…) рисуется Slint'ом на GPU
внутри процесса композитора и анимируется строго по vblank. В этом задании — механизм
встраивания и первый слой: верхняя панель-заглушка с часами, чтобы проверить весь путь.

## Можно менять
`crates/wili-comp/` и `crates/wili-shell/` (крейт уже создан Claude, в workspace;
зависимости в его Cargo.toml можно дополнять крейтами, которые уже есть в Cargo.lock).

## Технические факты (проверены Claude, прототип рабочий)
- Прототип уже в репозитории: `crates/wili-shell/src/gl_layer.rs` + `src/bin/wili-shell-proto.rs`
  (рендер TopBar на GPU в текстуру: первый кадр 32 мс, далее 0.28 мс). **Строй на нём.**
- Slint FemtoVG всегда рисует в кадровый буфер 0. `GlLayer` создаёт EGL-контекст, общий с
  контекстом Smithay (`EGLContext::new_shared`), текстуру + FBO (+ stencil — нужен FemtoVG), а
  `OpenGLInterface::get_proc_address` подменяет `glBindFramebuffer`: привязка 0 → FBO слоя.
- Текстуру слоя композитор оборачивает `GlesTexture::from_raw(...)` (контексты общие) и рисует
  как render element поверх окон; после рендера слоя вернуть текущим контекст Smithay.
- Без GPU (Pixman) — Slint `renderer-software` в буфер памяти → `MemoryRenderBuffer`.

## Что сделать
1. `wili-shell`: своя `slint::platform::Platform` (`set_platform` один раз при старте),
   `WindowAdapter` на каждый слой (размер, масштаб, `request_redraw` → флаг «нужен кадр»),
   доставка ввода в Slint (`WindowEvent::PointerMoved/Pressed/Released/Scrolled`,
   `KeyPressed/Released` с текстом из xkb) — когда курсор над слоем оболочки, события не
   уходят клиентам; таймеры/анимации Slint через `update_timers_and_animations()` в цикле
   кадра и `duration_until_next_timer_update()` для пробуждения calloop (не чаще нужного).
2. **Слой «верхняя панель» — готовый UI**: Claude уже написал компоненты оболочки в
   `crates/wili-shell/ui/` (`shell.slint`: `TopBar`, глобал `ShellState`; `panel.slint`,
   `dock.slint`, `desktop.slint`, `control.slint`, `power.slint`; модуль `wili_shell::ui`,
   офскрин-предпросмотр `src/bin/wili-shell-preview.rs`). НЕ переписывай их вид; можно
   добавлять колбэки/свойства. В этом задании встрой `TopBar` (высота 34 px) как слой поверх
   окон: заполняй `ShellState` (часы `clock` и `date-short` локализованно, без новых крейтов;
   обновление раз в минуту или раз в секунду при `panel.show_seconds`; `workspace`/`workspaces`
   и `active-app` из менеджера окон задачи 03; `layout` — текущая раскладка), колбэк
   `overview` и клик по точкам рабочих столов — переключение стола. Индикаторы сети/звука/
   батареи пока статичны (следующие задачи). Переводы: `crates/wili-shell/po/translations.tsv`
   + `python3 tools/po.py crates/wili-shell` (новые @tr-строки добавляй туда с ru и uk).
3. Окна не залезают под панель (зона исключения: развёрнутые/привязанные окна начинаются
   под панелью).
4. Тема и язык из `wili_config::Settings` (`Theme.dark`, `Theme.accent`, `apply_language`),
   изменения файла применяются на лету через `wili_config::Watcher`.
5. В простое — 0 кадров; при наведении/анимации — кадры по vblank, только для повреждённой
   области слоя.

## Критерии приёмки
- Сборка и clippy без предупреждений.
- В QEMU (virtio-vga-gl) и в winit-режиме: панель видна, время верное, наведение подсвечивает
  кнопку, `wili-ctl stats` в простое — `frames=0`; при движении мыши над панелью кадры есть.
- RSS процесса wili-comp с панелью — не больше 120 МБ (`wili-ctl stats`).

## Отчёт исполнителя
(допиши сюда)

## Замечания проверки (из приёмки 05)
- После `output ... scale 1.5` окна остаются за пределами новой (меньшей в логических px)
  рабочей области — при смене масштаба/разрешения возвращать плавающие окна внутрь экрана.
- Заголовки SSD рисуются встроенным растровым шрифтом (кривые буквы «ПаРаметРы»). Сделай
  заголовок окна Slint-слоем (компонент в `crates/wili-shell/ui/`, шрифт как в остальном UI,
  кнопки — те же три круга), растровый шрифт удали.

- Часы/дата на панели: используй `wili_shell::clock` (`now(zone)`, `time_text`, `short_date`,
  `long_date`, `part_of_day`) — он уже есть и покрыт тестами.
