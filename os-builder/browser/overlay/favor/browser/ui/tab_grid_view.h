// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_UI_TAB_GRID_VIEW_H_
#define FAVOR_BROWSER_UI_TAB_GRID_VIEW_H_

#include <memory>
#include <vector>

#include "base/functional/callback.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/weak_ptr.h"
#include "chrome/browser/ui/tabs/tab_strip_model_observer.h"
#include "favor/browser/ui/spring.h"
#include "favor/common/phone_geometry.h"
#include "ui/base/metadata/metadata_header_macros.h"
#include "ui/gfx/image/image_skia.h"
#include "ui/views/animation/bounds_animator.h"
#include "ui/views/view.h"

class BrowserWindowInterface;
class TabStripModel;

namespace views {
class ScrollView;
}

namespace favor {

class TabCard;

// Open tabs as cards with a picture of the page. The page itself shrinks into
// its card when the grid opens and grows out of the chosen one when it closes.
// A card is thrown to the side to close the tab.
class TabGridView : public views::View, public TabStripModelObserver {
  METADATA_HEADER(TabGridView, views::View)

 public:
  // `closed` runs when the grid is gone from the screen.
  TabGridView(BrowserWindowInterface* browser, base::RepeatingClosure closed);
  ~TabGridView() override;

  bool open() const { return open_; }
  // Of the page behind the cards.
  gfx::Size page_size() const { return page_.size(); }
  // `page` is where the page is now, `snapshot` how it looks (may be empty).
  void Open(const gfx::Rect& page, const gfx::ImageSkia& snapshot);
  void Close();

  // Without animation: the window stopped being a phone.
  void Dismiss();

  // For cards.
  void SelectTab(TabCard* card);
  void CloseTab(TabCard* card);

  // views::View:
  void Layout(PassKey) override;
  bool AcceleratorPressed(const ui::Accelerator& accelerator) override;
  void OnThemeChanged() override;

  // TabStripModelObserver:
  void OnTabStripModelChanged(
      TabStripModel* model,
      const TabStripModelChange& change,
      const TabStripSelectionChange& selection) override;

  std::vector<TabCard*> cards_for_testing() const;

 private:
  void Rebuild(bool animate);
  void PlaceCards(bool animate);
  void Progress(float value);
  TabCard* ActiveCard() const;
  void AddTab();
  void Finish();

  const raw_ptr<BrowserWindowInterface> browser_;
  const raw_ptr<TabStripModel> model_;
  base::RepeatingClosure closed_;
  raw_ptr<views::ScrollView> scroll_ = nullptr;
  raw_ptr<views::View> canvas_ = nullptr;
  raw_ptr<views::View> bar_ = nullptr;
  std::vector<raw_ptr<TabCard>> cards_;
  TabGridGeometry geometry_;
  gfx::Rect page_;
  bool open_ = false;
  Spring progress_;
  std::unique_ptr<views::BoundsAnimator> bounds_animator_;
  base::WeakPtrFactory<TabGridView> weak_factory_{this};
};

}  // namespace favor

#endif  // FAVOR_BROWSER_UI_TAB_GRID_VIEW_H_
