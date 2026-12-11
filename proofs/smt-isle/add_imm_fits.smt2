; SMT verification of the ae-codegen ISLE immediate rules.
;
; Spec: SPEC.md §5 (JIT ISLE lowering rules: every rewrite/lowering rule
; preserves exact bit-vector semantics) and `crates/ae-codegen/src/arm64.rs`
; (`fits_arith_imm`) + `crates/ae-codegen/src/emu.rs` (`arith_u64`).
;
; The `add_imm_right`, `add_imm_left`, and `sub_imm_right` ISLE rules fire
; only when `fits_arith_imm(value)` returns `Some(imm)`; the backend then
; emits `ADD`/`SUB (immediate)` with `arith_u64(imm)` as the operand. This
; file proves the predicate is SOUND and COMPLETE with explicit witnesses
; (no nested quantifiers, so the check is a single quantifier-free
; bit-blast per lemma):
;
; Lemma 1 (completeness): every encodable (imm12, shift) pair is accepted.
; Lemma 2 (soundness): every accepted value decodes back to itself through
;   its canonical witness — unencodable values can never be accepted, so the
;   rule can neither miscompile nor silently narrow to a register op.
;
; Run: `z3 proofs/smt-isle/add_imm_fits.smt2` — expected `unsat, unsat`
; (no counterexample exists for either lemma).

(set-logic BV)

(define-fun decode ((imm12 (_ BitVec 64)) (shift12 Bool)) (_ BitVec 64)
  (ite shift12 (bvshl imm12 (_ bv12 64)) imm12))

(define-fun accepted ((v (_ BitVec 64))) Bool
  (or (bvule v (_ bv4095 64))
      (and (= (bvand v (_ bv4095 64)) (_ bv0 64))
           (bvule (bvlshr v (_ bv12 64)) (_ bv4095 64)))))

; Lemma 1: completeness over all (imm12, shift) encodings.
(push)
(declare-const imm12 (_ BitVec 64))
(declare-const shift12 Bool)
(assert (bvule imm12 (_ bv4095 64)))
(assert (not (accepted (decode imm12 shift12))))
(check-sat)
(pop)

; Lemma 2: soundness — the canonical witness of any accepted value
; round-trips exactly.
(push)
(declare-const witness (_ BitVec 64))
; Canonical witness: small values encode unshifted; 12-aligned large
; values encode shifted by exactly their high part.
(define-fun w_imm () (_ BitVec 64)
  (ite (bvule witness (_ bv4095 64))
       witness
       (bvlshr witness (_ bv12 64))))
(define-fun w_shift () Bool
  (not (bvule witness (_ bv4095 64))))
(assert (accepted witness))
(assert (or (not (bvule w_imm (_ bv4095 64)))
            (not (= (decode w_imm w_shift) witness))))
(check-sat)
(pop)
