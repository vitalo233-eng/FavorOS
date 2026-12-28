// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/common/phone_geometry.h"

#include <algorithm>
#include <cmath>

namespace favor {

TabGridGeometry LayOutTabGrid(int width,
                              const gfx::Size& page,
                              int count,
                              int top,
                              int bottom) {
  // A page on a phone is tall, its card shows the upper part of it.
  const float shape =
      page.IsEmpty() ? 1.25f
                     : std::clamp(page.height() / static_cast<float>(page.width()),
                                  0.55f, 1.25f);
  const int widest = shape < 1 ? 340 : 260;
  TabGridGeometry grid;
  const int room = std::max(0, width - 2 * kGridMargin);
  grid.columns = std::max(2, (room + kGridGap + widest - 1) /
                                 (widest + kGridGap));
  const int card_width =
      std::max(0, (room - (grid.columns - 1) * kGridGap) / grid.columns);
  grid.card = gfx::Size(
      card_width, kCardHeaderHeight + static_cast<int>(card_width * shape));
  for (int i = 0; i < count; ++i) {
    grid.cards.emplace_back(
        kGridMargin + (i % grid.columns) * (card_width + kGridGap),
        top + (i / grid.columns) * (grid.card.height() + kGridGap),
        card_width, grid.card.height());
  }
  const int rows = (count + grid.columns - 1) / grid.columns;
  grid.content_height =
      top + rows * grid.card.height() + std::max(0, rows - 1) * kGridGap +
      bottom;
  return grid;
}

int ScrollToCard(const TabGridGeometry& grid,
                 int index,
                 int viewport_height,
                 int top,
                 int bottom) {
  if (index < 0 || index >= static_cast<int>(grid.cards.size())) {
    return 0;
  }
  const gfx::Rect& card = grid.cards[index];
  const int most = std::max(0, grid.content_height - viewport_height);
  // The card in the middle of what is free between the bars.
  const int middle = top + (viewport_height - top - bottom) / 2;
  return std::clamp(card.CenterPoint().y() - middle, 0, most);
}

bool SwipeCompletes(float distance, float velocity, int extent) {
  constexpr float kFast = 600;
  if (std::abs(velocity) > kFast) {
    return (velocity > 0) == (distance > 0);
  }
  return std::abs(distance) > extent * 0.35f;
}

float RubberBand(float overshoot, float extent) {
  if (extent <= 0) {
    return 0;
  }
  const float d = std::abs(overshoot);
  return std::copysign((1 - 1 / (d * 0.55f / extent + 1)) * extent, overshoot);
}

}  // namespace favor
