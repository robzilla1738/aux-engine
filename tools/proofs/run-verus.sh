#!/bin/sh
# Single entry point for Verus runs over `proofs/verus/`.
# Usage: tools/proofs/run-verus.sh [verus-binary]
# Strict mode is mandatory by default (AUX_STRICT_PROOFS=1): a missing or
# incomplete Verus install exits non-zero. Pass `--no-cheating` identically
# locally and in CI so no unverified obligation can pass silently.
set -eu

VERUS_BIN="${1:-verus}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT_DIR="$ROOT/target/proof-logs"
mkdir -p "$OUT_DIR"

if ! command -v "$VERUS_BIN" >/dev/null 2>&1; then
  echo "error: verus binary '$VERUS_BIN' not found on PATH." >&2
  echo "Provision pinned Verus (see .github/workflows/proofs.yml) or pass its path." >&2
  if [ "${AUX_STRICT_PROOFS:-1}" = "0" ]; then
    echo "AUX_STRICT_PROOFS=0: skipping Verus execution (not permitted in CI)." >&2
    exit 0
  fi
  exit 1
fi

run_one() {
  file="$1"
  name="$(basename "$file" .rs)"
  log="$OUT_DIR/verus-$name.log"
  echo "==> $VERUS_BIN --no-cheating $file (log: $log)"
  set +e
  "$VERUS_BIN" --no-cheating "$file" >"$log" 2>&1
  status=$?
  set -e
  cat "$log"
  if [ "$status" -ne 0 ]; then
    echo "error: Verus failed on $file (exit $status)." >&2
    exit "$status"
  fi
  if grep -q "Verus installation is incomplete" "$log"; then
    echo "error: Verus installation is incomplete; refusing silent pass." >&2
    exit 1
  fi
  if ! grep -Eq 'verification results:: [1-9][0-9]* verified, 0 errors' "$log"; then
    echo "error: Verus output for $file did not report '>= 1 verified, 0 errors'." >&2
    exit 1
  fi
}

found=0
for file in "$ROOT"/proofs/verus/*.rs; do
  [ -f "$file" ] || continue
  found=$((found + 1))
  run_one "$file"
done

if [ "$found" -eq 0 ]; then
  echo "error: no Verus proof files found under proofs/verus/." >&2
  exit 1
fi

echo "All $found Verus models verified. Logs in $OUT_DIR."
