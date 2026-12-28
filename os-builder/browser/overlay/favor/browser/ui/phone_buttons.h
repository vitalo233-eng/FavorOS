// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_UI_PHONE_BUTTONS_H_
#define FAVOR_BROWSER_UI_PHONE_BUTTONS_H_

#include <string>

#include "base/memory/raw_ref.h"
#include "ui/base/metadata/metadata_header_macros.h"
#include "ui/color/color_id.h"
#include "ui/views/controls/button/button.h"

namespace gfx {
struct VectorIcon;
}

namespace favor {

// A text of the desktop menus without its access key and dots.
std::u16string MenuText(int message_id);

// Ripple, highlight and focus ring of everything a finger presses here.
void StylePhoneButton(views::Button* button, int corner_radius);

// A round button with an icon, the size of a finger. It shrinks a little while
// it is pressed.
class IconButton : public views::Button {
  METADATA_HEADER(IconButton, views::Button)

 public:
  IconButton(PressedCallback callback,
             const gfx::VectorIcon& icon,
             const std::u16string& name,
             int icon_size = 22);
  ~IconButton() override;

  void SetIcon(const gfx::VectorIcon& icon);
  void SetColor(ui::ColorId color);
  // Accent fill, for the main action.
  void SetProminent();

  // views::Button:
  gfx::Size CalculatePreferredSize(
      const views::SizeBounds& available) const override;
  void PaintButtonContents(gfx::Canvas* canvas) override;
  void StateChanged(ButtonState old_state) override;

 protected:
  ui::ColorId color() const { return color_; }

 private:
  raw_ref<const gfx::VectorIcon> icon_;
  const int icon_size_;
  ui::ColorId color_ = ui::kColorSysOnSurface;
  bool prominent_ = false;
};

// The number of open tabs in a rounded square.
class TabsButton : public IconButton {
  METADATA_HEADER(TabsButton, IconButton)

 public:
  explicit TabsButton(PressedCallback callback);
  ~TabsButton() override;

  void SetCount(int count);

  // IconButton:
  void PaintButtonContents(gfx::Canvas* canvas) override;

 private:
  int count_ = 0;
};

}  // namespace favor

#endif  // FAVOR_BROWSER_UI_PHONE_BUTTONS_H_
