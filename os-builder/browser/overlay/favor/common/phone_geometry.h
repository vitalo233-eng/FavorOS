// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_COMMON_PHONE_GEOMETRY_H_
#define FAVOR_COMMON_PHONE_GEOMETRY_H_

#include <vector>

#include "ui/gfx/geometry/rect.h"
#include "ui/gfx/geometry/size.h"

namespace favor {

// The bar under the thumb: a capsule that floats above the lower edge.
inline constexpr int kPhoneBarHeight = 56;
inline constexpr int kPhoneBarSide = 10;
inline constexpr int kPhoneBarBottom = 8;
// What the bar takes from the page while it is shown.
inline constexpr int kPhoneBarZone = 70;
// What a finger presses is never smaller.
inline constexpr int kFingerTarget = 44;

// Tab cards: as many columns as fit cards of a good width, at least two.
struct TabGridGeometry {
  int columns = 2;
  gfx::Size card;
  int content_height = 0;
  std::vector<gfx::Rect> cards;
};

inline constexpr int kGridMargin = 16;
inline constexpr int kGridGap = 14;
inline constexpr int kCardHeaderHeight = 40;

// `page` is the size of a page: cards of wide pages are wide.
TabGridGeometry LayOutTabGrid(int width,
                              const gfx::Size& page,
                              int count,
                              int top,
                              int bottom);

// How far the list must be scrolled for the card to be seen whole.
int ScrollToCard(const TabGridGeometry& grid,
                 int index,
                 int viewport_height,
                 int top,
                 int bottom);

// A swipe of a card or of the bar counts when it went far or left fast.
bool SwipeCompletes(float distance, float velocity, int extent);

// Rubber band past an end: follows the finger less and less.
float RubberBand(float overshoot, float extent);

}  // namespace favor

#endif  // FAVOR_COMMON_PHONE_GEOMETRY_H_
