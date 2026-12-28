// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/ui/phone_buttons.h"

#include <algorithm>
#include <utility>

#include "base/strings/string_number_conversions.h"
#include "base/strings/string_util.h"
#include "cc/paint/paint_flags.h"
#include "chrome/grit/generated_resources.h"
#include "components/vector_icons/vector_icons.h"
#include "favor/common/phone_geometry.h"
#include "ui/base/l10n/l10n_util.h"
#include "ui/base/metadata/metadata_impl_macros.h"
#include "ui/color/color_provider.h"
#include "ui/gfx/canvas.h"
#include "ui/gfx/font_list.h"
#include "ui/gfx/paint_vector_icon.h"
#include "ui/gfx/text_utils.h"
#include "ui/views/accessibility/view_accessibility.h"
#include "ui/views/animation/ink_drop.h"
#include "ui/views/animation/ink_drop_host.h"
#include "ui/views/controls/focus_ring.h"
#include "ui/views/controls/highlight_path_generator.h"

namespace favor {

std::u16string MenuText(int message_id) {
  std::u16string text =
      gfx::RemoveAccelerator(l10n_util::GetStringUTF16(message_id));
  base::TrimString(text, u".…", &text);
  return text;
}

void StylePhoneButton(views::Button* button, int corner_radius) {
  views::InkDropHost* ink_drop = views::InkDrop::Get(button);
  ink_drop->SetMode(views::InkDropHost::InkDropMode::ON);
  ink_drop->SetBaseColor(ui::kColorSysOnSurface);
  ink_drop->SetVisibleOpacity(0.12f);
  ink_drop->SetHighlightOpacity(0.08f);
  button->SetHasInkDropActionOnClick(true);
  button->SetFocusBehavior(views::View::FocusBehavior::ACCESSIBLE_ONLY);
  views::InstallRoundRectHighlightPathGenerator(button, gfx::Insets(),
                                                corner_radius);
  views::FocusRing::Get(button)->SetColorId(ui::kColorSysStateFocusRing);
}

IconButton::IconButton(PressedCallback callback,
                       const gfx::VectorIcon& icon,
                       const std::u16string& name,
                       int icon_size)
    : views::Button(std::move(callback)), icon_(icon), icon_size_(icon_size) {
  StylePhoneButton(this, kFingerTarget / 2);
  GetViewAccessibility().SetName(name);
  SetTooltipText(name);
}

IconButton::~IconButton() = default;

void IconButton::SetIcon(const gfx::VectorIcon& icon) {
  icon_ = raw_ref(icon);
  SchedulePaint();
}

void IconButton::SetColor(ui::ColorId color) {
  color_ = color;
  SchedulePaint();
}

void IconButton::SetProminent() {
  prominent_ = true;
  color_ = ui::kColorSysOnPrimary;
  SchedulePaint();
}

gfx::Size IconButton::CalculatePreferredSize(
    const views::SizeBounds& available) const {
  return gfx::Size(kFingerTarget, kFingerTarget);
}

void IconButton::PaintButtonContents(gfx::Canvas* canvas) {
  const auto* colors = GetColorProvider();
  const float shrink = GetState() == STATE_PRESSED ? 0.92f : 1.f;
  if (prominent_) {
    cc::PaintFlags flags;
    flags.setAntiAlias(true);
    flags.setColor(colors->GetColor(ui::kColorSysPrimary));
    canvas->DrawCircle(
        gfx::RectF(GetLocalBounds()).CenterPoint(),
        std::min(width(), height()) / 2.f * shrink, flags);
  }
  const int size = icon_size_ * shrink;
  const SkColor color = colors->GetColor(
      GetEnabled() ? color_ : ui::kColorSysStateDisabled);
  canvas->Save();
  canvas->Translate(
      gfx::Vector2d((width() - size) / 2, (height() - size) / 2));
  gfx::PaintVectorIcon(canvas, *icon_, size, color);
  canvas->Restore();
}

void IconButton::StateChanged(ButtonState old_state) {
  views::Button::StateChanged(old_state);
  SchedulePaint();
}

BEGIN_METADATA(IconButton)
END_METADATA

TabsButton::TabsButton(PressedCallback callback)
    : IconButton(std::move(callback),
                 vector_icons::kAdd2Icon,
                 std::u16string()) {}

TabsButton::~TabsButton() = default;

void TabsButton::SetCount(int count) {
  if (count_ == count) {
    return;
  }
  count_ = count;
  const std::u16string name =
      l10n_util::GetPluralStringFUTF16(
          IDS_TAB_GROUPS_UNNAMED_GROUP_HOVER_CARD_HEADER, count);
  GetViewAccessibility().SetName(name);
  SetTooltipText(name);
  SchedulePaint();
}

void TabsButton::PaintButtonContents(gfx::Canvas* canvas) {
  const float shrink = GetState() == STATE_PRESSED ? 0.92f : 1.f;
  const SkColor paint = GetColorProvider()->GetColor(color());
  gfx::RectF box(GetLocalBounds());
  box.ClampToCenteredSize(gfx::SizeF(20 * shrink, 20 * shrink));
  cc::PaintFlags flags;
  flags.setAntiAlias(true);
  flags.setStyle(cc::PaintFlags::kStroke_Style);
  flags.setStrokeWidth(2);
  flags.setColor(paint);
  canvas->DrawRoundRect(box, 6, flags);
  // A hundred does not fit and does not matter.
  const std::u16string text =
      count_ > 99 ? u"∞" : base::NumberToString16(count_);
  const gfx::FontList font({"Sans"}, gfx::Font::NORMAL, count_ > 9 ? 10 : 12,
                           gfx::Font::Weight::BOLD);
  canvas->DrawStringRectWithFlags(text, font, paint, gfx::ToRoundedRect(box),
                                  gfx::Canvas::TEXT_ALIGN_CENTER);
}

BEGIN_METADATA(TabsButton)
END_METADATA

}  // namespace favor
