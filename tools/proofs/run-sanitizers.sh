#!/bin/sh
# Single entry point for sanitizer / Miri / Loom runs backing SPEC §5.
# Usage: tools/proofs/run-sanitizers.sh [asan|tsan|miri|miri-strict|loom|loom-exhaustive|fuzz-url|fuzz-ipc|all]
# Logs land in target/proof-logs/ (never overwriting tracked evidence receipts).
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
LOG_DIR="$ROOT/target/proof-logs"
mkdir -p "$LOG_DIR"

require_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "error: required command '$1' not found on PATH." >&2
    exit 1
  fi
}

host_target() {
  if [ -n "${AUX_SANITIZER_TARGET:-}" ]; then
    printf '%s\n' "$AUX_SANITIZER_TARGET"
    return 0
  fi
  require_cmd rustc
  triple="$(rustc -vV | awk '/^host: / { print $2 }')"
  if [ -z "$triple" ]; then
    echo "error: could not detect host target triple from 'rustc -vV'." >&2
    exit 1
  fi
  printf '%s\n' "$triple"
}

run_logged() {
  log="$1"
  shift
  set +e
  "$@" >"$log" 2>&1
  status=$?
  set -e
  cat "$log"
  if [ "$status" -ne 0 ]; then
    echo "error: command failed (exit $status); log: $log" >&2
    exit "$status"
  fi
}

job_miri() {
  require_cmd cargo
  echo "==> Miri (default flags) on portable core + URL model"
  run_logged "$LOG_DIR/miri-core.log" cargo +nightly miri test -p ae-base -p ae-ipc-schema --lib
  run_logged "$LOG_DIR/miri-url-model.log" cargo +nightly miri test -p ae-url --test verus_model_conformance model_
}

job_miri_strict() {
  require_cmd cargo
  echo "==> Miri strict provenance + symbolic alignment (ae-url model)"
  # Keep the nightly lint feature gate in sync with the CI miri-provenance job.
  MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-symbolic-alignment-check" \
    RUSTFLAGS='-D warnings -Zcrate-attr=feature(strict_provenance_lints) -D implicit_provenance_casts' \
    run_logged "$LOG_DIR/miri-url-strict.log" cargo +nightly miri test -p ae-url --test verus_model_conformance model_
}

job_asan() {
  target="$(host_target)"
  echo "==> ASan on URL conformance (target: $target; needs -Zbuild-std)"
  RUSTFLAGS="-Zsanitizer=address" \
    run_logged "$LOG_DIR/asan-url-conformance.log" cargo +nightly test -Zbuild-std --target "$target" \
    -p ae-url --test verus_model_conformance
}

job_tsan() {
  target="$(host_target)"
  echo "==> TSan on ae-base + GC concurrency (target: $target; needs -Zbuild-std)"
  RUSTFLAGS="-Zsanitizer=thread" \
    run_logged "$LOG_DIR/tsan-ae-base.log" cargo +nightly test -Zbuild-std --target "$target" \
    -p ae-base --lib
  RUSTFLAGS="-Zsanitizer=thread" \
    run_logged "$LOG_DIR/tsan-gc-concurrency.log" cargo +nightly test -Zbuild-std --target "$target" \
    -p ae-gc --test satb_loom_model --test satb_latency
}

job_loom() {
  require_cmd cargo
  echo "==> Loom concrete model (runs in cargo xtask verify)"
  run_logged "$LOG_DIR/loom-satb-concrete.log" cargo test -p ae-gc --test satb_loom_model
}

job_loom_exhaustive() {
  require_cmd cargo
  echo "==> Loom exhaustive preemption exploration"
  RUSTFLAGS="--cfg loom" \
    run_logged "$LOG_DIR/loom-satb-exhaustive.log" cargo test -p ae-gc --test satb_loom_model
  if ! grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' "$LOG_DIR/loom-satb-exhaustive.log"; then
    echo "error: Loom exhaustive run did not report passing tests." >&2
    exit 1
  fi
}

job_fuzz_url() {
  require_cmd cargo
  echo "==> Bounded libFuzzer: url_parse (240 s)"
  run_logged "$LOG_DIR/url-parse-240s-raw.log" cargo +nightly fuzz run url_parse fuzz/corpus/url_parse -- \
    -max_total_time=240 -max_len=256 -print_final_stats=1
}

job_fuzz_ipc() {
  require_cmd cargo
  echo "==> Bounded libFuzzer: ipc_schema_decode (120 s)"
  run_logged "$LOG_DIR/ipc-schema-120s-raw.log" cargo +nightly fuzz run ipc_schema_decode -- \
    -max_total_time=120 -max_len=1024 -print_final_stats=1
}

case "${1:-all}" in
  miri) job_miri ;;
  miri-strict) job_miri_strict ;;
  asan) job_asan ;;
  tsan) job_tsan ;;
  loom) job_loom ;;
  loom-exhaustive) job_loom_exhaustive ;;
  fuzz-url) job_fuzz_url ;;
  fuzz-ipc) job_fuzz_ipc ;;
  all) job_miri; job_miri_strict; job_asan; job_tsan; job_loom; job_loom_exhaustive; job_fuzz_url; job_fuzz_ipc ;;
  *) echo "unknown job: $1" >&2; exit 1 ;;
esac
