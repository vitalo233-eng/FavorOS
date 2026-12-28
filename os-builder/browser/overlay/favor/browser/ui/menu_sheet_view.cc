// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/ui/menu_sheet_view.h"

#include <algorithm>
#include <memory>
#include <utility>

#include "base/functional/bind.h"
#include "base/i18n/number_formatting.h"
#include "base/numerics/safe_conversions.h"
#include "base/task/single_thread_task_runner.h"
#include "chrome/app/chrome_command_ids.h"
#include "chrome/app/vector_icons/vector_icons.h"
#include "chrome/grit/branded_strings.h"
#include "chrome/browser/ui/browser_commands.h"
#include "chrome/browser/ui/browser_window/public/browser_window_interface.h"
#include "chrome/browser/ui/tabs/tab_strip_model.h"
#include "chrome/grit/generated_resources.h"
#include "components/omnibox/browser/vector_icons.h"
#include "components/strings/grit/components_strings.h"
#include "components/vector_icons/vector_icons.h"
#include "components/zoom/zoom_controller.h"
#include "content/public/browser/web_contents.h"
#include "favor/browser/mobile_site.h"
#include "favor/browser/ui/phone_buttons.h"
#include "favor/common/phone_geometry.h"
#include "favor/common/text.h"
#include "ui/base/l10n/l10n_util.h"
#include "ui/base/metadata/metadata_impl_macros.h"
#include "ui/base/models/image_model.h"
#include "ui/color/color_id.h"
#include "ui/color/color_provider.h"
#include "ui/compositor/layer.h"
#include "ui/compositor/layer_solid_color.h"
#include "ui/events/event.h"
#include "ui/gfx/geometry/rounded_corners_f.h"
#include "ui/views/accessibility/view_accessibility.h"
#include "ui/views/background.h"
#include "ui/views/controls/button/toggle_button.h"
#include "ui/views/controls/image_view.h"
#include "ui/views/controls/label.h"
#include "ui/views/controls/scroll_view.h"
#include "ui/views/layout/box_layout.h"
#include "ui/views/layout/box_layout_view.h"
#include "ui/views/layout/fill_layout.h"
#include "ui/views/view_class_properties.h"

namespace favor {

namespace {

constexpr int kRowHeight = 50;
constexpr int kHandleHeight = 22;
constexpr int kSheetRadius = 26;
constexpr int kWidestSheet = 480;

// Icon and text over the whole width.
class SheetRow : public views::Button {
  METADATA_HEADER(SheetRow, views::Button)

 public:
  SheetRow(PressedCallback callback,
           const gfx::VectorIcon& icon,
           const std::u16string& text)
      : views::Button(std::move(callback)) {
    auto* box = SetLayoutManager(std::make_unique<views::BoxLayout>(
        views::BoxLayout::Orientation::kHorizontal, gfx::Insets::VH(0, 14),
        16));
    box->set_cross_axis_alignment(
        views::BoxLayout::CrossAxisAlignment::kCenter);
    auto* image = AddChildView(std::make_unique<views::ImageView>(
        ui::ImageModel::FromVectorIcon(icon, ui::kColorSysOnSurface, 22)));
    image->SetCanProcessEventsWithinSubtree(false);
    auto* label = AddChildView(std::make_unique<views::Label>(text));
    label->SetHorizontalAlignment(gfx::ALIGN_LEFT);
    label->SetFontList(label->font_list().DeriveWithSizeDelta(2));
    label->SetEnabledColor(ui::kColorSysOnSurface);
    label->SetAutoColorReadabilityEnabled(false);
    label->SetSubpixelRenderingEnabled(false);
    label->SetCanProcessEventsWithinSubtree(false);
    box->SetFlexForView(label, 1);
    StylePhoneButton(this, 14);
    GetViewAccessibility().SetName(text);
  }

  gfx::Size CalculatePreferredSize(
      const views::SizeBounds& available) const override {
    return gfx::Size(200, kRowHeight);
  }
};

BEGIN_METADATA(SheetRow)
END_METADATA

content::WebContents* ActivePage(BrowserWindowInterface* browser) {
  return browser->GetTabStripModel()->GetActiveWebContents();
}

}  // namespace

MenuSheetView::MenuSheetView(BrowserWindowInterface* browser,
                             base::RepeatingClosure closed)
    : browser_(browser),
      closed_(std::move(closed)),
      progress_(this,
                0,
                base::BindRepeating(&MenuSheetView::Progress,
                                    base::Unretained(this))) {
  SetVisible(false);
  SetPaintToLayer(ui::LAYER_NOT_DRAWN);
  layer()->SetMasksToBounds(true);
  shade_ = AddChildView(std::make_unique<views::View>());
  shade_->SetPaintToLayer(ui::LAYER_SOLID_COLOR);
  shade_->layer()->AsSolidColor()->SetColor(SkColors::kBlack);
  shade_->SetCanProcessEventsWithinSubtree(false);

  panel_ = AddChildView(std::make_unique<views::View>());
  panel_->SetPaintToLayer();
  panel_->layer()->SetFillsBoundsOpaquely(false);
  panel_->layer()->SetRoundedCornerRadius(
      gfx::RoundedCornersF(kSheetRadius, kSheetRadius, 0, 0));
  panel_->layer()->SetBackgroundBlur(30);
  panel_->GetViewAccessibility().SetRole(ax::mojom::Role::kMenu);
  panel_->GetViewAccessibility().SetName(
      l10n_util::GetStringUTF16(IDS_ACCNAME_APP));
  panel_->AddPreTargetHandler(&pull_);

  auto handle = std::make_unique<views::View>();
  handle->SetBackground(
      views::CreateRoundedRectBackground(ui::kColorSysOutline, 2));
  panel_->AddChildView(std::move(handle));

  scroll_ = panel_->AddChildView(std::make_unique<views::ScrollView>(
      views::ScrollView::ScrollWithLayers::kEnabled));
  scroll_->SetBackgroundColor(std::nullopt);
  scroll_->SetDrawOverflowIndicator(false);
  scroll_->SetHorizontalScrollBarMode(
      views::ScrollView::ScrollBarMode::kDisabled);
  scroll_->SetVerticalScrollBarMode(
      views::ScrollView::ScrollBarMode::kHiddenButEnabled);
  auto rows = std::make_unique<views::BoxLayoutView>();
  rows->SetOrientation(views::BoxLayout::Orientation::kVertical);
  rows->SetInsideBorderInsets(gfx::Insets::TLBR(0, 10, 14, 10));
  rows_ = scroll_->SetContents(std::move(rows));

  AddAccelerator(ui::Accelerator(ui::VKEY_ESCAPE, ui::EF_NONE));
  AddAccelerator(ui::Accelerator(ui::VKEY_BROWSER_BACK, ui::EF_NONE));
}

MenuSheetView::~MenuSheetView() {
  panel_->RemovePreTargetHandler(&pull_);
}

void MenuSheetView::AddRow(const gfx::VectorIcon& icon,
                           const std::u16string& text,
                           base::RepeatingClosure action) {
  rows_->AddChildView(std::make_unique<SheetRow>(
      base::BindRepeating(&MenuSheetView::Run, base::Unretained(this),
                          std::move(action)),
      icon, text));
}

void MenuSheetView::AddCommand(const gfx::VectorIcon& icon,
                               int text,
                               int command) {
  if (!chrome::IsCommandEnabled(browser_, command)) {
    return;
  }
  AddRow(icon, MenuText(text),
         base::BindRepeating(
             [](BrowserWindowInterface* browser, int id) {
               chrome::ExecuteCommand(browser, id);
             },
             browser_, command));
}

void MenuSheetView::Fill() {
  zoom_ = nullptr;
  rows_->RemoveAllChildViews();

  // What a page needs most often, in one row.
  auto quick = std::make_unique<views::BoxLayoutView>();
  quick->SetMainAxisAlignment(views::BoxLayout::MainAxisAlignment::kCenter);
  quick->SetProperty(views::kMarginsKey, gfx::Insets::TLBR(0, 0, 8, 0));
  auto add_quick = [&](const gfx::VectorIcon& icon, int text, int command) {
    auto* button = quick->AddChildView(std::make_unique<IconButton>(
        base::BindRepeating(
            [](MenuSheetView* sheet, int id) {
              sheet->Run(base::BindRepeating(
                  [](BrowserWindowInterface* browser, int command) {
                    chrome::ExecuteCommand(browser, command);
                  },
                  sheet->browser_, id));
            },
            this, command),
        icon, MenuText(text)));
    button->SetEnabled(chrome::IsCommandEnabled(browser_, command));
    button->SetBackground(views::CreateRoundedRectBackground(
        ui::kColorSysStateHoverOnSubtle, kFingerTarget / 2));
    quick->SetFlexForView(button, 1);
    button->SetProperty(views::kMarginsKey, gfx::Insets::VH(0, 4));
  };
  content::WebContents* page = ActivePage(browser_);
  add_quick(vector_icons::kArrowForwardIcon, IDS_ACCNAME_FORWARD, IDC_FORWARD);
  if (page && page->IsLoading()) {
    add_quick(vector_icons::kCloseIcon, IDS_TOOLTIP_STOP, IDC_STOP);
  } else {
    add_quick(vector_icons::kRefreshIcon, IDS_TOOLTIP_RELOAD, IDC_RELOAD);
  }
  add_quick(omnibox::kStarIcon, IDS_BOOKMARK_THIS_TAB, IDC_BOOKMARK_THIS_TAB);
  add_quick(kFindInPageIcon, IDS_FIND, IDC_FIND);
  add_quick(vector_icons::kPrintIcon, IDS_PRINT, IDC_PRINT);
  rows_->AddChildView(std::move(quick));

  AddCommand(vector_icons::kAdd2Icon, IDS_NEW_TAB, IDC_NEW_TAB);
  AddCommand(kIncognitoIcon, IDS_NEW_INCOGNITO_WINDOW,
             IDC_NEW_INCOGNITO_WINDOW);
  AddCommand(kBookmarkManagerIcon, IDS_BOOKMARKS_MENU,
             IDC_SHOW_BOOKMARK_MANAGER);
  AddCommand(vector_icons::kHistoryIcon, IDS_HISTORY_MENU, IDC_SHOW_HISTORY);
  AddCommand(vector_icons::kDownloadIcon, IDS_SHOW_DOWNLOADS,
             IDC_SHOW_DOWNLOADS);
  AddCommand(vector_icons::kExtensionFilledIcon, IDS_SHOW_EXTENSIONS,
             IDC_MANAGE_EXTENSIONS);
  AddCommand(kDevicesIcon, IDS_MENU_SEND_TAB_TO_SELF, IDC_SEND_TAB_TO_SELF);

  // Zoom stays open while it is pressed.
  auto* zoom = rows_->AddChildView(std::make_unique<SheetRow>(
      views::Button::PressedCallback(), kZoomInIcon,
      l10n_util::GetStringUTF16(IDS_ZOOM_MENU2)));
  zoom->SetFocusBehavior(views::View::FocusBehavior::NEVER);
  zoom->AddChildView(std::make_unique<IconButton>(
      base::BindRepeating(&MenuSheetView::Zoom, base::Unretained(this),
                          IDC_ZOOM_MINUS),
      kZoomOutIcon, l10n_util::GetStringUTF16(IDS_ACCNAME_ZOOM_MINUS2)));
  zoom_ = zoom->AddChildView(std::make_unique<views::Label>());
  zoom_->SetEnabledColor(ui::kColorSysOnSurface);
  zoom_->SetAutoColorReadabilityEnabled(false);
  zoom_->SetSubpixelRenderingEnabled(false);
  zoom->AddChildView(std::make_unique<IconButton>(
      base::BindRepeating(&MenuSheetView::Zoom, base::Unretained(this),
                          IDC_ZOOM_PLUS),
      kZoomInIcon, l10n_util::GetStringUTF16(IDS_ACCNAME_ZOOM_PLUS2)));
  ShowZoom();

  if (page) {
    MobileSite* site = MobileSite::FromWebContents(page);
    if (site) {
      base::RepeatingClosure toggle = base::BindRepeating(
          [](base::WeakPtr<content::WebContents> contents) {
            if (contents) {
              if (auto* site = MobileSite::FromWebContents(contents.get())) {
                site->SetDesktopSite(!site->desktop_site());
              }
            }
          },
          page->GetWeakPtr());
      AddRow(vector_icons::kDesktopWindowsIcon, GetText(Text::kDesktopSite),
             toggle);
      auto* mark = rows_->children().back()->AddChildView(
          std::make_unique<views::ToggleButton>());
      mark->SetIsOn(site->desktop_site());
      mark->SetCanProcessEventsWithinSubtree(false);
      mark->GetViewAccessibility().SetIsIgnored(true);
    }
  }
  AddCommand(vector_icons::kSettingsIcon, IDS_SETTINGS, IDC_OPTIONS);
}

void MenuSheetView::Zoom(int command) {
  chrome::ExecuteCommand(browser_, command);
  ShowZoom();
}

void MenuSheetView::ShowZoom() {
  content::WebContents* page = ActivePage(browser_);
  auto* zoom = page ? zoom::ZoomController::FromWebContents(page) : nullptr;
  if (zoom_) {
    zoom_->SetText(base::FormatPercent(zoom ? zoom->GetZoomPercent() : 100));
  }
}

void MenuSheetView::Run(base::RepeatingClosure action) {
  Close();
  // The row that was pressed must be left before a window opens.
  base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE,
      base::BindOnce(
          [](base::WeakPtr<MenuSheetView> sheet,
             base::RepeatingClosure action) {
            if (sheet) {
              action.Run();
            }
          },
          weak_factory_.GetWeakPtr(), std::move(action)));
}

void MenuSheetView::Open() {
  if (open_) {
    return;
  }
  open_ = true;
  Fill();
  SetVisible(true);
  scroll_->ScrollToOffset(gfx::PointF());
  DeprecatedLayoutImmediately();
  Progress(progress_.value());
  progress_.To(1);
  panel_->RequestFocus();
}

void MenuSheetView::Close() {
  if (!open_) {
    return;
  }
  open_ = false;
  progress_.To(0, 0,
               base::BindOnce(&MenuSheetView::Finish, base::Unretained(this)));
}

void MenuSheetView::Dismiss() {
  open_ = false;
  progress_.Set(0);
  Finish();
}

void MenuSheetView::Finish() {
  if (!open_) {
    SetVisible(false);
    closed_.Run();
  }
}

int MenuSheetView::PanelHeight() const {
  const int wanted = kHandleHeight + rows_->GetPreferredSize().height();
  return std::min(wanted, std::max(0, height() - 40));
}

void MenuSheetView::Progress(float value) {
  shade_->layer()->SetOpacity(std::clamp(value, 0.f, 1.f) * 0.45f);
  // A spring that passes its target must not lift the sheet off the edge.
  gfx::Transform down;
  down.Translate(0, std::max(0.f, 1 - value) * panel_->height());
  panel_->layer()->SetTransform(down);
}

void MenuSheetView::PullHandler::OnGestureEvent(ui::GestureEvent* event) {
  sheet_->OnPanelGesture(event);
}

void MenuSheetView::OnPanelGesture(ui::GestureEvent* event) {
  switch (event->type()) {
    case ui::EventType::kGestureScrollBegin: {
      const float down = event->details().scroll_y_hint();
      if (down > 0 && down > std::abs(event->details().scroll_x_hint()) &&
          scroll_->CurrentOffset().y() <= 0) {
        pulling_ = true;
        event->SetHandled();
      }
      return;
    }
    case ui::EventType::kGestureScrollUpdate:
      if (pulling_) {
        const float step =
            event->details().scroll_y() / std::max(1, panel_->height());
        progress_.Set(std::min(1.f, progress_.value() - step));
        event->SetHandled();
      }
      return;
    case ui::EventType::kScrollFlingStart:
    case ui::EventType::kGestureScrollEnd:
      if (pulling_) {
        pulling_ = false;
        const float height = std::max(1, panel_->height());
        const float speed = event->type() == ui::EventType::kScrollFlingStart
                                ? event->details().velocity_y()
                                : 0;
        if (SwipeCompletes((1 - progress_.value()) * height, speed, height)) {
          Close();
        } else {
          progress_.To(1, -speed / height);
        }
        event->SetHandled();
      }
      return;
    default:
      return;
  }
}

void MenuSheetView::Layout(PassKey) {
  shade_->SetBoundsRect(GetLocalBounds());
  const int panel_width = std::min(width(), kWidestSheet);
  const int panel_height = PanelHeight();
  panel_->SetBounds((width() - panel_width) / 2, height() - panel_height,
                    panel_width, panel_height);
  panel_->children()[0]->SetBounds((panel_width - 36) / 2, 9, 36, 4);
  scroll_->SetBounds(0, kHandleHeight, panel_width,
                     std::max(0, panel_height - kHandleHeight));
  rows_->SetSize(gfx::Size(panel_width, rows_->GetPreferredSize().height()));
}

bool MenuSheetView::OnMousePressed(const ui::MouseEvent& event) {
  if (!panel_->bounds().Contains(event.location())) {
    Close();
  }
  return true;
}

void MenuSheetView::OnGestureEvent(ui::GestureEvent* event) {
  // Whatever is beside the sheet closes it and goes no further.
  if (event->type() == ui::EventType::kGestureTap &&
      !panel_->bounds().Contains(event->location())) {
    Close();
  }
  event->SetHandled();
}

bool MenuSheetView::AcceleratorPressed(const ui::Accelerator& accelerator) {
  if (!open_) {
    return false;
  }
  Close();
  return true;
}

void MenuSheetView::OnThemeChanged() {
  views::View::OnThemeChanged();
  panel_->SetBackground(views::CreateSolidBackground(SkColorSetA(
      GetColorProvider()->GetColor(ui::kColorSysSurface3), 0xDC)));
}

BEGIN_METADATA(MenuSheetView)
END_METADATA

}  // namespace favor
