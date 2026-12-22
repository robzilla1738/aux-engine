# Perf Tuning Runbook: PGO, LTO, BOLT, SIMD (N20)

[SPEC §23](../SPEC.md#23-performance-memory-and-energy-engineering) sets
the optimization targets. The profiles and scripts below are available on
`main`. PGO and BOLT measurements on pinned hardware remain open.

## Profiles (`Cargo.toml`)

| Profile | Use | Flags |
| --- | --- | --- |
| `release` (default) | CI, dev perf, correctness | `lto = "thin"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"` |
| `release-pgo` | PGO-optimized release | Inherits `release`, `lto = "fat"`; built with `-Cprofile-use` after training |
| `dist` | Pinned-lab / release candidate | `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`, `opt-level = 3` |

Thin LTO stays the default so incremental CI stays fast. Fat LTO is reserved
for PGO/dist builds where the extra link time pays off.

## PGO (profile-guided optimization)

[The training script](../tools/perf/pgo.sh) instruments a release build,
runs `perf_lab`, merges profiles with `llvm-profdata` or `rust-profdata`,
and rebuilds with `-Cprofile-use` and the `release-pgo` profile.

Two limitations matter before using it for a measurement.

- The script clears `PGO_DIR` at startup. Its default is the shared path
  `/tmp/ae-pgo`. Use a new, disposable directory dedicated to this checkout.
- The render loop looks for `evidence/render/*.html` and ignores render
  failures. The [tracked pages](../crates/ae-shell-headless/tests/pages/)
  live elsewhere. A successful exit gives no evidence of fixture training.
  Confirm both binaries were built and the pages rendered before reporting
  a mixed workload.

## BOLT / Propeller (post-link layout)

- Linux x86-64/arm64 only, after a `dist` or `release-pgo` build:
  `tools/perf/bolt.sh --binary target/dist/perf_lab` replaces the input
  binary on success. Preserve a separate baseline for comparison.
- Uses `llvm-bolt` when present; otherwise prints a message and
  leaves the binary untouched.
- macOS: BOLT is unsupported; the script is a documented no-op there.
- Propeller is tracked for future LLVM support; no flags are shipped until
  the pinned toolchain supports them.

## SIMD plans

`ae-base` currently provides atoms, identities, slots, a fast hasher, the phase
trace, and the native stack budget. Runtime dispatch
for ARM and x86 SIMD variants remains planned. Compare each implementation
against the scalar path before claiming equivalent results.

## Local baseline

```fish
cargo build --release -p ae-renderer
tools/perf/lab.sh --out target/lab.json --enforce
```

Review `target/lab.json` and `target/lab.json.host`. For a tuning change,
collect before and after reports on the same hardware and use the
[performance lab noise rules](perf-lab.md#noise-aware-gating).
