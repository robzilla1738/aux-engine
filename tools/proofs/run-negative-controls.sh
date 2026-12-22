#!/bin/sh
# Negative controls for TRUTH-21: prove every proof family catches a real
# seeded bug in an isolated temp copy without modifying the repository.
# Usage: tools/proofs/run-negative-controls.sh [verus|smt|loom|kani|all]
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
MODE="${1:-all}"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/aux-proof-negctl.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

OUT_DIR="$ROOT/target/proof-logs"
mkdir -p "$OUT_DIR"

require_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "error: required command '$1' not found on PATH." >&2
    exit 1
  fi
}

replace_once() {
  file="$1"
  old="$2"
  new="$3"
  python3 - "$file" "$old" "$new" <<'PY'
import pathlib, sys
path = pathlib.Path(sys.argv[1])
old, new = sys.argv[2], sys.argv[3]
text = path.read_text()
if text.count(old) != 1:
    sys.exit(f"error: expected exactly 1 match for {old!r} in {path}, found {text.count(old)}")
path.write_text(text.replace(old, new, 1))
PY
}

negctl_verus() {
  VERUS_BIN="${VERUS_BIN:-verus}"
  require_cmd "$VERUS_BIN"
  require_cmd python3

  gc_copy="$TMP/ae_gc_invariants.rs"
  cp "$ROOT/proofs/verus/ae_gc_invariants.rs" "$gc_copy"
  replace_once "$gc_copy" "(offset / alignment()) as u32" "(offset / 4nat) as u32"
  echo "==> Verus negative control: ae_gc_invariants (seeded shift bug)"
  set +e
  "$VERUS_BIN" --no-cheating "$gc_copy" >"$OUT_DIR/negctl-verus-gc.log" 2>&1
  status=$?
  set -e
  if [ "$status" -eq 0 ] || ! grep -Eq 'verification results:: [0-9]+ verified, [1-9][0-9]* errors' "$OUT_DIR/negctl-verus-gc.log"; then
    cat "$OUT_DIR/negctl-verus-gc.log" >&2
    echo "error: Verus GC negative control did not fail with verification errors." >&2
    exit 1
  fi

  url_copy="$TMP/ae_url_state_machine.rs"
  cp "$ROOT/proofs/verus/ae_url_state_machine.rs" "$url_copy"
  replace_once "$url_copy" "State::Path => 3," "State::Path => 20,"
  echo "==> Verus negative control: ae_url_state_machine (seeded rank bug)"
  set +e
  "$VERUS_BIN" --no-cheating "$url_copy" >"$OUT_DIR/negctl-verus-url.log" 2>&1
  status=$?
  set -e
  if [ "$status" -eq 0 ] || ! grep -Eq 'verification results:: [0-9]+ verified, [1-9][0-9]* errors' "$OUT_DIR/negctl-verus-url.log"; then
    cat "$OUT_DIR/negctl-verus-url.log" >&2
    echo "error: Verus URL negative control did not fail with verification errors." >&2
    exit 1
  fi
  echo "PASS: Verus caught both seeded bugs."
}

smt_expect_sat() {
  src="$1"
  old="$2"
  new="$3"
  name="$(basename "$src" .smt2)"
  copy="$TMP/$name-bad.smt2"
  cp "$src" "$copy"
  replace_once "$copy" "$old" "$new"
  echo "==> SMT negative control: $name"
  set +e
  z3 -T:30 "$copy" >"$OUT_DIR/negctl-smt-$name.log" 2>&1
  status=$?
  set -e
  if [ "$status" -ne 0 ] || grep -q '(error' "$OUT_DIR/negctl-smt-$name.log" || ! grep -qx 'sat' "$OUT_DIR/negctl-smt-$name.log"; then
    cat "$OUT_DIR/negctl-smt-$name.log" >&2
    echo "error: SMT negative control for $name did not produce a 'sat' counterexample." >&2
    exit 1
  fi
}

negctl_smt() {
  require_cmd z3
  require_cmd python3
  smt_expect_sat "$ROOT/proofs/smt-isle/add_imm_fits.smt2" \
    "(bvule v (_ bv4095 64))" "(bvule v (_ bv4097 64))"
  smt_expect_sat "$ROOT/proofs/smt-isle/arm64_int_rules.smt2" \
    "(bvadd lhs (decode_imm (canon_imm12 rhs) (canon_shift12 rhs)))" \
    "(bvsub lhs (decode_imm (canon_imm12 rhs) (canon_shift12 rhs)))"
  smt_expect_sat "$ROOT/proofs/smt-isle/arm64_misc_rules.smt2" \
    "(ite (not carry) taken (_ bv0 64))" \
    "(ite carry taken (_ bv0 64))"
  smt_expect_sat "$ROOT/proofs/smt-isle/arm64_fp_rules.smt2" \
    "(bvshl chosen (_ bv1 64))" \
    "chosen"
  smt_expect_sat "$ROOT/proofs/smt-isle/x86_64_rules.smt2" \
    "(ite (x86_ucomisd_pf x x) (_ bv0 64) r1)" \
    "r1"
  echo "PASS: SMT (z3) caught all 5 seeded bugs with 'sat' counterexamples."
}

negctl_loom() {
  require_cmd cargo
  require_cmd python3
  pkg="$TMP/loom-negctl"
  mkdir -p "$pkg/tests"
  cp "$ROOT/Cargo.lock" "$pkg/Cargo.lock"
  cat >"$pkg/Cargo.toml" <<'TOML'
[package]
name = "loom-negctl"
version = "0.1.0"
edition = "2024"

[dev-dependencies]
loom = "0.7"
TOML
  cp "$ROOT/crates/ae-gc/tests/satb_loom_model.rs" "$pkg/tests/satb_loom_model.rs"
  replace_once "$pkg/tests/satb_loom_model.rs" \
    "for ptr in buffer.drain(..) {
            gray.push_back(ptr);
        }" \
    "let _ = buffer.drain(..);"
  echo "==> Loom negative control: satb_loom_model (dropped SATB buffer edge)"
  set +e
  (cd "$pkg" && RUSTFLAGS="--cfg loom" cargo test --offline --test satb_loom_model satb_protocol_buffer_promotion_is_lossless) >"$OUT_DIR/negctl-loom.log" 2>&1
  status=$?
  set -e
  if [ "$status" -eq 0 ] || ! grep -q "every pushed pointer scanned exactly once" "$OUT_DIR/negctl-loom.log"; then
    cat "$OUT_DIR/negctl-loom.log" >&2
    echo "error: Loom negative control did not fail with the expected SATB invariant panic." >&2
    exit 1
  fi
  echo "PASS: Loom caught the seeded SATB bug."
}

negctl_kani() {
  KANI_BIN="${KANI_BIN:-cargo-kani}"
  require_cmd "$KANI_BIN"
  require_cmd python3
  KANI_RESOLVED="$(command -v "$KANI_BIN")"
  PATH="$(dirname "$KANI_RESOLVED"):$PATH"
  export PATH
  ws="$TMP/kani-ws"
  mkdir -p "$ws/crates"
  cp "$ROOT/Cargo.lock" "$ws/Cargo.lock"
  cp -R "$ROOT/crates/ae-base" "$ws/crates/ae-base"
  cp -R "$ROOT/crates/ae-gc" "$ws/crates/ae-gc"
  python3 - "$ROOT/Cargo.toml" "$ws/Cargo.toml" <<'PY'
import pathlib, re, sys
src = pathlib.Path(sys.argv[1]).read_text()
# Keep workspace metadata and dependencies intact, but limit members to ae-base and ae-gc.
patched = re.sub(
    r'members\s*=\s*\[.*?\]',
    'members = ["crates/ae-base", "crates/ae-gc"]',
    src,
    count=1,
    flags=re.S,
)
patched = re.sub(r'default-members\s*=\s*\[.*?\]\n?', '', patched, flags=re.S)
pathlib.Path(sys.argv[2]).write_text(patched)
PY
  replace_once "$ws/crates/ae-gc/src/cage.rs" \
    "let shifted = offset >> COMPRESSED_SHIFT;" \
    "let shifted = offset >> 2;"
  echo "==> Kani negative control: ae-gc CompressedPtr (seeded shift bug)"
  set +e
  (cd "$ws" && "$KANI_BIN" kani -p ae-gc --harness compressed_ptr_round_trips_valid_offsets) >"$OUT_DIR/negctl-kani.log" 2>&1
  status=$?
  set -e
  if [ "$status" -eq 0 ] || ! grep -q "VERIFICATION:- FAILED" "$OUT_DIR/negctl-kani.log"; then
    cat "$OUT_DIR/negctl-kani.log" >&2
    echo "error: Kani negative control did not fail with VERIFICATION:- FAILED." >&2
    exit 1
  fi
  echo "PASS: Kani caught the seeded CompressedPtr shift bug."
}

case "$MODE" in
  verus) negctl_verus ;;
  smt) negctl_smt ;;
  loom) negctl_loom ;;
  kani) negctl_kani ;;
  all) negctl_verus; negctl_smt; negctl_loom; negctl_kani ;;
  *) echo "unknown mode: $MODE (expected verus|smt|loom|kani|all)" >&2; exit 1 ;;
esac
