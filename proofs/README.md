# Aux Engine Formal Proofs — Status & Receipts

These records cover part of [SPEC §5](../SPEC.md#5-memory-safety-and-formal-verification-policy).
Verus checks separate models; Rust conformance tests compare their properties with the implementation.
All four proof suites (Verus, SMT-ISLE, Kani, and exhaustive Loom) plus negative controls live in [`.github/workflows/proofs.yml`](../.github/workflows/proofs.yml) with strict mode mandatory (a missing or incomplete tool fails the job).

## Entry points

| Obligation (SPEC §5) | Artifact | Command | Negative control |
| --- | --- | --- | --- |
| GC tri-color SATB + cage safety (Verus model) | `proofs/verus/ae_gc_invariants.rs` | `AUX_STRICT_PROOFS=1 tools/proofs/run-verus.sh` (`--no-cheating`, strict default) | `tools/proofs/run-negative-controls.sh verus` |
| WHATWG URL state machine (Verus model) | `proofs/verus/ae_url_state_machine.rs` | `AUX_STRICT_PROOFS=1 tools/proofs/run-verus.sh` (`--no-cheating`, strict default) | `tools/proofs/run-negative-controls.sh verus` |
| GC & URL invariants vs implementation | `crates/ae-gc/tests/verus_model_conformance.rs`, `crates/ae-url/tests/verus_model_conformance.rs` | `cargo test -p ae-gc -p ae-url --test verus_model_conformance` | — |
| GC & URL bounded model checking (Kani) | `crates/ae-gc/src/kani_proofs.rs` (5 harnesses), `crates/ae-url/src/kani_proofs.rs` (5 harnesses) | `tools/proofs/run-kani.sh` | `tools/proofs/run-negative-controls.sh kani` |
| SATB coordination protocol (Loom) | `crates/ae-gc/tests/satb_loom_model.rs` | `tools/proofs/run-sanitizers.sh loom` / `loom-exhaustive` | `tools/proofs/run-negative-controls.sh loom` |
| ISLE lowering rules (SMT/Z3, all 20 ARM64 + 17 x86-64 rules) | `proofs/smt-isle/{add_imm_fits,arm64_int_rules,arm64_misc_rules,arm64_fp_rules,x86_64_rules}.smt2` + `arm64.rs::imm_model_tests` | `tools/proofs/run-smt.sh`; `cargo test -p ae-codegen imm_model` | `tools/proofs/run-negative-controls.sh smt` |
| Miri / ASan / TSan / libFuzzer | `tools/proofs/run-sanitizers.sh` (auto-detects host target triple; `AUX_SANITIZER_TARGET` override) | `tools/proofs/run-sanitizers.sh miri\|miri-strict\|asan\|tsan\|fuzz-url\|fuzz-ipc` | — |
| Unsafe ledger at floor, 0 violations | `security/unsafe-ledger.toml` + `docs/security/UNSAFE-FLOOR.md` | `cargo xtask ledger` | — |

## Local run receipts (historical / prior logs live in `evidence/`)

- Prior saved logs remain in `evidence/proofs/`, `evidence/sanitizers/`, and `evidence/fuzz/`.
- Note: `evidence/sanitizers/tsan-gc-concurrency.log` previously failed its 0.5 ms p99 latency budget under TSan instrumentation; TSan latency is intentionally not gated in `.github/workflows/proofs.yml`.
- All scripts write fresh logs under `target/proof-logs/` so local and CI runs never overwrite tracked `evidence/` files.

## Open (explicitly not claimed)

| Obligation | State | Bring-up plan |
| --- | --- | --- |
| Lean 4 deopt/OSR model (`ae-jit`) | Absent | Model guard + frame-reconstruction contract in `proofs/lean/` once Tier 2 guarded regions stabilize (N13) |
| Vest verified decoders (`ae-ipc-schema`) | Generator + fuzz targets exist; Vest extraction open | Wire `vest` codegen for the IPC schema; prove round-trip + bounded allocation |
| CHERI purecap canary | Absent | Run portable core (`ae-base`, `ae-gc` logical core, `ae-ipc` decoders) under CHERI-LLVM/QEMU purecap on the Linux fleet |
| 72h Fuzzilli + external red team | Plan + harness only (see `docs/security/REDTEAM-PACK.md`) | Provision JIT fleet; launch 72h differential run; onboard bounty |

## Rules for this directory

1. Every model has its exact verification command and negative control in the table above.
2. A model without an executable bridge test (`tests/…conformance`) is marked `model-only` — never presented as extracted.
3. Missing or incomplete proof tools fail closed (non-zero exit). Scripts avoid `cmd | tee` pipelines in POSIX `sh` so failing tool exit codes are never masked.
4. `tools/proofs/run-smt.sh` parses `ISLE_RULES` in `crates/ae-codegen/src/lower.rs` and `X86_ISLE_RULES` in `crates/ae-codegen/src/x86_64.rs` and fails if any rule lacks an SMT proof reference in `proofs/smt-isle/*.smt2`.
5. Pinned tool versions and SHA-256 digests in `.github/workflows/proofs.yml`: Verus `0.2026.12.20.7c69201` (toolchain `1.100.1`), Z3 `4.15.4` (`x64-glibc-2.39` for `ubuntu-24.04`), Kani `0.68.0` (toolchain `nightly-2026-08-21`), and Rust `1.99.0` for Loom.
