#!/bin/sh
# Single entry point for Kani bounded-model-checking runs over `ae-gc` and `ae-url`.
# Usage: tools/proofs/run-kani.sh [cargo-kani-binary]
# Strict mode is always enforced: missing cargo-kani or any failed harness exits non-zero.
set -eu

KANI_BIN="${1:-cargo-kani}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT_DIR="$ROOT/target/proof-logs"
mkdir -p "$OUT_DIR"

if ! command -v "$KANI_BIN" >/dev/null 2>&1; then
  echo "error: cargo-kani binary '$KANI_BIN' not found on PATH." >&2
  echo "Provision pinned Kani (see .github/workflows/proofs.yml) or pass its path." >&2
  exit 1
fi
KANI_RESOLVED="$(command -v "$KANI_BIN")"
PATH="$(dirname "$KANI_RESOLVED"):$PATH"
export PATH

run_pkg() {
  pkg="$1"
  log="$OUT_DIR/kani-$pkg.log"
  echo "==> $KANI_BIN kani -p $pkg (log: $log)"
  set +e
  (cd "$ROOT" && "$KANI_BIN" kani -p "$pkg") >"$log" 2>&1
  status=$?
  set -e
  cat "$log"
  if [ "$status" -ne 0 ]; then
    echo "error: Kani failed for $pkg (exit $status)." >&2
    exit "$status"
  fi
  if ! grep -q "VERIFICATION:- SUCCESSFUL" "$log" || ! grep -Eq '0 failures' "$log"; then
    echo "error: Kani log for $pkg did not report successful verification with 0 failures." >&2
    exit 1
  fi
}

run_pkg ae-gc
run_pkg ae-url
echo "All Kani harnesses verified. Logs in $OUT_DIR."
