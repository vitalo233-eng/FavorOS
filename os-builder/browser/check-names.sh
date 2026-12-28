#!/usr/bin/env bash
# Every feature named in overlay/favor/app/defaults.cc must exist in this version of Chromium:
# a renamed one would silently turn a data collector back on.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC="${FAVOR_BROWSER_DIR:-${HOME}/wili/browser}/src"
names="$(sed -n '/constexpr std::string_view kO[nf]/,/^};/s/^    "\(.*\)",$/\1/p' "${HERE}/overlay/favor/app/defaults.cc")"
[[ -n "$names" ]] || { echo "ERROR: no names found" >&2; exit 1; }
all="$(cd "$SRC" && git grep -hE -A2 'BASE_FEATURE\(' -- '*.cc' '*.mm' | tr -d '\n')"
bad=0
for n in ${names}; do
    n="${n%%:*}"
    grep -qE "BASE_FEATURE\( *k${n} *,|BASE_FEATURE\( *k[A-Za-z0-9]+, *\"${n}\"" <<<"$all" || { echo "unknown feature: ${n}"; bad=1; }
done
(( bad )) || echo "$(wc -w <<<"$names") features are known to Chromium $(cat "${HERE}/VERSION")"
exit $bad
