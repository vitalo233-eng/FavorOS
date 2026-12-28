// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/common/window_mode.h"

namespace favor {

WindowMode ChooseWindowMode(int width,
                            int height,
                            bool touch,
                            WindowMode current) {
  const bool was_phone = current == WindowMode::kPhone;
  if (width <= 0) {
    return current;
  }
  if (width < (was_phone ? kPhoneLeaveWidth : kPhoneEnterWidth)) {
    return WindowMode::kPhone;
  }
  if (!touch) {
    return WindowMode::kDesktop;
  }
  return height > 0 && height < kPhoneLandscapeHeight ? WindowMode::kPhone
                                                      : WindowMode::kTablet;
}

}  // namespace favor
