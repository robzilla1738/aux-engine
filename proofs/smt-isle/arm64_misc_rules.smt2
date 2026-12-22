; SMT verification of ARM64 ISLE rules `spectre_mask`, `mov_xzr`, and `mov_wide`
; in `crates/ae-codegen/src/lower.rs`, `arm64.rs`, `emu.rs`, and `ir.rs`.
;
; Rules covered:
;   spectre_mask, mov_xzr, mov_wide
;
; Spec: SPEC.md §4 (speculative bounds-check masking) and §5 (JIT ISLE lowering rules).
; Run: `z3 proofs/smt-isle/arm64_misc_rules.smt2` — every check-sat must print `unsat`.

(set-logic BV)

; Rule: spectre_mask — `CMP(index, length); CSEL dest, index, xzr, LO; CSDB`.
; In `emu.rs`: `compare(left, right)` sets `CARRY = !borrow` where `borrow = (left <u right)`.
; `cond_holds(COND_LO=3)`: group is `2` (CARRY), odd bit inverts => `!CARRY` == `borrow`.
(define-fun masked_index ((idx (_ BitVec 64)) (len (_ BitVec 64))) (_ BitVec 64)
  (ite (bvult idx len) idx (_ bv0 64)))

(define-fun emu_cmp_carry ((left (_ BitVec 64)) (right (_ BitVec 64))) Bool
  (not (bvult left right)))

(define-fun emu_csel_lo ((taken (_ BitVec 64)) (carry Bool)) (_ BitVec 64)
  (ite (not carry) taken (_ bv0 64)))

(push)
(declare-const idx (_ BitVec 64))
(declare-const len (_ BitVec 64))
(assert (not (= (emu_csel_lo idx (emu_cmp_carry idx len))
                (masked_index idx len))))
(check-sat)
(pop)

; Out-of-bounds non-leakage: whenever index >=u length, masked result is always 0.
(push)
(declare-const idx (_ BitVec 64))
(declare-const len (_ BitVec 64))
(assert (bvuge idx len))
(assert (not (= (emu_csel_lo idx (emu_cmp_carry idx len)) (_ bv0 64))))
(check-sat)
(pop)

; Rule: mov_xzr — `ORR dest, xzr, xzr` produces 0.
(push)
(assert (not (= (bvor (_ bv0 64) (_ bv0 64)) (_ bv0 64))))
(check-sat)
(pop)

; Rule: mov_wide — `lower::mov_wide` lane decomposition using `MovZ` on the
; lowest nonzero 16-bit halfword and `MovK` on each higher nonzero halfword.
(define-fun lane_bits ((v (_ BitVec 64)) (lane (_ BitVec 64))) (_ BitVec 64)
  (bvand (bvlshr v (bvmul lane (_ bv16 64))) #x000000000000FFFF))

(define-fun movz_val ((imm16 (_ BitVec 64)) (lane (_ BitVec 64))) (_ BitVec 64)
  (bvshl imm16 (bvmul lane (_ bv16 64))))

(define-fun movk_val ((cur (_ BitVec 64)) (imm16 (_ BitVec 64)) (lane (_ BitVec 64))) (_ BitVec 64)
  (let ((shift (bvmul lane (_ bv16 64))))
    (bvor (bvand cur (bvnot (bvshl #x000000000000FFFF shift)))
          (bvshl imm16 shift))))

(define-fun mov_wide_eval ((v (_ BitVec 64))) (_ BitVec 64)
  (let ((l0 (lane_bits v (_ bv0 64)))
        (l1 (lane_bits v (_ bv1 64)))
        (l2 (lane_bits v (_ bv2 64)))
        (l3 (lane_bits v (_ bv3 64))))
    (ite (= v (_ bv0 64))
      (_ bv0 64)
      (ite (not (= l0 (_ bv0 64)))
        (let ((r0 (movz_val l0 (_ bv0 64))))
          (let ((r1 (ite (not (= l1 (_ bv0 64))) (movk_val r0 l1 (_ bv1 64)) r0)))
            (let ((r2 (ite (not (= l2 (_ bv0 64))) (movk_val r1 l2 (_ bv2 64)) r1)))
              (ite (not (= l3 (_ bv0 64))) (movk_val r2 l3 (_ bv3 64)) r2))))
        (ite (not (= l1 (_ bv0 64)))
          (let ((r1 (movz_val l1 (_ bv1 64))))
            (let ((r2 (ite (not (= l2 (_ bv0 64))) (movk_val r1 l2 (_ bv2 64)) r1)))
              (ite (not (= l3 (_ bv0 64))) (movk_val r2 l3 (_ bv3 64)) r2)))
          (ite (not (= l2 (_ bv0 64)))
            (let ((r2 (movz_val l2 (_ bv2 64))))
              (ite (not (= l3 (_ bv0 64))) (movk_val r2 l3 (_ bv3 64)) r2))
            (movz_val l3 (_ bv3 64))))))))

(push)
(declare-const v (_ BitVec 64))
(assert (not (= (mov_wide_eval v) v)))
(check-sat)
(pop)

; Encoding round-trip for MovZ (0xD2800000), MovK (0xF2800000), and Csel (0x9A800000).
(push)
(declare-const base (_ BitVec 32))
(declare-const dest (_ BitVec 32))
(declare-const imm16 (_ BitVec 32))
(declare-const shift_hw (_ BitVec 32))
(assert (or (= base #xD2800000) (= base #xF2800000)))
(assert (bvule dest (_ bv31 32)))
(assert (bvule imm16 (_ bv65535 32)))
(assert (bvule shift_hw (_ bv3 32)))
(define-fun w () (_ BitVec 32)
  (bvor base (bvor (bvshl shift_hw (_ bv21 32)) (bvor (bvshl imm16 (_ bv5 32)) dest))))
(assert (or
  (not (= (bvand w #xFF800000) base))
  (not (= (bvand w (_ bv31 32)) dest))
  (not (= (bvand (bvlshr w (_ bv5 32)) (_ bv65535 32)) imm16))
  (not (= (bvand (bvlshr w (_ bv21 32)) (_ bv3 32)) shift_hw))))
(check-sat)
(pop)

(push)
(declare-const dest (_ BitVec 32))
(declare-const left (_ BitVec 32))
(declare-const right (_ BitVec 32))
(declare-const cond (_ BitVec 32))
(assert (bvule dest (_ bv31 32)))
(assert (bvule left (_ bv31 32)))
(assert (bvule right (_ bv31 32)))
(assert (bvule cond (_ bv14 32)))
(define-fun cw () (_ BitVec 32)
  (bvor #x9A800000
    (bvor (bvshl right (_ bv16 32))
      (bvor (bvshl cond (_ bv12 32))
        (bvor (bvshl left (_ bv5 32)) dest)))))
(assert (or
  (not (= (bvand cw #xFFE00C00) #x9A800000))
  (not (= (bvand cw (_ bv31 32)) dest))
  (not (= (bvand (bvlshr cw (_ bv5 32)) (_ bv31 32)) left))
  (not (= (bvand (bvlshr cw (_ bv16 32)) (_ bv31 32)) right))
  (not (= (bvand (bvlshr cw (_ bv12 32)) (_ bv15 32)) cond))))
(check-sat)
(pop)
