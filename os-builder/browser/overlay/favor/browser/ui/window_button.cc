// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/ui/window_button.h"

#include "cc/paint/paint_flags.h"
#include "cc/paint/paint_canvas.h"
#include "third_party/skia/include/core/SkPathBuilder.h"
#include "ui/base/hit_test.h"
#include "ui/base/metadata/metadata_impl_macros.h"
#include "ui/gfx/animation/tween.h"
#include "ui/gfx/canvas.h"
#include "ui/gfx/color_utils.h"
#include "ui/gfx/geometry/rect_f.h"
#include "ui/gfx/geometry/skia_conversions.h"
#include "ui/native_theme/native_theme.h"
#include "ui/views/animation/ink_drop.h"

namespace favor {

namespace {

constexpr float kCircle = 23;
constexpr float kIcon = 12;
constexpr SkColor kAccent = SkColorSetRGB(0x38, 0xBD, 0xF8);

struct Look {
  SkColor circle;
  SkColor icon;
};

Look AtRest(bool close, bool dark, bool active) {
  if (close) {
    if (dark) {
      return active ? Look{0x38FB7185, 0xF5FDA4AF} : Look{0x16FB7185, 0xD2948690};
    }
    return active ? Look{0x22E11D48, 0xEBBE123C} : Look{0x10E11D48, 0xD2886A74};
  }
  if (dark) {
    return active ? Look{0x1CFFFFFF, 0xEBD8D8E4} : Look{0x0FFFFFFF, 0xEB7A7A86};
  }
  return active ? Look{0x160F172A, 0xEB333F4B} : Look{0x0C0F172A, 0xEB788490};
}

Look Lit(WindowButton::Kind kind, bool pressed, SkColor accent) {
  switch (kind) {
    case WindowButton::Kind::kMinimize:
      return {pressed ? 0xF5D99B0C : 0xEBFBBF24, 0xFF09101D};
    case WindowButton::Kind::kMaximize:
    case WindowButton::Kind::kRestore:
      return {pressed ? color_utils::AlphaBlend(SK_ColorBLACK, accent, 0.2f)
                      : accent,
              color_utils::IsDark(accent) ? SK_ColorWHITE : 0xFF04111F};
    case WindowButton::Kind::kClose:
      return {pressed ? 0xFFD63854 : 0xF5FB5B74, SK_ColorWHITE};
  }
}

// The icons of FavorOS, drawn on a field of 24.
SkPath Shape(WindowButton::Kind kind) {
  SkPathBuilder path;
  switch (kind) {
    case WindowButton::Kind::kMinimize:
      path.moveTo(5, 17.5f).lineTo(19, 17.5f);
      break;
    case WindowButton::Kind::kMaximize:
      path.addRRect(
          SkRRect::MakeRectXY(SkRect::MakeXYWH(4.5f, 4.5f, 15, 15), 2.5f, 2.5f));
      break;
    case WindowButton::Kind::kRestore:
      path.addRRect(
          SkRRect::MakeRectXY(SkRect::MakeXYWH(4, 8, 12, 12), 2, 2));
      path.moveTo(8, 8).lineTo(8, 6);
      path.quadTo(8, 4, 10, 4).lineTo(18, 4).quadTo(20, 4, 20, 6);
      path.lineTo(20, 14).quadTo(20, 16, 18, 16).lineTo(16, 16);
      break;
    case WindowButton::Kind::kClose:
      path.moveTo(6.5f, 6.5f).lineTo(17.5f, 17.5f);
      path.moveTo(17.5f, 6.5f).lineTo(6.5f, 17.5f);
      break;
  }
  return path.detach();
}

views::CaptionButtonIcon IconOf(WindowButton::Kind kind) {
  switch (kind) {
    case WindowButton::Kind::kMinimize:
      return views::CAPTION_BUTTON_ICON_MINIMIZE;
    case WindowButton::Kind::kMaximize:
    case WindowButton::Kind::kRestore:
      return views::CAPTION_BUTTON_ICON_MAXIMIZE_RESTORE;
    case WindowButton::Kind::kClose:
      return views::CAPTION_BUTTON_ICON_CLOSE;
  }
}

}  // namespace

WindowButton::WindowButton(Kind kind, int hit_test_type)
    : views::FrameCaptionButton(PressedCallback(), IconOf(kind), hit_test_type),
      kind_(kind) {
  // The circle itself answers to the pointer.
  views::InkDrop::Get(this)->SetMode(views::InkDropHost::InkDropMode::OFF);
}

WindowButton::~WindowButton() = default;

void WindowButton::PaintButtonContents(gfx::Canvas* canvas) {
  const bool pressed = GetState() == STATE_PRESSED;
  const float lit = pressed ? 1.f
                    : hover_animation().is_animating()
                        ? static_cast<float>(hover_animation().GetCurrentValue())
                    : GetState() == STATE_HOVERED ? 1.f
                                                  : 0.f;
  const SkColor accent = GetNativeTheme()->user_color().value_or(kAccent);
  const Look rest =
      AtRest(kind_ == Kind::kClose, color_utils::IsDark(GetBackgroundColor()),
             GetPaintAsActive());
  const Look hot = Lit(kind_, pressed, SkColorSetA(accent, SK_AlphaOPAQUE));

  const gfx::PointF center = gfx::RectF(GetContentsBounds()).CenterPoint();
  const float scale = pressed ? 0.92f : 1.f;
  cc::PaintFlags flags;
  flags.setAntiAlias(true);
  flags.setColor(gfx::Tween::ColorValueBetween(lit, rest.circle, hot.circle));
  canvas->DrawCircle(center, kCircle / 2 * scale, flags);

  canvas->Save();
  canvas->sk_canvas()->translate(center.x(), center.y());
  canvas->Scale(scale * kIcon / 24, scale * kIcon / 24);
  canvas->sk_canvas()->translate(-12, -12);
  flags.setStyle(cc::PaintFlags::kStroke_Style);
  flags.setStrokeWidth(2.2f);
  flags.setStrokeCap(cc::PaintFlags::kRound_Cap);
  flags.setStrokeJoin(cc::PaintFlags::kRound_Join);
  flags.setColor(gfx::Tween::ColorValueBetween(lit, rest.icon, hot.icon));
  canvas->DrawPath(Shape(kind_), flags);
  canvas->Restore();
}

void WindowButton::StateChanged(ButtonState old_state) {
  views::FrameCaptionButton::StateChanged(old_state);
  SchedulePaint();
}

BEGIN_METADATA(WindowButton)
END_METADATA

}  // namespace favor
