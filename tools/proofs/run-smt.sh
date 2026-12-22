#!/bin/sh
# Single entry point for Z3 SMT verification over `proofs/smt-isle/`.
# Usage: tools/proofs/run-smt.sh [z3-binary]
# Strict mode is always enforced: missing z3, solver error, `sat`, `unknown`,
# or an uncovered ISLE rule in `ae-codegen` fails non-zero.
set -eu

Z3_BIN="${1:-z3}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SMT_DIR="$ROOT/proofs/smt-isle"
OUT_DIR="$ROOT/target/proof-logs"
mkdir -p "$OUT_DIR"

if ! command -v "$Z3_BIN" >/dev/null 2>&1; then
  echo "error: z3 binary '$Z3_BIN' not found on PATH." >&2
  exit 1
fi

if ! command -v python3 >/dev/null 2>&1; then
  echo "error: python3 is required to verify ISLE rule coverage." >&2
  exit 1
fi

found=0
for file in "$SMT_DIR"/*.smt2; do
  [ -f "$file" ] || continue
  found=$((found + 1))
  name="$(basename "$file" .smt2)"
  log="$OUT_DIR/smt-$name.log"
  expected="$(grep -c '(check-sat)' "$file" || true)"
  if [ "$expected" -eq 0 ]; then
    echo "error: $file contains zero (check-sat) obligations." >&2
    exit 1
  fi
  echo "==> $Z3_BIN -T:30 $file (expect $expected x unsat)"
  set +e
  "$Z3_BIN" -T:30 "$file" >"$log" 2>&1
  status=$?
  set -e
  cat "$log"
  if [ "$status" -ne 0 ]; then
    echo "error: z3 exited $status on $file." >&2
    exit "$status"
  fi
  if grep -Eq '^(sat|unknown|\(error)' "$log"; then
    echo "error: z3 found counterexample, unknown, or error in $file." >&2
    exit 1
  fi
  actual="$(grep -cx 'unsat' "$log" || true)"
  if [ "$actual" -ne "$expected" ]; then
    echo "error: expected $expected unsat results in $file, got $actual." >&2
    exit 1
  fi
done

if [ "$found" -eq 0 ]; then
  echo "error: no SMT2 files found under $SMT_DIR." >&2
  exit 1
fi

# Verify every ISLE rule in `ae-codegen` (ARM64 and x86-64) is named in `proofs/smt-isle/*.smt2`.
python3 - "$ROOT" <<'PY'
import pathlib, re, sys

root = pathlib.Path(sys.argv[1])
smt_text = "\n".join(p.read_text() for p in sorted((root / "proofs/smt-isle").glob("*.smt2")))

lower_src = (root / "crates/ae-codegen/src/lower.rs").read_text()
lower_match = re.search(r"static ISLE_RULES:.*?=\s*&\[(.*?)\n\];", lower_src, re.S)
if not lower_match:
    sys.exit("error: could not parse ISLE_RULES in crates/ae-codegen/src/lower.rs")
arm64_rules = re.findall(r'name:\s*"([^"]+)"', lower_match.group(1))
if not arm64_rules:
    sys.exit("error: parsed zero ARM64 ISLE rules")

x86_src = (root / "crates/ae-codegen/src/x86_64.rs").read_text()
x86_match = re.search(r"static X86_ISLE_RULES:.*?=\s*&\[(.*?)\n\];", x86_src, re.S)
if not x86_match:
    sys.exit("error: could not parse X86_ISLE_RULES in crates/ae-codegen/src/x86_64.rs")
x86_raw = re.findall(r"pattern:\s*RuleMatch::([A-Za-z0-9_]+(?:\(Opcode::[A-Za-z0-9_]+\))?)", x86_match.group(1))
x86_rules = [f"x86_64::{r.replace('Opcode::', '')}" for r in x86_raw]
if not x86_rules:
    sys.exit("error: parsed zero x86-64 ISLE rules")

missing = [r for r in arm64_rules + x86_rules if not re.search(r"(?<![A-Za-z0-9_:])" + re.escape(r) + r"(?![A-Za-z0-9_])", smt_text)]
if missing:
    sys.exit(f"error: ISLE rules missing SMT proof coverage: {missing}")

print(f"SMT rule coverage OK: {len(arm64_rules)} ARM64 rules + {len(x86_rules)} x86-64 rules.")
PY

echo "All $found SMT2 files verified. Logs in $OUT_DIR."
