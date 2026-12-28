#!/bin/bash
# File commands of cmd in a folder outside the Windows drives (FAVOR_UNIX_DRIVE, Wine patch 0163).
# Needs Wine and a prefix: FAVOR_WINE=/path/wine WINEPREFIX=... bash outside-drives.sh
wine=${FAVOR_WINE:-/opt/favoros/runtime/bin/wine}
[[ -x $wine && -n $WINEPREFIX ]] || { echo "skipped: set FAVOR_WINE and WINEPREFIX"; exit 77; }
dir=$(mktemp -d "${TMPDIR:-/tmp}/favor drive.XXXXXX") || exit 1
trap 'rm -rf -- "$dir"' EXIT
cd "$dir" || exit 1
bad=0 n=0
c() { FAVOR_UNIX_DRIVE=1 FAVOR_OEM_UTF8=1 WINEDEBUG=-all "$wine" cmd /c "$1" 2>/dev/null | tr -d '\r'; }
is() { n=$((n + 1)); [[ $2 == "$3" ]] || { bad=$((bad + 1)); printf 'WRONG %s\n  want: %q\n  got:  %q\n' "$1" "$3" "$2"; }; }

echo 1 > a.txt; echo 2 > 'два слова.txt'; echo 3 > c.log; mkdir x
is "cd"         "$(c cd)" "Z:${dir//\//\\}"
is "dir mask"   "$(c 'dir /b *.txt' | sort)" "$(printf '%s\n' a.txt 'два слова.txt' | sort)"
c 'copy *.txt x' > /dev/null
is "copy mask"  "$(ls x | sort)" "$(printf '%s\n' a.txt 'два слова.txt' | sort)"
c 'ren c.log d.log' > /dev/null
is "ren"        "$([[ -f d.log && ! -e c.log ]] && echo yes)" yes
c 'attrib +r a.txt' > /dev/null
is "attrib +r"  "$([[ $(stat -c %A a.txt) != *w* ]] && echo yes)" yes
c 'attrib -r a.txt' > /dev/null
c 'del *.txt' > /dev/null
is "del mask"   "$(echo *)" "d.log x"
is "del only here" "$(ls x | wc -l)" 2
echo "$n checks, $bad wrong"
((bad == 0))
