# Perf Tuning Runbook: PGO, LTO, BOLT, SIMD (N20)

Spec: Aux Engine SPEC §23 (release optimization). This is the reproducible
recipe the pinned lab uses. No benchmark-specific flags; the same binary
serves benchmarks and real pages.

## Profiles (`Cargo.toml`)

| Profile | Use | Flags |
| --- | --- | --- |
| `release` (default) | CI, dev perf, correctness | `lto = "thin"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"` |
| `release-pgo` | PGO-optimized release | Inherits `release`, `lto = "fat"`; built with `-Cprofile-use` after training |
| `dist` | Pinned-lab / release candidate | `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`, `opt-level = 3` |

Thin LTO stays the default so incremental CI stays fast. Fat LTO is reserved
for PGO/dist builds where the extra link time pays off.

## PGO (profile-guided optimization)

LLVM PGO, three stages, driven by `tools/perf/pgo.sh`:

1. Instrument: `RUSTFLAGS="-Cprofile-generate=/tmp/ae-pgo" cargo build --release --bin perf_lab --bin ae-shell-headless`.
2. Train on representative work (never on the benchmark alone):
   `perf_lab` local workload + startup + memory corpus + `render` of the
   committed fixtures. The script does exactly this.
3. Optimize: merge with `llvm-profdata` and rebuild with
   `RUSTFLAGS="-Cprofile-use=/tmp/ae-pgo/merged.profdata -Clto=fat" cargo build --profile release-pgo`.

Training on the benchmark alone is benchmark gaming and is forbidden; the
script always mixes DOM, layout, paint, and JS shapes.

## BOLT / Propeller (post-link layout)

- Linux x86-64/arm64 only, after a `dist` or `release-pgo` build:
  `tools/perf/bolt.sh --binary target/dist/perf_lab`.
- Uses `llvm-bolt` when present; otherwise prints `bolt: unavailable` and
  leaves the binary untouched (never fails the lab).
- macOS: BOLT is unsupported; the script is a documented no-op there.
- Propeller is tracked for future LLVM support; no flags are shipped until
  the pinned toolchain supports them.

## SIMD (runtime dispatch)

- `ae-base` owns the only SIMD leaf; everything else is portable Rust.
- arm64: NEON always on; SVE/SME paths are `cfg`-gated where the hardware
  reports them at runtime, with scalar fallback verified by differential
  tests.
- x86-64: AVX2 baseline with runtime detection; AVX-512 paths are opt-in
  behind feature detection, never assumed.
- No autovectorization-dependent correctness: SIMD paths are covered by the
  same differential oracles as scalar paths.

## Repro

```sh
tools/perf/lab.sh            # release build + perf_lab + evidence
tools/perf/pgo.sh             # full PGO train + release-pgo build
tools/perf/bolt.sh --binary target/release-pgo/perf_lab
cargo xtask perf --enforce    # same gates through xtask
```

Evidence from each step lands in `evidence/` with machine metadata. A tuning
change lands only with a before/after lab report inside the noise band rules
in `docs/perf-lab.md`.
