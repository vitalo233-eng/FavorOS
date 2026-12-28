// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/common/text.h"

#include <array>
#include <cstddef>

#include "base/i18n/rtl.h"
#include "base/strings/utf_string_conversions.h"

namespace favor {

namespace {

constexpr size_t kTexts = static_cast<size_t>(Text::kMaxValue) + 1;

struct Language {
  std::string_view locale;
  std::array<std::string_view, kTexts> texts;
};

// English is the first one and has everything.
constexpr Language kLanguages[] = {
#include "favor/common/text_table.inc"
};

}  // namespace

std::u16string GetTextForLocale(Text text, std::string_view locale) {
  const size_t index = static_cast<size_t>(text);
  // "pt-BR" has its own words, "es-419" takes those of "es".
  const std::string_view short_locale = locale.substr(0, locale.find('-'));
  for (const std::string_view wanted : {locale, short_locale}) {
    for (const Language& language : kLanguages) {
      if (language.locale == wanted && !language.texts[index].empty()) {
        return base::UTF8ToUTF16(language.texts[index]);
      }
    }
  }
  return base::UTF8ToUTF16(kLanguages[0].texts[index]);
}

std::u16string GetText(Text text) {
  return GetTextForLocale(text, base::i18n::GetConfiguredLocale());
}

}  // namespace favor
