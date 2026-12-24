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
`ae-shell-headless`, `ae-shell` and `ae-renderer` together. The lab finds the
[renderer beside its executable](../crates/ae-testing/src/startup.rs)
and measures assignment to a pre-warmed process separately from spawning
it. The workflow runs `perf_lab` and uses `perf_harness` to
compare the [local workload](../crates/ae-testing/src/perf.rs) with the
[development baseline](../evidence/perf-lab-local-baseline.json).
Each scenario verifies its operation count. The workflow uploads available
reports and comparison results for 90 days. Serialization does not pin the
physical machine, power state or background load.

**A green hosted run is a smoke test.** It says that the lab works on that
machine: both labs measured, and the gates that run on simulated clocks
passed ([perf_smoke.py](../tools/ci/perf_smoke.py)). It does not say that a
product target is met. Startup, memory and spare-assignment targets are
listed with their real result in the run's summary, and today cold start and
memory per tab miss theirs. Only `perf_lab --enforce` on a pinned host
decides them. The hosted jobs do not provide the pinned Chrome, so the
memory ratio is unmeasured there.

The memory lab stops before a tab count that its own measurements say the
host cannot hold, and records that as a failed gate. On a 16 GB runner that
is the case for 50 tabs.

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
| Startup | `ae-shell perf-lab` process launch to the first presented frame, 30 launches per series, cold and warm page cache, delayed-page negative control; no launch is discarded (see below) | Cold and warm p50 **< 150 ms** |
| Spare pool | Pre-warmed `RendererPool` `assign_site` IPC (spawn excluded) | Site-locked assign **< 5 ms** |
| Memory 1/10/50 tabs | Real kernel tabs in the shipping multi-process browser, content laid out and painted in every tab, whole-tree PSS (`smaps_rollup`; `footprint` on macOS) settled by event; pinned Chrome measured by the same sampler through WebDriver; negative control that keeps one more live document for every tab | Marginal PSS/tab inside the committed budget, and **<= 70% of Chromium** on the same host (claims from bare metal only) |
| Power | Idle / video / scroll capture model + timer-coalescing audit | Energy draw **<= Safari** on Apple Silicon (lab meter; local proxy is informational) |
| Scroll / interaction | `FrameSchedule` at 60/120/240 Hz + `TileGrid` prefetch | **Zero dropped frames** at 120–240 Hz VRR/ProMotion (scheduler accounting; display trace in lab) |
| Agent loop | `ae-agent` semantic tree + diff latency | Tree + diff **< 0.5 ms** (planned, absent from the current report) |

Two other tools time whole page loads and are separate from these gates.
[`tools/perf/page_load_lab.py`](../tools/perf/page_load_lab.py) compares
builds on generated local pages, and
[`tools/perf/replay-bench.ts`](../tools/perf/replay-bench.ts) runs the
[recorded page corpus](../tools/perf/replay-corpus/). Neither measures live
sites.

## Startup verdict

A disturbed host can only add time to a launch, so the startup gate passes
when the median of all launches is inside the budget, however disturbed the
host was. A browser can raise the hypervisor steal and scheduler delay seen
during its own launch, so those never remove a launch. Between launches,
while no browser runs, the lab keeps every CPU busy for 200 ms and reads how
much of that time the hypervisor withheld. A median that is still over budget
after crediting that share back fails; otherwise the series is unmeasured,
which `--enforce` also rejects. The virtualized lab VM withholds a large and
varying share under load, so a near-budget result there stays unmeasured.

## Memory lab workarounds

Two engine limits shape the memory lab. Tabs are spread 12 to a storage
partition, because one renderer holds at most 16 live views. The page builds
its content by script after load, because large document markup cannot be
loaded. The report lists both under `memory_lab.workarounds`, and its receipt
names them in `selection.expression`. Both live in
[the memory lab](../crates/ae-testing/src/memory.rs); remove each with its
list entry once the limit is gone.

## Memory verdict

A browser that does not complete the workload fails the per-tab budget gate;
the report keeps the rows it did complete and says where it stopped. The
negative control runs the series without the leak first. It succeeds only if
that run is inside the budget and the leaked run is over it.

## Noise-aware gating

Throughput uses a median absolute deviation multiplier of 3.0 and a
relative floor of 0.5%. The p99 latency check uses a 5% relative floor.
A regression beyond the band fails the comparison. Renaming a scenario
or changing its operation count also fails the check and requires a
deliberate baseline update. [The lab binary](../crates/ae-testing/src/bin/perf_lab.rs)
enforces the 150 ms startup budget, the 5 ms spare assignment budget and the
memory budgets.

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

The [committed report](../evidence/perf-lab-report.json) and its
[receipt](../evidence/perf-lab-report.receipt.json) are a run on the
virtualized Linux x86-64 lab VM. They are a smoke test: no figure in them is
a claim against another browser. The report names the commit's gates, every
launch and every memory row; read the numbers there, not here.

Browser benchmark parity, real RSS comparisons on pinned hardware, display
timing and power comparisons with Safari remain open.

## Entry points

Build `ae-shell` and `ae-renderer` in release first, or the browser labs are
unmeasured and `--enforce` fails.

- `cargo run --release -p ae-testing --bin perf_lab -- --out <json> [--enforce]`
  (add `--chrome-bin`/`--chromedriver-bin` from the pinned oracles for the
  Chrome comparison, and `--negative-control` to prove the deliberate breaks
  turn the memory and startup gates red; `--skip-browser-labs` switches the
  browser gates off; a virtualized host is recorded as such and never backs a
  claim against Chrome)
- `cargo xtask perf [--enforce] [--out <path>] [--chrome-bin <path> --chromedriver-bin <path>]`
- `tools/perf/lab.sh --out target/lab.json` writes the report and host metadata
  locally and takes the same Chrome flags
- See the [tuning runbook](perf-tuning.md) for [PGO](../tools/perf/pgo.sh)
  and [BOLT](../tools/perf/bolt.sh).
