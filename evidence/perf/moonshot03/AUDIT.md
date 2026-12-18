# Moonshot 03 harness audit (node Q)

Independent audit of the measurement tooling that exists on BASE
`bf724ff7aee70f3e89383fc40b6f97d4cab926b4` plus the uncommitted work in the tree.
Everything below was checked by experiment, not by reading the README. Commands
are reproducible as written.

**Read the two blockers first (section 1), then the per-tool verdicts.**

- Audit started: 2026-12-17T13:45Z
- Conditions: `evidence/perf/moonshot03/conditions.json` — MacBookPro18,1 / M1 Pro,
  macOS 27.3 (26C60), 3456×2234 @ 2× Retina, 120 Hz, AC power, low-power off,
  **contended slot**: ~28 concurrent `cargo`/`rustc` from sibling agents, load
  average 11 on 10 cores.
- Host binaries measured (pinned copies in `evidence/perf/moonshot03/bin/`):

  | binary | sha256 | role |
  | --- | --- | --- |
  | `ae-shell` (04:35 build) | `22fe984d8c3dac838b7ce33856356b83a10ca601b3602b2538446cfde18a9fb9` | reference host, pre-extraction |
  | `ae-renderer` (2026-12-14) | `4604ef0587065467b994b72d1821bfb60b79d86c8729da381c82471d8defdce4` | sandboxed child, no document crates |

  The current broken pair, kept only for the record: `ae-shell`
  `ddbc64eae8deedef63aa171098ebe6edacb6715ec240a8d9bbd7f89b28a09701` (08:20),
  `ae-renderer` `0e53506efac2dac47b49fa3858a1c88628681578c2beb6bb930d414160a20b13` (08:17).

## 1. Two blockers found while auditing

### 1.1 The working tree cannot build or open a window

As of 09:05Z, `cargo build -p ae-shell -p ae-renderer` fails in `ae-shell`:

```console
error[E0599]: no method named `partition_scope` found for struct `ViewHandle` in the current scope
error[E0382]: borrow of moved value: `lease`
error: could not compile `ae-shell` (lib) due to 2 previous errors
```

Before that (08:20Z) the tree built but could not present a page, because the
child required a `Hello`/`HelloAck` negotiation while the kernel still sent
`InitRenderer`:

```console
$ target/debug/ae-shell window http://127.0.0.1:8731/tall --width 900 --height 620 --timeout-ms 1200
ae-renderer: UnexpectedMessage: expected Hello, got InitRenderer { process_id: ProcessId(1), protocol_version: 2 }
kernel error: kernel IPC error: IPC peer closed the channel
```

The negotiation has since landed in `crates/ae-kernel/src/lib.rs:938`, so this is
transient work in flight (integrator + C, moving the shell onto a kernel
`ViewHandle`). Every number in this milestone must nonetheless state which binary
pair it came from: the default `target/debug` pair is unusable at hand-off.

### 1.2 A concurrent rebuild silently invalidated half of one run

The first full baseline run (label `baseline-bf724ff7aee7`) was launched at 07:55Z.
At **08:07:48** a sibling agent relinked `target/debug/ae-renderer` mid-run; from
08:08:26 every trial failed in ~0.2 s. 63 of 145 trials were valid, 82 were not.
Cause: the run resolved `target/debug/ae-shell` once but each spawn re-resolved the
sibling `ae-renderer`. `replay.py` now takes `--shell` and uses the sibling
`ae-renderer` from the same directory, so a pinned pair in
`evidence/perf/moonshot03/bin/` cannot drift.

**Consequence for the slot rule:** pin the binary pair before a measurement and
hash it into the report. A shared `target/debug` is not a stable measurement
input on this Mac today.

## 2. Verdict per existing tool

| Tool | Verdict | Evidence |
| --- | --- | --- |
| `tools/compat/cdp-oracle.ts`, `png-codec.ts` | **Honest.** Real Chrome over CDP, real PNG decode, real pixel metrics. Version pinned and checked. | read + `compat-scoring.test.ts` |
| `tools/compat/live-lab.ts` + `scoring.ts` | **Honest on visuals, keeps all 100 sites in the denominator**, rejects blank/single-colour/logo-only canvases. | `evidence/compat-lab/*.json` |
| `tools/compat/native-journey-lab.ts` (v3-strict) | **Mostly honest and the strictest thing in the repo.** Uses `screencapture -l <windowNumber>`, i.e. the window server, for before/after proof; excludes the top chrome band so omnibox repaint cannot fake a pass; catches `frozen-page:0px`. **Overstates display**: `frames_presented` counts uploads, and the only frame gate is `> 0`. | §3.1, `native-journey-lab.ts:808` |
| `tools/compat/interaction-lab.ts` | **Overstates by default.** The journey runs in *Chrome*; the Aux side is an initial render only. Without `--probe-interactions` a fixture is labelled `initial-dom-ready-awaiting-probe-flag` and the summary has no Aux-pass field. `evidence/compat-lab/interaction-fixtures-baseline-2026-12-15.json` has `chromeJourneysPassed: 5` and **no** `auxProbesPassed` key. Later wave files do carry probes. | §3.3 |
| `tools/compat/perf-rss-lab.ts` | **Overstates CPU.** `estimatedIdleCpuMsPerSec` is `(cpu(4 s run) − cpu(1.5 s run)) / 2.5` from `/usr/bin/time -l` on the **parent only**; `ps` cputime resolution is 10 ms, so a 2.5 s differential carries ±8 ms/s of quantisation. Children are not counted, so work moved into a renderer would read as *lower* CPU. On a 1.3 MB/s wall clock it also measures spawn→exit, not spawn→first frame. | §3.2 |
| `evidence/perf/preview-cpu/qualify.py` | **Partly honest, two gates unwired.** Tree CPU includes descendants (good). But `on_time_60hz_pct`, `missed_120hz_frames` and `input_p95_ms` are read with `.get()` from the cpu trace, and `crates/ae-shell/src/cpu_trace.rs` never emits those keys. In the only recorded run, **84/84 trials have all three `null`** — the ≥99 % and ≤50 ms gates have never been measured by this harness. | §3.4 |
| `evidence/perf/moonshot02-qual/qualify.py` | **Honest about what it does, and it is not input latency.** Timed runs are whole-process wall clock (spawn→exit, including startup and teardown); `engine_ms = total − dns − server`. Defaults (30/30 cold/warm, 3/3 per site) match the plan. Every timed receipt is checked for `close_reason=user-closed`. **Threshold drift:** RSS-drift gate is 15 % (`evaluate_soak_drift`, default `max_rss_drift_pct=15.0`) while the plan says within 10 %. Truthy `max_renderer_procs` is collected but never gated. | `qualify.py:760-772`, `:445` |
| `crates/ae-shell/tests/preview_cpu_journeys.rs` | **Honest** about the frozen-animation case (`frames_presented` + `visual_diff_detected`), but again `frames_presented` is an upload counter. | `:87-95` |

## 3. Three harness behaviours confirmed by experiment

All three ran against the pinned pair with the fixture origin from
`tools/compat/ms03/serve.py`.

### 3.1 `frames_presented` counts uploads, including byte-identical ones

`Window::present_bgra_opaque` increments the counter
(`crates/ae-appkit/src/lib.rs:1098`), and the resize fallback increments it again
for a *stretched copy of the previous image* (`platform.rs:1043`). `PresentOutcome::Unchanged`
does **not** call `present_*`, so it adds nothing — but a redundant full upload
does. On a static page with no input at all, two window-server captures 500 ms
apart are byte-identical while two 2 232 000-byte full uploads land between them:

```console
$ AUX_TRACE_JSONL=/tmp/t.jsonl ae-shell window http://127.0.0.1:8731/quiet \
    --width 900 --height 620 --script /tmp/dup.script --timeout-ms 15000
frames_presented=2
$ python3 tools/compat/ms03/pngdiff.py cap-a.png cap-b.png
{"changed": 0, "identical": true, ...}
```

Trace: `frame_present full 2232000` at 320 ms and again at 484 ms. So "presented
frames" today means "images handed to Core Animation", and it can include a
duplicate of the same pixels. This is the gap behind the plan's "record presented
frames, not submitted frames": there is no scanout confirmation anywhere.

### 3.2 Nothing observes the child: page work is in the parent and the child's death is invisible

`kill -9` the `ae-renderer` child 1.2 s into a scroll journey. The page keeps
scrolling, new distinct frames keep arriving, and the receipt still says
`crashed=false`:

```console
$ ae-shell window http://127.0.0.1:8731/tall --script /tmp/long.script & sleep 1.2
$ kill -9 $(pgrep -P $! ae-renderer)
crashed=false
frames_presented=5          # 2 of them after the kill
```

CPU split over 0.8 s of continuous scrolling: parent `0:00.62 → 0:00.70`,
child `0:00.01 → 0:00.01`, child RSS 4.7 MB. `otool`/`nm` on the child shows no
document crates. `ae-kernel` only calls `try_wait` in `Drop`, so a dead child is
found on the next send, never while idle.

### 3.3 Interaction steps succeed with no visible effect

`scroll_down` on a non-scrollable page logs the step, increments
`journey_steps`, and `advance()` records `ok: true`
(`crates/ae-shell/src/window_ui.rs:5060` `advance()`), while nothing moves and no
frame is uploaded:

```console
$ ae-shell window http://127.0.0.1:8731/quiet --script /tmp/ignored.script
scroll_y=0
journey_log=wait_idle:ok | screenshot:a.png | scroll_down:400 | wait_ms:250 | screenshot:b.png | close
frames_presented=2          # the two startup uploads, none for the scroll
$ python3 tools/compat/ms03/pngdiff.py a.png b.png   -> {"changed": 0, "identical": true}
```

Root cause in code: `dispatch_type_text` discards per-event errors
(`let _ = handle_rich_event(...)`, `window_ui.rs:5118`) and no step asserts an
effect. A dropped keystroke is invisible even in the receipt.

### 3.4 Additional confirmed defects

- **Fixed on 2026-12-17 by `cpu-trace@2` — see §6.** `qualify.py` reads
  `on_time_60hz_pct`, `missed_120hz_frames`, `input_p95_ms`; `cpu_trace.rs`
  emitted only `present_ms_p50/p95`, so 84/84 trials in the recorded run were
  `null`:
  ```console
  $ python3 -c "import json;d=json.load(open('evidence/perf/preview-cpu/node-q-qualification-714cf8c91-2026-12-16.json'));print(sum(t.get('on_time_60hz_pct') is not None for s in d['scenarios'] for k in ('baseline_trials','candidate_trials') for t in s[k]))"
  0
  ```
- **`keys` / `clicks` receipt fields stay `0` for scripted input.** They count
  native AppKit events only (`ae-appkit/src/lib.rs:176`), so they cannot prove a
  scripted journey typed anything: a run with 4 dispatched keystrokes reports
  `keys=0`.
- **`wait_idle` returns before the page has settled.** On `/busy` (a page that
  blocks for 2 s at 400 ms) `wait_idle` completed at 394 ms — before the block —
  and a screenshot taken right after `wait_idle` caught a frame without the page's
  own content (11 % of pixels differed from the settled frame).
- **`file://` navigations emit no `nav_*` trace events at all**, so navigation
  counting, commit counting and redirect accounting only work over HTTP.
- **Chrome/UI keystrokes are traced as `region:"page"`.** Typing into the focused
  omnibox produces `input_key … region:"page"` while the answering frame is an
  exact 78 px chrome-strip patch (900×78×4 = 280 800 bytes). Any region-split
  latency report built on the trace alone mislabels UI input as page input.
- **`perf-rss-lab.ts` needs `target/release/ae-shell`**, which on this tree is a
  2026-12-14 build — four days of engine work older than `target/debug`.

## 4. What the repo has no instrumentation for

Ordered by which milestone gate it blocks. Owner is the node whose write set the
change belongs to; Q cannot add any of it.

| Missing | Blocks | Owner |
| --- | --- | --- |
| Scanout confirmation (present-completion callback / display-link timestamp) so "presented" means shown | display ≥99 % on-time, M3 120 Hz | D (ae-appkit + surface contract) |
| `frame_produced` before presentation, so produced ≠ presented is countable | frame delivery contract, D | P + D |
| Stale-frame rejection event with `why_stale` | stale-frame boundary, I | P + I |
| Child death observation (`waitpid`/EOF) surfaced in the receipt | stale-frame boundary, crash truth, M1 | P + I |
| Correct `region` on traced input, or a chrome/page flag on the event | input/load split, J | integrator (shell trace) |
| OS-level input arrival timestamp taken before the queue | real input-to-visible under load, J | J + integrator |
| ~~`on_time_60hz_pct` / `input_p95_ms` emitted by `cpu_trace.rs`~~ | display and input gates | done: `cpu-trace@2` (§6) |
| `Window::display_refresh_hz()` passed into the trace | refresh provenance | integrator (one call) |
| `NSEvent.timestamp` on `WindowEvent` so latency starts at hardware arrival | real input-to-visible | integrator + ae-appkit owner |
| Effect assertions inside `type`/`scroll` journey steps | ignored-input boundary | integrator |
| Tree CPU (parent + children) in `perf-rss-lab.ts` | CPU gate after the process move | Q (needs the file) |
| RSS-drift gate 15 % → 10 % to match the plan | endurance gate | Q (needs the file) |
| Navigation trace events for `file://` | determinism of nav tests | N + integrator |
| ~~A measurement-slot lock so a rebuild cannot land mid-run~~ | every timing row | done: `tools/compat/ms03/lock.py` (§7) |

## 5. How to re-audit

```sh
python3 tools/compat/ms03/negatives.py --self-test
python3 tools/compat/ms03/negatives.py --shell <pinned>/ae-shell
python3 tools/compat/ms03/replay.py --shell <pinned>/ae-shell --suite all
python3 tools/compat/ms03/latency.py --run <run-dir> --suite scroll
```

Results of the baseline replay are in `evidence/perf/moonshot03/BASELINE-REPLAY.md`;
the negative-test results are in `evidence/perf/moonshot03/NEGATIVES.md`.

## 6. `cpu-trace@2`: the gates are now measured, and the answers are bad

The three keys the qualification harness read and nothing wrote are now produced.
Schema bumped `aux-engine/cpu-trace@1` → `@2`; every `@1` key keeps its name and
meaning, and `test_qualify.py` pins that both schemas are still accepted so an
older producer does not break the consumer.

New keys (`crates/ae-shell/src/cpu_trace.rs`, `CpuTraceCollector::to_json`):

| Key | Meaning |
| --- | --- |
| `refresh_hz`, `refresh_source` | display rate and where it came from: `env-probe` (`AUX_CPU_TRACE_REFRESH_HZ`, supplied by the harness display probe), `measured-present-cadence` (fastest quarter of intervals), or `unavailable` |
| `expected_frames` | elapsed ÷ frame period at that rate — the frames a 60/120 Hz panel offered |
| `presented_frames` | presentations the host issued (same value as `presents`) |
| `present_intervals`, `present_intervals_all` | intervals the host was *working* for, and all intervals including settled ones |
| `on_time_frames`, `on_time_60hz_pct`, `on_time_60hz_pct_all` | intervals within 1.5 periods of the refresh, as a count and as a percentage of the two populations |
| `missed_120hz_frames` | intervals beyond 1.5 × 8.33 ms |
| `present_interval_ms_p50/p95` | raw interval distribution |
| `input_samples`, `input_samples_from_os`, `step_latency_samples`, `input_superseded`, `input_unanswered` | sample populations and drops |
| `input_latency_ms_p50/p95`, `input_latency_chrome_ms_p50/p95`, `input_latency_page_ms_p50/p95`, `step_latency_ms_p50/p95` | input latency overall, split by the answering chrome/page frame, and the scripted-step population |
| `input_latency_source`, `on_time_period_tolerance` | the clock used, and the 1.5-period tolerance written into the file |

Semantics that matter when quoting these:

- An **on-time interval only exists while the host is working for the frame** — an
  animation frame or a frame answering input. A settled page's gaps are not scored
  on animation cadence (they still appear in `*_all`), because a static document
  would otherwise report a few percent on time for doing nothing.
- Input latency is **pump-drain-or-scripted-step → first present that uploads
  pixels**, not hardware arrival → scanout. `NSEvent.timestamp` is still not
  surfaced by `ae-appkit`, and a `wait_ms` step also stamps, so a scripted run's
  p95 is bounded below by its own waits. `input_samples_from_os` versus
  `step_latency_samples` keeps the two populations visible.

Measured on the pinned pair (`ae-shell 6cff3af5…`, `ae-renderer eb9195d2…`,
`evidence/perf/moonshot03/bin/cpu-trace-2-bf724ff7aee7-102836/`), two scenarios,
3 s warmup + 20 s trial, one alternating pair each:

| Scenario | on-time 60 Hz | missed 120 Hz | presented / expected | input p50 / p95 |
| --- | ---: | ---: | ---: | ---: |
| `infinite-css-scroll-and-sticky` baseline | 0.143 % | 696 / 697 | 698 / 3 068 | 126 / 287 ms |
| `infinite-css-scroll-and-sticky` candidate | 0.144 % | 693 / 694 | 695 / 3 040 | 159 / 275 ms |
| `caret-typing-spa-zoom-resize` baseline | 0.0 % (11 intervals) | 11 / 11 | 57 / 3 595 | 205 / 648 ms |
| `caret-typing-spa-zoom-resize` candidate | 0.0 % (10 intervals) | 10 / 10 | 56 / 3 575 | 219 / 1 117 ms |

Gate verdicts, straight from the harness: both scenarios **fail** on
`60hz_on_time_pct` and `input_p95_ms`
(`evidence/perf/moonshot03/cpu-trace-2-subset-qualification.json`).

Three things this exposes that no previous report could:

1. The page is presented at roughly a fifth of the panel rate: 695 presents against
   3 040 expected frames in 20 s, a ~29 ms median interval where the panel offers
   8.33 ms.
2. Nothing is on time against 60 Hz either — 0.144 % is essentially zero.
3. Scripted input latency is 0.28–1.12 s at p95 while the same host answers omnibox
   typing in 34 ms median when measured from the pump (`BASELINE-REPLAY.md`). The
   gap is the wait-step contamination below plus real page-triggered stalls.

Remaining asks, both one-line and outside this write set:

- pass `Window::display_refresh_hz()` into the trace instead of the harness probe,
- surface `NSEvent.timestamp` on `WindowEvent` so latency starts at hardware
  arrival rather than at the pump drain.

## 7. Measurement slot

`tools/compat/ms03/lock.py` holds an exclusive slot at
`evidence/perf/moonshot03/.measurement-slot.lock`. A timing run holds it for the
whole run (`replay.py`, `negatives.py`; exit `3` on a live holder), and a rebuild
wraps itself so it cannot land mid-run:

```sh
python3 tools/compat/ms03/lock.py run --purpose "relink" -- \
    cargo build -p ae-shell -p ae-renderer
```

A lock left by a dead process is reclaimed and the reclaim is reported in the
record, so a crashed run cannot wedge the slot. This replaces the earlier
"note the contention" convention that §1.2 shows failing.

## 8. Post-extraction state (2026-12-18)

The pre-extraction findings above stand as history. On the post-extraction pair
(`ae-shell 5db214ad…`, `ae-renderer 61e2d87b…`) the picture is:

**The tree did not build at HEAD.** `ae-ipc-schema` gained seven ratified commands
the renderer never matched (`E0004` non-exhaustive). Q added one arm per variant
replying with a typed `UnexpectedMessage`; that hunk is uncommitted and every
number below is built from it.

**C0: the host presented one frame per run and then stopped** (pair `5db214ad…`,
23:47Z; §9.2 of BASELINE-REPLAY). Verified three ways:
one `frame_present` for a whole run on a page that mutates 30×/s,
`frames_host_presented=0` in the receipt, and two byte-identical window captures
either side of an omnibox typing burst. Input still arrives and the model still
changes (`scroll_y=400`), so this is a presentation regression, not an input one:
the parent schedules frames from its own shadow document, which no longer mutates
because the page runs in the child, and the chrome path's `present()` reports
`Unchanged` for a real text change. Consequences for the gates in §4:

Then the tree moved again (`ef5c195c…`, 00:05Z) and presentation returned. On the
pair current at hand-off:

| Gate | Pre-extraction | C0 (frozen) | Current |
| --- | --- | --- | --- |
| UI input latency p95 median | 34.1 ms, 30/30 ≤ 50 ms | null | **86.3 ms, 7/30 ≤ 50 ms — worse** |
| Page input latency p95 | 59.5 ms | null | 64.3 ms |
| Warm paint p95 | 129 ms | null | 343 ms |
| Host blocked by page JS (300 ms wait) | +2 439 ms | +12 ms (artifact) | **+2 203 ms — unchanged in practice** |
| On-time 60 Hz | 0.144 % | 0.144 % | 0.144 % |
| Duplicate present on a static page | yes | no (nothing presented) | **yes, two uploads** |
| Dead child noticed | no | no | no |

**The +12 ms in C0 was an artifact.** It looked like the extraction had removed
host blocking; on the current pair the same wait takes +2 203 ms again. Presentation
is now a child round-trip the host waits on synchronously, which is also why the
omnibox echo doubled to 86 ms at p95 and 23/30 trials now miss the ceiling.

**`frames_presented` over-reports.** It counts window_ui's intent;
`present_surface_frame` returning without work still counts. A run that presents
one frame reports `frames_presented=1` with `frames_host_presented=0`. Until the
presenter returns, any pacing figure derived from the counter is measuring the
schedule, not the display.

**Child frames are not on screen.** `render_and_update_present` still rasterizes
the parent's shadow through `render_document_view_borrowed` and submits those
bytes; child `FrameChunk`s are validated and leased but never composited into
`present_buffer`. Pacing numbers cover parent shadow-raster → submit → present,
not child raster, reassembly or cross-process coalescing.

**Multi-tab opening collides.** `open_tab` intermittently fails with
`surface: surface generation 1 is already installed` — 0/4 at 12 tabs, ~0/6 at 4
tabs under harness load, 6/6 clean at 4 tabs standalone. Each tab's `HostPage`
numbers surfaces from 1 and the platform window keys installs by generation, so a
second tab's generation 1 can collide with the first's still-installed surface.
This blocks the endurance gate (§9).

## 9. Endurance gate — scaffold and first result

`tools/compat/ms03/endurance.py` implements the plan's endurance row as written:
12 tabs, `--duration-s` (3600), ≥100 mixed operations, zero crashes, stall
detection from trace silence, wrong-view commit detection (a commit landing while
another tab is active), and footprint drift between the first warmed window and
the last one against a 10 % ceiling. Footprint is whole-tree RSS at 1 Hz, medians
per window, warm-up excluded. It holds the slot.

It cannot pass yet, and the failure is not the scaffold's:

| Run | Tabs | Result |
| --- | --- | --- |
| `endurance/e976761884b0-20261218T060100Z` | 12 | fails at the third `open_tab`, `tabs_final=0`, no ops |
| `/tmp/endurance-4b` | 4 | same failure under harness load |
| manual, 4 tabs, 6 runs | 4 | 6/6 pass — so it is load-sensitive, not deterministic |

Because the run dies at ~3 s, the footprint comparator has a single window and
reports `no-comparable-footprint-window` rather than a number. That is the correct
null; relaxing the tab count would hide the blocker.
