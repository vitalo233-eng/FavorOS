# 03c — Замечания проверки задачи 03 (обязательно исправить)

Правила: `tasks/README.md`. Можно менять `crates/favor-comp/`.

## Замечания проверки
Проверено Claude в QEMU (virtio-vga, Pixman и virgl), WezTerm 2 окна, трассировка
`WAYLAND_DEBUG=1` у клиента.

1. **Ввод уходит не тому окну.** Окно B открыто поверх окна A (B перекрывает A, B «active» в
   `favor-ctl windows`). Курсор над B: клиент B получает `wl_pointer.enter`, через несколько мс —
   `wl_pointer.leave`, хотя курсор не покидал B; клики по B до клиента B не доходят
   (`wl_pointer.button` ни одного). Значит поиск поверхности под курсором (`surface_under` /
   фокус указателя) использует другой порядок окон, чем отрисовка, — скорее всего Space
   (`space.element_under`) против стека менеджера окон или наоборот. Порядок для ввода и для
   рендера должен быть ОДИН (верхнее нарисованное окно получает ввод), с учётом рабочих столов
   (окна других столов не ловят ввод) и анимаций.
2. **Новое окно теряет клавиатуру.** У только что открытого окна B: `wl_keyboard.enter`, затем
   через ~40 мс `wl_keyboard.leave` и `xdg_toplevel.configure` без `activated`, при этом
   `favor-ctl windows` показывает `active=true`. Фокус клавиатуры, состояние `Activated` и поле
   `active` в IPC должны совпадать; новое окно получает фокус и сохраняет его.
3. **Первый клик по неактивному окну** должен и активировать окно, и дойти до клиента (как
   GNOME): сейчас при неактивном окне клик не доходит.
4. После исправлений проверь `xdg_toplevel.move`/`resize` от клиента (WezTerm тянет окно за
   пустое место полосы вкладок) — перетаскивание должно двигать окно, к краю — привязка с
   предпросмотром.
5. Добавь интеграционный тест в `crates/favor-comp/tests/` (headless, как в задаче 04): два
   окна, верхнее получает `enter` и `button` при клике в зоне перекрытия; новое окно получает
   и удерживает `keyboard.enter`.

## Отчёт исполнителя

### Что сделано

1. **Единый порядок окон для отрисовки и ввода (`crates/favor-comp/src/wm/mod.rs`, `src/input_handler.rs`, `src/shell/mod.rs`, `src/shell/element.rs`, `src/shell/xdg.rs`, `src/winit.rs`):**
   - Введены `wm_window_transform`, `wm_surface_under` и `wm_window_under`, обходящие `wm.windows.iter().rev()` для активного рабочего стола в том же порядке и с теми же визуальными координатами/анимациями и смещением перелистывания столов (`slide_offsets`), что и `render::output_elements`. Окна других рабочих столов, свёрнутые, закрытые и неразмещённые окна исключаются.
   - Все вызовы `self.space.element_under(...)` в `input_handler.rs` заменены на единый hit-test по стеку WM; `wm_resize_edge_under` также учитывает `FullscreenSurface`, слои `Overlay`/`Top`, смещение рабочего стола и анимации.
   - Добавлен `sync_space_stack_order()`, синхронизирующий порядок элементов в `Space` с `wm.windows` без `activate = true` после любых операций размещения/перемещения/переключения рабочих столов.
   - Исправлен порядок обработки commit в `CompositorHandler::commit`: `wm_on_toplevel_commit` и `xdg::handle_toplevel_commit` теперь вызываются после `on_commit_buffer_handler` и `window.0.on_commit()` (а не в `add_post_commit_hook`, который в Smithay срабатывает до `CompositorHandler::commit`), благодаря чему новое окно сразу получает реальную геометрию и корректное каскадное размещение на первом же кадре.

2. **Синхронизация фокуса клавиатуры, `xdg_toplevel::State::Activated` и IPC `active` (`crates/favor-comp/src/wm/mod.rs`, `src/input_handler.rs`, `src/shell/grabs.rs`, `src/protocols/layer_shell.rs`, `src/protocols/session_lock.rs`):**
   - Убраны все вызовы `space.map_element(..., true)` / `space.raise_element(..., true)`, которые сбрасывали `Activated` на других окнах в обход `WmState`.
   - `wm_set_active_id` всегда согласует состояние `Activated` на всех окнах (отправляя `configure` только при реальном изменении состояния); при переводе фокуса на layer-surface или session-lock вызывается `wm_set_active_id(None)`.
   - После первичного размещения в `wm_on_toplevel_commit` активное окно сохраняет `Activated` и фокус клавиатуры, а обновление фокуса указателя планируется асинхронно через `schedule_pointer_focus_refresh` (`handle.insert_idle`).

3. **Первый клик по неактивному окну (`crates/favor-comp/src/input_handler.rs`):**
   - В `on_pointer_button` при нажатии сначала обновляется фокус клавиатуры и стек окон (`update_keyboard_focus`), затем при необходимости синхронизируется фокус указателя (`wl_pointer.enter`) на поверхность под курсором, и сразу отправляется `pointer.button(...)` со строго возрастающими serial, поэтому первый же клик и активирует окно, и доходит до клиента.

4. **Клиентские `xdg_toplevel.move`/`resize` и snap с предпросмотром (`crates/favor-comp/src/shell/grabs.rs`, `src/shell/xdg.rs`, `src/wm/mod.rs`):**
   - Устранён deadlock в `PointerMoveSurfaceGrab::motion`: вместо `work_area_for_pointer()` (который пытался повторно захватить мьютекс `self.pointer` внутри grab) используется `work_area_for_point(event.location)`; `work_area_for_window` также переведён на вычисление без блокировки указателя.
   - При старте `install_pointer_move_grab`/`install_pointer_resize_grab` окно фокусируется и сбрасывается активная анимация (`entry.anim = None`); по отпускании кнопки выполняется привязка (`wm_snap_window`), grab снимается через `unset_grab(..., false)` и фокус указателя обновляется по актуальному `surface_under(pos)`.

5. **Интеграционный тест (`crates/favor-comp/tests/input_focus_integration.rs`):**
   - Добавлен headless-набор из 4 тестов на реальном Wayland-сокете и `MockInputBackend`:
     - `overlapping_windows_top_gets_pointer_and_new_window_keeps_keyboard_focus` (включая проверку сохранения `wl_keyboard.enter` + `Activated` после коммитов и рассинхронизации `Space` — ввод в зоне перекрытия уходит верхнему окну B);
     - `first_click_on_inactive_window_activates_and_delivers_button`;
     - `workspace_isolation_prevents_other_workspace_windows_from_catching_input`;
     - `client_initiated_xdg_toplevel_move_drags_and_snaps_with_preview`.

6. **Замена 500 мс polling-таймера конфигов на inotify (`crates/favor-comp/src/state.rs`, `src/input_handler.rs`):**
   - Удалён периодический `Timer::from_duration(500ms)` из `FavorState::init` и вызовы `poll_config_changes()` из `advance_animations` и `keyboard_key_to_action`.
   - Реализован `ConfigInotifyWatcher` на базе `rustix::fs::inotify` (`IN_NONBLOCK | IN_CLOEXEC`, отслеживание каталога `<config_root>/system/` с маской `CLOSE_WRITE | MOVED_TO | CREATE | MODIFY | DELETE | ATTRIB`, корректно ловящей атомарные rename), зарегистрированный как источник calloop `Generic` с одноразовым таймером-дебаунсом 100 мс (`schedule_config_reload`). `favor_config::Watcher` не изменялся.
   - Добавлен unit-тест `state::tests::config_inotify_detects_atomic_rename_and_direct_writes`.

### Проверка

- `cargo test --offline -p favor-comp`: **66 passed, 0 failed** (57 unit-тестов библиотеки, 3 `favor-ctl`, 4 `input_focus_integration`, 2 `protocols_integration`).
- `cargo clippy --offline -p favor-comp --all-targets`: 0 предупреждений в `favor-comp` (только предустановленное предупреждение манифеста про `favor-wallpaper`).
- `cargo build --offline -p favor-comp`: успешная сборка без предупреждений в `favor-comp`.
- Новых зависимостей в `Cargo.toml` не добавлялось; изменения ограничены `crates/favor-comp/` и данным файлом задания.

## Замечание проверки 05
6. **Таймер 500 мс** в `state.rs` для слежения за `favor.toml`/`input.conf`/`shortcuts.conf`
   нарушает требование «в простое 0 пробуждений, таймеры не чаще 1 Гц». Замени на inotify:
   `libc::inotify_init1(IN_NONBLOCK|IN_CLOEXEC)` + `inotify_add_watch` на КАТАЛОГ `system/`
   (файлы заменяются атомарным rename), источник calloop `Generic` на этом fd; по событию —
   перечитать нужный файл (можно с задержкой-дебаунсом 100 мс одноразовым таймером).
   `favor_config::Watcher` оставь как есть (его используют приложения).
