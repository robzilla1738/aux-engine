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

OUT_DIR="${1:-${CARGO_TARGET_DIR}/macos}"
mkdir -p "${OUT_DIR}"

VERSION="$(awk -F'"' '/^\[workspace\.package\]/{in_pkg=1;next} in_pkg && /^version =/{print $2;exit}' "${REPO_ROOT}/Cargo.toml")"
VERSION="${VERSION:-0.1.0}"
COMMIT="$(git -C "${REPO_ROOT}" rev-parse --short HEAD 2>/dev/null || echo "preview")"
BUILD_NUMBER="$(git -C "${REPO_ROOT}" rev-list --count HEAD 2>/dev/null || echo "1")"

echo "Building release binaries (ae-renderer, ae-shell) commit=${COMMIT}..."
AE_BUILD_COMMIT="${COMMIT}" cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml" -p ae-renderer -p ae-shell

APP_NAME="Aux Engine Preview.app"
APP_DIR="${OUT_DIR}/${APP_NAME}"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"

rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}"

cp "${CARGO_TARGET_DIR}/release/ae-shell" "${MACOS_DIR}/Aux Engine Preview"
cp "${CARGO_TARGET_DIR}/release/ae-renderer" "${MACOS_DIR}/ae-renderer"
chmod 0755 "${MACOS_DIR}/Aux Engine Preview" "${MACOS_DIR}/ae-renderer"

ICON_PNG="${OUT_DIR}/AuxEnginePreview-1024.png"
ICON_ICNS="${RESOURCES_DIR}/AuxEnginePreview.icns"
python3 -B "${SCRIPT_DIR}/generate_icon.py" --out-png "${ICON_PNG}" --out-icns "${ICON_ICNS}"

sed -e "s/@VERSION@/${VERSION}/g" \
    -e "s/@BUILD_NUMBER@/${BUILD_NUMBER}/g" \
    -e "s/@COMMIT@/${COMMIT}/g" \
    "${SCRIPT_DIR}/Info.plist.in" > "${CONTENTS_DIR}/Info.plist"

sed -e "s/@VERSION@/${VERSION}/g" \
    -e "s/@COMMIT@/${COMMIT}/g" \
    "${SCRIPT_DIR}/Credits.html.in" > "${RESOURCES_DIR}/Credits.html"

printf 'APPL????' > "${CONTENTS_DIR}/PkgInfo"
plutil -lint "${CONTENTS_DIR}/Info.plist" >/dev/null

ENTITLEMENTS_DIR="${SCRIPT_DIR}/entitlements"
plutil -lint "${ENTITLEMENTS_DIR}/aux-shell.entitlements" >/dev/null
plutil -lint "${ENTITLEMENTS_DIR}/ae-renderer.entitlements" >/dev/null
plutil -lint "${ENTITLEMENTS_DIR}/ae-decoder.entitlements" >/dev/null

# Ad-hoc local signature with Hardened Runtime and per-binary minimal entitlements.
# Sign the inner renderer first without `--deep` so distinct entitlements are preserved.
codesign --force --options runtime \
  --entitlements "${ENTITLEMENTS_DIR}/ae-renderer.entitlements" \
  --sign - "${MACOS_DIR}/ae-renderer"
codesign --force --options runtime \
  --entitlements "${ENTITLEMENTS_DIR}/aux-shell.entitlements" \
  --sign - "${APP_DIR}"
codesign --verify --deep --strict "${APP_DIR}"

echo "Built standalone bundle: ${APP_DIR}"
