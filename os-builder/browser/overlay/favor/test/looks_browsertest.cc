// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include <cstdlib>
#include <string>
#include <vector>

#include "base/files/file_util.h"
#include "base/path_service.h"
#include "base/strings/strcat.h"
#include "base/strings/string_number_conversions.h"
#include "base/test/bind.h"
#include "base/test/run_until.h"
#include "chrome/app/chrome_command_ids.h"
#include "chrome/browser/profiles/profile.h"
#include "chrome/browser/themes/theme_service.h"
#include "chrome/browser/themes/theme_service_factory.h"
#include "chrome/browser/ui/browser.h"
#include "chrome/browser/ui/browser_commands.h"
#include "chrome/browser/ui/tabs/tab_strip_model.h"
#include "chrome/browser/ui/views/frame/browser_view.h"
#include "chrome/browser/ui/views/frame/tab_strip_region_view.h"
#include "chrome/browser/ui/views/frame/multi_contents_view.h"
#include "chrome/browser/ui/views/frame/top_container_view.h"
#include "chrome/browser/ui/views/toolbar/toolbar_view.h"
#include "chrome/common/pref_names.h"
#include "chrome/test/base/in_process_browser_test.h"
#include "components/prefs/pref_service.h"
#include "chrome/test/base/ui_test_utils.h"
#include "content/public/browser/render_frame_host.h"
#include "content/public/browser/render_widget_host.h"
#include "content/public/browser/web_contents.h"
#include "content/public/test/browser_test.h"
#include "content/public/test/browser_test_utils.h"
#include "content/public/test/hit_test_region_observer.h"
#include "content/public/test/test_navigation_observer.h"
#include "favor/browser/mobile_site.h"
#include "favor/browser/system_state.h"
#include "favor/browser/ui/menu_sheet_view.h"
#include "favor/browser/ui/phone_ui.h"
#include "favor/browser/ui/tab_grid_view.h"
#include "favor/common/phone_geometry.h"
#include "net/test/embedded_test_server/embedded_test_server.h"
#include "third_party/blink/public/common/input/web_gesture_event.h"
#include "ui/events/base_event_utils.h"
#include "ui/snapshot/snapshot.h"
#include "ui/views/test/views_test_utils.h"
#include "ui/views/widget/widget.h"

namespace favor {

namespace {

constexpr gfx::Size kPhoneWindow(432, 900);
constexpr gfx::Size kTabletWindow(1180, 780);
constexpr gfx::Size kDesktopWindow(1280, 800);

}  // namespace

class LooksTest : public InProcessBrowserTest {
 public:
  void SetUp() override {
    if (PictureDir()) {
      EnablePixelOutput(2.f);
    }
    InProcessBrowserTest::SetUp();
  }

  void SetUpOnMainThread() override {
    InProcessBrowserTest::SetUpOnMainThread();
    embedded_test_server()->ServeFilesFromSourceDirectory("favor/test/data");
    ASSERT_TRUE(embedded_test_server()->Start());
  }

 protected:
  static const char* PictureDir() { return std::getenv("FAVOR_PICTURES"); }

  BrowserView* view() { return BrowserView::GetBrowserViewForBrowser(browser()); }
  PhoneUi* phone() { return view()->phone_ui(); }
  TabStripModel* tabs() { return browser()->tab_strip_model(); }
  content::WebContents* page() { return tabs()->GetActiveWebContents(); }
  GURL Url(const std::string& name) {
    return embedded_test_server()->GetURL(base::StrCat({"/", name, ".html"}));
  }

  void Resize(const gfx::Size& size) {
    view()->GetWidget()->SetSize(size);
    ASSERT_TRUE(base::test::RunUntil(
        [&] { return view()->GetWidget()->GetSize() == size; }));
    views::test::RunScheduledLayout(view());
  }

  void Look(WindowMode mode) {
    SystemState::Get()->SetTabletModeForTesting(mode != WindowMode::kDesktop);
    Resize(mode == WindowMode::kPhone    ? kPhoneWindow
           : mode == WindowMode::kTablet ? kTabletWindow
                                         : kDesktopWindow);
    ASSERT_EQ(mode, phone()->mode());
    Settle();
  }

  // Not in the address: there the capsule goes to the top of the window.
  void Read(const std::string& name) {
    ASSERT_TRUE(ui_test_utils::NavigateToURL(browser(), Url(name)));
    page()->Focus();
    ASSERT_FALSE(view()->GetLocationBarView()->IsFocusWithin());
  }

  // Until the capsule has come to its place.
  void Settle() {
    ASSERT_TRUE(
        base::test::RunUntil([&] { return !phone()->moving_for_testing(); }));
  }

  void OpenPages() {
    ASSERT_TRUE(ui_test_utils::NavigateToURL(browser(), Url("weather-in-kyiv")));
    for (const char* name :
         {"notes-on-glass", "bread-slowly", "night-trains", "article"}) {
      ASSERT_TRUE(ui_test_utils::NavigateToURLWithDisposition(
          browser(), Url(name), WindowOpenDisposition::kNewForegroundTab,
          ui_test_utils::BROWSER_TEST_WAIT_FOR_LOAD_STOP));
    }
  }

  void Wait(base::TimeDelta time) {
    base::RunLoop loop;
    base::SingleThreadTaskRunner::GetCurrentDefault()->PostDelayedTask(
        FROM_HERE, loop.QuitClosure(), time);
    loop.Run();
  }

  void Picture(const std::string& name) {
    // The last frame of every movement.
    Wait(base::Milliseconds(900));
    base::RunLoop loop;
    ui::GrabWindowSnapshotAsPNG(
        view()->GetWidget()->GetNativeWindow(),
        gfx::Rect(view()->GetWidget()->GetSize()),
        base::BindLambdaForTesting(
            [&](scoped_refptr<base::RefCountedMemory> png) {
              base::ScopedAllowBlockingForTesting allow;
              EXPECT_TRUE(png);
              if (png) {
                EXPECT_TRUE(base::WriteFile(
                    base::FilePath(PictureDir()).Append(name + ".png"), *png));
              }
              loop.Quit();
            }));
    loop.Run();
  }
};

IN_PROC_BROWSER_TEST_F(LooksTest, TheWindowChoosesTheLook) {
  Read("article");
  Look(WindowMode::kDesktop);
  EXPECT_FALSE(phone()->active());
  EXPECT_TRUE(view()->horizontal_tab_strip_region_view_for_testing()->GetVisible());
  EXPECT_LT(view()->toolbar()->GetBoundsInScreen().y(),
            view()->contents_container()->GetBoundsInScreen().y());

  Look(WindowMode::kPhone);
  EXPECT_FALSE(view()->horizontal_tab_strip_region_view_for_testing()->GetVisible());
  const gfx::Rect window = view()->GetBoundsInScreen();
  const gfx::Rect bar = view()->toolbar()->GetBoundsInScreen();
  EXPECT_TRUE(window.Contains(bar)) << window.ToString() << bar.ToString();
  EXPECT_EQ(kPhoneBarHeight, bar.height());
  EXPECT_EQ(window.bottom() - kPhoneBarBottom, bar.bottom());
  const gfx::Rect contents = view()->contents_container()->GetBoundsInScreen();
  EXPECT_EQ(window.x(), contents.x());
  EXPECT_EQ(window.width(), contents.width());
  EXPECT_EQ(window.bottom() - kPhoneBarZone, contents.bottom());

  // On its side, then a tablet, then a desktop again.
  Resize(gfx::Size(900, 432));
  EXPECT_EQ(WindowMode::kPhone, phone()->mode());
  Look(WindowMode::kTablet);
  EXPECT_TRUE(view()->horizontal_tab_strip_region_view_for_testing()->GetVisible());
  const int finger = view()->toolbar()->height();
  Look(WindowMode::kDesktop);
  EXPECT_GT(finger, view()->toolbar()->height());
  EXPECT_LT(view()->toolbar()->GetBoundsInScreen().y(),
            view()->contents_container()->GetBoundsInScreen().y());
}

IN_PROC_BROWSER_TEST_F(LooksTest, EveryButtonOfTheBarFitsAFinger) {
  Read("article");
  for (int width : {320, 360, 432, 599}) {
    SystemState::Get()->SetTabletModeForTesting(true);
    Resize(gfx::Size(width, 800));
    ASSERT_TRUE(phone()->active());
    const gfx::Rect bar = view()->toolbar()->GetLocalBounds();
    std::vector<gfx::Rect> seen;
    for (const views::View* child : view()->toolbar()->children()) {
      if (!child->GetVisible() || child->bounds().IsEmpty() ||
          child->GetClassName() == "GlassView") {
        continue;
      }
      EXPECT_TRUE(bar.Contains(child->bounds()))
          << width << child->GetClassName() << child->bounds().ToString();
      EXPECT_GE(child->width(), 40) << width << child->GetClassName();
      for (const gfx::Rect& other : seen) {
        EXPECT_FALSE(child->bounds().Intersects(other))
            << width << child->GetClassName();
      }
      seen.push_back(child->bounds());
    }
    EXPECT_GE(seen.size(), 3u) << width;
  }
}

IN_PROC_BROWSER_TEST_F(LooksTest, SitesGetTheirMobileVersion) {
  Look(WindowMode::kDesktop);
  ASSERT_TRUE(ui_test_utils::NavigateToURL(browser(), Url("article")));
  EXPECT_EQ(false, content::EvalJs(page(), "/Mobile/.test(navigator.userAgent)"));
  Look(WindowMode::kPhone);
  ASSERT_TRUE(ui_test_utils::NavigateToURL(browser(), Url("bread-slowly")));
  EXPECT_EQ(true, content::EvalJs(page(), "/Mobile/.test(navigator.userAgent)"));
  EXPECT_EQ(true, content::EvalJs(page(), "navigator.userAgentData.mobile"));
  EXPECT_EQ(432, content::EvalJs(page(), "innerWidth"));

  content::TestNavigationObserver again(page());
  MobileSite::FromWebContents(page())->SetDesktopSite(true);
  again.Wait();
  EXPECT_EQ(false, content::EvalJs(page(), "/Mobile/.test(navigator.userAgent)"));
  EXPECT_GT(content::EvalJs(page(), "innerWidth").ExtractInt(), 800);

  // Only this tab was asked for.
  chrome::ExecuteCommand(browser(), IDC_NEW_TAB);
  ASSERT_TRUE(ui_test_utils::NavigateToURL(browser(), Url("article")));
  EXPECT_EQ(true, content::EvalJs(page(), "/Mobile/.test(navigator.userAgent)"));
  Look(WindowMode::kDesktop);
  ASSERT_TRUE(ui_test_utils::NavigateToURL(browser(), Url("night-trains")));
  EXPECT_EQ(false, content::EvalJs(page(), "/Mobile/.test(navigator.userAgent)"));
}

IN_PROC_BROWSER_TEST_F(LooksTest, TabsAreCards) {
  OpenPages();
  Look(WindowMode::kPhone);
  phone()->OpenTabs();
  ASSERT_TRUE(base::test::RunUntil([&] { return phone()->tabs()->open(); }));
  views::test::RunScheduledLayout(view());
  std::vector<TabCard*> cards = phone()->tabs()->cards_for_testing();
  ASSERT_EQ(5u, cards.size());
  phone()->tabs()->CloseTab(cards[1]);
  ASSERT_TRUE(base::test::RunUntil([&] { return tabs()->count() == 4; }));
  EXPECT_EQ(4u, phone()->tabs()->cards_for_testing().size());
  phone()->tabs()->SelectTab(phone()->tabs()->cards_for_testing()[0]);
  EXPECT_EQ(0, tabs()->active_index());
  EXPECT_FALSE(phone()->tabs()->open());
  ASSERT_TRUE(
      base::test::RunUntil([&] { return !phone()->tabs()->GetVisible(); }));

  // The window grows under an open grid.
  phone()->OpenTabs();
  ASSERT_TRUE(base::test::RunUntil([&] { return phone()->tabs()->open(); }));
  Look(WindowMode::kDesktop);
  EXPECT_FALSE(phone()->tabs()->GetVisible());
}

IN_PROC_BROWSER_TEST_F(LooksTest, ATabletHasCardsToo) {
  OpenPages();
  page()->Focus();
  Look(WindowMode::kDesktop);
  const views::View* button = phone()->tabs_button_for_testing();
  EXPECT_FALSE(button->GetVisible());
  phone()->OpenTabs();
  EXPECT_FALSE(phone()->tabs()->GetVisible());

  Look(WindowMode::kTablet);
  views::test::RunScheduledLayout(view());
  EXPECT_TRUE(button->GetVisible());
  EXPECT_GE(button->width(), 40);
  // Inside the toolbar, before the menu.
  EXPECT_TRUE(view()->toolbar()->GetLocalBounds().Contains(button->bounds()));
  EXPECT_LE(button->bounds().right(), view()->toolbar()->width() - 36);
  phone()->OpenTabs();
  ASSERT_TRUE(base::test::RunUntil([&] { return phone()->tabs()->open(); }));
  views::test::RunScheduledLayout(view());
  EXPECT_TRUE(phone()->tabs()->GetBoundsInScreen().Contains(
      view()->toolbar()->GetBoundsInScreen()));
  EXPECT_EQ(view()->GetBoundsInScreen().bottom(),
            phone()->tabs()->GetBoundsInScreen().bottom());
  phone()->tabs()->SelectTab(phone()->tabs()->cards_for_testing()[2]);
  EXPECT_EQ(2, tabs()->active_index());
  ASSERT_TRUE(
      base::test::RunUntil([&] { return !phone()->tabs()->GetVisible(); }));
}

IN_PROC_BROWSER_TEST_F(LooksTest, TheMenuIsASheet) {
  ASSERT_TRUE(ui_test_utils::NavigateToURL(browser(), Url("article")));
  Look(WindowMode::kPhone);
  phone()->OpenMenu();
  ASSERT_TRUE(phone()->menu()->open());
  views::test::RunScheduledLayout(view());
  const views::View* panel = phone()->menu()->panel_for_testing();
  EXPECT_EQ(phone()->menu()->height(), panel->bounds().bottom());
  EXPECT_GT(panel->height(), 300);
  phone()->menu()->Close();
  ASSERT_TRUE(
      base::test::RunUntil([&] { return !phone()->menu()->GetVisible(); }));
}

IN_PROC_BROWSER_TEST_F(LooksTest, TheBarHidesWhileThePageScrolls) {
  Look(WindowMode::kPhone);
  Read("article");
  content::WaitForHitTestData(page()->GetPrimaryMainFrame());
  EXPECT_FLOAT_EQ(1, phone()->GetShownRatio());
  const gfx::Point middle(200, 400);
  // A finger: the wheel of a mouse leaves the bar where it is.
  auto scroll = [&](float dy) {
    auto send = [&](blink::WebInputEvent::Type type, float delta) {
      blink::WebGestureEvent event(type, blink::WebInputEvent::kNoModifiers,
                                   ui::EventTimeForNow(),
                                   blink::WebGestureDevice::kTouchscreen);
      event.SetPositionInWidget(gfx::PointF(middle));
      if (type == blink::WebInputEvent::Type::kGestureScrollBegin) {
        event.data.scroll_begin.delta_y_hint = delta;
      } else if (type == blink::WebInputEvent::Type::kGestureScrollUpdate) {
        event.data.scroll_update.delta_y = delta;
      }
      page()->GetPrimaryMainFrame()->GetRenderWidgetHost()->ForwardGestureEvent(
          event);
    };
    send(blink::WebInputEvent::Type::kGestureTapDown, 0);
    send(blink::WebInputEvent::Type::kGestureScrollBegin, dy);
    send(blink::WebInputEvent::Type::kGestureScrollUpdate, dy / 2);
    send(blink::WebInputEvent::Type::kGestureScrollUpdate, dy / 2);
    send(blink::WebInputEvent::Type::kGestureScrollEnd, 0);
  };
  scroll(-300);
  ASSERT_TRUE(
      base::test::RunUntil([&] { return phone()->GetShownRatio() == 0; }));
  views::test::RunScheduledLayout(view());
  EXPECT_EQ(view()->GetBoundsInScreen().bottom(),
            view()->contents_container()->GetBoundsInScreen().bottom());
  scroll(200);
  ASSERT_TRUE(
      base::test::RunUntil([&] { return phone()->GetShownRatio() == 1; }));
}

IN_PROC_BROWSER_TEST_F(LooksTest, Pictures) {
  if (!PictureDir()) {
    GTEST_SKIP() << "FAVOR_PICTURES is not set";
  }
  // With the buttons of the window, as under a compositor that leaves them to
  // programs.
  browser()->GetProfile()->GetPrefs()->SetBoolean(prefs::kUseCustomChromeFrame,
                                                  true);
  Look(WindowMode::kPhone);
  OpenPages();
  for (bool dark : {false, true}) {
    ThemeServiceFactory::GetForProfile(browser()->GetProfile())
        ->SetBrowserColorScheme(dark ? ThemeService::BrowserColorScheme::kDark
                                     : ThemeService::BrowserColorScheme::kLight);
    const std::string tone = dark ? "-dark" : "-light";
    Look(WindowMode::kDesktop);
    Picture("desktop" + tone);
    Look(WindowMode::kTablet);
    Picture("tablet" + tone);
    phone()->OpenTabs();
    Picture("tablet-tabs" + tone);
    phone()->tabs()->Close();
    Wait(base::Milliseconds(600));
    Look(WindowMode::kPhone);
    Picture("phone" + tone);
    phone()->OpenTabs();
    Picture("phone-tabs" + tone);
    phone()->tabs()->Close();
    Wait(base::Milliseconds(600));
    phone()->OpenMenu();
    Picture("phone-menu" + tone);
    phone()->menu()->Close();
    Wait(base::Milliseconds(600));
    chrome::ExecuteCommand(browser(), IDC_FOCUS_LOCATION);
    Picture("phone-address" + tone);
    page()->Focus();
    chrome::ExecuteCommand(browser(), IDC_NEW_TAB);
    Picture("phone-new-tab" + tone);
    chrome::CloseTab(browser());
    Resize(gfx::Size(900, 432));
    Picture("phone-side" + tone);
  }
}

}  // namespace favor
