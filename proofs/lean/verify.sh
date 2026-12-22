#!/bin/sh
# Strict Lean 4 verification & red-first negative controls for TRUTH-22.
# Fails closed when `lean`/`lake` is missing, any theorem uses `sorry`/custom
# axioms, or any seeded bug passes type-checking.
set -eu

DIR="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/aux-lean-negctl.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

if ! command -v lean >/dev/null 2>&1 || ! command -v lake >/dev/null 2>&1; then
  echo "error: required Lean 4 toolchain ('lean' and 'lake') not found on PATH." >&2
  exit 1
fi

echo "==> Building Lean 4 proofs in $DIR"
(cd "$DIR" && lake build && .lake/build/bin/aux-proofs)

echo "==> Checking for forbidden Lean escape hatches"
if grep -En '\b(sorry|admit|axiom|unsafe|partial|native_decide|implemented_by|extern)\b' \
  "$DIR/AuxProofs/DeoptOsr.lean" "$DIR/AuxProofs/IpcWire.lean" "$DIR/Main.lean"; then
  echo "error: forbidden proof escape hatch detected in proofs/lean/." >&2
  exit 1
fi

echo "==> Auditing axioms for all 26 theorems"
AXIOM_LOG="$TMP/axioms.log"
LEAN_PATH="$DIR/.lake/build/lib/lean" lean --stdin >"$AXIOM_LOG" 2>&1 <<'LEAN'
import AuxProofs.DeoptOsr
import AuxProofs.IpcWire

#print axioms AuxProofs.DeoptOsr.deopt_after_gc_move_preserves_slot
#print axioms AuxProofs.DeoptOsr.dead_slot_unrooted
#print axioms AuxProofs.DeoptOsr.checkRoots_go_sound
#print axioms AuxProofs.DeoptOsr.checkRoots_implies_deopt_exact
#print axioms AuxProofs.DeoptOsr.unlisted_root_rejected
#print axioms AuxProofs.DeoptOsr.applySlot_preserves_length
#print axioms AuxProofs.DeoptOsr.rebuildFrame_preserves_geometry
#print axioms AuxProofs.DeoptOsr.out_of_range_slot_rejected
#print axioms AuxProofs.DeoptOsr.guard_failure_rebuild_exact
#print axioms AuxProofs.DeoptOsr.osr_enter_deopt_identity
#print axioms AuxProofs.DeoptOsr.write_disjoint_home_preserves_deopt

#print axioms AuxProofs.IpcWire.u16le_round_trip
#print axioms AuxProofs.IpcWire.u32le_round_trip
#print axioms AuxProofs.IpcWire.bool_round_trip
#print axioms AuxProofs.IpcWire.non_canonical_bool_rejected
#print axioms AuxProofs.IpcWire.header_round_trip
#print axioms AuxProofs.IpcWire.header_rejects_wrong_interface
#print axioms AuxProofs.IpcWire.header_rejects_wrong_version
#print axioms AuxProofs.IpcWire.bytes_round_trip
#print axioms AuxProofs.IpcWire.bytes_oversized_rejected
#print axioms AuxProofs.IpcWire.readVecLen_bounded
#print axioms AuxProofs.IpcWire.trailing_bytes_rejected
#print axioms AuxProofs.IpcWire.zero_handle_rejected
#print axioms AuxProofs.IpcWire.handle_index_mismatch_rejected
#print axioms AuxProofs.IpcWire.version_range_rejects_inverted
#print axioms AuxProofs.IpcWire.version_range_decode_canonical
LEAN
python3 - "$AXIOM_LOG" <<'PY'
import pathlib, re, sys
text = pathlib.Path(sys.argv[1]).read_text()
allowed = {"propext", "Classical.choice", "Quot.sound"}
found = re.findall(r"'(AuxProofs\.[^']+)' depends on axioms: \[([^\]]*)\]", text)
unclassified = re.findall(r"'(AuxProofs\.[^']+)' does not depend on any axioms", text)
total = len(found) + len(unclassified)
if total != 26:
    print(text, file=sys.stderr)
    sys.exit(f"error: expected 26 axiom reports, got {total}")
for name, raw in found:
    axioms = {item.strip() for item in raw.split(",") if item.strip()}
    bad = axioms - allowed
    if bad:
        sys.exit(f"error: theorem {name} depends on disallowed axioms: {sorted(bad)}")
print(f"PASS: axiom audit verified {total}/26 theorems (only standard Lean axioms).")
PY

replace_once() {
  python3 - "$1" "$2" "$3" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
old, new = sys.argv[2], sys.argv[3]
s = p.read_text()
if s.count(old) != 1:
    sys.exit(f"error: expected exactly 1 match for {old!r} in {p}, found {s.count(old)}")
p.write_text(s.replace(old, new, 1))
PY
}

echo "==> Negative control 1: DeoptOsr (drop live root during publish)"
cp "$DIR/AuxProofs/DeoptOsr.lean" "$TMP/DeoptOsrBad.lean"
replace_once "$TMP/DeoptOsrBad.lean" \
  "if c != 0 && m.isTaggedLive idx then some c else none" \
  "none"
set +e
lean -DautoImplicit=false "$TMP/DeoptOsrBad.lean" >"$TMP/negctl-deopt.log" 2>&1
rc=$?
set -e
if [ "$rc" -eq 0 ]; then
  echo "error: DeoptOsr negative control unexpectedly passed!" >&2
  exit 1
fi
echo "PASS: DeoptOsr negative control failed closed (rc=$rc)."

echo "==> Negative control 2: IpcWire (allow off-by-one inverted version range)"
cp "$DIR/AuxProofs/IpcWire.lean" "$TMP/IpcWireBad.lean"
replace_once "$TMP/IpcWireBad.lean" \
  "else if minV > maxV then" \
  "else if minV > maxV + 1 then"
set +e
lean -DautoImplicit=false "$TMP/IpcWireBad.lean" >"$TMP/negctl-ipc.log" 2>&1
rc=$?
set -e
if [ "$rc" -eq 0 ]; then
  echo "error: IpcWire negative control unexpectedly passed!" >&2
  exit 1
fi
echo "PASS: IpcWire negative control failed closed (rc=$rc)."

echo "PASS: TRUTH-22 Lean verification and negative controls all green."
