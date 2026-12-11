# Pinned Perf Lab (N20/N21)

Spec: Aux Engine SPEC §1 (north-star perf rows) and §23 (performance, memory,
energy engineering). Owner: perf-lab lane. Status: lab harness landed;
full browser-parity claims await pinned-hardware runs.

## What this lab is

A reproducible, noise-aware performance gate for Aux Engine. It measures the
engine's own deterministic proxies on every merge and reserves the
cross-browser parity claims (Speedometer 3.x, JetStream 3, MotionMark 1.3 vs
the fastest shipping engine) for the pinned hardware below. No benchmark
gaming: every workload verifies the exact operations it performed, and a
mismatch aborts the run instead of producing a faster score
(`crates/ae-testing/src/perf.rs`).

## Pinned hardware (authoritative runs only)

| Role | Machine | OS | Toolchain |
| --- | --- | --- | --- |
| Primary | Apple Silicon arm64 (M-series), 16 GB+ unified memory | Pinned macOS release | `rustc 1.99.0`, `node v26.13.1`, Xcode CLT pin in CI image |
| Secondary | Linux x86-64 runner | Pinned Ubuntu LTS | `rustc 1.99.0` |
| Secondary | Linux arm64 runner | Pinned Ubuntu LTS | `rustc 1.99.0` |

Rules: one benchmark at a time (serialized CI queue), AC power, no other
load, same machine class for baseline vs current, air-cooled settle of 60 s
before power capture. `tools/perf/lab.sh` records `uname`, CPU model,
`rustc --version`, and commit hash into every evidence file.

## Pinned benchmark revisions

Real browser-parity suites run only here (they need a full browser surface
plus reference browsers). Revisions are pinned in `corpus-pins.toml`.

| Suite | Claim | Pin |
| --- | --- | --- |
| Speedometer 3.x | Strictly above fastest shipping engine, same machine | `corpus-pins.toml` `[bench.speedometer]` |
| JetStream 3 | Strictly above fastest shipping engine, same machine | `[bench.jetstream]` |
| MotionMark 1.3 | Strictly above fastest shipping engine, same machine | `[bench.motionmark]` |
| Local deterministic workload | Engine-owned DOM/JS proxy, runs everywhere | `ae_testing::perf::local_workload` (`speedometer-local`) |

The local workload is a development proxy, never a parity claim. Its binary
says so in `--help` output and in `perf_harness.rs` docs.

## Corpora

| Corpus | Shape | Gate |
| --- | --- | --- |
| `speedometer-local` | dom-create / dom-update / dom-query / dom-events over the real DOM bridge | Throughput ratchet (median+MAD) + p99 tail gate |
| Startup | `Embed::empty` boot + first `eval_js` + `render_html` first paint | Cold start to first paint **< 150 ms** |
| Spare pool | Pre-warmed `RendererPool` `assign_site` IPC (spawn excluded) | Site-locked assign **< 5 ms** |
| Memory 10/50/200 tabs | Synthetic top-site-shaped docs, N live documents | Per-tab and total RSS **<= 70% of Chromium** with full site isolation |
| Power | Idle / video / scroll capture model + timer-coalescing audit | Energy draw **<= Safari** on Apple Silicon (lab meter; local proxy is informational) |
| Scroll / interaction | `FrameSchedule` at 60/120/240 Hz + `TileGrid` prefetch | **Zero dropped frames** at 120–240 Hz VRR/ProMotion (scheduler accounting; display trace in lab) |
| Agent loop | `ae-agent` semantic tree + diff latency | Tree + diff **< 0.5 ms** (owned by agent lane; lab records it) |

## Noise-aware gating

Throughput uses the median+MAD band in `ae_testing::perf`
(`mad_multiplier 3.0`, relative floor 0.5%); the p99 tail uses a 5% relative
floor. A regression beyond the band blocks the merge; structural changes
(renamed scenario, changed op count) are violations and must re-record the
baseline deliberately. Wall-clock budgets (150 ms / 5 ms) are checked by
`perf_lab --enforce`; the CI `perf-lab.yml` workflow runs the same binary.

## Anti-gaming rules (binding)

1. Every scenario returns its performed operation count; mismatch aborts.
2. No special-casing benchmark strings, URLs, or fixture markers anywhere in
   `ae-*` crates. `grep -rn speedometer crates/` must be docs/tests only.
3. No dead-code elimination of measured work: results are consumed
   (`textContent` reads, query lengths, click counts asserted).
4. Baselines are checked in (`evidence/perf-lab-baseline.json`); re-recording
   needs a commit with the reason, never a silent update.
5. Cross-browser numbers are reported with machine, revision, and both raw
   scores. A parity claim without pinned-hardware evidence is rejected.

## Current status (honest)

First lab pass on a dev machine (macOS arm64, `evidence/perf-lab-report.json`,
`cargo xtask perf --enforce` EXIT 0):

| Gate | Result |
| --- | --- |
| `speedometer-local` proxy | 2,881 ops/s total (evidence file has per-scenario p50/p99) |
| Cold start to first paint | 9.5 ms of the 150 ms budget |
| Spare `assign_site` IPC (pre-warmed) | 29 µs of the 5 ms budget; full spawn+verify 70 ms reported separately |
| Memory linear scaling 10/50/200 tabs | pass (2,390–2,426 bytes/tab synthetic source) |
| RSS <= 70% of Chromium | pending pinned lab (both RSS figures must come from the same host) |
| Zero scheduler drops 60/120/240 Hz | pass, 240 frames each |
| Background throttling audit | pass (1 active + 199 occluded mix) |

Not claimed: Speedometer/JetStream/MotionMark parity, real-RSS comparison,
display-vsync proof, and wattage-vs-Safari. The harness, pins, and CI exist;
the numbers await pinned runs. The committed `perf-lab-local-baseline.json`
is a dev-machine seed: the first pinned run re-records it (and the lab
report) in the same commit, with the machine metadata attached.

## Entry points

- `cargo run --release -p ae-testing --bin perf_lab -- --out <json> [--enforce]`
- `cargo xtask perf [--enforce] [--out <path>]`
- `tools/perf/lab.sh` (repro: builds release, runs lab, writes evidence)
- `tools/perf/pgo.sh` / `tools/perf/bolt.sh` (tuning runbook in
  `docs/perf-tuning.md`)
