#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
DMG_PATH="${1:-${REPO_ROOT}/out/Aux-Engine-Preview.dmg}"
SHOT_PATH="${2:-}"

if [[ ! -f "${DMG_PATH}" ]]; then
  echo "missing DMG: ${DMG_PATH}" >&2
  exit 1
fi

TMP_BASE="${TMPDIR:-/tmp}"
ISOLATED_DIR="$(mktemp -d "${TMP_BASE}/aux-standalone.XXXXXX")"
MNT_DIR=""

cleanup() {
  if [[ -n "${MNT_DIR}" ]] && mount | grep -q "on ${MNT_DIR} "; then
    hdiutil detach "${MNT_DIR}" -quiet || hdiutil detach "${MNT_DIR}" -force -quiet || true
  fi
  rm -rf "${ISOLATED_DIR}"
}
trap cleanup EXIT

ATTACH_PLIST="$(hdiutil attach "${DMG_PATH}" -nobrowse -readonly -plist)"
MNT_DIR="$(
  python3 -c '
import plistlib, sys
data = plistlib.loads(sys.stdin.read().encode())
for ent in data.get("system-entities", []):
    mp = ent.get("mount-point")
    if mp:
        print(mp)
        break
' <<< "${ATTACH_PLIST}"
)"

if [[ -z "${MNT_DIR}" || ! -d "${MNT_DIR}/Aux Engine Preview.app" ]]; then
  echo "failed to locate mounted Aux Engine Preview.app in DMG" >&2
  exit 1
fi

cp -R "${MNT_DIR}/Aux Engine Preview.app" "${ISOLATED_DIR}/Aux Engine Preview.app"
hdiutil detach "${MNT_DIR}" -quiet
MNT_DIR=""

STANDALONE_APP="${ISOLATED_DIR}/Aux Engine Preview.app"
STANDALONE_EXE="${STANDALONE_APP}/Contents/MacOS/Aux Engine Preview"
STANDALONE_RENDERER="${STANDALONE_APP}/Contents/MacOS/ae-renderer"

test -x "${STANDALONE_EXE}"
test -x "${STANDALONE_RENDERER}"
plutil -lint "${STANDALONE_APP}/Contents/Info.plist"
codesign --verify --deep --strict "${STANDALONE_APP}"

# Enforce Hardened Runtime and reject dangerous entitlements on shipped binaries.
for bin in "${STANDALONE_EXE}" "${STANDALONE_RENDERER}"; do
  CS_INFO="$(codesign -dv --verbose=4 "${bin}" 2>&1)"
  if ! grep -q "flags=.*(runtime)" <<< "${CS_INFO}"; then
    echo "missing Hardened Runtime flag on ${bin}:" >&2
    echo "${CS_INFO}" >&2
    exit 1
  fi
  ENTS="$(codesign -d --entitlements - --xml "${bin}" 2>/dev/null || true)"
  for forbidden in \
    "com.apple.security.cs.disable-library-validation" \
    "com.apple.security.cs.allow-unsigned-executable-memory" \
    "com.apple.security.cs.allow-dyld-environment-variables" \
    "com.apple.security.get-task-allow" \
    "com.apple.security.cs.debugger"; do
    if grep -q "${forbidden}" <<< "${ENTS}"; then
      echo "forbidden entitlement ${forbidden} present on ${bin}" >&2
      exit 1
    fi
  done
done

SHELL_ENTS="$(codesign -d --entitlements - --xml "${STANDALONE_EXE}" 2>/dev/null || true)"
if grep -q "com.apple.security.cs.allow-jit" <<< "${SHELL_ENTS}"; then
  echo "forbidden entitlement com.apple.security.cs.allow-jit present on ${STANDALONE_EXE}" >&2
  exit 1
fi

RENDERER_ENTS="$(codesign -d --entitlements - --xml "${STANDALONE_RENDERER}" 2>/dev/null || true)"
if ! grep -q "com.apple.security.cs.allow-jit" <<< "${RENDERER_ENTS}"; then
  echo "expected com.apple.security.cs.allow-jit on ${STANDALONE_RENDERER}" >&2
  exit 1
fi

# Ensure neither binary links against dev-checkout or Homebrew libraries.
for bin in "${STANDALONE_EXE}" "${STANDALONE_RENDERER}"; do
  BAD_DYLIBS="$(otool -L "${bin}" | tail -n +2 | awk '{print $1}' | grep -Ev '^(/usr/lib/|/System/Library/|@rpath/|@executable_path/)' || true)"
  if [[ -n "${BAD_DYLIBS}" ]]; then
    echo "unexpected non-system dylib dependency in ${bin}:" >&2
    echo "${BAD_DYLIBS}" >&2
    exit 1
  fi
done

# Launch outside the git checkout directory with a disposable profile.
export AUX_ENGINE_PROFILE_DIR="${ISOLATED_DIR}/profile"
mkdir -p "${AUX_ENGINE_PROFILE_DIR}"
OUTPUT="$(
  cd "${ISOLATED_DIR}"
  if [[ -n "${SHOT_PATH}" ]]; then
    python3 - "${STANDALONE_EXE}" "${SHOT_PATH}" <<'PY'
import subprocess, sys, time, Quartz
exe, shot = sys.argv[1], sys.argv[2]
proc = subprocess.Popen([exe, "--timeout-ms", "6500"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
wid = None
deadline = time.time() + 25.0
while time.time() < deadline:
    wins = Quartz.CGWindowListCopyWindowInfo(Quartz.kCGWindowListOptionAll, Quartz.kCGNullWindowID)
    for w in wins:
        if w.get("kCGWindowOwnerPID") == proc.pid:
            b = w.get("kCGWindowBounds", {})
            if b.get("Height", 0) > 120 and b.get("Width", 0) > 200:
                wid = w.get("kCGWindowNumber")
                break
    if wid is not None:
        break
    time.sleep(0.15)
if wid is None:
    proc.terminate()
    out, err = proc.communicate(timeout=5)
    raise SystemExit(f"no window appeared: rc={proc.returncode} out={out.decode()} err={err.decode()}")
time.sleep(0.8)
subprocess.run(["screencapture", "-x", "-o", "-l", str(wid), shot], check=True)
out, err = proc.communicate(timeout=15)
if proc.returncode != 0:
    raise SystemExit(f"app exited {proc.returncode}: {err.decode()}")
print(out.decode(), end="")
PY
  else
    "${STANDALONE_EXE}" --timeout-ms 4000
  fi
)"

echo "${OUTPUT}"
echo "${OUTPUT}" | grep -q "frames_presented="
echo "${OUTPUT}" | grep -qv "frames_presented=0"
echo "Standalone bundle verification passed."
