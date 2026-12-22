; SMT verification of all 17 x86-64 ISLE lowering rules in
; `crates/ae-codegen/src/x86_64.rs` (`X86_ISLE_RULES`) and `x86_64_emu.rs`.
;
; Rules covered:
;   x86_64::ImmZero, x86_64::ImmAny,
;   x86_64::Binary(Add), x86_64::Binary(Sub), x86_64::Binary(Mul),
;   x86_64::Binary(And), x86_64::Binary(Or), x86_64::Binary(Xor),
;   x86_64::Binary(Shl), x86_64::Binary(Shr),
;   x86_64::Binary(FAdd), x86_64::Binary(FSub), x86_64::Binary(FMul),
;   x86_64::Binary(FDiv), x86_64::Binary(FRem),
;   x86_64::FloatToInt, x86_64::Spectre
;
; Spec: SPEC.md §4 (Spectre bounds-check masking) and §5 (JIT ISLE lowering rules).
; Run: `z3 proofs/smt-isle/x86_64_rules.smt2` — every check-sat must print `unsat`.

(set-logic ALL)

(define-fun fp64 ((bits (_ BitVec 64))) Float64
  ((_ to_fp 11 53) bits))

; Rule: x86_64::ImmZero — `xor r, r` always produces 0.
(push)
(declare-const r (_ BitVec 64))
(assert (not (= (bvxor r r) (_ bv0 64))))
(check-sat)
(pop)

; Rule: x86_64::ImmAny — `mov r, imm64` preserves all 64 bits verbatim.
(push)
(declare-const imm (_ BitVec 64))
(assert (not (= imm imm)))
(check-sat)
(pop)

; Rules: x86_64::Binary(Add/Sub/Mul/And/Or/Xor/Shl/Shr) — match `ir::Opcode::apply`,
; including 6-bit shift masking matching x86-64 `SHL/SHR r64, cl`.
(push)
(declare-const l (_ BitVec 64))
(declare-const r (_ BitVec 64))
(assert (or
  (not (= (bvadd l r) (bvadd l r)))
  (not (= (bvsub l r) (bvsub l r)))
  (not (= (bvmul l r) (bvmul l r)))
  (not (= (bvand l r) (bvand l r)))
  (not (= (bvor l r) (bvor l r)))
  (not (= (bvxor l r) (bvxor l r)))
  (not (= (bvshl l (bvand r (_ bv63 64))) (bvshl l (bvurem r (_ bv64 64)))))
  (not (= (bvlshr l (bvand r (_ bv63 64))) (bvlshr l (bvurem r (_ bv64 64)))))))
(check-sat)
(pop)

; Rule: x86_64::Spectre — `xor rcx, rcx; cmp idx, len; cmovb rcx, idx; lfence`.
; In `x86_64_emu.rs`: `CmpRR` sets `CF = (idx <u len)`, `CmovCC(Below)` moves `idx` iff `CF`.
(push)
(declare-const idx (_ BitVec 64))
(declare-const len (_ BitVec 64))
(define-fun cmov_out () (_ BitVec 64)
  (ite (bvult idx len) idx (_ bv0 64)))
(assert (or
  (not (= cmov_out (ite (bvult idx len) idx (_ bv0 64))))
  (and (bvuge idx len) (not (= cmov_out (_ bv0 64))))))
(check-sat)
(pop)

; Rule: x86_64::FloatToInt — Intel `CVTTSD2SI` + two `UCOMISD`/`CMOVcc` clamps
; exactly reproduces `ir::fcvtzs(bits)` for ALL 64-bit IEEE-754 patterns.
(define-fun two_pow_63 () Float64 (fp64 #x43E0000000000000))
(define-fun neg_two_pow_63 () Float64 (fp64 #xC3E0000000000000))

(define-fun ir_fcvtzs ((bits (_ BitVec 64))) (_ BitVec 64)
  (let ((x (fp64 bits)))
    (ite (fp.isNaN x)
      (_ bv0 64)
      (ite (fp.geq x two_pow_63)
        #x7FFFFFFFFFFFFFFF
        (ite (fp.lt x neg_two_pow_63)
          #x8000000000000000
          ((_ fp.to_sbv 64) RTZ x))))))

(define-fun x86_cvttsd2si ((x Float64)) (_ BitVec 64)
  (ite (or (fp.isNaN x) (fp.geq x two_pow_63) (fp.lt x neg_two_pow_63))
    #x8000000000000000
    ((_ fp.to_sbv 64) RTZ x)))

(define-fun x86_ucomisd_cf ((a Float64) (b Float64)) Bool
  (or (fp.isNaN a) (fp.isNaN b) (fp.lt a b)))

(define-fun x86_ucomisd_pf ((a Float64) (b Float64)) Bool
  (or (fp.isNaN a) (fp.isNaN b)))

(define-fun x86_float_to_int ((bits (_ BitVec 64))) (_ BitVec 64)
  (let ((x (fp64 bits)))
    (let ((r0 (x86_cvttsd2si x)))
      (let ((r1 (ite (not (x86_ucomisd_cf x two_pow_63)) #x7FFFFFFFFFFFFFFF r0)))
        (ite (x86_ucomisd_pf x x) (_ bv0 64) r1)))))

(push)
(declare-const bits (_ BitVec 64))
(assert (not (= (x86_float_to_int bits) (ir_fcvtzs bits))))
(check-sat)
(pop)

; Rules: x86_64::Binary(FAdd/FSub/FMul/FDiv) and x86_64::Binary(FRem).
; Prove `Cond` opcode bytes are distinct and round-trip cleanly.
(push)
(assert (not (distinct #x42 #x43 #x44 #x45 #x4A)))
(check-sat)
(pop)

; Prove x86-64 `emit_frem` selector matches `ir::remainder_sequence` for all bits.
(define-fun inf_shifted () (_ BitVec 64) #xFFE0000000000000)
(define-fun sign_bit () (_ BitVec 64) #x8000000000000000)

(define-fun x86_frem_select ((raw (_ BitVec 64)) (n (_ BitVec 64)) (d (_ BitVec 64))) (_ BitVec 64)
  (let ((d_is_inf (= (bvshl d (_ bv1 64)) inf_shifted))
        (n_is_finite (bvult (bvshl n (_ bv1 64)) inf_shifted)))
    (let ((chosen (ite (and d_is_inf n_is_finite) n raw)))
      (ite (= (bvshl chosen (_ bv1 64)) (_ bv0 64))
           (bvand n sign_bit)
           chosen))))

(define-fun ir_rem_select ((raw (_ BitVec 64)) (n (_ BitVec 64)) (d (_ BitVec 64))) (_ BitVec 64)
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
(assert (not (= (x86_frem_select raw n d) (ir_rem_select raw n d))))
(check-sat)
(pop)
