// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_UI_WINDOW_BUTTON_H_
#define FAVOR_BROWSER_UI_WINDOW_BUTTON_H_

#include "ui/base/metadata/metadata_header_macros.h"
#include "ui/views/window/frame_caption_button.h"

namespace favor {

// A window button that looks like the ones on the title bars of FavorOS
// (crates/favor-shell/ui/titlebar.slint): a small circle that lights up.
class WindowButton : public views::FrameCaptionButton {
  METADATA_HEADER(WindowButton, views::FrameCaptionButton)

 public:
  enum class Kind { kMinimize, kMaximize, kRestore, kClose };

  WindowButton(Kind kind, int hit_test_type);
  ~WindowButton() override;

 protected:
  // views::FrameCaptionButton:
  void PaintButtonContents(gfx::Canvas* canvas) override;
  void StateChanged(ButtonState old_state) override;

 private:
  const Kind kind_;
};

}  // namespace favor

#endif  // FAVOR_BROWSER_UI_WINDOW_BUTTON_H_
