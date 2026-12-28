// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/ui/phone_ui.h"

#include <algorithm>
#include <cmath>
#include <tuple>
#include <utility>

#include "base/functional/bind.h"
#include "base/task/bind_post_task.h"
#include "cc/input/browser_controls_offset_tag_modifications.h"
#include "cc/input/browser_controls_state.h"
#include "cc/paint/paint_flags.h"
#include "chrome/app/vector_icons/vector_icons.h"
#include "chrome/browser/ui/browser_element_identifiers.h"
#include "chrome/browser/ui/browser_window/public/browser_window_interface.h"
#include "chrome/browser/ui/tabs/tab_strip_model.h"
#include "chrome/browser/ui/views/frame/browser_view.h"
#include "chrome/browser/ui/views/frame/custom_corners_background.h"
#include "chrome/browser/ui/views/frame/multi_contents_view.h"
#include "chrome/browser/ui/views/frame/toolbar_button_provider.h"
#include "chrome/browser/ui/views/frame/top_container_view.h"
#include "chrome/browser/ui/views/location_bar/location_bar_view.h"
#include "chrome/browser/ui/views/toolbar/toolbar_button.h"
#include "chrome/browser/ui/views/toolbar/toolbar_view.h"
#include "chrome/grit/branded_strings.h"
#include "components/viz/common/frame_sinks/copy_output_result.h"
#include "content/public/browser/navigation_handle.h"
#include "content/public/browser/render_frame_host.h"
#include "content/public/browser/render_view_host.h"
#include "content/public/browser/render_widget_host.h"
#include "content/public/browser/render_widget_host_view.h"
#include "content/public/browser/web_contents.h"
#include "favor/browser/mobile_site.h"
#include "favor/browser/system_state.h"
#include "favor/browser/ui/menu_sheet_view.h"
#include "favor/browser/ui/phone_buttons.h"
#include "favor/browser/ui/tab_grid_view.h"
#include "favor/common/phone_geometry.h"
#include "ui/aura/window.h"
#include "ui/base/l10n/l10n_util.h"
#include "ui/base/metadata/metadata_header_macros.h"
#include "ui/base/metadata/metadata_impl_macros.h"
#include "ui/base/pointer/touch_ui_controller.h"
#include "ui/color/color_id.h"
#include "ui/compositor/layer.h"
#include "ui/compositor/layer_solid_color.h"
#include "ui/events/event.h"
#include "ui/gfx/canvas.h"
#include "ui/gfx/geometry/rounded_corners_f.h"
#include "ui/views/background.h"
#include "ui/views/border.h"
#include "ui/views/controls/native/native_view_host.h"
#include "ui/views/view_class_properties.h"
#include "ui/views/widget/widget.h"

namespace favor {

namespace {

constexpr float kSwipeStart = 26;

// The page darkens under the address and a tap on it goes back to the page.
class AddressScrim : public views::View {
  METADATA_HEADER(AddressScrim, views::View)

 public:
  explicit AddressScrim(base::RepeatingClosure pressed)
      : pressed_(std::move(pressed)) {
    SetPaintToLayer(ui::LAYER_SOLID_COLOR);
    layer()->AsSolidColor()->SetColor(SkColors::kBlack);
    layer()->SetOpacity(0);
    SetVisible(false);
  }

  bool OnMousePressed(const ui::MouseEvent& event) override {
    pressed_.Run();
    return true;
  }
  void OnGestureEvent(ui::GestureEvent* event) override {
    if (event->type() == ui::EventType::kGestureTap) {
      pressed_.Run();
    }
    event->SetHandled();
  }

 private:
  base::RepeatingClosure pressed_;
};

BEGIN_METADATA(AddressScrim)
END_METADATA

// The body of the capsule: a tint over the blurred page and a thin edge that
// catches the light.
class GlassView : public views::View {
  METADATA_HEADER(GlassView, views::View)

 public:
  GlassView() { SetCanProcessEventsWithinSubtree(false); }

  void OnPaint(gfx::Canvas* canvas) override {
    const auto* colors = GetColorProvider();
    gfx::RectF body(GetLocalBounds());
    cc::PaintFlags flags;
    flags.setAntiAlias(true);
    flags.setColor(
        SkColorSetA(colors->GetColor(ui::kColorSysSurface3), 0xD6));
    canvas->DrawRoundRect(body, kPhoneBarHeight / 2, flags);
    body.Inset(0.5f);
    flags.setStyle(cc::PaintFlags::kStroke_Style);
    flags.setStrokeWidth(1);
    flags.setColor(SkColorSetA(colors->GetColor(ui::kColorSysOutline), 0x50));
    canvas->DrawRoundRect(body, kPhoneBarHeight / 2 - 0.5f, flags);
  }
  void OnThemeChanged() override {
    views::View::OnThemeChanged();
    SchedulePaint();
  }
};

BEGIN_METADATA(GlassView)
END_METADATA

ToolbarButton* BackButton(ToolbarView* toolbar) {
  return static_cast<ToolbarButtonProvider*>(toolbar)->GetBackButton();
}

views::View* AppMenuButtonOf(ToolbarView* toolbar) {
  for (views::View* child : toolbar->children()) {
    if (child->GetProperty(views::kElementIdentifierKey) ==
        kToolbarAppMenuButtonElementId) {
      return child;
    }
  }
  return nullptr;
}

}  // namespace

PhoneUi::PhoneUi(BrowserView* browser_view)
    : browser_view_(browser_view), toolbar_(browser_view->toolbar()) {
  views::View* top = browser_view_->top_container();
  auto closed = base::BindRepeating(&PhoneUi::UpdatePageEvents,
                                    base::Unretained(this));

  underlay_ = browser_view_->AddChildViewAt(std::make_unique<views::View>(), 1);
  underlay_->SetVisible(false);
  scrim_ = browser_view_->AddChildView(
      std::make_unique<AddressScrim>(base::BindRepeating(
          [](PhoneUi* ui) {
            if (ui->web_contents()) {
              ui->web_contents()->Focus();
            }
          },
          base::Unretained(this))));

  glass_ = top->AddChildViewAt(std::make_unique<GlassView>(), 0);
  glass_->SetVisible(false);

  toolbar_->SetLayoutOverride(base::BindRepeating(&PhoneUi::LayOutToolbar,
                                                  base::Unretained(this)));

  tabs_button_ = toolbar_->AddChildView(std::make_unique<TabsButton>(
      base::BindRepeating(&PhoneUi::OpenTabs, base::Unretained(this))));
  menu_button_ = toolbar_->AddChildView(std::make_unique<IconButton>(
      base::BindRepeating(&PhoneUi::OpenMenu, base::Unretained(this)),
      kBrowserToolsChromeRefreshOldIcon,
      l10n_util::GetStringUTF16(IDS_APPMENU_TOOLTIP)));
  for (views::View* button :
       {static_cast<views::View*>(tabs_button_),
        static_cast<views::View*>(menu_button_)}) {
    button->SetProperty(views::kViewIgnoredByLayoutKey, true);
    button->SetVisible(false);
  }

  // On a tablet it stands before the menu.
  if (views::View* menu = AppMenuButtonOf(toolbar_)) {
    if (std::optional<size_t> place = toolbar_->GetIndexOf(menu)) {
      toolbar_->ReorderChildView(tabs_button_, *place);
    }
  }

  BrowserWindowInterface* browser = browser_view_->browser();
  tabs_ = browser_view_->AddChildView(
      std::make_unique<TabGridView>(browser, closed));
  menu_ = browser_view_->AddChildView(
      std::make_unique<MenuSheetView>(browser, closed));

  bar_place_ = std::make_unique<Spring>(
      top, 1,
      base::BindRepeating([](PhoneUi* ui, float) { ui->MoveBar(); },
                          base::Unretained(this)));
  bar_shown_ = std::make_unique<Spring>(
      top, 1,
      base::BindRepeating([](PhoneUi* ui, float) { ui->MoveBar(); },
                          base::Unretained(this)));
  page_shift_ = std::make_unique<Spring>(
      top, 0,
      base::BindRepeating(&PhoneUi::MovePage, base::Unretained(this)));
  address_scrim_ = std::make_unique<Spring>(
      top, 0,
      base::BindRepeating(
          [](views::View* scrim, float value) {
            scrim->layer()->SetOpacity(std::clamp(value, 0.f, 1.f) * 0.4f);
            scrim->SetVisible(value > 0.01f);
          },
          scrim_.get()));

  toolbar_->AddPreTargetHandler(this);
  browser->GetTabStripModel()->AddObserver(this);
  if (LocationBar* bar = browser_view_->GetLocationBar()) {
    location_bar_.Observe(bar);
  }
  auto relayout = base::BindRepeating(
      [](BrowserView* view) { view->InvalidateLayout(); },
      base::Unretained(browser_view));
  SystemState::Get()->Start();
  system_subscription_ = SystemState::Get()->OnChange(relayout);
  touch_subscription_ =
      ui::TouchUiController::Get()->RegisterCallback(relayout);
}

PhoneUi::~PhoneUi() {
  browser_view_->browser()->GetTabStripModel()->RemoveObserver(this);
  toolbar_->RemovePreTargetHandler(this);
  toolbar_->SetLayoutOverride({});
  // The views go with the window; what they call here must be gone first.
  bar_place_.reset();
  bar_shown_.reset();
  page_shift_.reset();
  address_scrim_.reset();
}

void PhoneUi::UpdateMode(const gfx::Size& window, bool toolbar_visible) {
  const bool touch = SystemState::Get()->tablet_mode() ||
                     ui::TouchUiController::Get()->touch_ui();
  const bool was_active = active();
  const bool was_visible = toolbar_visible_;
  toolbar_visible_ = toolbar_visible;
  const WindowMode was = mode_;
  mode_ = ChooseWindowMode(window.width(), window.height(), touch, mode_);
  if (mode_ != was) {
    tabs_->Dismiss();
    PlaceTabsButton();
  }
  if (active() != was_active) {
    active() ? Enter() : Leave();
  } else if (active() && was_visible != toolbar_visible) {
    SynchronizePage();
  }
}

void PhoneUi::PlaceTabsButton() {
  tabs_button_->SetProperty(views::kViewIgnoredByLayoutKey,
                            mode_ != WindowMode::kTablet);
  tabs_button_->SetVisible(mode_ != WindowMode::kDesktop);
  tabs_button_->SetCount(browser_view_->browser()->GetTabStripModel()->count());
}

void PhoneUi::Enter() {
  views::View* top = browser_view_->top_container();
  // Above the page: its window is a layer as well.
  top->SetPaintToLayer();
  top->layer()->SetFillsBoundsOpaquely(false);
  top->layer()->SetRoundedCornerRadius(
      gfx::RoundedCornersF(kPhoneBarHeight / 2));
  top->layer()->SetBackgroundBlur(28);
  const size_t after_scrim =
      browser_view_->GetIndexOf(scrim_.get()).value_or(0);
  browser_view_->ReorderChildView(top, after_scrim);
  toolbar_->background()->AsA<CustomCornersBackground>()->SetVisible(false);
  glass_->SetVisible(true);
  underlay_->SetVisible(true);
  menu_button_->SetVisible(true);
  last_bar_ = gfx::Rect();
  UpdateUnderlay();
  ApplyToTabs();
  ShowBar(/*animate=*/false);
  SynchronizePage();
  // The capsule rises from the lower edge.
  bar_shown_->Set(0);
  bar_shown_->To(1);
}

void PhoneUi::Leave() {
  menu_->Dismiss();
  page_shift_->Set(0);
  address_scrim_->Set(0);
  bar_shown_->Set(1);
  bar_place_->Set(1);
  views::View* top = browser_view_->top_container();
  top->DestroyLayer();
  glass_->SetVisible(false);
  browser_view_->ReorderChildView(top, 1);
  toolbar_->background()->AsA<CustomCornersBackground>()->SetVisible(true);
  underlay_->SetVisible(false);
  menu_button_->SetVisible(false);
  shown_ratio_ = 1;
  shrink_page_ = true;
  sliding_ = false;
  scrolling_ = false;
  ApplyToTabs();
  SynchronizePage();
  toolbar_->InvalidateLayout();
}

void PhoneUi::ApplyToTabs() {
  TabStripModel* model = browser_view_->browser()->GetTabStripModel();
  for (int i = 0; i < model->count(); ++i) {
    content::WebContents* contents = model->GetWebContentsAt(i);
    MobileSite::CreateForWebContents(contents);
    MobileSite::FromWebContents(contents)->SetPhone(active());
  }
}

gfx::Rect PhoneUi::BarBounds(const gfx::Rect& area) const {
  if (!toolbar_visible_) {
    return gfx::Rect(area.x(), area.bottom(), area.width(), 0);
  }
  const int width = std::min(area.width() - 2 * kPhoneBarSide, 560);
  const int x = area.x() + (area.width() - width) / 2;
  // The keyboard takes the lower half: the address goes up, its suggestions
  // hang below it.
  const int y = address_focused_
                    ? area.y() + kPhoneBarBottom
                    : area.bottom() - kPhoneBarBottom - kPhoneBarHeight;
  return gfx::Rect(x, y, width, kPhoneBarHeight);
}

int PhoneUi::PageInset() const {
  return toolbar_visible_ && shrink_page_ ? kPhoneBarZone : 0;
}

int PhoneUi::GetBottomControlsHeight() const {
  return active() && toolbar_visible_ ? kPhoneBarZone : 0;
}

void PhoneUi::AfterLayout(const gfx::Rect& area, int strip) {
  gfx::Rect cards = area;
  cards.Inset(gfx::Insets::TLBR(strip, 0, 0, 0));
  tabs_->SetBoundsRect(cards);
  if (!active()) {
    return;
  }
  const gfx::Rect window = browser_view_->GetLocalBounds();
  underlay_->SetBoundsRect(area);
  scrim_->SetBoundsRect(area);
  menu_->SetBoundsRect(window);

  const gfx::Rect bar = browser_view_->top_container()->bounds();
  glass_->SetBoundsRect(gfx::Rect(bar.size()));
  toolbar_->SetVisible(toolbar_visible_);
  toolbar_->SetBoundsRect(gfx::Rect(bar.size()));
  // From where it is to where it belongs.
  if (!last_bar_.IsEmpty() && last_bar_.y() != bar.y() &&
      last_bar_.width() == bar.width() && !bar.IsEmpty()) {
    bar_from_ = last_bar_.y() - bar.y();
    bar_place_->Set(0);
    bar_place_->To(1);
  }
  if (!bar.IsEmpty()) {
    last_bar_ = bar;
  }
  MoveBar();
  UpdatePageEvents();
}

bool PhoneUi::LayOutToolbar() {
  if (!active()) {
    return false;
  }
  const int height = toolbar_->height();
  const int top = (height - kFingerTarget) / 2;
  const int side = 6;
  int left = side;
  int right = toolbar_->width() - side;
  gfx::Rect back, tabs, menu;
  if (!address_focused_) {
    menu = gfx::Rect(right - kFingerTarget, top, kFingerTarget, kFingerTarget);
    tabs = gfx::Rect(menu.x() - kFingerTarget, top, kFingerTarget,
                     kFingerTarget);
    right = tabs.x() - 2;
    ToolbarButton* button = BackButton(toolbar_);
    if (button && button->GetEnabled()) {
      back = gfx::Rect(left, top, kFingerTarget, kFingerTarget);
      left = back.right() + 2;
    }
  }
  const int address_height = 40;
  const gfx::Rect address(left, (height - address_height) / 2,
                          std::max(0, right - left), address_height);
  for (views::View* child : toolbar_->children()) {
    gfx::Rect bounds;
    if (child == BackButton(toolbar_)) {
      bounds = back;
    } else if (child == toolbar_->location_bar_view()) {
      bounds = address;
    } else if (child == tabs_button_) {
      bounds = tabs;
    } else if (child == menu_button_) {
      bounds = menu;
    }
    // The rest of the desktop toolbar keeps its state and takes no room.
    child->SetBoundsRect(toolbar_->GetMirroredRect(bounds));
  }
  return true;
}

void PhoneUi::MoveBar() {
  views::View* top = browser_view_->top_container();
  if (!active() || !top->layer()) {
    return;
  }
  const float hidden = (1 - shown_ratio_) + (1 - bar_shown_->value());
  gfx::Transform move;
  move.Translate(0, bar_from_ * (1 - bar_place_->value()) +
                        hidden * (kPhoneBarZone + 4));
  top->layer()->SetTransform(move);
}

void PhoneUi::UpdateUnderlay() {
  if (!active()) {
    return;
  }
  // The strip below the page has the colour of the page, so the capsule lies
  // on it and not on a plate.
  std::optional<SkColor> color =
      web_contents() ? web_contents()->GetBackgroundColor() : std::nullopt;
  if (color) {
    underlay_->SetBackground(
        views::CreateSolidBackground(SkColorSetA(*color, SK_AlphaOPAQUE)));
  } else {
    underlay_->SetBackground(views::CreateSolidBackground(ui::kColorSysSurface));
  }
}

gfx::Rect PhoneUi::PageBounds() const {
  views::View* page = browser_view_->multi_contents_view();
  gfx::Rect bounds = page->GetLocalBounds();
  return views::View::ConvertRectToTarget(page, tabs_, bounds);
}

void PhoneUi::OpenTabs() {
  if (mode_ == WindowMode::kDesktop || tabs_->open() || opening_tabs_) {
    return;
  }
  content::RenderWidgetHostView* view =
      web_contents() ? web_contents()->GetRenderWidgetHostView() : nullptr;
  if (!view || !view->IsSurfaceAvailableForCopy()) {
    ShowTabs(gfx::ImageSkia());
    return;
  }
  // A sharp picture of the page as it is now: it is what shrinks into the card.
  opening_tabs_ = true;
  view->CopyFromSurface(
      gfx::Rect(), gfx::Size(), base::Milliseconds(80),
      base::BindPostTaskToCurrentDefault(base::BindOnce(
          [](base::WeakPtr<PhoneUi> ui,
             const content::CopyFromSurfaceResult& result) {
            if (ui) {
              ui->opening_tabs_ = false;
              ui->ShowTabs(result.has_value() && !result->bitmap.drawsNothing()
                               ? gfx::ImageSkia::CreateFrom1xBitmap(
                                     result->bitmap)
                               : gfx::ImageSkia());
            }
          },
          weak_factory_.GetWeakPtr())));
}

void PhoneUi::ShowTabs(gfx::ImageSkia snapshot) {
  if (mode_ == WindowMode::kDesktop) {
    return;
  }
  menu_->Dismiss();
  tabs_->Open(PageBounds(), snapshot);
  UpdatePageEvents();
}

views::View* PhoneUi::tabs_button_for_testing() {
  return tabs_button_;
}

bool PhoneUi::moving_for_testing() const {
  return bar_place_->moving() || bar_shown_->moving();
}

void PhoneUi::OpenMenu() {
  if (!active()) {
    return;
  }
  menu_->Open();
  UpdatePageEvents();
}

void PhoneUi::UpdatePageEvents() {
  const bool covered =
      tabs_->GetVisible() ||
      (active() && (menu_->GetVisible() || address_focused_));
  for (views::NativeViewHost* host :
       browser_view_->GetNativeViewHostsForTopControlsSlide()) {
    if (gfx::NativeView window = host->GetNativeViewContainer()) {
      window->SetEventTargetingPolicy(
          covered ? aura::EventTargetingPolicy::kNone
                  : aura::EventTargetingPolicy::kTargetAndDescendants);
    }
  }
}

// ---------------------------------------------------------------------------
// The bar and the scrolling of the page.

bool PhoneUi::IsEnabled() const {
  return false;
}

float PhoneUi::GetShownRatio() const {
  return shown_ratio_;
}

void PhoneUi::SetShownRatio(content::WebContents* contents, float ratio) {
  if (!active() || contents != web_contents() || ratio == shown_ratio_) {
    return;
  }
  shown_ratio_ = std::clamp(ratio, 0.f, 1.f);
  SettleBar();
}

void PhoneUi::OnBrowserFullscreenStateWillChange(bool fullscreen) {}

bool PhoneUi::DoBrowserControlsShrinkRendererSize(
    const content::WebContents* contents) const {
  return active() && toolbar_visible_ && shrink_page_;
}

void PhoneUi::SetTopControlsGestureScrollInProgress(bool in_progress) {
  if (scrolling_ == in_progress) {
    return;
  }
  scrolling_ = in_progress;
  if (active() && !scrolling_) {
    SettleBar();
  }
}

bool PhoneUi::IsTopControlsGestureScrollInProgress() const {
  return active() && scrolling_;
}

bool PhoneUi::IsTopControlsSlidingInProgress() const {
  return active() && sliding_;
}

void PhoneUi::SettleBar() {
  const bool at_end = shown_ratio_ == 0 || shown_ratio_ == 1;
  // The page is laid out anew twice in a slide, before it and after it; in
  // between only the layer of the bar moves.
  const bool sliding = scrolling_ ? sliding_ || !at_end : !at_end;
  const bool shrink = !sliding && shown_ratio_ == 1;
  sliding_ = sliding;
  if (shrink != shrink_page_) {
    shrink_page_ = shrink;
    browser_view_->InvalidateLayout();
    browser_view_->DeprecatedLayoutImmediately();
  }
  MoveBar();
}

void PhoneUi::ShowBar(bool animate) {
  if (!web_contents()) {
    return;
  }
  const bool fixed = !active() || address_focused_;
  web_contents()->UpdateBrowserControlsState(
      fixed ? cc::BrowserControlsState::kShown
            : cc::BrowserControlsState::kBoth,
      cc::BrowserControlsState::kShown, animate, std::nullopt);
}

void PhoneUi::SynchronizePage() {
  if (!web_contents() || !web_contents()->GetPrimaryMainFrame()) {
    return;
  }
  if (content::RenderWidgetHost* widget =
          web_contents()->GetPrimaryMainFrame()->GetRenderWidgetHost()) {
    widget->SynchronizeVisualProperties();
  }
}

// ---------------------------------------------------------------------------
// Tabs and the page.

void PhoneUi::OnTabStripModelChanged(TabStripModel* model,
                                     const TabStripModelChange& change,
                                     const TabStripSelectionChange& selection) {
  tabs_button_->SetCount(model->count());
  if (change.type() == TabStripModelChange::kInserted) {
    for (const auto& contents : change.GetInsert()->contents) {
      MobileSite::CreateForWebContents(contents.contents);
      MobileSite::FromWebContents(contents.contents)->SetPhone(active());
    }
  } else if (change.type() == TabStripModelChange::kReplaced) {
    MobileSite::CreateForWebContents(change.GetReplace()->new_contents);
    MobileSite::FromWebContents(change.GetReplace()->new_contents)
        ->SetPhone(active());
  }
  if (web_contents() == selection.new_contents) {
    return;
  }
  Observe(selection.new_contents);
  scrolling_ = false;
  shown_ratio_ = 1;
  if (active() && web_contents()) {
    ShowBar(/*animate=*/false);
    SettleBar();
    SynchronizePage();
    UpdateUnderlay();
    toolbar_->InvalidateLayout();
  }
}

void PhoneUi::DidFinishNavigation(content::NavigationHandle* handle) {
  if (active() && handle->IsInPrimaryMainFrame() && handle->HasCommitted()) {
    ShowBar(/*animate=*/true);
    // The arrow back appears with the first step.
    toolbar_->InvalidateLayout();
  }
}

void PhoneUi::PrimaryMainFrameRenderProcessGone(
    base::TerminationStatus status) {
  scrolling_ = false;
  SetShownRatio(web_contents(), 1);
}

void PhoneUi::OnBackgroundColorChanged() {
  UpdateUnderlay();
}

void PhoneUi::OnLocationBarFocusChanged() {
  LocationBar* bar = location_bar_.GetSource();
  const bool focused = bar && bar->IsFocusWithin();
  if (address_focused_ == focused) {
    return;
  }
  address_focused_ = focused;
  if (!active()) {
    return;
  }
  ShowBar(/*animate=*/false);
  scrolling_ = false;
  if (shown_ratio_ != 1) {
    shown_ratio_ = 1;
    SettleBar();
  }
  address_scrim_->To(focused ? 1 : 0);
  toolbar_->InvalidateLayout();
  browser_view_->InvalidateLayout();
}

// ---------------------------------------------------------------------------
// Swipes of the bar: sideways to the next tab, up to all of them.

void PhoneUi::OnGestureEvent(ui::GestureEvent* event) {
  if (!active() || address_focused_) {
    return;
  }
  const ui::GestureEventDetails& details = event->details();
  switch (event->type()) {
    case ui::EventType::kGestureScrollBegin:
      swipe_distance_ = 0;
      if (std::abs(details.scroll_x_hint()) > std::abs(details.scroll_y_hint())) {
        swipe_ = Swipe::kSideways;
      } else {
        swipe_ = details.scroll_y_hint() < 0 ? Swipe::kUp : Swipe::kIgnored;
      }
      event->SetHandled();
      event->StopPropagation();
      return;
    case ui::EventType::kGestureScrollUpdate:
      if (swipe_ == Swipe::kSideways) {
        swipe_distance_ += details.scroll_x();
        TabStripModel* model = browser_view_->browser()->GetTabStripModel();
        const int next = model->active_index() + (swipe_distance_ < 0 ? 1 : -1);
        const float width = browser_view_->width();
        page_shift_->Set(model->ContainsIndex(next)
                             ? swipe_distance_
                             : RubberBand(swipe_distance_, width / 4));
      } else if (swipe_ == Swipe::kUp) {
        swipe_distance_ += details.scroll_y();
        if (swipe_distance_ < -kSwipeStart) {
          swipe_ = Swipe::kIgnored;
          OpenTabs();
        }
      }
      event->SetHandled();
      event->StopPropagation();
      return;
    case ui::EventType::kScrollFlingStart:
    case ui::EventType::kGestureScrollEnd: {
      if (swipe_ == Swipe::kSideways) {
        const float speed = event->type() == ui::EventType::kScrollFlingStart
                                ? details.velocity_x()
                                : 0;
        const int step = swipe_distance_ < 0 ? 1 : -1;
        TabStripModel* model = browser_view_->browser()->GetTabStripModel();
        if (model->ContainsIndex(model->active_index() + step) &&
            SwipeCompletes(swipe_distance_, speed, browser_view_->width())) {
          SwitchTab(step, speed);
        } else {
          page_shift_->To(0, speed);
        }
      }
      swipe_ = Swipe::kNone;
      event->SetHandled();
      event->StopPropagation();
      return;
    }
    default:
      return;
  }
}

void PhoneUi::SwitchTab(int step, float velocity) {
  const float width = browser_view_->width();
  // The old page leaves to the side of the finger, the new one follows it in.
  page_shift_->To(
      -step * width, velocity,
      base::BindOnce(
          [](base::WeakPtr<PhoneUi> ui, int step, float width) {
            if (!ui) {
              return;
            }
            TabStripModel* model =
                ui->browser_view_->browser()->GetTabStripModel();
            const int next = model->active_index() + step;
            if (model->ContainsIndex(next)) {
              model->ActivateTabAt(
                  next,
                  TabStripUserGestureDetails(
                      TabStripUserGestureDetails::GestureType::kTouch));
              ui->page_shift_->Set(step * width);
            }
            ui->page_shift_->To(0);
          },
          weak_factory_.GetWeakPtr(), step, width));
}

void PhoneUi::MovePage(float x) {
  gfx::Transform move;
  move.Translate(x, 0);
  for (views::NativeViewHost* host :
       browser_view_->GetNativeViewHostsForTopControlsSlide()) {
    if (gfx::NativeView window = host->GetNativeViewContainer()) {
      window->layer()->SetTransform(move);
    }
  }
}

}  // namespace favor
