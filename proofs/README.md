# Aux Engine Formal Proofs — Status & Receipts

> Owner: N20 (Formal Proof Closure). Canonical contract: `SPEC.md §5`
> (Memory-Safety and Formal Verification Policy). Every claim below names
> the exact command that reproduces it; receipts live in `evidence/proofs/`.

## Closed (machine-checked on this branch)

| Obligation (SPEC §5) | Artifact | Command | Receipt |
| --- | --- | --- | --- |
| GC tri-color SATB + cage safety (model) | `proofs/verus/ae_gc_invariants.rs` | `tools/proofs/run-verus.sh` (`--no-cheating`) | `evidence/proofs/verus-ae-gc.log`: **4 verified, 0 errors** (Verus 0.2026.12.10, rustc 1.100.1) |
| WHATWG URL state machine (model) | `proofs/verus/ae_url_state_machine.rs` | `tools/proofs/run-verus.sh` (`--no-cheating`) | `evidence/proofs/verus-ae-url.log`: **13 verified, 0 errors** (Verus 0.2026.12.10, rustc 1.100.1) |
| GC invariants vs implementation | `crates/ae-gc/tests/verus_model_conformance.rs` (4 tests + 1 ignored full-domain sweep) | `cargo test -p ae-gc --test verus_model_conformance` | verify log |
| URL invariants vs implementation | `crates/ae-url/tests/verus_model_conformance.rs` (5 tests; Rust mirror of the Verus transition/rank/port functions, exhaustive over the finite input space) | `cargo test -p ae-url --test verus_model_conformance` | verify log |
| GC compressed-ptr Kani harnesses (5) | `crates/ae-gc/src/kani_proofs.rs` (execution deferred — see Open) | `cargo kani -p ae-gc` (proof fleet) | — |
| URL Kani harnesses (4) | `crates/ae-url/src/kani_proofs.rs` (execution deferred — see Open) | `cargo kani -p ae-url` (proof fleet) | — |
| SATB coordination protocol (Loom) | `crates/ae-gc/tests/satb_loom_model.rs` | `cargo test -p ae-gc --test satb_loom_model`; exhaustive: `RUSTFLAGS="--cfg loom" cargo test -p ae-gc --test satb_loom_model` | `evidence/proofs/loom-satb.log` |
| ISLE `add_imm`/`sub_imm` predicate soundness + completeness | `proofs/smt-isle/add_imm_fits.smt2` (z3: `unsat, unsat`) + `arm64.rs::imm_model_tests` agreement test | `z3 proofs/smt-isle/add_imm_fits.smt2`; `cargo test -p ae-codegen imm_model` | `evidence/proofs/smt-add-imm.log` |
| Miri strict provenance (URL model) | `crates/ae-url/tests/verus_model_conformance.rs` (`model_*`) | `tools/proofs/run-sanitizers.sh` (MIRI job) / `MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-symbolic-alignment-check" cargo +nightly miri test -p ae-url --test verus_model_conformance model_` | `evidence/proofs/miri-url-model.log` + `evidence/sanitizers/miri-url-strict.log`: **3 passed, 0 failed** (nightly Miri) |
| TSan concurrency (base + GC SATB) | `crates/ae-base` lib; `crates/ae-gc/tests/satb_loom_model.rs` | `RUSTFLAGS="-Zsanitizer=thread" cargo +nightly test -Zbuild-std --target aarch64-apple-darwin` | `evidence/sanitizers/tsan-ae-base.log` (4/4), `tsan-loom-model.log`: **no data races**. Note: `satb_latency`'s p99<0.5 ms timing assertion fails under TSan instrumentation on a loaded host (measured p99 17.4 ms, max 174 ms — scheduling noise, no race warnings); sub-0.5 ms acceptance is pinned-perf-lab gated (N20 open), never claimed from this host. |
| ASan (URL conformance) | `crates/ae-url/tests/verus_model_conformance.rs` | `RUSTFLAGS="-Zsanitizer=address" cargo +nightly test -Zbuild-std --target aarch64-apple-darwin -p ae-url` | `evidence/sanitizers/asan-url-conformance.log` |
| Bounded libFuzzer (url 240s + ipc 120s) | `fuzz/fuzz_targets/url_parse.rs` (new), `ipc_schema_decode.rs` | `cargo +nightly fuzz run <target> …` | `evidence/fuzz/url-parse-240s.log` (377,842 execs, 0 crashes), `evidence/fuzz/ipc-schema-120s.log` (55,333 execs, 0 crashes) |
| Unsafe ledger at floor, 0 violations | `security/unsafe-ledger.toml` + `docs/security/UNSAFE-FLOOR.md` | `cargo xtask ledger` | verify log |

## Open (explicitly not claimed)

| Obligation | State | Bring-up plan |
| --- | --- | --- |
| Kani execution in CI | Harnesses written; Kani toolchain not provisioned on this host or CI | Provision `cargo-kani` on the proof fleet; run `evidence/proofs/kni-*.log` into receipts; then add a blocking CI job |
| Lean 4 deopt/OSR model (`ae-jit`) | Absent | Model guard + frame-reconstruction contract in `proofs/lean/` once Tier 2 guarded regions stabilize (N13) |
| SMT-ISLE full rule table | 1 of ~20 rules proven (`add_imm` family) | Extend `proofs/smt-isle/` rule by rule; each rule ships with an `imm_model`-style agreement test |
| Vest verified decoders (`ae-ipc-schema`) | Generator + fuzz targets exist; Vest extraction open | Wire `vest` codegen for the IPC schema; prove round-trip + bounded allocation |
| CHERI purecap canary | Absent | Run portable core (`ae-base`, `ae-gc` logical core, `ae-ipc` decoders) under CHERI-LLVM/QEMU purecap on the Linux fleet |
| 72h Fuzzilli + external red team | Plan + harness only (see `docs/security/REDTEAM-PACK.md`) | Provision JIT fleet; launch 72h differential run; onboard bounty |

## Rules for this directory

1. Every model file states the exact verification command in its header.
2. A model without an executable bridge test (`tests/…conformance`) is
   marked `model-only` in the table above — never presented as extracted.
3. `tools/proofs/run-verus.sh` is the single entry point for Verus runs so
   CI and developers use identical flags (`--no-cheating`).
