#!/bin/sh
# Reproducible pinned-lab entry point (SPEC §23).
# Builds release binaries, runs the deterministic lab, writes evidence with
# machine metadata. Usage: tools/perf/lab.sh [--enforce] [--out <json>]
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="$ROOT/evidence/perf-lab-report.json"
ENFORCE=""

while [ $# -gt 0 ]; do
  case "$1" in
    --enforce) ENFORCE="--enforce"; shift ;;
    --out) OUT="$2"; shift 2 ;;
    *) echo "usage: tools/perf/lab.sh [--enforce] [--out <json>]" >&2; exit 1 ;;
  esac
done

cd "$ROOT"
cargo build --release -p ae-testing -p ae-shell-headless -p ae-shell -p ae-renderer \
  --bin perf_lab --bin ae-shell --bin ae-renderer
mkdir -p "$(dirname "$OUT")"
./target/release/perf_lab --out "$OUT" $ENFORCE

{
  echo "lab host: $(uname -srm)"
  echo "rustc: $(rustc --version)"
  echo "commit: $(git rev-parse --short HEAD)"
} > "$OUT.host"
cat "$OUT.host"
echo "evidence: $OUT"
