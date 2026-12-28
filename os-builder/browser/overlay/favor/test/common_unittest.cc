// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include <algorithm>
#include <cmath>

#include "base/strings/utf_string_conversions.h"
#include "favor/common/phone_geometry.h"
#include "favor/common/spring_curve.h"
#include "favor/common/text.h"
#include "favor/common/window_mode.h"
#include "testing/gtest/include/gtest/gtest.h"

namespace favor {

TEST(WindowMode, FollowsTheWindow) {
  using enum WindowMode;
  EXPECT_EQ(kPhone, ChooseWindowMode(432, 960, true, kDesktop));
  EXPECT_EQ(kPhone, ChooseWindowMode(432, 960, false, kDesktop));
  EXPECT_EQ(kTablet, ChooseWindowMode(1280, 800, true, kDesktop));
  EXPECT_EQ(kTablet, ChooseWindowMode(800, 1280, true, kPhone));
  EXPECT_EQ(kDesktop, ChooseWindowMode(1280, 800, false, kTablet));
  // A phone on its side; a low window of a desktop is not one.
  EXPECT_EQ(kPhone, ChooseWindowMode(960, 432, true, kPhone));
  EXPECT_EQ(kDesktop, ChooseWindowMode(960, 432, false, kDesktop));
}

TEST(WindowMode, DoesNotFlickerWhileTheEdgeIsDragged) {
  using enum WindowMode;
  EXPECT_EQ(kDesktop, ChooseWindowMode(620, 800, false, kDesktop));
  EXPECT_EQ(kPhone, ChooseWindowMode(620, 800, false, kPhone));
  EXPECT_EQ(kPhone, ChooseWindowMode(599, 800, false, kDesktop));
  EXPECT_EQ(kDesktop, ChooseWindowMode(640, 800, false, kPhone));
  EXPECT_EQ(kPhone, ChooseWindowMode(0, 0, false, kPhone));
}

TEST(TabGrid, CardsStayInsideAndApart) {
  for (int width : {320, 432, 599, 960, 1280}) {
    const TabGridGeometry grid =
        LayOutTabGrid(width, gfx::Size(width, 800), 7, 20, 90);
    ASSERT_EQ(7u, grid.cards.size());
    EXPECT_GE(grid.columns, 2);
    for (size_t i = 0; i < grid.cards.size(); ++i) {
      EXPECT_GE(grid.cards[i].x(), kGridMargin);
      EXPECT_LE(grid.cards[i].right(), width - kGridMargin);
      EXPECT_GE(grid.cards[i].width(), 130);
      EXPECT_LE(grid.cards[i].bottom() + 90, grid.content_height);
      for (size_t j = 0; j < i; ++j) {
        EXPECT_FALSE(grid.cards[i].Intersects(grid.cards[j]));
      }
    }
  }
}

TEST(TabGrid, ScrollsToTheCard) {
  const TabGridGeometry grid = LayOutTabGrid(432, gfx::Size(432, 830), 40, 20, 90);
  EXPECT_EQ(0, ScrollToCard(grid, 0, 900, 20, 90));
  EXPECT_EQ(grid.content_height - 900, ScrollToCard(grid, 39, 900, 20, 90));
  const int offset = ScrollToCard(grid, 20, 900, 20, 90);
  EXPECT_GE(grid.cards[20].y() - offset, 20);
  EXPECT_LE(grid.cards[20].bottom() - offset, 900 - 90);
  EXPECT_EQ(0, ScrollToCard(grid, 41, 900, 20, 90));
}

TEST(Swipe, FarOrFast) {
  EXPECT_TRUE(SwipeCompletes(200, 0, 400));
  EXPECT_FALSE(SwipeCompletes(60, 0, 400));
  EXPECT_TRUE(SwipeCompletes(-60, -900, 400));
  // Thrown back.
  EXPECT_FALSE(SwipeCompletes(200, -900, 400));
}

TEST(Swipe, RubberBandNeverPassesItsLength) {
  float last = 0;
  for (float d = 10; d < 5000; d *= 2) {
    const float r = RubberBand(d, 100);
    EXPECT_GT(r, last);
    EXPECT_LT(r, std::min(d, 100.f));
    EXPECT_FLOAT_EQ(-r, RubberBand(-d, 100));
    last = r;
  }
}

TEST(SpringCurve, ArrivesSmoothly) {
  EXPECT_DOUBLE_EQ(0, SpringAt(0, 1, 0, 0));
  EXPECT_DOUBLE_EQ(1, SpringAt(0, 1, 0, kSpringSeconds));
  double last = 0;
  double most = 0;
  for (double t = 0.005; t <= kSpringSeconds; t += 0.005) {
    const double now = SpringAt(0, 1, 0, t);
    // No frame jumps, the last one included.
    EXPECT_LT(std::abs(now - last), 0.08) << t;
    last = now;
    most = std::max(most, now);
  }
  // It passes the target only a little.
  EXPECT_LT(most, 1.03);
  // The speed of the finger goes on.
  EXPECT_GT(SpringAt(0, 1, 5, 0.02), SpringAt(0, 1, 0, 0.02));
}

TEST(Text, EveryLanguageHasWords) {
  EXPECT_EQ(u"Desktop site", GetTextForLocale(Text::kDesktopSite, "en-US"));
  EXPECT_EQ(u"Версия для ПК", GetTextForLocale(Text::kDesktopSite, "ru"));
  EXPECT_EQ(u"Desktop site", GetTextForLocale(Text::kDesktopSite, "xx"));
  EXPECT_NE(GetTextForLocale(Text::kDesktopSite, "zh-CN"),
            GetTextForLocale(Text::kDesktopSite, "zh-TW"));
  EXPECT_EQ(GetTextForLocale(Text::kDesktopSite, "es"),
            GetTextForLocale(Text::kDesktopSite, "es-419"));
}

}  // namespace favor
