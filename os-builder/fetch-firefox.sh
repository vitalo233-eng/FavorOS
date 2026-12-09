#!/bin/bash
# Firefox, the default browser of FavorOS: Mozilla's official Linux build (build/firefox/opt/firefox)
# plus language packs for the FavorOS languages. Updated with FavorOS releases (its own updater is
# turned off by policy: the system partition is read-only).
#   FIREFOX_VERSION=146.0 ./os-builder/fetch-firefox.sh   # pin a version (default: latest)
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${ROOT_DIR}/build/firefox"
mkdir -p "${OUT}/dl"

VER="${FIREFOX_VERSION:-}"
if [[ -z "${VER}" ]]; then
    VER="$(curl -fsSL --retry 3 https://product-details.mozilla.org/1.0/firefox_versions.json \
        | python3 -c 'import json,sys; print(json.load(sys.stdin)["LATEST_FIREFOX_VERSION"])')"
fi
BASE="https://ftp.mozilla.org/pub/firefox/releases/${VER}"
echo "== Firefox ${VER}"

if [[ ! -f "${OUT}/opt/firefox/application.ini" ]] || ! grep -q "^Version=${VER}$" "${OUT}/opt/firefox/application.ini"; then
    TAR=""
    for ext in tar.xz tar.bz2; do
        f="firefox-${VER}.${ext}"
        if curl -fsSL --retry 3 -C - -o "${OUT}/dl/${f}" "${BASE}/linux-x86_64/en-US/${f}"; then TAR="${f}"; break; fi
        rm -f "${OUT}/dl/${f}"
    done
    [[ -n "${TAR}" ]] || { echo "ERROR: Firefox ${VER} download failed" >&2; exit 1; }
    # Checksum from Mozilla's SHA256SUMS of the same release.
    curl -fsSL --retry 3 -o "${OUT}/dl/SHA256SUMS" "${BASE}/SHA256SUMS"
    want="$(grep " linux-x86_64/en-US/${TAR}$" "${OUT}/dl/SHA256SUMS" | cut -d' ' -f1)"
    have="$(sha256sum "${OUT}/dl/${TAR}" | cut -d' ' -f1)"
    [[ -n "${want}" && "${want}" == "${have}" ]] || { echo "ERROR: Firefox checksum mismatch" >&2; exit 1; }
    rm -rf "${OUT}/opt"
    mkdir -p "${OUT}/opt"
    tar -xf "${OUT}/dl/${TAR}" -C "${OUT}/opt"
fi

# Language packs for the FavorOS languages (installed from distribution/extensions on first run).
EXT="${OUT}/opt/firefox/distribution/extensions"
mkdir -p "${EXT}"
for f in "${ROOT_DIR}"/i18n/*.tsv; do
    code="$(basename "${f}" .tsv)"
    case "${code}" in languages|messages|en) continue ;; esac
    loc="${code/_/-}"
    case "${loc}" in es) loc="es-ES" ;; nb) loc="nb-NO" ;; sv) loc="sv-SE" ;; hy) loc="hy-AM" ;; pt) loc="pt-PT" ;; hi) loc="hi-IN" ;; esac
    xpi="${EXT}/langpack-${loc}@firefox.mozilla.org.xpi"
    [[ -s "${xpi}" ]] && continue
    curl -fsSL --retry 3 -o "${xpi}" "${BASE}/linux-x86_64/xpi/${loc}.xpi" 2>/dev/null || { rm -f "${xpi}"; echo "  - no language pack ${loc}"; }
done

# Policies: no self-update (FavorOS updates it), no default-browser nagging, the system language.
mkdir -p "${OUT}/opt/firefox/distribution"
cat > "${OUT}/opt/firefox/distribution/policies.json" <<'JSON'
{
  "policies": {
    "DisableAppUpdate": true,
    "DontCheckDefaultBrowser": true,
    "Preferences": {
      "intl.locale.requested": { "Value": "", "Status": "default" },
      "widget.use-xdg-desktop-portal.file-picker": { "Value": 1, "Status": "default" }
    }
  }
}
JSON
echo "${VER}" > "${OUT}/VERSION"
echo "firefox ready: ${OUT}/opt/firefox ($(ls "${EXT}" | wc -l) language packs)"
