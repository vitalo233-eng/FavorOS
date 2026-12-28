// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/mobile_site.h"

#include "base/strings/strcat.h"
#include "components/embedder_support/user_agent_utils.h"
#include "components/version_info/version_info.h"
#include "content/public/browser/navigation_controller.h"
#include "content/public/browser/navigation_handle.h"
#include "content/public/browser/security_principal.h"
#include "content/public/browser/site_instance.h"
#include "content/public/browser/web_contents.h"
#include "favor/browser/system_state.h"
#include "favor/common/window_mode.h"
#include "third_party/blink/public/common/web_preferences/web_preferences.h"
#include "ui/gfx/geometry/size.h"

namespace favor {

std::string MobileUserAgent(const std::string& major_version) {
  return base::StrCat({"Mozilla/5.0 (Linux; Android 10; K) "
                       "AppleWebKit/537.36 (KHTML, like Gecko) Chrome/",
                       major_version, ".0.0.0 Mobile Safari/537.36"});
}

blink::UserAgentOverride MobileUserAgentOverride() {
  blink::UserAgentOverride ua;
  ua.ua_string_override =
      MobileUserAgent(version_info::GetMajorVersionNumber());
  blink::UserAgentMetadata metadata = embedder_support::GetUserAgentMetadata();
  metadata.mobile = true;
  metadata.platform = "Android";
  metadata.platform_version = "10.0.0";
  metadata.architecture.clear();
  metadata.bitness.clear();
  metadata.model.clear();
  metadata.form_factors = {"Mobile"};
  ua.ua_metadata_override = std::move(metadata);
  return ua;
}

MobileSite::MobileSite(content::WebContents* contents)
    : content::WebContentsObserver(contents),
      content::WebContentsUserData<MobileSite>(*contents) {}

MobileSite::~MobileSite() = default;

void MobileSite::SetPhone(bool phone) {
  if (phone_ == phone) {
    return;
  }
  phone_ = phone;
  Apply();
}

// static
void MobileSite::FollowWindow(content::WebContents* contents,
                              const gfx::Size& window) {
  CreateForWebContents(contents);
  MobileSite* site = FromWebContents(contents);
  site->SetPhone(ChooseWindowMode(window.width(), window.height(),
                                  SystemState::Get()->tablet_mode(),
                                  site->phone_ ? WindowMode::kPhone
                                               : WindowMode::kDesktop) ==
                 WindowMode::kPhone);
}

void MobileSite::SetDesktopSite(bool desktop) {
  if (desktop_site_ == desktop) {
    return;
  }
  desktop_site_ = desktop;
  Apply();
  // Not where the site sent the other kind of browser.
  web_contents()->GetController().LoadOriginalRequestURL();
}

void MobileSite::Apply() {
  // The text is kept while the tab lives: entries of the history remember
  // whether they were asked for with it.
  if (web_contents()->GetUserAgentOverride().ua_string_override.empty()) {
    web_contents()->SetUserAgentOverride(MobileUserAgentOverride(),
                                         /*override_in_new_tabs=*/false);
  }
  web_contents()->OnWebPreferencesChanged();
}

void MobileSite::DidStartNavigation(content::NavigationHandle* handle) {
  if (!handle->IsInPrimaryMainFrame() || handle->IsSameDocument()) {
    return;
  }
  // The device emulation of the developer tools has an override of its own.
  if (phone_ || web_contents()->GetUserAgentOverride().ua_string_override ==
                    MobileUserAgentOverride().ua_string_override) {
    handle->SetIsOverridingUserAgent(wants_mobile());
  }
}

WEB_CONTENTS_USER_DATA_KEY_IMPL(MobileSite);

void MobileSitePreferences::OverrideWebPreferences(
    content::WebContents* contents,
    content::SiteInstance& main_frame_site,
    blink::web_pref::WebPreferences* prefs) {
  const MobileSite* site = MobileSite::FromWebContents(contents);
  if (!site || !site->phone()) {
    return;
  }
  // Pages of the browser itself know no phones: they get the real width.
  const content::SecurityPrincipal& owner =
      main_frame_site.GetSecurityPrincipal();
  if (owner.IsWebUI() || owner.SchemeIs("chrome-extension")) {
    return;
  }
  prefs->viewport_enabled = true;
  // The full version is laid out as wide as on a desktop and shown whole.
  prefs->viewport_meta_enabled = site->wants_mobile();
  prefs->shrinks_viewport_contents_to_fit = true;
  prefs->viewport_style = blink::mojom::ViewportStyle::kMobile;
  prefs->main_frame_resizes_are_orientation_changes = true;
  prefs->double_tap_to_zoom_enabled = true;
  prefs->default_minimum_page_scale_factor = 0.25f;
  prefs->default_maximum_page_scale_factor = 5.f;
}

}  // namespace favor
