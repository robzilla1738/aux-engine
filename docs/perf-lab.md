# Pinned Perf Lab (N20/N21)

The lab tracks the [performance targets](../SPEC.md#1-mission-philosophy-and-north-star-targets)
and [measurement requirements](../SPEC.md#23-performance-memory-and-energy-engineering).
Browser parity still requires controlled runs on pinned hardware.

## Hosted CI

The [Perf Lab workflow](../.github/workflows/perf-lab.yml) runs on pull
requests, pushes to `main`, and daily at 04:15 UTC. It uses GitHub-hosted
macOS arm64, Linux x86-64 and Linux arm64 runners. Each matrix job has its
own concurrency group keyed by workflow and runner class. Jobs for the
same class run one at a time across workflow runs. Different classes can
run in parallel. The workflow leaves active runs in progress.

Each job builds the release versions of `perf_lab`, `perf_harness`,
`ae-shell-headless` and `ae-renderer` together. The lab finds the
[renderer beside its executable](../crates/ae-testing/src/startup.rs)
and measures assignment to a pre-warmed process separately from spawning
it. The workflow runs `perf_lab --enforce` and uses `perf_harness` to
compare the [local workload](../crates/ae-testing/src/perf.rs) with the
[development baseline](../evidence/perf-lab-local-baseline.json).
Each scenario verifies its operation count. The workflow uploads available
reports and comparison results for 90 days. Serialization does not pin the
physical machine, power state or background load. Hosted macOS runners vary the most: three
runs of commit `69d468f` on December 22, 2026 measured a cold start of 51, 160 and
239 ms against the 150 ms budget. Rerun a failed gate on the same commit before
calling it a regression. Use these results to investigate regressions. Reserve browser comparisons for the lab below.

## Pinned hardware (authoritative runs only)

| Role | Machine | OS | Toolchain |
| --- | --- | --- | --- |
| Primary | Apple Silicon arm64 (M-series), 16 GB+ unified memory | Pinned macOS release | `rustc 1.99.0`, `node v26.13.1`, pinned Xcode Command Line Tools |
| Secondary | Linux x86-64 runner | Pinned Ubuntu LTS | `rustc 1.99.0` |
| Secondary | Linux arm64 runner | Pinned Ubuntu LTS | `rustc 1.99.0` |

Run one benchmark at a time on AC power with no competing load. Use the
same machine class for baseline and current measurements and let the
machine settle for 60 seconds before power capture.
[The lab script](../tools/perf/lab.sh) writes `uname -srm`, the Rust
version, and the short commit hash to `<out>.host`. Record the CPU model
separately for hardware comparisons.

## Benchmark suites (not yet pinned)

Speedometer 3.x, JetStream 3, and MotionMark 1.3 are **not yet pinned** in
[`corpus-pins.toml`](../corpus-pins.toml) (no repository URL, commit, or
digest exists there yet; tracked by packet `TRUTH-11` in
[roadmap/packets.json](roadmap/packets.json)).

| Suite | Claim | Current pin status |
| --- | --- | --- |
| Speedometer 3.x | Strictly above fastest shipping engine, same machine | Unpinned (`TRUTH-11`) |
| JetStream 3 | Strictly above fastest shipping engine, same machine | Unpinned (`TRUTH-11`) |
| MotionMark 1.3 | Strictly above fastest shipping engine, same machine | Unpinned (`TRUTH-11`) |
| Local deterministic workload | Engine-owned DOM/JS proxy, runs everywhere | `ae_testing::perf::local_workload` (`speedometer-local`) |

The [local harness](../crates/ae-testing/src/bin/perf_harness.rs) measures
the engine's own JavaScript and DOM workload. Its throughput cannot be
compared with a Speedometer score.

## Corpora

| Corpus | Shape | Gate |
| --- | --- | --- |
| `speedometer-local` | dom-create / dom-update / dom-query / dom-events over the real DOM bridge | Throughput ratchet (median+MAD) + p99 tail gate |
| Startup | `ae-shell perf-lab` process launch to the first presented frame, >= 30 undisturbed launches per series (a launch with hypervisor steal or heavy scheduler run delay is discarded and repeated, never timed), cold and warm page cache, delayed-page negative control | Cold and warm p50 **< 150 ms** |
| Spare pool | Pre-warmed `RendererPool` `assign_site` IPC (spawn excluded) | Site-locked assign **< 5 ms** |
| Memory 1/10/50 tabs | Real kernel tabs in the shipping multi-process browser, whole-tree PSS (`smaps_rollup`; `footprint` on macOS) settled by event; pinned Chrome measured by the same sampler through WebDriver; leak-one-document-per-tab negative control | Marginal PSS/tab inside the committed budget, and **<= 70% of Chromium** on the same host (claims from bare metal only) |
| Power | Idle / video / scroll capture model + timer-coalescing audit | Energy draw **<= Safari** on Apple Silicon (lab meter; local proxy is informational) |
| Scroll / interaction | `FrameSchedule` at 60/120/240 Hz + `TileGrid` prefetch | **Zero dropped frames** at 120–240 Hz VRR/ProMotion (scheduler accounting; display trace in lab) |
| Agent loop | `ae-agent` semantic tree + diff latency | Tree + diff **< 0.5 ms** (planned, absent from the current report) |

Two other tools time whole page loads and are separate from these gates.
[`tools/perf/page_load_lab.py`](../tools/perf/page_load_lab.py) compares
builds on generated local pages, and
[`tools/perf/replay-bench.ts`](../tools/perf/replay-bench.ts) runs the
[recorded page corpus](../tools/perf/replay-corpus/). Neither measures live
sites.

## Noise-aware gating

Throughput uses a median absolute deviation multiplier of 3.0 and a
relative floor of 0.5%. The p99 latency check uses a 5% relative floor.
A regression beyond the band fails the comparison. Renaming a scenario
or changing its operation count also fails the check and requires a
deliberate baseline update. [The lab binary](../crates/ae-testing/src/bin/perf_lab.rs)
enforces the 150 ms startup budget and the 5 ms spare assignment budget
when those measurements are available.

## Anti-gaming rules (binding)

1. Every scenario returns its performed operation count; mismatch aborts.
2. No special-casing benchmark strings, URLs, or fixture markers anywhere in
   `ae-*` crates. `grep -rn speedometer crates/` may match only the
   `speedometer-local` workload in `ae-testing`.
3. No dead-code elimination of measured work: results are consumed
   (`textContent` reads, query lengths, click counts asserted).
4. Baselines are checked in (`evidence/perf-lab-local-baseline.json`); re-recording
   needs a commit with the reason, never a silent update.
5. Cross-browser numbers are reported with machine, revision, and both raw
   scores. A parity claim without pinned-hardware evidence is rejected.

## Saved development run

The [committed report](../evidence/perf-lab-report.json) records these
results on macOS arm64 with enforcement enabled.

| Gate | Result |
| --- | --- |
| `speedometer-local` proxy | 24,205 ops/s total (evidence file has per-scenario p50/p99) |
| Cold start to first paint | 14.74 ms of the 150 ms budget |
| Spare `assign_site` IPC (pre-warmed) | 19.50 µs of the 5 ms budget (spawn took 132.61 ms) |
| Memory linear scaling 10/50/200 tabs | pass (2,390–2,426 bytes/tab synthetic source) |
| RSS <= 70% of Chromium | pending pinned lab (both RSS figures must come from the same host) |
| Zero scheduler drops 60/120/240 Hz | pass, 240 frames each |
| Background throttling audit | pass (1 active + 199 occluded mix) |

Browser benchmark parity, real RSS comparisons, display timing and power
comparisons with Safari remain open. Record the first pinned baseline and
lab report in the same commit with machine metadata.

## Entry points

For local runs, build the release renderer first with
`cargo build --release -p ae-renderer`. Without the renderer the lab skips
spare assignment even with `--enforce`. The hosted workflow includes the
renderer in its release build. Check the report for skipped and pending gates.

- `cargo run --release -p ae-testing --bin perf_lab -- --out <json> [--enforce]`
  (build `ae-shell` and `ae-renderer` release binaries first so the browser
  labs run; add `--chrome-bin`/`--chromedriver-bin` from the pinned oracles
  for the Chrome comparison, and `--negative-control` to prove the deliberate
  breaks turn the memory and startup gates red; a virtualized host is
  recorded as such and never backs a claim against Chrome)
- `cargo xtask perf [--enforce] [--out <path>]`
- `tools/perf/lab.sh --out target/lab.json` writes the report and host metadata locally
- See the [tuning runbook](perf-tuning.md) for [PGO](../tools/perf/pgo.sh)
  and [BOLT](../tools/perf/bolt.sh).
