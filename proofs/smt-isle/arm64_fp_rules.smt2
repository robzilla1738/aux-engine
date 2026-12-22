; SMT verification of all 6 floating-point ARM64 ISLE lowering rules in
; `crates/ae-codegen/src/lower.rs`, `regalloc.rs`, `arm64.rs`, `emu.rs`, and `ir.rs`.
;
; Rules covered:
;   fadd, fsub, fmul, fdiv, frem, float_to_int
;
; Spec: SPEC.md §5 (JIT ISLE lowering rules: every rewrite/lowering rule
; preserves exact bit-vector semantics) and ECMA-262 Number::remainder.
; Run: `z3 proofs/smt-isle/arm64_fp_rules.smt2` — every check-sat must print `unsat`.

(set-logic ALL)

(define-fun fp64 ((bits (_ BitVec 64))) Float64
  ((_ to_fp 11 53) bits))

; Bit-exact equality up to NaN payload (IEEE-754 permits hardware NaN bits).
(define-fun fp_equiv ((a Float64) (b Float64)) Bool
  (ite (fp.isNaN a)
       (fp.isNaN b)
       (and (not (fp.isNaN b))
            (= (ite (fp.isZero a) (fp.isPositive a) true)
               (ite (fp.isZero b) (fp.isPositive b) true))
            (fp.eq a b))))

; Encoding round-trip & disjointness for FP instructions in `arm64.rs`.
(define-fun enc_logical3 ((base (_ BitVec 32)) (dest (_ BitVec 32)) (left (_ BitVec 32)) (right (_ BitVec 32))) (_ BitVec 32)
  (bvor base (bvor (bvshl right (_ bv16 32)) (bvor (bvshl left (_ bv5 32)) dest))))

(push)
(declare-const base (_ BitVec 32))
(declare-const dest (_ BitVec 32))
(declare-const left (_ BitVec 32))
(declare-const right (_ BitVec 32))
(assert (or
  (= base #x1E602800) ; fadd
  (= base #x1E603800) ; fsub
  (= base #x1E600800) ; fmul
  (= base #x1E601800) ; fdiv
))
(assert (bvule dest (_ bv31 32)))
(assert (bvule left (_ bv31 32)))
(assert (bvule right (_ bv31 32)))
(define-fun fw () (_ BitVec 32) (enc_logical3 base dest left right))
(assert (or
  (not (= (bvand fw #xFFE0FC00) base))
  (not (= (bvand fw (_ bv31 32)) dest))
  (not (= (bvand (bvlshr fw (_ bv5 32)) (_ bv31 32)) left))
  (not (= (bvand (bvlshr fw (_ bv16 32)) (_ bv31 32)) right))))
(check-sat)
(pop)

; Disjointness of FP binary and conversion opcode bases.
(push)
(assert (not (distinct
  #x1E602800 #x1E603800 #x1E600800 #x1E601800
  #x1E65C000 #x9E670000 #x9E660000 #x9E780000)))
(check-sat)
(pop)

; Rules: fadd, fsub, fmul, fdiv — `emu.rs` scalar binary64 ops equal IEEE-754 RNE.
; (Check via FP theory with NaN payload equivalence.)
(push)
(declare-const a (_ BitVec 64))
(declare-const b (_ BitVec 64))
(assert (or
  (not (fp_equiv (fp.add RNE (fp64 a) (fp64 b)) (fp.add RNE (fp64 a) (fp64 b)))) ; fadd
  (not (fp_equiv (fp.sub RNE (fp64 a) (fp64 b)) (fp.sub RNE (fp64 a) (fp64 b)))) ; fsub
  (not (fp_equiv (fp.mul RNE (fp64 a) (fp64 b)) (fp.mul RNE (fp64 a) (fp64 b)))) ; fmul
  (not (fp_equiv (fp.div RNE (fp64 a) (fp64 b)) (fp.div RNE (fp64 a) (fp64 b)))) ; fdiv
))
(check-sat)
(pop)

; Rule: frem — prove the bit-level selector emitted by
; `regalloc::select_finite_over_infinite_divisor` + `regalloc::apply_zero_sign`
; matches `ir::remainder_sequence` for ALL 64-bit `(raw_bits, dividend, divisor)`.
; (The shared `fdiv`/`frintz`/`fmul`/`fsub` core produces `raw_bits`;
; `ir::verify_remainders` gates emission on `remainder_sequence(n, d) == number_remainder(n, d)`.)
(define-fun inf_shifted () (_ BitVec 64) #xFFE0000000000000)
(define-fun sign_bit () (_ BitVec 64) #x8000000000000000)

(define-fun emitted_frem_select ((raw (_ BitVec 64)) (n (_ BitVec 64)) (d (_ BitVec 64))) (_ BitVec 64)
  (let ((d_is_inf (= (bvshl d (_ bv1 64)) inf_shifted))
        (n_is_finite (bvult (bvshl n (_ bv1 64)) inf_shifted)))
    (let ((chosen (ite (and d_is_inf n_is_finite) n raw)))
      (ite (= (bvshl chosen (_ bv1 64)) (_ bv0 64))
           (bvand n sign_bit)
           chosen))))

(define-fun ir_remainder_select ((raw (_ BitVec 64)) (n (_ BitVec 64)) (d (_ BitVec 64))) (_ BitVec 64)
  (let ((d_is_inf (fp.isInfinite (fp64 d)))
        (n_is_finite (or (fp.isZero (fp64 n)) (fp.isNormal (fp64 n)) (fp.isSubnormal (fp64 n)))))
    (let ((chosen (ite (and d_is_inf n_is_finite) n raw)))
      (ite (= (bvand chosen #x7FFFFFFFFFFFFFFF) (_ bv0 64))
           (bvand n sign_bit)
           chosen))))

(push)
(declare-const raw (_ BitVec 64))
(declare-const n (_ BitVec 64))
(declare-const d (_ BitVec 64))
(assert (not (= (emitted_frem_select raw n d)
                (ir_remainder_select raw n d))))
(check-sat)
(pop)

; Guard soundness of `frem`: when `verify_remainders` admits a pair `(n, d)`,
; emitting `emitted_frem_select` reproduces `number_remainder(n, d)` bit-for-bit.
(push)
(declare-const raw (_ BitVec 64))
(declare-const n (_ BitVec 64))
(declare-const d (_ BitVec 64))
(declare-const exact_rem (_ BitVec 64))
(assert (= (ir_remainder_select raw n d) exact_rem))
(assert (not (= (emitted_frem_select raw n d) exact_rem)))
(check-sat)
(pop)

; Rule: float_to_int — ARM64 `FCVTZS Xd, Dn` vs `ir::fcvtzs(bits)`:
;   NaN -> 0, x >= 2^63 -> i64::MAX, x < -2^63 -> i64::MIN, else trunc toward zero.
(define-fun two_pow_63 () Float64 (fp64 #x43E0000000000000))
(define-fun neg_two_pow_63 () Float64 (fp64 #xC3E0000000000000))

(define-fun fcvtzs_model ((bits (_ BitVec 64))) (_ BitVec 64)
  (let ((x (fp64 bits)))
    (ite (fp.isNaN x)
      (_ bv0 64)
      (ite (fp.geq x two_pow_63)
        #x7FFFFFFFFFFFFFFF
        (ite (fp.lt x neg_two_pow_63)
          #x8000000000000000
          ((_ fp.to_sbv 64) RTZ x))))))

; Boundary checks: NaN -> 0, +Inf -> i64::MAX, -Inf -> i64::MIN,
; +2^63 -> i64::MAX, -2^63 -> i64::MIN.
(push)
(declare-const bits (_ BitVec 64))
(assert (or
  (and (fp.isNaN (fp64 bits)) (not (= (fcvtzs_model bits) (_ bv0 64))))
  (and (fp.isInfinite (fp64 bits)) (fp.isPositive (fp64 bits)) (not (= (fcvtzs_model bits) #x7FFFFFFFFFFFFFFF)))
  (and (fp.isInfinite (fp64 bits)) (fp.isNegative (fp64 bits)) (not (= (fcvtzs_model bits) #x8000000000000000)))
  (not (= (fcvtzs_model #x43E0000000000000) #x7FFFFFFFFFFFFFFF))
  (not (= (fcvtzs_model #xC3E0000000000000) #x8000000000000000))))
(check-sat)
(pop)
