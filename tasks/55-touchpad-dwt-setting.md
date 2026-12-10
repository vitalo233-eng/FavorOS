# 55 — Touchpad stays on while typing (setting)

## Как сейчас
При вводе с клавиатуры тачпад отключается (libinput disable-while-typing включён), а
пользователю это мешает (игры, работа с мышью и клавиатурой одновременно).

## Что сделать
- `favor-config` (раздел ввода/тачпада): `touchpad_disable_while_typing: bool`, **по умолчанию false**.
- Композитор применяет к устройствам libinput `config_dwt_set_enabled(...)` при подключении
  устройства и при изменении настройки (найди, где применяются настройки тачпада: tap-to-click,
  natural scroll — `crates/favor-comp/src/input_devices.rs`).
- Настройки → «Мышь и тачпад»: переключатель `@tr("Disable touchpad while typing")` с
  пояснением, показывается только если тачпад есть.

## Можно менять
`crates/favor-config/src/lib.rs`, `crates/favor-comp/src/input_devices.rs`, `crates/favor-settings/*`.

## Проверка
- `cargo build --offline -p favor-comp -p favor-settings`, `cargo test --offline -p favor-config`.
- `--workspace` НЕ запускать.

## Отчёт исполнителя

### Что сделано
- **`crates/favor-config/src/lib.rs`**:
  - В структуре `Pointer` поле `disable_while_typing: bool` уже существовало (в одном стиле с `tap_to_click`, `two_finger_scroll`, `click_method`) и было связано с `favor-comp` и `favor-settings`, но имело значение по умолчанию `true`. Изменено значение по умолчанию в `Default for Pointer` на **`false`**.
  - Добавлен `#[serde(alias = "touchpad_disable_while_typing")]` на `Pointer::disable_while_typing`, чтобы при десериализации TOML принимались оба ключа без поломки существующего API и конфигураций.
  - Обновлён существующий тест `display_pointer_keyboard_roundtrip_and_legacy_toml` и добавлен отдельный тест `touchpad_disable_while_typing_default_false_and_roundtrip` (значение по умолчанию `false`, загрузка старого TOML без ключа, roundtrip `true`, алиас `touchpad_disable_while_typing`).
- **`crates/favor-comp/src/input_devices.rs`**:
  - Применение `device.config_dwt_set_enabled(cfg.disable_while_typing)` при `device.config_dwt_is_available()` вынесено из ветки `if is_touchpad`, чтобы настройка DWT гарантированно применялась ко всем libinput-устройствам указателя с поддержкой DWT (и при подключении устройства в `DeviceAdded`, и при обновлении `favor.toml` через `apply_pointer_config`), даже если устройство не сообщает `tap_finger_count > 0` и `Gesture`.
  - В отладочный лог `configure_input_device` добавлено поле `dwt = cfg.disable_while_typing`.
- **`crates/favor-settings/ui/settings.slint` и `crates/favor-settings/src/main.rs`**:
  - В `PointerPage` и `SettingsWindow` добавлено свойство `has-touchpad: bool`. Вкладка «Тачпад» (`Segmented` и `PreferencesGroup` с тачпадом, включая переключатель DWT) теперь отображается **только при наличии тачпада**; при отсутствии тачпада показываются только разделы «Мышь» и «Указатель».
  - Улучшено определение тачпада по `/proc/bus/input/devices` (`detect_touchpad_in_proc`): кроме проверки имени (`touchpad` / `trackpad`), проверяются биты evdev (`EV_KEY` + `EV_ABS` + `ABS_X`/`ABS_Y` + `BTN_TOOL_FINGER` без `BTN_TOOL_PEN` и `INPUT_PROP_DIRECT`), чтобы корректно определялись безымянные I2C-HID тачпады и отсеивались мыши, планшеты QEMU, сенсорные экраны и стилусы. Добавлен юнит-тест `touchpad_detection_handles_mice_tablets_touchscreens_and_touchpads`.
  - В `shots::render_all` выставлены `has_touchpad(true)` и `pointer_tab(1)` для воспроизводимого рендера страницы тачпада на сборочных машинах без тачпада.
  - Переключатель `@tr("Disable while typing")` с пояснением `@tr("Ignore accidental touches while typing on the keyboard")` в группе `Touchpad` оставлен с существующими ключами локализации: они уже переведены на все 43 языка в `i18n/*.tsv` и `crates/favor-settings/po/`, тогда как изменение `i18n/` и запуск `python3 tools/po.py` выходят за рамки разрешённых файлов и команд.

### Что не сделано
- Не менялись файлы `i18n/*.tsv` и `.po` (использованы уже существующие переведённые строки `@tr("Disable while typing")` / `@tr("Ignore accidental touches while typing on the keyboard")`).
- Не снимались скриншоты через `favor-settings --screenshots` (в оболочке разрешены только `cargo build/check/test/clippy`, `ls`, `cat`, `head`, `tail`, `wc`, `diff`, а каталог `docs/` не входит в список разрешённых для изменений).

### Прошедшие проверки
- `cargo test --offline -p favor-config` — OK (30 unit-тестов + 1 doc-тест, 0 предупреждений).
- `cargo build --offline -p favor-comp -p favor-settings` — OK (0 предупреждений).
- `cargo test --offline -p favor-settings touchpad_detection` — OK (1/1 passed).
- `cargo clippy --offline -p favor-config` — OK (0 предупреждений в `crates/favor-config/src/lib.rs`).

### Вопросы
- Если принципиально переименовать само Rust-поле `Pointer::disable_while_typing` в `touchpad_disable_while_typing` или заменить текст метки на `@tr("Disable touchpad while typing")` с обновлением `i18n/*.tsv` и пересборкой `.po`, сообщите в замечаниях проверки — доработаю.
