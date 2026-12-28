// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_UI_PHONE_LAYOUT_H_
#define FAVOR_BROWSER_UI_PHONE_LAYOUT_H_

#include "chrome/browser/ui/views/frame/layout/browser_view_tabbed_layout_impl.h"

namespace favor {

class PhoneUi;

// The layout of a normal browser window: Chromium's own one, except that a
// narrow window is laid out as a phone.
class PhoneLayout : public BrowserViewTabbedLayoutImpl {
 public:
  using BrowserViewTabbedLayoutImpl::BrowserViewTabbedLayoutImpl;

 protected:
  gfx::Size GetMinimumSize(const views::View* host) const override;
  void DoPreLayoutComputations(const BrowserLayoutParams& params) override;
  ProposedLayout CalculateProposedLayout(
      const BrowserLayoutParams& params) const override;
  void ConfigureTopContainerBackground(
      const BrowserLayoutParams& params,
      CustomCornersBackground* background) override;
  void DoPostLayoutVisualAdjustments(
      const BrowserLayoutParams& params) override;

 private:
  PhoneUi* phone_ui() const;
  bool phone() const;
};

}  // namespace favor

#endif  // FAVOR_BROWSER_UI_PHONE_LAYOUT_H_
