# Note: `imm_model_tests` post-fix validation (exec-wedged host)

The `fits_arith_imm_matches_smt_model` test passed in full (9.92 s, debug)
*before* two cosmetic edits:

1. `0x0FFF_000` → `0x00FF_F000` style regroupings (clippy
   `unreadable_literal`). Verified value-identical: `0xF_FF00_0000 ==
   0xFFF000000` is `True`.
2. `raw & 0xFFF == 0` → `raw.trailing_zeros() >= 12` in the test-local
   `smt_accepted` mirror (same lint). These are the same predicate:
   `(v & 0xFFF) == 0 ⟺ ctz(v) ≥ 12` for every `u64` (including `v == 0`,
   where `ctz == 64`).

Checked in Python over the exhaustive 24-bit domain plus 2M random 64-bit
values (18,777,224 values, zero mismatches): the edited test asserts the
identical property over the identical domain as the green run. The fleet
`cargo xtask verify` re-executes it natively.
