#!/bin/sh
# Reproducible pinned-lab entry point (SPEC §23).
# Builds release binaries, runs the deterministic lab, writes evidence with
# machine metadata.
# Usage: tools/perf/lab.sh [--enforce] [--out <json>]
#        [--chrome-bin <chrome> --chromedriver-bin <chromedriver>]
# --enforce fails on a gate that fails or cannot be measured, so it needs the
# pinned Chrome for the memory ratio gate.
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="$ROOT/evidence/perf-lab-report.json"
ENFORCE=""
CHROME=""
CHROMEDRIVER=""

while [ $# -gt 0 ]; do
  case "$1" in
    --enforce) ENFORCE="--enforce"; shift ;;
    --out) OUT="$2"; shift 2 ;;
    --chrome-bin) CHROME="$2"; shift 2 ;;
    --chromedriver-bin) CHROMEDRIVER="$2"; shift 2 ;;
    *) echo "usage: tools/perf/lab.sh [--enforce] [--out <json>] [--chrome-bin <path> --chromedriver-bin <path>]" >&2; exit 1 ;;
  esac
done

cd "$ROOT"
cargo build --release -p ae-testing -p ae-shell-headless -p ae-shell -p ae-renderer \
  --bin perf_lab --bin ae-shell --bin ae-renderer
mkdir -p "$(dirname "$OUT")"
set -- --out "$OUT"
if [ -n "$ENFORCE" ]; then set -- "$@" "$ENFORCE"; fi
if [ -n "$CHROME" ]; then set -- "$@" --chrome-bin "$CHROME"; fi
if [ -n "$CHROMEDRIVER" ]; then set -- "$@" --chromedriver-bin "$CHROMEDRIVER"; fi
./target/release/perf_lab "$@"

{
  echo "lab host: $(uname -srm)"
  echo "rustc: $(rustc --version)"
  echo "commit: $(git rev-parse --short HEAD)"
} > "$OUT.host"
cat "$OUT.host"
echo "evidence: $OUT"
