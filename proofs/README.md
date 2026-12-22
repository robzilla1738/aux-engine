# Aux Engine Formal Proofs — Status & Receipts

These records cover part of [SPEC §5](../SPEC.md#5-memory-safety-and-formal-verification-policy).
The saved results describe earlier runs. Verus checks separate models.
The Rust conformance tests compare their properties with the implementation.
See [current status](../docs/STATUS.md) for the N20 acceptance state.

## Recorded checks

| Obligation (SPEC §5) | Artifact | Command | Receipt |
| --- | --- | --- | --- |
| GC tri-color SATB + cage safety (model) | `proofs/verus/ae_gc_invariants.rs` | `tools/proofs/run-verus.sh` (`--no-cheating`) | `evidence/proofs/verus-ae-gc.log`: **4 verified, 0 errors** (Verus 0.2026.12.10, rustc 1.100.1) |
| WHATWG URL state machine (model) | `proofs/verus/ae_url_state_machine.rs` | `tools/proofs/run-verus.sh` (`--no-cheating`) | `evidence/proofs/verus-ae-url.log`: **13 verified, 0 errors** (Verus 0.2026.12.10, rustc 1.100.1) |
| GC invariants vs implementation | `crates/ae-gc/tests/verus_model_conformance.rs` (4 tests + 1 ignored full-domain sweep) | `cargo test -p ae-gc --test verus_model_conformance` | verify log |
| URL invariants vs implementation | `crates/ae-url/tests/verus_model_conformance.rs` (5 tests; Rust mirror of the Verus transition/rank/port functions, exhaustive over the finite input space) | `cargo test -p ae-url --test verus_model_conformance` | verify log |
| SATB coordination protocol (Loom) | `crates/ae-gc/tests/satb_loom_model.rs` | `cargo test -p ae-gc --test satb_loom_model`; exhaustive: `RUSTFLAGS="--cfg loom" cargo test -p ae-gc --test satb_loom_model` | `evidence/proofs/loom-satb.log` |
| ISLE `add_imm`/`sub_imm` predicate soundness + completeness | `proofs/smt-isle/add_imm_fits.smt2` (z3: `unsat, unsat`) + `arm64.rs::imm_model_tests` agreement test | `z3 proofs/smt-isle/add_imm_fits.smt2`; `cargo test -p ae-codegen imm_model` | `evidence/proofs/smt-add-imm.log` |
| URL model under Miri | `crates/ae-url/tests/verus_model_conformance.rs` | `tools/proofs/run-sanitizers.sh miri` and `tools/proofs/run-sanitizers.sh miri-strict` | [Default](../evidence/proofs/miri-url-model.log) and [strict provenance](../evidence/sanitizers/miri-url-strict.log) each passed 3 tests |
| TSan on base and GC | `ae-base` library and `ae-gc` concurrency tests | `tools/proofs/run-sanitizers.sh tsan` | [Base](../evidence/sanitizers/tsan-ae-base.log) passed 4 tests. [GC latency](../evidence/sanitizers/tsan-gc-concurrency.log) **failed** with a p99 of 17.44 ms against a 0.5 ms budget. No separate TSan result for Loom is recorded. |
| ASan on URL conformance | `crates/ae-url/tests/verus_model_conformance.rs` | `tools/proofs/run-sanitizers.sh asan` | [5 tests passed](../evidence/sanitizers/asan-url-conformance.log) |
| Bounded libFuzzer (url 240s + ipc 120s) | `fuzz/fuzz_targets/url_parse.rs`, `ipc_schema_decode.rs` | Commands in the linked [URL](../evidence/fuzz/url-parse-240s.log) and [IPC](../evidence/fuzz/ipc-schema-120s.log) logs | `evidence/fuzz/url-parse-240s.log` (377,842 execs, 0 crashes), `evidence/fuzz/ipc-schema-120s.log` (55,333 execs, 0 crashes) |
| Unsafe ledger at floor, 0 violations | `security/unsafe-ledger.toml` + `docs/security/UNSAFE-FLOOR.md` | `cargo xtask ledger` | verify log |

## Open (explicitly not claimed)

| Obligation | State | Bring-up plan |
| --- | --- | --- |
| Kani execution | Five [GC](../crates/ae-gc/src/kani_proofs.rs) and four [URL](../crates/ae-url/src/kani_proofs.rs) harnesses exist. Execution is pending. | Run `cargo kani -p ae-gc` and `cargo kani -p ae-url` on the proof fleet, save both logs, then add a blocking CI job |
| Lean 4 deopt/OSR model (`ae-jit`) | Absent | Model guard + frame-reconstruction contract in `proofs/lean/` once Tier 2 guarded regions stabilize (N13) |
| SMT-ISLE full rule table | 1 of ~20 rules proven (`add_imm` family) | Extend `proofs/smt-isle/` rule by rule; each rule ships with an `imm_model`-style agreement test |
| Vest verified decoders (`ae-ipc-schema`) | Generator + fuzz targets exist; Vest extraction open | Wire `vest` codegen for the IPC schema; prove round-trip + bounded allocation |
| CHERI purecap canary | Absent | Run portable core (`ae-base`, `ae-gc` logical core, `ae-ipc` decoders) under CHERI-LLVM/QEMU purecap on the Linux fleet |
| 72h Fuzzilli + external red team | Plan + harness only (see `docs/security/REDTEAM-PACK.md`) | Provision JIT fleet; launch 72h differential run; onboard bounty |

## Rules for this directory

1. Every model has its exact verification command in the table above.
2. A model without an executable bridge test (`tests/…conformance`) is
   marked `model-only` in the table above — never presented as extracted.
3. `tools/proofs/run-verus.sh` is the single entry point for Verus runs, so
   every run uses the same flags (`--no-cheating`). It writes its logs under
   `target/proof-logs/`; the receipts above are copies saved by hand. CI does
   not run Verus yet.
