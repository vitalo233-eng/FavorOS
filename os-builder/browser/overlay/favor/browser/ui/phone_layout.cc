// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/ui/phone_layout.h"

#include <algorithm>

#include "base/numerics/safe_conversions.h"
#include "chrome/browser/ui/views/bookmarks/bookmark_bar_view.h"
#include "chrome/browser/ui/views/frame/browser_view.h"
#include "chrome/browser/ui/views/tabs/organizer/organizer_tray_view.h"
#include "chrome/browser/ui/views/frame/horizontal_tab_strip_region_view.h"
#include "chrome/browser/ui/views/frame/multi_contents_view.h"
#include "chrome/browser/ui/views/frame/vertical_tab_strip_region_view.h"
#include "chrome/browser/ui/views/infobars/infobar_container_view.h"
#include "chrome/browser/ui/views/side_panel/side_panel.h"
#include "favor/browser/ui/phone_ui.h"
#include "favor/common/phone_geometry.h"
#include "favor/common/window_mode.h"
#include "ui/views/view_utils.h"

namespace favor {

namespace {

// The buttons of a narrow window on a desktop have a strip of their own.
int ButtonStrip(const BrowserLayoutParams& params) {
  return base::ClampCeil(
      std::max(params.leading_exclusion.ContentWithPadding().height(),
               params.trailing_exclusion.ContentWithPadding().height()));
}

}  // namespace

PhoneUi* PhoneLayout::phone_ui() const {
  auto* view = views::AsViewClass<BrowserView>(views().browser_view.get());
  return view ? view->phone_ui() : nullptr;
}

bool PhoneLayout::phone() const {
  return phone_ui() && phone_ui()->active();
}

gfx::Size PhoneLayout::GetMinimumSize(const views::View* host) const {
  // Any window can be made as narrow as a phone; it changes its look then.
  return gfx::Size(kMinimumWindowWidth,
                   phone() ? kPhoneBarZone * 3
                           : BrowserViewTabbedLayoutImpl::GetMinimumSize(host)
                                 .height());
}

void PhoneLayout::DoPreLayoutComputations(const BrowserLayoutParams& params) {
  BrowserViewTabbedLayoutImpl::DoPreLayoutComputations(params);
  if (PhoneUi* ui = phone_ui()) {
    ui->UpdateMode(params.visual_client_area.size(),
                   delegate().IsToolbarVisible());
  }
}

PhoneLayout::ProposedLayout PhoneLayout::CalculateProposedLayout(
    const BrowserLayoutParams& params) const {
  if (!phone()) {
    return BrowserViewTabbedLayoutImpl::CalculateProposedLayout(params);
  }
  const views::View* window = views().browser_view;
  gfx::Rect area = params.visual_client_area;
  ProposedLayout layout;
  auto hide = [&](views::View* view, const views::View* parent) {
    if (IsParentedTo(view, parent)) {
      layout.AddChild(view, gfx::Rect(), false);
    }
  };
  hide(views().horizontal_tab_strip_region_view, window);
  hide(views().vertical_tab_strip_region_view, window);
  hide(views().vertical_tab_strip_background_blur_backdrop, window);
  hide(views().vertical_tab_strip_top_corner, window);
  hide(views().vertical_tab_strip_bottom_corner, window);
  hide(views().organizer_tray, window);
  hide(views().main_shadow_overlay, window);
  hide(views().top_container_separator, window);
  hide(views().bookmark_bar, window);
  hide(views().side_panel_content_transition_scrim, window);
  if (IsParentedTo(views().window_scrim, window)) {
    layout.AddChild(views().window_scrim, area);
  }

  area.Inset(gfx::Insets::TLBR(ButtonStrip(params), 0, 0, 0));

  if (IsParentedTo(views().main_background_region, window)) {
    layout.AddChild(views().main_background_region, area, true);
  }
  if (IsParentedTo(views().infobar_container, window)) {
    const bool visible = delegate().IsInfobarVisible();
    const int height =
        visible ? views().infobar_container->GetPreferredSize().height() : 0;
    layout.AddChild(views().infobar_container,
                    gfx::Rect(area.x(), area.y(), area.width(), height),
                    visible);
    area.Inset(gfx::Insets::TLBR(height, 0, 0, 0));
  }
  const gfx::Rect bar = phone_ui()->BarBounds(area);
  if (IsParentedTo(views().top_container, window)) {
    layout.AddChild(views().top_container, bar, !bar.IsEmpty());
  }
  gfx::Rect page = area;
  page.Inset(gfx::Insets::TLBR(0, 0, phone_ui()->PageInset(), 0));
  layout.AddChild(views().multi_contents_view, page);
  // A side panel has no side here: it covers the page.
  if (IsParentedTo(views().side_panel, window)) {
    layout.AddChild(views().side_panel,
                    views().side_panel->GetVisible() ? page : gfx::Rect());
  }
  return layout;
}

void PhoneLayout::ConfigureTopContainerBackground(
    const BrowserLayoutParams& params,
    CustomCornersBackground* background) {
  if (phone()) {
    background->SetVisible(false);
    return;
  }
  BrowserViewTabbedLayoutImpl::ConfigureTopContainerBackground(params,
                                                               background);
}

void PhoneLayout::DoPostLayoutVisualAdjustments(
    const BrowserLayoutParams& params) {
  if (!phone()) {
    BrowserViewTabbedLayoutImpl::DoPostLayoutVisualAdjustments(params);
    if (PhoneUi* ui = phone_ui()) {
      ui->AfterLayout(params.visual_client_area, ButtonStrip(params));
    }
    return;
  }
  views().multi_contents_view->SetTargetContentBounds(std::nullopt);
  gfx::Rect area = params.visual_client_area;
  phone_ui()->AfterLayout(area, ButtonStrip(params));
}

}  // namespace favor
