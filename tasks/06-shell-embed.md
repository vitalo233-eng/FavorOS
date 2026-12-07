# 06 — Встроенная оболочка: Slint внутри wili-comp

План: `docs/SHELL2-PLAN.md`, этап B. Правила: `tasks/README.md`. Опирается на 01–03.

## Цель
Оболочка (панель, док, обзор, центр управления, блокировка…) рисуется Slint'ом на GPU
внутри процесса композитора и анимируется строго по vblank. В этом задании — механизм
встраивания и первый слой: верхняя панель-заглушка с часами, чтобы проверить весь путь.

## Можно менять
`crates/wili-comp/` и новый крейт `crates/wili-shell/` (его Cargo.toml создай сам по образцу
`crates/wili-ui/Cargo.toml`; зависимости — `slint` из workspace с фичей `renderer-femtovg`,
без `backend-winit`; `wili-ui`, `wili-config`). Добавь крейт в `members` корневого Cargo.toml
(это разрешено).

## Технические факты (проверены Claude)
- `slint::platform::femtovg_renderer::FemtoVGRenderer::new(impl OpenGLInterface)` рисует
  **в кадровый буфер 0 текущего EGL-контекста** (femtovg перед кадром делает
  `bind_framebuffer(0)`), а не в произвольный FBO. Поэтому:
- для каждого слоя оболочки создаётся **отдельный EGL-контекст, общий (shared) с контекстом
  GLES-рендера Smithay** (`EGLContext::new_shared`), и **pbuffer-поверхность** размера слоя;
  `OpenGLInterface::ensure_current` делает этот контекст текущим с этой pbuffer-поверхностью;
- после `renderer.render()` кадр копируется на GPU в текстуру, созданную в общем
  контексте (`glCopyTexSubImage2D` из pbuffer или `eglBindTexImage`), затем `glFinish`/fence;
  текстура оборачивается в `GlesTexture::from_raw` и рисуется как обычный render element
  поверх окон (слои оболочки — над окнами, обои — под ними);
- после работы Slint обязательно вернуть текущим контекст Smithay (`make_current`).
- Без GPU (Pixman) — тот же Slint с `renderer-software` в буфер памяти и загрузка как
  `MemoryRenderBuffer` (с учётом областей повреждения, которые отдаёт software-рендер).

## Что сделать
1. `wili-shell`: своя `slint::platform::Platform` (`set_platform` один раз при старте),
   `WindowAdapter` на каждый слой (размер, масштаб, `request_redraw` → флаг «нужен кадр»),
   доставка ввода в Slint (`WindowEvent::PointerMoved/Pressed/Released/Scrolled`,
   `KeyPressed/Released` с текстом из xkb) — когда курсор над слоем оболочки, события не
   уходят клиентам; таймеры/анимации Slint через `update_timers_and_animations()` в цикле
   кадра и `duration_until_next_timer_update()` для пробуждения calloop (не чаще нужного).
2. Слой «верхняя панель»: Slint-компонент `TopBar` (высота 34 px, полупрозрачный фон по
   теме из `wili-ui`, слева кнопка «Обзор», по центру дата и время с обновлением раз в
   минуту (или в секунду, если `panel.show_seconds`), справа значки-заглушки) — простой,
   но полностью рабочий путь рендера и ввода (наведение подсвечивает кнопку).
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
