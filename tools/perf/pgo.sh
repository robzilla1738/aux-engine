#!/bin/sh
# LLVM PGO train-and-build for the pinned lab (docs/perf-tuning.md).
# Trains on mixed representative work (lab workload + fixture renders),
# never on one benchmark alone. Usage: tools/perf/pgo.sh
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
PGO_DIR="${PGO_DIR:-/tmp/ae-pgo}"
cd "$ROOT"

rm -rf "$PGO_DIR"
mkdir -p "$PGO_DIR"
echo "pgo: stage 1 instrumented build"
RUSTFLAGS="-Cprofile-generate=$PGO_DIR" cargo build --release \
  -p ae-testing --bin perf_lab -p ae-shell-headless

echo "pgo: stage 2 mixed training"
./target/release/perf_lab --out "$PGO_DIR/train-lab.json"
for fixture in evidence/render/*.html; do
  [ -e "$fixture" ] || continue
  ./target/release/ae-shell-headless render "$fixture" "$PGO_DIR/train.png" >/dev/null || true
done

echo "pgo: stage 3 merge + optimized build"
llvm-profdata merge -o "$PGO_DIR/merged.profdata" "$PGO_DIR" 2>/dev/null \
  || rust-profdata merge -o "$PGO_DIR/merged.profdata" "$PGO_DIR"
RUSTFLAGS="-Cprofile-use=$PGO_DIR/merged.profdata" cargo build --profile release-pgo \
  -p ae-testing --bin perf_lab -p ae-shell-headless
echo "pgo: optimized binaries in target/release-pgo/"
