# Aux Engine Lean 4 Proofs & `SPEC.md §5` Traceability (`TRUTH-22`)

Pinned toolchain: `leanprover/lean4:v4.20.0` (verified with zero `sorry`, zero
`admit`, zero custom axioms, zero `native_decide`).

## Modules

- `AuxProofs/DeoptOsr.lean` (11 theorems): formal model mirroring
  `crates/ae-jit/src/safepoint.rs` (`FrameLayout`, `StackMap`, `publish`,
  `deopt`), `crates/ae-codegen/src/regalloc.rs` (`PhysicalHome`,
  `RootLocation`, `DeoptPoint`), and `crates/ae-js-vm/src/exec/jit/deopt.rs`
  (`SnapshotValue`, `SnapshotSlot`, `rebuild_frame`), plus loop OSR
  enter/deopt identity.
- `AuxProofs/IpcWire.lean` (15 theorems): formal model mirroring
  `crates/ae-ipc-schema/src/generated/wire.rs` (`u16le`, `u32le`, canonical
  `bool`, 5-byte interface header, bounded `bytes`, `read_vec_len`
  pre-allocation bound, `finish` trailing-byte rejection, sequential unique
  non-zero `handle`) and `crates/ae-ipc-schema/src/legacy_bridge.rs`
  (`VersionRange` `min_version <= max_version` and canonical non-malleability).
- `verify.sh`: strict runner (fails if `lean`/`lake` missing), forbidden-token
  scan, `#print axioms` audit across all 26 theorems, and 2 isolated red-first
  negative controls (dropped live GC root in `DeoptOsr`, off-by-one inverted
  version range in `IpcWire`).

## Run

```sh
proofs/lean/verify.sh
cargo test -p ae-ipc-schema
```

## `SPEC.md §5` Formally Verified Components Traceability Matrix

| `SPEC.md §5` Component | Status | Passing Check / Owning Packet |
| --- | --- | --- |
| **IPC message decoders** | **Covered (`TRUTH-22`, `HOST-10b`)** | `proofs/lean/AuxProofs/IpcWire.lean` (`proofs/lean/verify.sh`, 15 theorems + negative control); `crates/ae-ipc-schema/tests/verified_decoders.rs` (15 `.vest` specs bound parity, canonical round-trip, handle/bool/trailing/truncation/adversarial sweep); `crates/ae-ipc-schema/tests/{host10b_contracts,idl_contracts}.rs` (`cargo test -p ae-ipc-schema`). Note: Vest-to-Rust extraction itself remains owned by `HOST-10b` follow-up / Verus `vest` integration. |
| **JIT speculation, guards, OSR & deopt** | **Covered (`TRUTH-22`, `TRUTH-24`)** | `proofs/lean/AuxProofs/DeoptOsr.lean` (`proofs/lean/verify.sh`, 11 theorems + negative control); `fuzz/fuzzilli/` (`TRUTH-24`, multi-tier + V8 differential fuzzer & seeded miscompile control). |
| Media, image, font, & PDF container parsers | Open (owned) | Container decoders/fuzz targets: `IMG-01`, `MEDIA-01`, `MEDIA-03`, `PDF-01`, `TRUTH-23` (Vest-verified extraction not yet wired). |
| WHATWG URL parser | Passing (`TRUTH-21`) | `proofs/verus/ae_url_state_machine.rs`, `crates/ae-url/src/kani_proofs.rs`, `crates/ae-url/tests/verus_model_conformance.rs` (`.github/workflows/proofs.yml`). |
| JIT ISLE lowering rules | Passing (`TRUTH-21`) | `proofs/smt-isle/*.smt2` (`tools/proofs/run-smt.sh`, `.github/workflows/proofs.yml`, all 20 ARM64 + 17 x86-64 rules). |
| Bounds-check elimination | Open (owned) | `JS-21` (Sea-of-Nodes optimizer / range analysis) and `JS-22` (Cranelift-verified peak backend). |
| GC barriers, safepoints, & cage safety | Passing (`TRUTH-21`) | `proofs/verus/ae_gc_invariants.rs`, `crates/ae-gc/src/kani_proofs.rs`, `crates/ae-gc/tests/{verus_model_conformance,satb_loom_model}.rs` (`.github/workflows/proofs.yml`). |
| Regex linear engine | Open (owned) | `JS-11` (RegExp conformance & linear engine equivalence proof). |
| Pointer provenance audit | Passing (Miri) / Open (CHERI) | Miri strict provenance via `tools/proofs/run-sanitizers.sh miri-strict` (`TRUTH-21`); CHERI purecap CI canary owned by `PLAT-01` / `SEC-01`. |

## Honest Scope Disclosures

- Both Lean modules prove properties of **models** mirroring the Rust source
  (`safepoint.rs`, `regalloc.rs`, `deopt.rs`, `wire.rs`, `legacy_bridge.rs`) —
  they are not machine-extracted from `rustc` MIR or `verus` AST.
- `crates/ae-ipc-schema/tests/verified_decoders.rs` bridges the model to the
  real compiled Rust decoders and all 15 `.vest` spec files.
- `crates/ae-ipc-schema/vest/*.vest` specs are validated for existence,
  bound parity, and canonical decoder equivalence; running the external `vest`
  Verus compiler on `.vest` files is not installed in this environment.
