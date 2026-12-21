#!/bin/sh
# Reproducible 300-page deterministic replay benchmark (SPEC §1, §23, §24).
# Builds the release replay runner and runs the Aux Engine vs Chrome comparison
# on this machine. Chrome absence is reported unmeasured and exits nonzero.
#
# Usage:
#   tools/perf/replay-bench.sh [--out <report.json>] [--trace-dir <dir>]
#                              [--corpus <300-pages.tsv>] [--chrome-bin <path>]
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
cargo build --release -p ae-testing --bin replay_bench
exec node tools/perf/replay-bench.ts "$@"
