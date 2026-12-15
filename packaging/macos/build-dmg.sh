#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

if [[ -z "${CARGO_TARGET_DIR:-}" ]]; then
  if [[ -d "/Volumes/1TB/aux-engine" ]]; then
    export CARGO_TARGET_DIR="/Volumes/1TB/aux-engine/target-shell-ui"
  else
    export CARGO_TARGET_DIR="${REPO_ROOT}/target"
  fi
fi
if [[ -z "${TMPDIR:-}" ]]; then
  export TMPDIR="${CARGO_TARGET_DIR}/tmp"
fi
mkdir -p "${TMPDIR}"

STAGE_ROOT="${1:-${CARGO_TARGET_DIR}/macos}"
DMG_PATH="${2:-${REPO_ROOT}/out/Aux-Engine-Preview.dmg}"
mkdir -p "${STAGE_ROOT}" "$(dirname "${DMG_PATH}")"

"${SCRIPT_DIR}/build-app.sh" "${STAGE_ROOT}"

APP_DIR="${STAGE_ROOT}/Aux Engine Preview.app"
DMG_STAGE="$(mktemp -d "${TMPDIR}/dmg-stage.XXXXXX")"
TMP_DMG="$(mktemp -u "${STAGE_ROOT}/Aux-Engine-Preview-XXXXXX").dmg"
trap 'rm -rf "${DMG_STAGE}" "${TMP_DMG}"' EXIT

cp -R "${APP_DIR}" "${DMG_STAGE}/"
ln -s /Applications "${DMG_STAGE}/Applications"

cat > "${DMG_STAGE}/README.txt" <<'EOF'
Aux Engine Preview — Public Research Preview
============================================

Drag "Aux Engine Preview.app" into Applications to install.

- Independent, clean-room Rust web engine (not WebKit/WKWebView/Chromium/Electron).
- Uses isolated bundle identifier `dev.auxengine.preview` so preferences and caches
  cannot collide with other browsers.
- Experimental public research preview — not intended for sensitive browsing.
EOF

rm -f "${DMG_PATH}"
hdiutil create \
  -volname "Aux Engine Preview" \
  -srcfolder "${DMG_STAGE}" \
  -ov \
  -format UDZO \
  -imagekey zlib-level=6 \
  "${TMP_DMG}"

mv "${TMP_DMG}" "${DMG_PATH}"
hdiutil verify "${DMG_PATH}"
echo "Built DMG: ${DMG_PATH}"
