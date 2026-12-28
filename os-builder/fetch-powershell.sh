#!/usr/bin/env bash
# PowerShell 7 for Windows (MIT) into build/powershell: the `powershell` and `pwsh` of Windows
# programs and of the Terminal, run by Wine (tasks/66). Get-CimInstance needs a part of Windows
# that Wine does not have: os-builder/powershell/Modules/CimCmdlets asks WMI instead.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
DEST="${BUILD_DIR}/powershell"
VERSION=7.7.1
SUM=8f4c3878c8da9a5a599c23294fd585ab3c4269a4ec140cf18b7904cdca132a48
ZIP="${BUILD_DIR}/cache/PowerShell-${VERSION}-win-x64.zip"
if [[ "$(cat "$DEST/.version" 2>/dev/null)" != "$SUM" ]]; then
    good() { echo "${SUM}  $1" | sha256sum -c --status 2>/dev/null; }
    if ! good "$ZIP"; then
        mkdir -p "${ZIP%/*}"
        curl -fL --proto =https --tlsv1.2 --retry 3 -o "$ZIP.part" \
            "https://github.com/PowerShell/PowerShell/releases/download/v${VERSION}/${ZIP##*/}"
        good "$ZIP.part" || { echo "ERROR: ${ZIP##*/} is not the expected file" >&2; exit 1; }
        mv "$ZIP.part" "$ZIP"
    fi
    rm -rf "$DEST.new"
    mkdir -p "$DEST.new"
    python3 -I - "$ZIP" "$DEST.new" <<'PY'
import sys, zipfile
zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])
PY
    [[ -f "$DEST.new/pwsh.exe" && -f "$DEST.new/LICENSE.txt" ]] || { echo "ERROR: PowerShell is incomplete" >&2; exit 1; }
    echo "$SUM" > "$DEST.new/.version"
    rm -rf "$DEST"
    mv "$DEST.new" "$DEST"
fi
# FavorOS's own part, each time: it changes with the repository.
rm -rf "$DEST/Modules/CimCmdlets" "$DEST/Modules/FavorOS.Compat"
cp -r "${ROOT_DIR}"/os-builder/powershell/Modules/* "$DEST/Modules/"
cp "${ROOT_DIR}/os-builder/powershell/powershell.config.json" "$DEST/"
chmod -R u=rwX,go=rX "$DEST"
echo "PowerShell ${VERSION} ready in $DEST"
