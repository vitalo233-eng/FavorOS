// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_UI_PHONE_UI_H_
#define FAVOR_BROWSER_UI_PHONE_UI_H_

#include <memory>

#include "base/callback_list.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/weak_ptr.h"
#include "base/scoped_observation.h"
#include "chrome/browser/ui/location_bar/location_bar.h"
#include "chrome/browser/ui/tabs/tab_strip_model_observer.h"
#include "chrome/browser/ui/views/frame/top_controls_slide_controller.h"
#include "content/public/browser/web_contents_observer.h"
#include "favor/browser/ui/spring.h"
#include "favor/common/window_mode.h"
#include "ui/events/event_handler.h"
#include "ui/gfx/geometry/rect.h"
#include "ui/gfx/image/image_skia.h"

class BrowserView;
class ToolbarView;

namespace favor {

class IconButton;
class MenuSheetView;
class TabGridView;
class TabsButton;

// The phone look of a browser window. The toolbar of the desktop becomes a
// glass capsule under the thumb with the address, tabs are cards, the menu is
// a sheet. A tablet keeps the toolbar and gets the cards of tabs as well.
// The window decides when: PhoneLayout asks before every layout.
class PhoneUi : public TopControlsSlideController,
                public TabStripModelObserver,
                public content::WebContentsObserver,
                public LocationBar::Observer,
                public ui::EventHandler {
 public:
  explicit PhoneUi(BrowserView* browser_view);
  PhoneUi(const PhoneUi&) = delete;
  PhoneUi& operator=(const PhoneUi&) = delete;
  ~PhoneUi() override;

  bool active() const { return mode_ == WindowMode::kPhone; }
  WindowMode mode() const { return mode_; }

  // Layout asks. `area` is the window without its frame.
  void UpdateMode(const gfx::Size& window, bool toolbar_visible);
  gfx::Rect BarBounds(const gfx::Rect& area) const;
  // How much shorter the page is than the window.
  int PageInset() const;
  // `strip` is the height of the buttons of the window above the page.
  void AfterLayout(const gfx::Rect& area, int strip);
  // Places the children of the toolbar; false when it is a desktop one.
  bool LayOutToolbar();

  // What the page is told: the bar hides while it is scrolled.
  int GetBottomControlsHeight() const;

  void OpenTabs();
  void OpenMenu();
  TabGridView* tabs() { return tabs_; }
  MenuSheetView* menu() { return menu_; }
  views::View* tabs_button_for_testing();
  // Whether the bar is on its way.
  bool moving_for_testing() const;

  // TopControlsSlideController: the bar below does what the one of ChromeOS
  // does above, so to the code that moves the upper one this one is disabled.
  bool IsEnabled() const override;
  float GetShownRatio() const override;
  void SetShownRatio(content::WebContents* contents, float ratio) override;
  void OnBrowserFullscreenStateWillChange(bool fullscreen) override;
  bool DoBrowserControlsShrinkRendererSize(
      const content::WebContents* contents) const override;
  void SetTopControlsGestureScrollInProgress(bool in_progress) override;
  bool IsTopControlsGestureScrollInProgress() const override;
  bool IsTopControlsSlidingInProgress() const override;

  // TabStripModelObserver:
  void OnTabStripModelChanged(
      TabStripModel* model,
      const TabStripModelChange& change,
      const TabStripSelectionChange& selection) override;

  // content::WebContentsObserver, of the active tab:
  void DidFinishNavigation(content::NavigationHandle* handle) override;
  void PrimaryMainFrameRenderProcessGone(
      base::TerminationStatus status) override;
  void OnBackgroundColorChanged() override;

  // LocationBar::Observer:
  void OnLocationBarFocusChanged() override;

  // ui::EventHandler, on the way to the toolbar: swipes of the bar.
  void OnGestureEvent(ui::GestureEvent* event) override;

 private:
  enum class Swipe { kNone, kSideways, kUp, kIgnored };

  void Enter();
  void Leave();
  void ApplyToTabs();
  void ShowBar(bool animate);
  void SettleBar();
  void SynchronizePage();
  // Whether the page or what lies over it gets touches.
  void UpdatePageEvents();
  void MoveBar();
  void MovePage(float x);
  void SwitchTab(int step, float velocity);
  void ShowTabs(gfx::ImageSkia snapshot);
  void UpdateUnderlay();
  // The button of the cards: on a phone and on a tablet.
  void PlaceTabsButton();
  gfx::Rect PageBounds() const;

  const raw_ptr<BrowserView> browser_view_;
  const raw_ptr<ToolbarView> toolbar_;

  WindowMode mode_ = WindowMode::kDesktop;
  bool toolbar_visible_ = true;
  bool address_focused_ = false;

  // The bar and the page while it is scrolled.
  float shown_ratio_ = 1;
  bool shrink_page_ = true;
  bool scrolling_ = false;
  bool sliding_ = false;

  raw_ptr<views::View> underlay_ = nullptr;
  raw_ptr<views::View> scrim_ = nullptr;
  raw_ptr<views::View> glass_ = nullptr;
  raw_ptr<TabsButton> tabs_button_ = nullptr;
  raw_ptr<IconButton> menu_button_ = nullptr;
  raw_ptr<TabGridView> tabs_ = nullptr;
  raw_ptr<MenuSheetView> menu_ = nullptr;

  // Where the bar came from when its place changed: the way still to go.
  float bar_from_ = 0;
  std::unique_ptr<Spring> bar_place_;
  std::unique_ptr<Spring> bar_shown_;
  std::unique_ptr<Spring> page_shift_;
  std::unique_ptr<Spring> address_scrim_;
  gfx::Rect last_bar_;

  Swipe swipe_ = Swipe::kNone;
  float swipe_distance_ = 0;
  bool opening_tabs_ = false;

  base::CallbackListSubscription system_subscription_;
  base::CallbackListSubscription touch_subscription_;
  base::ScopedObservation<LocationBar, LocationBar::Observer> location_bar_{
      this};
  base::WeakPtrFactory<PhoneUi> weak_factory_{this};
};

}  // namespace favor

#endif  // FAVOR_BROWSER_UI_PHONE_UI_H_
