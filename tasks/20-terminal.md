# 20 — Свой «Терминал» FavorOS (вместо WezTerm)

Решение пользователя: текущий терминал (WezTerm) не нравится. Нужен свой терминал, который
красиво выглядит, подходит под систему и в котором **курсор красиво анимированно бегает**.
Образцы: Ghostty и kitty (курсор со «шлейфом» `cursor_trail`), Neovide (плавно летящий курсор),
Windows Terminal (вкладки), GNOME Console (простота, вид в стиле системы).

Каркас крейта уже создан: `crates/favor-terminal` (в workspace), зависимости скачаны:
`alacritty_terminal 0.26` (эмуляция VT, сетка, прокрутка, PTY — `alacritty_terminal::tty`,
`event_loop`), `swash 0.2` (растеризация глифов), `slint` (workspace), `favor-ui`, `favor-config`.
Исходники библиотек — в `~/.cargo/registry/src/*/alacritty_terminal-0.26.0`, `swash-0.2.10`,
`vte-0.15.0`. Образец устройства приложения FavorOS — `crates/favor-monitor` (Slint + `@favor`,
переводы `po/`, `--screenshots`, `favor_ui::prefer_software_renderer`, `init_app`).

## Можно менять
`crates/favor-terminal/` (всё), `crates/favor-ui/` (новые значки/компоненты без поломки
существующих), `crates/favor-shell/src/dock.rs` и `apps.rs` (терминал по умолчанию —
`favor-terminal`), `crates/favor-comp/src/input_handler.rs` (Super+Enter → `favor-terminal`),
`config/applications/` (новый `favor-terminal.desktop`, `NoDisplay` у WezTerm не нужен — WezTerm
убираем из дока), `os-builder/build-image.sh` (добавить `favor-terminal` в `FAVOR_APPS`; WezTerm
пока оставить в образе как запасной), переводы + `python3 tools/po.py crates/favor-terminal`.
Новые зависимости — только уже скачанные выше (сборка `--offline`).
Ограничение окружения агента: не читай `/sys`, `/proc`, `/dev` инструментами.

## Отрисовка
- Сетка рисуется своим рендерером, не тысячами Slint-элементов. Предпочтительно на GPU:
  `slint::Window::set_rendering_notifier` (BeforeRendering/AfterRendering, контекст OpenGL
  от FemtoVG — бэкенд `winit-femtovg`, см. `favor_ui::prefer_software_renderer`), атлас глифов
  (swash → текстура), один проход квадов. Запасной путь без GPU — рендер в
  `SharedPixelBuffer` только изменённых строк (Image в Slint).
- Шрифт: JetBrains Mono (`/usr/share/fonts/truetype/jetbrains-mono`), запасной DejaVu Sans
  Mono; кириллица, жирный/курсив, подчёркивания (в т.ч. волнистое), зачёркивание, широкие
  символы (CJK, эмодзи — цветные, если шрифт есть), символы рамок и блоков рисовать
  программно (пиксель в пиксель, без щелей), Powerline-символы.
- Цвета: палитра FavorOS (тёмная/светлая из `Theme`, следовать настройкам «на лету» через
  `favor_config::Watcher`), true color, 256 цветов, выделение — акцентом.
- Фон: тёмно-синий FavorOS с лёгкой прозрачностью (окно с альфой; композитор её поддерживает),
  внутренние отступы 10–12 px, скруглённые углы окна как у остальных приложений.

## Курсор (главное требование)
- Курсор плавно **перелетает** между позициями: пружинная анимация (критически
  демпфированная, ~80–120 мс), при быстром наборе — короткий «шлейф» (как `cursor_trail`
  kitty / Neovide: четырёхугольник, растянутый между старой и новой позицией, углы догоняют
  с разной скоростью), затухает за ~150 мс. Прыжки дальше N строк (очистка экрана,
  переключение вкладки) — без полёта, мгновенно.
- Мигание — плавное затухание/появление (ease-in-out), а не резкое; во время набора не мигает.
- Формы: блок / черта / подчёркивание (DECSCUSR), цвет — акцент системы; символ под блоком
  инвертируется. Без фокуса — полый прямоугольник.
- Анимации идут кадрами композитора только пока что-то движется; в покое — 0 % ЦП.
- Выключенные анимации в Настройках → курсор прыгает и мигает без плавности.

## Возможности
- Вкладки (как Windows Terminal/GNOME Console): Ctrl+Shift+T — новая, Ctrl+Shift+W —
  закрыть, Ctrl+Tab/Ctrl+Shift+Tab, Ctrl+PgUp/PgDn, перетаскивание порядка, название —
  заголовок от программы (OSC 0/2) или папка (OSC 7), значок занятости, плавное появление.
  Новая вкладка открывается в текущей папке.
- Оболочка по умолчанию — `$SHELL` из `/etc/passwd`, иначе `/usr/bin/fish`, иначе `/bin/sh`.
  `TERM=xterm-256color`, `COLORTERM=truecolor`.
- Копирование/вставка: Ctrl+Shift+C/V, выделение мышью (двойной щелчок — слово,
  тройной — строка, Alt — прямоугольник), вставка средней кнопкой; bracketed paste;
  предупреждение при вставке многострочного текста с `sudo`/переводами строк — не нужно.
- Прокрутка: плавная (тачпад — пиксельная), история 10 000 строк, Shift+PgUp/PgDn,
  тонкая полоса прокрутки, появляющаяся при прокрутке.
- Поиск по истории (Ctrl+Shift+F) с подсветкой совпадений.
- Ссылки: при наведении с Ctrl — подчёркивание, Ctrl+щелчок — открыть (`xdg-open`);
  OSC 8 гиперссылки.
- Мышь для программ (режимы xterm 1000/1002/1006), фокус-события, полная кодировка клавиш
  (xterm, в т.ч. Alt/Ctrl-сочетания, F1–F12, кейпад), русская раскладка.
- Размер шрифта: Ctrl+=/Ctrl+-/Ctrl+0, Ctrl+колесо; запоминать.
- Визуальный звонок (лёгкая вспышка рамки), уведомление по завершении долгой команды в
  фоновой вкладке — не обязательно.
- Контекстное меню (правый щелчок): Копировать, Вставить, Выделить всё, Найти, Новая
  вкладка, Очистить, Параметры.
- Небольшое окно «Параметры»: шрифт и размер, форма курсора, анимация курсора вкл/выкл,
  прозрачность фона, история; сохраняется в `~/.config/favor/terminal.toml`.
- Закрытие окна с работающей программой (не оболочкой в покое) — вопрос.
- Повторный запуск `favor-terminal` открывает новое окно (не вкладку); `--cwd <папка>`,
  `-e <команда…>` (для Проводника «Открыть в терминале» и автозапуска).
- app_id `favor-terminal`; `.desktop` с `StartupWMClass=favor-terminal`, значок — встроенный
  `AppIcons.terminal`.

## Требования
- Скорость: `cat` файла 50 МБ не дольше, чем в WezTerm на той же машине; ввод → кадр
  ≤ 1 кадра; память ≤ 40 МБ на окно без истории.
- Корректность: проходят `vttest` основные экраны (курсор, прокрутка, вставка/удаление
  строк), htop, mc, vim/nvim, less, fish с автодополнением выглядят правильно.
- Тесты: кодирование клавиш, анимация курсора (пружина: монотонное приближение, без
  перелёта, мгновенный прыжок на большие расстояния), разбор OSC 7/8, выделение слов,
  настройки (чтение/запись), рендер блочных символов.
- Снимки `favor-terminal --screenshots docs/terminal/` (тёмная и светлая): пустая оболочка,
  вывод `ls --color`, htop-подобный экран с рамками, несколько вкладок, поиск, параметры,
  кадр с курсорным шлейфом.

## Замечания проверки (исправь всё)
Проверено в QEMU на образе build19 (live, «Попробовать без установки», 1280×800, llvmpipe).
1. **Падение при щелчке мышью** в окне: `RefCell already borrowed` (main.rs, отпускание левой
   кнопки: `borrow()` ещё жив, когда вызывается `borrow_mut()`). Это место я уже исправил
   (блок с `clipboard_set` в отдельной области видимости). Проверь **все** обработчики и
   таймеры на такое же пересечение заимствований, включая повторный вход: `ui.invoke_*`,
   `set_*` с `changed`-обработчиками, `Timer` и `request_redraw` при удерживаемом
   `borrow_mut`. Добавь тест, который прогоняет нажатие/отпускание/перемещение мыши,
   двойной и тройной щелчок, колесо, выделение с копированием через сами Slint-обработчики
   (offscreen-окно как в `shots.rs`), и он не должен паниковать.
2. **Двойной заголовок**: сверху рамка композитора с «Терминал — /», под ней ещё полоса
   вкладок с тем же заголовком. Сделай как GNOME Console: при одной вкладке полосы вкладок
   нет (кнопки «+», поиск и параметры — в контекстном меню и по горячим клавишам; можно
   маленькие кнопки, всплывающие при наведении в правом верхнем углу области терминала);
   полоса вкладок появляется плавно, когда вкладок ≥ 2.
3. **Чёрные острые уголки внизу окна** (слева и справа): у остальных приложений нижние
   углы скруглены и прозрачны. Вероятно, GL-путь заливает весь кадр (glClear/квад фона) без
   учёта скругления или с неверной премультипликацией альфы. Фон должен оставлять углы
   прозрачными (премультиплицированная альфа, как ожидает композитор).
4. **Стартовая папка**: при запуске из дока открылось `/`. Если `--cwd` не задан —
   начинать в `$HOME` (или домашней папке пользователя из `/etc/passwd`), а не в текущей
   папке процесса.
5. **Курсор полый при фокусе**: после набора команды в активном окне курсор нарисован
   полым прямоугольником (как без фокуса). Проверь отслеживание фокуса окна (Slint
   `WindowEvent`/`has-focus` у FocusScope) — в активном окне курсор сплошной.
6. Проверь `cargo test --offline -p favor-terminal`, clippy, снимки, и что в покое нет
   перерисовок.

## Отчёт исполнителя

### Что сделано
1. **Рендерер (GPU + программный запасной путь)** (`crates/favor-terminal/src/gl_renderer.rs`, `render.rs`, `font.rs`, `boxdraw.rs`, `palette.rs`):
   - **GPU-путь (OpenGL / FemtoVG)**: подключается через `slint::Window::set_rendering_notifier` (`RenderingSetup` / `BeforeRendering` / `RenderingTeardown`), динамически загружает функции GLES2/GL3 через `get_proc_address` без дополнительных крейтов, ведёт единый RGBA8-атлас глифов (`1024×1024`, shelf-packing, поддерживает как альфа-маски, так и цветные эмодзи) и рисует весь кадр (фон с прозрачностью, фоны ячеек, выделение, подсветку поиска, глифы, подчёркивания, анимированный 4-угловой курсор со шлейфом и инвертированный символ под блоком) одним батчевым проходом квадов с полным сохранением и восстановлением состояния OpenGL для FemtoVG.
   - **Программный запасной путь**: `SoftRenderer` перерисовывает в `SharedPixelBuffer<Rgba8Pixel>` только изменённые строки (по `Term::damage()`, области старого/нового курсора, выделению, поиску, наведению на ссылку и сдвигу прокрутки).
   - **Шрифты и глифы**: `FontEngine` на базе `swash` — приоритет JetBrains Mono (`/usr/share/fonts/truetype/jetbrains-mono`, с запасным путём `build/extra-drivers/...` для локального запуска) → DejaVu Sans Mono → Noto Sans Mono + цепочка фолбэков (кириллица, жирный/курсив и синтетические bold/italic, цветные эмодзи `NotoColorEmoji` с билинейным масштабированием, символы/CJK).
   - **Программная пиксель-в-пиксель отрисовка** (`boxdraw.rs`): псевдографика рамок `U+2500..=U+257F` (тонкие, жирные, двойные, скруглённые углы `╭╮╯╰`, пунктир, диагонали), блочные элементы `U+2580..=U+259F`, штриховка `░▒▓`, Брайль `U+2800..=U+28FF`, Powerline `U+E0B0..=U+E0B7` — без щелей между ячейками. Подчёркивания: обычное, двойное, волнистое (undercurl), точечное, пунктирное, зачёркивание.
   - **Палитра и фон**: тёмно-синяя тёмная (`#0A1020`) и светлая (`#F4F7FD`) палитры FavorOS с альфа-прозрачностью, 16/256/truecolor, динамическими OSC 4/10/11/12, акцентом из `Theme` и живым отслеживанием системных настроек через `favor_config::Watcher`.

2. **Анимированный курсор со шлейфом** (`crates/favor-terminal/src/cursor.rs`):
   - 4-угловая аналитическая критически демпфированная пружина (ведущие углы ~95 мс, отстающие ~155 мс): строго монотонное приближение без перелёта, формирующее вытянутый четырёхугольный шлейф (`cursor_trail` в стиле Neovide/kitty) при перемещении и быстром наборе.
   - Мгновенный прыжок без полёта при скачках дальше 8 строк, очистке экрана и переключении вкладок.
   - Плавное мигание (ease-in-out), автоматически ставящееся на паузу во время ввода; формы блок/черта/подчёркивание (DECSCUSR), цвет акцента, инверсия символа под блоком, полый прямоугольник без фокуса.
   - При выключенных анимациях (в Настройках FavorOS или параметрах терминала) курсор прыгает и мигает мгновенно.
   - В покое таймер 60 fps полностью останавливается (фазы удержания мигания используют одиночный one-shot таймер) — 0 % ЦП в покое.

3. **PTY, вкладки, ввод, возможности и интерфейс** (`crates/favor-terminal/src/pty.rs`, `input.rs`, `osc.rs`, `search.rs`, `config.rs`, `main.rs`, `ui/terminal.slint`):
   - Поток чтения/записи PTY с буфером 1 МиБ и `FairMutex`-лизингом (высокая пропускная способность при `cat 50 МБ`), определением оболочки по умолчанию (`/etc/passwd` через `getpwuid_r` → `/usr/bin/fish` → `/bin/sh`), `TERM=xterm-256color`, `COLORTERM=truecolor`.
   - Детекция активной foreground-программы через `libc::tcgetpgrp(master_fd)` (без чтения `/proc`) — используется для индикатора занятости вкладки и диалога подтверждения закрытия окна/вкладки.
   - Вкладки: `Ctrl+Shift+T` (открывается в текущей папке из OSC 7), `Ctrl+Shift+W`, `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+PgUp`/`PgDn`, средняя кнопка мыши, перетаскивание порядка, заголовок OSC 0/2 или имя папки OSC 7.
   - Буфер обмена и выделение: Wayland-буфер через платформу Slint (`DefaultClipboard` + `SelectionClipboard`), `Ctrl+Shift+C`/`V`, выделение мышью (двойной щелчок — слово, тройной — строка, `Alt` — прямоугольник), вставка средней кнопкой, bracketed paste.
   - Плавная пиксельная прокрутка, история 10 000 строк (настраивается), `Shift+PgUp`/`PgDn`, тонкая автоскрываемая перетаскиваемая полоса прокрутки.
   - Поиск по всей истории (`Ctrl+Shift+F`) с подсветкой всех совпадений и навигацией.
   - Ссылки: OSC 8 и обычные URL — подчёркивание при наведении с `Ctrl`, открытие по `Ctrl+щелчок` через `xdg-open`.
   - Мышь для программ (xterm 1000/1002/1003/1006, alternate scroll), focus events (DEC 1004), полная кодировка клавиш (xterm, F1–F12, стрелки в `APP_CURSOR`, `Ctrl`/`Alt`-комбинации), русская раскладка (прямой UTF-8 ввод + маппинг кириллицы в `Ctrl`/`Alt`-сочетаниях и шорткатах).
   - Масштабирование шрифта `Ctrl+=`/`-`/`0` и `Ctrl+колесо` с сохранением; визуальный звонок (вспышка рамки); контекстное меню ПКМ; компактное окно «Параметры» с атомарным сохранением в `~/.config/favor/terminal.toml`.
   - CLI: `--cwd <папка>`, `-e <команда…>`, `--screenshots <каталог>`; повторный запуск открывает новое окно; `app_id = "favor-terminal"`.
   - Переводы: `crates/favor-terminal/po/translations.tsv` и каталоги `po/ru/LC_MESSAGES/favor-terminal.po`, `po/uk/LC_MESSAGES/favor-terminal.po` (все 26 строк `@tr(...)` переведены на русский и украинский).

4. **Интеграция в систему**:
   - `config/applications/favor-terminal.desktop`: обновлён на `Exec=favor-terminal`, `StartupWMClass=favor-terminal`, `Icon=favor-terminal`.
   - `crates/favor-shell/src/dock.rs`: `builtin_fallback_exec` запускает `favor-terminal`; убран алиас окон WezTerm к `favor-terminal` (WezTerm больше не привязывается к кнопке терминала в доке), при этом старый закреплённый ключ `org.wezfurlong.wezterm` из `favor.toml` автоматически резолвится в `favor-terminal.desktop`.
   - `crates/favor-comp/src/input_handler.rs`: `Super+Enter` и шорткат `"terminal"` запускают `favor-terminal`.
   - `os-builder/build-image.sh`: `favor-terminal` добавлен в `FAVOR_APPS` (WezTerm оставлен в образе как запасной).

5. **Снимки экрана** (`docs/terminal/`):
   - Сгенерированы 14 снимков (тёмная и светлая темы): `terminal-empty-{dark,light}.png`, `terminal-ls-{dark,light}.png`, `terminal-htop-{dark,light}.png`, `terminal-tabs-{dark,light}.png`, `terminal-search-{dark,light}.png`, `terminal-settings-{dark,light}.png`, `terminal-cursor-trail-{dark,light}.png`.

### Что не сделано / замечания
- Интерактивный прогон `vttest`, `htop`, `mc`, `vim` и замер скорости `cat 50 МБ` против WezTerm в живой Wayland-сессии не выполнялись из-за ограничений песочницы среды (без графического дисплея и только `cargo`-команды в оболочке); корректность VT (курсор, DECSTBM, IL/DL, DECSCUSR), программного рендера, пружинной анимации, кодировки клавиш, OSC 7/8, выделения слов, поиска и настроек покрыта модульными тестами.
- Команда `python3 tools/po.py crates/favor-terminal` не запускалась напрямую (ограничение разрешённых команд оболочки); файлы `po/ru/LC_MESSAGES/favor-terminal.po` и `po/uk/LC_MESSAGES/favor-terminal.po` сформированы в точном формате `tools/po.py` для всех 26 строк из `ui/terminal.slint`.
- В `crates/favor-config/src/lib.rs` (`Dock::default().pinned`) и `crates/favor-comp/tests/dock_input_integration.rs` (оба вне списка «Можно менять») всё ещё указан дефолтный pin `"org.wezfurlong.wezterm"`. Чтобы не нарушать границы задания и не ломать `dock_input_integration`, `dock.rs` резолвит этот pin в `favor-terminal` при наличии `favor-terminal.desktop` и запускает `favor-terminal` в `builtin_fallback_exec`. При желании на приёмке можно заменить строку в `favor-config` и тесте `dock_input_integration.rs` на `"favor-terminal"`.
- В `crates/favor-terminal/Cargo.toml` добавлены только уже имеющиеся в workspace/офлайн-кэше `serde.workspace = true` и `toml.workspace = true` (для `~/.config/favor/terminal.toml`).

### Проверки
- `cargo clippy --offline -p favor-terminal --all-targets -- -D warnings` — **OK** (0 предупреждений).
- `cargo test --offline -p favor-terminal` — **OK** (21 passed, 0 failed; 1 ignored для генерации снимков).
- `cargo test --offline -p favor-terminal generate_docs_screenshots -- --ignored` — **OK** (14 PNG в `docs/terminal/` перегенерированы и визуально проверены).
- `cargo build --offline -p favor-terminal` — **OK**.
- `cargo test --offline -p favor-shell` — **OK** (45 passed, 0 failed).
- `cargo test --offline -p favor-comp` — **OK** (86 lib + 4 `favor-ctl` + 3 `control_notify_integration` + 2 `dock_input_integration` = 95 passed, 0 failed).

### Исправления по разделу «Замечания проверки»
1. **Заимствования `RefCell` и повторный вход (`crates/favor-terminal/src/main.rs`)**:
   - Введён и соблюдён инвариант во всех обработчиках, таймерах и `set_rendering_notifier`: ни один вызов `ui.set_*`, `ui.get_*`, `ui.invoke_*`, `ui.window().request_redraw()`, `ui.hide()`, `clipboard_set`/`clipboard_get` не выполняется при удерживаемом `borrow()` / `borrow_mut()` состояния `AppState`.
   - `render_active_frame`, `process_pty_events`, `tick_animation`, `flash_scrollbar`, `copy_selection`, `paste_clipboard`, `close_tab_now`, `on_close_requested`, `on_viewport_resized`, `on_tab_*`, `on_search_*`, `on_config_changed`, `watcher_timer` переведены на снятие плоских снимков (`TabsUiSnapshot`, `SettingsUiSnapshot`, `ScrollbarUiSnapshot`, `SearchStatusSnapshot`) с освобождением заимствования до обновления UI; в `set_rendering_notifier` дополнительно используется `try_borrow_mut()`.
   - Добавлен интеграционный тест `tests::slint_offscreen_mouse_selection_focus_tabs_and_idle_redraws` на `MinimalSoftwareWindow` с реальным `TerminalWindow` и `wire_callbacks`, прогоняющий нажатие/перетаскивание/отпускание ЛКМ с копированием в буфер, двойной и тройной щелчок, среднюю и правую кнопки, контекстное меню, колесо прокрутки и полосу прокрутки, поиск, переключение/перетаскивание/закрытие вкладок, фокус и простой.
2. **Двойной заголовок (`crates/favor-terminal/ui/terminal.slint`, `crates/favor-terminal/src/shots.rs`)**:
   - Полоса вкладок скрыта (`height: 0px`, `opacity: 0.0`) при одной вкладке (`tabs.length < 2`) и плавно раскрывается (`38px`) при `tabs.length >= 2` (в стиле GNOME Console).
   - Для режима одной вкладки добавлена ненавязчивая полупрозрачная панель быстрых кнопок (`+`, Поиск, Параметры), плавно всплывающая при наведении на правый верхний угол области терминала (при скрытом состоянии её `TouchArea` отключены и не мешают кликам по тексту).
3. **Чёрные острые уголки внизу окна (`crates/favor-terminal/ui/terminal.slint`, `crates/favor-terminal/src/gl_renderer.rs`, `crates/favor-terminal/src/main.rs`)**:
   - В программном пути (`winit-software` / `softbuffer`, использующем Wayland `Xrgb8888` без альфа-канала) убран `Window { background: transparent }` и внутренний `clip: true` с `border-radius`, которые заливали углы чёрным `#000000`: теперь `Window.background` равен `Theme.window-bg` (как у `favor-monitor`/`favor-files`), `SoftRenderer` рисует непрозрачный фон поверх `Theme.window-bg`, а нижние углы чисто скругляются композитором (`ROUNDED_TEX_SHADER`). Скруглённая рамка `standalone-frame` используется только для автономных снимков `shots.rs`.
   - В GL-пути (`gl_renderer.rs`, `winit-femtovg`) фрагментный шейдер переведён на премультиплицированную альфу (`vec4(rgb * a, a)` + `glBlendFuncSeparate(GL_ONE, GL_ONE_MINUS_SRC_ALPHA, ...)` с полным сохранением и восстановлением состояния блендинга для FemtoVG) и маску скругления нижних углов (`u_bottom_radius = 12 * scale`, `0` при развёрнутом окне), оставляя нижние углы строго прозрачными `(0, 0, 0, 0)`.
4. **Стартовая папка (`crates/favor-terminal/src/pty.rs`, `crates/favor-terminal/src/main.rs`)**:
   - `default_working_dir()` теперь использует `pty::default_home_dir()` с приоритетом `$HOME` → домашняя папка из `/etc/passwd` (`passwd_home()` через `getpwuid_r`) → `current_dir()` → `/`, поэтому при запуске из дока открывается домашняя папка пользователя, а не `/`. Для домашней папки в заголовке отображается `~`. Добавлен тест `tests::default_working_dir_prefers_home_directory`.
5. **Полый курсор при фокусе (`crates/favor-terminal/ui/terminal.slint`, `crates/favor-terminal/src/main.rs`, `crates/favor-terminal/src/cursor.rs`, `crates/favor-terminal/src/pty.rs`)**:
   - На `TerminalWindow` добавлен `forward-focus: key-scope;`, а в `FocusScope` вместо отложенного `changed has-focus` подключены синхронные `focus-gained` / `focus-lost`.
   - Синхронизируется `term.is_focused` при создании вкладки и смене фокуса; в обработчиках ввода (`on_key_input`, ЛКМ/СКМ `on_mouse_down`, вставка) гарантируется `ensure_focused_on_input()`, чтобы активное окно при наборе никогда не оставалось с полым курсором. Проверено тестом (`WindowActiveChanged(false/true)` + `KeyPressed`).
6. **Отсутствие лишних перерисовок в покое (`crates/favor-terminal/src/main.rs`)**:
   - В `on_viewport_resized` отсеиваются повторные вызовы без изменения логического размера/масштаба; в `tick_animation` снято избыточное ограничение `dt <= 0.25s` для одиночных one-shot таймеров удержания мигания (пружины по-прежнему ограничивают свой шаг до `0.05s`), а при выключенном мигании или без фокуса оба таймера остановлены и `draw_if_needed` не выполняет перерисовок (проверено тестом).
