// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/app/defaults.h"

#include <string>
#include <string_view>
#include <vector>

#include "base/base_switches.h"
#include "base/command_line.h"
#include "base/containers/span.h"
#include "base/strings/strcat.h"
#include "base/strings/string_split.h"
#include "base/strings/string_util.h"
#include "base/values.h"
#include "components/prefs/pref_registry_simple.h"

namespace favor {

namespace {

// check-names.sh looks for every name in the sources of Chromium: a feature
// that was renamed or removed must not pass unnoticed.
constexpr std::string_view kOn[] = {
    // Pictures of pages for the cards of the phone.
    "TabHoverCardImages",
    // Swipe over the page to go back.
    "OverscrollHistoryNavigation",
    // A link of a page, not only the page itself, goes to other devices.
    "SendTabToSelfEnhancedDesktopUIv2",
    // Thin bars over the page, no arrows.
    "OverlayScrollbar:mode/overlay",
    // The search box of a new tab in the colors of the theme.
    "NtpRealboxCr23Theming",
    // Video on cards of NVIDIA, through nvidia-vaapi-driver.
    "VaapiOnNvidiaGPUs",
};

constexpr std::string_view kOff[] = {
    // Asks Google for the time.
    "NetworkTimeServiceQuerying",
    // Google's bar, advertising, holiday logos and modules on the new tab page.
    "NtpOneGoogleBar",
    "NtpMiddleSlotPromo",
    "NtpLogo",
    "NtpFooter",
    "EnableNtpBrowserPromos",
    "NtpDriveModule",
    "NtpCalendarModule",
    // Hints, models and sorting of people by habits.
    "OptimizationHints",
    "OptimizationGuideModelExecution",
    "OptimizationTargetPrediction",
    "SegmentationPlatform",
    // Pages and pictures sent to Google Lens.
    "LensOverlay",
    "LensStandalone",
};

void Merge(base::CommandLine& command_line,
           const char* name,
           base::span<const std::string_view> features) {
  // A feature that is named on either side was chosen by the person.
  std::vector<std::string> chosen;
  for (const char* list : {switches::kEnableFeatures,
                           switches::kDisableFeatures}) {
    for (const std::string& item : base::SplitString(
             command_line.GetSwitchValueASCII(list), ",",
             base::TRIM_WHITESPACE, base::SPLIT_WANT_NONEMPTY)) {
      chosen.push_back(item.substr(0, item.find_first_of("<:")));
    }
  }
  std::string value = command_line.GetSwitchValueASCII(name);
  for (std::string_view feature : features) {
    bool named = false;
    for (const std::string& item : chosen) {
      named |= item == feature.substr(0, feature.find(':'));
    }
    if (!named) {
      base::StrAppend(&value, {value.empty() ? "" : ",", feature});
    }
  }
  command_line.RemoveSwitch(name);
  if (!value.empty()) {
    command_line.AppendSwitchASCII(name, value);
  }
}

}  // namespace

void ApplyDefaultFeatures(base::CommandLine& command_line) {
  // Only the browser process: it passes the state of features to the others.
  if (command_line.HasSwitch("type")) {
    return;
  }
  Merge(command_line, switches::kEnableFeatures, kOn);
  Merge(command_line, switches::kDisableFeatures, kOff);
}

void SetDefaultPreferences(PrefRegistrySimple* registry) {
  auto set = [registry](std::string_view name, base::Value value) {
    registry->SetDefaultPrefValue(name, std::move(value));
  };
  // Without Google's keys there is no account to sign in to.
  set("signin.allowed", base::Value(false));
  set("signin.allowed_on_next_startup", base::Value(false));
  // Two pages side by side are one press away.
  set("browser.pin_split_tab_button", base::Value(true));
  // Nothing runs behind closed windows.
  set("background_mode.enabled", base::Value(false));
}

}  // namespace favor
