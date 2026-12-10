# 51 — Wallpapers react to music

## Что сделать
- Живые обои (shader wallpapers в `crates/favor-comp/src/background.rs`, `crates/favor-wallpaper`)
  мягко реагируют на звук, который играет система: громкость/ритм (низкие частоты) → пульсация
  яркости/свечения, скорость движения волн/частиц, лёгкое «дыхание» акцентного цвета. Красиво и
  ненавязчиво: без мигания, сглаживание (атака ~50 мс, спад ~400 мс), ограничение амплитуды.
- Источник звука: монитор вывода PipeWire (системный экземпляр, см. как `favor-config/src/sound.rs`
  и `favor-sys/src/audio.rs` работают с PipeWire: `PIPEWIRE_REMOTE=/run/user/0/pipewire-0`).
  Захват в отдельном потоке (например `pw-record --target <sink>.monitor` с небольшим буфером, или
  нативный клиент, если в зависимостях есть `pipewire`-крейт — проверь `Cargo.lock`), расчёт
  уровня и простого спектра (3–4 полосы, без тяжёлых FFT-библиотек, если их нет в lock) → в
  юниформы шейдеров обоев (`wallpaper_uniforms`), только когда музыка играет; в тишине — ноль
  работы (поток спит / захват остановлен через ~3 с тишины, и обои возвращаются к обычному виду).
- Не на потоке композитора. Не тратить батарею: только при включённой настройке и при живых
  обоях; при `effects_auto_off` / без GPU — выключено.
- Настройка: `favor-config` `Appearance.wallpaper_audio_reactive: bool` (по умолчанию false),
  Настройки → «Внешний вид» (или «Рабочий стол»): переключатель
  `@tr("Wallpaper reacts to music")` с пояснением. Изменение подхватывается сразу.

## Можно менять
`crates/favor-comp/src/background.rs`, новый модуль `crates/favor-comp/src/audio_react.rs`,
шейдеры обоев, `crates/favor-config/src/lib.rs`, `crates/favor-settings/*` (переключатель).

## Проверка
- `cargo build --offline -p favor-comp -p favor-settings`, `cargo test --offline -p favor-comp --lib`
  (тесты: сглаживание уровня, отключение в тишине, полосы по синтетическому сигналу).
- `--workspace` НЕ запускать.

## Отчёт исполнителя

### Что сделано
- **Настройка в `favor-config`** (`crates/favor-config/src/lib.rs`):
  - Добавлено поле `Appearance::wallpaper_audio_reactive: bool` (по умолчанию `false`), обратная совместимость со старыми `favor.toml` сохранена.
  - Добавлен метод `Appearance::effective_wallpaper_audio_reactive(&self)` (учитывает `animate_wallpaper`, `!effects_auto_off` и отсутствие статической картинки) и юнит-тест `wallpaper_audio_reactive_default_roundtrip_and_effective_gate`.
- **Модуль захвата и анализа звука** (`crates/favor-comp/src/audio_react.rs`, подключён из `crates/favor-comp/src/background.rs` без правок чужих файлов):
  - Захват монитора системного вывода PipeWire на отдельном фоновом потоке `favor-wp-audio` через `pw-record` (с фоллбэком на `pw-cat --record`), `PIPEWIRE_REMOTE=/run/user/0/pipewire-0` (при отсутствии переменной и наличии сокета), свойствами `stream.capture.sink=true node.passive=true node.name=favor-wallpaper-audio node.latency=512/16000` (16 кГц, mono s16le, 512 сэмплов / 32 мс). В `Cargo.lock` крейтов `pipewire`/`rustfft` нет, новые зависимости не добавлялись.
  - Расчёт общего уровня и 3 частотных полос (bass < 220 Гц, mid 220–2000 Гц, high > 2000 Гц) на чистом Rust с каскадными фильтрами Баттерворта 4-го порядка (24 дБ/окт), мягкой компрессией без жёсткого клиппинга, асимметричным сглаживанием (атака 50 мс, спад 400 мс) и ограничением амплитуды (`MAX_AMPLITUDE = 0.85`).
  - Автоматическое выключение в тишине: через 3 с непрерывной тишины (`SILENCE_TIMEOUT`, также обрабатывается приостановка пассивного потока PipeWire через `poll` с таймаутом 100 мс) дочерний процесс захвата останавливается, уровни обнуляются, а поток засыпает и опрашивает `wpctl status` раз в 1.5 с на наличие активных потоков воспроизведения (игнорируя собственный узел), просыпаясь только при появлении звука.
  - Обмен с потоком композитора полностью lock-free (один `AtomicU64` с упаковкой 4 каналов), остановка `AudioReactor::stop`/`Drop` не блокирует композитор.
- **Интеграция в `WallpaperManager`** (`crates/favor-comp/src/background.rs`):
  - Зарегистрирован юниформ `u_audio` (`vec4`: `level, bass, mid, high`) в `wallpaper_uniform_names()` и `build_wallpaper_uniforms_with_audio()`.
  - Захват запускается только при `wallpaper_audio_reactive == true`, включённой анимации живых обоев, живом слое, GPU-рендерере (`!pixman_mode`), `!effects_auto_off` и `!live_paused` (экран включён, обои не перекрыты полностью окном). Изменение настроек подхватывается сразу при hot-reload `favor.toml`.
  - При проигрывании музыки добавлено мягкое ускорение движения живых обоев (`speed_mul`) и учёт `audio_bands` в хэше кэшированного кадра обоев.
- **Шейдеры живых обоев** (`crates/favor-wallpaper/src/shaders/common.glsl` и все 10 `.frag`):
  - В `common.glsl` добавлен `uniform vec4 u_audio`, ослабление реакции на экране блокировки, в обзоре и меню приложений, лёгкое «дыхание» акцентного цвета (`accent_hi()`) и мягкий пульс свечения в `finish()`.
  - Во всех 10 шейдерах (`aurora`, `waves`, `particles`, `folds`, `hills`, `petals`, `prism`, `bloom`, `dunes`, `horizon`) добавлена деликатная реакция геометрии/свечения/искорок на бас, середину и высокие частоты; при `u_audio == vec4(0.0)` картинка побитово совпадает с прежней.
- **Настройки** (`crates/favor-settings/ui/settings.slint`, `crates/favor-settings/src/main.rs`, `crates/favor-settings/po/{ru,uk}/LC_MESSAGES/favor-settings.po`):
  - На странице «Внешний вид» в группе «Обои» (вкладка «Живые») добавлен переключатель `@tr("Wallpaper reacts to music")` с пояснением (зависит от «Анимировать обои»), привязанный к `Appearance.wallpaper_audio_reactive`.
  - Переводы новых строк добавлены в `crates/favor-settings/po/ru/LC_MESSAGES/favor-settings.po` и `crates/favor-settings/po/uk/LC_MESSAGES/favor-settings.po`.

### Что не сделано / замечания
- Глобальные файлы переводов `i18n/ru.tsv` / `i18n/uk.tsv` не изменялись (вне списка «Можно менять» и `python3 tools/po.py` недоступен в ограничениях оболочки); переводы прописаны напрямую в `crates/favor-settings/po/{ru,uk}/LC_MESSAGES/favor-settings.po`. При пересборке `.po` через `tools/i18n.py build` стоит перенести 3 строки (`Wallpaper reacts to music`, `Live wallpaper gently pulses with system audio; sleeps in silence`, `Needs live wallpaper animation to be on`) в `i18n/*.tsv`.
- GPU-компиляция шейдеров на реальном EGL-устройстве и живой тест с PipeWire не запускались в headless-песочнице; корректность синтаксиса GLSL ES 1.00 и логика DSP/сглаживания/тишины/гейтинга проверены юнит-тестами.

### Пройденные проверки
- `cargo build --offline -p favor-comp -p favor-settings` — успешно, без предупреждений.
- `cargo test --offline -p favor-comp --lib` — 149 passed, 0 failed (включая тесты: `level_smoothing_respects_attack_release_and_amplitude_cap`, `silence_disables_reactivity_after_three_seconds`, `spectral_bands_separate_synthetic_bass_mid_and_high_signals`, `atomic_packing_roundtrips_accurately`, `wpctl_stream_probe_detects_active_playback_and_ignores_self`, `audio_reactor_gates_on_setting_gpu_effects_and_pause`, `wallpaper_uniforms_include_accent_vec3_and_value`).
- `cargo test --offline -p favor-config --lib` — 24 passed, 0 failed (включая `wallpaper_audio_reactive_default_roundtrip_and_effective_gate`).
- `cargo test --offline -p favor-wallpaper --lib` — 5 passed, 0 failed.
- `cargo clippy --offline -p favor-comp -p favor-settings -p favor-config` — без предупреждений в изменённых и новых файлах.
