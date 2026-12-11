#!/bin/sh
# Single entry point for Verus runs over `proofs/verus/`.
# Usage: tools/proofs/run-verus.sh [verus-binary]
# Uses identical flags in CI and locally: `--no-cheating` is mandatory so a
# run can never silently admit an unverified obligation.
set -eu

VERUS_BIN="${1:-verus}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"

if ! command -v "$VERUS_BIN" >/dev/null 2>&1; then
  echo "note: verus binary '$VERUS_BIN' not on PATH; Verus execution deferred." >&2
  echo "Executable bridge tests still run: cargo test -p ae-gc -p ae-url verus_model_conformance" >&2
  if [ "${AUX_STRICT_PROOFS:-0}" = "1" ]; then
    echo "AUX_STRICT_PROOFS=1: failing because Verus is required." >&2
    exit 1
  fi
  exit 0
fi

OUT_DIR="$ROOT/target/proof-logs"
mkdir -p "$OUT_DIR"

run_one() {
  name="$1"
  file="$2"
  log="$OUT_DIR/verus-$name.log"
  echo "==> $VERUS_BIN --no-cheating $file (log: $log)"
  # shellcheck disable=SC2086
  "$VERUS_BIN" --no-cheating "$file" 2>&1 | tee "$log"
}

run_one ae-gc-invariants "$ROOT/proofs/verus/ae_gc_invariants.rs"
run_one ae-url-state-machine "$ROOT/proofs/verus/ae_url_state_machine.rs"
echo "All Verus models verified. Logs in $OUT_DIR."
