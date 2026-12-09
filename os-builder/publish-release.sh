#!/usr/bin/env bash
# Builds FavorOS OTA RootFS SquashFS + UEFI ISO + SHA256SUMS.txt and uploads them
# to GitHub Releases (https://github.com/vitalo233-eng/WiLi-OS/releases) so installed
# FavorOS machines receive atomic OTA updates automatically.
#
# Usage:
#   GITHUB_TOKEN=ghp_... ./os-builder/publish-release.sh v0.6.0
#   # or with GitHub CLI (`gh auth login`):
#   ./os-builder/publish-release.sh v0.6.0
set -euo pipefail

REPO="${FAVOR_GITHUB_REPO:-vitalo233-eng/WiLi-OS}"
TAG="${1:-}"
if [ -z "${TAG}" ]; then
    echo "Использование: $0 <tag>   (например: $0 v0.6.0)"
    exit 1
fi
[[ "${TAG}" == v* ]] || TAG="v${TAG}"
VER="${TAG#v}"
NAME="$(sed -n 's/^FAVOR_RELEASE_NAME=//p' "$(cd "$(dirname "$0")/.." && pwd)/release.env" 2>/dev/null)"

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
STAGE_DIR="${BUILD_DIR}/release-${TAG}"
mkdir -p "${STAGE_DIR}"

echo "[FavorOS Release] Подготовка релиза ${TAG} (${VER}) для ${REPO}..."

if [ "${SKIP_BUILD:-0}" != "1" ]; then
    FAVOR_VERSION="${VER}" "${ROOT_DIR}/os-builder/build-image.sh"
    FAVOR_VERSION="${VER}" "${ROOT_DIR}/os-builder/build-iso.sh"
fi

SQSH_SRC="${BUILD_DIR}/favor-rootfs.sqsh"
ISO_SRC="${BUILD_DIR}/favoros-${VER}-x86_64.iso"

if [ ! -f "${SQSH_SRC}" ]; then
    echo "Ошибка: не найден ${SQSH_SRC}. Запустите ./os-builder/build-image.sh."
    exit 1
fi

cp -f "${SQSH_SRC}" "${STAGE_DIR}/favoros-rootfs.sqsh"
ASSETS=("${STAGE_DIR}/favoros-rootfs.sqsh")

if [ -f "${ISO_SRC}" ]; then
    cp -f "${ISO_SRC}" "${STAGE_DIR}/favoros-${VER}-x86_64.iso"
    ASSETS+=("${STAGE_DIR}/favoros-${VER}-x86_64.iso")
fi

(
    cd "${STAGE_DIR}"
    sha256sum favoros-rootfs.sqsh $([ -f "favoros-${VER}-x86_64.iso" ] && echo "favoros-${VER}-x86_64.iso") > SHA256SUMS.txt
)
ASSETS+=("${STAGE_DIR}/SHA256SUMS.txt")

echo "[FavorOS Release] Контрольные суммы SHA-256:"
cat "${STAGE_DIR}/SHA256SUMS.txt"

NOTES_FILE="${ROOT_DIR}/docs/releases/${TAG}.md"
if [ -f "${NOTES_FILE}" ]; then
    NOTES="$(cat "${NOTES_FILE}")"
else
    NOTES="FavorOS ${VER} ${NAME}

- **OTA RootFS**: \`favoros-rootfs.sqsh\` (скачивается и проверяется по SHA-256 в «Настройки → Обновления» или \`favor update --apply\`)
- **Загрузочный UEFI/Ventoy ISO**: \`favoros-${VER}-x86_64.iso\`
- **Контрольные суммы**: \`SHA256SUMS.txt\`"
fi
TITLE="FavorOS ${VER} ${NAME}"

if command -v gh >/dev/null 2>&1; then
    echo "[FavorOS Release] Публикация через gh CLI..."
    if gh release view "${TAG}" --repo "${REPO}" >/dev/null 2>&1; then
        gh release upload "${TAG}" "${ASSETS[@]}" --repo "${REPO}" --clobber
    else
        gh release create "${TAG}" "${ASSETS[@]}" \
            --repo "${REPO}" \
            --title "${TITLE}" \
            --notes "${NOTES}"
    fi
    echo "[FavorOS Release] Готово: https://github.com/${REPO}/releases/tag/${TAG}"
    exit 0
fi

if [ -z "${GITHUB_TOKEN:-}" ]; then
    echo ""
    echo "[FavorOS Release] Файлы готовы в ${STAGE_DIR}/"
    echo "Для автоматической загрузки на GitHub установите gh CLI или передайте GITHUB_TOKEN=ghp_...:"
    echo "  GITHUB_TOKEN=<token> SKIP_BUILD=1 $0 ${TAG}"
    exit 0
fi

echo "[FavorOS Release] Публикация через GitHub REST API..."
API="https://api.github.com/repos/${REPO}/releases"
REL_JSON="$(curl -fsSL \
    -H "Authorization: Bearer ${GITHUB_TOKEN}" \
    -H "Accept: application/vnd.github+json" \
    "${API}/tags/${TAG}" 2>/dev/null || true)"

if [ -z "${REL_JSON}" ]; then
    PAYLOAD="$(python3 -c 'import json,sys; print(json.dumps({"tag_name":sys.argv[1],"name":sys.argv[2],"body":sys.argv[3],"draft":False,"prerelease":False}))' "${TAG}" "${TITLE}" "${NOTES}")"
    REL_JSON="$(curl -fsSL -X POST \
        -H "Authorization: Bearer ${GITHUB_TOKEN}" \
        -H "Accept: application/vnd.github+json" \
        -d "${PAYLOAD}" \
        "${API}")"
fi

UPLOAD_URL="$(python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); print(d["upload_url"].split("{")[0])' <<<"${REL_JSON}")"
REL_ID="$(python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); print(d["id"])' <<<"${REL_JSON}")"

# Delete any existing asset with the same name before uploading
EXISTING_ASSETS="$(curl -fsSL \
    -H "Authorization: Bearer ${GITHUB_TOKEN}" \
    -H "Accept: application/vnd.github+json" \
    "${API}/${REL_ID}/assets")"

for FILE in "${ASSETS[@]}"; do
    NAME="$(basename "${FILE}")"
    OLD_ID="$(python3 -c 'import json,sys; arr=json.loads(sys.stdin.read()); print(next((str(a["id"]) for a in arr if a["name"]==sys.argv[1]), ""))' "${NAME}" <<<"${EXISTING_ASSETS}")"
    if [ -n "${OLD_ID}" ]; then
        curl -fsSL -X DELETE \
            -H "Authorization: Bearer ${GITHUB_TOKEN}" \
            -H "Accept: application/vnd.github+json" \
            "${API}/assets/${OLD_ID}" >/dev/null
    fi
    echo "  -> Загрузка ${NAME}..."
    curl -fsSL -X POST \
        -H "Authorization: Bearer ${GITHUB_TOKEN}" \
        -H "Content-Type: application/octet-stream" \
        --data-binary "@${FILE}" \
        "${UPLOAD_URL}?name=${NAME}" >/dev/null
done

echo "[FavorOS Release] Релиз опубликован: https://github.com/${REPO}/releases/tag/${TAG}"
