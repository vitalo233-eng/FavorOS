# 49 — Quick settings: expandable Wi-Fi and Bluetooth lists

## Что сделать
В панели быстрых настроек (`crates/favor-shell/ui/control.slint`, `crates/favor-shell/src/control.rs`)
у плиток **Wi-Fi** и **Bluetooth** справа — кнопка-стрелка «›» (отдельная зона плитки; клик по
остальной части плитки — как сейчас, вкл/выкл). Нажатие на стрелку раскрывает под плиткой
список (как в GNOME, но с красивыми эффектами):
- панель плавно увеличивается по высоте (пружина), остальные строки съезжают вниз;
  стрелка поворачивается на 90°; содержимое списка проявляется с лёгким сдвигом;
- **Wi-Fi**: доступные сети (иконка уровня сигнала, замок для защищённых, отметка у текущей),
  клик — подключиться (для защищённой без сохранённого пароля — поле пароля прямо в списке),
  внизу «Настройки Wi-Fi…» (открывает Настройки → Сеть). Индикатор сканирования.
- **Bluetooth**: сопряжённые устройства (иконка типа, «подключено»/заряд, если известен),
  клик — подключить/отключить; внизу «Настройки Bluetooth…».
- Одновременно раскрыт только один список; повторный клик/Esc — свернуть.
- Данные: посмотри, как Настройки получают сети и устройства (`crates/favor-sys`, `net`/`bluetooth`
  модули, `favor-settings/src/net.rs`), и как композитор передаёт статус в панель
  (`SystemStatus`, `sys_worker`/`SysCommand` в `crates/favor-comp/src/builtin_shell.rs`/`sys_monitor.rs`).
  Сканирование/подключение — в фоновом потоке, не на потоке композитора.
- Высота панели меняется через механизм задачи 46 (`sync_content_size` + повторный
  `render_layer_backing(..., resized = true)` в `prepare_render`) — НЕ пересоздавать GL-текстуру
  внутри `render_gl_if_needed`.
- Все строки через `@tr`/`tr!`.

## Можно менять
`crates/favor-shell/*`, `crates/favor-comp/src/builtin_shell.rs` и `sys_monitor.rs` (только панель,
статус Wi-Fi/BT и команды подключения), `crates/favor-sys/*` при необходимости.

## Проверка
- `cargo build --offline -p favor-comp -p favor-shell`, `cargo test --offline -p favor-shell`.
- Снимки панели с раскрытыми списками (если у `favor-shell` есть режим снимков — добавь сцены).
- `--workspace` НЕ запускать.

## Отчёт исполнителя

### Что сделано
- **Плитки Wi-Fi и Bluetooth с раздельной зоной раскрытия (`crates/favor-shell/ui/control.slint`, `ui/common.slint`, `ui/shell.slint`)**:
  - В `QuickTile` добавлена правая кнопка-стрелка «›» с тонким вертикальным разделителем и отдельной зоной клика (`more()`), а левая часть плитки по-прежнему переключает Wi-Fi / Bluetooth (`toggled()`).
  - При раскрытии стрелка плавно поворачивается на 90° (с пружинной кривой и переходом `chevron-right` → `chevron-down` на 45°, чтобы поворот выглядел чётко и в GPU-, и в программном рендерере), а под рядом плиток плавно раскрывается карточка списка (пружинная высота `drawer-t`, лёгкий вертикальный сдвиг и плавное появление, с уважением `Theme.animations`).
  - **Список Wi-Fi**: заголовок «Доступные сети» с индикатором сканирования (`Spinner` + «Поиск…») или кнопкой обновления, прокручиваемый список сетей с иконкой уровня сигнала (`wifi-1`/`wifi-2`/`wifi`), замком для защищённых сетей, спиннером при подключении и галочкой у текущей сети. Клик по открытой или сохранённой сети сразу запускает подключение; клик по защищённой несохранённой сети раскрывает встроенное поле ввода пароля (`WifiPasswordBox` с переключением видимости пароля, Enter/«Подключить», «Отмена»). Внизу — «Настройки Wi-Fi…».
  - **Список Bluetooth**: заголовок «Мои устройства» с индикатором/обновлением, список сопряжённых устройств с иконкой типа устройства (наушники/аудио, мышь, клавиатура, геймпад, общее Bluetooth), статусом «Подключено» и уровнем заряда при наличии, спиннером при переключении; клик подключает или отключает устройство. Внизу — «Настройки Bluetooth…».
  - Взаимное исключение: одновременно раскрыт не более одного списка; повторный клик по стрелке или нажатие `Esc` сворачивают раскрытый список (при активном вводе пароля первый `Esc` закрывает поле пароля, второй — сворачивает список, третий — закрывает панель).
  - Все строки выведены через `@tr(...)`, добавлены переводы в `i18n/ru.tsv`, `i18n/uk.tsv` и `crates/favor-shell/po/{ru,uk}/LC_MESSAGES/favor-shell.po` (проверено тестом `translations_match_slint_ui`).
- **Модель и управление (`crates/favor-shell/src/control.rs`)**:
  - Добавлены `WifiNetworkStatus`, `BtDeviceStatus`, поля в `SystemStatus`, синхронизация в `ShellState`, новые варианты `ControlAction` (`WifiDrawerOpened`, `WifiRescan`, `WifiConnect`, `OpenWifiSettings`, `BtDrawerOpened`, `BtRescan`, `ToggleBtDevice`, `OpenBtSettings`, `PasswordInputActive`), методы `expanded_drawer`, `set_expanded_drawer`, `is_password_input_active`, `collapse_on_escape`, `on_key`.
  - Динамическая высота панели продолжает работать через механизм задачи 46 (`sync_content_size` + повторный `render_layer_backing(..., resized = true)` в `prepare_render`), без пересоздания GL-текстуры внутри `render_gl_if_needed`.
- **Фоновые данные и подключение (`crates/favor-sys/src/wireless.rs`, `crates/favor-comp/src/sys_monitor.rs`, `crates/favor-comp/src/builtin_shell.rs`)**:
  - В `favor-sys::wireless` добавлены `signal_pct_to_bars`, `scan_wifi_only`, `saved_wifi_ssids` (с проверкой сохранённых профилей `wpa_supplicant` и `nmcli`), `probe_paired_bluetooth_devices` и юнит-тесты парсера.
  - В `sys_monitor.rs` добавлены команды `ScanWifi`, `ConnectWifi`, `RefreshBtDevices`, `ToggleBtDevice` с выполнением в отдельных фоновых потоках (`favor-wifi-scan`, `favor-wifi-connect`, `favor-bt-list`, `favor-bt-toggle`) и атомарными флагами занятости, чтобы не блокировать ни поток композитора, ни опрос статуса.
  - В `builtin_shell.rs` подключена обработка всех новых `ControlAction`, открытие `favor-settings --page network` и `favor-settings --page bluetooth`, захват/возврат клавиатурного фокуса на панели во время ввода пароля Wi-Fi, передача клавиш в `ControlCenterLayer::on_key` и сворачивание раскрытого списка по `Esc` в `close_control_center`.
- **Сцены снимков и визуальная проверка (`crates/favor-shell/src/bin/favor-shell-preview.rs`)**:
  - Добавлен режим `--quick-settings` (`render_quick_settings_previews`) и тест `generate_quick_settings_drawer_previews`, генерирующий 6 снимков (тёмная и светлая тема): раскрытый Wi-Fi, раскрытый Wi-Fi с полем пароля, раскрытый Bluetooth.
  - После первичного визуального осмотра снимков исправлены три детали: чёткий поворот стрелки на 90° в программном и GPU-рендерере, увеличение лимита высоты списка Wi-Fi при открытом поле пароля (чтобы нижняя строка сети не обрезалась наполовину) + мягкий fade при прокрутке, а также контраст акцентного текста и иконок в светлой теме.

### Изменённые файлы
- `crates/favor-sys/src/wireless.rs`
- `crates/favor-shell/ui/common.slint`
- `crates/favor-shell/ui/control.slint`
- `crates/favor-shell/ui/shell.slint`
- `crates/favor-shell/src/control.rs`
- `crates/favor-shell/src/bin/favor-shell-preview.rs`
- `crates/favor-shell/po/ru/LC_MESSAGES/favor-shell.po`
- `crates/favor-shell/po/uk/LC_MESSAGES/favor-shell.po`
- `i18n/ru.tsv`
- `i18n/uk.tsv`
- `crates/favor-comp/src/sys_monitor.rs`
- `crates/favor-comp/src/builtin_shell.rs`
- `tasks/49-quick-settings-wifi-bt-lists.md`

### Проверка
- `cargo build --offline -p favor-comp -p favor-shell` — успешно, 0 предупреждений.
- `cargo test --offline -p favor-shell` — 87 тестов пройдено (включая новый `control_center_wifi_and_bt_drawers_expand_exclusively_and_handle_password_and_escape` и `translations_match_slint_ui`).
- `cargo test --offline -p favor-sys wireless` — 3 теста пройдено.
- `cargo test --offline -p favor-shell --bin favor-shell-preview generate_quick_settings_drawer_previews -- --ignored` — сгенерированы и визуально проверены все 6 снимков в тёмной и светлой темах.
- Примечание по переводам: `i18n/ru.tsv`, `i18n/uk.tsv` и `po/{ru,uk}` обновлены напрямую; для остальных локалей (при необходимости) на сборочном ПК можно прогнать `python3 tools/po.py crates/favor-shell`.
