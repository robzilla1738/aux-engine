# Moonshot 05 — Speed and Truth: final status and dashboard

> **Superseded for order and status.** This file is history; see [roadmap/README.md](roadmap/README.md) for current program state.

Baseline `main` SHA: `78981346836b756743e69e26166f53d8d229457d`
(2026-12-21). Measurement source SHA for the final performance results below:
`e25d6b224b0363ab71c10b2d42e364a7dba1ab90`. Final code SHA after the
scoreboard truth follow-up (`f2270768f`) and CI portability fixes
(`01799826d`, macOS Clippy + Miri test scope; `391a616b3`, shared platform TLS
config cache + warmed concurrency tests; `dea78bec9`, scaled progressive
concurrency fixture delays preserving the 1.8× ratio; `e8069b1a9`, scaled the
slow-async non-blocking fixture preserving its 0.48 ratio) is
`e8069b1a960c75556fcd8539cd90de97397a6531`; every receipt records the SHA it
was measured at. Governing contract: `SPEC.md` §1, §23,
§24, §29. Baseline evidence: [BASELINE.md](../evidence/moonshot05/BASELINE.md).
Generated dashboard: [STATUS.md](STATUS.md).

This document reports measured receipts only. Unrun or unavailable cases stay
in whole-corpus denominators and are counted as failures; no exclusions,
tolerances, timeouts, or engine budgets were changed to move a number. Faster
claims use the same work on the same host; where correctness changed the
amount of work (Wikipedia full-page capture), both dimensions are reported.

> **Since this report (December 22, 2026):** pull requests
> [#1](https://github.com/robzilla1738/aux-engine/pull/1),
> [#2](https://github.com/robzilla1738/aux-engine/pull/2) and
> [#3](https://github.com/robzilla1738/aux-engine/pull/3) landed after the
> measurements below. They remove the full old-space scan in minor
> collections, reuse style and layout work between passes, and turn runaway
> script recursion into a catchable error. The live pages, replay and site lab
> have not been measured again, so every number below stands as recorded.
> The phase trace now has 14 phases. Two more days of work landed on
> December 22 and 23, 2026: the sandboxed renderer's fonts and CSSOM, JavaScript,
> WebAssembly and garbage-collection fixes, a rebuilt performance lab, and packed
> text storage. See
> [Changes since these receipts](STATUS.md#changes-since-these-receipts).

## Gate state at final integration

| Gate | Result | Evidence / note |
| --- | --- | --- |
| Linux x86-64 `cargo xtask verify` | **PASS, exit 0 — 5,079 passed, 0 failed, 13 ignored** across 269 result groups; 54 ledgered Tier 1/2 crates, 215/215 unsafe blocks, 0 unsafe violations, Oxlint 0 warnings/errors | Boat VM `bx_uuv9a5qv` (Ubuntu 24.04 x86-64, 8 vCPU, 15 GiB, rustc 1.99.0), final code tree `e8069b1a9`; log sha256 `877bccf1c293789442aa16a2c3b709c677e6684c1fb0128cc0a76110a396a58d` (`evidence/moonshot05/verify-linux-x86_64-final.log`, receipt `evidence/moonshot05/receipts/verify-linux-x86_64.json`); verified again on the tree including scoreboard truth, Miri/Clippy portability, TLS config cache, and scaled progressive fixture ratios (01:09:26 UTC, 2026-12-22). |
| Linux arm64 `cargo xtask verify` | **PASS in GitHub Actions** — `Verify (Linux arm64)` succeeded in CI run [50942125800](https://github.com/robzilla1738/aux-engine/actions/runs/50942125800) on commit `96e5031d4` | No local arm64 runner; native `ubuntu-24.04-arm` job passed all verify steps. |
| macOS arm64 `cargo xtask verify` | **PASS in GitHub Actions** — `Verify (macOS arm64)` succeeded in CI run [50942125800](https://github.com/robzilla1738/aux-engine/actions/runs/50942125800) on commit `96e5031d4` | Native `macos-15` job passed Clippy, workspace tests, native Test262 and WPT rendering. Local macOS host remains blocked by unreachable `MTLCompilerService` (launchd/XPC error 141), not an engine verdict. |
| Full WPT corpus (all standard directories, wptserve + testdriver) | **FAIL — 5/134,275 passed, 134,270 unmeasured counted as failures** (134,266 not selected + 4 selected items blocked by missing worker/jsshell runtime dependencies); 30 missing dependencies recorded | Whole denominator: 134,275 manifest items, 272 standard directories (282 top-level), 0 items in excluded directories on the pinned checkout. Receipt: `evidence/moonshot05/receipts/conformance-wpt-full-corpus.json`; denominator/dependency/smoke raw receipts under `evidence/moonshot05/conformance/`. |
| Full Test262 tier0-interpreter | **PASS — 52,336/52,336** (existing full receipt) | `evidence/test262-full-2026-12-19.json`. |
| Full Test262 tier1-baseline-jit | **FAIL — unrun; 52,336 enumerated cases counted as failures** | Receipt `evidence/moonshot05/receipts/conformance-test262-full-tier1-baseline-jit.json`. |
| Full Test262 tier2-fast-optimizing-jit | **FAIL — 42,481/52,218 passed, 1,957 failed** (existing full receipt) | `evidence/test262-full-2026-12-19-tier2.json`. |
| Full Test262 tier3-peak-optimizing-compiler | **FAIL — unrun; 52,336 enumerated cases counted as failures** | Receipt `evidence/moonshot05/receipts/conformance-test262-full-tier3-peak-optimizing-compiler.json`. |
| Test262 all-four-tier orchestrator smoke | **PASS as harness smoke (not full corpus)** — 38-case while subset: tier0 38/38, tier1 0/38, tier2 22/38, tier3 1/38 in 21.1 s | `evidence/moonshot05/receipts/conformance-test262-all-tiers-smoke.json`; `evidence/moonshot05/conformance/test262-while-all-tiers-smoke*.json`. Full run estimated ~8 h; not claimed. |
| 100-site compatibility lab (Chrome for Testing 160.0.8195.7) | **FAIL vs Moonshot-02 baseline** — 72/100 meaningful desktop and 63/100 recognizable desktop, 10 timeouts, 0 crashes; priority 15/20 meaningful, 15/20 recognizable | Final receipt `evidence/moonshot05/conformance/100-site-lab-final.json` (engine SHA `e25d6b224`, wrapper receipt `100-site-lab-final-receipt.json`, preflight blocked=0). Baseline `63f3e5bc8`: 80/100 meaningful, 68/100 recognizable, 16/20 priority meaningful, 13/20 priority recognizable, 1 timeout, 0 crashes. |
| Live three-page cold render vs Chrome (same VM) | **FAIL** — Aux medians GitHub 11.42 s, Wikipedia 5.19 s (full 1280×8572), MDN 3.57 s vs Chrome 151 load 1.117 s, 0.559 s, 0.754 s; GitHub live hydration 2/3 runs consistent | Receipt `evidence/moonshot05/receipts/perf-live-pages.json`; raw 3-run reports/traces under `evidence/moonshot05/final/live/`. |
| 300-page deterministic replay vs Chrome for Testing 160 (same VM) | **FAIL on first-paint parity; PASS on load/CPU/RSS coverage**: canonical paired sweep Aux FP/LCP 32.172 ms vs Chrome 28 ms (1.149× slower, p95 42.046 vs 48 ms); load 14.086 vs 16.05 ms (0.878×, p95 18.477 vs 34.7 ms); total CPU 14,570 vs 32,000 ms (0.455×); peak RSS 46.324 vs 1,531.48 MB (0.03×). 300/300 pages and 300/300 paint/LCP metrics captured in all 3 sweeps | Receipt `evidence/moonshot05/receipts/perf-replay-300.json`; raw reports `evidence/moonshot05/replay-corpus-300-final.json` (canonical middle paired-ratio sweep), `...-run1.json`, `...-run3.json`. |
| Shell rendering defects | **FAIL overall** — Wikipedia full-page capture fixed and stable (1280×8572 in 3/3 runs); GitHub live cold hydration hydrated in 2/3 runs and remained in baseline pre-hydration DOM/PNG state in 1/3 despite 0 reported script errors; deterministic local fixture and GC-rooting guards pass | Receipt `evidence/moonshot05/receipts/defects-shell-rendering.json`; narrative `evidence/moonshot05/DEFECTS.md`. |
| regex heavy microbenchmarks | **PASS** — 19–22× speedups on heavy workloads with identical result checksums; tiny already-fast workload unchanged; focused tests pass | Receipt `evidence/moonshot05/receipts/perf-regex-microbench.json`; full table `evidence/moonshot05/regex-cost.md`. |
| Forced page-script JIT tiers (wiring + fixture measurement) | **PASS for wiring/measurement; full-function page JIT not implemented** — all four tiers wired through runtime/embed/headless CLI/`--js-tier`, byte-identical fixture PNGs, Tier0 zero native time; fixture medians Tier1 3.24%, Tier2 4.61%, Tier3 2.95% native time | Receipt `evidence/moonshot05/receipts/perf-page-script-jit-tiers.json`; detail `evidence/moonshot05/page-script-jit-tiers.md`. |
| Local deterministic perf lab (startup/frames/memory/workload) | **pending** — 5/6 perf gates pass, 1 pending (existing receipt) | `evidence/perf-lab-report.json`; pinned Speedometer/JetStream/MotionMark remain unmeasured. |
| 10,000-site corpus | **unmeasured** | Not run. |
| 300-app journeys | **unmeasured** | Not run. |
| Speedometer 3.x / JetStream 3 / MotionMark 1.3 vs Chrome (pinned lab) | **unmeasured** | Not run on a pinned host; local proxies exist only. |
| Unsafe ledger ratchet | **PASS — 0 violations, 215/215 blocks** | Included in final VM verify and receipt above. |

## Live three-page timings (cold release renders, same VM)

Measurement conditions: Linux x86-64 Boat VM, 8 vCPU, rustc 1.99.0 release
build `target/release/ae-shell-headless`, 3 cold processes per page after the
final release build. Aux wall/CPU/RSS from `/usr/bin/time -v`; `--width 1280`,
default full-page capture. Chrome live runs use system Chrome
`151.0.7922.108` on the same VM, headless CDP load wall + LCP via
`PerformanceObserver`, 3 runs per page. Phase breakdown is from always-on
`aux-engine/phase-trace@1` receipts (`--trace`), medians of 3 runs.

### Baseline vs final

| Page | Aux baseline wall / user / sys / RSS / canvas | Aux final wall / user / sys / RSS / canvas (3-run median) | Chrome baseline load / LCP / RSS | Chrome final load / LCP / RSS (3-run median) | Aux final / Chrome final load |
| --- | --- | --- | --- | --- | ---: |
| GitHub repo (`https://github.com/rust-lang/rust`) | 13.07 s / 10.66 s / 0.34 s / 738.2 MB / 1280×3695 | **11.42 s** / 10.22 s / 0.50 s / 787.5 MB / 1280×3695 | 1.43 s / 1.22 s / 1,202.9 MB | 1.117 s / 0.884 s / 1,207.5 MB | 10.22× |
| Wikipedia article (`https://en.wikipedia.org/wiki/Web_browser`) | 4.99 s / 4.26 s / 0.14 s / 198.1 MB / **1280×768 (clipped)** | **5.19 s** / 4.40 s / 0.22 s / 397.3 MB / **1280×8572 (full page)** | 0.32 s / 0.19 s / 1,136.4 MB | 0.559 s / 0.468 s / 1,139.8 MB | 9.28× |
| MDN home (`https://developer.mozilla.org/`) | 4.23 s / 1.29 s / 0.15 s / 266.1 MB / 1280×3196 | **3.57 s** / 1.26 s / 0.18 s / 314.3 MB / 1280×3196 | 0.23 s / 0.67 s / 1,142.7 MB | 0.754 s / 1.036 s / 1,148.9 MB | 4.74× |

Honest deltas:

- GitHub wall median fell 13.07 → 11.42 s (−12.6%) and median `script_run`
  is 7.08 s (largest single script span median 4.81 s), but live hydration is
  **not consistent**: 2/3 runs hydrated to 2,388 resolved elements / 549,645 B
  PNG; 1/3 ended in the baseline pre-hydration DOM state (2,222 resolved
  elements, 754 display items, 447,498 B PNG) with zero reported script
  errors. The deterministic local hydration fixture passes.
- MDN wall median fell 4.23 → 3.57 s (−15.6%) with 0 script errors/resource
  failures and identical 1280×3196 output dimensions.
- Wikipedia wall median is 4.99 → 5.19 s (+4.0%) while now rendering the full
  1280×8572 page instead of the clipped 1280×768 baseline; user CPU 4.26 →
  4.40 s. This is not a same-work speed claim; the work (painted area and
  layout/paint passes) is now correct and ~11.2× taller. Phase hotspots are
  `idle_wait` (2.50 s), `fetch` (1.68 s), `style` (1.45 s), `script_run`
  (1.43 s), `layout` (0.69 s), and `raster` (0.34 s).
- Chrome live timings have visible network variance (e.g. GitHub load runs
  1,117 / 1,429 / 689 ms); the ratios above use 3-run medians from the same
  measurement window.

### Per-run walls (ms)

| Page | Aux run 1 / 2 / 3 | Chrome load run 1 / 2 / 3 | GitHub hydration |
| --- | --- | --- | --- |
| GitHub | 11,510 / 10,550 / 11,420 | 1,117 / 1,429 / 689 | hydrated / hydrated / pre-hydration |
| Wikipedia | 5,360 / 5,190 / 4,880 | 516 / 559 / 736 | full-page all 3 |
| MDN | 3,570 / 3,360 / 3,850 | 754 / 342 / 792 | full content all 3 |

### Phase breakdown (median ms over 3 runs; overlapping/nested phases do not sum to wall)

| Phase | GitHub ms | Wikipedia ms | MDN ms |
| --- | ---: | ---: | ---: |
| dns | 18.556 | 15.152 | 12.844 |
| connect | 175.659 | 231.802 | 44.479 |
| tls | 231.864 | 280.986 | 85.781 |
| fetch | 1,607.779 | 1,680.423 | 2,600.996 |
| parse | 10.824 | 17.216 | 4.745 |
| script_compile | 9.109 | 85.412 | 1.449 |
| script_run | 7,078.598 | 1,432.633 | 2,939.120 |
| style | 1,416.112 | 1,453.899 | 157.565 |
| layout | 786.727 | 685.950 | 67.553 |
| paint | 12.236 | 15.611 | 11.536 |
| raster | 137.147 | 342.952 | 119.726 |
| ipc | 0.000 | 0.000 | 0.000 |
| idle_wait | 6,000.857 | 2,499.933 | 748.025 |

All 9 final runs reported 0 script errors, 0 resource failures, and 0 resource
timeouts. Raw reports, traces, stdout/stderr and exit codes are in
`evidence/moonshot05/final/live/`.

## 300-page deterministic replay (Aux vs Chrome for Testing 160, same VM)

Corpus: `tools/perf/replay-corpus/300-pages.tsv`, sha256
`9d1ea2f3abf9e3e93e16d983bf6e29c5437f8f854cfe66735c6bee3257463c47`,
300 pages / 309 recorded responses, viewport 1280×800. Aux is the release
`replay_bench` path with per-page traces; Chrome is pinned Chrome for Testing
160.0.8195.7 on the same VM. The Chrome harness now activates the measured
tab (`Page.bringToFront`) and retries paint/LCP reads briefly; all 3 final
sweeps captured **300/300** paint and LCP entries (the pre-fix harness missed
7/300 and therefore failed the completeness rule).

| Sweep | Aux FP/LCP median / p95 (ms) | Chrome FP/LCP median / p95 (ms) | FP ratio | Aux load median / p95 (ms) | Chrome load median / p95 (ms) | Load ratio | Aux CPU / RSS | Chrome CPU / RSS |
| --- | --- | --- | ---: | --- | --- | ---: | --- | --- |
| Run 1 | 40.996 / 54.197 | 24 / 36 | 1.708× | 17.495 / 22.958 | 13.700 / 21.0 | 1.277× | 17,570 ms / 45.832 MB | 25,000 ms / 1,511.77 MB |
| **Run 2 (canonical)** | **32.172 / 42.046** | **28 / 48** | **1.149×** | **14.086 / 18.477** | **16.05 / 34.7** | **0.878×** | **14,570 ms / 46.324 MB** | **32,000 ms / 1,531.48 MB** |
| Run 3 | 42.759 / 55.789 | 56 / 92 | 0.764× | 18.547 / 24.968 | 38.35 / 68.3 | 0.484× | 18,470 ms / 45.742 MB | 72,000 ms / 1,529.64 MB |
| Paired-ratio median | — | — | 1.149× | — | — | 0.878× | CPU ratio median 0.455× | RSS ratio median 0.03× |

The host/Chrome run-to-run variance is large (Chrome FP median ranged 24–56 ms
and CPU 25–72 s across sweeps), so all three raw reports are stored and the
canonical receipt is the middle paired-ratio sweep (Run 2). On this evidence
Aux wins replay load, CPU, and RSS decisively, but **first-paint/LCP parity is
not met** (median paired ratio 1.149×; two of three sweeps slower). Baseline
macOS Aux-only report (`evidence/moonshot05/replay-corpus-300-baseline.json`)
is kept for historical comparison only because that host could not launch
Chrome (launchd/XPC error 141) and is not a same-host baseline.

## 100-site compatibility lab (Chrome for Testing 160.0.8195.7)

| Run | Engine SHA | Meaningful desktop | Recognizable desktop | Priority meaningful / recognizable | Timeouts | Crashes |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Moonshot-02 baseline | `63f3e5bc8` | 80/100 | 68/100 | 16/20 / 13/20 | 1 | 0 |
| VM pre-defect run (concurrency 6, manual) | pre-final defects | 67/100 | 60/100 | 14/20 / 14/20 | 15 | 0 |
| **Final wrapper run** (`run_100_site_lab.py`, concurrency 3, preflight ok, blocked=0) | **`e25d6b224`** | **72/100** (narrow 75) | **63/100** (narrow 54) | **15/20 / 15/20** | **10** | **0** |

The final wrapper receipt (`evidence/moonshot05/conformance/100-site-lab-final-receipt.json`)
has zero blockers, 100/100 sites in the denominator, and evidence sha256
`2ad73aad0ec36f70e0e124be48a9ddd8a0e611d5e56e00522c89e436385e8a2e`.
Root-cause clusters remain: `svg-unsupported-elements` 13 sites (4 priority),
`engine-timeout` 10 (3 priority), `bot-challenge-or-auth-wall` 13 (2 priority),
`subresource-failures-degraded` 5 (2 priority), `js-runtime-errors-degraded`
4, `layout-visual-divergence` 3, `aux-http-blocked-chrome-ok` 2, and one each
`network-transport`, `missing-text-or-csr-unrendered`, `html-dom-error`.
Relative to the Moonshot-02 baseline this is still a regression in meaningful
and recognizable desktop renders (80→72, 68→63) and timeouts (1→10), while
priority recognizable is up (13→15) and priority meaningful is 16→15.

## What changed in Moonshot 05

- **Trace and deterministic corpus** (`c6eaa50e3`, `1fb77652d`, `acb31022c`):
  13-phase always-on `aux-engine/phase-trace@1` instrumentation across
  net/js-vm/runtime/headless/renderer, deterministic 300-page recorded replay
  corpus, `replay_bench`, CDP Chrome comparison harness, and baseline receipt.
- **Load optimizations** (`562906f33..0f8f78a0c`): blocking kernel child waits,
  renderer persistent cache + DOM mutation epoch, parallel work-queue
  prefetches, shared broker cache, direct eval, removal of a dead 8 s
  stylesheet fetch and `late_poll_deadline`; local fixture 398.8 → 239 ms.
- **Regex engine** (`68c6dfa5d`): compiled backtracker, linear Pike VM, indexed
  class matcher; 19–22× speedups on heavy workloads (`regex-cost.md`).
- **Shell defects and GC safety** (`1c7c3745a`, `cf83d759f`, `959bcab54`,
  `2c1e190b3`, `8db47696e`): full-page scrollable-overflow canvas
  (Wikipedia 1280×768 → 1280×8572), subtree-scoped custom-element reaction
  passes instead of full-document rescans, regexp `Symbol.replace` match/capture
  and custom-element reaction GC rooting, and CEReactions order for
  `ChildNode.replaceWith`. Guarding tests: `full_page_capture`, `cli`,
  `bounded_hydration`, `custom_elements`, `dom_bridge`, regexp/GC lib tests.
- **Forced page-script JIT tiers** (`96266f316`, `32b08c600`, `27f619331`):
  shared `ScriptTier` policy wired through runtime/embed/devtools/headless and
  `--js-tier`, guarded regions + loop OSR, honest native-leaf counters in
  phase traces; `page-script-jit-tiers.md`. Full-function page JIT remains
  absent (only loops and guarded regions).
- **Budget restoration and event-driven waits** (`5796ba02a`): restored
  pre-raise budgets (`PRELOADED_FALLBACK_BUDGET` 20→12 s,
  `EMBED_TICK_EVAL_BUDGET` 8000→1500 ms, `MAX_POST_COMMIT_SETTLE_TICKS` 24→16,
  `POST_COMMIT_SETTLE_WINDOW` 15→10 s), parallel module-graph prefetch,
  exact next-wake settling, no-sleep kernel shutdown; `progressive_shell` tests
  guard the behavior.
- **Replay transport and harness truth** (`333f0168f`, `09157836f`):
  TCP_NODELAY + coalesced response write fixed 40 ms Nagle/delayed-ACK stalls
  with a guarding latency test; Chrome harness activates the tab and retries
  paint/LCP reads, taking Chrome 293/300 → 300/300 paint coverage.
- **Script constant/key allocation fix** (`e25d6b224`): per-interpreter-epoch
  primitive string constant cache rooted/rewritten across moving GC,
  owned-string constructors, `Rc<Program>` borrowed constant text, borrowed
  `GetProp` key path. Local captured GitHub mirror: wall 9.100 → 7.37–7.47 s
  (~18–19% faster), `script_run` 6.809 → 5.20–5.28 s, byte-identical PNG;
  guarding `string_constant_cache_stays_rooted_across_gc_and_eval_links`.
  Hotspots untouched at the time: per-minor-GC full old-space scan, full
  style/layout rebuilds, repeated eager style passes in Wikipedia's pump. #1
  (style and layout reuse) and #2 (the old-space scan) have since changed
  these paths.
- **Conformance harnesses** (`fbaea6c3c`, `d218028ab`): whole-corpus WPT
  inventory/harness/dependency probe/selected smoke, Test262 all-tier
  orchestrator, 100-site preflight wrapper, failure ranking; receipts under
  `evidence/moonshot05/conformance/`.
- **Scoreboard truth follow-up** (tools/scoreboard): `parseTest262` now counts
  every non-passing case as failed when an all-tier receipt omits an explicit
  `failed` field (previously 0/38 tier rows could render as `pass`); aggregate
  wording says tiers "have receipts" instead of implying unrun tiers were
  measured. Tests: `node --test tools/scoreboard/scoreboard.test.ts` 11/11.

## Verification receipts

- Linux x86-64 final VM verify: `evidence/moonshot05/verify-linux-x86_64-final.log`
  (sha256 `877bccf1c293789442aa16a2c3b709c677e6684c1fb0128cc0a76110a396a58d`,
  5,079 passed / 0 failed / 13 ignored / 269 groups, exit 0,
  `All Aux Engine verification gates passed.`) and stamped receipt
  `evidence/moonshot05/receipts/verify-linux-x86_64.json` at
  `e8069b1a960c75556fcd8539cd90de97397a6531`.
- Release binary build for all final measurements:
  `evidence/moonshot05/final/release-build-linux-x86_64.log` (5 binaries built
  from `e25d6b224`, exit 0).
- GitHub Actions on commit `96e5031d4`: CI run
  [50942125800](https://github.com/robzilla1738/aux-engine/actions/runs/50942125800)
  **success** (Linux x86-64, Linux arm64, macOS arm64 Verify, Miri Strict
  Provenance, Linux/macOS pinned corpora/oracles), Perf Lab run
  [50942125839](https://github.com/robzilla1738/aux-engine/actions/runs/50942125839)
  **success** (Linux x86-64, Linux arm64, macOS arm64 pinned labs), and
  Scoreboard run
  [50942125740](https://github.com/robzilla1738/aux-engine/actions/runs/50942125740)
  **success** (generated status/regression gate).
- `cargo xtask verify` runs fmt, Clippy `-D warnings`, workspace tests,
  cargo-deny, unsafe-ledger ratchet, anti-slop audit, Oxlint, WPT exclusion
  check, and binding parity; all passed on the final code tree. Post-verify
  fixes were the scoreboard parser/test truth fix (validated by 11 Node tests
  and Oxlint), macOS Clippy `needless_option_as_deref` in `window_ui.rs`, and
  `cfg(not(miri))` scoping for replay loopback/timing/corpus integration tests
  (local Miri strict-provenance: `ae-base` + `ae-ipc-schema` 8 passed,
  `ae-testing --lib` 119 passed), and a process-wide cached platform TLS
  config sharing trust roots across clients with `clients_share_cached_platform_tls_config`
  plus pre-timing TLS warm-up and 500ms/900ms (same 1.8× ratio) fixture delays
  in the progressive concurrency tests; serial fetches still exceed the
  threshold; the slow-async non-blocking fixture uses 5s/2.4s (same 0.48
  ratio). Production timeouts/budgets are unchanged.

## Scoreboard dashboard deltas

| Metric | Before this wave (generated at `f324f0936`) | After final receipts | Delta |
| --- | ---: | ---: | ---: |
| Evidence receipts | 163 | 179 | +16 |
| Pass gates | 59 | 36 | −23 |
| Fail gates | 29 | 65 | +36 |
| Pending gates | 3 | 3 | 0 |
| Unmeasured gates | 9 | 6 | −3 |
| Receipt-backed regressions | 0 | 0 | 0 |
| Ranked failures | 2,187 | 2,226 | +39 |
| Parse errors | 0 | 0 | 0 |

The pass count decrease is a truthfulness correction, not an engine
regression: previously unmeasured/unrun Test262 all-tier and subset rows that
lacked an explicit `failed` field could show as `pass` (e.g. 0/38 tier1), and
unrun full WPT/Test262 and failing live/replay/100-site gates now have explicit
whole-corpus failure receipts. The generated status is deterministic and
`node tools/scoreboard/cli.ts check` exits 0 with 0 regressions and 0 parse
errors. The machine-readable dashboard
(`evidence/moonshot05/scoreboard-dashboard.json`) records tip
`e8069b1a960c75556fcd8539cd90de97397a6531` and every ranked failure including
the 134,270 unrun WPT items and 52,336 unrun tier1/tier3 Test262 cases.

## Remaining work queue (next assignments)

1. **Foundry/runtime-net — live GitHub hydration consistency**: reproduce the
   1-in-3 cold-run pre-hydration state on live GitHub (2,222 resolved elements
   / 447,498 B PNG vs 2,388 / 549,645 B) while deterministic fixture passes;
   capture the response/network variant and make hydration complete under the
   budgeted pump. Owner: runtime-net.
2. **JS VM — full-function page JIT and GC/rooting cost**: extend beyond
   guarded regions/loop OSR, add full-function lowering/deopt coverage, and
   reduce the remaining script allocation cost. The per-minor-GC old-space
   scan is gone since #2. Owner: js-vm.
3. **Renderer/style/layout — live-page and replay paint parity**: GitHub
   11.42 s vs Chrome 1.117 s, Wikipedia 5.19 s vs 0.559 s, MDN 3.57 s vs
   0.754 s; 300-page replay FP ratio median 1.149×. First re-measure these
   with #1 and #2 in place, then reduce what remains of the repeated
   style/layout rebuilds (Wikipedia `style` 1.45 s, `layout` 0.69 s),
   `idle_wait` (GitHub 6.0 s, Wikipedia 2.5 s), and raster cost. Owner:
   style/layout/renderer.
4. **Compatibility — 100-site regressions and timeout causes**: investigate
   `engine-timeout` 10 sites (3 priority), `svg-unsupported-elements` 13 (4
   priority), and `aux-http-blocked-chrome-ok` 2; restore baseline 80/68 or
   better without changing timeouts/scoring. Owner: compat/runtime-net.
5. **Conformance — execute whole-corpus WPT and Test262 tiers 1–3**: install
   or implement missing workers/jsshell/HTTPS/testdriver dependencies and run
   all 134,275 WPT items; run full all-four-tier Test262 (~8 h estimate) and
   fix 1,957 tier2 failures / tier1 & tier3 unrun failures. Keep whole
   denominators and count missing cases as failures. Owner: conformance/js-vm.
6. **Benchmarks/corpus — pinned lab and scale**: 10,000-site corpus, 300 app
   journeys, pinned Speedometer 3.x / JetStream 3 / MotionMark 1.3 vs Chrome,
   memory/energy measurements on a pinned host. Owner: perf/conformance.
7. **Shell/host — remaining polling and broker transport**: headed
   `ae-appkit` still has 25 ms progressive poll / 4 ms child-poll / 500 ms
   death-poll gaps; broker non-blocking HTTP assets are cache/local only;
   verify GPU/Metal path on a host with working launchd/XPC or in CI. Owner:
   shell/host.
8. **CI/verification — keep cross-platform gates green**: GitHub Actions
   `Verify (Linux x86-64)`, `Verify (Linux arm64)`, `Verify (macOS arm64)`,
   Miri Strict Provenance, oracles, Perf Lab, and scoreboard jobs all passed on
   commit `96e5031d4` (CI run 50942125800, Perf Lab 50942125839, Scoreboard
   50942125740); preserve that matrix on future changes. Local macOS verify
   remains host-blocked by `MTLCompilerService`. Owner: integrator.
