# Moonshot 03 verdict template (node Q)

Generated 2026-12-18T06:21Z from BASE `e976761884b01303831f952e371f4a83e4907a24`. Thresholds are copied from the plan; see
`evidence/perf/moonshot03/AUDIT.md` for what the harness can and cannot see today.

Status vocabulary — exactly one per row:

- `measured` — a run exists at the evidence path and the number is in the report.
- `failed` — a run exists and missed the threshold. The number is quoted, never averaged away.
- `unmeasured` — no run, or the needed instrumentation does not exist yet. Stays open.
- `blocked-external` — the attempt ran and the site/path was externally blocked; stays in the denominator.

Rules carried from the plan: external blocks stay in the denominator; UI and page
latency are reported separately; a failure is never averaged out; a passing
benchmark cannot close an architecture row.

## architecture/M1 — `failed`

- **Proof**: M1 exit: both hosts display the same controlled page through the isolated path; two sites have independently verifiable process identities
- **M2 gate**: Isolated page execution by default in both Mac hosts; all renderer, site swap, iframe, storage and recovery tests pass
- **M3 target**: No legacy in-process execution in the shipping-intent Mac path; an independent headless client exercises the same public contract
- **Command**: `python3 tools/compat/ms03/replay.py --suite identity`
- **Evidence**: evidence/perf/moonshot03/BASELINE-REPLAY.md §9, NEGATIVES.md
- **Measured value**: child CPU share 0.0 % (3/3); 4 frames presented after SIGKILL with crashed=false (3/3); host still stalls 2 203 ms on a 300 ms wait while page JS blocks
- **Owner**: P + I (proof), Q (verdict)
- **Note**: The child owns parse/DOM/JS/style/layout/paint and ships chunks, but the parent still rasterizes its shadow into the present buffer, so the child shows no measurable CPU and the pump still waits on it.

## native-browsing — `unmeasured`

- **Proof**: Two independent strict 100-site runs
- **M2 gate**: ≥85/100 strict and ≥18/20 priority on each of two independent runs
- **M3 target**: ≥90/100 and ≥19/20, external blocks kept in the denominator
- **Command**: `node tools/compat/native-journey-lab.ts --all --save-evidence evidence/perf/moonshot03/native-<run>.json`
- **Evidence**: _none yet_
- **Measured value**: _not measured_
- **Owner**: W + Q
- **Note**: Needs two live 100-site runs on the integrated candidate; not run in this slot.

## overlap — `unmeasured`

- **Proof**: Native/headless overlap on the same SHA
- **M2 gate**: ≥85/100 recognizable at both widths and ≥16/20 Strong priority preserved
- **M3 target**: ≥85/100 that pass the native task are recognizable at both widths on the same SHA
- **Command**: `node tools/compat/native-report.ts --overlap <native.json> <headless.json>`
- **Evidence**: _none yet_
- **Measured value**: _not measured_
- **Owner**: W + Q
- **Note**: Depends on the two runs above.

## input-load — `failed`

- **Proof**: UI latency and page latency reported separately
- **M2 gate**: p95 input-to-visible ≤50 ms including a background page load; controlled meaningful paint p95 ≤1 s warm and ≤2 s cold
- **M3 target**: Maintained under multi-tab contention; reachable priority pages p75 ≤2.5 s warm and ≤4 s cold
- **Command**: `python3 tools/compat/ms03/replay.py --suite input && python3 tools/compat/ms03/replay.py --suite paint`
- **Evidence**: evidence/perf/moonshot03/baseline/post-extraction2-000551/headline.json + negatives
- **Measured value**: UI p95 per-trial median 86.3 ms, 7/30 trials <= 50 ms (fails); page p50 15.8 / p95 64.3 ms (fails). Cold paint p95 1 452 ms (<= 2 s) and warm 343 ms (<= 1 s) pass.
- **Owner**: J (engine), Q (measurement)
- **Note**: Worse than pre-extraction (34.1 ms UI, 30/30 inside the ceiling): each chrome frame now waits on a child round-trip.

## display — `failed`

- **Proof**: Scroll frames on time, presented frames only
- **M2 gate**: ≥99% on-time 60 Hz scroll frames; recorded as presented, not submitted
- **M3 target**: SPEC zero-drop 120 Hz scroll target on actual supported hardware; synthetic results cannot close it
- **Command**: `python3 evidence/perf/preview-cpu/qualify.py --scenarios infinite-css-scroll-and-sticky --enable-trace -- <baseline> <candidate>`
- **Evidence**: evidence/perf/moonshot03/post-extraction2-subset-qualification.json
- **Measured value**: on-time 60 Hz 0.144-0.146 % (683-696 intervals) and 0.0 % (11-12 intervals); 684-697 presented against 3 115-3 328 expected
- **Owner**: D (engine), Q (measurement)
- **Note**: Unchanged to three decimals from pre-extraction while expected frames rose 8 %. presented is an upload count and the raster is the parent shadow, not a child composite.

## cpu-energy — `unmeasured`

- **Proof**: Settled tree CPU, hidden CPU, moving fixture, improvement over baseline
- **M2 gate**: ≤1% settled tree CPU, ≤0.5% hidden without required work, ≤10% moving fixture, ≥90% improvement over the reproducible original high baseline
- **M3 target**: Preserved across both hosts; GPU load, energy, wakeups, CPU and memory compared together; any work moved outside the sampled processes flagged
- **Command**: `python3 evidence/perf/preview-cpu/qualify.py --binary target/debug/ae-shell`
- **Evidence**: _none yet_
- **Measured value**: _not measured_
- **Owner**: Q
- **Note**: preview-cpu harness not run here; its on_time_60hz_pct/input_p95_ms gates are currently unwired (AUDIT.md §3.4).

## endurance — `unmeasured`

- **Proof**: 12-tab one-hour soak with mixed operations
- **M2 gate**: 12 tabs, one hour, ≥100 mixed operations, zero unexpected crashes or stalls, no wrong-view commits; last warmed ten-minute median footprint within 10% of the first comparable interval
- **M3 target**: Repeated with renderer and graphics recovery in separate controlled trials; leaked surfaces, workers and media tracked after close
- **Command**: `python3 evidence/perf/moonshot02-qual/qualify.py soak --binary target/debug/ae-shell`
- **Evidence**: evidence/perf/moonshot03/endurance/e976761884b0-20261218T060100Z/summary.json
- **Measured value**: scaffold ready and exercised; run dies at the third open_tab with surface: surface generation 1 is already installed
- **Owner**: Q
- **Note**: 12 tabs, 1 h, >=100 ops, 10 % drift, stall and wrong-view detectors implemented; blocked by the multi-tab surface collision, not by the harness.

## negative-tests — `failed`

- **Proof**: Negative tests fail loudly when a boundary is bypassed
- **M2 gate**: All five boundaries have a detector that bites: frozen page, early exit, stale frame, ignored input, duplicate commit
- **M3 target**: Same detectors green on the shipping-intent path
- **Command**: `python3 tools/compat/ms03/negatives.py --self-test && python3 tools/compat/ms03/negatives.py`
- **Evidence**: evidence/perf/moonshot03/NEGATIVES.md
- **Measured value**: 1/5 hold: duplicate_commit passes; frozen_page, early_exit, stale_frame, ignored_input red. Frozen_page host slack improved to +12 ms from +2 439 ms.
- **Owner**: Q
- **Note**: early_exit regressed to red only through the presentation freeze; stale_frame's post-death check passes vacuously while nothing presents.

## Totals

| status | rows |
| --- | ---: |
| measured | 0 |
| failed | 4 |
| blocked-external | 0 |
| unmeasured | 4 |
| **total** | 8 |
