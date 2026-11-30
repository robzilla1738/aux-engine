# Aux Engine fuzz targets

This directory is intentionally a standalone Cargo workspace so `cargo-fuzz` instrumentation and
its lockfile never weaken or perturb the main workspace dependency graph.

## IPC schema decoder target

`fuzz_targets/ipc_schema_decode.rs` feeds arbitrary bytes into both `ae-ipc-schema` decoders. The
target has no assertions about rejection: malformed input is expected. A valid target outcome is
simply that decoding is total — no panic, hang, out-of-bounds access, or unbounded allocation.

Run it on a host with `cargo-fuzz` installed:

```fish
cargo install cargo-fuzz --locked
cd fuzz
cargo fuzz run ipc_schema_decode -- -max_total_time=3600 -timeout=5 -max_len=1048576
```

For merge-gate smoke coverage, `ae_testing::ipc_fuzz::run_ipc_totality_suite` already performs a
deterministic bit-flip, truncation, and seeded-PRNG totality corpus in the main workspace. This
`cargo-fuzz` target is the continuous 24/7 structure-unaware baseline; schema-aware generated
fuzzers should be added beside it as `ae-ipc-schema` codegen lands.

Crash artifacts must be minimized and added to regression tests with their input bytes, decoder
direction, `ae-ipc-schema` revision, and sanitizer/backtrace evidence. Do not delete or edit corpus
inputs to make failures disappear.


## IPC schema decode target

`ipc_schema_decode` fuzzes both kernel-to-renderer and renderer-to-kernel decode directions. In addition to raw byte coverage, it routes input through `ae_testing::ipc_fuzz::mutate_valid_frame_structured`, a deterministic structure-aware mutation layer seeded from valid wire frames and targeting header, length, string, scalar, and trailing-frame fields. This layer is explicit and schema-model based; it is not yet generated from a future Vest schema. The decoder contract is canonical byte-exact round-trip: normalization of uppercase or otherwise noncanonical wire domain text is a hard decode error.
