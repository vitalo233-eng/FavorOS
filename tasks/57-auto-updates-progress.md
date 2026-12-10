# 57 — Automatic updates: hourly check, auto-install, real progress

## Как сейчас
- Обновление проверяется только кнопкой в «Настройки → Обновления»
  (`crates/favor-settings/src/updates.rs`, UI в `crates/favor-settings/ui/settings.slint`).
- Скачивание — один блокирующий вызов `favor_sys::updater::download_and_stage_update`
  (`crates/favor-sys/src/updater.rs`, curl в подпроцессе): во время загрузки ~2 ГБ крутится
  только индикатор, пользователь не видит ни процентов, ни что происходит.
- Установка = образ `favor-rootfs.sqsh.pending` в `<sysroot>/system/`, применяется `favor-init` при
  следующей загрузке (атомарно, с откатом). Это не меняем.

## Что сделать

### 1. Прогресс в `favor-sys` (updater.rs)
- Новая функция `download_and_stage_update_with_progress(sysroot, release, on_progress)`, где
  `on_progress: impl FnMut(&UpdateProgress)`; старая `download_and_stage_update` остаётся
  обёрткой (используется в `favor-exec`).
- `UpdateProgress { phase, done_bytes, total_bytes, bytes_per_sec, eta_secs, version }`,
  `phase`: `Checking`, `Downloading`, `Verifying` (SHA-256 — тоже с процентами по прочитанным
  байтам), `Preparing` (атомарная запись .pending), `Ready` (подготовлено, ждёт перезагрузки),
  `Failed(String)`.
- Размер для процентов — из `ReleaseAsset.size`; текущий — по размеру файла, который пишет curl
  (опрос раз в ~250 мс) или по выводу curl. Скорость — скользящее среднее за 3–5 с.
- Общее состояние для всех процессов: `/run/favor-update/status.json` (фаза, байты, скорость,
  версия, текст ошибки, время) пишется атомарно (временный файл + rename) не чаще 4 раз в
  секунду. Блокировка `/run/favor-update/lock` (flock), чтобы две загрузки не шли одновременно:
  второй участник просто показывает чужой прогресс.
- Докачка после обрыва (curl `-C -` в файл `.part`), ограничение повторов; при нехватке места на
  диске — понятная ошибка до начала загрузки (размер образа + запас).

### 2. Фоновая служба обновлений
- Проверка раз в час (и через ~2 мин после входа в сеанс), без окон и без нагрузки на UI-поток.
  Размести там, где удобнее и надёжнее (например, модуль `auto_update.rs` в `favor-comp` с
  фоновым потоком, по аналогии с другими фоновыми потоками композитора) — главное, чтобы
  работало от root, переживало смену пользователя и не блокировало композитор.
- Настройки в `favor-config` (новая секция `updates`): `auto_check: bool` (по умолчанию true),
  `auto_install: bool` (по умолчанию true), `last_check` (время последней проверки).
- Если `auto_install` включено и есть новая версия: служба сама скачивает и готовит
  обновление (с прогрессом в status.json). Не начинать при заряде батареи < 20 % без зарядки;
  не начинать повторно уже подготовленную версию.
- Уведомления (существующие баннеры/центр уведомлений оболочки): «Доступно обновление X»
  (если автоустановка выключена) и «Обновление X готово — перезагрузите компьютер» с действием
  «Перезагрузить». Не спамить: одно уведомление на версию.

### 3. Настройки → Обновления
- Переключатели `@tr("Check for updates automatically")` (пояснение: раз в час) и
  `@tr("Install updates automatically")` (пояснение: скачивается и готовится в фоне,
  применяется при перезагрузке).
- Во время загрузки — **прогресс-бар** с процентами и строкой текста:
  «Скачивание системы: 812 МБ из 1,9 ГБ · 12,4 МБ/с · осталось ~1 мин», затем «Проверка
  целостности… 64 %», «Подготовка обновления…», «Готово — перезагрузите компьютер». Прогресс
  показывается и когда качает фоновая служба (страница читает status.json, ~2 раза в секунду,
  только пока страница открыта).
- Кнопки «Проверить сейчас» и «Скачать и установить» идут через ту же функцию с прогрессом.
  Время последней проверки под заголовком.
- Красиво: плавный прогресс-бар в стиле FavorOS, анимации по `Theme.animations`, тёмная и
  светлая темы.

## Можно менять
`crates/favor-sys/src/updater.rs`, `crates/favor-config/src/lib.rs`, `crates/favor-settings/*`,
`crates/favor-comp/src/` (новый модуль + подключение и уведомления), `crates/favor-exec/src/main.rs`
(только если нужна совместимость), `i18n/ru.tsv`, `i18n/uk.tsv`.

## Проверка
- Юнит-тесты: расчёт процентов/скорости/ETA, запись и чтение status.json, решение «качать или
  нет» (настройки, батарея, уже подготовленная версия), интервал проверки.
- `cargo test --offline -p favor-sys -p favor-config -p favor-settings`,
  `cargo build --offline -p favor-comp`. Тест `translations_match_slint_ui` должен проходить:
  новые строки — в `i18n/ru.tsv` и `i18n/uk.tsv`.
- Снимки страницы «Обновления» (обе темы) в состояниях «загрузка 40 %», «проверка», «готово».
- `--workspace` НЕ запускать.

## Отчёт исполнителя

### Что сделано
1. **`crates/favor-config/src/lib.rs`**:
   - Добавлена секция настроек `Updates` (`auto_check: bool = true`, `auto_install: bool = true`, `last_check: u64 = 0`) в `Settings` с обратной совместимостью для старых `favor.toml`.
   - Добавлен юнит-тест `updates_defaults_roundtrip_and_legacy_toml`.
2. **`crates/favor-sys/src/updater.rs`**:
   - Добавлены `UpdatePhase` (`Checking`, `Downloading`, `Verifying`, `Preparing`, `Ready`, `Failed(String)`), `UpdateProgress`, `UpdateStatusFile`, расчёт процентов (`compute_percent`), ETA (`compute_eta_secs`) и скользящее среднее скорости за 4 с (`SpeedEstimator`).
   - Реализована `download_and_stage_update_with_progress(sysroot_dir, release, on_progress)` (старая `download_and_stage_update` оставлена обёрткой):
     - Проверка свободного места на диске через `statvfs` (размер образа с учётом `.part` + запас 10 % в пределах 64–512 МБ) с понятной локализованной ошибкой до начала загрузки.
     - Докачка `curl -C -` в `<sysroot>/system/favor-rootfs.sqsh.part` с проверкой метаданных `.part.meta`, сбросом при HTTP 416 и ограничением до 4 попыток.
     - Опрос размера `.part` каждые 250 мс, потоковый `sha256_file_with_progress` с реальными процентами на фазе `Verifying`, атомарная запись `.pending` и `update-pending.toml`.
     - Межпроцессное состояние `/run/favor-update/status.json` (атомарная запись через временный файл + `rename`, не чаще 4 раз/с и немедленно при смене фазы) и блокировка `flock` на `/run/favor-update/lock` — второй процесс не запускает параллельную загрузку, а транслирует прогресс из `status.json`.
     - `cancel_pending_update` очищает `.part`, `.part.meta` и `status.json`.
   - Добавлены юнит-тесты `percent_speed_and_eta_calculations`, `status_json_atomic_write_and_roundtrip`, `disk_space_and_flock_and_sha_progress`.
3. **`crates/favor-comp/src/auto_update.rs`, `lib.rs`, `builtin_shell.rs`**:
   - Реализована фоновая служба обновлений `AutoUpdateHandle` в отдельном потоке композитора (запускается от root вне режима `--installer`, не блокирует UI-поток): задержка ~2 мин после входа, проверка раз в час (с чтением `favor.toml` и сохранением `updates.last_check`), автоматическая загрузка и подготовка образа при `auto_install = true`.
   - Реализованы проверки `decide_auto_download`: пропуск на Live-системе, пропуск уже подготовленной версии, откладывание при заряде батареи < 20 % без зарядки, режим только уведомления при выключенной автоустановке.
   - Защита от спама `NotifiedTracker` (`/run/favor-update/notified.txt`, переживает смену пользователя в пределах одной загрузки ОС): не более одного уведомления на версию.
   - Интегрированы уведомления в `BuiltinShell` (баннер + центр уведомлений): «Доступно обновление X» (кнопка «Открыть» → `favor-settings --page updates`) и «Обновление X готово — перезагрузите компьютер» с действием «Перезагрузить» (`PowerAction::Restart`).
   - Добавлены юнит-тесты `decide_auto_download_covers_settings_battery_and_staged_version`, `check_interval_scheduling`, `notified_tracker_prevents_duplicate_notifications_per_version`.
4. **`crates/favor-settings/*`, `i18n/ru.tsv`, `i18n/uk.tsv`**:
   - Обновлена страница `UpdatesPage` в `ui/settings.slint`: время последней проверки под заголовком, карточка статуса с цветным бейджем и процентами, 3-этапный индикатор (Скачивание → Проверка → Подготовка), плавный прогресс-бар в стиле FavorOS (анимации по `Theme.animations`, тёмная и светлая темы), баннер готовности, секция «Автоматические обновления» с переключателями `@tr("Check for updates automatically")` и `@tr("Install updates automatically")`.
   - В `crates/favor-settings/src/updates.rs` реализовано локализованное форматирование размера/скорости/ETA/строки прогресса и времени последней проверки, опрос `/run/favor-update/status.json` каждые 500 мс только при открытой странице «Обновления», перевод кнопок проверки и установки на `download_and_stage_update_with_progress`.
   - Добавлены все новые строки в `i18n/ru.tsv`, `i18n/uk.tsv` и `crates/favor-settings/po/{ru,uk}/LC_MESSAGES/favor-settings.po`.
   - В `shots` добавлен рендер 6 состояний страницы «Обновления» (загрузка 40 %, проверка 64 %, готово — тёмная и светлая темы). Снимки отрендерены в `/tmp/favor-updates-shots/` и визуально проверены.

### Что не сделано / замечания
- Все пункты задания выполнены. Новые зависимости в `Cargo.toml` не добавлялись.
- `crates/favor-exec/src/main.rs` не потребовал изменений, так как `favor_sys::updater::download_and_stage_update` сохранила прежнюю сигнатуру.
- При запуске `tools/i18n.py build favor-settings` на сборочном ПК будут пересобраны `.po` для всех остальных языков; для `ru` и `uk` каталоги уже обновлены вручную и проходят `translations_match_slint_ui`.

### Проверенные команды
- `cargo test --offline -p favor-sys -p favor-config -p favor-settings` — **OK** (без предупреждений: `favor-config` 32 + 1 doc-test, `favor-sys` 41, `favor-settings` 29, включая `translations_match_slint_ui`).
- `cargo test --offline -p favor-settings -- --ignored render_updates_screenshots` — **OK** (отрендерены и просмотрены 6 PNG в `/tmp/favor-updates-shots/14-updates-{downloading,verifying,ready}-{dark,light}.png`).
- `cargo test --offline -p favor-comp --lib auto_update` — **OK** (без предупреждений: 3/3 passed).
- `cargo build --offline -p favor-comp` — **OK** (без предупреждений).
