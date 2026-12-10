# 56 — Custom keyboard shortcut for switching layouts

## Как сейчас
Настройки → Клавиатура → раскладки: нельзя задать своё сочетание клавиш для переключения
раскладки (только предустановленные варианты, если есть).

## Что сделать
- В разделе раскладок: выбор сочетания — готовые варианты (Alt+Shift, Ctrl+Shift, Super+Space,
  Caps Lock, Ctrl+Space, Shift+Shift / Alt+Alt не нужны) **и** «Своё…»: запись сочетания нажатием
  (как запись горячих клавиш в разделе «Сочетания клавиш», если такой механизм уже есть —
  переиспользуй). Сочетание только из модификаторов (Alt+Shift) тоже допустимо и должно
  срабатывать при отпускании, как в Windows (не мешая Alt+Shift+Tab и т. п.).
- Хранение в `favor-config` (рядом с раскладками), применение в композиторе
  (`crates/favor-comp/src/input_handler.rs`: переключение раскладки, проверка конфликтов с
  системными сочетаниями — предупредить в UI).
- Без перезапуска сеанса: изменение подхватывается сразу.

## Можно менять
`crates/favor-config/*`, `crates/favor-settings/*`, `crates/favor-comp/src/input_handler.rs`
(только переключение раскладки).

## Проверка
- `cargo build --offline -p favor-comp -p favor-settings`, `cargo test --offline -p favor-config -p favor-comp --lib`
  (тест: распознавание сочетания-модификаторов при отпускании, не срабатывает при Alt+Shift+Tab).
- `--workspace` НЕ запускать. Строки через `@tr`.

## Отчёт исполнителя

### Что сделано
- **`crates/favor-config`**:
  - Добавлен модуль `crates/favor-config/src/layout_shortcut.rs` с типом `LayoutSwitchShortcut`, разбором, валидацией и форматированием сочетаний (`PRESET_LAYOUT_SWITCHES`: `Alt+Shift`, `Ctrl+Shift`, `Super+Space`, `CapsLock`, `Ctrl+Space`; произвольные сочетания только из ≥2 модификаторов вроде `Ctrl+Alt` / `Super+Shift`, сочетания с клавишей вроде `Ctrl+Alt+L` и одиночные спецклавиши вроде `CapsLock`, `F1`–`F12`, `Print`, `Menu`). Запрещены небезопасные для набора одиночные буквы/цифры, `Shift+<буква>` и одиночные модификаторы.
  - В `favor_config::Keyboard` (`crates/favor-config/src/lib.rs`) добавлено поле `layout_switch_shortcut: String` (по умолчанию `"Alt+Shift"`, обратная совместимость со старым `favor.toml` сохранена через `#[serde(default)]`).
- **`crates/favor-comp/src/input_handler.rs`** (только переключение раскладки):
  - Реализован `LayoutSwitchTracker` для сочетаний только из модификаторов: срабатывает при отпускании клавиши (как в Windows, включая повторное нажатие второго модификатора при удержанном первом), не срабатывает при нажатии посторонней клавиши (`Alt+Shift+Tab`, `Alt+Tab` → `Shift`), лишнего модификатора (`Ctrl+Alt+Shift`), клика мышью или если раскладку уже переключил XKB.
  - Поддержано чтение `self.wm.settings.keyboard.layout_switch_shortcut` (обновляется на лету через существующий `ConfigInotifyWatcher` без перезапуска сеанса) с fallback на `shortcuts.conf` (`layout_next`) при пустом поле и `input.conf switch = custom`, а также переключение раскладки на встроенном экране блокировки и перехват `CapsLock` без переключения регистра, если `input.conf` не использует `switch = caps`.
  - Приоритет системных сочетаний сохранён (конфликтующее сочетание раскладки не перехватывает `Super+L`, `Alt+Tab` и др.).
- **`crates/favor-settings`**:
  - В `crates/favor-settings/ui/settings.slint` (`KeyboardPage → Переключение раскладок`) оставлены 5 готовых вариантов (`Alt+Shift`, `Ctrl+Shift`, `Super+Space`, `Caps Lock`, `Ctrl+Space`) и «Своё сочетание» (`@tr("Your own combination")`), без `Shift+Shift` / `Alt+Alt`.
  - Переиспользован общий `FocusScope` (`capture`) с добавлением `key-released` для записи как обычных, так и чисто модификаторных сочетаний (`Alt+Shift`, `Ctrl+Alt` и др.) с живым предпросмотром зажатых модификаторов, пульсирующим индикатором записи (учитывает `Theme.animations`, без перерисовок в покое), кнопкой очистки и улучшенным контрастом в тёмной и светлой темах.
  - В `crates/favor-settings/src/keyboard.rs` реализовано сохранение выбранного сочетания в `favor.toml` (`keyboard.layout_switch_shortcut`) с синхронизацией `input.conf` (`switch = "caps"` для `Caps Lock`, иначе `"custom"`, чтобы XKB не мешал `Alt+Shift+Tab`) и очисткой устаревшего `layout_next` в `shortcuts.conf`.
  - Добавлена проверка конфликтов выбранного сочетания с системными сочетаниями (`shortcuts.conf`, `screenshot.record_shortcut`, встроенные `Alt+Shift+Tab`, `Alt+Print`, `Shift+Print`, `Ctrl+Alt+Backspace`, `Super+Q`, `Super+Enter`) с выводом локализованного предупреждения в UI (без ложных срабатываний на модификаторные сочетания вроде `Alt+Shift`).
  - Проверены отрендеренные снимки страницы «Клавиатура» в тёмной и светлой темах (пресет, запись с живым предпросмотром, предупреждение о конфликте), скорректирован контраст текста записи в светлой теме.

### Что не сделано
- Всё из задания выполнено. Файлы `i18n/*.tsv` не изменялись (не входят в «Можно менять»): все статические строки в `settings.slint` используют существующие `@tr(...)` из каталога переводов (тест `translations_match_slint_ui` проходит), динамический текст предупреждения о конфликте локализован через `favor_config::tr!` / `favor_config::i18n::pick` и обновляется в `relabel`.

### Проверки
- `cargo build --offline -p favor-comp -p favor-settings` — успешно, без предупреждений.
- `cargo test --offline -p favor-config -p favor-comp --lib` — успешно (`favor-config`: 28 passed; `favor-comp`: 152 passed, включая тесты срабатывания модификаторного сочетания при отпускании и игнорирования `Alt+Shift+Tab`).
- `cargo test --offline -p favor-settings` — успешно (26 passed, 1 ignored; включая тесты записи сочетаний, определения конфликтов и `translations_match_slint_ui`).

### Вопросы
- Нет.
