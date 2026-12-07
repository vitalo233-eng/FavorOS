# Статичные обои WiLi OS

Два набора, все — JPEG (качество 92, без субдискретизации цвета, с лёгким дизерингом против полос):

1. `wili-<мотив>-<dark|light>.jpg` — 13 изображений 2560×1440, созданы генератором
   изображений для WiLi OS (Antigravity, задача 07b). Исходник генератора — 1376×768,
   увеличено Lanczos. Мотивы: aurora, dunes, folds, hills, horizon, particles, prism, waves.
2. `wili-<мотив>-4k-<dark|light>.jpg` — 20 кадров 3840×2160, отрендерены на GPU из живых
   обоев WiLi (`src/shaders/*.frag`, `WP_SIZE=3840x2160 wili-wallpaper-preview <dir>`):
   aurora, bloom, dunes, folds, hills, horizon, particles, petals, prism, waves.

Без текста, логотипов и чужих изображений; всё создано для WiLi OS.
