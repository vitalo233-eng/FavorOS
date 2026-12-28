// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_COMMON_TEXT_H_
#define FAVOR_COMMON_TEXT_H_

#include <string>
#include <string_view>

namespace favor {

// What Chromium has no words for. The translations come from the catalogue of
// FavorOS (tools/i18n.py build writes text_table.inc).
enum class Text {
  kDesktopSite,
  kMaxValue = kDesktopSite,
};

std::u16string GetText(Text text);
std::u16string GetTextForLocale(Text text, std::string_view locale);

}  // namespace favor

#endif  // FAVOR_COMMON_TEXT_H_
