// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_COMMON_WINDOW_MODE_H_
#define FAVOR_COMMON_WINDOW_MODE_H_

namespace favor {

// One browser, three looks. The look follows the window, not the device: a
// narrow window on a desktop looks the way it does on a phone.
enum class WindowMode { kPhone, kTablet, kDesktop };

// Narrower than this is a phone; a window that is a phone already stays one up
// to kPhoneLeaveWidth, so that dragging its edge does not flicker.
inline constexpr int kPhoneEnterWidth = 600;
inline constexpr int kPhoneLeaveWidth = 640;
// The narrowest window: a phone of 320 dip.
inline constexpr int kMinimumWindowWidth = 320;

// A phone lying on its side is wide and very low.
inline constexpr int kPhoneLandscapeHeight = 480;

WindowMode ChooseWindowMode(int width,
                            int height,
                            bool touch,
                            WindowMode current);

}  // namespace favor

#endif  // FAVOR_COMMON_WINDOW_MODE_H_
