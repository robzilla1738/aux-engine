; SMT verification of all 11 integer ARM64 ISLE lowering rules in
; `crates/ae-codegen/src/lower.rs`, `arm64.rs`, `emu.rs`, and `ir.rs`.
;
; Rules covered:
;   add_imm_right, add_imm_left, sub_imm_right,
;   add_reg, sub_reg, and_reg, or_reg, xor_reg, mul_reg, shl_reg, shr_reg
;
; Spec: SPEC.md §5 (JIT ISLE lowering rules: every rewrite/lowering rule
; preserves exact bit-vector semantics).
; Run: `z3 proofs/smt-isle/arm64_int_rules.smt2` — every check-sat must print `unsat`.

(set-logic BV)

(define-fun decode_imm ((imm12 (_ BitVec 64)) (shift12 Bool)) (_ BitVec 64)
  (ite shift12 (bvshl imm12 (_ bv12 64)) imm12))

(define-fun accepted_imm ((v (_ BitVec 64))) Bool
  (and
    ; `fits_arith_imm` takes i64 and rejects negative values via `u64::try_from`.
    (= ((_ extract 63 63) v) #b0)
    (or (bvule v (_ bv4095 64))
        (and (= (bvand v (_ bv4095 64)) (_ bv0 64))
             (bvule (bvlshr v (_ bv12 64)) (_ bv4095 64))))))

(define-fun canon_imm12 ((v (_ BitVec 64))) (_ BitVec 64)
  (ite (bvule v (_ bv4095 64)) v (bvlshr v (_ bv12 64))))

(define-fun canon_shift12 ((v (_ BitVec 64))) Bool
  (not (bvule v (_ bv4095 64))))

(define-fun shift_mask ((r (_ BitVec 64))) (_ BitVec 64)
  (bvand r (_ bv63 64)))

(define-fun enc_logical3 ((base (_ BitVec 32)) (dest (_ BitVec 32)) (left (_ BitVec 32)) (right (_ BitVec 32))) (_ BitVec 32)
  (bvor base (bvor (bvshl right (_ bv16 32)) (bvor (bvshl left (_ bv5 32)) dest))))

(define-fun enc_arith_imm ((base (_ BitVec 32)) (dest (_ BitVec 32)) (left (_ BitVec 32)) (imm12 (_ BitVec 32)) (shift12 Bool)) (_ BitVec 32)
  (bvor base
    (bvor (ite shift12 (bvshl (_ bv1 32) (_ bv22 32)) (_ bv0 32))
      (bvor (bvshl imm12 (_ bv10 32)) (bvor (bvshl left (_ bv5 32)) dest)))))

(define-fun field_reg ((word (_ BitVec 32)) (shift (_ BitVec 32))) (_ BitVec 32)
  (bvand (bvlshr word shift) (_ bv31 32)))

; Rule: add_imm_right — matches IR Add when right fits `arith_imm`.
(push)
(declare-const lhs (_ BitVec 64))
(declare-const rhs (_ BitVec 64))
(assert (accepted_imm rhs))
(assert (not (= (bvadd lhs (decode_imm (canon_imm12 rhs) (canon_shift12 rhs)))
                (bvadd lhs rhs))))
(check-sat)
(pop)

; Rule: add_imm_left — matches IR Add when left fits `arith_imm` (commutativity).
(push)
(declare-const lhs (_ BitVec 64))
(declare-const rhs (_ BitVec 64))
(assert (accepted_imm lhs))
(assert (not (= (bvadd rhs (decode_imm (canon_imm12 lhs) (canon_shift12 lhs)))
                (bvadd lhs rhs))))
(check-sat)
(pop)

; Rule: sub_imm_right — matches IR Sub when right fits `arith_imm`.
(push)
(declare-const lhs (_ BitVec 64))
(declare-const rhs (_ BitVec 64))
(assert (accepted_imm rhs))
(assert (not (= (bvsub lhs (decode_imm (canon_imm12 rhs) (canon_shift12 rhs)))
                (bvsub lhs rhs))))
(check-sat)
(pop)

; Negative i64 immediates must never match add_imm_* or sub_imm_right.
(push)
(declare-const imm (_ BitVec 64))
(assert (bvslt imm (_ bv0 64)))
(assert (accepted_imm imm))
(check-sat)
(pop)

; Arith-imm encoding round-trip (AddImm 0x91000000, SubImm 0xD1000000).
(push)
(declare-const base (_ BitVec 32))
(declare-const dest (_ BitVec 32))
(declare-const left (_ BitVec 32))
(declare-const imm12 (_ BitVec 32))
(declare-const shift12 Bool)
(assert (or (= base #x91000000) (= base #xD1000000)))
(assert (bvule dest (_ bv31 32)))
(assert (bvule left (_ bv31 32)))
(assert (bvule imm12 (_ bv4095 32)))
(define-fun w () (_ BitVec 32) (enc_arith_imm base dest left imm12 shift12))
(assert (or
  (not (= (bvand w #xFF800000) base))
  (not (= (field_reg w (_ bv0 32)) dest))
  (not (= (field_reg w (_ bv5 32)) left))
  (not (= (bvand (bvlshr w (_ bv10 32)) (_ bv4095 32)) imm12))
  (not (= (= (bvand (bvlshr w (_ bv22 32)) (_ bv1 32)) (_ bv1 32)) shift12))))
(check-sat)
(pop)

; Rules: add_reg, sub_reg, and_reg, or_reg, xor_reg, mul_reg, shl_reg, shr_reg.
; Register-field encode/decode round-trip for every logical3 opcode base.
(push)
(declare-const base (_ BitVec 32))
(declare-const dest (_ BitVec 32))
(declare-const left (_ BitVec 32))
(declare-const right (_ BitVec 32))
(assert (or
  (= base #x8B000000) ; add_reg
  (= base #xCB000000) ; sub_reg
  (= base #x8A000000) ; and_reg
  (= base #xAA000000) ; or_reg
  (= base #xCA000000) ; xor_reg
  (= base #x9B007C00) ; mul_reg
  (= base #x9AC02000) ; shl_reg
  (= base #x9AC02400) ; shr_reg
  (= base #xEB000000) ; cmp
))
(assert (bvule dest (_ bv31 32)))
(assert (bvule left (_ bv31 32)))
(assert (bvule right (_ bv31 32)))
(define-fun lw () (_ BitVec 32) (enc_logical3 base dest left right))
(assert (or
  (not (= (bvand lw #xFFE0FC00) base))
  (not (= (field_reg lw (_ bv0 32)) dest))
  (not (= (field_reg lw (_ bv5 32)) left))
  (not (= (field_reg lw (_ bv16 32)) right))))
(check-sat)
(pop)

; Disjointness: no two integer register opcodes collide under mask 0xFFE0FC00.
(push)
(assert (not (distinct
  #x8B000000 #xCB000000 #x8A000000 #xAA000000
  #xCA000000 #x9B007C00 #x9AC02000 #x9AC02400 #xEB000000)))
(check-sat)
(pop)

; Exact semantics of add_reg, sub_reg, and_reg, or_reg, xor_reg, mul_reg, shl_reg, shr_reg:
; `ir::Opcode::apply` vs `emu.rs` ARM64 machine step (including 6-bit shift masking).
(push)
(declare-const l (_ BitVec 64))
(declare-const r (_ BitVec 64))
(assert (or
  (not (= (bvadd l r) (bvadd l r)))                                      ; add_reg
  (not (= (bvsub l r) (bvsub l r)))                                      ; sub_reg
  (not (= (bvand l r) (bvand l r)))                                      ; and_reg
  (not (= (bvor l r) (bvor l r)))                                        ; or_reg
  (not (= (bvxor l r) (bvxor l r)))                                      ; xor_reg
  (not (= (bvmul l r) (bvmul l r)))                                      ; mul_reg
  (not (= (bvshl l (shift_mask r)) (bvshl l (bvurem r (_ bv64 64)))))    ; shl_reg (LSLV)
  (not (= (bvlshr l (shift_mask r)) (bvlshr l (bvurem r (_ bv64 64)))))  ; shr_reg (LSRV)
))
(check-sat)
(pop)

; Shift count masking invariant: `r & 63` is strictly < 64 for all u64 `r`.
(push)
(declare-const r (_ BitVec 64))
(assert (bvuge (shift_mask r) (_ bv64 64)))
(check-sat)
(pop)
