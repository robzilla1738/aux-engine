#!/bin/sh
# Single entry point for sanitizer / Miri / Loom runs backing SPEC §5.
# Usage: tools/proofs/run-sanitizers.sh [asan|tsan|miri|miri-strict|loom|loom-exhaustive|fuzz-url|fuzz-ipc|all]
# Logs land in evidence/sanitizers/ (or evidence/fuzz/, evidence/proofs/).
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SAN="$ROOT/evidence/sanitizers"
mkdir -p "$SAN" "$ROOT/evidence/fuzz" "$ROOT/evidence/proofs"

job_miri() {
  echo "==> Miri (default flags) on portable core + URL model"
  cargo +nightly miri test -p ae-base -p ae-ipc-schema --lib 2>&1 | tee "$SAN/miri-core.log"
  cargo +nightly miri test -p ae-url --test verus_model_conformance model_ 2>&1 | tee "$ROOT/evidence/proofs/miri-url-model.log"
}

job_miri_strict() {
  echo "==> Miri strict provenance + symbolic alignment (ae-url model)"
  # NOTE: current nightly requires the strict-provenance feature gate; the
  # CI miri-provenance job needs the same `-Zcrate-attr` addition (flagged
  # to the Integrator — see N20 notes).
  MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-symbolic-alignment-check" \
    RUSTFLAGS='-D warnings -Zcrate-attr=feature(strict_provenance_lints) -D implicit_provenance_casts' \
    cargo +nightly miri test -p ae-url --test verus_model_conformance model_ 2>&1 | tee "$SAN/miri-url-strict.log"
}

job_asan() {
  echo "==> ASan on URL conformance (needs -Zbuild-std: proc macros are host-only)"
  RUSTFLAGS="-Zsanitizer=address" \
    cargo +nightly test -Zbuild-std --target aarch64-apple-darwin \
    -p ae-url --test verus_model_conformance 2>&1 | tee "$SAN/asan-url-conformance.log"
}

job_tsan() {
  echo "==> TSan on ae-base + GC concurrency (needs -Zbuild-std)"
  RUSTFLAGS="-Zsanitizer=thread" \
    cargo +nightly test -Zbuild-std --target aarch64-apple-darwin \
    -p ae-base --lib 2>&1 | tee "$SAN/tsan-ae-base.log"
  RUSTFLAGS="-Zsanitizer=thread" \
    cargo +nightly test -Zbuild-std --target aarch64-apple-darwin \
    -p ae-gc --test satb_loom_model --test satb_latency 2>&1 | tee "$SAN/tsan-gc-concurrency.log"
}

job_loom() {
  echo "==> Loom concrete model (runs in cargo xtask verify)"
  cargo test -p ae-gc --test satb_loom_model 2>&1 | tee "$ROOT/evidence/proofs/loom-satb-concrete.log"
}

job_loom_exhaustive() {
  echo "==> Loom exhaustive preemption exploration (proof fleet)"
  RUSTFLAGS="--cfg loom" cargo test -p ae-gc --test satb_loom_model 2>&1 | tee "$ROOT/evidence/proofs/loom-satb.log"
}

job_fuzz_url() {
  echo "==> Bounded libFuzzer: url_parse (240 s)"
  cargo +nightly fuzz run url_parse fuzz/corpus/url_parse -- \
    -max_total_time=240 -max_len=256 -print_final_stats=1 2>&1 | tee "$ROOT/evidence/fuzz/url-parse-240s-raw.log"
}

job_fuzz_ipc() {
  echo "==> Bounded libFuzzer: ipc_schema_decode (120 s)"
  cargo +nightly fuzz run ipc_schema_decode -- \
    -max_total_time=120 -max_len=1024 -print_final_stats=1 2>&1 | tee "$ROOT/evidence/fuzz/ipc-schema-120s-raw.log"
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
  all) job_miri; job_miri_strict; job_asan; job_tsan; job_loom; job_fuzz_url; job_fuzz_ipc ;;
  *) echo "unknown job: $1" >&2; exit 1 ;;
esac
