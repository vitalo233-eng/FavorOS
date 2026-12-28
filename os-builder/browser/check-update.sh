#!/usr/bin/env bash
# Is there a newer stable Chromium for Linux? Exit 0: current, 10: an update is out.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
have="$(cat "${HERE}/VERSION")"
now="$(curl -fsS --max-time 30 'https://versionhistory.googleapis.com/v1/chrome/platforms/linux/channels/stable/versions?pageSize=1' |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["versions"][0]["version"])')"
[[ "$now" =~ ^[0-9]+(\.[0-9]+){3}$ ]] || { echo "ERROR: unexpected answer" >&2; exit 1; }
if [[ "$(printf '%s\n%s\n' "$have" "$now" | sort -V | tail -1)" == "$have" ]]; then
    echo "Favor Browser ${have} is current"; exit 0
fi
if [[ "${have%%.*}" == "${now%%.*}" ]]; then echo "Update: ${have} -> ${now} (fixes, the patches apply as they are)"
else echo "Update: ${have} -> ${now} (a new major version, the patches need a check)"; fi
exit 10
