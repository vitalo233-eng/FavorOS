// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_MOBILE_SITE_H_
#define FAVOR_BROWSER_MOBILE_SITE_H_

#include <string>

#include "chrome/browser/chrome_content_browser_client_parts.h"
#include "content/public/browser/web_contents_observer.h"
#include "content/public/browser/web_contents_user_data.h"
#include "third_party/blink/public/common/user_agent/user_agent_metadata.h"

namespace gfx {
class Size;
}  // namespace gfx

namespace favor {

// Asks sites for their mobile version while the tab is in a phone window, and
// for the full one when the person wants it ("Desktop site" in the menu).
class MobileSite : public content::WebContentsObserver,
                   public content::WebContentsUserData<MobileSite> {
 public:
  ~MobileSite() override;

  // Whether the window is a phone. The page changes with the next navigation;
  // its width follows the window at once.
  void SetPhone(bool phone);
  // For windows without the phone look: sites installed as programs.
  static void FollowWindow(content::WebContents* contents,
                           const gfx::Size& window);

  // The person's choice for this tab.
  bool desktop_site() const { return desktop_site_; }
  void SetDesktopSite(bool desktop);

  bool phone() const { return phone_; }
  bool wants_mobile() const { return phone_ && !desktop_site_; }

  // content::WebContentsObserver:
  void DidStartNavigation(content::NavigationHandle* handle) override;

 private:
  friend class content::WebContentsUserData<MobileSite>;
  explicit MobileSite(content::WebContents* contents);

  void Apply();

  bool phone_ = false;
  bool desktop_site_ = false;

  WEB_CONTENTS_USER_DATA_KEY_DECL();
};

// How the browser introduces itself to a mobile site: as Chrome on Android
// does, or sites do not recognise a phone.
std::string MobileUserAgent(const std::string& major_version);
blink::UserAgentOverride MobileUserAgentOverride();

// The viewport of a phone: the page's own width, pinch zoom out to the whole.
class MobileSitePreferences : public ChromeContentBrowserClientParts {
 public:
  void OverrideWebPreferences(
      content::WebContents* contents,
      content::SiteInstance& main_frame_site,
      blink::web_pref::WebPreferences* prefs) override;
};

}  // namespace favor

#endif  // FAVOR_BROWSER_MOBILE_SITE_H_
