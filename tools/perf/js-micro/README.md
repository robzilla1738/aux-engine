# `js-micro` Script Micro-Benchmark Suite

Permanent JavaScript micro-benchmark suite with scaling checks (`JS-00`).

Each file in this directory defines a pure `function bench(n)` that returns a deterministic numeric checksum. `manifest.json` declares the workload list, base input size `baseN`, expected complexity, and scaling limit (`2.5` by default).

`crates/ae-testing/src/bin/js_micro.rs` runs every row at `n`, `2n`, and `4n` on:

- Aux Engine default tier (`ae_js_vm::Realm`, in-process, fresh realm per sample)
- Pinned Chrome for Testing with default flags (JIT enabled, fresh profile)
- Pinned Chrome for Testing with `--js-flags=--jitless` (fresh profile)

A linear row fails when either doubling step (`median(2n) / median(n)` or `median(4n) / median(2n)`) exceeds `scalingLimit` on Aux, or when checksums disagree across engines.

Run:

```sh
cargo build --release -p ae-testing --bin js_micro
target/release/js_micro --out evidence/js/micro.json
```

Notes:

- Default flags stay on for Chrome (sandbox on, GPU on, fresh profile).
- Missing or zero-denominator timing ratios are recorded as `null`, never synthesized.
- Shared or loaded machines are smoke/diagnostic runs only; bare-metal idle runs are required for cross-engine performance claims.
