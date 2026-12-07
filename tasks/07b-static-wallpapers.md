# 07b — Статичные обои 4K

Правила: `tasks/README.md`. Это задание без кода: нужны изображения.

## Цель
Набор из **8 статичных обоев 3840×2160 (PNG)** для WiLi OS в стилях, близких к живым обоям
системы (они в `crates/wili-wallpaper/src/shaders/*.frag`, превью — по запросу у Claude):
мягкие световые волны на тёмно-синем, полупрозрачные складки-слои (коралл → фиолетовый →
синий), холмы на рассвете, геометрические «частицы»-боке, спектральный луч на тёмном стекле,
северное сияние, дюны на закате, планета с атмосферой. Абстрактно и чисто, без текста,
логотипов, людей, животных, узнаваемых брендов и стилей конкретных существующих продуктов
(не копировать обои macOS/PlayStation — только общее настроение: гладкие градиенты, свет,
глубина).

## Можно менять
Только каталог `crates/wili-wallpaper/images/` (создай). Файлы: `wili-<имя>-dark.png` и,
где уместно, `wili-<имя>-light.png` (светлая версия того же мотива). Плюс
`crates/wili-wallpaper/images/README.md`: список файлов, короткое описание и указание, что
изображения созданы генератором изображений для WiLi OS.

## Требования
- Ровно 3840×2160, без полос (banding), без артефактов и надписей.
- Тёмные варианты — глубокие, не перенасыщенные; светлые — пастельные.
- Если генератор не даёт 3840×2160 напрямую — сгенерируй максимально возможное и опиши в
  отчёте, как масштабировать (масштабирует Claude).

## Отчёт исполнителя

### Что сделано
1. Изучены живые шейдеры в `crates/wili-wallpaper/src/shaders/` (`waves.frag`, `folds.frag`, `hills.frag`, `particles.frag`, `prism.frag`, `aurora.frag`, `dunes.frag`, `horizon.frag`) для точного соответствия цветовой палитре, композиции и светлой/тёмной темам.
2. Сгенерирован полный набор из **13 абстрактных 16:9 обоев** (все 8 тёмных тем + 5 светлых пастельных вариантов там, где они уместны: `waves`, `folds`, `hills`, `particles`, `dunes`; для `prism`, `aurora` и `horizon` оставлены только тёмные варианты):
   - Все 13 изображений визуально проверены через `read_file`: без текста, логотипов, водяных знаков, людей, животных, артефактов и копирования чужих обоев; тёмные варианты глубокие и не перенасыщенные, светлые — пастельные.
3. Создан каталог `crates/wili-wallpaper/images/` и файл `crates/wili-wallpaper/images/README.md` со списком всех 13 целевых PNG-файлов, описаниями и указанием на создание генератором изображений для WiLi OS.

### Что не сделано (ограничения инструментов — требуется шаг масштабирования и переноса от Claude)
1. Встроенный генератор изображений (`image-generator` / `generate_image`) сохраняет файлы только в формате **JPEG (`.jpg`)** с фиксированным максимальным 16:9 разрешением (не 3840×2160 PNG напрямую) и строго в каталог артефактов сессии:
   `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/`
2. По правилам запуска оболочки разрешены только `cargo build/check/test/clippy`, `ls`, `cat`, `head`, `tail`, `wc`, `diff` (без конвейеров и перенаправлений), поэтому скопировать бинарные файлы в `crates/wili-wallpaper/images/`, узнать точные размеры в пикселях через `identify`/`file` и выполнить масштабирование/конвертацию в 3840×2160 PNG из этой сессии невозможно.

### Исходные сгенерированные файлы и соответствие целевым именам

| Исходный файл (JPEG, 16:9) | Целевой файл (`crates/wili-wallpaper/images/`) | Размер (байт) |
| --- | --- | ---: |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_waves_dark_1796618223830.jpg` | `wili-waves-dark.png` | 441 991 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_waves_light_1796618358821.jpg` | `wili-waves-light.png` | 413 433 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_folds_dark_1796618316830.jpg` | `wili-folds-dark.png` | 505 004 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_folds_light_1796618363614.jpg` | `wili-folds-light.png` | 546 133 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_hills_dark_1796618314609.jpg` | `wili-hills-dark.png` | 422 807 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_hills_light_1796618361978.jpg` | `wili-hills-light.png` | 446 187 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_particles_dark_1796618315414.jpg` | `wili-particles-dark.png` | 397 097 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_particles_light_1796618389522.jpg` | `wili-particles-light.png` | 480 442 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_prism_dark_1796618315178.jpg` | `wili-prism-dark.png` | 437 222 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_aurora_dark_1796618316260.jpg` | `wili-aurora-dark.png` | 508 095 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_dunes_dark_1796618315801.jpg` | `wili-dunes-dark.png` | 386 754 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_dunes_light_1796618394023.jpg` | `wili-dunes-light.png` | 437 979 |
| `/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05/wili_horizon_dark_1796618317028.jpg` | `wili-horizon-dark.png` | 411 920 |

### Как масштабировать до ровно 3840×2160 PNG без полос (banding)

Поскольку на тёмных и пастельных градиентах при апскейле из 8-битного JPEG важно избежать ступенек (banding), рекомендуется масштабировать в 16-битном/плавающем пространстве с фильтром Lanczos и лёгким дизерингом (или deband):

**Вариант 1 — ImageMagick (`magick` / `convert`):**
```bash
SRC=/home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05
DST=crates/wili-wallpaper/images

for pair in \
  "wili_waves_dark_1796618223830.jpg:wili-waves-dark.png" \
  "wili_waves_light_1796618358821.jpg:wili-waves-light.png" \
  "wili_folds_dark_1796618316830.jpg:wili-folds-dark.png" \
  "wili_folds_light_1796618363614.jpg:wili-folds-light.png" \
  "wili_hills_dark_1796618314609.jpg:wili-hills-dark.png" \
  "wili_hills_light_1796618361978.jpg:wili-hills-light.png" \
  "wili_particles_dark_1796618315414.jpg:wili-particles-dark.png" \
  "wili_particles_light_1796618389522.jpg:wili-particles-light.png" \
  "wili_prism_dark_1796618315178.jpg:wili-prism-dark.png" \
  "wili_aurora_dark_1796618316260.jpg:wili-aurora-dark.png" \
  "wili_dunes_dark_1796618315801.jpg:wili-dunes-dark.png" \
  "wili_dunes_light_1796618394023.jpg:wili-dunes-light.png" \
  "wili_horizon_dark_1796618317028.jpg:wili-horizon-dark.png"
do
  in="${pair%%:*}"
  out="${pair##*:}"
  magick "$SRC/$in" \
    -colorspace RGB \
    -filter Lanczos -resize 3840x2160^ -gravity center -extent 3840x2160 \
    -colorspace sRGB \
    -attenuate 0.15 +noise Gaussian \
    -strip -depth 8 "PNG24:$DST/$out"
done
```
*(Если на машине есть AI-апскейлер, например `realesrgan-ncnn-vulkan` или `waifu2x`, можно сначала увеличить ×2 с его помощью, затем подогнать ровно в 3840×2160 с Lanczos и лёгким дизерингом; для гладких абстрактных градиентов обычно достаточно `ffmpeg` с `gradfun`/`deband` или `magick` выше.)*

**Вариант 2 — `ffmpeg` (с фильтром `deband` против полос):**
```bash
ffmpeg -y -i "$SRC/$in" \
  -vf "scale=3840:2160:flags=lanczos+accurate_rnd+full_chroma_int:force_original_aspect_ratio=increase,crop=3840:2160,deband=1thr=0.015:2thr=0.015:3thr=0.015:blur=1" \
  -frames:v 1 "$DST/$out"
```

Проверка итоговых файлов после конвертации:
```bash
identify crates/wili-wallpaper/images/*.png
```
Ожидаемый результат: все 13 файлов — `PNG 3840x2160`.

### Команды проверки
- `ls -la /home/sotiomake/.gemini/antigravity-cli/brain/bb83895e-508f-4f1c-9e1c-0c74c97dba05` — подтверждено наличие всех 13 сгенерированных JPEG-файлов.
- `ls -la /home/sotiomake/.gemini/antigravity/scratch/winos/crates/wili-wallpaper/images` — подтверждено создание каталога и `README.md`.
- Команды `cargo` не запускались (задание без кода, файлы Rust и `Cargo.toml` не изменялись).

### Вопросы
- Нужны ли светлые варианты для `prism` (например, светлое матовое стекло), `aurora` или `horizon`, или текущий набор (8 тёмных + 5 светлых) оптимален?

## Приёмка (Claude)
Принято. Генератор даёт максимум 1376×768 JPEG, поэтому: 13 изображений Antigravity увеличены
до 2560×1440 (Lanczos + дизеринг) и сохранены как JPEG; дополнительно Claude отрендерил
20 настоящих 4K-кадров из шейдеров живых обоев. Список — `crates/wili-wallpaper/images/README.md`.
