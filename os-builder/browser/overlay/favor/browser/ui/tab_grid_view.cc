// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/ui/tab_grid_view.h"

#include <algorithm>
#include <cmath>
#include <utility>

#include "base/functional/bind.h"
#include "base/numerics/safe_conversions.h"
#include "base/task/single_thread_task_runner.h"
#include "cc/paint/paint_flags.h"
#include "chrome/app/chrome_command_ids.h"
#include "chrome/browser/ui/browser_commands.h"
#include "chrome/browser/ui/browser_window/public/browser_window_interface.h"
#include "chrome/browser/ui/tab_ui_helper.h"
#include "chrome/browser/ui/tabs/tab_enums.h"
#include "chrome/browser/ui/tabs/tab_strip_model.h"
#include "chrome/browser/ui/thumbnails/thumbnail_image.h"
#include "chrome/browser/ui/thumbnails/thumbnail_tab_helper.h"
#include "chrome/grit/generated_resources.h"
#include "components/strings/grit/components_strings.h"
#include "components/tabs/public/tab_interface.h"
#include "components/vector_icons/vector_icons.h"
#include "content/public/browser/visibility.h"
#include "content/public/browser/web_contents.h"
#include "favor/browser/ui/phone_buttons.h"
#include "ui/base/l10n/l10n_util.h"
#include "ui/base/metadata/metadata_impl_macros.h"
#include "ui/base/models/image_model.h"
#include "ui/color/color_id.h"
#include "ui/color/color_provider.h"
#include "ui/compositor/layer.h"
#include "ui/compositor/layer_solid_color.h"
#include "ui/events/event.h"
#include "ui/gfx/animation/tween.h"
#include "ui/gfx/canvas.h"
#include "ui/gfx/geometry/rounded_corners_f.h"
#include "ui/gfx/geometry/transform_util.h"
#include "ui/gfx/text_elider.h"
#include "ui/views/accessibility/view_accessibility.h"
#include "ui/views/background.h"
#include "ui/views/controls/button/button.h"
#include "ui/views/controls/label.h"
#include "ui/views/controls/scroll_view.h"

namespace favor {

namespace {

constexpr int kCardRadius = 18;
constexpr int kBarSpace = kPhoneBarZone + 8;

}  // namespace

// One tab: icon, title, close button and the upper part of the page.
class TabCard : public views::Button {
  METADATA_HEADER(TabCard, views::Button)

 public:
  TabCard(TabGridView* grid, tabs::TabInterface* tab)
      : views::Button(PressedCallback()),
        grid_(grid),
        tab_(tab),
        swipe_(this, 0, base::BindRepeating(&TabCard::Swiped,
                                            base::Unretained(this))) {
    // The card does not outlive the grid.
    SetCallback(base::BindRepeating(&TabGridView::SelectTab,
                                    base::Unretained(grid),
                                    base::Unretained(this)));
    SetPaintToLayer();
    layer()->SetFillsBoundsOpaquely(false);
    layer()->SetRoundedCornerRadius(gfx::RoundedCornersF(kCardRadius));
    StylePhoneButton(this, kCardRadius);
    title_ = AddChildView(std::make_unique<views::Label>());
    title_->SetHorizontalAlignment(gfx::ALIGN_LEFT);
    title_->SetElideBehavior(gfx::FADE_TAIL);
    title_->SetAutoColorReadabilityEnabled(false);
    title_->SetSubpixelRenderingEnabled(false);
    title_->SetCanProcessEventsWithinSubtree(false);
    close_ = AddChildView(std::make_unique<IconButton>(
        base::BindRepeating(&TabGridView::CloseTab, base::Unretained(grid),
                            base::Unretained(this)),
        vector_icons::kCloseIcon, l10n_util::GetStringUTF16(IDS_ACCNAME_CLOSE),
        16));
    if (TabUIHelper* helper = TabUIHelper::From(tab)) {
      changes_ = helper->AddTabUIChangeCallback(
          base::BindRepeating(&TabCard::Refresh, base::Unretained(this)));
    }
    if (ThumbnailTabHelper* helper = ThumbnailTabHelper::From(tab)) {
      thumbnail_ = helper->thumbnail();
      subscription_ = thumbnail_->Subscribe();
      subscription_->SetUncompressedImageCallback(base::BindRepeating(
          &TabCard::SetPicture, base::Unretained(this)));
      // A hidden page keeps the size of the window it was last seen in.
      content::WebContents* page = tab->GetContents();
      const gfx::Size size = grid->page_size();
      if (!size.IsEmpty() && page->GetVisibility() == content::Visibility::HIDDEN &&
          page->GetSize() != size) {
        page->Resize(gfx::Rect(size));
      }
      thumbnail_->RequestThumbnailImage();
    }
    Refresh();
  }

  ~TabCard() override = default;

  tabs::TabInterface* tab() const { return tab_; }

  // The page as it is now; an older small picture does not replace it.
  void SetSnapshot(gfx::ImageSkia picture) {
    SetPicture(std::move(picture));
    subscription_.reset();
  }

  void SetPicture(gfx::ImageSkia picture) {
    if (!picture.isNull()) {
      picture_ = std::move(picture);
      SchedulePaint();
    }
  }

  void SetActive(bool active) {
    if (active_ != active) {
      active_ = active;
      OnThemeChanged();
      SchedulePaint();
    }
  }

  // Throws the card out of the window, then `gone` runs.
  void FlyAway(float velocity, base::OnceClosure gone) {
    const float way = width() * 1.6f;
    const float side = swipe_.value() < 0 || velocity < 0 ? -1 : 1;
    swipe_.To(side * way, velocity, std::move(gone));
  }

  // views::Button:
  void Layout(PassKey) override {
    title_->SetBounds(36, 0, std::max(0, width() - 36 - kCardHeaderHeight),
                      kCardHeaderHeight);
    // The finger gets the whole corner.
    close_->SetBounds(width() - kFingerTarget, -2, kFingerTarget,
                      kFingerTarget);
  }

  void OnThemeChanged() override {
    views::Button::OnThemeChanged();
    if (const auto* colors = GetColorProvider()) {
      const ui::ColorId text = active_ ? ui::kColorSysOnPrimary
                                       : ui::kColorSysOnSurface;
      title_->SetEnabledColor(text);
      close_->SetColor(text);
      title_->SetBackgroundColor(colors->GetColor(
          active_ ? ui::kColorSysPrimary : ui::kColorSysSurface4));
    }
  }

  void PaintButtonContents(gfx::Canvas* canvas) override {
    const auto* colors = GetColorProvider();
    canvas->FillRect(GetLocalBounds(),
                     colors->GetColor(active_ ? ui::kColorSysPrimary
                                              : ui::kColorSysSurface4));
    if (!icon_.isNull()) {
      canvas->DrawImageInt(icon_, 0, 0, icon_.width(), icon_.height(), 12,
                           (kCardHeaderHeight - 16) / 2, 16, 16, true);
    }
    gfx::Rect page = PageBounds();
    canvas->Save();
    SkPath clip = SkPath::RRect(SkRRect::MakeRectXY(
        gfx::RectToSkRect(page), kCardRadius - 3, kCardRadius - 3));
    canvas->ClipPath(clip, true);
    canvas->FillRect(page, colors->GetColor(ui::kColorSysSurface));
    if (!picture_.isNull() && picture_.width() > 0) {
      // The whole card, from the top of the page.
      const float scale =
          std::max(page.width() / static_cast<float>(picture_.width()),
                   page.height() / static_cast<float>(picture_.height()));
      const int width = std::min<int>(picture_.width(),
                                      std::ceil(page.width() / scale));
      const int height = std::min<int>(picture_.height(),
                                       std::ceil(page.height() / scale));
      canvas->DrawImageInt(picture_, (picture_.width() - width) / 2, 0, width,
                           height, page.x(), page.y(), page.width(),
                           page.height(), true);
    } else if (!icon_.isNull()) {
      const gfx::Point middle = page.CenterPoint();
      canvas->DrawImageInt(icon_, 0, 0, icon_.width(), icon_.height(),
                           middle.x() - 16, middle.y() - 16, 32, 32, true);
    }
    canvas->Restore();
  }

  void OnGestureEvent(ui::GestureEvent* event) override {
    switch (event->type()) {
      case ui::EventType::kGestureScrollBegin:
        if (std::abs(event->details().scroll_x_hint()) <=
            std::abs(event->details().scroll_y_hint())) {
          break;  // The list scrolls.
        }
        SetState(STATE_NORMAL);
        swiping_ = true;
        event->SetHandled();
        return;
      case ui::EventType::kGestureScrollUpdate:
        if (swiping_) {
          swipe_.Set(swipe_.value() + event->details().scroll_x());
          event->SetHandled();
          return;
        }
        break;
      case ui::EventType::kScrollFlingStart:
      case ui::EventType::kGestureScrollEnd:
        if (swiping_) {
          swiping_ = false;
          const float speed = event->type() == ui::EventType::kScrollFlingStart
                                  ? event->details().velocity_x()
                                  : 0;
          if (SwipeCompletes(swipe_.value(), speed, width())) {
            speed_ = speed;
            grid_->CloseTab(this);
          } else {
            swipe_.To(0, speed);
          }
          event->SetHandled();
          return;
        }
        break;
      default:
        break;
    }
    views::Button::OnGestureEvent(event);
  }

  float speed() const { return speed_; }

 private:
  gfx::Rect PageBounds() const {
    return gfx::Rect(3, kCardHeaderHeight, std::max(1, width() - 6),
                     std::max(1, height() - kCardHeaderHeight - 3));
  }

  void Swiped(float x) {
    gfx::Transform move;
    move.Translate(x, 0);
    layer()->SetTransform(move);
    layer()->SetOpacity(
        std::clamp(1.f - std::abs(x) / std::max(1, width()) * 0.7f, 0.f, 1.f));
  }

  void Refresh() {
    TabUIHelper* helper = TabUIHelper::From(tab_);
    if (!helper) {
      return;
    }
    const std::u16string title = helper->GetTitle();
    title_->SetText(title);
    GetViewAccessibility().SetName(
        title.empty() ? l10n_util::GetStringUTF16(IDS_TAB_LOADING_TITLE)
                      : title);
    if (GetWidget()) {
      icon_ = helper->GetFavicon().Rasterize(GetColorProvider());
    }
    SchedulePaint();
  }

  void AddedToWidget() override { Refresh(); }

  const raw_ptr<TabGridView> grid_;
  const raw_ptr<tabs::TabInterface, DanglingUntriaged> tab_;
  raw_ptr<views::Label> title_ = nullptr;
  raw_ptr<IconButton> close_ = nullptr;
  gfx::ImageSkia icon_;
  gfx::ImageSkia picture_;
  bool active_ = false;
  bool swiping_ = false;
  float speed_ = 0;
  Spring swipe_;
  base::CallbackListSubscription changes_;
  scoped_refptr<ThumbnailImage> thumbnail_;
  std::unique_ptr<ThumbnailImage::Subscription> subscription_;
};

BEGIN_METADATA(TabCard)
END_METADATA

TabGridView::TabGridView(BrowserWindowInterface* browser,
                         base::RepeatingClosure closed)
    : browser_(browser),
      model_(browser->GetTabStripModel()),
      closed_(std::move(closed)),
      progress_(this,
                0,
                base::BindRepeating(&TabGridView::Progress,
                                    base::Unretained(this))) {
  SetVisible(false);
  SetPaintToLayer(ui::LAYER_SOLID_COLOR);
  layer()->SetFillsBoundsOpaquely(false);
  layer()->SetMasksToBounds(true);

  scroll_ = AddChildView(std::make_unique<views::ScrollView>(
      views::ScrollView::ScrollWithLayers::kEnabled));
  scroll_->SetBackgroundColor(std::nullopt);
  scroll_->SetDrawOverflowIndicator(false);
  scroll_->SetHorizontalScrollBarMode(
      views::ScrollView::ScrollBarMode::kDisabled);
  scroll_->SetVerticalScrollBarMode(
      views::ScrollView::ScrollBarMode::kHiddenButEnabled);
  canvas_ = scroll_->SetContents(std::make_unique<views::View>());
  bounds_animator_ = std::make_unique<views::BoundsAnimator>(canvas_);
  bounds_animator_->SetAnimationDuration(base::Milliseconds(220));

  auto bar = std::make_unique<views::View>();
  bar->SetPaintToLayer();
  bar->layer()->SetFillsBoundsOpaquely(false);
  bar->layer()->SetRoundedCornerRadius(
      gfx::RoundedCornersF(kPhoneBarHeight / 2));
  bar->layer()->SetBackgroundBlur(24);
  bar_ = AddChildView(std::move(bar));
  auto command = [](BrowserWindowInterface* browser, int id) {
    chrome::ExecuteCommand(browser, id);
  };
  bar_->AddChildView(std::make_unique<IconButton>(
      base::BindRepeating(command, browser, IDC_RESTORE_TAB),
      vector_icons::kHistoryIcon,
      MenuText(IDS_RESTORE_TAB)));
  bar_->AddChildView(std::make_unique<IconButton>(
          base::BindRepeating(&TabGridView::AddTab, base::Unretained(this)),
          vector_icons::kAdd2Icon, l10n_util::GetStringUTF16(IDS_ACCNAME_NEWTAB)))
      ->SetProminent();
  bar_->AddChildView(std::make_unique<IconButton>(
      base::BindRepeating(&TabGridView::Close, base::Unretained(this)),
      vector_icons::kCloseIcon, l10n_util::GetStringUTF16(IDS_DONE)));

  AddAccelerator(ui::Accelerator(ui::VKEY_ESCAPE, ui::EF_NONE));
  AddAccelerator(ui::Accelerator(ui::VKEY_BROWSER_BACK, ui::EF_NONE));
  model_->AddObserver(this);
}

TabGridView::~TabGridView() {
  model_->RemoveObserver(this);
  bounds_animator_.reset();
}

void TabGridView::Open(const gfx::Rect& page, const gfx::ImageSkia& snapshot) {
  if (open_) {
    return;
  }
  open_ = true;
  page_ = page;
  SetVisible(true);
  Rebuild(/*animate=*/false);
  DeprecatedLayoutImmediately();
  if (TabCard* card = ActiveCard()) {
    if (!snapshot.isNull()) {
      card->SetSnapshot(snapshot);
    }
    scroll_->ScrollToOffset(gfx::PointF(
        0, ScrollToCard(geometry_, model_->active_index(), height(), kGridMargin,
                        kBarSpace)));
    card->RequestFocus();
  }
  Progress(progress_.value());
  progress_.To(1);
}

void TabGridView::Close() {
  if (!open_) {
    return;
  }
  open_ = false;
  progress_.To(0, 0,
               base::BindOnce(&TabGridView::Finish, base::Unretained(this)));
}

void TabGridView::Dismiss() {
  open_ = false;
  progress_.Set(0);
  Finish();
}

void TabGridView::Finish() {
  if (open_) {
    return;
  }
  SetVisible(false);
  bounds_animator_->Cancel();
  cards_.clear();
  // This may run inside an event of a card.
  for (views::View* card : views::View::Views(canvas_->children())) {
    base::SingleThreadTaskRunner::GetCurrentDefault()->DeleteSoon(
        FROM_HERE, canvas_->RemoveChildViewT(card));
  }
  closed_.Run();
}

void TabGridView::SelectTab(TabCard* card) {
  const int index = model_->GetIndexOfTab(card->tab());
  if (index != TabStripModel::kNoTab) {
    model_->ActivateTabAt(
        index, TabStripUserGestureDetails(
                   TabStripUserGestureDetails::GestureType::kTouch));
  }
  for (TabCard* other : cards_) {
    other->SetActive(other == card);
  }
  Close();
}

void TabGridView::CloseTab(TabCard* card) {
  // The window outlives its last tab: a phone has no empty desktop to go to.
  if (model_->count() == 1) {
    chrome::ExecuteCommand(browser_, IDC_NEW_TAB);
  }
  card->SetCanProcessEventsWithinSubtree(false);
  card->FlyAway(
      card->speed(),
      base::BindOnce(
          [](base::WeakPtr<TabGridView> grid, tabs::TabInterface* tab) {
            if (!grid) {
              return;
            }
            const int index = grid->model_->GetIndexOfTab(tab);
            if (index != TabStripModel::kNoTab) {
              grid->model_->CloseWebContentsAt(
                  index, TabCloseTypes::CLOSE_USER_GESTURE |
                             TabCloseTypes::CLOSE_CREATE_HISTORICAL_TAB);
            }
          },
          weak_factory_.GetWeakPtr(), base::Unretained(card->tab())));
}

void TabGridView::AddTab() {
  chrome::ExecuteCommand(browser_, IDC_NEW_TAB);
  Close();
}

TabCard* TabGridView::ActiveCard() const {
  tabs::TabInterface* active = model_->GetActiveTab();
  for (TabCard* card : cards_) {
    if (card->tab() == active) {
      return card;
    }
  }
  return nullptr;
}

void TabGridView::OnTabStripModelChanged(
    TabStripModel* model,
    const TabStripModelChange& change,
    const TabStripSelectionChange& selection) {
  if (!GetVisible() || model->empty()) {
    return;
  }
  if (change.type() == TabStripModelChange::kSelectionOnly) {
    for (TabCard* card : cards_) {
      card->SetActive(card->tab() == model->GetActiveTab());
    }
    return;
  }
  Rebuild(/*animate=*/true);
}

void TabGridView::Rebuild(bool animate) {
  std::vector<raw_ptr<TabCard>> old = std::move(cards_);
  cards_.clear();
  for (int i = 0; i < model_->count(); ++i) {
    tabs::TabInterface* tab = model_->GetTabAtIndex(i);
    auto it = std::ranges::find_if(
        old, [tab](TabCard* card) { return card && card->tab() == tab; });
    TabCard* card = nullptr;
    if (it != old.end()) {
      card = *it;
      *it = nullptr;
    } else {
      card = canvas_->AddChildView(std::make_unique<TabCard>(this, tab));
    }
    card->SetActive(tab == model_->GetActiveTab());
    cards_.push_back(card);
  }
  for (raw_ptr<TabCard>& gone : old) {
    if (gone) {
      TabCard* card = gone.ExtractAsDangling();
      bounds_animator_->StopAnimatingView(card);
      base::SingleThreadTaskRunner::GetCurrentDefault()->DeleteSoon(
          FROM_HERE, canvas_->RemoveChildViewT(card));
    }
  }
  PlaceCards(animate);
}

void TabGridView::PlaceCards(bool animate) {
  geometry_ = LayOutTabGrid(width(), page_.size(), cards_.size(), kGridMargin,
                            kBarSpace);
  canvas_->SetSize(
      gfx::Size(width(), std::max(geometry_.content_height, height())));
  for (size_t i = 0; i < cards_.size(); ++i) {
    if (animate && !cards_[i]->bounds().IsEmpty()) {
      bounds_animator_->AnimateViewTo(cards_[i], geometry_.cards[i]);
    } else {
      bounds_animator_->StopAnimatingView(cards_[i]);
      cards_[i]->SetBoundsRect(geometry_.cards[i]);
    }
  }
}

void TabGridView::Progress(float value) {
  if (!GetVisible()) {
    return;
  }
  const float seen = std::clamp(value, 0.f, 1.f);
  if (const auto* colors = GetColorProvider()) {
    layer()->AsSolidColor()->SetColor(SkColor4f::FromColor(
        SkColorSetA(colors->GetColor(ui::kColorSysSurface2),
                    base::ClampRound(255 * seen))));
  }
  bar_->layer()->SetOpacity(seen);
  gfx::Transform rise;
  rise.Translate(0, (1 - value) * kPhoneBarZone);
  bar_->layer()->SetTransform(rise);

  TabCard* active = ActiveCard();
  for (TabCard* card : cards_) {
    if (card == active && !page_.IsEmpty() && card->width() > 0) {
      // From the place of the page to the place of the card: the picture keeps
      // its proportions, the header comes in on top.
      gfx::RectF place(card->bounds());
      place.Offset(0, -scroll_->CurrentOffset().y());
      const float grown = page_.width() / place.width();
      const float scale = grown + (1 - grown) * value;
      const float x = page_.x() + (place.x() - page_.x()) * value;
      const float top = page_.y() - kCardHeaderHeight * grown;
      const float y = top + (place.y() - top) * value;
      gfx::Transform t;
      t.Translate(x - place.x(), y - place.y());
      t.Scale(scale, scale);
      card->layer()->SetTransform(t);
      card->layer()->SetOpacity(std::clamp(value * 4, 0.f, 1.f));
    } else {
      card->layer()->SetTransform(gfx::GetScaleTransform(
          gfx::Rect(card->size()).CenterPoint(), 0.86f + 0.14f * value));
      card->layer()->SetOpacity(seen);
    }
  }
}

void TabGridView::Layout(PassKey) {
  scroll_->SetBoundsRect(GetLocalBounds());
  if (GetVisible() && geometry_.card.width() > 0) {
    PlaceCards(/*animate=*/false);
  }
  const int bar_width = std::min(width() - 2 * kPhoneBarSide, 320);
  bar_->SetBounds((width() - bar_width) / 2,
                  height() - kPhoneBarHeight - kPhoneBarBottom, bar_width,
                  kPhoneBarHeight);
  const int top = (kPhoneBarHeight - kFingerTarget) / 2;
  const auto& buttons = bar_->children();
  buttons[0]->SetBounds(top, top, kFingerTarget, kFingerTarget);
  buttons[1]->SetBounds((bar_width - kFingerTarget) / 2, top, kFingerTarget,
                        kFingerTarget);
  buttons[2]->SetBounds(bar_width - top - kFingerTarget, top, kFingerTarget,
                        kFingerTarget);
}

bool TabGridView::AcceleratorPressed(const ui::Accelerator& accelerator) {
  if (!open_) {
    return false;
  }
  Close();
  return true;
}

void TabGridView::OnThemeChanged() {
  views::View::OnThemeChanged();
  bar_->SetBackground(views::CreateSolidBackground(SkColorSetA(
      GetColorProvider()->GetColor(ui::kColorSysSurface5), 0xD0)));
  Progress(progress_.value());
}

std::vector<TabCard*> TabGridView::cards_for_testing() const {
  return {cards_.begin(), cards_.end()};
}

BEGIN_METADATA(TabGridView)
END_METADATA

}  // namespace favor
