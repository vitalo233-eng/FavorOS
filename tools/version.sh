#!/bin/sh
# FavorOS version (release.env): RELEASE.FIXES.BUILD.
#   tools/version.sh            — print "0.6.3 Uno"
#   tools/version.sh build      — next build:    0.6.3 → 0.6.4
#   tools/version.sh fix        — fixes:         0.6.3 → 0.7.0
#   tools/version.sh release Dos — new release:  0.7.2 → 1.0.0, named "Dos"
set -eu
F="$(cd "$(dirname "$0")/.." && pwd)/release.env"
. "$F"
IFS=. read -r R X B <<V
$FAVOR_VERSION
V
NAME="$FAVOR_RELEASE_NAME"
case "${1:-}" in
  "") echo "$FAVOR_VERSION $NAME"; exit 0;;
  build) B=$((B + 1));;
  fix) X=$((X + 1)); B=0;;
  release) [ -n "${2:-}" ] || { echo "tools/version.sh release <Название>" >&2; exit 2; }
           R=$((R + 1)); X=0; B=0; NAME="$2";;
  *) echo "tools/version.sh [build|fix|release <Название>]" >&2; exit 2;;
esac
sed -i "s/^FAVOR_VERSION=.*/FAVOR_VERSION=$R.$X.$B/; s/^FAVOR_RELEASE_NAME=.*/FAVOR_RELEASE_NAME=$NAME/" "$F"
echo "$R.$X.$B $NAME"
